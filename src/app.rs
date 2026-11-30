use crate::classifier;
use crate::deadlock;
use crate::gamebanana::{
    self, GameBananaClient, GbFile, GbModDetail, GbModSummary, OneClickRequest,
};
use crate::models::{
    all_hero_names, LauncherTheme, LibraryState, ModCategory, ModEntry, ModKind, ModPreset,
    VpkSummary,
};
use crate::source2::resource::Source2Resource;
use crate::source2::viewer3d::{draw_viewport_3d, Viewport3DState};
use crate::source2::vtex::{
    apply_color_adjust, decode_vtex, encode_vtex_rgba8888, parse_hex_rgb, ColorAdjustParams,
    DecodedTexture,
};
use crate::vpk::{self, VpkArchive};
use eframe::egui::{self, Color32, ColorImage, CornerRadius, Margin, RichText, Stroke, TextureHandle, Vec2};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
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

enum BgMessage {
    SubfeedLoaded(Result<Vec<GbModSummary>, String>),
    ProfileLoaded(Result<GbModDetail, String>),
    ThumbLoaded { url: String, rgba: Vec<u8>, w: usize, h: usize },
    ModInstalled(Result<ModEntry, String>),
    UpdatesChecked(Vec<(String, u64)>),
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

    // Locker state
    locker_filter: LockerFilter,
    locker_search: String,
    new_preset_name: String,

    // GameBanana Browser state
    gb_section: String,
    gb_sort: String,
    gb_search: String,
    gb_page: u32,
    gb_results: Vec<GbModSummary>,
    gb_selected_detail: Option<GbModDetail>,
    gb_selected_files: HashSet<u64>,
    gb_thumbs: HashMap<String, TextureHandle>,
    gb_thumbs_requested: HashSet<String>,

    // Preview & Customize state
    custom_mod_id: Option<String>,
    custom_selected_tex_path: Option<String>,
    custom_decoded_tex: Option<DecodedTexture>,
    custom_tex_error: Option<String>,
    custom_preview_handle: Option<TextureHandle>,
    custom_color_params: ColorAdjustParams,
    custom_params_dirty: bool,
    custom_staged_overrides: BTreeMap<String, Vec<u8>>,
    custom_rerl_refs: Vec<String>,
    viewport_3d: Viewport3DState,
    preview_hidden_parts: HashSet<String>,

    // Background channel
    tx: Sender<BgMessage>,
    rx: Receiver<BgMessage>,
}

