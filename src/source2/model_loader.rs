use crate::source2::kv3_patcher::{self, DrawCallMeta};
use crate::source2::resource::Source2Resource;
use crate::source2::vtex;
use crate::vpk::{self, normalize_path, VpkArchive};
use heatel::export::{export_model, ExportedModel, ModelOptions};
use heatel::{DirSource, Vpk};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct LoadedTexture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct LoadedSubMesh {
    pub name: String,
    pub material_name: String,
    pub texture_key: Option<String>,
    pub vtex_path: Option<String>,
    pub base_color: [f32; 4],
    /// Interleaved [px, py, pz, nx, ny, nz, u, v]
    pub vertices: Vec<f32>,
    pub indices: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct LoadedModel {
    pub model_path: String,
    pub submeshes: Vec<LoadedSubMesh>,
    pub textures: HashMap<String, LoadedTexture>,
    pub center: [f32; 3],
    pub radius: f32,
    pub min_y: f32,
    pub total_triangles: usize,
}

/// Loads a Source 2 `.vmdl_c` from Mod VPKs + Base Deadlock `pak01_dir.vpk` (mod overrides base).
/// Strips Deadlock ORM materials during `heatel` mesh export so AO/ORM packing never fails,
/// maps real `.vmat` names from KV3 draw calls, and resolves each diffuse `.vtex_c`.
pub fn load_model_from_mod(
    mod_vpks: &[PathBuf],
    requested_model: Option<&str>,
    mod_textures_hint: &[String],
    deadlock_dir: Option<&Path>,
) -> Result<LoadedModel, String> {
    let mod_archives: Vec<VpkArchive> = mod_vpks
        .iter()
        .filter_map(|p| VpkArchive::open(p).ok())
        .collect();
    let base_archive: Option<VpkArchive> = deadlock_dir
        .map(|d| d.join("game").join("citadel").join("pak01_dir.vpk"))
        .and_then(|p| VpkArchive::open(p).ok());

    let model_path = if let Some(req) = requested_model {
        normalize_path(req)
    } else if let Some(ref base) = base_archive {
        find_matching_base_model(base, mod_textures_hint).ok_or_else(|| {
            "Could not match a base hero .vmdl_c for this texture-only mod.".to_string()
        })?
    } else {
        return Err(
            "Texture-only mod: set your Deadlock folder in Settings to preview on the base hero model."
                .to_string(),
        );
    };

    let vmdl_bytes = read_merged(&mod_archives, base_archive.as_ref(), &model_path).ok_or_else(
        || format!("Could not read '{model_path}' from mod VPKs or Deadlock pak01_dir.vpk."),
    )?;

    let mut geom_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    geom_files.insert(model_path.clone(), vmdl_bytes.clone());

    let mut vmat_refs: Vec<String> = Vec::new();
    let mut visited: HashSet<String> = HashSet::new();
    let mut stack: Vec<Vec<u8>> = vec![vmdl_bytes];

    while let Some(bytes) = stack.pop() {
        let Ok(res) = Source2Resource::parse(&bytes) else {
            continue;
        };
        for raw_ref in res.parse_rerl_references(&bytes) {
            let norm = normalize_path(&raw_ref);
            if !visited.insert(norm.clone()) {
                continue;
            }
            if norm.ends_with(".vmesh") || norm.ends_with(".vmesh_c") {
                let c_path = ensure_c_suffix(&norm);
                if let Some(mb) = read_merged(&mod_archives, base_archive.as_ref(), &c_path) {
                    geom_files.insert(c_path, mb.clone());
                    stack.push(mb);
                }
            } else if norm.ends_with(".vmat") || norm.ends_with(".vmat_c") {
                let no_c = norm.trim_end_matches("_c").to_string();
                if !vmat_refs.contains(&no_c) {
                    vmat_refs.push(no_c);
                }
            }
        }
    }

    let exported = match run_heatel_on_virtual_vpk(&geom_files, &model_path) {
        Ok(exp) => exp,
        Err(err_a) => {
            let mut with_stubs = geom_files.clone();
            for vmat in &vmat_refs {
                with_stubs.insert(ensure_c_suffix(vmat), build_dummy_vmat_c(vmat));
            }
            run_heatel_on_virtual_vpk(&with_stubs, &model_path).map_err(|err_b| {
                format!("Failed parsing '{model_path}': geom-only({err_a}) | stub-vmat({err_b})")
            })?
        }
    };

    let mut draw_calls: Vec<DrawCallMeta> = Vec::new();
    for bytes in geom_files.values() {
        draw_calls.extend(kv3_patcher::extract_draw_calls(bytes));
    }

    build_loaded_model(
        &model_path,
        exported,
        &vmat_refs,
        &draw_calls,
        &mod_archives,
        base_archive.as_ref(),
    )
}

/// Collects the `.vmdl_c` and any external `.vmesh_c` files referenced by it so the KV3 patcher
/// can zero out hidden draw calls into a non-destructive Overlay VPK.
pub fn collect_patchable_model_resources(
    mod_vpks: &[PathBuf],
    deadlock_dir: Option<&Path>,
    model_path: &str,
) -> Vec<(String, Vec<u8>)> {
    let mod_archives: Vec<VpkArchive> = mod_vpks
        .iter()
        .filter_map(|p| VpkArchive::open(p).ok())
        .collect();
    let base_archive: Option<VpkArchive> = deadlock_dir
        .map(|d| d.join("game").join("citadel").join("pak01_dir.vpk"))
        .and_then(|p| VpkArchive::open(p).ok());

    let norm_model = normalize_path(model_path);
    let Some(vmdl_bytes) = read_merged(&mod_archives, base_archive.as_ref(), &norm_model) else {
        return Vec::new();
    };

    let mut out = vec![(norm_model.clone(), vmdl_bytes.clone())];
    let mut visited = HashSet::new();
    visited.insert(norm_model);
    let mut stack = vec![vmdl_bytes];

    while let Some(bytes) = stack.pop() {
        let Ok(res) = Source2Resource::parse(&bytes) else {
            continue;
        };
        for raw in res.parse_rerl_references(&bytes) {
            let norm = normalize_path(&raw);
            if norm.ends_with(".vmesh") || norm.ends_with(".vmesh_c") {
                let c_path = ensure_c_suffix(&norm);
                if visited.insert(c_path.clone()) {
                    if let Some(mb) = read_merged(&mod_archives, base_archive.as_ref(), &c_path) {
                        stack.push(mb.clone());
                        out.push((c_path, mb));
                    }
                }
            }
        }
    }
    out
}

fn run_heatel_on_virtual_vpk(
    files: &BTreeMap<String, Vec<u8>>,
    model_path: &str,
) -> Result<ExportedModel, String> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_dir =
        std::env::temp_dir().join(format!("hellcat_vmdl_{}_{}", std::process::id(), nanos));
    fs::create_dir_all(&tmp_dir).map_err(|e| format!("temp dir error: {e}"))?;

    let vpk_name = "virtual_dir.vpk";
    let vpk_path = tmp_dir.join(vpk_name);
    let result = (|| {
        vpk::write_single_file_vpk(&vpk_path, files)?;
        let src = DirSource::new(&tmp_dir);
        let pak = Vpk::open(&src, vpk_name).map_err(|e| format!("Vpk::open: {e}"))?;
        let uri_fn = |vtex: &str| normalize_path(vtex);
        let opts = ModelOptions {
            skeleton: false,
            generator: "hellcat-rs",
            ..ModelOptions::new(&uri_fn)
        };
        export_model(&src, &[&pak], model_path, &opts).map_err(|e| e.to_string())
    })();

    let _ = fs::remove_dir_all(&tmp_dir);
    result
}

