use crate::classifier;
use crate::deadlock;
use crate::gamebanana::{
    self, GameBananaClient, GbFile, GbModDetail, GbModSummary, OneClickRequest,
};
use crate::models::{
    all_hero_names, LauncherTheme, LibraryState, ModCategory, ModEntry, ModKind, ModPreset,
    VpkSummary,
};
use crate::source2::gl_viewport::{draw_gl_viewport, CameraState, GlModelRenderer};
use crate::source2::kv3_patcher;
use crate::source2::model_loader::{self, LoadedModel};
use crate::source2::resource::Source2Resource;
use crate::source2::vtex::{
    apply_color_adjust, decode_vtex, encode_vtex_rgba8888, make_opaque_preview, parse_hex_rgb,
    ColorAdjustParams, DecodedTexture,
};
use crate::vpk::{self, VpkArchive};
use eframe::egui::{
    self, Color32, ColorImage, CornerRadius, Margin, Rect, RichText, Stroke, TextureHandle, Vec2,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Locker,
    Browse,
    Customize,
    Conflicts,
    Configs,
    Settings,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LockerFilter {
    All,
    Hero(String),
    Sounds,
    Interface,
    Configs,
    Other,
}

#[derive(Debug, Clone)]
struct SubMeshUiInfo {
    name: String,
    material_name: String,
    vtex_path: Option<String>,
    triangles: usize,
}

enum BgMessage {
    SubfeedLoaded(Result<Vec<GbModSummary>, String>),
    ProfileLoaded(Result<GbModDetail, String>),
    ThumbLoaded { url: String, rgba: Vec<u8>, w: usize, h: usize },
    ModInstalled(Result<ModEntry, String>),
    UpdatesChecked(Vec<(String, u64)>),
    ModelLoaded { mod_id: String, result: Result<LoadedModel, String> },
    Status(String),
}

pub struct HellcatApp {
    data_dir: PathBuf,
    mods_dir: PathBuf,
    overlays_dir: PathBuf,
    cfg_backups_dir: PathBuf,

    state: LibraryState,
    active_tab: ActiveTab,
    status_banner: String,
    status_is_error: bool,
    busy_count: usize,
    confirm_wipe_addons: bool,

    // Locker
    locker_filter: LockerFilter,
    locker_search: String,
    new_preset_name: String,

    // GameBanana Browser
    gb_section: String,
    gb_sort: String,
    gb_search: String,
    gb_page: u32,
    gb_results: Vec<GbModSummary>,
    gb_selected_detail: Option<GbModDetail>,
    gb_selected_files: HashSet<u64>,
    gb_thumbs: HashMap<String, TextureHandle>,
    gb_thumbs_requested: HashSet<String>,

    // Preview & Customize
    gl_renderer: Option<Arc<Mutex<GlModelRenderer>>>,
    camera: CameraState,
    custom_mod_id: Option<String>,
    custom_selected_model: Option<String>,
    custom_model_loading: bool,
    custom_model_error: Option<String>,
    custom_model_label: String,
    custom_total_tris: usize,
    custom_submeshes: Vec<SubMeshUiInfo>,
    custom_hidden_submeshes: HashSet<usize>,
    custom_rerl_refs: Vec<String>,

    custom_selected_tex_path: Option<String>,
    custom_decoded_tex: Option<DecodedTexture>,
    custom_preview_src: Option<(u32, u32, Vec<u8>)>,
    custom_show_alpha: bool,
    custom_tex_error: Option<String>,
    custom_preview_handle: Option<TextureHandle>,
    custom_color_params: ColorAdjustParams,
    custom_params_dirty: bool,
    custom_staged_overrides: BTreeMap<String, Vec<u8>>,

    tx: Sender<BgMessage>,
    rx: Receiver<BgMessage>,
}

impl HellcatApp {
    pub fn new(cc: &eframe::CreationContext<'_>, pending_one_click: Option<OneClickRequest>) -> Self {
        let data_dir = resolve_data_dir();
        let mods_dir = data_dir.join("mods");
        let overlays_dir = data_dir.join("overlays");
        let cfg_backups_dir = data_dir.join("cfg_backups");

        let _ = fs::create_dir_all(&mods_dir);
        let _ = fs::create_dir_all(&overlays_dir);
        let _ = fs::create_dir_all(&cfg_backups_dir);

        let state_path = data_dir.join("library.json");
        let mut state: LibraryState = fs::read_to_string(&state_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        heal_portable_mod_paths(&mut state.mods, &mods_dir);
        apply_theme(&cc.egui_ctx, state.settings.theme);

        let gl_renderer = cc
            .gl
            .as_ref()
            .and_then(|gl| GlModelRenderer::new(gl).ok())
            .map(|r| Arc::new(Mutex::new(r)));

        let (tx, rx) = mpsc::channel();
        let initial_banner = match &state.settings.deadlock_dir {
            Some(p) => format!("Deadlock detected at {}", p.display()),
            None => "Deadlock directory not auto-detected — configure it in Settings.".to_string(),
        };

        let mut camera = CameraState::default();
        camera.hideout_lighting = state.settings.hideout_backdrop;

        let mut app = Self {
            data_dir,
            mods_dir,
            overlays_dir,
            cfg_backups_dir,
            state,
            active_tab: ActiveTab::Locker,
            status_banner: initial_banner,
            status_is_error: false,
            busy_count: 0,
            confirm_wipe_addons: false,
            locker_filter: LockerFilter::All,
            locker_search: String::new(),
            new_preset_name: String::new(),
            gb_section: "Mod".to_string(),
            gb_sort: "new".to_string(),
            gb_search: String::new(),
            gb_page: 1,
            gb_results: Vec::new(),
            gb_selected_detail: None,
            gb_selected_files: HashSet::new(),
            gb_thumbs: HashMap::new(),
            gb_thumbs_requested: HashSet::new(),
            gl_renderer,
            camera,
            custom_mod_id: None,
            custom_selected_model: None,
            custom_model_loading: false,
            custom_model_error: None,
            custom_model_label: String::new(),
            custom_total_tris: 0,
            custom_submeshes: Vec::new(),
            custom_hidden_submeshes: HashSet::new(),
            custom_rerl_refs: Vec::new(),
            custom_selected_tex_path: None,
            custom_decoded_tex: None,
            custom_preview_src: None,
            custom_show_alpha: false,
            custom_tex_error: None,
            custom_preview_handle: None,
            custom_color_params: ColorAdjustParams::default(),
            custom_params_dirty: false,
            custom_staged_overrides: BTreeMap::new(),
            tx,
            rx,
        };

        if let Some(req) = pending_one_click {
            app.handle_one_click(req);
        }

        app
    }

    fn save_state(&self) {
        let path = self.data_dir.join("library.json");
        if let Ok(json) = serde_json::to_string_pretty(&self.state) {
            let _ = fs::write(path, json);
        }
    }

    fn set_status(&mut self, msg: impl Into<String>, is_error: bool) {
        self.status_banner = msg.into();
        self.status_is_error = is_error;
    }

    fn handle_one_click(&mut self, req: OneClickRequest) {
        let tx = self.tx.clone();
        let mods_dir = self.mods_dir.clone();
        self.busy_count += 1;
        self.set_status(format!("Installing 1-click mod #{} from GameBanana...", req.id), false);

        std::thread::spawn(move || {
            let client = GameBananaClient::new();
            let detail = if req.id > 0 {
                client.fetch_profile(&req.model, req.id).ok()
            } else {
                None
            };
            let title = detail
                .as_ref()
                .map(|d| d.name.clone())
                .unwrap_or_else(|| format!("GameBanana Mod {}", req.id));
            let author = detail
                .as_ref()
                .map(|d| d.submitter.name.clone())
                .unwrap_or_else(|| "Unknown".to_string());
            let allow_customize = detail.as_ref().map(|d| d.allows_customize()).unwrap_or(true);
            let updated_ts = detail.as_ref().map(|d| d.effective_updated()).unwrap_or(0);
            let profile_url = detail.as_ref().map(|d| d.profile_url.clone());

            let mod_id = make_mod_id(&title);
            let dest = mods_dir.join(&mod_id);
            let res = client
                .download_and_extract(&req.download_url, "oneclick.zip", &dest)
                .and_then(|files| {
                    build_mod_entry(
                        mod_id,
                        title,
                        author,
                        files,
                        Some(req.model),
                        if req.id > 0 { Some(req.id) } else { None },
                        profile_url,
                        updated_ts,
                        allow_customize,
                    )
                });
            let _ = tx.send(BgMessage::ModInstalled(res));
        });
    }

    fn poll_background(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                BgMessage::SubfeedLoaded(res) => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    match res {
                        Ok(records) => {
                            let count = records.len();
                            self.gb_results = records;
                            self.set_status(format!("Loaded {count} mods from GameBanana."), false);
                        }
                        Err(e) => self.set_status(e, true),
                    }
                }
                BgMessage::ProfileLoaded(res) => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    match res {
                        Ok(detail) => {
                            self.gb_selected_files.clear();
                            if let Some(first) = detail.files.first() {
                                self.gb_selected_files.insert(first.id);
                            }
                            self.gb_selected_detail = Some(detail);
                        }
                        Err(e) => self.set_status(e, true),
                    }
                }
                BgMessage::ThumbLoaded { url, rgba, w, h } => {
                    let img = ColorImage::from_rgba_unmultiplied([w, h], &rgba);
                    let handle = ctx.load_texture(format!("gb_thumb_{url}"), img, Default::default());
                    self.gb_thumbs.insert(url, handle);
                }
                BgMessage::ModInstalled(res) => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    match res {
                        Ok(entry) => {
                            let name = entry.name.clone();
                            if let Some(gb_id) = entry.gb_id {
                                if let Some(existing) =
                                    self.state.mods.iter_mut().find(|m| m.gb_id == Some(gb_id))
                                {
                                    let was_enabled = existing.enabled;
                                    let had_overlay = existing.has_overlay;
                                    *existing = entry;
                                    existing.enabled = was_enabled;
                                    existing.has_overlay = had_overlay;
                                    self.save_state();
                                    self.set_status(format!("Updated '{name}' successfully."), false);
                                    continue;
                                }
                            }
                            self.state.mods.push(entry);
                            self.save_state();
                            self.set_status(format!("Installed '{name}' into Locker."), false);
                        }
                        Err(e) => self.set_status(e, true),
                    }
                }
                BgMessage::UpdatesChecked(updates) => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    let mut found = 0usize;
                    for (mod_id, remote_ts) in updates {
                        if let Some(m) = self.state.mods.iter_mut().find(|m| m.id == mod_id) {
                            if remote_ts > m.gb_updated_ts {
                                m.gb_update_available = Some(remote_ts);
                                found += 1;
                            } else {
                                m.gb_update_available = None;
                            }
                        }
                    }
                    self.save_state();
                    self.set_status(
                        if found > 0 {
                            format!("{found} mod update(s) available from GameBanana!")
                        } else {
                            "All GameBanana mods are up to date.".to_string()
                        },
                        false,
                    );
                }
                BgMessage::ModelLoaded { mod_id, result } => {
                    self.busy_count = self.busy_count.saturating_sub(1);
                    if self.custom_mod_id.as_deref() != Some(mod_id.as_str()) {
                        continue;
                    }
                    self.custom_model_loading = false;
                    match result {
                        Ok(model) => {
                            self.custom_model_error = None;
                            self.custom_model_label = model.model_path.clone();
                            self.custom_total_tris = model.total_triangles;
                            self.custom_submeshes = model
                                .submeshes
                                .iter()
                                .map(|s| SubMeshUiInfo {
                                    name: s.name.clone(),
                                    material_name: s.material_name.clone(),
                                    vtex_path: s.vtex_path.clone(),
                                    triangles: s.indices.len() / 3,
                                })
                                .collect();
                            self.custom_hidden_submeshes.clear();
                            if let Some(m) = self.state.mods.iter().find(|m| m.id == mod_id) {
                                for (i, sm) in self.custom_submeshes.iter().enumerate() {
                                    if m.hidden_parts.contains(&sm.material_name)
                                        || m.hidden_parts.contains(&sm.name)
                                    {
                                        self.custom_hidden_submeshes.insert(i);
                                    }
                                }
                            }
                            self.camera.zoom = 1.0;
                            self.camera.pan_y = 0.0;

                            if let Some(ref gl_r) = self.gl_renderer {
                                if let Ok(mut guard) = gl_r.lock() {
                                    guard.set_model(model);
                                }
                            }
                            self.set_status(
                                format!(
                                    "Loaded 3D model '{}' ({} part(s), {} triangles).",
                                    self.custom_model_label,
                                    self.custom_submeshes.len(),
                                    self.custom_total_tris
                                ),
                                false,
                            );
                            ctx.request_repaint();
                        }
                        Err(e) => {
                            self.custom_model_error = Some(e.clone());
                            self.custom_submeshes.clear();
                            self.set_status(e, true);
                        }
                    }
                }
                BgMessage::Status(s) => self.set_status(s, false),
            }
        }
    }

    fn fetch_gb_subfeed(&mut self) {
        let tx = self.tx.clone();
        let section = self.gb_section.clone();
        let sort = self.gb_sort.clone();
        let search = self.gb_search.clone();
        let page = self.gb_page;
        self.busy_count += 1;
        self.set_status("Fetching Deadlock mods from GameBanana...", false);

        std::thread::spawn(move || {
            let client = GameBananaClient::new();
            let res = client.fetch_subfeed(&section, &sort, &search, page);
            let _ = tx.send(BgMessage::SubfeedLoaded(res));
        });
    }

    fn fetch_gb_profile(&mut self, model: String, id: u64) {
        let tx = self.tx.clone();
        self.busy_count += 1;
        std::thread::spawn(move || {
            let client = GameBananaClient::new();
            let res = client.fetch_profile(&model, id);
            let _ = tx.send(BgMessage::ProfileLoaded(res));
        });
    }

    fn request_thumbnail(&mut self, url: String) {
        if self.gb_thumbs.contains_key(&url) || self.gb_thumbs_requested.contains(&url) {
            return;
        }
        self.gb_thumbs_requested.insert(url.clone());
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let client = GameBananaClient::new();
            if let Ok(bytes) = client.fetch_image_bytes(&url) {
                if let Ok(img) = image::load_from_memory(&bytes) {
                    let resized = img.thumbnail(320, 200).to_rgba8();
                    let (w, h) = (resized.width() as usize, resized.height() as usize);
                    let _ = tx.send(BgMessage::ThumbLoaded {
                        url,
                        rgba: resized.into_raw(),
                        w,
                        h,
                    });
                }
            }
        });
    }

    fn install_selected_gb_files(&mut self, detail: &GbModDetail, chosen: Vec<GbFile>) {
        if chosen.is_empty() {
            self.set_status("Select at least one file to download.", true);
            return;
        }
        let tx = self.tx.clone();
        let mods_dir = self.mods_dir.clone();
        let title = detail.name.clone();
        let author = detail.submitter.name.clone();
        let gb_id = detail.id;
        let profile_url = detail.profile_url.clone();
        let updated_ts = detail.effective_updated();
        let allow_customize = detail.allows_customize();

        self.busy_count += 1;
        self.set_status(format!("Downloading '{}' ({} file(s))...", title, chosen.len()), false);

        std::thread::spawn(move || {
            let client = GameBananaClient::new();
            let mod_id = make_mod_id(&title);
            let dest = mods_dir.join(&mod_id);
            let mut extracted_all = Vec::new();
            for f in &chosen {
                if f.contains_exe {
                    let _ = tx.send(BgMessage::Status(format!(
                        "Note: '{}' flagged executables; only .vpk/.cfg will be extracted.",
                        f.filename
                    )));
                }
                match client.download_and_extract(&f.download_url, &f.filename, &dest) {
                    Ok(paths) => extracted_all.extend(paths),
                    Err(e) => {
                        let _ = tx.send(BgMessage::ModInstalled(Err(e)));
                        return;
                    }
                }
            }

            let entry = build_mod_entry(
                mod_id,
                title,
                author,
                extracted_all,
                Some("Mod".to_string()),
                Some(gb_id),
                Some(profile_url),
                updated_ts,
                allow_customize,
            );
            let _ = tx.send(BgMessage::ModInstalled(entry));
        });
    }

    fn import_local_mod(&mut self) {
        let picked = rfd::FileDialog::new()
            .set_title("Import Deadlock Mod (.vpk, .zip, .7z, .cfg)")
            .add_filter("Deadlock Mods", &["vpk", "zip", "7z", "cfg", "txt"])
            .pick_files();

        let Some(files) = picked else {
            return;
        };

        let mut installed = 0usize;
        for src in files {
            let title = src
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Local Mod")
                .to_string();
            let mod_id = make_mod_id(&title);
            let dest = self.mods_dir.join(&mod_id);
            match gamebanana::extract_mod_file(&src, &dest).and_then(|extracted| {
                build_mod_entry(
                    mod_id,
                    title.clone(),
                    "Local Import".to_string(),
                    extracted,
                    None,
                    None,
                    None,
                    0,
                    true,
                )
            }) {
                Ok(entry) => {
                    self.state.mods.push(entry);
                    installed += 1;
                }
                Err(e) => {
                    self.set_status(format!("Failed importing '{}': {e}", src.display()), true);
                    return;
                }
            }
        }

        if installed > 0 {
            self.save_state();
            self.set_status(format!("Imported {installed} local mod(s) into Locker."), false);
        }
    }

    fn check_all_updates(&mut self) {
        let targets: Vec<(String, String, u64)> = self
            .state
            .mods
            .iter()
            .filter_map(|m| {
                let id = m.gb_id?;
                let model = m.gb_model.clone().unwrap_or_else(|| "Mod".to_string());
                Some((m.id.clone(), model, id))
            })
            .collect();

        if targets.is_empty() {
            self.set_status("No GameBanana-linked mods to check.", false);
            return;
        }

        let tx = self.tx.clone();
        self.busy_count += 1;
        self.set_status(format!("Checking {} GameBanana mod(s) for updates...", targets.len()), false);

        std::thread::spawn(move || {
            let client = GameBananaClient::new();
            let mut results = Vec::new();
            for (mod_id, model, gb_id) in targets {
                if let Ok(profile) = client.fetch_profile(&model, gb_id) {
                    results.push((mod_id, profile.effective_updated()));
                }
            }
            let _ = tx.send(BgMessage::UpdatesChecked(results));
        });
    }

    fn deploy_now(&mut self) -> bool {
        let Some(deadlock_dir) = self.state.settings.deadlock_dir.clone() else {
            self.set_status("Set your Deadlock installation folder in Settings first.", true);
            return false;
        };
        if !deadlock::is_valid_deadlock_dir(&deadlock_dir) {
            self.set_status("Configured Deadlock folder is missing game/citadel/gameinfo.gi.", true);
            return false;
        }

        match deadlock::deploy_mods(
            &deadlock_dir,
            &self.state.mods,
            &self.overlays_dir,
            &self.cfg_backups_dir,
        ) {
            Ok(report) => {
                let mut msg = format!(
                    "Deployed {} pak(s), {} overlay(s), {} cfg(s) (restored {} cfg).",
                    report.deployed_paks,
                    report.deployed_overlays,
                    report.deployed_cfgs,
                    report.restored_cfgs
                );
                if !report.warnings.is_empty() {
                    msg.push_str(&format!(" Warnings: {}", report.warnings.join(" | ")));
                }
                self.set_status(msg, false);
                true
            }
            Err(e) => {
                self.set_status(e, true);
                false
            }
        }
    }

    fn launch_game(&mut self, modded: bool) {
        let Some(deadlock_dir) = self.state.settings.deadlock_dir.clone() else {
            self.set_status("Set your Deadlock folder in Settings before launching.", true);
            return;
        };

        if modded && self.state.settings.auto_deploy_on_launch && !self.deploy_now() {
            return;
        }

        match deadlock::launch_deadlock(&deadlock_dir, modded) {
            Ok(msg) => self.set_status(msg, false),
            Err(e) => self.set_status(e, true),
        }
    }

    fn open_mod_in_customizer(&mut self, mod_id: String, ctx: &egui::Context) {
        self.custom_mod_id = Some(mod_id.clone());
        self.custom_selected_tex_path = None;
        self.custom_decoded_tex = None;
        self.custom_preview_src = None;
        self.custom_tex_error = None;
        self.custom_preview_handle = None;
        self.custom_staged_overrides.clear();
        self.custom_color_params = ColorAdjustParams::default();
        self.custom_rerl_refs.clear();
        self.custom_submeshes.clear();
        self.custom_hidden_submeshes.clear();
        self.custom_model_error = None;

        if let Some(ref gl_r) = self.gl_renderer {
            if let Ok(mut guard) = gl_r.lock() {
                guard.clear_model();
            }
        }

        if let Some(m) = self.state.mods.iter().find(|m| m.id == mod_id).cloned() {
            let chosen_mdl = pick_primary_model(&m.summary.model_files);
            self.custom_selected_model = chosen_mdl.clone();

            if let Some(ref mdl) = chosen_mdl {
                if let Some(bytes) = read_entry_from_mod(&m, mdl) {
                    if let Ok(res) = Source2Resource::parse(&bytes) {
                        self.custom_rerl_refs = res.parse_rerl_references(&bytes);
                    }
                }
            }

            self.spawn_model_load(&m, chosen_mdl);

            let preferred_tex = m
                .summary
                .texture_files
                .iter()
                .find(|p| p.contains("diffuse") || p.contains("color") || p.contains("albedo"))
                .or_else(|| m.summary.texture_files.first())
                .cloned();

            if let Some(tex_path) = preferred_tex {
                self.load_texture_for_customizer(&m, &tex_path, ctx);
            }
        }

        self.active_tab = ActiveTab::Customize;
    }

    fn spawn_model_load(&mut self, mod_entry: &ModEntry, requested_model: Option<String>) {
        self.custom_model_loading = true;
        self.custom_model_error = None;
        self.busy_count += 1;

        let tx = self.tx.clone();
        let mod_id = mod_entry.id.clone();
        let vpks = mod_entry.files.clone();
        let tex_hints = mod_entry.summary.texture_files.clone();
        let dl_dir = self.state.settings.deadlock_dir.clone();

        self.set_status("Loading Source 2 3D model...", false);
        std::thread::spawn(move || {
            let result = model_loader::load_model_from_mod(
                &vpks,
                requested_model.as_deref(),
                &tex_hints,
                dl_dir.as_deref(),
            );
            let _ = tx.send(BgMessage::ModelLoaded { mod_id, result });
        });
    }

    fn load_texture_for_customizer(
        &mut self,
        mod_entry: &ModEntry,
        tex_path: &str,
        ctx: &egui::Context,
    ) {
        self.custom_selected_tex_path = Some(tex_path.to_string());
        self.custom_color_params = ColorAdjustParams::default();
        self.custom_tex_error = None;

        let raw = if let Some(staged) = self.custom_staged_overrides.get(tex_path) {
            Some(staged.clone())
        } else {
            read_entry_from_mod(mod_entry, tex_path)
        };

        match raw {
            Some(bytes) => match decode_vtex(&bytes) {
                Ok(decoded) => {
                    self.custom_preview_src = Some(decoded.downscale_for_preview(512));
                    self.custom_decoded_tex = Some(decoded);
                    self.refresh_custom_preview_texture(ctx);
                }
                Err(e) => {
                    self.custom_decoded_tex = None;
                    self.custom_preview_src = None;
                    self.custom_preview_handle = None;
                    self.custom_tex_error = Some(e);
                }
            },
            None => {
                self.custom_decoded_tex = None;
                self.custom_preview_src = None;
                self.custom_preview_handle = None;
                self.custom_tex_error = Some("Could not read texture bytes from VPK.".to_string());
            }
        }
    }

    fn refresh_custom_preview_texture(&mut self, ctx: &egui::Context) {
        let Some((w, h, ref src_rgba)) = self.custom_preview_src else {
            return;
        };
        let adjusted = apply_color_adjust(src_rgba, &self.custom_color_params);
        let display_rgba = if self.custom_show_alpha {
            adjusted.clone()
        } else {
            make_opaque_preview(&adjusted)
        };

        let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &display_rgba);
        self.custom_preview_handle =
            Some(ctx.load_texture("custom_vtex_preview", img, Default::default()));
        self.custom_params_dirty = false;

        if let (Some(tex_path), Some(ref gl_r)) = (&self.custom_selected_tex_path, &self.gl_renderer) {
            if let Ok(mut guard) = gl_r.lock() {
                guard.queue_texture_override(tex_path.clone(), w, h, make_opaque_preview(&adjusted));
            }
        }
    }

    fn stage_current_texture_override(&mut self) {
        let Some(tex_path) = self.custom_selected_tex_path.clone() else {
            return;
        };
        let Some(ref decoded) = self.custom_decoded_tex else {
            return;
        };
        let adjusted = apply_color_adjust(&decoded.rgba, &self.custom_color_params);
        match encode_vtex_rgba8888(decoded.width as u16, decoded.height as u16, &adjusted) {
            Ok(encoded) => {
                self.custom_staged_overrides.insert(tex_path.clone(), encoded);
                self.set_status(
                    format!(
                        "Staged full-res {}×{} texture override: {tex_path}",
                        decoded.width, decoded.height
                    ),
                    false,
                );
            }
            Err(e) => self.set_status(e, true),
        }
    }

    fn build_overlay_files(
        &mut self,
        mod_id: &str,
    ) -> Result<(BTreeMap<String, Vec<u8>>, usize, usize, Vec<String>), String> {
        let hidden_materials: HashSet<String> = self
            .custom_hidden_submeshes
            .iter()
            .filter_map(|&i| self.custom_submeshes.get(i))
            .map(|sm| sm.material_name.clone())
            .collect();

        let mut overlay_files = self.custom_staged_overrides.clone();
        let tex_count = overlay_files.len();
        let mut hidden_calls = 0usize;

        if !hidden_materials.is_empty() && !self.custom_model_label.is_empty() {
            let mod_vpks: Vec<PathBuf> = self
                .state
                .mods
                .iter()
                .find(|m| m.id == mod_id)
                .map(|m| m.files.clone())
                .unwrap_or_default();
            let dl_dir = self.state.settings.deadlock_dir.clone();
            let resources = model_loader::collect_patchable_model_resources(
                &mod_vpks,
                dl_dir.as_deref(),
                &self.custom_model_label,
            );

            for (res_path, raw_bytes) in resources {
                let (patched, count) =
                    kv3_patcher::patch_model_hide_materials(&raw_bytes, &hidden_materials)
                        .map_err(|e| format!("Failed patching '{res_path}': {e}"))?;
                if count > 0 {
                    overlay_files.insert(res_path, patched);
                    hidden_calls += count;
                }
            }
        }

        if overlay_files.is_empty() {
            return Err(
                "Uncheck at least one Model Part to remove or stage a texture edit first."
                    .to_string(),
            );
        }

        Ok((
            overlay_files,
            tex_count,
            hidden_calls,
            hidden_materials.into_iter().collect(),
        ))
    }

    fn save_overlay_vpk(&mut self) {
        let Some(mod_id) = self.custom_mod_id.clone() else {
            return;
        };
        let (overlay_files, tex_count, hidden_calls, hidden_list) =
            match self.build_overlay_files(&mod_id) {
                Ok(v) => v,
                Err(e) => {
                    self.set_status(e, true);
                    return;
                }
            };

        let overlay_path = self.overlays_dir.join(format!("{mod_id}_overlay.vpk"));
        match vpk::write_single_file_vpk(&overlay_path, &overlay_files) {
            Ok(()) => {
                if let Some(m) = self.state.mods.iter_mut().find(|m| m.id == mod_id) {
                    m.has_overlay = true;
                    m.hidden_parts = hidden_list;
                }
                self.save_state();
                self.set_status(
                    format!(
                        "Saved Overlay VPK ({tex_count} tex, {hidden_calls} removed draw call(s)). Click 'Deploy Mods' to apply!"
                    ),
                    false,
                );
            }
            Err(e) => self.set_status(e, true),
        }
    }

    fn export_custom_vpk(&mut self, merge_with_original: bool) {
        let Some(mod_id) = self.custom_mod_id.clone() else {
            return;
        };
        let (overlay_files, tex_count, hidden_calls, _) = match self.build_overlay_files(&mod_id) {
            Ok(v) => v,
            Err(e) => {
                self.set_status(e, true);
                return;
            }
        };

        let (mod_name, mod_vpks) = self
            .state
            .mods
            .iter()
            .find(|m| m.id == mod_id)
            .map(|m| (m.name.clone(), m.files.clone()))
            .unwrap_or_else(|| ("custom_mod".to_string(), Vec::new()));

        let default_name = if merge_with_original {
            format!("{mod_name}_custom_dir.vpk")
        } else {
            format!("{mod_name}_overlay_dir.vpk")
        };

        let Some(out_path) = rfd::FileDialog::new()
            .set_title(if merge_with_original {
                "Export Standalone Merged VPK"
            } else {
                "Export Overlay VPK"
            })
            .set_file_name(&default_name)
            .add_filter("Valve Pak", &["vpk"])
            .save_file()
        else {
            return;
        };

        let final_files = if merge_with_original {
            let mut merged = BTreeMap::new();
            for vpk_path in &mod_vpks {
                if let Ok(archive) = VpkArchive::open(vpk_path) {
                    for path in archive.list_files() {
                        if let Ok(bytes) = archive.read_file(&path) {
                            merged.insert(path, bytes);
                        }
                    }
                }
            }
            for (path, bytes) in overlay_files {
                merged.insert(path, bytes);
            }
            merged
        } else {
            overlay_files
        };

        match vpk::write_single_file_vpk(&out_path, &final_files) {
            Ok(()) => self.set_status(
                format!(
                    "Exported {} ({} files; {tex_count} edited tex, {hidden_calls} removed part draw call(s)).",
                    out_path.display(),
                    final_files.len()
                ),
                false,
            ),
            Err(e) => self.set_status(format!("Export failed: {e}"), true),
        }
    }

    fn delete_overlay_vpk(&mut self, mod_id: &str) {
        let overlay_path = self.overlays_dir.join(format!("{mod_id}_overlay.vpk"));
        let _ = fs::remove_file(&overlay_path);
        if let Some(m) = self.state.mods.iter_mut().find(|m| m.id == mod_id) {
            m.has_overlay = false;
            m.hidden_parts.clear();
        }
        self.custom_staged_overrides.clear();
        self.custom_hidden_submeshes.clear();
        self.save_state();
        self.set_status("Removed Overlay VPK; original mod untouched.", false);
    }

    fn change_data_dir(&mut self, new_dir: PathBuf, portable_relative: bool) {
        if new_dir == self.data_dir {
            self.set_status("Already using that data folder.", false);
            return;
        }
        if new_dir.starts_with(&self.data_dir) {
            self.set_status(
                "New data folder cannot be inside the current data folder.",
                true,
            );
            return;
        }

        if let Err(e) = fs::create_dir_all(&new_dir) {
            self.set_status(format!("Failed creating folder: {e}"), true);
            return;
        }

        for sub in ["mods", "overlays", "cfg_backups"] {
            let src = self.data_dir.join(sub);
            let dst = new_dir.join(sub);
            if src.is_dir() {
                if let Err(e) = copy_dir_recursive(&src, &dst) {
                    self.set_status(format!("Failed copying '{sub}': {e}"), true);
                    return;
                }
            } else {
                let _ = fs::create_dir_all(&dst);
            }
        }

        let old_dir = self.data_dir.clone();
        for m in &mut self.state.mods {
            for f in &mut m.files {
                if let Ok(rel) = f.strip_prefix(&old_dir) {
                    *f = new_dir.join(rel);
                }
            }
        }

        if let Some(ptr_file) = portable_pointer_path() {
            if portable_relative {
                let _ = fs::write(&ptr_file, "./hellcat_data");
            } else if new_dir == default_os_data_dir() {
                let _ = fs::remove_file(&ptr_file);
            } else {
                let _ = fs::write(&ptr_file, new_dir.display().to_string());
            }
        }

        self.data_dir = new_dir.clone();
        self.mods_dir = new_dir.join("mods");
        self.overlays_dir = new_dir.join("overlays");
        self.cfg_backups_dir = new_dir.join("cfg_backups");
        self.save_state();

        self.set_status(
            format!(
                "Switched data folder to {} (copied existing mods & overlays).",
                self.data_dir.display()
            ),
            false,
        );
    }

    fn clean_orphaned_cache(&mut self) {
        let mut removed_items = 0usize;
        let mut freed_bytes = 0u64;

        if let Ok(entries) = fs::read_dir(std::env::temp_dir()) {
            for entry in entries.flatten() {
                let p = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if p.is_dir() && name.starts_with("hellcat_vmdl_") {
                    freed_bytes += dir_size_bytes(&p);
                    if fs::remove_dir_all(&p).is_ok() {
                        removed_items += 1;
                    }
                }
            }
        }

        let active_ids: HashSet<&str> = self.state.mods.iter().map(|m| m.id.as_str()).collect();
        if let Ok(entries) = fs::read_dir(&self.mods_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if p.is_dir() && !active_ids.contains(name.as_str()) {
                    freed_bytes += dir_size_bytes(&p);
                    if fs::remove_dir_all(&p).is_ok() {
                        removed_items += 1;
                    }
                }
            }
        }

        if let Ok(entries) = fs::read_dir(&self.overlays_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let mod_id = name.strip_suffix("_overlay.vpk").unwrap_or("");
                    if mod_id.is_empty() || !active_ids.contains(mod_id) {
                        freed_bytes += p.metadata().map(|m| m.len()).unwrap_or(0);
                        if fs::remove_file(&p).is_ok() {
                            removed_items += 1;
                        }
                    }
                }
            }
        }

        let freed_mb = freed_bytes as f64 / (1024.0 * 1024.0);
        self.set_status(
            format!("Cleaned {removed_items} orphaned/temp item(s) ({freed_mb:.2} MB freed)."),
            false,
        );
    }
}
impl eframe::App for HellcatApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_background(ctx);
        if self.busy_count > 0 {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }

        egui::TopBottomPanel::top("top_bar")
            .frame(egui::Frame::side_top_panel(&ctx.style()).inner_margin(Margin::symmetric(14, 10)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("HELLCAT-RS")
                            .strong()
                            .size(19.0)
                            .color(theme_accent(self.state.settings.theme)),
                    );
                    ui.separator();

                    let conflicts_count = deadlock::scan_conflicts(&self.state.mods).len();
                    let tabs = [
                        (ActiveTab::Locker, format!("Locker ({})", self.state.mods.len())),
                        (ActiveTab::Browse, "GameBanana".to_string()),
                        (ActiveTab::Customize, "Preview & Customize".to_string()),
                        (
                            ActiveTab::Conflicts,
                            if conflicts_count > 0 {
                                format!("Conflicts ({conflicts_count})")
                            } else {
                                "Conflicts".to_string()
                            },
                        ),
                        (ActiveTab::Configs, "Configs".to_string()),
                        (ActiveTab::Settings, "Settings".to_string()),
                    ];

                    for (tab, label) in tabs {
                        let selected = self.active_tab == tab;
                        if ui.selectable_label(selected, RichText::new(label).size(14.0)).clicked() {
                            self.active_tab = tab;
                            if tab == ActiveTab::Browse && self.gb_results.is_empty() {
                                self.fetch_gb_subfeed();
                            }
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let accent = theme_accent(self.state.settings.theme);
                        if ui
                            .add(
                                egui::Button::new(RichText::new("▶ Play Modded").strong().color(Color32::WHITE))
                                    .fill(accent),
                            )
                            .clicked()
                        {
                            self.launch_game(true);
                        }
                        if ui.button("Play Vanilla").clicked() {
                            self.launch_game(false);
                        }
                        if ui.button("Deploy Mods").clicked() {
                            self.deploy_now();
                        }
                    });
                });
            });

        egui::TopBottomPanel::bottom("status_bar")
            .frame(egui::Frame::side_top_panel(&ctx.style()).inner_margin(Margin::symmetric(14, 6)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if self.busy_count > 0 {
                        ui.spinner();
                    }
                    let color = if self.status_is_error {
                        Color32::from_rgb(245, 110, 110)
                    } else {
                        ui.visuals().text_color()
                    };
                    ui.label(RichText::new(&self.status_banner).color(color));
                });
            });

        egui::CentralPanel::default().show(ctx, |ui| match self.active_tab {
            ActiveTab::Locker => self.ui_locker(ui, ctx),
            ActiveTab::Browse => self.ui_browse(ui),
            ActiveTab::Customize => self.ui_customize(ui, ctx),
            ActiveTab::Conflicts => self.ui_conflicts(ui),
            ActiveTab::Configs => self.ui_configs(ui),
            ActiveTab::Settings => self.ui_settings(ui, ctx),
        });
    }
}

