use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const VPK_SIGNATURE: u32 = 0x55aa_1234;
const VPK_EMBEDDED_ARCHIVE: u16 = 0x7fff;
const VPK_TERMINATOR: u16 = 0xffff;

#[derive(Debug, Clone)]
pub struct VpkEntry {
    pub path: String,
    pub crc32: u32,
    pub archive_index: u16,
    pub entry_offset: u32,
    pub entry_length: u32,
    pub preload_data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct VpkArchive {
    pub dir_path: PathBuf,
    pub version: u32,
    pub header_size: u64,
    pub tree_size: u64,
    pub entries: BTreeMap<String, VpkEntry>,
}

impl VpkArchive {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        let dir_path = path.as_ref().to_path_buf();
        let file = File::open(&dir_path)
            .map_err(|e| format!("Failed to open VPK '{}': {e}", dir_path.display()))?;
        let mut r = BufReader::new(file);

        let signature = read_u32(&mut r)?;
        if signature != VPK_SIGNATURE {
            return Err(format!(
                "Invalid VPK signature 0x{signature:08x} in '{}'",
                dir_path.display()
            ));
        }

        let version = read_u32(&mut r)?;
        let tree_size = read_u32(&mut r)? as u64;

        let header_size: u64 = match version {
            1 => 12,
            2 => {
                let _file_data_section_size = read_u32(&mut r)?;
                let _archive_md5_section_size = read_u32(&mut r)?;
                let _other_md5_section_size = read_u32(&mut r)?;
                let _signature_section_size = read_u32(&mut r)?;
                28
            }
            other => return Err(format!("Unsupported VPK version: {other}")),
        };

        let mut tree_buf = vec![0u8; tree_size as usize];
        r.read_exact(&mut tree_buf)
            .map_err(|e| format!("Failed to read VPK directory tree: {e}"))?;

        let mut cursor = std::io::Cursor::new(tree_buf);
        let mut entries = BTreeMap::new();

        loop {
            let ext = read_cstring(&mut cursor)?;
            if ext.is_empty() {
                break;
            }
            loop {
                let dir = read_cstring(&mut cursor)?;
                if dir.is_empty() {
                    break;
                }
                loop {
                    let name = read_cstring(&mut cursor)?;
                    if name.is_empty() {
                        break;
                    }

                    let crc32 = read_u32(&mut cursor)?;
                    let preload_bytes = read_u16(&mut cursor)?;
                    let archive_index = read_u16(&mut cursor)?;
                    let entry_offset = read_u32(&mut cursor)?;
                    let entry_length = read_u32(&mut cursor)?;
                    let terminator = read_u16(&mut cursor)?;
                    if terminator != VPK_TERMINATOR {
                        return Err(format!("Corrupt VPK entry terminator: 0x{terminator:04x}"));
                    }

                    let mut preload_data = vec![0u8; preload_bytes as usize];
                    if preload_bytes > 0 {
                        cursor
                            .read_exact(&mut preload_data)
                            .map_err(|e| format!("Failed reading VPK preload bytes: {e}"))?;
                    }

                    let full_path = build_vpk_path(&dir, &name, &ext);
                    entries.insert(
                        full_path.clone(),
                        VpkEntry {
                            path: full_path,
                            crc32,
                            archive_index,
                            entry_offset,
                            entry_length,
                            preload_data,
                        },
                    );
                }
            }
        }

        Ok(Self {
            dir_path,
            version,
            header_size,
            tree_size,
            entries,
        })
    }

    pub fn list_files(&self) -> Vec<String> {
        self.entries.keys().cloned().collect()
    }

    pub fn read_file(&self, internal_path: &str) -> Result<Vec<u8>, String> {
        let normalized = normalize_path(internal_path);
        let entry = self
            .entries
            .get(&normalized)
            .ok_or_else(|| format!("Entry '{normalized}' not found in VPK"))?;

        let mut out = Vec::with_capacity(entry.preload_data.len() + entry.entry_length as usize);
        out.extend_from_slice(&entry.preload_data);

        if entry.entry_length > 0 {
            let (archive_path, offset) = if entry.archive_index == VPK_EMBEDDED_ARCHIVE {
                (
                    self.dir_path.clone(),
                    self.header_size + self.tree_size + entry.entry_offset as u64,
                )
            } else {
                let stem = self
                    .dir_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("pak01_dir.vpk");
                let replaced = stem.replace("_dir.vpk", &format!("_{:03}.vpk", entry.archive_index));
                (
                    self.dir_path.with_file_name(replaced),
                    entry.entry_offset as u64,
                )
            };

            let mut file = File::open(&archive_path)
                .map_err(|e| format!("Failed to open VPK data archive '{}': {e}", archive_path.display()))?;
            file.seek(SeekFrom::Start(offset))
                .map_err(|e| format!("Failed to seek in VPK: {e}"))?;
            let mut body = vec![0u8; entry.entry_length as usize];
            file.read_exact(&mut body)
                .map_err(|e| format!("Failed to read VPK entry body: {e}"))?;
            out.extend_from_slice(&body);
        }

        Ok(out)
    }
}

