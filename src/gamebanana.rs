use reqwest::blocking::Client;
use serde::Deserialize;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use url::Url;

pub const DEADLOCK_GAME_ID: u64 = 20948;

pub fn validate_gamebanana_url(raw: &str) -> Result<Url, String> {
    let parsed = Url::parse(raw).map_err(|e| format!("Invalid URL: {e}"))?;
    if parsed.scheme() != "https" {
        return Err("Refused non-HTTPS download URL.".to_string());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "URL missing host.".to_string())?
        .to_ascii_lowercase();
    if host == "gamebanana.com" || host.ends_with(".gamebanana.com") {
        Ok(parsed)
    } else {
        Err(format!(
            "Security block: refused host '{host}' (only gamebanana.com is allowed)."
        ))
    }
}

#[derive(Debug, Clone)]
pub struct OneClickRequest {
    pub download_url: String,
    pub model: String,
    pub id: u64,
}

pub fn parse_one_click_url(arg: &str) -> Option<OneClickRequest> {
    let stripped = arg
        .strip_prefix("hellcat-rs://")
        .or_else(|| arg.strip_prefix("hellcat://"))
        .or_else(|| arg.strip_prefix("deadlock-mod://"))?;
    let parts: Vec<&str> = stripped.split(',').collect();
    if parts.is_empty() {
        return None;
    }
    let download_url = parts[0].to_string();
    validate_gamebanana_url(&download_url).ok()?;
    let model = parts.get(1).copied().unwrap_or("Mod").to_string();
    let id = parts.get(2).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    Some(OneClickRequest {
        download_url,
        model,
        id,
    })
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct GbSubmitter {
    #[serde(rename = "_sName", default)]
    pub name: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct GbImage {
    #[serde(rename = "_sBaseUrl", default)]
    pub base_url: String,
    #[serde(rename = "_sFile220", default)]
    pub file_220: String,
    #[serde(rename = "_sFile530", default)]
    pub file_530: String,
    #[serde(rename = "_sFile", default)]
    pub file: String,
}

impl GbImage {
    pub fn thumb_url(&self) -> Option<String> {
        if self.base_url.is_empty() {
            return None;
        }
        let chosen = if !self.file_530.is_empty() {
            &self.file_530
        } else if !self.file_220.is_empty() {
            &self.file_220
        } else if !self.file.is_empty() {
            &self.file
        } else {
            return None;
        };
        Some(format!("{}/{}", self.base_url.trim_end_matches('/'), chosen))
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct GbPreviewMedia {
    #[serde(rename = "_aImages", default)]
    pub images: Vec<GbImage>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct GbPreviewContent {
    #[serde(default)]
    pub screenshot: Option<GbImage>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct GbRootCategory {
    #[serde(rename = "_sName", default)]
    pub name: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct GbModSummary {
    #[serde(rename = "_idRow", default)]
    pub id: u64,
    #[serde(rename = "_sModelName", default)]
    pub model_name: String,
    #[serde(rename = "_sName", default)]
    pub name: String,
    #[serde(rename = "_sProfileUrl", default)]
    pub profile_url: String,
    #[serde(rename = "_tsDateUpdated", default)]
    pub date_updated: u64,
    #[serde(rename = "_tsDateModified", default)]
    pub date_modified: u64,
    #[serde(rename = "_nLikeCount", default)]
    pub likes: u64,
    #[serde(rename = "_nViewCount", default)]
    pub views: u64,
    #[serde(rename = "_aSubmitter", default)]
    pub submitter: GbSubmitter,
    #[serde(rename = "_aPreviewMedia", default)]
    pub preview_media: GbPreviewMedia,
    #[serde(rename = "_aPreviewContent", default)]
    pub preview_content: GbPreviewContent,
    #[serde(rename = "_aRootCategory", default)]
    pub root_category: GbRootCategory,
}

impl GbModSummary {
    pub fn thumbnail(&self) -> Option<String> {
        self.preview_media
            .images
            .first()
            .and_then(|i| i.thumb_url())
            .or_else(|| self.preview_content.screenshot.as_ref().and_then(|i| i.thumb_url()))
    }
}

#[derive(Debug, Deserialize, Default)]
struct SubfeedResponse {
    #[serde(rename = "_aRecords", default)]
    records: Vec<GbModSummary>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct GbFile {
    #[serde(rename = "_idRow", default)]
    pub id: u64,
    #[serde(rename = "_sFile", default)]
    pub filename: String,
    #[serde(rename = "_nFilesize", default)]
    pub filesize: u64,
    #[serde(rename = "_sDescription", default)]
    pub description: String,
    #[serde(rename = "_sDownloadUrl", default)]
    pub download_url: String,
    #[serde(rename = "_bContainsExe", default)]
    pub contains_exe: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct GbModDetail {
    #[serde(rename = "_idRow", default)]
    pub id: u64,
    #[serde(rename = "_sName", default)]
    pub name: String,
    #[serde(rename = "_sText", default)]
    pub text_html: String,
    #[serde(rename = "_sProfileUrl", default)]
    pub profile_url: String,
    #[serde(rename = "_tsDateUpdated", default)]
    pub date_updated: u64,
    #[serde(rename = "_tsDateModified", default)]
    pub date_modified: u64,
    #[serde(rename = "_aSubmitter", default)]
    pub submitter: GbSubmitter,
    #[serde(rename = "_aPreviewMedia", default)]
    pub preview_media: GbPreviewMedia,
    #[serde(rename = "_aFiles", default)]
    pub files: Vec<GbFile>,
    #[serde(rename = "_aRequirements", default)]
    pub requirements: serde_json::Value,
    #[serde(rename = "_aLicenseChecklist", default)]
    pub license_checklist: serde_json::Value,
}

impl GbModDetail {
    pub fn plain_description(&self) -> String {
        strip_html(&self.text_html)
    }

    pub fn allows_customize(&self) -> bool {
        if let Some(no_list) = self.license_checklist.get("no").and_then(|v| v.as_array()) {
            for item in no_list {
                if let Some(s) = item.as_str() {
                    let lower = s.to_ascii_lowercase();
                    if lower.contains("modif") || lower.contains("deriv") || lower.contains("edit") {
                        return false;
                    }
                }
            }
        }
        true
    }

    pub fn requirement_links(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        if let Some(arr) = self.requirements.as_array() {
            for entry in arr {
                if let Some(pair) = entry.as_array() {
                    let title = pair.first().and_then(|v| v.as_str()).unwrap_or("Base Mod");
                    let link = pair.get(1).and_then(|v| v.as_str()).unwrap_or("");
                    if !title.is_empty() {
                        out.push((title.to_string(), link.to_string()));
                    }
                }
            }
        }
        out
    }

    pub fn effective_updated(&self) -> u64 {
        self.date_updated.max(self.date_modified)
    }
}

pub struct GameBananaClient {
    http: Client,
}

impl GameBananaClient {
    pub fn new() -> Self {
        let http = Client::builder()
            .user_agent("hellcat-rs/0.2.0 (Deadlock Mod Launcher)")
            .gzip(true)
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self { http }
    }

    pub fn fetch_subfeed(
        &self,
        section: &str,
        sort: &str,
        search: &str,
        page: u32,
    ) -> Result<Vec<GbModSummary>, String> {
        let trimmed_search = search.trim();
        let url = if !trimmed_search.is_empty() {
            let mut u = Url::parse("https://gamebanana.com/apiv11/Util/Search/Results")
                .map_err(|e| format!("URL build error: {e}"))?;
            {
                let mut q = u.query_pairs_mut();
                q.append_pair("_sModelName", section);
                q.append_pair("_idGameRow", &DEADLOCK_GAME_ID.to_string());
                q.append_pair("_sOrder", "best_match");
                q.append_pair("_sSearchString", trimmed_search);
                q.append_pair("_nPage", &page.max(1).to_string());
                q.append_pair("_nPerpage", "15");
            }
            u
        } else {
            let safe_sort = match sort {
                "new" | "updated" | "default" => sort,
                _ => "default",
            };
            let mut u = Url::parse(&format!(
                "https://gamebanana.com/apiv11/Game/{DEADLOCK_GAME_ID}/Subfeed"
            ))
            .map_err(|e| format!("URL build error: {e}"))?;
            {
                let mut q = u.query_pairs_mut();
                q.append_pair("_nPage", &page.max(1).to_string());
                q.append_pair("_nPerpage", "15");
                q.append_pair("_sSort", safe_sort);
                q.append_pair("_csvModelInclusions", section);
            }
            u
        };

        let resp = self
            .http
            .get(url)
            .send()
            .map_err(|e| format!("GameBanana request failed: {e}"))?;

        if !resp.status().is_success() {
            return Err(format!("GameBanana returned HTTP {}", resp.status()));
        }

        let parsed: SubfeedResponse = resp
            .json()
            .map_err(|e| format!("Failed decoding GameBanana JSON: {e}"))?;
        Ok(parsed.records)
    }

    pub fn fetch_profile(&self, model: &str, id: u64) -> Result<GbModDetail, String> {
        let safe_model = match model {
            "Mod" | "Sound" | "Script" | "Tool" => model,
            _ => "Mod",
        };
        let url = format!("https://gamebanana.com/apiv11/{safe_model}/{id}/ProfilePage");
        let resp = self
            .http
            .get(&url)
            .send()
            .map_err(|e| format!("Failed fetching mod profile: {e}"))?;

        if !resp.status().is_success() {
            return Err(format!("GameBanana ProfilePage HTTP {}", resp.status()));
        }

        resp.json::<GbModDetail>()
            .map_err(|e| format!("Failed parsing ProfilePage JSON: {e}"))
    }

    pub fn fetch_image_bytes(&self, image_url: &str) -> Result<Vec<u8>, String> {
        validate_gamebanana_url(image_url)?;
        let resp = self
            .http
            .get(image_url)
            .send()
            .map_err(|e| format!("Image fetch error: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Image HTTP {}", resp.status()));
        }
        resp.bytes()
            .map(|b| b.to_vec())
            .map_err(|e| format!("Image read error: {e}"))
    }

    pub fn download_and_extract(
        &self,
        download_url: &str,
        filename: &str,
        dest_dir: &Path,
    ) -> Result<Vec<PathBuf>, String> {
        validate_gamebanana_url(download_url)?;
        fs::create_dir_all(dest_dir).map_err(|e| format!("Failed creating mod dir: {e}"))?;

        let resp = self
            .http
            .get(download_url)
            .send()
            .map_err(|e| format!("Download failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Download HTTP {}", resp.status()));
        }
        let bytes = resp
            .bytes()
            .map_err(|e| format!("Failed reading download body: {e}"))?;

        let temp_file = dest_dir.join(format!("_download_{}", sanitize_filename(filename)));
        {
            let mut f = File::create(&temp_file)
                .map_err(|e| format!("Failed creating temp file: {e}"))?;
            f.write_all(&bytes)
                .map_err(|e| format!("Failed writing temp file: {e}"))?;
        }

        let extracted = extract_mod_file(&temp_file, dest_dir);
        let _ = fs::remove_file(&temp_file);
        extracted
    }
}

pub fn extract_mod_file(src_path: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>, String> {
    fs::create_dir_all(dest_dir).map_err(|e| format!("Failed creating dest dir: {e}"))?;
    let lower_name = src_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if lower_name.ends_with(".vpk") || lower_name.ends_with(".cfg") || lower_name == "video.txt" {
        let clean = sanitize_filename(
            src_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("mod.vpk"),
        );
        let out = dest_dir.join(clean);
        fs::copy(src_path, &out).map_err(|e| format!("Copy failed: {e}"))?;
        return Ok(vec![out]);
    }

    if lower_name.ends_with(".zip") {
        return extract_zip_safe(src_path, dest_dir);
    }

    if lower_name.ends_with(".7z") {
        return extract_7z_safe(src_path, dest_dir);
    }

    if lower_name.ends_with(".rar") {
        return Err(
            "RAR archives use a proprietary format. Extract the .vpk manually and use 'Import Local Mod'."
                .to_string(),
        );
    }

    Err(format!("Unsupported file type: '{lower_name}'"))
}

fn is_allowed_mod_payload(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    name.ends_with(".vpk") || name.ends_with(".cfg") || name == "video.txt"
}

fn extract_zip_safe(zip_path: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let file = File::open(zip_path).map_err(|e| format!("Failed opening ZIP: {e}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("Invalid ZIP archive: {e}"))?;
    let mut extracted = Vec::new();

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("ZIP entry error: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let safe_rel = match entry.enclosed_name() {
            Some(p) => p.to_path_buf(),
            None => continue,
        };
        if !is_allowed_mod_payload(&safe_rel) {
            continue;
        }
        let base_name = sanitize_filename(
            safe_rel
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file.vpk"),
        );
        let out_path = unique_dest_path(dest_dir, &base_name);
        let mut out_file = File::create(&out_path)
            .map_err(|e| format!("Failed creating extracted file: {e}"))?;
        std::io::copy(&mut entry, &mut out_file)
            .map_err(|e| format!("Failed extracting ZIP entry: {e}"))?;
        extracted.push(out_path);
    }

    if extracted.is_empty() {
        return Err("No .vpk or .cfg files were found inside the ZIP archive.".to_string());
    }
    Ok(extracted)
}

fn extract_7z_safe(archive_path: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let staging = dest_dir.join("_7z_staging");
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| format!("Failed creating 7z staging dir: {e}"))?;

    if let Err(err) = sevenz_rust2::decompress_file(archive_path, &staging)
        .map_err(|e| format!("Failed extracting 7z archive: {e}"))
    {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }

    let mut extracted = Vec::new();
    collect_allowed_files_recursive(&staging, dest_dir, &mut extracted)?;
    let _ = fs::remove_dir_all(&staging);

    if extracted.is_empty() {
        return Err("No .vpk or .cfg files were found inside the 7z archive.".to_string());
    }
    Ok(extracted)
}

fn collect_allowed_files_recursive(
    dir: &Path,
    dest_dir: &Path,
    out: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("Read dir error: {e}"))?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_allowed_files_recursive(&p, dest_dir, out)?;
        } else if p.is_file() && is_allowed_mod_payload(&p) {
            let name = sanitize_filename(
                p.file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("mod.vpk"),
            );
            let target = unique_dest_path(dest_dir, &name);
            fs::copy(&p, &target).map_err(|e| format!("Failed copying extracted file: {e}"))?;
            out.push(target);
        }
    }
    Ok(())
}

fn unique_dest_path(dir: &Path, filename: &str) -> PathBuf {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let stem = Path::new(filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("mod");
    let ext = Path::new(filename)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    for i in 1..1000 {
        let alt = if ext.is_empty() {
            dir.join(format!("{stem}_{i}"))
        } else {
            dir.join(format!("{stem}_{i}.{ext}"))
        };
        if !alt.exists() {
            return alt;
        }
    }
    candidate
}

fn sanitize_filename(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.trim().is_empty() {
        "file.vpk".to_string()
    } else {
        cleaned
    }
}

fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    let normalized = html
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("</p>", "\n\n")
        .replace("</li>", "\n");
    for ch in normalized.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .trim()
        .to_string()
}