impl HellcatApp {
    pub fn new(cc: &eframe::CreationContext<'_>, pending_one_click: Option<OneClickRequest>) -> Self {
        let proj = directories::ProjectDirs::from("io", "hellcat-rs", "hellcat-rs");
        let data_dir = proj
            .map(|p| p.data_local_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("./hellcat_data"));
        let mods_dir = data_dir.join("mods");
        let overlays_dir = data_dir.join("overlays");
        let cfg_backups_dir = data_dir.join("cfg_backups");

        let _ = fs::create_dir_all(&mods_dir);
        let _ = fs::create_dir_all(&overlays_dir);
        let _ = fs::create_dir_all(&cfg_backups_dir);

        let state_path = data_dir.join("library.json");
        let state: LibraryState = fs::read_to_string(&state_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        apply_theme(&cc.egui_ctx, state.settings.theme);

        let (tx, rx) = mpsc::channel();
        let initial_banner = match &state.settings.deadlock_dir {
            Some(p) => format!("Deadlock detected at {}", p.display()),
            None => "Deadlock directory not auto-detected — configure it in Settings.".to_string(),
        };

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
            locker_filter: LockerFilter::All,
            locker_search: String::new(),
            new_preset_name: String::new(),
            gb_section: "Mod".to_string(),
            gb_sort: "Generic_Newest".to_string(),
            gb_search: String::new(),
            gb_page: 1,
            gb_results: Vec::new(),
            gb_selected_detail: None,
            gb_selected_files: HashSet::new(),
            gb_thumbs: HashMap::new(),
            gb_thumbs_requested: HashSet::new(),
            custom_mod_id: None,
            custom_selected_tex_path: None,
            custom_decoded_tex: None,
            custom_tex_error: None,
            custom_preview_handle: None,
            custom_color_params: ColorAdjustParams::default(),
            custom_params_dirty: false,
            custom_staged_overrides: BTreeMap::new(),
            custom_rerl_refs: Vec::new(),
            viewport_3d: Viewport3DState::default(),
            preview_hidden_parts: HashSet::new(),
            tx,
            rx,
        };

        app.viewport_3d.hideout_bg = app.state.settings.hideout_backdrop;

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
                            // Replace if same GameBanana ID already installed (in-place update)
                            if let Some(gb_id) = entry.gb_id {
                                if let Some(existing) = self.state.mods.iter_mut().find(|m| m.gb_id == Some(gb_id)) {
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
                BgMessage::Status(s) => {
                    self.set_status(s, false);
                }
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
            self.set_status(
                "Configured Deadlock folder is missing game/citadel/gameinfo.gi.",
                true,
            );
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
        self.custom_tex_error = None;
        self.custom_preview_handle = None;
        self.custom_staged_overrides.clear();
        self.custom_color_params = ColorAdjustParams::default();
        self.custom_rerl_refs.clear();
        self.preview_hidden_parts.clear();

        if let Some(m) = self.state.mods.iter().find(|m| m.id == mod_id).cloned() {
            // Inspect first .vmdl_c RERL dependencies if available
            if let Some(first_mdl) = m.summary.model_files.first() {
                if let Some(bytes) = read_entry_from_mod(&m, first_mdl) {
                    if let Ok(res) = Source2Resource::parse(&bytes) {
                        self.custom_rerl_refs = res.parse_rerl_references(&bytes);
                    }
                }
            }
            // Auto-load first color/albedo .vtex_c
            let preferred = m
                .summary
                .texture_files
                .iter()
                .find(|p| p.contains("color") || p.contains("albedo") || p.contains("diffuse"))
                .or_else(|| m.summary.texture_files.first())
                .cloned();

            if let Some(tex_path) = preferred {
                self.load_texture_for_customizer(&m, &tex_path, ctx);
            }
        }
        self.active_tab = ActiveTab::Customize;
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
                    self.custom_decoded_tex = Some(decoded);
                    self.refresh_custom_preview_texture(ctx);
                }
                Err(e) => {
                    self.custom_decoded_tex = None;
                    self.custom_preview_handle = None;
                    self.custom_tex_error = Some(e);
                }
            },
            None => {
                self.custom_decoded_tex = None;
                self.custom_preview_handle = None;
                self.custom_tex_error = Some("Could not read texture bytes from VPK.".to_string());
            }
        }
    }

    fn refresh_custom_preview_texture(&mut self, ctx: &egui::Context) {
        let Some(ref decoded) = self.custom_decoded_tex else {
            return;
        };
        let adjusted = apply_color_adjust(&decoded.rgba, &self.custom_color_params);
        let img = ColorImage::from_rgba_unmultiplied(
            [decoded.width as usize, decoded.height as usize],
            &adjusted,
        );
        self.custom_preview_handle =
            Some(ctx.load_texture("custom_vtex_preview", img, Default::default()));
        self.custom_params_dirty = false;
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
                self.set_status(format!("Staged recolored texture: {tex_path}"), false);
            }
            Err(e) => self.set_status(e, true),
        }
    }

    fn save_overlay_vpk(&mut self) {
        let Some(mod_id) = self.custom_mod_id.clone() else {
            return;
        };
        if self.custom_staged_overrides.is_empty() {
            self.stage_current_texture_override();
        }
        if self.custom_staged_overrides.is_empty() {
            self.set_status("No texture edits staged to save.", true);
            return;
        }

        let overlay_path = self.overlays_dir.join(format!("{mod_id}_overlay.vpk"));
        match vpk::write_single_file_vpk(&overlay_path, &self.custom_staged_overrides) {
            Ok(()) => {
                if let Some(m) = self.state.mods.iter_mut().find(|m| m.id == mod_id) {
                    m.has_overlay = true;
                }
                self.save_state();
                self.set_status(
                    format!(
                        "Saved non-destructive overlay VPK ({} texture(s)). Deploy to apply in-game!",
                        self.custom_staged_overrides.len()
                    ),
                    false,
                );
            }
            Err(e) => self.set_status(e, true),
        }
    }

    fn delete_overlay_vpk(&mut self, mod_id: &str) {
        let overlay_path = self.overlays_dir.join(format!("{mod_id}_overlay.vpk"));
        let _ = fs::remove_file(&overlay_path);
        if let Some(m) = self.state.mods.iter_mut().find(|m| m.id == mod_id) {
            m.has_overlay = false;
        }
        self.custom_staged_overrides.clear();
        self.save_state();
        self.set_status("Removed overlay VPK; original mod untouched.", false);
    }
}