fn build_dummy_vmat_c(material_name: &str) -> Vec<u8> {
    let escaped = material_name.replace('"', "");
    let kv3 = format!(
        "<!-- kv3 encoding:text:version{{e21c7f3c-8a33-41c5-9977-a76d3a32aa0d}} format:generic:version{{7412167c-06e9-4698-aff2-e63eb59037e7}} -->\n\
{{\n\
\tm_materialName = \"{escaped}\"\n\
\tm_shaderName = \"simple.vfx\"\n\
\tm_intParams = []\n\
\tm_floatParams = []\n\
\tm_vectorParams = []\n\
\tm_textureParams = []\n\
\tm_dynamicParams = []\n\
\tm_dynamicTextureParams = []\n\
\tm_intAttributes = []\n\
\tm_floatAttributes = []\n\
\tm_vectorAttributes = []\n\
\tm_stringAttributes = []\n\
}}\n"
    );
    let data = kv3.as_bytes();
    let data_size = data.len() as u32;
    let file_size = 28u32 + data_size;

    let mut out = Vec::with_capacity(file_size as usize);
    out.extend_from_slice(&file_size.to_le_bytes());
    out.extend_from_slice(&12u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(b"DATA");
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&data_size.to_le_bytes());
    out.extend_from_slice(data);
    out
}

