use crate::models::{ConflictInfo, DeployManifest, ModEntry, ModKind};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

const DEADLOCK_STEAM_APP_ID: &str = "1422450";
const MANIFEST_FILENAME: &str = ".hellcat_deployed.json";

/// Protected Valve-managed config files that should never be modified by loose config mods.
const PROTECTED_CFGS: &[&str] = &[
    "boot.vcfg",
    "user_keys_default.vcfg",
    "machine_convars.vcfg",
    "user_convars_0_slot0.vcfg",
];

pub fn gameinfo_path(deadlock_dir: &Path) -> PathBuf {
    deadlock_dir.join("game").join("citadel").join("gameinfo.gi")
}

pub fn addons_dir(deadlock_dir: &Path) -> PathBuf {
    deadlock_dir.join("game").join("citadel").join("addons")
}

pub fn cfg_dir(deadlock_dir: &Path) -> PathBuf {
    deadlock_dir.join("game").join("citadel").join("cfg")
}

pub fn is_valid_deadlock_dir(dir: &Path) -> bool {
    gameinfo_path(dir).is_file()
}

/// Scans standard Steam locations and `libraryfolders.vdf` across Windows, Linux, and macOS.
pub fn detect_deadlock_dir() -> Option<PathBuf> {
    let mut steam_roots: Vec<PathBuf> = Vec::new();

    #[cfg(target_os = "windows")]
    {
        steam_roots.push(PathBuf::from(r"C:\Program Files (x86)\Steam"));
        steam_roots.push(PathBuf::from(r"C:\Program Files\Steam"));
        steam_roots.push(PathBuf::from(r"D:\Steam"));
        steam_roots.push(PathBuf::from(r"D:\SteamLibrary"));
        steam_roots.push(PathBuf::from(r"E:\SteamLibrary"));
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let h = PathBuf::from(home);
            steam_roots.push(h.join(".local/share/Steam"));
            steam_roots.push(h.join(".steam/steam"));
            steam_roots.push(h.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"));
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let h = PathBuf::from(home);
            steam_roots.push(h.join("Library/Application Support/Steam"));
        }
    }

    let mut libraries = Vec::new();
    for root in &steam_roots {
        libraries.push(root.clone());
        let vdf = root.join("steamapps").join("libraryfolders.vdf");
        if let Ok(contents) = fs::read_to_string(&vdf) {
            for parsed in parse_steam_library_paths(&contents) {
                libraries.push(parsed);
            }
        }
    }

    for lib in libraries {
        let candidate = lib.join("steamapps").join("common").join("Deadlock");
        if is_valid_deadlock_dir(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn parse_steam_library_paths(vdf: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for line in vdf.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("\"path\"") {
            let parts: Vec<&str> = trimmed.split('"').collect();
            if parts.len() >= 4 {
                let raw = parts[3].replace("\\\\", "\\");
                paths.push(PathBuf::from(raw));
            }
        }
    }
    paths
}

pub fn is_gameinfo_patched(deadlock_dir: &Path) -> Result<bool, String> {
    let path = gameinfo_path(deadlock_dir);
    let text = fs::read_to_string(&path)
        .map_err(|e| format!("Failed reading '{}': {e}", path.display()))?;
    Ok(has_addons_search_path(&text))
}

fn has_addons_search_path(text: &str) -> bool {
    let mut in_search_paths = false;
    let mut depth = 0i32;

    for line in text.lines() {
        let code = strip_line_comment(line).trim();
        if !in_search_paths {
            if code.eq_ignore_ascii_case("SearchPaths") {
                in_search_paths = true;
                depth = 0;
            }
            continue;
        }
        if code.contains('{') {
            depth += 1;
        }
        if code.contains('}') {
            depth -= 1;
            if depth <= 0 {
                in_search_paths = false;
            }
        }
        let tokens: Vec<&str> = code.split_whitespace().collect();
        if tokens.len() >= 2
            && tokens[0].eq_ignore_ascii_case("Game")
            && tokens[1].eq_ignore_ascii_case("citadel/addons")
        {
            return true;
        }
    }
    false
}

/// Safely edits the live `gameinfo.gi` (never replaces a new Valve file with an old copy).
pub fn patch_gameinfo(deadlock_dir: &Path, enable_addons: bool) -> Result<String, String> {
    let path = gameinfo_path(deadlock_dir);
    let original = fs::read_to_string(&path)
        .map_err(|e| format!("Failed reading '{}': {e}", path.display()))?;

    let backup_path = path.with_extension("gi.hellcat_backup");
    if !backup_path.exists() {
        let _ = fs::write(&backup_path, &original);
    }

    let updated = transform_gameinfo_text(&original, enable_addons)?;
    if updated == original {
        return Ok(if enable_addons {
            "gameinfo.gi already configured for citadel/addons.".to_string()
        } else {
            "gameinfo.gi is already vanilla.".to_string()
        });
    }

    fs::write(&path, updated).map_err(|e| {
        format!(
            "Failed writing '{}' (check read-only permissions): {e}",
            path.display()
        )
    })?;

    Ok(if enable_addons {
        "Patched gameinfo.gi to load citadel/addons.".to_string()
    } else {
        "Removed citadel/addons from gameinfo.gi (vanilla mode).".to_string()
    })
}

fn transform_gameinfo_text(text: &str, enable_addons: bool) -> Result<String, String> {
    let line_ending = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out_lines: Vec<String> = Vec::new();
    let mut in_search_paths = false;
    let mut depth = 0i32;
    let mut inserted = false;
    let already_patched = has_addons_search_path(text);

    for line in text.lines() {
        let code = strip_line_comment(line).trim();

        if !in_search_paths && code.eq_ignore_ascii_case("SearchPaths") {
            in_search_paths = true;
            depth = 0;
            out_lines.push(line.to_string());
            continue;
        }

        if in_search_paths {
            if code.contains('{') {
                depth += 1;
            }

            let tokens: Vec<&str> = code.split_whitespace().collect();
            let is_addons_line = tokens.len() >= 2
                && tokens[0].eq_ignore_ascii_case("Game")
                && tokens[1].eq_ignore_ascii_case("citadel/addons");

            if !enable_addons && is_addons_line {
                continue;
            }

            let is_base_citadel_game = tokens.len() >= 2
                && tokens[0].eq_ignore_ascii_case("Game")
                && tokens[1].eq_ignore_ascii_case("citadel");

            if enable_addons && !already_patched && !inserted && is_base_citadel_game {
                let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
                out_lines.push(format!("{indent}Game\t\tcitadel/addons"));
                inserted = true;
            }

            if code.contains('}') {
                depth -= 1;
                if depth <= 0 {
                    in_search_paths = false;
                }
            }
        }

        out_lines.push(line.to_string());
    }

    if enable_addons && !already_patched && !inserted {
        return Err("Could not locate `Game citadel` inside SearchPaths in gameinfo.gi".to_string());
    }

    let mut result = out_lines.join(line_ending);
    if text.ends_with('\n') {
        result.push_str(line_ending);
    }
    Ok(result)
}

fn strip_line_comment(line: &str) -> &str {
    match line.find("//") {
        Some(idx) => &line[..idx],
        None => line,
    }
}

#[derive(Debug, Default)]
pub struct DeployReport {
    pub deployed_paks: usize,
    pub deployed_overlays: usize,
    pub deployed_cfgs: usize,
    pub restored_cfgs: usize,
    pub warnings: Vec<String>,
}

/// Deploys enabled VPK mods (plus non-destructive overlay VPKs) as `pak01_dir.vpk`..`pak99_dir.vpk`
/// and applies loose config mods with CRC-checked backup/restore.
pub fn deploy_mods(
    deadlock_dir: &Path,
    mods: &[ModEntry],
    overlays_dir: &Path,
    cfg_backups_dir: &Path,
) -> Result<DeployReport, String> {
    let addons = addons_dir(deadlock_dir);
    let cfg = cfg_dir(deadlock_dir);
    fs::create_dir_all(&addons).map_err(|e| format!("Failed creating addons dir: {e}"))?;
    fs::create_dir_all(&cfg).map_err(|e| format!("Failed creating cfg dir: {e}"))?;
    fs::create_dir_all(cfg_backups_dir)
        .map_err(|e| format!("Failed creating cfg backups dir: {e}"))?;

    let manifest_path = addons.join(MANIFEST_FILENAME);
    let prev_manifest: DeployManifest = fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    for old_vpk in &prev_manifest.deployed_vpks {
        let p = addons.join(old_vpk);
        if p.exists() {
            let _ = fs::remove_file(&p);
        }
    }

    let mut new_manifest = DeployManifest::default();
    let mut report = DeployReport::default();
    let mut pak_index: u32 = 1;

    for m in mods.iter().filter(|m| m.enabled && m.kind == ModKind::Vpk) {
        let overlay_path = overlays_dir.join(format!("{}_overlay.vpk", m.id));
        if m.has_overlay && overlay_path.is_file() {
            if pak_index > 99 {
                report
                    .warnings
                    .push("Reached Deadlock's 99 pakXX_dir.vpk slot limit!".to_string());
                break;
            }
            let target_name = format!("pak{pak_index:02}_dir.vpk");
            fs::copy(&overlay_path, addons.join(&target_name))
                .map_err(|e| format!("Failed copying overlay for '{}': {e}", m.name))?;
            new_manifest.deployed_vpks.push(target_name);
            pak_index += 1;
            report.deployed_overlays += 1;
        }

        for src_vpk in &m.files {
            if !src_vpk.is_file() {
                report.warnings.push(format!(
                    "Missing VPK file for '{}': {}",
                    m.name,
                    src_vpk.display()
                ));
                continue;
            }
            if pak_index > 99 {
                report
                    .warnings
                    .push("Reached Deadlock's 99 pakXX_dir.vpk slot limit!".to_string());
                break;
            }
            let target_name = format!("pak{pak_index:02}_dir.vpk");
            fs::copy(src_vpk, addons.join(&target_name))
                .map_err(|e| format!("Failed copying VPK for '{}': {e}", m.name))?;
            new_manifest.deployed_vpks.push(target_name);
            pak_index += 1;
            report.deployed_paks += 1;
        }
    }

    let mut desired_cfgs: BTreeMap<String, PathBuf> = BTreeMap::new();
    for m in mods.iter().filter(|m| m.enabled && m.kind == ModKind::Config) {
        for f in &m.files {
            let fname = match f.file_name().and_then(|s| s.to_str()) {
                Some(n) => n.to_string(),
                None => continue,
            };
            let lower = fname.to_ascii_lowercase();
            if PROTECTED_CFGS.contains(&lower.as_str()) {
                report
                    .warnings
                    .push(format!("Skipped protected game config '{fname}' in '{}'", m.name));
                continue;
            }
            desired_cfgs.entry(fname).or_insert_with(|| f.clone());
        }
    }

    for (old_cfg, deployed_crc) in &prev_manifest.deployed_cfgs {
        if desired_cfgs.contains_key(old_cfg) {
            continue;
        }
        let live_path = cfg.join(old_cfg);
        if live_path.is_file() {
            if let Ok(live_bytes) = fs::read(&live_path) {
                let current_crc = crc32fast::hash(&live_bytes);
                if current_crc != *deployed_crc {
                    report.warnings.push(format!(
                        "Preserved your manual edits in cfg/{old_cfg} instead of overwriting it."
                    ));
                    continue;
                }
            }
        }
        let backup = cfg_backups_dir.join(old_cfg);
        if backup.is_file() {
            let _ = fs::copy(&backup, &live_path);
            let _ = fs::remove_file(&backup);
            report.restored_cfgs += 1;
        } else if live_path.is_file() {
            let _ = fs::remove_file(&live_path);
            report.restored_cfgs += 1;
        }
    }

    for (fname, src_path) in &desired_cfgs {
        let live_path = cfg.join(fname);
        let backup = cfg_backups_dir.join(fname);
        if !prev_manifest.deployed_cfgs.contains_key(fname) && live_path.is_file() && !backup.exists()
        {
            let _ = fs::copy(&live_path, &backup);
        }
        let bytes = fs::read(src_path)
            .map_err(|e| format!("Failed reading config '{}': {e}", src_path.display()))?;
        let crc = crc32fast::hash(&bytes);
        fs::write(&live_path, &bytes)
            .map_err(|e| format!("Failed deploying cfg/{fname}: {e}"))?;
        new_manifest.deployed_cfgs.insert(fname.clone(), crc);
        report.deployed_cfgs += 1;
    }

    let manifest_json = serde_json::to_string_pretty(&new_manifest)
        .map_err(|e| format!("Failed serializing deploy manifest: {e}"))?;
    fs::write(&manifest_path, manifest_json)
        .map_err(|e| format!("Failed writing deploy manifest: {e}"))?;

    Ok(report)
}

/// Scans all enabled VPK mods for exact colliding internal VPK paths.
pub fn scan_conflicts(mods: &[ModEntry]) -> Vec<ConflictInfo> {
    let mut path_owners: HashMap<&str, Vec<usize>> = HashMap::new();
    for (idx, m) in mods.iter().enumerate() {
        if !m.enabled || m.kind != ModKind::Vpk {
            continue;
        }
        for p in &m.summary.all_paths {
            path_owners.entry(p.as_str()).or_default().push(idx);
        }
    }

    let mut pairs: BTreeMap<(usize, usize), Vec<String>> = BTreeMap::new();
    for (path, owners) in path_owners {
        if owners.len() < 2 {
            continue;
        }
        let winner = owners[0];
        for &loser in &owners[1..] {
            pairs.entry((winner, loser)).or_default().push(path.to_string());
        }
    }

    pairs
        .into_iter()
        .map(|((winner_idx, loser_idx), mut shared_paths)| {
            shared_paths.sort();
            ConflictInfo {
                winner_idx,
                winner_name: mods[winner_idx].name.clone(),
                loser_idx,
                loser_name: mods[loser_idx].name.clone(),
                shared_paths,
            }
        })
        .collect()
}

pub fn launch_deadlock(deadlock_dir: &Path, modded: bool) -> Result<String, String> {
    let msg = patch_gameinfo(deadlock_dir, modded)?;
    open::that(format!("steam://rungameid/{DEADLOCK_STEAM_APP_ID}"))
        .map_err(|e| format!("Failed to open Steam URL: {e}"))?;
    Ok(format!("{msg} Launching Deadlock via Steam..."))
}

fn restore_managed_cfgs(
    deadlock_dir: &Path,
    prev_manifest: &DeployManifest,
    cfg_backups_dir: &Path,
) -> (usize, Vec<String>) {
    let cfg = cfg_dir(deadlock_dir);
    let mut restored = 0usize;
    let mut notes = Vec::new();

    for (old_cfg, deployed_crc) in &prev_manifest.deployed_cfgs {
        let live_path = cfg.join(old_cfg);
        if live_path.is_file() {
            if let Ok(live_bytes) = fs::read(&live_path) {
                if crc32fast::hash(&live_bytes) != *deployed_crc {
                    notes.push(format!("Kept manual edits in cfg/{old_cfg}"));
                    continue;
                }
            }
        }
        let backup = cfg_backups_dir.join(old_cfg);
        if backup.is_file() {
            let _ = fs::copy(&backup, &live_path);
            let _ = fs::remove_file(&backup);
            restored += 1;
        } else if live_path.is_file() {
            let _ = fs::remove_file(&live_path);
            restored += 1;
        }
    }

    (restored, notes)
}

/// Removes only the `pakXX_dir.vpk` files & configs deployed by HELLCAT-RS.
pub fn clear_deployed_mods(deadlock_dir: &Path, cfg_backups_dir: &Path) -> Result<String, String> {
    let addons = addons_dir(deadlock_dir);
    let manifest_path = addons.join(MANIFEST_FILENAME);
    let prev_manifest: DeployManifest = fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    let mut removed_paks = 0usize;
    for old_vpk in &prev_manifest.deployed_vpks {
        let p = addons.join(old_vpk);
        if p.is_file() && fs::remove_file(&p).is_ok() {
            removed_paks += 1;
        }
    }

    let (restored_cfgs, notes) = restore_managed_cfgs(deadlock_dir, &prev_manifest, cfg_backups_dir);
    let _ = fs::remove_file(&manifest_path);

    let mut msg = format!(
        "Cleared {removed_paks} managed pak(s) from citadel/addons and restored {restored_cfgs} cfg(s)."
    );
    if !notes.is_empty() {
        msg.push_str(&format!(" ({})", notes.join(", ")));
    }
    Ok(msg)
}

/// Deletes ALL `.vpk` files inside `game/citadel/addons/` (including leftover paks from other
/// mod managers or manual installs) and restores managed configs. Never touches base game files.
pub fn clear_all_addon_paks(deadlock_dir: &Path, cfg_backups_dir: &Path) -> Result<String, String> {
    let addons = addons_dir(deadlock_dir);
    let manifest_path = addons.join(MANIFEST_FILENAME);
    let prev_manifest: DeployManifest = fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    let mut removed_paks = 0usize;
    if addons.is_dir() {
        let entries = fs::read_dir(&addons)
            .map_err(|e| format!("Failed reading '{}': {e}", addons.display()))?;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() {
                let is_vpk = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("vpk"))
                    .unwrap_or(false);
                if is_vpk && fs::remove_file(&p).is_ok() {
                    removed_paks += 1;
                }
            }
        }
    }

    let (restored_cfgs, notes) = restore_managed_cfgs(deadlock_dir, &prev_manifest, cfg_backups_dir);
    let _ = fs::remove_file(&manifest_path);

    let mut msg = format!(
        "Wiped {removed_paks} .vpk file(s) from citadel/addons and restored {restored_cfgs} cfg(s)."
    );
    if !notes.is_empty() {
        msg.push_str(&format!(" ({})", notes.join(", ")));
    }
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_GAMEINFO: &str = r#""GameInfo"
{
	FileSystem
	{
		SearchPaths
		{
			Game_Language		citadel_*LANGUAGE*
			Mod				citadel
			Write			citadel
			Game			citadel
			Mod				core
			Write			core
			Game			core
		}
	}
}
"#;

    #[test]
    fn test_patch_and_unpatch_gameinfo() {
        assert!(!has_addons_search_path(SAMPLE_GAMEINFO));
        let patched = transform_gameinfo_text(SAMPLE_GAMEINFO, true).expect("patch");
        assert!(has_addons_search_path(&patched));
        assert!(patched.contains("Game\t\tcitadel/addons"));

        let patched_again = transform_gameinfo_text(&patched, true).expect("patch2");
        assert_eq!(patched, patched_again);

        let reverted = transform_gameinfo_text(&patched, false).expect("unpatch");
        assert!(!has_addons_search_path(&reverted));
        assert_eq!(reverted, SAMPLE_GAMEINFO);
    }
}
