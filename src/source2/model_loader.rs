use crate::source2::vtex;
use crate::vpk::{normalize_path, VpkArchive};
use heatel::export::{export_model, ExportedModel, ModelOptions};
use heatel::{DirSource, Texture, Vpk};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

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

/// Loads a Source 2 `.vmdl_c` from the mod's VPKs, or falls back to Deadlock's base
/// `game/citadel/pak01_dir.vpk` for texture-only mods.
pub fn load_model_from_mod(
    mod_vpks: &[PathBuf],
    requested_model: Option<&str>,
    mod_textures_hint: &[String],
    deadlock_dir: Option<&Path>,
) -> Result<LoadedModel, String> {
    let mut mod_err: Option<String> = None;

    // 1. Try loading the requested `.vmdl_c` directly from the mod VPKs
    if let Some(model_path) = requested_model {
        if let Some(parent) = mod_vpks.first().and_then(|p| p.parent()) {
            let src = DirSource::new(parent);
            let mut opened: Vec<Vpk> = Vec::new();
            for p in mod_vpks {
                if let Some(fname) = p.file_name().and_then(|s| s.to_str()) {
                    if let Ok(v) = Vpk::open(&src, fname) {
                        opened.push(v);
                    }
                }
            }
            let refs: Vec<&Vpk> = opened.iter().collect();
            if !refs.is_empty() {
                let uri_fn = |vtex: &str| normalize_path(vtex);
                let opts = ModelOptions {
                    skeleton: false,
                    generator: "hellcat-rs",
                    ..ModelOptions::new(&uri_fn)
                };
                match export_model(&src, &refs, model_path, &opts) {
                    Ok(exported) => {
                        return build_loaded_model(model_path, exported, mod_vpks, deadlock_dir);
                    }
                    Err(e) => {
                        mod_err = Some(format!("Mod VPK parse failed for '{model_path}': {e}"));
                    }
                }
            }
        }
    }

    // 2. Fallback: load the hero `.vmdl_c` from Deadlock's base `pak01_dir.vpk`
    //    and apply the mod's `.vtex_c` overrides on top.
    let Some(dl_dir) = deadlock_dir else {
        return Err(mod_err.unwrap_or_else(|| {
            "No .vmdl_c in mod (texture-only mod). Set your Deadlock folder in Settings to preview on the base hero model."
                .to_string()
        }));
    };

    let citadel_dir = dl_dir.join("game").join("citadel");
    let base_src = DirSource::new(&citadel_dir);
    let base_pak = Vpk::open(&base_src, "pak01_dir.vpk").map_err(|e| {
        format!(
            "{}Base Deadlock pak01_dir.vpk open error: {e}",
            mod_err.map(|m| format!("{m} | ")).unwrap_or_default()
        )
    })?;

    let target_model = if let Some(req) = requested_model {
        req.to_string()
    } else {
        find_matching_base_model(&base_pak, mod_textures_hint).ok_or_else(|| {
            "Could not match a base hero .vmdl_c for this texture-only mod.".to_string()
        })?
    };

    let uri_fn = |vtex: &str| normalize_path(vtex);
    let opts = ModelOptions {
        skeleton: false,
        generator: "hellcat-rs",
        ..ModelOptions::new(&uri_fn)
    };
    let exported = export_model(&base_src, &[&base_pak], &target_model, &opts)
        .map_err(|e| format!("Failed parsing base model '{target_model}': {e}"))?;

    build_loaded_model(&target_model, exported, mod_vpks, Some(dl_dir))
}