fn ensure_c_suffix(path: &str) -> String {
    if path.ends_with("_c") {
        path.to_string()
    } else {
        format!("{path}_c")
    }
}

fn read_merged(
    mod_archives: &[VpkArchive],
    base_archive: Option<&VpkArchive>,
    path: &str,
) -> Option<Vec<u8>> {
    let norm = normalize_path(path);
    for a in mod_archives {
        if let Ok(bytes) = a.read_file(&norm) {
            return Some(bytes);
        }
    }
    base_archive.and_then(|b| b.read_file(&norm).ok())
}

fn find_matching_base_model(base_pak: &VpkArchive, mod_textures_hint: &[String]) -> Option<String> {
    let mut folders: Vec<String> = Vec::new();
    for tex in mod_textures_hint {
        let lower = normalize_path(tex);
        for marker in ["heroes_staging/", "heroes_wip/", "models/heroes/"] {
            if let Some(rest) = lower.split(marker).nth(1) {
                if let Some(hero) = rest.split('/').next() {
                    if !hero.is_empty() && !folders.iter().any(|f| f == hero) {
                        folders.push(hero.to_string());
                    }
                }
            }
        }
    }

    for folder in &folders {
        let mut candidates: Vec<String> = base_pak
            .entries
            .keys()
            .filter(|p| {
                p.ends_with(".vmdl_c")
                    && p.contains(&format!("/{folder}/"))
                    && !p.contains("weapon")
                    && !p.contains("prop")
                    && !p.contains("fx")
                    && !p.contains("gib")
            })
            .cloned()
            .collect();
        candidates.sort_by_key(|p| p.len());
        if let Some(best) = candidates.into_iter().next() {
            return Some(best);
        }
    }
    None
}

