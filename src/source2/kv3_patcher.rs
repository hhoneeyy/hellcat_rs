use crate::source2::resource::Source2Resource;
use crate::vpk::normalize_path;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

const KV3_MAGIC_V4: u32 = 0x4B56_3304;
const KV3_TRAILER: u32 = 0xFFEE_DD00;
const GENERIC_FORMAT_GUID: [u8; 16] = [
    0x7c, 0x16, 0x12, 0x74, 0xe9, 0x06, 0x98, 0x46, 0xaf, 0xf2, 0xe6, 0x3e, 0xb5, 0x90, 0x37, 0xe7,
];

#[derive(Debug, Clone)]
pub struct DrawCallMeta {
    pub material: String,
    pub index_count: usize,
}

/// Extracts every draw call's real `.vmat` material path and index count from a compiled
/// `.vmdl_c` (`MDAT` blocks) or `.vmesh_c` (`DATA` block).
pub fn extract_draw_calls(resource_bytes: &[u8]) -> Vec<DrawCallMeta> {
    let Ok(res) = Source2Resource::parse(resource_bytes) else {
        return Vec::new();
    };

    let has_mdat = res.blocks.iter().any(|b| &b.block_type == b"MDAT");
    let target_tag: &[u8; 4] = if has_mdat { b"MDAT" } else { b"DATA" };
    let mut out = Vec::new();

    for block in &res.blocks {
        if &block.block_type != target_tag {
            continue;
        }
        let end = block.offset.saturating_add(block.size);
        if end > resource_bytes.len() {
            continue;
        }
        let slice = &resource_bytes[block.offset..end];
        let Ok(doc) = heatel::kv3::decode(slice) else {
            continue;
        };
        let Ok(json) = serde_json::to_value(&doc) else {
            continue;
        };
        collect_draw_calls_from_value(&json, &mut out);
    }

    out
}

fn collect_draw_calls_from_value(val: &Value, out: &mut Vec<DrawCallMeta>) {
    let Some(root) = unwrap_kv3_root(val) else {
        return;
    };
    let Some(scene_objs) = root.get("m_sceneObjects").and_then(|v| v.as_array()) else {
        return;
    };
    for so in scene_objs {
        let Some(calls) = so.get("m_drawCalls").and_then(|v| v.as_array()) else {
            continue;
        };
        for dc in calls {
            let material = dc
                .get("m_material")
                .and_then(|v| v.as_str())
                .map(normalize_path)
                .unwrap_or_default();
            let index_count = dc
                .get("m_nIndexCount")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            if !material.is_empty() && index_count > 0 {
                out.push(DrawCallMeta {
                    material,
                    index_count,
                });
            }
        }
    }
}

/// Zeroes `m_nIndexCount` / `m_nVertexCount` / `m_nStartIndex` for hidden materials inside
/// `.vmdl_c` (`MDAT`) or `.vmesh_c` (`DATA`) and self-verifies via `heatel::kv3::decode`.
pub fn patch_model_hide_materials(
    resource_bytes: &[u8],
    hidden_materials: &HashSet<String>,
) -> Result<(Vec<u8>, usize), String> {
    if hidden_materials.is_empty() {
        return Ok((resource_bytes.to_vec(), 0));
    }

    let res = Source2Resource::parse(resource_bytes)?;
    let has_mdat = res.blocks.iter().any(|b| &b.block_type == b"MDAT");
    let target_tag: &[u8; 4] = if has_mdat { b"MDAT" } else { b"DATA" };

    let mut new_blocks: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(res.blocks.len());
    let mut hidden_draw_calls = 0usize;

    for block in &res.blocks {
        let end = block.offset.saturating_add(block.size);
        if end > resource_bytes.len() {
            return Err(format!("Block {} out of bounds", block.name()));
        }
        let raw_slice = &resource_bytes[block.offset..end];

        if &block.block_type == target_tag {
            if let Ok(doc) = heatel::kv3::decode(raw_slice) {
                if let Ok(mut json) = serde_json::to_value(&doc) {
                    let count = zero_hidden_draw_calls(&mut json, hidden_materials);
                    if count > 0 {
                        let guid = extract_format_guid(raw_slice);
                        let root_val = unwrap_kv3_root(&json).unwrap_or(&json);
                        let encoded = encode_kv3_v4(root_val, guid)?;
                        heatel::kv3::decode(&encoded).map_err(|e| {
                            format!("Self-verification of patched KV3 block failed: {e}")
                        })?;
                        hidden_draw_calls += count;
                        new_blocks.push((block.block_type, encoded));
                        continue;
                    }
                }
            }
        }

        new_blocks.push((block.block_type, raw_slice.to_vec()));
    }

    if hidden_draw_calls == 0 {
        return Ok((resource_bytes.to_vec(), 0));
    }

    let streaming = res.streaming_data(resource_bytes);
    let rebuilt = rebuild_resource_container(res.version, &new_blocks, streaming);
    Ok((rebuilt, hidden_draw_calls))
}

