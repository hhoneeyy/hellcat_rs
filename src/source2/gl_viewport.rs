use crate::source2::model_loader::LoadedModel;
use eframe::egui::{self, Color32, CornerRadius, Sense, Stroke, StrokeKind, Vec2};
use eframe::glow::{self, HasContext};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct CameraState {
    pub yaw: f32,
    pub pitch: f32,
    pub zoom: f32,
    pub pan_y: f32,
    pub auto_rotate: bool,
    pub wireframe: bool,
    pub hideout_lighting: bool,
    pub flip_v: bool,
}

impl Default for CameraState {
    fn default() -> Self {
        Self {
            yaw: 0.35,
            pitch: 0.14,
            zoom: 1.0,
            pan_y: 0.0,
            auto_rotate: false,
            wireframe: false,
            hideout_lighting: true,
            flip_v: false,
        }
    }
}

struct GpuSubMesh {
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    ebo: glow::Buffer,
    index_count: i32,
    texture_key: Option<String>,
    vtex_path: Option<String>,
    base_color: [f32; 4],
}

pub struct GlModelRenderer {
    program: glow::Program,
    white_tex: glow::Texture,
    submeshes: Vec<GpuSubMesh>,
    textures: HashMap<String, glow::Texture>,
    vtex_to_keys: HashMap<String, Vec<String>>,
    center: [f32; 3],
    radius: f32,
    pending_model: Option<LoadedModel>,
    pending_tex_updates: Vec<(String, u32, u32, Vec<u8>)>,
}

const VERT_SRC: &str = r#"#version 330 core
layout(location = 0) in vec3 a_pos;
layout(location = 1) in vec3 a_norm;
layout(location = 2) in vec2 a_uv;

uniform mat4 u_mvp;
uniform float u_flip_v;

out vec3 v_world_pos;
out vec3 v_norm;
out vec2 v_uv;

void main() {
    v_world_pos = a_pos;
    v_norm = normalize(a_norm);
    v_uv = vec2(a_uv.x, mix(a_uv.y, 1.0 - a_uv.y, u_flip_v));
    gl_Position = u_mvp * vec4(a_pos, 1.0);
}
"#;

const FRAG_SRC: &str = r#"#version 330 core
in vec3 v_world_pos;
in vec3 v_norm;
in vec2 v_uv;

uniform sampler2D u_albedo;
uniform vec4 u_base_color;
uniform vec3 u_cam_pos;
uniform float u_hideout;

out vec4 f_color;

void main() {
    vec4 tex = texture(u_albedo, v_uv);
    vec3 albedo = tex.rgb * u_base_color.rgb;

    vec3 N = normalize(v_norm);
    if (!gl_FrontFacing) N = -N;
    vec3 V = normalize(u_cam_pos - v_world_pos);

    vec3 key_dir = normalize(vec3(0.55, 0.75, 0.65));
    vec3 fill_dir = normalize(vec3(-0.7, 0.35, -0.45));

    float key_ndotl = max(dot(N, key_dir), 0.0);
    float fill_ndotl = max(dot(N, fill_dir), 0.0);
    float rim = pow(1.0 - max(dot(N, V), 0.0), 2.4);

    vec3 key_col = mix(vec3(1.0, 0.98, 0.95), vec3(1.08, 0.88, 0.68), u_hideout);
    vec3 fill_col = mix(vec3(0.45, 0.52, 0.65), vec3(0.38, 0.36, 0.48), u_hideout);
    vec3 rim_col = mix(vec3(0.70, 0.82, 1.0), vec3(0.95, 0.66, 0.36), u_hideout);
    vec3 ambient = mix(vec3(0.28, 0.30, 0.34), vec3(0.25, 0.21, 0.22), u_hideout);

    vec3 lit = albedo * (ambient + key_col * key_ndotl * 0.85 + fill_col * fill_ndotl * 0.38)
             + rim_col * rim * 0.30;

    f_color = vec4(clamp(lit, 0.0, 1.0), 1.0);
}
"#;