impl eframe::App for HellcatApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_background(ctx);
        if self.busy_count > 0 {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }

        // Top Navigation & Launch Bar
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

        // Bottom Status Bar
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

        // Main Workspace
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
        // Left Hero / Category Filter Rail
        egui::SidePanel::left("locker_rail")
            .exact_width(210.0)
            .show_inside(ui, |ui| {
                ui.heading("Categories");
                ui.add_space(4.0);
                if ui.selectable_label(self.locker_filter == LockerFilter::All, "All Mods").clicked() {
                    self.locker_filter = LockerFilter::All;
                }
                if ui.selectable_label(self.locker_filter == LockerFilter::Sounds, "Sounds").clicked() {
                    self.locker_filter = LockerFilter::Sounds;
                }
                if ui.selectable_label(self.locker_filter == LockerFilter::Interface, "Interface / HUD").clicked() {
                    self.locker_filter = LockerFilter::Interface;
                }
                if ui.selectable_label(self.locker_filter == LockerFilter::Configs, "Loose Configs").clicked() {
                    self.locker_filter = LockerFilter::Configs;
                }
                if ui.selectable_label(self.locker_filter == LockerFilter::Other, "Other").clicked() {
                    self.locker_filter = LockerFilter::Other;
                }

                ui.separator();
                ui.heading("Heroes");
                egui::ScrollArea::vertical().id_salt("hero_rail_scroll").show(ui, |ui| {
                    for hero in all_hero_names() {
                        let count = self
                            .state
                            .mods
                            .iter()
                            .filter(|m| matches!(&m.category, ModCategory::HeroSkin(h) if h == hero))
                            .count();
                        let label = if count > 0 {
                            format!("{hero} ({count})")
                        } else {
                            hero.to_string()
                        };
                        let filter = LockerFilter::Hero(hero.to_string());
                        if ui.selectable_label(self.locker_filter == filter, label).clicked() {
                            self.locker_filter = filter;
                        }
                    }
                });
            });

        // Main Mod List & Presets Toolbar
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

            // Presets Bar
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Presets:").strong());
                let mut preset_to_apply: Option<ModPreset> = None;
                let mut preset_to_delete: Option<usize> = None;
                for (i, preset) in self.state.presets.iter().enumerate() {
                    if ui.button(&preset.name).clicked() {
                        preset_to_apply = Some(preset.clone());
                    }
                    if ui.small_button("×").on_hover_text("Delete preset").clicked() {
                        preset_to_delete = Some(i);
                    }
                }
                if let Some(p) = preset_to_apply {
                    let enabled_set: HashSet<&str> = p.enabled_mod_ids.iter().map(|s| s.as_str()).collect();
                    for m in &mut self.state.mods {
                        m.enabled = enabled_set.contains(m.id.as_str());
                    }
                    // Restore saved load order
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

            // Collect deferred actions so we never conflict with the borrow of `self.state.mods`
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
                                                RichText::new("⚠ Contains global .vdata_c (may break after patches)")
                                                    .small()
                                                    .color(Color32::from_rgb(245, 185, 70)),
                                            );
                                        }
                                        if m.gb_update_available.is_some() {
                                            if ui
                                                .small_button("⬆ Update Available")
                                                .clicked()
                                            {
                                                if let Some(gb_id) = m.gb_id {
                                                    action = Some(RowAction::UpdateGb(
                                                        m.gb_model.clone().unwrap_or_else(|| "Mod".to_string()),
                                                        gb_id,
                                                    ));
                                                }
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
                                        let can_edit = m.allow_customize;
                                        let resp = ui.add_enabled(can_edit, egui::Button::new("Customize"));
                                        if resp.clicked() {
                                            action = Some(RowAction::Customize(m.id.clone()));
                                        }
                                        if !can_edit {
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
                        let _ = fs::remove_file(self.overlays_dir.join(format!("{}_overlay.vpk", removed.id)));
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
                    "Generic_Newest" => "Newest",
                    "Generic_LatestUpdated" => "Recently Updated",
                    "Generic_MostLiked" => "Most Liked",
                    "Generic_MostViewed" => "Most Viewed",
                    _ => "Default",
                })
                .show_ui(ui, |ui| {
                    for (val, lbl) in [
                        ("Generic_Newest", "Newest"),
                        ("Generic_LatestUpdated", "Recently Updated"),
                        ("Generic_MostLiked", "Most Liked"),
                        ("Generic_MostViewed", "Most Viewed"),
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

        // Right detail drawer when a mod is clicked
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
                        if !detail.allows_customize() {
                            ui.label(
                                RichText::new("Author license restricts texture customization.")
                                    .small()
                                    .color(Color32::from_rgb(240, 185, 80)),
                            );
                        }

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
                        ui.label(RichText::new("Files (select one or more to install):").strong());
                        for f in &detail.files {
                            let mut checked = self.gb_selected_files.contains(&f.id);
                            let size_mb = f.filesize as f64 / (1024.0 * 1024.0);
                            let lbl = format!("{} ({:.2} MB)", f.filename, size_mb);
                            if ui.checkbox(&mut checked, lbl).changed() {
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
                                egui::Button::new(RichText::new("⬇ Download & Install Selected").strong().color(Color32::WHITE))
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

        // Main Card Grid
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
                                        let sized = egui::load::SizedTexture::new(tex.id(), Vec2::new(214.0, 120.0));
                                        ui.image(sized);
                                    } else {
                                        thumbs_to_fetch.push(thumb_url);
                                        let (r, _) = ui.allocate_exact_size(Vec2::new(214.0, 120.0), egui::Sense::hover());
                                        ui.painter().rect_filled(r, CornerRadius::same(4), Color32::from_rgb(42, 42, 48));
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
        // Mod Picker Toolbar
        let current_mod = self
            .custom_mod_id
            .as_ref()
            .and_then(|id| self.state.mods.iter().find(|m| &m.id == id))
            .cloned();

        let mut mod_to_open: Option<String> = None;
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
                    for m in self.state.mods.iter().filter(|m| m.kind == ModKind::Vpk && m.allow_customize) {
                        if ui.selectable_label(self.custom_mod_id.as_deref() == Some(&m.id), &m.name).clicked() {
                            mod_to_open = Some(m.id.clone());
                        }
                    }
                });

            if let Some(ref m) = current_mod {
                ui.separator();
                if ui.button("Stage Current Texture").clicked() {
                    self.stage_current_texture_override();
                }
                if ui
                    .add(
                        egui::Button::new(RichText::new("💾 Save Overlay VPK").strong().color(Color32::WHITE))
                            .fill(theme_accent(self.state.settings.theme)),
                    )
                    .clicked()
                {
                    self.save_overlay_vpk();
                }
                if m.has_overlay && ui.button("Reset / Delete Overlay").clicked() {
                    self.delete_overlay_vpk(&m.id);
                }
                ui.label(
                    RichText::new(format!("{} staged texture(s)", self.custom_staged_overrides.len()))
                        .small()
                        .weak(),
                );
            }
        });

        if let Some(id) = mod_to_open {
            self.open_mod_in_customizer(id, ctx);
            return;
        }

        ui.separator();

        let Some(mod_entry) = current_mod else {
            ui.vertical_centered(|ui| {
                ui.add_space(60.0);
                ui.heading("Select a VPK Mod to Preview & Customize");
                ui.label("Recolor real Source 2 .vtex_c textures into a non-destructive Overlay VPK, inspect .vmdl_c dependencies, and preview parts in 3D.");
            });
            return;
        };

        // Left: Textures & Parts list
        egui::SidePanel::left("custom_assets_panel")
            .exact_width(280.0)
            .show_inside(ui, |ui| {
                ui.heading(format!("Textures ({})", mod_entry.summary.texture_files.len()));
                let mut tex_to_load: Option<String> = None;
                egui::ScrollArea::vertical()
                    .id_salt("vtex_list_scroll")
                    .max_height(240.0)
                    .show(ui, |ui| {
                        for tex in &mod_entry.summary.texture_files {
                            let is_sel = self.custom_selected_tex_path.as_deref() == Some(tex.as_str());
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
                if let Some(t) = tex_to_load {
                    self.load_texture_for_customizer(&mod_entry, &t, ctx);
                }

                ui.separator();
                ui.heading("3D Preview Parts & Cloth");
                for part in ["Head", "Torso", "Shoulders", "Arms", "Weapon", "Legs", "Cloth / Cape"] {
                    let mut visible = !self.preview_hidden_parts.contains(part);
                    if ui.checkbox(&mut visible, part).changed() {
                        if visible {
                            self.preview_hidden_parts.remove(part);
                        } else {
                            self.preview_hidden_parts.insert(part.to_string());
                        }
                    }
                }
                ui.checkbox(&mut self.viewport_3d.cloth_physics, "Live Cloth Simulation");
                ui.checkbox(&mut self.viewport_3d.wireframe, "Wireframe Overlay");
                ui.checkbox(&mut self.viewport_3d.hideout_bg, "Hideout Lighting Backdrop");
                ui.checkbox(&mut self.viewport_3d.auto_rotate, "Turntable Auto-Rotate");

                ui.separator();
                ui.heading(format!("Model RERL Refs ({})", self.custom_rerl_refs.len()));
                egui::ScrollArea::vertical().id_salt("rerl_scroll").show(ui, |ui| {
                    for r in &self.custom_rerl_refs {
                        ui.label(RichText::new(r).small().monospace());
                    }
                });
            });

        // Right: Texture Colorizer Controls & Live Decoded Texture
        egui::SidePanel::right("custom_color_panel")
            .exact_width(340.0)
            .show_inside(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.heading("VTEX Colorizer");
                    if let Some(ref tex_path) = self.custom_selected_tex_path {
                        ui.label(RichText::new(tex_path).small().monospace());
                    }
                    if let Some(ref dec) = self.custom_decoded_tex {
                        ui.label(
                            RichText::new(format!(
                                "{}×{}  ·  {}  ·  {} mip(s)",
                                dec.width,
                                dec.height,
                                dec.format.label(),
                                dec.mip_count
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
                            "Exact-Hex Colorize Mode (material-tint compensated)",
                        )
                        .changed();

                    if self.custom_color_params.colorize_enabled {
                        ui.horizontal(|ui| {
                            ui.label("Target Hex:");
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut self.custom_color_params.colorize_hex)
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
                            ui.label("Material Tint (g_vColorTint):");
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
                                egui::Slider::new(&mut self.custom_color_params.tint_strength, 0.0..=1.0)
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

                    if ui.button("Reset Sliders").clicked() {
                        self.custom_color_params = ColorAdjustParams::default();
                        changed = true;
                    }

                    if changed {
                        self.custom_params_dirty = true;
                    }
                    if self.custom_params_dirty {
                        self.refresh_custom_preview_texture(ctx);
                    }

                    ui.separator();
                    if let Some(ref handle) = self.custom_preview_handle {
                        let sized = egui::load::SizedTexture::new(handle.id(), Vec2::new(300.0, 300.0));
                        ui.image(sized);
                    } else {
                        ui.label("No decoded .vtex_c preview loaded.");
                    }
                });
            });

        // Center: 3D Turntable Viewport
        egui::CentralPanel::default().show_inside(ui, |ui| {
            let hero_label = mod_entry
                .summary
                .detected_hero
                .as_deref()
                .unwrap_or(&mod_entry.name);

            let preview_rgb = if self.custom_color_params.colorize_enabled {
                parse_hex_rgb(&self.custom_color_params.colorize_hex).unwrap_or([0.82, 0.25, 0.28])
            } else if self.custom_color_params.tint_strength > 0.05 {
                self.custom_color_params.tint_rgb
            } else {
                let c = theme_accent(self.state.settings.theme);
                [c.r() as f32 / 255.0, c.g() as f32 / 255.0, c.b() as f32 / 255.0]
            };

            let avail = ui.available_size();
            draw_viewport_3d(
                ui,
                &mut self.viewport_3d,
                hero_label,
                preview_rgb,
                &self.preview_hidden_parts,
                Vec2::new(avail.x.max(260.0), avail.y.max(320.0)),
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
                        ui.horizontal_wrapped(|ui| {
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
                        });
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
        ui.label("Manages loose config mods with CRC-checked backups. Your manual edits are preserved and Valve-written keybind/boot files are never touched.");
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
                            .filter_map(|p| p.file_name().and_then(|s| s.to_str()).map(|s| s.to_string()))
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
                            Err(e) => ui.label(RichText::new(e).color(Color32::from_rgb(245, 110, 110))),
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

                ui.label("Data Directory:");
                ui.horizontal(|ui| {
                    ui.label(RichText::new(self.data_dir.display().to_string()).monospace());
                    if ui.button("Open Folder").clicked() {
                        let _ = open::that(&self.data_dir);
                    }
                });
                ui.end_row();
            });
    }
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
            visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(54, 46, 52));
        }
        LauncherTheme::OccultGold => {
            visuals.panel_fill = Color32::from_rgb(20, 19, 17);
            visuals.window_fill = Color32::from_rgb(28, 26, 22);
            visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(34, 31, 26);
            visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(68, 59, 44));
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