fn zero_hidden_draw_calls(val: &mut Value, hidden_materials: &HashSet<String>) -> usize {
    let Some(root) = unwrap_kv3_root_mut(val) else {
        return 0;
    };
    let Some(scene_objs) = root.get_mut("m_sceneObjects").and_then(|v| v.as_array_mut()) else {
        return 0;
    };
    let mut patched = 0usize;

    for so in scene_objs {
        let Some(calls) = so.get_mut("m_drawCalls").and_then(|v| v.as_array_mut()) else {
            continue;
        };
        for dc in calls {
            let mat = dc
                .get("m_material")
                .and_then(|v| v.as_str())
                .map(normalize_path)
                .unwrap_or_default();
            if mat.is_empty() || !material_matches_hidden(&mat, hidden_materials) {
                continue;
            }
            if let Some(obj) = dc.as_object_mut() {
                if obj.contains_key("m_nIndexCount") {
                    obj.insert("m_nIndexCount".to_string(), Value::from(0i64));
                }
                if obj.contains_key("m_nStartIndex") {
                    obj.insert("m_nStartIndex".to_string(), Value::from(0i64));
                }
                if obj.contains_key("m_nVertexCount") {
                    obj.insert("m_nVertexCount".to_string(), Value::from(0i64));
                }
                patched += 1;
            }
        }
    }
    patched
}

fn material_matches_hidden(mat_path: &str, hidden: &HashSet<String>) -> bool {
    let norm = normalize_path(mat_path).trim_end_matches("_c").to_string();
    let stem = norm
        .rsplit('/')
        .next()
        .unwrap_or(&norm)
        .trim_end_matches(".vmat");

    hidden.iter().any(|h| {
        let hn = normalize_path(h).trim_end_matches("_c").to_string();
        let hs = hn
            .rsplit('/')
            .next()
            .unwrap_or(&hn)
            .trim_end_matches(".vmat");
        hn == norm || hs == stem
    })
}

fn unwrap_kv3_root(val: &Value) -> Option<&Value> {
    if val.get("m_sceneObjects").is_some() {
        Some(val)
    } else if let Some(r) = val.get("root") {
        Some(r)
    } else if let Some(d) = val.get("data") {
        Some(d)
    } else {
        Some(val)
    }
}

fn unwrap_kv3_root_mut(val: &mut Value) -> Option<&mut Value> {
    if val.get("m_sceneObjects").is_some() {
        return Some(val);
    }
    if val.get("root").is_some() {
        return val.get_mut("root");
    }
    if val.get("data").is_some() {
        return val.get_mut("data");
    }
    Some(val)
}

fn extract_format_guid(raw: &[u8]) -> [u8; 16] {
    if raw.len() >= 20 {
        let magic = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        if (0x4B56_3301..=0x4B56_3305).contains(&magic) {
            let mut g = [0u8; 16];
            g.copy_from_slice(&raw[4..20]);
            return g;
        }
    }
    GENERIC_FORMAT_GUID
}

struct Kv3V4Writer {
    bytes1: Vec<u8>,
    bytes4: Vec<u32>,
    bytes8: Vec<u64>,
    types: Vec<u8>,
    strings: Vec<String>,
    string_map: HashMap<String, i32>,
    count_objects: u16,
    count_arrays: u16,
}