fn build_loaded_model(
    model_path: &str,
    exported: ExportedModel,
    vmat_refs: &[String],
    draw_calls: &[DrawCallMeta],
    mod_archives: &[VpkArchive],
    base_archive: Option<&VpkArchive>,
) -> Result<LoadedModel, String> {
    let doc = gltf::Gltf::from_slice(&exported.glb)
        .map_err(|e| format!("Failed reading exported glTF: {e}"))?;
    let blob = doc
        .blob
        .as_deref()
        .ok_or_else(|| "Exported glTF missing binary buffer".to_string())?;

    let mut submeshes: Vec<LoadedSubMesh> = Vec::new();
    let identity = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];

    for scene in doc.scenes() {
        for node in scene.nodes() {
            collect_node_meshes(&node, identity, blob, &mut submeshes);
        }
    }
    if submeshes.is_empty() {
        for mesh in doc.meshes() {
            extract_mesh(&mesh, identity, blob, &mut submeshes);
        }
    }
    if submeshes.is_empty() {
        return Err(format!("Model '{model_path}' contained no renderable triangles."));
    }

    // Map real `.vmat` material names from KV3 MDAT/DATA draw calls onto exported submeshes
    if !draw_calls.is_empty() {
        let submesh_count = submeshes.len();
        let mut used = vec![false; draw_calls.len()];
        for (sm_idx, sm) in submeshes.iter_mut().enumerate() {
            if sm.material_name.to_ascii_lowercase().contains(".vmat") {
                continue;
            }
            let ic = sm.indices.len();
            let matched = draw_calls
                .iter()
                .enumerate()
                .position(|(i, dc)| !used[i] && dc.index_count == ic)
                .or_else(|| {
                    if draw_calls.len() == submesh_count && !used[sm_idx] {
                        Some(sm_idx)
                    } else {
                        None
                    }
                });
            if let Some(dc_idx) = matched {
                used[dc_idx] = true;
                let mat = draw_calls[dc_idx].material.clone();
                sm.name = mat
                    .rsplit('/')
                    .next()
                    .unwrap_or(&mat)
                    .trim_end_matches(".vmat_c")
                    .trim_end_matches(".vmat")
                    .to_string();
                sm.material_name = mat;
            }
        }
    }

    // Filter out Deadlock inverted outline/jitter shells when main hero submeshes exist
    let non_outline: Vec<LoadedSubMesh> = submeshes
        .iter()
        .filter(|sm| {
            let l = sm.material_name.to_ascii_lowercase();
            !l.contains("outline") && !l.contains("jitter") && !l.contains("shadow_proxy")
        })
        .cloned()
        .collect();
    if !non_outline.is_empty() {
        submeshes = non_outline;
    }

    // Resolve each submesh's real `.vmat_c` -> diffuse `.vtex_c` from Mod VPKs + Base Deadlock VPK
    let mut textures: HashMap<String, LoadedTexture> = HashMap::new();
    for sm in &mut submeshes {
        if let Some(vtex_c) =
            resolve_diffuse_vtex(&sm.material_name, vmat_refs, mod_archives, base_archive)
        {
            if !textures.contains_key(&vtex_c) {
                if let Some(raw) = read_merged(mod_archives, base_archive, &vtex_c) {
                    if let Ok(decoded) = vtex::decode_vtex(&raw) {
                        let (w, h, rgba) = decoded.downscale_for_preview(1024);
                        let display = if decoded.alpha_max < 8 {
                            vtex::make_opaque_preview(&rgba)
                        } else {
                            rgba
                        };
                        textures.insert(
                            vtex_c.clone(),
                            LoadedTexture {
                                width: w,
                                height: h,
                                rgba: display,
                            },
                        );
                    }
                }
            }
            if textures.contains_key(&vtex_c) {
                sm.texture_key = Some(vtex_c.clone());
                sm.vtex_path = Some(vtex_c);
            }
        }
    }

    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    let mut total_triangles = 0usize;

    for sm in &submeshes {
        total_triangles += sm.indices.len() / 3;
        for v in sm.vertices.chunks_exact(8) {
            for i in 0..3 {
                min[i] = min[i].min(v[i]);
                max[i] = max[i].max(v[i]);
            }
        }
    }

    let center = [
        (min[0] + max[0]) * 0.5,
        (min[1] + max[1]) * 0.5,
        (min[2] + max[2]) * 0.5,
    ];
    let dx = max[0] - min[0];
    let dy = max[1] - min[1];
    let dz = max[2] - min[2];
    let radius = ((dx * dx + dy * dy + dz * dz).sqrt() * 0.5).max(0.1);

    Ok(LoadedModel {
        model_path: model_path.to_string(),
        submeshes,
        textures,
        center,
        radius,
        min_y: min[1],
        total_triangles,
    })
}

