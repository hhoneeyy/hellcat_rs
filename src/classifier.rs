use crate::models::{ModCategory, VpkSummary, HERO_MAP};
use crate::vpk::VpkArchive;
use std::collections::HashMap;
use std::path::Path;

const EXTRA_HERO_TOKENS: &[(&str, &str)] = &[
    ("werewolf", "Silver (Werewolf)"),
    ("silver", "Silver (Werewolf)"),
    ("solomon", "Solomon"),
    ("fathom", "Fathom"),
    ("slork", "Fathom"),
    ("trapper", "Trapper"),
    ("wrecker", "Wrecker"),
    ("vampirebat", "Mina"),
    ("frank", "Victor"),
    ("bookworm", "Paige"),
    ("punkgoat", "Billy"),
    ("unicorn", "Celeste"),
    ("familiar", "Rem"),
    ("necro", "Graves"),
    ("priest", "Venator"),
    ("boho", "Boho"),
];

const RISKY_VDATA_PATHS: &[&str] = &[
    "scripts/heroes.vdata_c",
    "scripts/abilities.vdata_c",
    "scripts/misc.vdata_c",
    "scripts/generic_data.vdata_c",
    "scripts/npc_units.vdata_c",
];

pub fn classify_vpk_files(vpk_paths: &[std::path::PathBuf]) -> Result<(ModCategory, VpkSummary), String> {
    let mut summary = VpkSummary::default();
    let mut hero_votes: HashMap<&'static str, usize> = HashMap::new();

    for path in vpk_paths {
        let archive = VpkArchive::open(path)?;
        for entry_path in archive.list_files() {
            summary.total_files += 1;

            if entry_path.ends_with(".vmdl_c") {
                summary.model_files.push(entry_path.clone());
            } else if entry_path.ends_with(".vtex_c") {
                summary.texture_files.push(entry_path.clone());
            } else if entry_path.ends_with(".vmat_c") {
                summary.material_files.push(entry_path.clone());
            } else if entry_path.ends_with(".vsnd_c")
                || entry_path.ends_with(".vsndevts_c")
                || entry_path.starts_with("sounds/")
            {
                summary.sound_files += 1;
            }

            if entry_path.starts_with("panorama/")
                || entry_path.ends_with(".vxml_c")
                || entry_path.ends_with(".vcss_c")
                || entry_path.ends_with(".vjs_c")
            {
                summary.hud_files += 1;
            }

            if RISKY_VDATA_PATHS.iter().any(|risky| entry_path == *risky) {
                summary.risky_vdata_files.push(entry_path.clone());
            }

            if let Some(hero) = detect_hero_from_path(&entry_path) {
                let weight = if entry_path.contains("models/heroes") { 5 } else { 1 };
                *hero_votes.entry(hero).or_insert(0) += weight;
            }

            summary.all_paths.push(entry_path);
        }
    }

    summary.all_paths.sort();
    summary.all_paths.dedup();
    summary.risky_vdata_files.sort();
    summary.risky_vdata_files.dedup();

    let top_hero = hero_votes
        .into_iter()
        .max_by_key(|(_, score)| *score)
        .map(|(name, _)| name.to_string());

    summary.detected_hero = top_hero.clone();

    let category = if let Some(hero) = top_hero {
        if !summary.model_files.is_empty()
            || !summary.texture_files.is_empty()
            || !summary.material_files.is_empty()
        {
            ModCategory::HeroSkin(hero)
        } else if summary.sound_files > 0 {
            ModCategory::Sound
        } else {
            ModCategory::Interface
        }
    } else if summary.sound_files > 0 && summary.hud_files == 0 && summary.model_files.is_empty() {
        ModCategory::Sound
    } else if summary.hud_files > 0 {
        ModCategory::Interface
    } else {
        ModCategory::Other
    };

    Ok((category, summary))
}

fn detect_hero_from_path(path: &str) -> Option<&'static str> {
    let lower = path.to_ascii_lowercase();
    let is_hero_area = lower.contains("heroes_staging/")
        || lower.contains("heroes_wip/")
        || lower.contains("models/heroes/")
        || lower.contains("images/heroes/")
        || lower.contains("sounds/vo/");

    if !is_hero_area {
        return None;
    }

    for segment in lower.split('/') {
        for (token, display) in HERO_MAP.iter().chain(EXTRA_HERO_TOKENS.iter()) {
            if segment == *token
                || segment.starts_with(&format!("{token}_"))
                || segment.starts_with(&format!("hero_{token}"))
            {
                return Some(*display);
            }
        }
    }
    None
}

pub fn is_cfg_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    name.ends_with(".cfg") || name == "video.txt"
}