impl Kv3V4Writer {
    fn new() -> Self {
        Self {
            bytes1: Vec::new(),
            bytes4: vec![0],
            bytes8: Vec::new(),
            types: Vec::new(),
            strings: Vec::new(),
            string_map: HashMap::new(),
            count_objects: 0,
            count_arrays: 0,
        }
    }

    fn intern_string(&mut self, s: &str) -> i32 {
        if s.is_empty() {
            return -1;
        }
        if let Some(&idx) = self.string_map.get(s) {
            return idx;
        }
        let idx = self.strings.len() as i32;
        self.strings.push(s.to_string());
        self.string_map.insert(s.to_string(), idx);
        idx
    }

    fn write_value(&mut self, val: &Value) {
        match val {
            Value::Null => self.types.push(1),
            Value::Bool(true) => self.types.push(13),
            Value::Bool(false) => self.types.push(14),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    if i == 0 {
                        self.types.push(15);
                    } else if i == 1 {
                        self.types.push(16);
                    } else if let Ok(i32_v) = i32::try_from(i) {
                        self.types.push(11);
                        self.bytes4.push(i32_v as u32);
                    } else {
                        self.types.push(3);
                        self.bytes8.push(i as u64);
                    }
                } else if let Some(u) = n.as_u64() {
                    self.types.push(4);
                    self.bytes8.push(u);
                } else {
                    let f = n.as_f64().unwrap_or(0.0);
                    if f == 0.0 {
                        self.types.push(17);
                    } else if f == 1.0 {
                        self.types.push(18);
                    } else {
                        self.types.push(5);
                        self.bytes8.push(f.to_bits());
                    }
                }
            }
            Value::String(s) => {
                if looks_like_resource_path(s) {
                    self.types.push(6 | 0x80);
                    self.types.push(1);
                } else {
                    self.types.push(6);
                }
                let idx = self.intern_string(s);
                self.bytes4.push(idx as u32);
            }
            Value::Array(arr) => {
                self.count_arrays = self.count_arrays.saturating_add(1);
                self.types.push(8);
                self.bytes4.push(arr.len() as u32);
                for item in arr {
                    self.write_value(item);
                }
            }
            Value::Object(map) => {
                self.count_objects = self.count_objects.saturating_add(1);
                self.types.push(9);
                self.bytes4.push(map.len() as u32);
                for (k, v) in map {
                    let key_idx = self.intern_string(k);
                    self.bytes4.push(key_idx as u32);
                    self.write_value(v);
                }
            }
        }
    }

    fn finish(mut self, format_guid: [u8; 16]) -> Result<Vec<u8>, String> {
        self.bytes4[0] = self.strings.len() as u32;

        // Buffer 1, uncompressed: lanes (1/4/8-byte), string table, type stream, trailer.
        let mut payload = Vec::new();
        payload.extend_from_slice(&self.bytes1);
        while payload.len() % 4 != 0 {
            payload.push(0);
        }
        for v in &self.bytes4 {
            payload.extend_from_slice(&v.to_le_bytes());
        }
        // Versions before 5 align the end of the lanes to 8 even when the 8-byte lane is empty.
        while payload.len() % 8 != 0 {
            payload.push(0);
        }
        for v in &self.bytes8 {
            payload.extend_from_slice(&v.to_le_bytes());
        }
        let strings_start = payload.len();
        for s in &self.strings {
            payload.extend_from_slice(s.as_bytes());
            payload.push(0);
        }
        // The header's "types length" covers the string table *and* the type stream.
        let types_len = (payload.len() - strings_start + self.types.len()) as u32;
        payload.extend_from_slice(&self.types);
        // The trailer lives inside buffer 1, right after the type stream.
        payload.extend_from_slice(&KV3_TRAILER.to_le_bytes());

        let uncompressed_size = payload.len() as u32;
        let mut out = Vec::with_capacity(72 + payload.len());
        out.extend_from_slice(&KV3_MAGIC_V4.to_le_bytes());
        out.extend_from_slice(&format_guid);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(self.bytes1.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.bytes4.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.bytes8.len() as u32).to_le_bytes());
        out.extend_from_slice(&types_len.to_le_bytes());
        out.extend_from_slice(&self.count_objects.to_le_bytes());
        out.extend_from_slice(&self.count_arrays.to_le_bytes());
        out.extend_from_slice(&uncompressed_size.to_le_bytes());
        out.extend_from_slice(&uncompressed_size.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&payload);
        Ok(out)
    }
}