fn resolve_diffuse_vtex(
    mat_name: &str,
    vmat_refs: &[String],
    mod_archives: &[VpkArchive],
    base_archive: Option<&VpkArchive>,
) -> Option<String> {
    let norm_mat = normalize_path(mat_name);
    let mat_stem = norm_mat
        .rsplit('/')
        .next()
        .unwrap_or(&norm_mat)
        .trim_end_matches(".vmat_c")
        .trim_end_matches(".vmat");

    let matched_vmat = vmat_refs
        .iter()
        .find(|v| *v == &norm_mat || ensure_c_suffix(v) == norm_mat)
        .or_else(|| {
            vmat_refs.iter().find(|v| {
                let s = v.rsplit('/').next().unwrap_or(v).trim_end_matches(".vmat");
                s == mat_stem
            })
        })
        .cloned()
        .unwrap_or_else(|| norm_mat.clone());

    let vmat_c_path = if matched_vmat.ends_with(".vmat_c") {
        matched_vmat
    } else if matched_vmat.ends_with(".vmat") {
        format!("{matched_vmat}_c")
    } else {
        format!("{matched_vmat}.vmat_c")
    };

    if let Some(vmat_bytes) = read_merged(mod_archives, base_archive, &vmat_c_path) {
        if let Ok(res) = Source2Resource::parse(&vmat_bytes) {
            let mut candidates: Vec<(i32, String)> = res
                .parse_rerl_references(&vmat_bytes)
                .into_iter()
                .map(|r| normalize_path(&r))
                .filter(|r| r.ends_with(".vtex") || r.ends_with(".vtex_c"))
                .map(|r| {
                    let c = ensure_c_suffix(&r);
                    (score_diffuse_vtex(&c), c)
                })
                .filter(|(score, _)| *score > -50)
                .collect();
            candidates.sort_by(|a, b| b.0.cmp(&a.0));
            if let Some((_, best)) = candidates.into_iter().next() {
                return Some(best);
            }
        }
    }

    let part_token = mat_stem.rsplit('_').next().unwrap_or(mat_stem);
    if part_token.len() >= 3 {
        let mut best: Option<(i32, String)> = None;
        for a in mod_archives {
            for p in a
                .entries
                .keys()
                .filter(|k| k.ends_with(".vtex_c") && k.contains(part_token))
            {
                let sc = score_diffuse_vtex(p);
                if sc > 0 && best.as_ref().map(|(b, _)| sc > *b).unwrap_or(true) {
                    best = Some((sc, p.clone()));
                }
            }
        }
        if let Some((_, path)) = best {
            return Some(path);
        }
    }

    None
}

fn score_diffuse_vtex(path: &str) -> i32 {
    let fname = path.rsplit('/').next().unwrap_or(path);
    let mut score = 0;
    if fname.contains("diffuse") || fname.contains("albedo") || fname.contains("basecolor") {
        score += 100;
    }
    if fname.contains("color") && !fname.contains("altcolor") {
        score += 80;
    }
    for bad in [
        "normal", "rough", "metal", "_ao_", "_ao.", "mask", "emissive", "detail", "rim", "spec",
        "reveal", "tint", "trans", "illum", "warp", "fresnel", "ramp", "selfillum", "opacity",
        "height", "bent", "curv",
    ] {
        if fname.contains(bad) {
            score -= 120;
        }
    }
    score
}

fn collect_node_meshes(
    node: &gltf::Node<'_>,
    parent_mat: [[f32; 4]; 4],
    blob: &[u8],
    out: &mut Vec<LoadedSubMesh>,
) {
    let world = mul_mat4(parent_mat, node.transform().matrix());
    if let Some(mesh) = node.mesh() {
        extract_mesh(&mesh, world, blob, out);
    }
    for child in node.children() {
        collect_node_meshes(&child, world, blob, out);
    }
}

