use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Vec2};
use std::collections::HashSet;

#[derive(Debug, Clone)]
pub struct Viewport3DState {
    pub yaw: f32,
    pub pitch: f32,
    pub zoom: f32,
    pub auto_rotate: bool,
    pub wireframe: bool,
    pub hideout_bg: bool,
    pub cloth_physics: bool,
    pub time: f32,
}

impl Default for Viewport3DState {
    fn default() -> Self {
        Self {
            yaw: 0.45,
            pitch: 0.22,
            zoom: 1.0,
            auto_rotate: true,
            wireframe: false,
            hideout_bg: true,
            cloth_physics: true,
            time: 0.0,
        }
    }
}

#[derive(Clone, Copy)]
struct Vec3(f32, f32, f32);

impl Vec3 {
    fn add(self, o: Self) -> Self {
        Self(self.0 + o.0, self.1 + o.1, self.2 + o.2)
    }
    fn sub(self, o: Self) -> Self {
        Self(self.0 - o.0, self.1 - o.1, self.2 - o.2)
    }
    fn dot(self, o: Self) -> f32 {
        self.0 * o.0 + self.1 * o.1 + self.2 * o.2
    }
    fn cross(self, o: Self) -> Self {
        Self(
            self.1 * o.2 - self.2 * o.1,
            self.2 * o.0 - self.0 * o.2,
            self.0 * o.1 - self.1 * o.0,
        )
    }
    fn norm(self) -> Self {
        let l = (self.0 * self.0 + self.1 * self.1 + self.2 * self.2)
            .sqrt()
            .max(1e-6);
        Self(self.0 / l, self.1 / l, self.2 / l)
    }
}

struct QuadFace {
    verts: [Vec3; 4],
    base_color: [f32; 3],
    part: &'static str,
}