impl GlModelRenderer {
    pub fn new(gl: &glow::Context) -> Result<Self, String> {
        unsafe {
            let program = compile_program(gl, VERT_SRC, FRAG_SRC)?;
            let white_tex = upload_rgba_texture(gl, 1, 1, &[255, 255, 255, 255])?;
            Ok(Self {
                program,
                white_tex,
                submeshes: Vec::new(),
                textures: HashMap::new(),
                vtex_to_keys: HashMap::new(),
                center: [0.0, 0.0, 0.0],
                radius: 1.0,
                pending_model: None,
                pending_tex_updates: Vec::new(),
            })
        }
    }

    pub fn set_model(&mut self, model: LoadedModel) {
        self.pending_model = Some(model);
        self.pending_tex_updates.clear();
    }

    pub fn clear_model(&mut self) {
        self.pending_model = None;
        self.pending_tex_updates.clear();
    }

    /// Queues a live RGBA update for any submesh using `vtex_path` (e.g. while dragging color sliders).
    pub fn queue_texture_override(&mut self, vtex_path: String, w: u32, h: u32, rgba: Vec<u8>) {
        self.pending_tex_updates.retain(|(p, _, _, _)| p != &vtex_path);
        self.pending_tex_updates.push((vtex_path, w, h, rgba));
    }

    unsafe fn flush_pending(&mut self, gl: &glow::Context) {
        if let Some(model) = self.pending_model.take() {
            self.release_model_gpu(gl);
            self.center = model.center;
            self.radius = model.radius;

            for (key, tex) in &model.textures {
                if let Ok(gl_tex) = upload_rgba_texture(gl, tex.width, tex.height, &tex.rgba) {
                    self.textures.insert(key.clone(), gl_tex);
                }
            }

            for sm in &model.submeshes {
                if let (Some(vp), Some(tk)) = (&sm.vtex_path, &sm.texture_key) {
                    let entry = self.vtex_to_keys.entry(vp.clone()).or_default();
                    if !entry.contains(tk) {
                        entry.push(tk.clone());
                    }
                }

                let Ok(vao) = gl.create_vertex_array() else { continue };
                let Ok(vbo) = gl.create_buffer() else { continue };
                let Ok(ebo) = gl.create_buffer() else { continue };

                gl.bind_vertex_array(Some(vao));
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
                gl.buffer_data_u8_slice(
                    glow::ARRAY_BUFFER,
                    bytemuck::cast_slice(&sm.vertices),
                    glow::STATIC_DRAW,
                );
                gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ebo));
                gl.buffer_data_u8_slice(
                    glow::ELEMENT_ARRAY_BUFFER,
                    bytemuck::cast_slice(&sm.indices),
                    glow::STATIC_DRAW,
                );

                let stride = (8 * std::mem::size_of::<f32>()) as i32;
                gl.enable_vertex_attrib_array(0);
                gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, stride, 0);
                gl.enable_vertex_attrib_array(1);
                gl.vertex_attrib_pointer_f32(1, 3, glow::FLOAT, false, stride, 12);
                gl.enable_vertex_attrib_array(2);
                gl.vertex_attrib_pointer_f32(2, 2, glow::FLOAT, false, stride, 24);
                gl.bind_vertex_array(None);