fn extract_mesh(
    mesh: &gltf::Mesh<'_>,
    world: [[f32; 4]; 4],
    blob: &[u8],
    out: &mut Vec<LoadedSubMesh>,
) {
    let mesh_name = mesh.name().unwrap_or("mesh");
    for (p_idx, prim) in mesh.primitives().enumerate() {
        if prim.mode() != gltf::mesh::Mode::Triangles {
            continue;
        }
        let reader = prim.reader(|_| Some(blob));
        let Some(pos_iter) = reader.read_positions() else {
            continue;
        };
        let positions: Vec<[f32; 3]> = pos_iter.map(|p| mul_point(world, p)).collect();
        if positions.is_empty() {
            continue;
        }

        let indices: Vec<u32> = reader
            .read_indices()
            .map(|r| r.into_u32().collect())
            .unwrap_or_else(|| (0..positions.len() as u32).collect());
        if indices.len() < 3 {
            continue;
        }

        let normals: Vec<[f32; 3]> = reader
            .read_normals()
            .map(|it| it.map(|n| mul_dir(world, n)).collect())
            .unwrap_or_else(|| compute_normals(&positions, &indices));

        let uvs: Vec<[f32; 2]> = reader
            .read_tex_coords(0)
            .map(|tc| tc.into_f32().collect())
            .unwrap_or_else(|| vec![[0.0, 0.0]; positions.len()]);

        let mut vertices = Vec::with_capacity(positions.len() * 8);
        for i in 0..positions.len() {
            let p = positions[i];
            let n = normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]);
            let uv = uvs.get(i).copied().unwrap_or([0.0, 0.0]);
            vertices.extend_from_slice(&[p[0], p[1], p[2], n[0], n[1], n[2], uv[0], uv[1]]);
        }

        let mat = prim.material();
        let mat_name = mat
            .name()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("{mesh_name}_{p_idx}"));

        let clean_label = mat_name
            .rsplit('/')
            .next()
            .unwrap_or(&mat_name)
            .trim_end_matches(".vmat_c")
            .trim_end_matches(".vmat")
            .to_string();

        out.push(LoadedSubMesh {
            name: clean_label,
            material_name: mat_name,
            texture_key: None,
            vtex_path: None,
            base_color: [1.0, 1.0, 1.0, 1.0],
            vertices,
            indices,
        });
    }
}

fn compute_normals(positions: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
    let mut acc = vec![[0.0f32; 3]; positions.len()];
    for tri in indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= positions.len() || i1 >= positions.len() || i2 >= positions.len() {
            continue;
        }
        let (a, b, c) = (positions[i0], positions[i1], positions[i2]);
        let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let n = [
            e1[1] * e2[2] - e1[2] * e2[1],
            e1[2] * e2[0] - e1[0] * e2[2],
            e1[0] * e2[1] - e1[1] * e2[0],
        ];
        for idx in [i0, i1, i2] {
            acc[idx][0] += n[0];
            acc[idx][1] += n[1];
            acc[idx][2] += n[2];
        }
    }
    for n in &mut acc {
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if len > 1e-6 {
            n[0] /= len;
            n[1] /= len;
            n[2] /= len;
        } else {
            *n = [0.0, 1.0, 0.0];
        }
    }
    acc
}

fn mul_mat4(a: [[f32; 4]; 4], b: [[f32; 4]; 4]) -> [[f32; 4]; 4] {
    let mut r = [[0.0f32; 4]; 4];
    for c in 0..4 {
        for row in 0..4 {
            r[c][row] = a[0][row] * b[c][0]
                + a[1][row] * b[c][1]
                + a[2][row] * b[c][2]
                + a[3][row] * b[c][3];
        }
    }
    r
}

fn mul_point(m: [[f32; 4]; 4], p: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * p[0] + m[1][0] * p[1] + m[2][0] * p[2] + m[3][0],
        m[0][1] * p[0] + m[1][1] * p[1] + m[2][1] * p[2] + m[3][1],
        m[0][2] * p[0] + m[1][2] * p[1] + m[2][2] * p[2] + m[3][2],
    ]
}

fn mul_dir(m: [[f32; 4]; 4], v: [f32; 3]) -> [f32; 3] {
    let x = m[0][0] * v[0] + m[1][0] * v[1] + m[2][0] * v[2];
    let y = m[0][1] * v[0] + m[1][1] * v[1] + m[2][1] * v[2];
    let z = m[0][2] * v[0] + m[1][2] * v[1] + m[2][2] * v[2];
    let len = (x * x + y * y + z * z).sqrt().max(1e-6);
    [x / len, y / len, z / len]
}