impl HellcatApp {
    fn ui_locker(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::SidePanel::left("locker_rail")
            .exact_width(210.0)
            .show_inside(ui, |ui| {
                ui.heading("Categories");
                ui.add_space(4.0);
                for (f, lbl) in [
                    (LockerFilter::All, "All Mods"),
                    (LockerFilter::Sounds, "Sounds"),
                    (LockerFilter::Interface, "Interface / HUD"),
                    (LockerFilter::Configs, "Loose Configs"),
                    (LockerFilter::Other, "Other"),
                ] {
                    if ui.selectable_label(self.locker_filter == f, lbl).clicked() {
                        self.locker_filter = f;
                    }
                }

                ui.separator();
                ui.heading("Heroes");
                egui::ScrollArea::vertical().id_salt("hero_rail_scroll").show(ui, |ui| {
                    let mut heroes: Vec<String> =
                        all_hero_names().into_iter().map(|s| s.to_string()).collect();
                    for m in &self.state.mods {
                        if let ModCategory::HeroSkin(h) = &m.category {
                            if !heroes.contains(h) {
                                heroes.push(h.clone());
                            }
                        }
                    }
                    heroes.sort();

                    for hero in heroes {
                        let count = self
                            .state
                            .mods
                            .iter()
                            .filter(|m| matches!(&m.category, ModCategory::HeroSkin(h) if h == &hero))
                            .count();
                        let label = if count > 0 {
                            format!("{hero} ({count})")
                        } else {
                            hero.clone()
                        };
                        let filter = LockerFilter::Hero(hero);
                        if ui.selectable_label(self.locker_filter == filter, label).clicked() {
                            self.locker_filter = filter;
                        }
                    }
                });
            });

        egui::CentralPanel::default().show_inside(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("+ Import Local Mod (.vpk/.zip/.7z/.cfg)").clicked() {
                    self.import_local_mod();
                }
                if ui.button("↻ Check GameBanana Updates").clicked() {
                    self.check_all_updates();
                }
                ui.separator();
                ui.label("Search:");
                ui.text_edit_singleline(&mut self.locker_search);
            });

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Presets:").strong());
                let mut preset_to_apply: Option<ModPreset> = None;
                let mut preset_to_delete: Option<usize> = None;
                for (i, preset) in self.state.presets.iter().enumerate() {
                    if ui.button(&preset.name).clicked() {
                        preset_to_apply = Some(preset.clone());
                    }
                    if ui.small_button("×").clicked() {
                        preset_to_delete = Some(i);
                    }
                }
                if let Some(p) = preset_to_apply {
                    let enabled_set: HashSet<&str> =
                        p.enabled_mod_ids.iter().map(|s| s.as_str()).collect();
                    for m in &mut self.state.mods {
                        m.enabled = enabled_set.contains(m.id.as_str());
                    }
                    let order_map: HashMap<&str, usize> = p
                        .load_order_ids
                        .iter()
                        .enumerate()
                        .map(|(i, id)| (id.as_str(), i))
                        .collect();
                    self.state
                        .mods
                        .sort_by_key(|m| order_map.get(m.id.as_str()).copied().unwrap_or(usize::MAX));
                    self.save_state();
                    self.set_status(format!("Loaded preset '{}'.", p.name), false);
                }
                if let Some(idx) = preset_to_delete {
                    self.state.presets.remove(idx);
                    self.save_state();
                }