pub fn draw_viewport_3d(
    ui: &mut egui::Ui,
    state: &mut Viewport3DState,
    hero_label: &str,
    accent_rgb: [f32; 3],
    hidden_parts: &HashSet<String>,
    size: Vec2,
) {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());

    if response.dragged() {
        let delta = response.drag_delta();
        state.yaw += delta.x * 0.012;
        state.pitch = (state.pitch + delta.y * 0.01).clamp(-1.1, 1.1);
        state.auto_rotate = false;
    }

    if response.hovered() {
        let scroll = ui.input(|i| i.raw_scroll_delta.y);
        if scroll.abs() > 0.01 {
            state.zoom = (state.zoom + scroll * 0.0015).clamp(0.55, 2.2);
        }
    }

    let dt = ui.input(|i| i.stable_dt).min(0.05);
    state.time += dt;
    if state.auto_rotate {
        state.yaw += dt * 0.55;
    }
    if state.auto_rotate || state.cloth_physics {
        ui.ctx().request_repaint();
    }

    let painter = ui.painter_at(rect);

    // Backdrop: Hideout warm occult interior vs Studio neutral backdrop
    let bg_color = if state.hideout_bg {
        Color32::from_rgb(26, 22, 24)
    } else {
        Color32::from_rgb(30, 33, 39)
    };
    painter.rect_filled(rect, CornerRadius::same(8), bg_color);

    // Subtle radial spotlight glow behind hero
    let center = rect.center() + Vec2::new(0.0, rect.height() * 0.04);
    let glow_color = if state.hideout_bg {
        Color32::from_rgba_unmultiplied(195, 130, 65, 24)
    } else {
        Color32::from_rgba_unmultiplied(140, 170, 220, 22)
    };
    painter.circle_filled(center, rect.height() * 0.36, glow_color);

    // Build stylized hero rig geometry + animated cloth cape
    let mut faces: Vec<QuadFace> = Vec::new();
    let coat_col = accent_rgb;
    let body_col = [0.22, 0.24, 0.29];
    let head_col = [0.85, 0.76, 0.68];
    let weapon_col = [0.55, 0.58, 0.64];

    if !hidden_parts.contains("Head") {
        add_box(&mut faces, Vec3(0.0, 1.18, 0.0), Vec3(0.26, 0.30, 0.26), head_col, "Head");
    }
    if !hidden_parts.contains("Torso") {
        add_box(&mut faces, Vec3(0.0, 0.62, 0.0), Vec3(0.46, 0.62, 0.26), coat_col, "Torso");
    }
    if !hidden_parts.contains("Shoulders") {
        add_box(&mut faces, Vec3(-0.34, 0.80, 0.0), Vec3(0.20, 0.22, 0.24), coat_col, "Shoulders");
        add_box(&mut faces, Vec3(0.34, 0.80, 0.0), Vec3(0.20, 0.22, 0.24), coat_col, "Shoulders");
    }
    if !hidden_parts.contains("Arms") {
        add_box(&mut faces, Vec3(-0.36, 0.45, 0.04), Vec3(0.14, 0.52, 0.14), body_col, "Arms");
        add_box(&mut faces, Vec3(0.36, 0.48, 0.14), Vec3(0.14, 0.50, 0.14), body_col, "Arms");
    }
    if !hidden_parts.contains("Weapon") {
        add_box(&mut faces, Vec3(0.42, 0.36, 0.45), Vec3(0.10, 0.14, 0.58), weapon_col, "Weapon");
    }
    if !hidden_parts.contains("Legs") {
        add_box(&mut faces, Vec3(-0.14, -0.10, 0.0), Vec3(0.18, 0.74, 0.20), body_col, "Legs");
        add_box(&mut faces, Vec3(0.14, -0.10, 0.0), Vec3(0.18, 0.74, 0.20), body_col, "Legs");
    }
    if !hidden_parts.contains("Cloth / Cape") {
        add_cloth_cape(&mut faces, state.cloth_physics, state.time, coat_col);
    }

    // Draw floor turntable grid
    draw_turntable_grid(&painter, rect, state);

    // Transform & depth-sort faces
    let key_light = if state.hideout_bg {
        Vec3(0.55, 0.72, 0.42).norm()
    } else {
        Vec3(0.35, 0.85, 0.55).norm()
    };
    let rim_light = Vec3(-0.6, 0.4, -0.7).norm();
    let cam_dist = 4.2 / state.zoom;
    let scale = rect.height().min(rect.width()) * 0.78;

    let mut projected: Vec<(f32, Vec<Pos2>, Color32)> = Vec::with_capacity(faces.len());

    for face in &faces {
        let mut t_verts = [Vec3(0.0, 0.0, 0.0); 4];
        for (i, v) in face.verts.iter().enumerate() {
            t_verts[i] = rotate_point(*v, state.yaw, state.pitch);
        }

        let e1 = t_verts[1].sub(t_verts[0]);
        let e2 = t_verts[2].sub(t_verts[0]);
        let normal = e1.cross(e2).norm();

        // Back-face cull for solid parts (keep double-sided for cloth)
        if face.part != "Cloth / Cape" && normal.2 < -0.05 && !state.wireframe {
            continue;
        }

        let avg_z = (t_verts[0].2 + t_verts[1].2 + t_verts[2].2 + t_verts[3].2) * 0.25;
        let pts: Vec<Pos2> = t_verts
            .iter()
            .map(|v| project_point(*v, cam_dist, scale, center))
            .collect();

        // Deadlock-inspired shading: warm key light + cool studio fill + strong rim light
        let n_used = if normal.2 < 0.0 {
            Vec3(-normal.0, -normal.1, -normal.2)
        } else {
            normal
        };
        let ndl = n_used.dot(key_light).max(0.0);
        let rim = (1.0 - n_used.2.abs()).powf(2.2) * n_used.dot(rim_light).max(0.25);
        let ambient = if state.hideout_bg { 0.30 } else { 0.38 };
        let lit = (ambient + ndl * 0.72).clamp(0.0, 1.15);

        let rim_tint = if state.hideout_bg {
            [0.95, 0.68, 0.38]
        } else {
            [0.75, 0.88, 1.0]
        };

        let r = ((face.base_color[0] * lit + rim_tint[0] * rim * 0.45).clamp(0.0, 1.0) * 255.0) as u8;
        let g = ((face.base_color[1] * lit + rim_tint[1] * rim * 0.45).clamp(0.0, 1.0) * 255.0) as u8;
        let b = ((face.base_color[2] * lit + rim_tint[2] * rim * 0.45).clamp(0.0, 1.0) * 255.0) as u8;

        projected.push((avg_z, pts, Color32::from_rgb(r, g, b)));
    }

    // Painter's algorithm: farthest first
    projected.sort_by(|a, b| a.0.total_cmp(&b.0));

    let ink_stroke = Stroke::new(1.15, Color32::from_rgba_unmultiplied(15, 14, 18, 220));
    let wire_stroke = Stroke::new(1.1, Color32::from_rgb(100, 220, 255));

    for (_, pts, fill) in projected {
        if state.wireframe {
            painter.add(Shape::convex_polygon(
                pts,
                Color32::from_rgba_unmultiplied(fill.r(), fill.g(), fill.b(), 65),
                wire_stroke,
            ));
        } else {
            painter.add(Shape::convex_polygon(pts, fill, ink_stroke));
        }
    }

    // Viewport HUD overlay text
    painter.rect_stroke(
        rect,
        CornerRadius::same(8),
        Stroke::new(1.0, Color32::from_rgb(65, 65, 75)),
        StrokeKind::Inside,
    );
    painter.text(
        rect.left_top() + Vec2::new(10.0, 10.0),
        egui::Align2::LEFT_TOP,
        format!(
            "{}  |  {}  |  Drag to orbit · Scroll to zoom",
            hero_label,
            if state.hideout_bg { "Hideout Lighting" } else { "Studio Lamps" }
        ),
        egui::FontId::proportional(12.0),
        Color32::from_rgba_unmultiplied(235, 230, 220, 20