                self.submeshes.push(GpuSubMesh {
                    vao,
                    vbo,
                    ebo,
                    index_count: sm.indices.len() as i32,
                    texture_key: sm.texture_key.clone(),
                    vtex_path: sm.vtex_path.clone(),
                    base_color: sm.base_color,
                });
            }
        }

        if !self.pending_tex_updates.is_empty() {
            let updates = std::mem::take(&mut self.pending_tex_updates);
            for (vtex_path, w, h, rgba) in updates {
                let mut target_keys: Vec<String> = self
                    .vtex_to_keys
                    .get(&vtex_path)
                    .cloned()
                    .unwrap_or_default();

                // Fallback match by filename stem if URI differed slightly
                if target_keys.is_empty() {
                    let needle = vtex_path
                        .rsplit('/')
                        .next()
                        .unwrap_or(&vtex_path)
                        .trim_end_matches("_c");
                    for sm in &self.submeshes {
                        if let Some(tk) = &sm.texture_key {
                            if tk.contains(needle) && !target_keys.contains(tk) {
                                target_keys.push(tk.clone());
                            }
                        }
                    }
                }

                for key in target_keys {
                    if let Some(&old) = self.textures.get(&key) {
                        gl.delete_texture(old);
                    }
                    if let Ok(new_tex) = upload_rgba_texture(gl, w, h, &rgba) {
                        self.textures.insert(key, new_tex);
                    }
                }
            }
        }
    }

    unsafe fn release_model_gpu(&mut self, gl: &glow::Context) {
        for sm in self.submeshes.drain(..) {
            gl.delete_vertex_array(sm.vao);
            gl.delete_buffer(sm.vbo);
            gl.delete_buffer(sm.ebo);
        }
        for (_, tex) in self.textures.drain() {
            gl.delete_texture(tex);
        }
        self.vtex_to_keys.clear();
    }

    pub unsafe fn paint(
        &mut self,
        gl: &glow::Context,
        aspect: f32,
        cam: &CameraState,
        hidden_indices: &HashSet<usize>,
    ) {
        self.flush_pending(gl);
        if self.submeshes.is_empty() {
            return;
        }

        let dist = (self.radius * 2.55) / cam.zoom.max(0.2);
        let target = [
            self.center[0],
            self.center[1] + cam.pan_y * self.radius,
            self.center[2],
        ];
        let eye = [
            target[0] + dist * cam.pitch.cos() * cam.yaw.sin(),
            target[1] + dist * cam.pitch.sin(),
            target[2] + dist * cam.pitch.cos() * cam.yaw.cos(),
        ];

        let view = look_at(eye, target, [0.0, 1.0, 0.0]);
        let near = (self.radius * 0.02).max(0.01);
        let far = (self.radius * 40.0).max(50.0);
        let proj = perspective(40.0_f32.to_radians(), aspect.max(0.1), near, far);
        let mvp = mat4_mul(proj, view);

        gl.enable(glow::DEPTH_TEST);
        gl.depth_func(glow::LESS);
        gl.depth_mask(true);
        gl.clear_depth_f32(1.0);
        gl.clear(glow::DEPTH_BUFFER_BIT);
        gl.disable(glow::CULL_FACE);

        if cam.wireframe {
            gl.polygon_mode(glow::FRONT_AND_BACK, glow::LINE);
        } else {
            gl.polygon_mode(glow::FRONT_AND_BACK, glow::FILL);
        }

        gl.use_program(Some(self.program));
        if let Some(loc) = gl.get_uniform_location(self.program, "u_mvp") {
            gl.uniform_matrix_4_f32_slice(Some(&loc), false, &mvp);
        }
        if let Some(loc) = gl.get_uniform_location(self.program, "u_cam_pos") {
            gl.uniform_3_f32(Some(&loc), eye[0], eye[1], eye[2]);
        }
        if let Some(loc) = gl.get_uniform_location(self.program, "u_hideout") {
            gl.uniform_1_f32(Some(&loc), if cam.hideout_lighting { 1.0 } else { 0.0 });
        }
        if let Some(loc) = gl.get_uniform_location(self.program, "u_flip_v") {
            gl.uniform_1_f32(Some(&loc), if cam.flip_v { 1.0 } else { 0.0 });
        }
        if let Some(loc) = gl.get_uniform_location(self.program, "u_albedo") {
            gl.uniform_1_i32(Some(&loc), 0);
        }

        let base_loc = gl.get_uniform_location(self.program, "u_base_color");

        gl.active_texture(glow::TEXTURE0);
        for (idx, sm) in self.submeshes.iter().enumerate() {
            if hidden_indices.contains(&idx) {
                continue;
            }
            let tex = sm
                .texture_key
                .as_ref()
                .and_then(|k| self.textures.get(k).copied())
                .unwrap_or(self.white_tex);
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            if let Some(ref loc) = base_loc {
                gl.uniform_4_f32(
                    Some(loc),
                    sm.base_color[0],
                    sm.base_color[1],
                    sm.base_color[2],
                    sm.base_color[3],
                );
            }
            gl.bind_vertex_array(Some(sm.vao));
            gl.draw_elements(glow::TRIANGLES, sm.index_count, glow::UNSIGNED_INT, 0);
        }

        gl.bind_vertex_array(None);
        gl.bind_texture(glow::TEXTURE_2D, None);
        gl.polygon_mode(glow::FRONT_AND_BACK, glow::FILL);
        gl.disable(glow::DEPTH_TEST);
    }

    pub fn has_geometry(&self) -> bool {
        !self.submeshes.is_empty() || self.pending_model.is_some()
    }
}