                ui.add(
                    egui::TextEdit::singleline(&mut self.new_preset_name)
                        .hint_text("New preset name...")
                        .desired_width(140.0),
                );
                if ui.button("Save Preset").clicked() && !self.new_preset_name.trim().is_empty() {
                    let preset = ModPreset {
                        name: self.new_preset_name.trim().to_string(),
                        enabled_mod_ids: self
                            .state
                            .mods
                            .iter()
                            .filter(|m| m.enabled)
                            .map(|m| m.id.clone())
                            .collect(),
                        load_order_ids: self.state.mods.iter().map(|m| m.id.clone()).collect(),
                    };
                    self.state.presets.retain(|p| p.name != preset.name);
                    self.state.presets.push(preset);
                    self.new_preset_name.clear();
                    self.save_state();
                    self.set_status("Saved mod loadout preset.", false);
                }
            });

            ui.separator();

            if self.state.mods.is_empty() {
                ui.vertical_centered(|ui| {
                    ui.add_space(60.0);
                    ui.heading("Your Locker is empty");
                    ui.label("Import a local .vpk/.zip/.7z/.cfg or browse Deadlock mods on the GameBanana tab.");
                });
                return;
            }

            enum RowAction {
                Toggle(usize),
                MoveUp(usize),
                MoveDown(usize),
                Customize(String),
                Delete(usize),
                OpenUrl(String),
                UpdateGb(String, u64),
            }

            let mut action: Option<RowAction> = None;
            let search_lower = self.locker_search.trim().to_ascii_lowercase();
            let total_mods = self.state.mods.len();

            egui::ScrollArea::vertical().id_salt("locker_mods_scroll").show(ui, |ui| {
                for (idx, m) in self.state.mods.iter().enumerate() {
                    let filter_match = match &self.locker_filter {
                        LockerFilter::All => true,
                        LockerFilter::Hero(h) => matches!(&m.category, ModCategory::HeroSkin(mh) if mh == h),
                        LockerFilter::Sounds => m.category == ModCategory::Sound,
                        LockerFilter::Interface => m.category == ModCategory::Interface,
                        LockerFilter::Configs => m.kind == ModKind::Config,
                        LockerFilter::Other => m.category == ModCategory::Other,
                    };
                    if !filter_match {
                        continue;
                    }
                    if !search_lower.is_empty()
                        && !m.name.to_ascii_lowercase().contains(&search_lower)
                        && !m.author.to_ascii_lowercase().contains(&search_lower)
                    {
                        continue;
                    }

                    egui::Frame::group(ui.style())
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let mut enabled = m.enabled;
                                if ui.checkbox(&mut enabled, "").changed() {
                                    action = Some(RowAction::Toggle(idx));
                                }

                                ui.vertical(|ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(RichText::new(format!("#{:02}", idx + 1)).weak().monospace());
                                        ui.label(RichText::new(&m.name).strong().size(15.0));
                                        ui.label(
                                            RichText::new(format!("[{}]", m.category.badge()))
                                                .small()
                                                .color(theme_accent(self.state.settings.theme)),
                                        );
                                        if m.has_overlay {
                                            ui.label(
                                                RichText::new("[Custom Overlay]")
                                                    .small()
                                                    .color(Color32::from_rgb(120, 215, 165)),
                                            );
                                        }
                                        if !m.summary.risky_vdata_files.is_empty() {
                                            ui.label(
                                                RichText::new("⚠ Global .vdata_c (may break after patches)")
                                                    .small()
                                                    .color(Color32::from_rgb(245, 185, 70)),
                                            );
                                        }
                                        if m.gb_update_available.is_some()
                                            && ui.small_button("⬆ Update Available").clicked()
                                        {
                                            if let Some(gb_id) = m.gb_id {
                                                action = Some(RowAction::UpdateGb(
                                                    m.gb_model.clone().unwrap_or_else(|| "Mod".to_string()),
                                                    gb_id,
                                                ));
                                            }
                                        }
                                    });

                                    ui.label(
                                        RichText::new(format!(
                                            "By {}  ·  {} file(s)  ·  {} model(s), {} texture(s), {} sound(s)",
                                            m.author,
                                            m.files.len(),
                                            m.summary.model_files.len(),
                                            m.summary.texture_files.len(),
                                            m.summary.sound_files
                                        ))
                                        .small()
                                        .weak(),
                                    );
                                });

                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.button("Delete").clicked() {
                                        action = Some(RowAction::Delete(idx));
                                    }
                                    if m.kind == ModKind::Vpk {
                                        let resp =
                                            ui.add_enabled(m.allow_customize, egui::Button::new("Customize"));
                                        if resp.clicked() {
                                            action = Some(RowAction::Customize(m.id.clone()));
                                        }
                                        if !m.allow_customize {
                                            resp.on_disabled_hover_text(
                                                "Disabled per GameBanana author license terms.",
                                            );
                                        }
                                    }
                                    if let Some(url) = &m.gb_url {
                                        if ui.button("Web").clicked() {
                                            action = Some(RowAction::OpenUrl(url.clone()));
                                        }
                                    }
                                    if ui.add_enabled(idx + 1 < total_mods, egui::Button::new("▼")).clicked() {
                                        action = Some(RowAction::MoveDown(idx));
                                    }
                                    if ui.add_enabled(idx > 0, egui::Button::new("▲")).clicked() {
                                        action = Some(RowAction::MoveUp(idx));
                                    }
                                });
                            });
                        });
                    ui.add_space(4.0);
                }
            });

            if let Some(act) = action {
                match act {
                    RowAction::Toggle(i) => {
                        self.state.mods[i].enabled = !self.state.mods[i].enabled;
                        self.save_state();
                    }
                    RowAction::MoveUp(i) if i > 0 => {
                        self.state.mods.swap(i, i - 1);
                        self.save_state();
                    }
                    RowAction::MoveDown(i) if i + 1 < self.state.mods.len() => {
                        self.state.mods.swap(i, i + 1);
                        self.save_state();
                    }
                    RowAction::Customize(id) => self.open_mod_in_customizer(id, ctx),
                    RowAction::Delete(i) => {
                        let removed = self.state.mods.remove(i);
                        let _ = fs::remove_dir_all(self.mods_dir.join(&removed.id));
                        let _ = fs::remove_file(
                            self.overlays_dir.join(format!("{}_overlay.vpk", removed.id)),
                        );
                        self.save_state();
                        self.set_status(format!("Deleted '{}' from Locker.", removed.name), false);
                    }
                    RowAction::OpenUrl(url) => {
                        let _ = open::that(url);
                    }
                    RowAction::UpdateGb(model, gb_id) => {
                        self.active_tab = ActiveTab::Browse;
                        self.fetch_gb_profile(model, gb_id);
                    }
                    _ => {}
                }
            }
        });
    }

    fn ui_browse(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Search Deadlock:");
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.gb_search)
                    .hint_text("Hero, skin, sound, HUD...")
                    .desired_width(220.0),
            );
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                self.gb_page = 1;
                self.fetch_gb_subfeed();
            }

            egui::ComboBox::from_id_salt("gb_section_combo")
                .selected_text(&self.gb_section)
                .show_ui(ui, |ui| {
                    for s in ["Mod", "Sound", "Script"] {
                        if ui.selectable_value(&mut self.gb_section, s.to_string(), s).changed() {
                            self.gb_page = 1;
                            self.fetch_gb_subfeed();
                        }
                    }
                });

            egui::ComboBox::from_id_salt("gb_sort_combo")
                .selected_text(match self.gb_sort.as_str() {
                    "new" => "Newest",
                    "updated" => "Recently Updated",
                    _ => "Popular / Default",
                })
                .show_ui(ui, |ui| {
                    for (val, lbl) in [
                        ("new", "Newest"),
                        ("updated", "Recently Updated"),
                        ("default", "Popular / Default"),
                    ] {
                        if ui.selectable_value(&mut self.gb_sort, val.to_string(), lbl).changed() {
                            self.gb_page = 1;
                            self.fetch_gb_subfeed();
                        }
                    }
                });

            if ui.button("Search / Refresh").clicked() {
                self.gb_page = 1;
                self.fetch_gb_subfeed();
            }

            ui.separator();
            if ui.add_enabled(self.gb_page > 1, egui::Button::new("◀ Prev")).clicked() {
                self.gb_page -= 1;
                self.fetch_gb_subfeed();
            }
            ui.label(format!("Page {}", self.gb_page));
            if ui.button("Next ▶").clicked() {
                self.gb_page += 1;
                self.fetch_gb_subfeed();
            }
        });

        ui.separator();

        if let Some(detail) = self.gb_selected_detail.clone() {
            egui::SidePanel::right("gb_detail_drawer")
                .exact_width(380.0)
                .show_inside(ui, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.heading(&detail.name);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("✕").clicked() {
                                    self.gb_selected_detail = None;
                                }
                            });
                        });
                        ui.label(RichText::new(format!("Author: {}", detail.submitter.name)).weak());
                        if !detail.profile_url.is_empty() && ui.link("Open on GameBanana ↗").clicked() {
                            let _ = open::that(&detail.profile_url);
                        }

                        let reqs = detail.requirement_links();
                        if !reqs.is_empty() {
                            ui.add_space(6.0);
                            ui.label(RichText::new("Required Mods / Dependencies:").strong());
                            for (title, link) in reqs {
                                if link.is_empty() {
                                    ui.label(format!("• {title}"));
                                } else if ui.link(format!("• {title} ↗")).clicked() {
                                    let _ = open::that(link);
                                }
                            }
                        }

                        ui.separator();
                        ui.label(RichText::new("Files (select one or more):").strong());
                        for f in &detail.files {
                            let mut checked = self.gb_selected_files.contains(&f.id);
                            let size_mb = f.filesize as f64 / (1024.0 * 1024.0);
                            if ui
                                .checkbox(&mut checked, format!("{} ({:.2} MB)", f.filename, size_mb))
                                .changed()
                            {
                                if checked {
                                    self.gb_selected_files.insert(f.id);
                                } else {
                                    self.gb_selected_files.remove(&f.id);
                                }
                            }
                            if !f.description.is_empty() {
                                ui.label(RichText::new(&f.description).small().weak());
                            }
                        }

                        ui.add_space(8.0);
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("⬇ Download & Install Selected")
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(theme_accent(self.state.settings.theme)),
                            )
                            .clicked()
                        {
                            let chosen: Vec<GbFile> = detail
                                .files
                                .iter()
                                .filter(|f| self.gb_selected_files.contains(&f.id))
                                .cloned()
                                .collect();
                            self.install_selected_gb_files(&detail, chosen);
                        }

                        ui.separator();
                        ui.label(RichText::new("Description").strong());
                        ui.label(detail.plain_description());
                    });
                });
        }

        let mut clicked_mod: Option<(String, u64)> = None;
        let mut thumbs_to_fetch: Vec<String> = Vec::new();

        egui::ScrollArea::vertical().id_salt("gb_grid_scroll").show(ui, |ui| {
            let cols = ((ui.available_width() / 250.0).floor() as usize).clamp(1, 5);
            egui::Grid::new("gb_cards_grid")
                .num_columns(cols)
                .spacing([12.0, 12.0])
                .show(ui, |ui| {
                    for (idx, item) in self.gb_results.iter().enumerate() {
                        let installed = self.state.mods.iter().any(|m| m.gb_id == Some(item.id));
                        egui::Frame::group(ui.style())
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                ui.set_width(230.0);
                                ui.set_min_height(215.0);

                                if let Some(thumb_url) = item.thumbnail() {
                                    if let Some(tex) = self.gb_thumbs.get(&thumb_url) {
                                        ui.image(egui::load::SizedTexture::new(
                                            tex.id(),
                                            Vec2::new(214.0, 120.0),
                                        ));
                                    } else {
                                        thumbs_to_fetch.push(thumb_url);
                                        let (r, _) = ui.allocate_exact_size(
                                            Vec2::new(214.0, 120.0),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().rect_filled(
                                            r,
                                            CornerRadius::same(4),
                                            Color32::from_rgb(42, 42, 48),
                                        );
                                    }
                                }

                                ui.add_space(4.0);
                                ui.label(RichText::new(&item.name).strong().size(13.5));
                                ui.label(
                                    RichText::new(format!(
                                        "{}  ·  ♥ {}  ·  {}",
                                        item.submitter.name, item.likes, item.root_category.name
                                    ))
                                    .small()
                                    .weak(),
                                );

                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    if ui.button("Details / Install").clicked() {
                                        let model = if item.model_name.is_empty() {
                                            "Mod".to_string()
                                        } else {
                                            item.model_name.clone()
                                        };
                                        clicked_mod = Some((model, item.id));
                                    }
                                    if installed {
                                        ui.label(
                                            RichText::new("✓ Installed")
                                                .small()
                                                .color(Color32::from_rgb(120, 215, 165)),
                                        );
                                    }
                                });
                            });

                        if (idx + 1) % cols == 0 {
                            ui.end_row();
                        }
                    }
                });
        });

        for url in thumbs_to_fetch {
            self.request_thumbnail(url);
        }
        if let Some((model, id)) = clicked_mod {
            self.fetch_gb_profile(model, id);
        }
    }

    fn ui_customize(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let current_mod = self
            .custom_mod_id
            .as_ref()
            .and_then(|id| self.state.mods.iter().find(|m| &m.id == id))
            .cloned();

        let mut mod_to_open: Option<String> = None;
        let mut model_to_load: Option<String> = None;

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Active Mod:").strong());
            egui::ComboBox::from_id_salt("customize_mod_picker")
                .selected_text(
                    current_mod
                        .as_ref()
                        .map(|m| m.name.as_str())
                        .unwrap_or("Choose a VPK mod..."),
                )
                .show_ui(ui, |ui| {
                    for m in self
                        .state
                        .mods
                        .iter()
                        .filter(|m| m.kind == ModKind::Vpk && m.allow_customize)
                    {
                        if ui
                            .selectable_label(self.custom_mod_id.as_deref() == Some(&m.id), &m.name)
                            .clicked()
                        {
                            mod_to_open = Some(m.id.clone());
                        }
                    }
                });

            if let Some(ref m) = current_mod {
                if !m.summary.model_files.is_empty() {
                    ui.label("Model:");
                    let sel_short = self
                        .custom_selected_model
                        .as_deref()
                        .and_then(|p| p.rsplit('/').next())
                        .unwrap_or("Select .vmdl_c");
                    egui::ComboBox::from_id_salt("customize_model_picker")
                        .selected_text(sel_short)
                        .show_ui(ui, |ui| {
                            for mdl in &m.summary.model_files {
                                let short = mdl.rsplit('/').next().unwrap_or(mdl);
                                if ui
                                    .selectable_label(
                                        self.custom_selected_model.as_deref() == Some(mdl.as_str()),
                                        short,
                                    )
                                    .on_hover_text(mdl)
                                    .clicked()
                                {
                                    model_to_load = Some(mdl.clone());
                                }
                            }
                        });
                }

                ui.separator();
                if ui.button("Stage Texture").clicked() {
                    self.stage_current_texture_override();
                }
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("💾 Save Overlay VPK").strong().color(Color32::WHITE),
                        )
                        .fill(theme_accent(self.state.settings.theme)),
                    )
                    .clicked()
                {
                    self.save_overlay_vpk();
                }
                if ui
                    .button("📤 Export Merged VPK...")
                    .on_hover_text(
                        "Export a standalone .vpk with removed parts & recolored textures baked in",
                    )
                    .clicked()
                {
                    self.export_custom_vpk(true);
                }
                if ui
                    .button("Export Overlay...")
                    .on_hover_text(
                        "Export only the patched model & edited textures as an overlay .vpk",
                    )
                    .clicked()
                {
                    self.export_custom_vpk(false);
                }
                if m.has_overlay && ui.button("Delete Overlay").clicked() {
                    self.delete_overlay_vpk(&m.id);
                }
                ui.label(
                    RichText::new(format!(
                        "{} removed part(s) · {} staged tex",
                        self.custom_hidden_submeshes.len(),
                        self.custom_staged_overrides.len()
                    ))
                    .small()
                    .weak(),
                );
            }
        });

        if let Some(id) = mod_to_open {
            self.open_mod_in_customizer(id, ctx);
            return;
        }
        if let (Some(mdl), Some(ref m)) = (model_to_load, &current_mod) {
            self.custom_selected_model = Some(mdl.clone());
            if let Some(bytes) = read_entry_from_mod(m, &mdl) {
                if let Ok(res) = Source2Resource::parse(&bytes) {
                    self.custom_rerl_refs = res.parse_rerl_references(&bytes);
                }
            }
            self.spawn_model_load(m, Some(mdl));
        }

        ui.separator();

        let Some(mod_entry) = current_mod else {
            ui.vertical_centered(|ui| {
                ui.add_space(60.0);
                ui.heading("Select a VPK Mod to Preview & Customize");
                ui.label("Loads real Source 2 .vmdl_c 3D meshes + .vtex_c textures with live recoloring, true in-game mesh part removal, and standalone VPK export.");
            });
            return;
        };

        let mut tex_to_load: Option<String> = None;

        egui::SidePanel::left("custom_assets_panel")
            .exact_width(290.0)
            .show_inside(ui, |ui| {
                ui.heading(format!("Textures ({})", mod_entry.summary.texture_files.len()));
                egui::ScrollArea::vertical()
                    .id_salt("vtex_list_scroll")
                    .max_height(210.0)
                    .show(ui, |ui| {
                        for tex in &mod_entry.summary.texture_files {
                            let is_sel =
                                self.custom_selected_tex_path.as_deref() == Some(tex.as_str());
                            let is_staged = self.custom_staged_overrides.contains_key(tex);
                            let short = tex.rsplit('/').next().unwrap_or(tex);
                            let label = if is_staged {
                                format!("● {short}")
                            } else {
                                short.to_string()
                            };
                            if ui.selectable_label(is_sel, label).on_hover_text(tex).clicked() {
                                tex_to_load = Some(tex.clone());
                            }
                        }
                    });

                ui.separator();
                ui.horizontal(|ui| {
                    ui.heading(format!("Model Parts ({})", self.custom_submeshes.len()));
                    if !self.custom_hidden_submeshes.is_empty()
                        && ui.small_button("Restore All").clicked()
                    {
                        self.custom_hidden_submeshes.clear();
                    }
                });
                egui::ScrollArea::vertical()
                    .id_salt("submeshes_scroll")
                    .max_height(200.0)
                    .show(ui, |ui| {
                        if self.custom_model_loading {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Parsing Source 2 mesh...");
                            });
                        } else if self.custom_submeshes.is_empty() {
                            ui.label(RichText::new("No 3D submeshes loaded.").weak().small());
                        } else {
                            for (i, sm) in self.custom_submeshes.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    let mut visible = !self.custom_hidden_submeshes.contains(&i);
                                    if ui
                                        .checkbox(&mut visible, "")
                                        .on_hover_text(
                                            "Uncheck to remove in 3D & in-game (Save or Export VPK)",
                                        )
                                        .changed()
                                    {
                                        if visible {
                                            self.custom_hidden_submeshes.remove(&i);
                                        } else {
                                            self.custom_hidden_submeshes.insert(i);
                                        }
                                    }
                                    let is_removed = self.custom_hidden_submeshes.contains(&i);
                                    let part_text = if is_removed {
                                        RichText::new(format!("{} [REMOVED]", sm.name))
                                            .strikethrough()
                                            .color(Color32::from_rgb(240, 110, 110))
                                    } else {
                                        RichText::new(format!("{} ({}t)", sm.name, sm.triangles))
                                    };
                                    if ui
                                        .selectable_label(false, part_text)
                                        .on_hover_text(&sm.material_name)
                                        .clicked()
                                    {
                                        if let Some(ref vp) = sm.vtex_path {
                                            if mod_entry.summary.texture_files.contains(vp) {
                                                tex_to_load = Some(vp.clone());
                                            }
                                        }
                                    }
                                });
                            }
                        }
                    });

                ui.separator();
                ui.heading("Viewport Controls");
                ui.checkbox(&mut self.camera.wireframe, "Wireframe");
                ui.checkbox(&mut self.camera.hideout_lighting, "Hideout Warm Lighting");
                ui.checkbox(&mut self.camera.auto_rotate, "Turntable Auto-Rotate");
                ui.checkbox(&mut self.camera.flip_v, "Flip Texture V");
                if ui.button("Reset Camera").clicked() {
                    self.camera.yaw = 0.35;
                    self.camera.pitch = 0.14;
                    self.camera.zoom = 1.0;
                    self.camera.pan_y = 0.0;
                }

                ui.separator();
                ui.heading(format!("Model RERL Refs ({})", self.custom_rerl_refs.len()));
                egui::ScrollArea::vertical().id_salt("rerl_scroll").show(ui, |ui| {
                    for r in &self.custom_rerl_refs {
                        ui.label(RichText::new(r).small().monospace());
                    }
                });
            });

        if let Some(t) = tex_to_load {
            self.load_texture_for_customizer(&mod_entry, &t, ctx);
        }

        egui::SidePanel::right("custom_color_panel")
            .exact_width(345.0)
            .show_inside(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.heading("VTEX Colorizer");
                    if let Some(ref tex_path) = self.custom_selected_tex_path {
                        ui.label(RichText::new(tex_path).small().monospace());
                    }
                    if let Some(ref dec) = self.custom_decoded_tex {
                        ui.label(
                            RichText::new(format!(
                                "{}×{}  ·  {}  ·  {} mip(s)  ·  alpha {}..{}",
                                dec.width,
                                dec.height,
                                dec.format.label(),
                                dec.mip_count,
                                dec.alpha_min,
                                dec.alpha_max
                            ))
                            .small()
                            .weak(),
                        );
                    }
                    if let Some(ref err) = self.custom_tex_error {
                        ui.label(RichText::new(err).color(Color32::from_rgb(245, 110, 110)));
                    }

                    ui.add_space(6.0);
                    let mut changed = false;

                    changed |= ui
                        .checkbox(
                            &mut self.custom_color_params.colorize_enabled,
                            "Exact-Hex Colorize (tint compensated)",
                        )
                        .changed();

                    if self.custom_color_params.colorize_enabled {
                        ui.horizontal(|ui| {
                            ui.label("Target Hex:");
                            if ui
                                .add(
                                    egui::TextEdit::singleline(
                                        &mut self.custom_color_params.colorize_hex,
                                    )
                                    .desired_width(90.0),
                                )
                                .changed()
                            {
                                changed = true;
                            }
                            if let Some(mut rgb) = parse_hex_rgb(&self.custom_color_params.colorize_hex) {
                                if egui::color_picker::color_edit_button_rgb(ui, &mut rgb).changed() {
                                    self.custom_color_params.colorize_hex = format!(
                                        "#{:02X}{:02X}{:02X}",
                                        (rgb[0] * 255.0).round() as u8,
                                        (rgb[1] * 255.0).round() as u8,
                                        (rgb[2] * 255.0).round() as u8
                                    );
                                    changed = true;
                                }
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("Material Tint:");
                            changed |= egui::color_picker::color_edit_button_rgb(
                                ui,
                                &mut self.custom_color_params.material_tint,
                            )
                            .changed();
                        });
                    } else {
                        changed |= ui
                            .add(
                                egui::Slider::new(&mut self.custom_color_params.hue_deg, -180.0..=180.0)
                                    .text("Hue Shift (°)"),
                            )
                            .changed();
                        ui.horizontal(|ui| {
                            ui.label("Tint Color:");
                            changed |= egui::color_picker::color_edit_button_rgb(
                                ui,
                                &mut self.custom_color_params.tint_rgb,
                            )
                            .changed();
                        });
                        changed |= ui
                            .add(
                                egui::Slider::new(
                                    &mut self.custom_color_params.tint_strength,
                                    0.0..=1.0,
                                )
                                .text("Tint Strength"),
                            )
                            .changed();
                    }

                    changed |= ui
                        .add(
                            egui::Slider::new(&mut self.custom_color_params.saturation, 0.0..=2.0)
                                .text("Saturation"),
                        )
                        .changed();
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut self.custom_color_params.brightness, 0.1..=2.0)
                                .text("Brightness"),
                        )
                        .changed();

                    ui.horizontal(|ui| {
                        if ui.button("Reset Sliders").clicked() {
                            self.custom_color_params = ColorAdjustParams::default();
                            changed = true;
                        }
                        if ui
                            .checkbox(&mut self.custom_show_alpha, "Show Alpha Channel")
                            .changed()
                        {
                            changed = true;
                        }
                    });

                    if changed {
                        self.custom_params_dirty = true;
                    }
                    if self.custom_params_dirty {
                        self.refresh_custom_preview_texture(ctx);
                    }

                    ui.separator();
                    if let Some(ref handle) = self.custom_preview_handle {
                        let preview_size = Vec2::new(310.0, 310.0);
                        let (rect, _) = ui.allocate_exact_size(preview_size, egui::Sense::hover());
                        draw_checkerboard(ui.painter(), rect, 12.0);
                        ui.painter().image(
                            handle.id(),
                            rect,
                            Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    } else {
                        ui.label("Select a .vtex_c texture on the left to inspect & recolor.");
                    }
                });
            });

        egui::CentralPanel::default().show_inside(ui, |ui| {
            let avail = ui.available_size();
            let size = Vec2::new(avail.x.max(280.0), avail.y.max(320.0));

            let Some(ref gl_r) = self.gl_renderer else {
                ui.centered_and_justified(|ui| {
                    ui.label("OpenGL renderer unavailable on this system.");
                });
                return;
            };

            let has_geo = gl_r.lock().map(|g| g.has_geometry()).unwrap_or(false);
            let empty_hint = if self.custom_model_loading {
                Some("Loading Source 2 .vmdl_c mesh & textures...")
            } else if let Some(ref err) = self.custom_model_error {
                Some(err.as_str())
            } else if !has_geo {
                Some("No 3D geometry loaded for this mod.")
            } else {
                None
            };

            let header = format!(
                "{}  |  {} tris  |  Left-drag: Orbit · Right-drag: Pan · Scroll: Zoom",
                if self.custom_model_label.is_empty() {
                    mod_entry.name.as_str()
                } else {
                    self.custom_model_label.as_str()
                },
                self.custom_total_tris
            );

            draw_gl_viewport(
                ui,
                gl_r,
                &mut self.camera,
                &self.custom_hidden_submeshes,
                &header,
                empty_hint,
                size,
            );
        });
    }

    fn ui_conflicts(&mut self, ui: &mut egui::Ui) {
        ui.heading("Mod Conflict Scanner");
        ui.label("Compares exact internal file paths across all enabled VPKs. Higher load-order mods (lower pakXX) win.");
        ui.separator();

        let conflicts = deadlock::scan_conflicts(&self.state.mods);
        if conflicts.is_empty() {
            ui.add_space(30.0);
            ui.label(
                RichText::new("✓ No file conflicts detected between enabled mods.")
                    .size(16.0)
                    .color(Color32::from_rgb(120, 215, 165)),
            );
            return;
        }

        enum ConflictFix {
            Disable(usize),
            PromoteLoser(usize, usize),
        }
        let mut fix: Option<ConflictFix> = None;

        egui::ScrollArea::vertical().show(ui, |ui| {
            for c in &conflicts {
                egui::Frame::group(ui.style())
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!(
                                "Winner: #{} {}  ⇄  Overridden: #{} {}  ({} shared file(s))",
                                c.winner_idx + 1,
                                c.winner_name,
                                c.loser_idx + 1,
                                c.loser_name,
                                c.shared_paths.len()
                            ))
                            .strong(),
                        );
                        ui.horizontal(|ui| {
                            if ui.button(format!("Make '{}' Win", c.loser_name)).clicked() {
                                fix = Some(ConflictFix::PromoteLoser(c.winner_idx, c.loser_idx));
                            }
                            if ui.button(format!("Disable '{}'", c.loser_name)).clicked() {
                                fix = Some(ConflictFix::Disable(c.loser_idx));
                            }
                            if ui.button(format!("Disable '{}'", c.winner_name)).clicked() {
                                fix = Some(ConflictFix::Disable(c.winner_idx));
                            }
                        });
                        egui::CollapsingHeader::new("Inspect colliding VPK paths").show(ui, |ui| {
                            for p in c.shared_paths.iter().take(40) {
                                ui.label(RichText::new(p).small().monospace());
                            }
                            if c.shared_paths.len() > 40 {
                                ui.label(format!("... and {} more", c.shared_paths.len() - 40));
                            }
                        });
                    });
                ui.add_space(6.0);
            }
        });

        if let Some(action) = fix {
            match action {
                ConflictFix::Disable(idx) => {
                    self.state.mods[idx].enabled = false;
                    self.save_state();
                    self.set_status("Resolved conflict by disabling mod.", false);
                }
                ConflictFix::PromoteLoser(winner_idx, loser_idx) => {
                    let loser = self.state.mods.remove(loser_idx);
                    self.state.mods.insert(winner_idx, loser);
                    self.save_state();
                    self.set_status("Reordered load priority to resolve conflict.", false);
                }
            }
        }
    }

    fn ui_configs(&mut self, ui: &mut egui::Ui) {
        ui.heading("Loose Config Manager (autoexec.cfg & video.txt)");
        ui.label("Manages loose config mods with CRC-checked backups. Manual edits are preserved and Valve keybind/boot files are never touched.");
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            if ui.button("+ Import .cfg / video.txt Mod").clicked() {
                self.import_local_mod();
            }
            if let Some(ref dl_dir) = self.state.settings.deadlock_dir {
                let cfg_folder = deadlock::cfg_dir(dl_dir);
                if ui.button("Open citadel/cfg Folder").clicked() {
                    let _ = open::that(&cfg_folder);
                }
            }
        });

        ui.separator();

        let cfg_indices: Vec<usize> = self
            .state
            .mods
            .iter()
            .enumerate()
            .filter(|(_, m)| m.kind == ModKind::Config)
            .map(|(i, _)| i)
            .collect();

        if cfg_indices.is_empty() {
            ui.label("No loose config mods imported yet.");
            return;
        }

        let mut toggled = false;
        for idx in cfg_indices {
            let m = &mut self.state.mods[idx];
            egui::Frame::group(ui.style())
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui.checkbox(&mut m.enabled, RichText::new(&m.name).strong()).changed() {
                            toggled = true;
                        }
                        let names: Vec<String> = m
                            .files
                            .iter()
                            .filter_map(|p| {
                                p.file_name().and_then(|s| s.to_str()).map(|s| s.to_string())
                            })
                            .collect();
                        ui.label(RichText::new(names.join(", ")).monospace().weak());
                    });
                });
            ui.add_space(4.0);
        }
        if toggled {
            self.save_state();
        }
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("Settings & Deadlock Path");
        ui.separator();

        egui::Grid::new("settings_grid")
            .num_columns(2)
            .spacing([16.0, 12.0])
            .show(ui, |ui| {
                ui.label("Deadlock Directory:");
                ui.horizontal(|ui| {
                    let display = self
                        .state
                        .settings
                        .deadlock_dir
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "(Not configured)".to_string());
                    ui.label(RichText::new(display).monospace());

                    if ui.button("Auto-Detect").clicked() {
                        if let Some(found) = deadlock::detect_deadlock_dir() {
                            self.state.settings.deadlock_dir = Some(found.clone());
                            self.save_state();
                            self.set_status(format!("Found Deadlock at {}", found.display()), false);
                        } else {
                            self.set_status("Could not auto-detect Deadlock Steam install.", true);
                        }
                    }

                    if ui.button("Browse...").clicked() {
                        if let Some(folder) = rfd::FileDialog::new()
                            .set_title("Select Deadlock folder (contains game/citadel/gameinfo.gi)")
                            .pick_folder()
                        {
                            if deadlock::is_valid_deadlock_dir(&folder) {
                                self.state.settings.deadlock_dir = Some(folder);
                                self.save_state();
                                self.set_status("Deadlock folder updated.", false);
                            } else {
                                self.set_status(
                                    "Selected folder does not contain game/citadel/gameinfo.gi.",
                                    true,
                                );
                            }
                        }
                    }
                });
                ui.end_row();

                ui.label("gameinfo.gi Status:");
                ui.horizontal(|ui| {
                    if let Some(dir) = self.state.settings.deadlock_dir.clone() {
                        match deadlock::is_gameinfo_patched(&dir) {
                            Ok(true) => ui.label(
                                RichText::new("Patched (citadel/addons active)")
                                    .color(Color32::from_rgb(120, 215, 165)),
                            ),
                            Ok(false) => ui.label("Vanilla (unpatched)"),
                            Err(e) => {
                                ui.label(RichText::new(e).color(Color32::from_rgb(245, 110, 110)))
                            }
                        };
                        if ui.button("Patch Now").clicked() {
                            match deadlock::patch_gameinfo(&dir, true) {
                                Ok(msg) => self.set_status(msg, false),
                                Err(e) => self.set_status(e, true),
                            }
                        }
                        if ui.button("Restore Vanilla").clicked() {
                            match deadlock::patch_gameinfo(&dir, false) {
                                Ok(msg) => self.set_status(msg, false),
                                Err(e) => self.set_status(e, true),
                            }
                        }
                    } else {
                        ui.label("Configure Deadlock path first.");
                    }
                });
                ui.end_row();

                ui.label("Launcher Theme:");
                ui.horizontal(|ui| {
                    for theme in LauncherTheme::ALL {
                        if ui
                            .selectable_value(&mut self.state.settings.theme, theme, theme.label())
                            .changed()
                        {
                            apply_theme(ctx, theme);
                            self.save_state();
                        }
                    }
                });
                ui.end_row();

                ui.label("Launch Behavior:");
                if ui
                    .checkbox(
                        &mut self.state.settings.auto_deploy_on_launch,
                        "Auto-deploy enabled mods when clicking Play Modded",
                    )
                    .changed()
                {
                    self.save_state();
                }
                ui.end_row();

                ui.label("Data Folder (Portable):");
                ui.vertical(|ui| {
                    ui.label(RichText::new(self.data_dir.display().to_string()).monospace());
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Open Folder").clicked() {
                            let _ = open::that(&self.data_dir);
                        }
                        if ui
                            .button("Make Portable (next to .exe)")
                            .on_hover_text(
                                "Stores mods, overlays & settings in ./hellcat_data beside the executable",
                            )
                            .clicked()
                        {
                            if let Some(exe_dir) = exe_directory() {
                                self.change_data_dir(exe_dir.join("hellcat_data"), true);
                            } else {
                                self.set_status("Could not locate executable directory.", true);
                            }
                        }
                        if ui.button("Change Folder...").clicked() {
                            if let Some(folder) = rfd::FileDialog::new()
                                .set_title("Choose Data Folder for Mods, Overlays & Library")
                                .pick_folder()
                            {
                                self.change_data_dir(folder, false);
                            }
                        }
                        if ui.button("Reset Default").clicked() {
                            self.change_data_dir(default_os_data_dir(), false);
                        }
                    });
                });
                ui.end_row();

                ui.label("Cleanup & Old Paks:");
                ui.vertical(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        if let Some(dir) = self.state.settings.deadlock_dir.clone() {
                            if ui
                                .button("Clear Deployed Paks")
                                .on_hover_text(
                                    "Removes pakXX_dir.vpk files deployed by HELLCAT-RS & restores cfg backups",
                                )
                                .clicked()
                            {
                                self.confirm_wipe_addons = false;
                                match deadlock::clear_deployed_mods(&dir, &self.cfg_backups_dir) {
                                    Ok(msg) => self.set_status(msg, false),
                                    Err(e) => self.set_status(e, true),
                                }
                            }

                            if !self.confirm_wipe_addons {
                                if ui
                                    .button("Wipe ALL Addon Paks...")
                                    .on_hover_text(
                                        "Deletes EVERY .vpk inside game/citadel/addons/ (including leftover paks from other tools)",
                                    )
                                    .clicked()
                                {
                                    self.confirm_wipe_addons = true;
                                }
                            } else {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Confirm Wipe ALL citadel/addons/*.vpk")
                                                .strong()
                                                .color(Color32::WHITE),
                                        )
                                        .fill(Color32::from_rgb(195, 50, 55)),
                                    )
                                    .clicked()
                                {
                                    self.confirm_wipe_addons = false;
                                    match deadlock::clear_all_addon_paks(&dir, &self.cfg_backups_dir) {
                                        Ok(msg) => self.set_status(msg, false),
                                        Err(e) => self.set_status(e, true),
                                    }
                                }
                                if ui.button("Cancel").clicked() {
                                    self.confirm_wipe_addons = false;
                                }
                            }
                        } else {
                            ui.label("Set Deadlock path above to clean citadel/addons.");
                        }

                        if ui
                            .button("Clean Temp & Orphaned Cache")
                            .on_hover_text(
                                "Deletes leftover temp folders, unused mod folders, and orphaned overlays",
                            )
                            .clicked()
                        {
                            self.clean_orphaned_cache();
                        }
                    });
                });
                ui.end_row();
            });
    }
}

fn exe_directory() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
}

fn portable_pointer_path() -> Option<PathBuf> {
    exe_directory().map(|d| d.join("hellcat_path.txt"))
}

fn default_os_data_dir() -> PathBuf {
    directories::ProjectDirs::from("io", "hellcat-rs", "hellcat-rs")
        .map(|p| p.data_local_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("./hellcat_data"))
}

fn resolve_data_dir() -> PathBuf {
    if let Some(exe_dir) = exe_directory() {
        let ptr_file = exe_dir.join("hellcat_path.txt");
        if let Ok(raw) = fs::read_to_string(&ptr_file) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                return if p.is_relative() { exe_dir.join(p) } else { p };
            }
        }
        let local_portable = exe_dir.join("hellcat_data");
        if local_portable.is_dir() {
            return local_portable;
        }
    }
    default_os_data_dir()
}

fn heal_portable_mod_paths(mods: &mut [ModEntry], mods_dir: &std::path::Path) {
    for m in mods {
        for f in &mut m.files {
            if !f.is_file() {
                if let Some(fname) = f.file_name() {
                    let candidate = mods_dir.join(&m.id).join(fname);
                    if candidate.is_file() {
                        *f = candidate;
                    }
                }
            }
        }
    }
}

fn copy_dir_recursive(src: &std::path::Path, dst: &std::path::Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("create_dir '{}': {e}", dst.display()))?;
    let entries = fs::read_dir(src).map_err(|e| format!("read_dir '{}': {e}", src.display()))?;
    for entry in entries.flatten() {
        let p = entry.path();
        let target = dst.join(entry.file_name());
        if p.is_dir() {
            copy_dir_recursive(&p, &target)?;
        } else if p.is_file() {
            fs::copy(&p, &target).map_err(|e| format!("copy '{}': {e}", p.display()))?;
        }
    }
    Ok(())
}

fn dir_size_bytes(dir: &std::path::Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                total += dir_size_bytes(&p);
            } else if let Ok(meta) = p.metadata() {
                total += meta.len();
            }
        }
    }
    total
}

fn draw_checkerboard(painter: &egui::Painter, rect: Rect, cell: f32) {
    let dark = Color32::from_rgb(38, 38, 44);
    let light = Color32::from_rgb(56, 56, 64);
    painter.rect_filled(rect, CornerRadius::same(4), dark);
    let cols = (rect.width() / cell).ceil() as i32;
    let rows = (rect.height() / cell).ceil() as i32;
    for r in 0..rows {
        for c in 0..cols {
            if (r + c) % 2 == 0 {
                let min = egui::pos2(rect.left() + c as f32 * cell, rect.top() + r as f32 * cell);
                let max = egui::pos2(
                    (min.x + cell).min(rect.right()),
                    (min.y + cell).min(rect.bottom()),
                );
                painter.rect_filled(Rect::from_min_max(min, max), CornerRadius::ZERO, light);
            }
        }
    }
}

fn pick_primary_model(models: &[String]) -> Option<String> {
    let mut ranked: Vec<&String> = models.iter().collect();
    ranked.sort_by_key(|p| {
        let lower = p.to_ascii_lowercase();
        let penalty = if lower.contains("weapon")
            || lower.contains("prop")
            || lower.contains("fx")
            || lower.contains("gib")
        {
            1000
        } else {
            0
        };
        penalty + p.len()
    });
    ranked.first().map(|s| (*s).clone())
}

fn read_entry_from_mod(mod_entry: &ModEntry, internal_path: &str) -> Option<Vec<u8>> {
    for vpk_path in &mod_entry.files {
        if let Ok(archive) = VpkArchive::open(vpk_path) {
            if let Ok(bytes) = archive.read_file(internal_path) {
                return Some(bytes);
            }
        }
    }
    None
}

fn make_mod_id(title: &str) -> String {
    let slug: String = title
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
        .take(28)
        .collect();
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{slug}_{ts}")
}

#[allow(clippy::too_many_arguments)]
fn build_mod_entry(
    id: String,
    name: String,
    author: String,
    files: Vec<PathBuf>,
    gb_model: Option<String>,
    gb_id: Option<u64>,
    gb_url: Option<String>,
    gb_updated_ts: u64,
    allow_customize: bool,
) -> Result<ModEntry, String> {
    if files.is_empty() {
        return Err("Mod contained no usable .vpk or .cfg files.".to_string());
    }

    let vpks: Vec<PathBuf> = files
        .iter()
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("vpk"))
                .unwrap_or(false)
        })
        .cloned()
        .collect();

    if !vpks.is_empty() {
        let (category, summary) = classifier::classify_vpk_files(&vpks)?;
        Ok(ModEntry {
            id,
            name,
            author,
            enabled: true,
            kind: ModKind::Vpk,
            category,
            files: vpks,
            summary,
            gb_model,
            gb_id,
            gb_url,
            gb_updated_ts,
            gb_update_available: None,
            allow_customize,
            has_overlay: false,
            hidden_parts: Vec::new(),
            cloth_disabled: Vec::new(),
        })
    } else {
        let cfgs: Vec<PathBuf> = files.into_iter().filter(|p| classifier::is_cfg_file(p)).collect();
        if cfgs.is_empty() {
            return Err("No valid .vpk or .cfg files found.".to_string());
        }
        Ok(ModEntry {
            id,
            name,
            author,
            enabled: true,
            kind: ModKind::Config,
            category: ModCategory::Config,
            files: cfgs,
            summary: VpkSummary::default(),
            gb_model,
            gb_id,
            gb_url,
            gb_updated_ts,
            gb_update_available: None,
            allow_customize: false,
            has_overlay: false,
            hidden_parts: Vec::new(),
            cloth_disabled: Vec::new(),
        })
    }
}

fn theme_accent(theme: LauncherTheme) -> Color32 {
    match theme {
        LauncherTheme::HellcatCrimson => Color32::from_rgb(218, 62, 74),
        LauncherTheme::OccultGold => Color32::from_rgb(212, 162, 76),
        LauncherTheme::MidnightSlate => Color32::from_rgb(86, 152, 232),
        LauncherTheme::ParchmentLight => Color32::from_rgb(165, 58, 48),
    }
}

fn apply_theme(ctx: &egui::Context, theme: LauncherTheme) {
    let mut visuals = match theme {
        LauncherTheme::ParchmentLight => egui::Visuals::light(),
        _ => egui::Visuals::dark(),
    };

    let accent = theme_accent(theme);
    visuals.selection.bg_fill = accent;
    visuals.hyperlink_color = accent;

    match theme {
        LauncherTheme::HellcatCrimson => {
            visuals.panel_fill = Color32::from_rgb(18, 17, 21);
            visuals.window_fill = Color32::from_rgb(24, 22, 27);
            visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(28, 26, 32);
            visuals.widgets.noninteractive.bg_stroke =
                Stroke::new(1.0_f32, Color32::from_rgb(54, 46, 52));
        }
        LauncherTheme::OccultGold => {
            visuals.panel_fill = Color32::from_rgb(20, 19, 17);
            visuals.window_fill = Color32::from_rgb(28, 26, 22);
            visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(34, 31, 26);
            visuals.widgets.noninteractive.bg_stroke =
                Stroke::new(1.0_f32, Color32::from_rgb(68, 59, 44));
        }
        LauncherTheme::MidnightSlate => {
            visuals.panel_fill = Color32::from_rgb(15, 20, 28);
            visuals.window_fill = Color32::from_rgb(22, 29, 40);
            visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(26, 34, 48);
        }
        LauncherTheme::ParchmentLight => {
            visuals.panel_fill = Color32::from_rgb(242, 236, 224);
            visuals.window_fill = Color32::from_rgb(249, 244, 235);
        }
    }

    ctx.set_visuals(visuals);
}