/// Writes a self-contained single-file VPK v2 archive (all payloads embedded with archive_index = 0x7fff).
/// Ideal for Deadlock overlay VPKs (`pakXX_dir.vpk`).
pub fn write_single_file_vpk(
    output_path: impl AsRef<Path>,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
    // Group by extension -> directory -> (filename, bytes)
    let mut tree_map: BTreeMap<String, BTreeMap<String, Vec<(String, &[u8])>>> = BTreeMap::new();

    for (raw_path, bytes) in files {
        let norm = normalize_path(raw_path);
        if norm.is_empty() {
            continue;
        }
        let (dir, filename, ext) = split_vpk_path(&norm);
        tree_map
            .entry(ext)
            .or_default()
            .entry(dir)
            .or_default()
            .push((filename, bytes.as_slice()));
    }

    let mut tree_bytes: Vec<u8> = Vec::new();
    let mut data_blob: Vec<u8> = Vec::new();

    for (ext, dirs) in &tree_map {
        write_cstring(&mut tree_bytes, ext);
        for (dir, items) in dirs {
            write_cstring(&mut tree_bytes, dir);
            for (name, payload) in items {
                write_cstring(&mut tree_bytes, name);

                let crc = crc32fast::hash(payload);
                let entry_offset = data_blob.len() as u32;
                let entry_length = payload.len() as u32;
                data_blob.extend_from_slice(payload);

                tree_bytes.extend_from_slice(&crc.to_le_bytes());
                tree_bytes.extend_from_slice(&0u16.to_le_bytes()); // preload_bytes
                tree_bytes.extend_from_slice(&VPK_EMBEDDED_ARCHIVE.to_le_bytes());
                tree_bytes.extend_from_slice(&entry_offset.to_le_bytes());
                tree_bytes.extend_from_slice(&entry_length.to_le_bytes());
                tree_bytes.extend_from_slice(&VPK_TERMINATOR.to_le_bytes());
            }
            tree_bytes.push(0); // end filenames in dir
        }
        tree_bytes.push(0); // end dirs in ext
    }
    tree_bytes.push(0); // end tree

    if let Some(parent) = output_path.as_ref().parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating output directory: {e}"))?;
    }

    let mut out = File::create(output_path.as_ref())
        .map_err(|e| format!("Failed creating VPK '{}': {e}", output_path.as_ref().display()))?;

    // VPK v2 28-byte header
    out.write_all(&VPK_SIGNATURE.to_le_bytes()).map_err(io_err)?;
    out.write_all(&2u32.to_le_bytes()).map_err(io_err)?;
    out.write_all(&(tree_bytes.len() as u32).to_le_bytes()).map_err(io_err)?;
    out.write_all(&(data_blob.len() as u32).to_le_bytes()).map_err(io_err)?;
    out.write_all(&0u32.to_le_bytes()).map_err(io_err)?; // archive_md5_section_size
    out.write_all(&0u32.to_le_bytes()).map_err(io_err)?; // other_md5_section_size
    out.write_all(&0u32.to_le_bytes()).map_err(io_err)?; // signature_section_size

    out.write_all(&tree_bytes).map_err(io_err)?;
    out.write_all(&data_blob).map_err(io_err)?;
    out.flush().map_err(io_err)?;
    Ok(())
}

fn io_err(e: std::io::Error) -> String {
    format!("VPK I/O error: {e}")
}

pub fn normalize_path(path: &str) -> String {
    path.replace('\\', "/")
        .trim_start_matches('/')
        .to_ascii_lowercase()
}

fn build_vpk_path(dir: &str, name: &str, ext: &str) -> String {
    let mut s = String::new();
    if dir != " " && !dir.is_empty() {
        s.push_str(dir);
        s.push('/');
    }
    s.push_str(name);
    if ext != " " && !ext.is_empty() {
        s.push('.');
        s.push_str(ext);
    }
    normalize_path(&s)
}

fn split_vpk_path(norm: &str) -> (String, String, String) {
    let (dir, file_part) = match norm.rfind('/') {
        Some(idx) => (norm[..idx].to_string(), &norm[idx + 1..]),
        None => (" ".to_string(), norm),
    };
    let (name, ext) = match file_part.rfind('.') {
        Some(idx) if idx > 0 => (file_part[..idx].to_string(), file_part[idx + 1..].to_string()),
        _ => (file_part.to_string(), " ".to_string()),
    };
    (dir, name, ext)
}

fn write_cstring(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
}

fn read_cstring<R: Read>(r: &mut R) -> Result<String, String> {
    let mut bytes = Vec::new();
    let mut b = [0u8; 1];
    loop {
        r.read_exact(&mut b)
            .map_err(|e| format!("Unexpected EOF reading VPK string: {e}"))?;
        if b[0] == 0 {
            break;
        }
        bytes.push(b[0]);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn read_u16<R: Read>(r: &mut R) -> Result<u16, String> {
    let mut buf = [0u8; 2];
    r.read_exact(&mut buf)
        .map_err(|e| format!("Unexpected EOF reading u16: {e}"))?;
    Ok(u16::from_le_bytes(buf))
}

fn read_u32<R: Read>(r: &mut R) -> Result<u32, String> {
    let mut buf = [0u8; 4];
    r.read_exact(&mut buf)
        .map_err(|e| format!("Unexpected EOF reading u32: {e}"))?;
    Ok(u32::from_le_bytes(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_vpk_v2() {
        let temp = std::env::temp_dir().join("hellcat_rs_vpk_roundtrip_test.vpk");
        let mut files = BTreeMap::new();
        files.insert(
            "materials/models/heroes_staging/haze/haze_color.vtex_c".to_string(),
            b"fake_vtex_payload_12345".to_vec(),
        );
        files.insert("readme.txt".to_string(), b"hello deadlock".to_vec());

        write_single_file_vpk(&temp, &files).expect("write vpk");
        let archive = VpkArchive::open(&temp).expect("open vpk");
        assert_eq!(archive.version, 2);
        assert_eq!(archive.entries.len(), 2);

        let read_back = archive
            .read_file("materials/models/heroes_staging/haze/haze_color.vtex_c")
            .expect("read entry");
        assert_eq!(read_back, b"fake_vtex_payload_12345");

        let readme = archive.read_file("readme.txt").expect("read root entry");
        assert_eq!(readme, b"hello deadlock");

        let _ = std::fs::remove_file(&temp);
    }
}