pub fn draw_gl_viewport(
    ui: &mut egui::Ui,
    renderer: &Arc<Mutex<GlModelRenderer>>,
    cam: &mut CameraState,
    hidden_indices: &HashSet<usize>,
    header_text: &str,
    empty_hint: Option<&str>,
    size: Vec2,
) {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());

    if response.dragged_by(egui::PointerButton::Primary) {
        let d = response.drag_delta();
        cam.yaw -= d.x * 0.01;
        cam.pitch = (cam.pitch + d.y * 0.01).clamp(-1.35, 1.35);
        cam.auto_rotate = false;
    }
    if response.dragged_by(egui::PointerButton::Secondary)
        || response.dragged_by(egui::PointerButton::Middle)
    {
        let d = response.drag_delta();
        cam.pan_y = (cam.pan_y + d.y * 0.004).clamp(-1.5, 1.5);
    }
    if response.hovered() {
        let scroll = ui.input(|i| i.raw_scroll_delta.y);
        if scroll.abs() > 0.01 {
            cam.zoom = (cam.zoom * (1.0 + scroll * 0.0015)).clamp(0.25, 6.0);
        }
    }

    if cam.auto_rotate {
        let dt = ui.input(|i| i.stable_dt).min(0.05);
        cam.yaw += dt * 0.55;
        ui.ctx().request_repaint();
    }

    let bg = if cam.hideout_lighting {
        Color32::from_rgb(24, 21, 23)
    } else {
        Color32::from_rgb(29, 32, 38)
    };
    ui.painter().rect_filled(rect, CornerRadius::same(8), bg);

    let cam_snapshot = cam.clone();
    let hidden_snapshot = hidden_indices.clone();
    let renderer_clone = Arc::clone(renderer);
    let aspect = (rect.width() / rect.height().max(1.0)).max(0.1);

    let cb = egui::PaintCallback {
        rect,
        callback: Arc::new(eframe::egui_glow::CallbackFn::new(move |_info, painter| {
            if let Ok(mut guard) = renderer_clone.lock() {
                unsafe {
                    guard.paint(painter.gl(), aspect, &cam_snapshot, &hidden_snapshot);
                }
            }
        })),
    };
    ui.painter().add(cb);

    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(8),
        Stroke::new(1.0_f32, Color32::from_rgb(65, 65, 75)),
        StrokeKind::Inside,
    );
    ui.painter().text(
        rect.left_top() + Vec2::new(10.0, 10.0),
        egui::Align2::LEFT_TOP,
        header_text,
        egui::FontId::proportional(12.0),
        Color32::from_rgba_unmultiplied(235, 230, 220, 215),
    );

    if let Some(hint) = empty_hint {
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            hint,
            egui::FontId::proportional(14.0),
            Color32::from_rgba_unmultiplied(215, 210, 200, 190),
        );
    }
}

