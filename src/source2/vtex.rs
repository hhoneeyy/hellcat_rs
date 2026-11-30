use crate::source2::resource::{u16_le, u32_le, Source2Resource};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VTexFormat {
    Dxt1,
    Dxt5,
    I8,
    Rgba8888,
    PngRgba8888,
    PngDxt5,
    Bc7,
    Ati2n,
    Bgra8888,
    Unknown(u8),
}

impl VTexFormat {
    pub fn from_byte(b: u8) -> Self {
        match b {
            1 => Self::Dxt1,
            2 => Self::Dxt5,
            3 => Self::I8,
            4 => Self::Rgba8888,
            16 => Self::PngRgba8888,
            18 => Self::PngDxt5,
            20 => Self::Bc7,
            21 => Self::Ati2n,
            28 => Self::Bgra8888,
            other => Self::Unknown(other),
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Dxt1 => "DXT1 (BC1)".to_string(),
            Self::Dxt5 => "DXT5 (BC3)".to_string(),
            Self::I8 => "I8".to_string(),
            Self::Rgba8888 => "RGBA8888".to_string(),
            Self::PngRgba8888 => "PNG_RGBA8888".to_string(),
            Self::PngDxt5 => "PNG_DXT5".to_string(),
            Self::Bc7 => "BC7".to_string(),
            Self::Ati2n => "ATI2N (BC5)".to_string(),
            Self::Bgra8888 => "BGRA8888".to_string(),
            Self::Unknown(v) => format!("Unknown({v})"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DecodedTexture {
    pub width: u32,
    pub height: u32,
    pub format: VTexFormat,
    pub mip_count: u8,
    pub rgba: Vec<u8>,
    pub alpha_min: u8,
    pub alpha_max: u8,
}

impl DecodedTexture {
    pub fn from_rgba(
        width: u32,
        height: u32,
        format: VTexFormat,
        mip_count: u8,
        rgba: Vec<u8>,
    ) -> Self {
        let mut alpha_min = 255u8;
        let mut alpha_max = 0u8;
        for px in rgba.chunks_exact(4) {
            alpha_min = alpha_min.min(px[3]);
            alpha_max = alpha_max.max(px[3]);
        }
        Self {
            width,
            height,
            format,
            mip_count,
            rgba,
            alpha_min,
            alpha_max,
        }
    }

    /// Downscales large textures (e.g. 2048x2048 -> 512x512) for fast 60 FPS preview dragging.
    pub fn downscale_for_preview(&self, max_dim: u32) -> (u32, u32, Vec<u8>) {
        if self.width <= max_dim && self.height <= max_dim {
            return (self.width, self.height, self.rgba.clone());
        }
        let scale = (max_dim as f32) / (self.width.max(self.height) as f32);
        let nw = ((self.width as f32) * scale).round().max(1.0) as u32;
        let nh = ((self.height as f32) * scale).round().max(1.0) as u32;
        let mut out = vec![0u8; (nw * nh * 4) as usize];
        for y in 0..nh {
            let sy = ((y as u64 * self.height as u64) / nh as u64) as usize;
            for x in 0..nw {
                let sx = ((x as u64 * self.width as u64) / nw as u64) as usize;
                let si = (sy * self.width as usize + sx) * 4;
                let di = (y as usize * nw as usize + x as usize) * 4;
                out[di..di + 4].copy_from_slice(&self.rgba[si..si + 4]);
            }
        }
        (nw, nh, out)
    }
}

#[derive(Debug, Clone)]
pub struct ColorAdjustParams {
    pub hue_deg: f32,
    pub saturation: f32,
    pub brightness: f32,
    pub tint_rgb: [f32; 3],
    pub tint_strength: f32,
    pub colorize_enabled: bool,
    pub colorize_hex: String,
    pub material_tint: [f32; 3],
}

impl Default for ColorAdjustParams {
    fn default() -> Self {
        Self {
            hue_deg: 0.0,
            saturation: 1.0,
            brightness: 1.0,
            tint_rgb: [1.0, 1.0, 1.0],
            tint_strength: 0.0,
            colorize_enabled: false,
            colorize_hex: "#E63946".to_string(),
            material_tint: [1.0, 1.0, 1.0],
        }
    }
}

pub fn decode_vtex(data: &[u8]) -> Result<DecodedTexture, String> {
    let res = Source2Resource::parse(data)?;
    let data_block = res
        .blocks
        .iter()
        .find(|b| &b.block_type == b"DATA")
        .ok_or_else(|| "VTEX missing DATA block".to_string())?;

    if data_block.offset + 40 > data.len() {
        return Err("VTEX DATA header truncated".to_string());
    }

    let base = data_block.offset;
    let width = u16_le(data, base + 20) as u32;
    let height = u16_le(data, base + 22) as u32;
    let format = VTexFormat::from_byte(data[base + 26]);
    let mip_count = data[base + 27].max(1);
    let extra_offset_rel = u32_le(data, base + 32) as usize;
    let extra_count = u32_le(data, base + 36) as usize;

    if width == 0 || height == 0 {
        return Err("VTEX has zero dimensions".to_string());
    }

    // Parse ExtraData entries for LZ4-compressed mip sizes (VTexExtraData::COMPRESSED_MIP_SIZE == 4)
    let mut compressed_mips: Option<Vec<usize>> = None;
    let extra_table_start = (base + 32).saturating_add(extra_offset_rel);
    for i in 0..extra_count.min(32) {
        let entry_pos = extra_table_start.saturating_add(i * 12);
        if entry_pos + 12 > data.len() {
            break;
        }
        let extra_type = u32_le(data, entry_pos);
        let rel = u32_le(data, entry_pos + 4) as usize;
        let abs = (entry_pos + 4).saturating_add(rel);
        if extra_type == 4 && abs + 12 <= data.len() {
            let compression_flag = u32_le(data, abs);
            let mips_rel = u32_le(data, abs + 4) as usize;
            let count = u32_le(data, abs + 8) as usize;
            let mips_start = (abs + 4).saturating_add(mips_rel);
            if compression_flag == 1 && count > 0 && mips_start + count * 4 <= data.len() {
                let mut sizes = Vec::with_capacity(count);
                for m in 0..count {
                    sizes.push(u32_le(data, mips_start + m * 4) as usize);
                }
                compressed_mips = Some(sizes);
            }
        }
    }

    // Pixel data sits after FileSize, or after DATA block if FileSize spans the whole file
    let mut streaming = res.streaming_data(data);
    if streaming.is_empty() {
        let after_data = (data_block.offset + data_block.size).min(data.len());
        streaming = &data[after_data..];
    }
    if streaming.is_empty() {
        return Err("VTEX has no embedded pixel data".to_string());
    }

    if matches!(format, VTexFormat::PngRgba8888 | VTexFormat::PngDxt5) {
        let png_slice = find_png_slice(streaming).unwrap_or(streaming);
        let img = image::load_from_memory(png_slice)
            .map_err(|e| format!("Failed decoding PNG VTEX: {e}"))?
            .to_rgba8();
        return Ok(DecodedTexture::from_rgba(
            img.width(),
            img.height(),
            format,
            mip_count,
            img.into_raw(),
        ));
    }

    let uncompressed_mip0_size = mip_byte_size(width, height, format)
        .ok_or_else(|| format!("Unsupported VTEX format: {}", format.label()))?;

    // Mip 0 is stored LAST in Source 2 streaming data (smallest mip first, largest mip last).
    // Always try slicing from the END of streaming first so FALLBACK_BITS/metadata cannot shift the offset.
    let raw_mip0: Vec<u8> = if let Some(ref comp_sizes) = compressed_mips {
        let mip0_comp_len = comp_sizes[0];
        if mip0_comp_len == 0 || mip0_comp_len > streaming.len() {
            return Err(format!(
                "Invalid compressed mip0 size ({mip0_comp_len} > {} bytes)",
                streaming.len()
            ));
        }

        let end_slice = &streaming[streaming.len() - mip0_comp_len..];
        if mip0_comp_len < uncompressed_mip0_size {
            match lz4_flex::block::decompress(end_slice, uncompressed_mip0_size) {
                Ok(buf) => buf,
                Err(end_err) => {
                    let smaller_total: usize = comp_sizes.iter().skip(1).sum();
                    if smaller_total + mip0_comp_len <= streaming.len() {
                        let alt = &streaming[smaller_total..smaller_total + mip0_comp_len];
                        lz4_flex::block::decompress(alt, uncompressed_mip0_size)
                            .map_err(|e| format!("LZ4 mip0 decompress failed: {e} (end: {end_err})"))?
                    } else {
                        return Err(format!("LZ4 mip0 decompress failed: {end_err}"));
                    }
                }
            }
        } else {
            end_slice[..uncompressed_mip0_size].to_vec()
        }
    } else {
        if uncompressed_mip0_size > streaming.len() {
            return Err(format!(
                "VTEX streaming data ({} bytes) smaller than mip0 ({uncompressed_mip0_size} bytes)",
                streaming.len()
            ));
        }
        streaming[streaming.len() - uncompressed_mip0_size..].to_vec()
    };

    let rgba = decode_mip_to_rgba(&raw_mip0, width as usize, height as usize, format)?;
    Ok(DecodedTexture::from_rgba(width, height, format, mip_count, rgba))
}

fn find_png_slice(buf: &[u8]) -> Option<&[u8]> {
    const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    buf.windows(8)
        .position(|w| w == PNG_MAGIC)
        .map(|pos| &buf[pos..])
}

fn mip_byte_size(w: u32, h: u32, fmt: VTexFormat) -> Option<usize> {
    let bw = ((w as usize).max(1) + 3) / 4;
    let bh = ((h as usize).max(1) + 3) / 4;
    match fmt {
        VTexFormat::Rgba8888 | VTexFormat::Bgra8888 => Some((w as usize) * (h as usize) * 4),
        VTexFormat::I8 => Some((w as usize) * (h as usize)),
        VTexFormat::Dxt1 => Some(bw * bh * 8),
        VTexFormat::Dxt5 | VTexFormat::Ati2n | VTexFormat::Bc7 => Some(bw * bh * 16),
        _ => None,
    }
}

fn decode_mip_to_rgba(
    raw: &[u8],
    w: usize,
    h: usize,
    fmt: VTexFormat,
) -> Result<Vec<u8>, String> {
    match fmt {
        VTexFormat::Rgba8888 => Ok(raw.to_vec()),
        VTexFormat::Bgra8888 => {
            let mut out = raw.to_vec();
            for px in out.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            Ok(out)
        }
        VTexFormat::I8 => {
            let mut out = Vec::with_capacity(w * h * 4);
            for &v in raw {
                out.extend_from_slice(&[v, v, v, 255]);
            }
            Ok(out)
        }
        VTexFormat::Dxt1 | VTexFormat::Dxt5 | VTexFormat::Ati2n | VTexFormat::Bc7 => {
            let mut argb = vec![0u32; w * h];
            let res = match fmt {
                VTexFormat::Dxt1 => texture2ddecoder::decode_bc1(raw, w, h, &mut argb),
                VTexFormat::Dxt5 => texture2ddecoder::decode_bc3(raw, w, h, &mut argb),
                VTexFormat::Ati2n => texture2ddecoder::decode_bc5(raw, w, h, &mut argb),
                VTexFormat::Bc7 => texture2ddecoder::decode_bc7(raw, w, h, &mut argb),
                _ => unreachable!(),
            };
            res.map_err(|e| format!("BCn decode failed ({}): {e}", fmt.label()))?;

            let mut rgba = Vec::with_capacity(w * h * 4);
            for px in argb {
                let [b, g, r, a] = px.to_le_bytes();
                rgba.extend_from_slice(&[r, g, b, a]);
            }
            Ok(rgba)
        }
        other => Err(format!("Cannot decode format {}", other.label())),
    }
}

/// Encodes an RGBA8888 buffer into a valid Source 2 `.vtex_c` file (HeaderVersion=12, Format=4).
pub fn encode_vtex_rgba8888(width: u16, height: u16, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let expected = (width as usize) * (height as usize) * 4;
    if rgba.len() != expected {
        return Err(format!(
            "RGBA length mismatch: got {}, expected {expected}",
            rgba.len()
        ));
    }

    let structured_size: u32 = 68;
    let mut out = Vec::with_capacity(structured_size as usize + rgba.len());

    out.extend_from_slice(&structured_size.to_le_bytes());
    out.extend_from_slice(&12u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());

    out.extend_from_slice(b"DATA");
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());

    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    for f in [0.5f32, 0.5, 0.5, 1.0] {
        out.extend_from_slice(&f.to_le_bytes());
    }
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.push(4u8); // RGBA8888
    out.push(1u8); // 1 mip
    out.extend_from_slice(&(width.max(height) as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    out.extend_from_slice(rgba);
    Ok(out)
}

/// Builds a tiny 4x4 fully transparent `.vtex_c` for hiding a material/part in-game via Overlay VPK.
pub fn encode_transparent_4x4_vtex() -> Vec<u8> {
    encode_vtex_rgba8888(4, 4, &[0u8; 4 * 4 * 4]).unwrap_or_default()
}

/// Forces alpha = 255 for display preview so Source 2 mask-alpha textures (alpha=0) remain visible.
pub fn make_opaque_preview(rgba: &[u8]) -> Vec<u8> {
    let mut out = rgba.to_vec();
    for px in out.chunks_exact_mut(4) {
        px[3] = 255;
    }
    out
}

pub fn apply_color_adjust(rgba: &[u8], params: &ColorAdjustParams) -> Vec<u8> {
    let mut out = rgba.to_vec();

    if params.colorize_enabled {
        if let Some([tr, tg, tb]) = parse_hex_rgb(&params.colorize_hex) {
            let target = [
                (tr / params.material_tint[0].max(0.05)).clamp(0.0, 1.0),
                (tg / params.material_tint[1].max(0.05)).clamp(0.0, 1.0),
                (tb / params.material_tint[2].max(0.05)).clamp(0.0, 1.0),
            ];
            let (th, ts, tv) = rgb_to_hsv(target[0], target[1], target[2]);

            let mut sum_v = 0.0f64;
            let mut count = 0u64;
            for px in rgba.chunks_exact(4) {
                let (_, _, v) = rgb_to_hsv(
                    px[0] as f32 / 255.0,
                    px[1] as f32 / 255.0,
                    px[2] as f32 / 255.0,
                );
                if v > 0.02 {
                    sum_v += v as f64;
                    count += 1;
                }
            }
            let avg_v = if count > 0 {
                (sum_v / count as f64) as f32
            } else {
                0.5
            };
            let v_scale = if avg_v > 0.01 { tv / avg_v } else { 1.0 };

            for px in out.chunks_exact_mut(4) {
                let (_, _, v) = rgb_to_hsv(
                    px[0] as f32 / 255.0,
                    px[1] as f32 / 255.0,
                    px[2] as f32 / 255.0,
                );
                let new_v = (v * v_scale * params.brightness).clamp(0.0, 1.0);
                let new_s = (ts * params.saturation).clamp(0.0, 1.0);
                let (r, g, b) = hsv_to_rgb(th, new_s, new_v);
                px[0] = (r * 255.0).round() as u8;
                px[1] = (g * 255.0).round() as u8;
                px[2] = (b * 255.0).round() as u8;
            }
            return out;
        }
    }

    for px in out.chunks_exact_mut(4) {
        let r = px[0] as f32 / 255.0;
        let g = px[1] as f32 / 255.0;
        let b = px[2] as f32 / 255.0;
        let (h, s, v) = rgb_to_hsv(r, g, b);

        let nh = (h + params.hue_deg).rem_euclid(360.0);
        let ns = (s * params.saturation).clamp(0.0, 1.0);
        let nv = (v * params.brightness).clamp(0.0, 1.0);
        let (mut nr, mut ng, mut nb) = hsv_to_rgb(nh, ns, nv);

        if params.tint_strength > 0.0 {
            let t = params.tint_strength.clamp(0.0, 1.0);
            nr = nr * (1.0 - t) + (nr * params.tint_rgb[0]) * t;
            ng = ng * (1.0 - t) + (ng * params.tint_rgb[1]) * t;
            nb = nb * (1.0 - t) + (nb * params.tint_rgb[2]) * t;
        }

        px[0] = (nr.clamp(0.0, 1.0) * 255.0).round() as u8;
        px[1] = (ng.clamp(0.0, 1.0) * 255.0).round() as u8;
        px[2] = (nb.clamp(0.0, 1.0) * 255.0).round() as u8;
    }

    out
}

pub fn parse_hex_rgb(hex: &str) -> Option<[f32; 3]> {
    let clean = hex.trim().trim_start_matches('#');
    if clean.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&clean[0..2], 16).ok()? as f32 / 255.0;
    let g = u8::from_str_radix(&clean[2..4], 16).ok()? as f32 / 255.0;
    let b = u8::from_str_radix(&clean[4..6], 16).ok()? as f32 / 255.0;
    Some([r, g, b])
}

fn rgb_to_hsv(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;

    let h = if delta <= 1e-6 {
        0.0
    } else if (max - r).abs() <= 1e-6 {
        60.0 * (((g - b) / delta).rem_euclid(6.0))
    } else if (max - g).abs() <= 1e-6 {
        60.0 * (((b - r) / delta) + 2.0)
    } else {
        60.0 * (((r - g) / delta) + 4.0)
    };
    let s = if max <= 1e-6 { 0.0 } else { delta / max };
    (h, s, max)
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    let c = v * s;
    let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = match h {
        h if h < 60.0 => (c, x, 0.0),
        h if h < 120.0 => (x, c, 0.0),
        h if h < 180.0 => (0.0, c, x),
        h if h < 240.0 => (0.0, x, c),
        h if h < 300.0 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (r1 + m, g1 + m, b1 + m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_vtex_rgba8888() {
        let pixels: Vec<u8> = vec![
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 128,
        ];
        let encoded = encode_vtex_rgba8888(2, 2, &pixels).expect("encode");
        let decoded = decode_vtex(&encoded).expect("decode");
        assert_eq!(decoded.width, 2);
        assert_eq!(decoded.height, 2);
        assert_eq!(decoded.format, VTexFormat::Rgba8888);
        assert_eq!(decoded.rgba, pixels);
    }
}