fn encode_kv3_v4(root: &Value, format_guid: [u8; 16]) -> Result<Vec<u8>, String> {
    let mut w = Kv3V4Writer::new();
    w.write_value(root);
    w.finish(format_guid)
}

fn looks_like_resource_path(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    [
        ".vmat", ".vmesh", ".vmdl", ".vtex", ".vsnd", ".vpcf", ".vnmgraph", ".vnmskel", ".vphys",
        ".vdata",
    ]
    .iter()
    .any(|ext| l.ends_with(ext))
}

fn rebuild_resource_container(
    version: u16,
    blocks: &[([u8; 4], Vec<u8>)],
    streaming: &[u8],
) -> Vec<u8> {
    let table_len = 16 + blocks.len() * 12;
    let mut data_section = Vec::new();
    let mut block_offsets = Vec::with_capacity(blocks.len());

    for (_, payload) in blocks {
        while (table_len + data_section.len()) % 16 != 0 {
            data_section.push(0);
        }
        block_offsets.push(table_len + data_section.len());
        data_section.extend_from_slice(payload);
    }

    let file_size = (table_len + data_section.len()) as u32;
    let mut out = Vec::with_capacity(file_size as usize + streaming.len());
    out.extend_from_slice(&file_size.to_le_bytes());
    out.extend_from_slice(&12u16.to_le_bytes());
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&(blocks.len() as u32).to_le_bytes());

    for (i, (tag, payload)) in blocks.iter().enumerate() {
        let entry_pos = 16 + i * 12;
        let rel_offset = (block_offsets[i] - (entry_pos + 4)) as u32;
        out.extend_from_slice(tag);
        out.extend_from_slice(&rel_offset.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    }

    out.extend_from_slice(&data_section);
    out.extend_from_slice(streaming);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn roundtrip_kv3_v4_with_heatel() {
        let sample = json!({
            "m_sceneObjects": [{
                "m_vMinBounds": [-12.5, 0.0, 1.0],
                "m_drawCalls": [{
                    "m_material": "models/heroes_wip/werewolf/materials/werewolf_hoodie.vmat",
                    "m_nIndexCount": 1234,
                    "m_nStartIndex": 0,
                    "m_nVertexCount": 500
                }]
            }]
        });
        let encoded = encode_kv3_v4(&sample, GENERIC_FORMAT_GUID).expect("encode kv3 v4");
        let decoded = heatel::kv3::decode(&encoded).expect("heatel must decode our kv3 v4");
        let back = serde_json::to_value(&decoded).expect("serialize");
        let root = unwrap_kv3_root(&back).expect("root");
        let calls = &root["m_sceneObjects"][0]["m_drawCalls"];
        assert_eq!(calls[0]["m_nIndexCount"], 1234);
        assert_eq!(
            calls[0]["m_material"],
            "models/heroes_wip/werewolf/materials/werewolf_hoodie.vmat"
        );
    }

    /// No doubles/int64s means an empty 8-byte lane: the string table must still start 8-aligned.
    #[test]
    fn roundtrip_kv3_v4_without_8byte_lane() {
        let sample = json!({
            "m_flag": true,
            "m_off": false,
            "m_name": "abc",
            "m_count": 7,
            "m_empty": "",
            "m_list": [1, 2, 3, "x.vtex"],
            "m_nested": { "m_null": null, "m_zero": 0 }
        });
        let encoded = encode_kv3_v4(&sample, GENERIC_FORMAT_GUID).expect("encode kv3 v4");
        let decoded = heatel::kv3::decode(&encoded).expect("heatel must decode our kv3 v4");
        let back = serde_json::to_value(&decoded).expect("serialize");
        let root = unwrap_kv3_root(&back).expect("root");
        assert_eq!(root["m_count"], 7);
        assert_eq!(root["m_name"], "abc");
        assert_eq!(root["m_list"][3], "x.vtex");
        assert_eq!(root["m_nested"]["m_zero"], 0);
    }
}