unsafe fn compile_program(
    gl: &glow::Context,
    vert_src: &str,
    frag_src: &str,
) -> Result<glow::Program, String> {
    let program = gl.create_program().map_err(|e| e.to_string())?;
    let vs = compile_shader(gl, glow::VERTEX_SHADER, vert_src)?;
    let fs = compile_shader(gl, glow::FRAGMENT_SHADER, frag_src)?;
    gl.attach_shader(program, vs);
    gl.attach_shader(program, fs);
    gl.link_program(program);
    let ok = gl.get_program_link_status(program);
    let log = gl.get_program_info_log(program);
    gl.delete_shader(vs);
    gl.delete_shader(fs);
    if !ok {
        return Err(format!("GL program link failed: {log}"));
    }
    Ok(program)
}

unsafe fn compile_shader(
    gl: &glow::Context,
    kind: u32,
    src: &str,
) -> Result<glow::Shader, String> {
    let shader = gl.create_shader(kind).map_err(|e| e.to_string())?;
    gl.shader_source(shader, src);
    gl.compile_shader(shader);
    if !gl.get_shader_compile_status(shader) {
        let log = gl.get_shader_info_log(shader);
        gl.delete_shader(shader);
        return Err(format!("GL shader compile failed: {log}"));
    }
    Ok(shader)
}

unsafe fn upload_rgba_texture(
    gl: &glow::Context,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<glow::Texture, String> {
    let tex = gl.create_texture().map_err(|e| e.to_string())?;
    gl.bind_texture(glow::TEXTURE_2D, Some(tex));
    gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::REPEAT as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::REPEAT as i32);
    gl.tex_parameter_i32(
        glow::TEXTURE_2D,
        glow::TEXTURE_MIN_FILTER,
        glow::LINEAR_MIPMAP_LINEAR as i32,
    );
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
    gl.tex_image_2d(
        glow::TEXTURE_2D,
        0,
        glow::RGBA8 as i32,
        width as i32,
        height as i32,
        0,
        glow::RGBA,
        glow::UNSIGNED_BYTE,
        glow::PixelUnpackData::Slice(Some(rgba)),
    );
    gl.generate_mipmap(glow::TEXTURE_2D);
    gl.bind_texture(glow::TEXTURE_2D, None);
    Ok(tex)
}

fn perspective(fov_y: f32, aspect: f32, near: f32, far: f32) -> [f32; 16] {
    let f = 1.0 / (fov_y * 0.5).tan();
    let nf = 1.0 / (near - far);
    [
        f / aspect, 0.0, 0.0, 0.0,
        0.0, f, 0.0, 0.0,
        0.0, 0.0, (far + near) * nf, -1.0,
        0.0, 0.0, 2.0 * far * near * nf, 0.0,
    ]
}

fn look_at(eye: [f32; 3], center: [f32; 3], up: [f32; 3]) -> [f32; 16] {
    let f = norm([center[0] - eye[0], center[1] - eye[1], center[2] - eye[2]]);
    let s = norm(cross(f, up));
    let u = cross(s, f);
    [
        s[0], u[0], -f[0], 0.0,
        s[1], u[1], -f[1], 0.0,
        s[2], u[2], -f[2], 0.0,
        -dot(s, eye), -dot(u, eye), dot(f, eye), 1.0,
    ]
}

fn mat4_mul(a: [f32; 16], b: [f32; 16]) -> [f32; 16] {
    let mut r = [0.0f32; 16];
    for c in 0..4 {
        for row in 0..4 {
            r[c * 4 + row] = a[row] * b[c * 4]
                + a[4 + row] * b[c * 4 + 1]
                + a[8 + row] * b[c * 4 + 2]
                + a[12 + row] * b[c * 4 + 3];
        }
    }
    r
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn norm(v: [f32; 3]) -> [f32; 3] {
    let l = dot(v, v).sqrt().max(1e-6);
    [v[0] / l, v[1] / l, v[2] / l]
}
