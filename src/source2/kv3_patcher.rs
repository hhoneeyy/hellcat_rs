use crate::source2::resource::Source2Resource;
use crate::vpk::normalize_path;
use serde_json::Value;
use std::collections::HashSet;

const KV3_TEXT_HEADER: &str = "<!-- kv3 encoding:text:version{e21c7f3c-8a33-41c5-9977-a76d3a32aa0d} format:generic:version{7412167c-06e9-4698-aff2-e63eb59037e7} -->\n";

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
/// `.vmdl_c` (`MDAT`) or `.vmesh_c` (`DATA`), re-encodes that metadata block as Source 2 KV3 text,
/// self-verifies via `heatel::kv3::decode`, and preserves all binary blocks (`MBUF`, `PHYS`, etc.) verbatim.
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
                        let root_val = unwrap_kv3_root(&json).unwrap_or(&json);
                        let encoded = encode_kv3_text(root_val);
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

fn encode_kv3_text(root: &Value) -> Vec<u8> {
    let mut out = String::from(KV3_TEXT_HEADER);
    write_kv3_value(root, 0, &mut out);
    out.push('\n');
    out.into_bytes()
}

fn write_kv3_value(val: &Value, indent: usize, out: &mut String) {
    match val {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => {
            if looks_like_resource_path(s) {
                out.push_str("resource:");
            }
            write_quoted_string(s, out);
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                out.push_str("[]");
                return;
            }
            let simple = arr.iter().all(|v| v.is_number() || v.is_boolean() || v.is_null());
            if simple {
                out.push_str("[ ");
                for (i, item) in arr.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    write_kv3_value(item, indent, out);
                }
                out.push_str(" ]");
            } else {
                out.push_str("[\n");
                for item in arr {
                    push_indent(indent + 1, out);
                    write_kv3_value(item, indent + 1, out);
                    out.push_str(",\n");
                }
                push_indent(indent, out);
                out.push(']');
            }
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            for (k, v) in map {
                push_indent(indent + 1, out);
                if is_bare_key(k) {
                    out.push_str(k);
                } else {
                    write_quoted_string(k, out);
                }
                out.push_str(" = ");
                write_kv3_value(v, indent + 1, out);
                out.push('\n');
            }
            push_indent(indent, out);
            out.push('}');
        }
    }
}

fn push_indent(level: usize, out: &mut String) {
    for _ in 0..level {
        out.push('\t');
    }
}

fn is_bare_key(k: &str) -> bool {
    let mut chars = k.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn write_quoted_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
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
    fn roundtrip_kv3_text_with_heatel() {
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
        let encoded = encode_kv3_text(&sample);
        let decoded = heatel::kv3::decode(&encoded).expect("heatel must decode our kv3 text");
        let back = serde_json::to_value(&decoded).expect("serialize");
        let root = unwrap_kv3_root(&back).expect("root");
        let calls = &root["m_sceneObjects"][0]["m_drawCalls"];
        assert_eq!(calls[0]["m_nIndexCount"], 1234);
        assert_eq!(
            calls[0]["m_material"],
            "models/heroes_wip/werewolf/materials/werewolf_hoodie.vmat"
        );
    }
}