fn find_matching_base_model(base_pak: &Vpk, mod_textures_hint: &[String]) -> Option<String> {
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
            .entries()
            .filter(|e| e.ext() == "vmdl_c")
            .map(|e| normalize_path(&e.path().to_string()))
            .filter(|p| {
                p.contains(&format!("/{folder}/"))
                    && !p.contains("weapon")
                    && !p.contains("prop")
                    && !p.contains("fx")
                    && !p.contains("gib")
            })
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
    mod_vpks: &[PathBuf],
    deadlock_dir: Option<&Path>,
) -> Result<LoadedModel, String> {
    let doc = gltf::Gltf::from_slice(&exported.glb)
        .map_err(|e| format!("Failed reading exported glTF: {e}"))?;
    let blob = doc
        .blob
        .as_deref()
        .ok_or_else(|| "Exported glTF missing binary buffer".to_string())?;

    // Open VPKs once for texture decoding (mod VPKs take priority over base game)
    let mod_archives: Vec<VpkArchive> = mod_vpks
        .iter()
        .filter_map(|p| VpkArchive::open(p).ok())
        .collect();
    let base_archive: Option<VpkArchive> = deadlock_dir
        .map(|d| d.join("game").join("citadel").join("pak01_dir.vpk"))
        .and_then(|p| VpkArchive::open(p).ok());

    let mut uri_to_vtex_c: HashMap<String, String> = HashMap::new();
    let mut textures: HashMap<String, LoadedTexture> = HashMap::new();

    for img_ref in &exported.textures {
        let norm_vtex = normalize_path(&img_ref.vtex);
        let vtex_c_path = if norm_vtex.ends_with("_c") {
            norm_vtex
        } else {
            format!("{norm_vtex}_c")
        };
        uri_to_vtex_c.insert(img_ref.uri.clone(), vtex_c_path.clone());

        let raw = read_from_archives(&mod_archives, &vtex_c_path)
            .or_else(|| base_archive.as_ref().and_then(|b| b.read_file(&vtex_c_path).ok()));

        if let Some(bytes) = raw {
            let decoded = Texture::parse(&bytes)
                .ok()
                .and_then(|t| img_ref.to_png(&t).ok())
                .and_then(|png| image::load_from_memory(&png).ok())
                .map(|img| {
                    let rgba = img.to_rgba8();
                    let (w, h) = (rgba.width(), rgba.height());
                    LoadedTexture {
                        width: w,
                        height: h,
                        rgba: normalize_display_rgba(rgba.into_raw()),
                    }
                })
                .or_else(|| {
                    vtex::decode_vtex(&bytes).ok().map(|d| LoadedTexture {
                        width: d.width,
                        height: d.height,
                        rgba: normalize_display_rgba(d.rgba),
                    })
                });

            if let Some(tex) = decoded {
                textures.insert(img_ref.uri.clone(), tex);
            }
        }
    }

    let mut submeshes: Vec<LoadedSubMesh> = Vec::new();
    let identity = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];

    for scene in doc.scenes() {
        for node in scene.nodes() {
            collect_node_meshes(&node, identity, blob, &uri_to_vtex_c, &mut submeshes);
        }
    }

    if submeshes.is_empty() {
        for mesh in doc.meshes() {
            extract_mesh(&mesh, identity, blob, &uri_to_vtex_c, &mut submeshes);
        }
    }

    if submeshes.is_empty() {
        return Err(format!("Model '{model_path}' contained no renderable triangles."));
    }

    // Compute world bounds for camera auto-framing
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

fn read_from_archives(archives: &[VpkArchive], path: &str) -> Option<Vec<u8>> {
    for a in archives {
        if let Ok(bytes) = a.read_file(path) {
            return Some(bytes);
        }
    }
    None
}

fn normalize_display_rgba(mut rgba: Vec<u8>) -> Vec<u8> {
    let max_a = rgba.chunks_exact(4).map(|p| p[3]).max().unwrap_or(255);
    if max_a < 8 {
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
    rgba
}

fn collect_node_meshes(
    node: &gltf::Node<'_>,
    parent_mat: [[f32; 4]; 4],
    blob: &[u8],
    uri_to_vtex_c: &HashMap<String, String>,
    out: &mut Vec<LoadedSubMesh>,
) {
    let world = mul_mat4(parent_mat, node.transform().matrix());
    if let Some(mesh) = node.mesh() {
        extract_mesh(&mesh, world, blob, uri_to_vtex_c, out);
    }
    for child in node.children() {
        collect_node_meshes(&child, world, blob, uri_to_vtex_c, out);
    }
}

fn extract_mesh(
    mesh: &gltf::Mesh<'_>,
    world: [[f32; 4]; 4],
    blob: &[u8],
    uri_to_vtex_c: &HashMap<String, String>,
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

        let pbr = mat.pbr_metallic_roughness();
        let base_color = pbr.base_color_factor();
        let texture_key = pbr.base_color_texture().and_then(|info| {
            match info.texture().source().source() {
                gltf::image::Source::Uri { uri, .. } => Some(uri.to_string()),
                gltf::image::Source::View { .. } => None,
            }
        });
        let vtex_path = texture_key
            .as_ref()
            .and_then(|u| uri_to_vtex_c.get(u).cloned());

        let clean_label = mat_name
            .rsplit('/')
            .next()
            .unwrap_or(&mat_name)
            .trim_end_matches(".vmat")
            .to_string();

        out.push(LoadedSubMesh {
            name: clean_label,
            material_name: mat_name,
            texture_key,
            vtex_path,
            base_color,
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
        let a = positions[i0];
        let b = positions[i1];
        let c = positions[i2];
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
