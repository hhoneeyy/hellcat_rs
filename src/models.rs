use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Maps internal Deadlock Source 2 folder/asset tokens to Hero display names.
pub const HERO_MAP: &[(&str, &str)] = &[
    ("atlas", "Abrams"),
    ("abrams", "Abrams"),
    ("apollo", "Apollo"),
    ("bebop", "Bebop"),
    ("billy", "Billy"),
    ("nano", "Calico"),
    ("calico", "Calico"),
    ("celeste", "Celeste"),
    ("doorman", "Doorman"),
    ("drifter", "Drifter"),
    ("dynamo", "Dynamo"),
    ("orion", "Grey Talon"),
    ("grey_talon", "Grey Talon"),
    ("haze", "Haze"),
    ("astro", "Holliday"),
    ("holliday", "Holliday"),
    ("inferno", "Infernus"),
    ("infernus", "Infernus"),
    ("tengu", "Ivy"),
    ("ivy", "Ivy"),
    ("kelvin", "Kelvin"),
    ("ghost", "Lady Geist"),
    ("lady_geist", "Lady Geist"),
    ("lash", "Lash"),
    ("forge", "McGinnis"),
    ("mcginnis", "McGinnis"),
    ("mina", "Mina"),
    ("mirage", "Mirage"),
    ("krill", "Mo & Krill"),
    ("digger", "Mo & Krill"),
    ("paige", "Paige"),
    ("chrono", "Paradox"),
    ("paradox", "Paradox"),
    ("synth", "Pocket"),
    ("pocket", "Pocket"),
    ("rem", "Rem"),
    ("gigawatt", "Seven"),
    ("seven", "Seven"),
    ("shiv", "Shiv"),
    ("magician", "Sinclair"),
    ("sinclair", "Sinclair"),
    ("victor", "Victor"),
    ("hornet", "Vindicta"),
    ("vindicta", "Vindicta"),
    ("violet", "Violet"),
    ("viscous", "Viscous"),
    ("kali", "Vyper"),
    ("viper", "Vyper"),
    ("vyper", "Vyper"),
    ("warden", "Warden"),
    ("wraith", "Wraith"),
    ("yamato", "Yamato"),
];

pub fn all_hero_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = HERO_MAP.iter().map(|(_, display)| *display).collect();
    names.sort_unstable();
    names.dedup();
    names
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum LauncherTheme {
    #[default]
    HellcatCrimson,
    OccultGold,
    MidnightSlate,
    ParchmentLight,
}

impl LauncherTheme {
    pub fn label(self) -> &'static str {
        match self {
            Self::HellcatCrimson => "Hellcat Crimson",
            Self::OccultGold => "Deadlock Occult Gold",
            Self::MidnightSlate => "Midnight Slate",
            Self::ParchmentLight => "Parchment Light",
        }
    }

    pub const ALL: [Self; 4] = [
        Self::HellcatCrimson,
        Self::OccultGold,
        Self::MidnightSlate,
        Self::ParchmentLight,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModCategory {
    HeroSkin(String),
    Sound,
    Interface,
    Config,
    Other,
}

impl ModCategory {
    pub fn badge(&self) -> String {
        match self {
            Self::HeroSkin(hero) => format!("Hero: {hero}"),
            Self::Sound => "Sound".to_string(),
            Self::Interface => "Interface / HUD".to_string(),
            Self::Config => "Config".to_string(),
            Self::Other => "Other".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModKind {
    Vpk,
    Config,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VpkSummary {
    pub total_files: usize,
    pub model_files: Vec<String>,
    pub texture_files: Vec<String>,
    pub material_files: Vec<String>,
    pub sound_files: usize,
    pub hud_files: usize,
    pub all_paths: Vec<String>,
    pub detected_hero: Option<String>,
    /// Flags mods shipping global scripts/*.vdata_c that can wipe Valve patches.
    pub risky_vdata_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModEntry {
    pub id: String,
    pub name: String,
    pub author: String,
    pub enabled: bool,
    pub kind: ModKind,
    pub category: ModCategory,
    /// Relative or absolute paths to `.vpk` or `.cfg` files stored in our library folder.
    pub files: Vec<PathBuf>,
    pub summary: VpkSummary,
    /// Optional GameBanana metadata for update checking & license checks.
    pub gb_model: Option<String>,
    pub gb_id: Option<u64>,
    pub gb_url: Option<String>,
    pub gb_updated_ts: u64,
    pub gb_update_available: Option<u64>,
    /// False if the GameBanana author explicitly disallowed modifications/redistribution.
    #[serde(default = "default_true")]
    pub allow_customize: bool,
    /// True if a non-destructive overlay VPK exists for this mod.
    #[serde(default)]
    pub has_overlay: bool,
    /// Optional hidden material/texture paths saved for overlay generation.
    #[serde(default)]
    pub hidden_parts: Vec<String>,
    /// Optional cloth toggles saved for preview & metadata.
    #[serde(default)]
    pub cloth_disabled: Vec<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModPreset {
    pub name: String,
    pub enabled_mod_ids: Vec<String>,
    pub load_order_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub deadlock_dir: Option<PathBuf>,
    pub theme: LauncherTheme,
    pub hideout_backdrop: bool,
    pub auto_deploy_on_launch: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            deadlock_dir: crate::deadlock::detect_deadlock_dir(),
            theme: LauncherTheme::HellcatCrimson,
            hideout_backdrop: true,
            auto_deploy_on_launch: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LibraryState {
    pub settings: AppSettings,
    /// Ordered from highest priority (`pak01_dir.vpk`) to lowest priority.
    pub mods: Vec<ModEntry>,
    pub presets: Vec<ModPreset>,
}

#[derive(Debug, Clone)]
pub struct ConflictInfo {
    pub winner_idx: usize,
    pub winner_name: String,
    pub loser_idx: usize,
    pub loser_name: String,
    pub shared_paths: Vec<String>,
}

/// Manifest stored in `citadel/addons/.hellcat_deployed.json` so we only touch our own deployed files.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DeployManifest {
    pub deployed_vpks: Vec<String>,
    /// Map of cfg filename -> CRC32 of the file we deployed (to preserve user edits).
    pub deployed_cfgs: BTreeMap<String, u32>,
}
