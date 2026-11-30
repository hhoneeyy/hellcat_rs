#[derive(Debug, Clone)]
pub struct Source2Block {
    pub block_type: [u8; 4],
    pub offset: usize,
    pub size: usize,
}

impl Source2Block {
    pub fn name(&self) -> String {
        String::from_utf8_lossy(&self.block_type).into_owned()
    }
}

#[derive(Debug, Clone)]
pub struct Source2Resource {
    pub file_size: u32,
    pub header_version: u16,
    pub version: u16,
    pub blocks: Vec<Source2Block>,
}

impl Source2Resource {
    pub fn parse(data: &[u8]) -> Result<Self, String> {
        if data.len() < 16 {
            return Err("Buffer too small for Source 2 resource header".to_string());
        }
        let file_size = u32_le(data, 0);
        let header_version = u16_le(data, 4);
        let version = u16_le(data, 6);
        let block_offset = u32_le(data, 8) as usize;
        let block_count = u32_le(data, 12) as usize;

        if header_version != 12 {
            return Err(format!(
                "Unsupported Source 2 resource header version {header_version} (expected 12)"
            ));
        }

        let table_start = 8usize
            .checked_add(block_offset)
            .ok_or_else(|| "Block table offset overflow".to_string())?;
        let table_end = table_start
            .checked_add(block_count.saturating_mul(12))
            .ok_or_else(|| "Block table size overflow".to_string())?;

        if table_end > data.len() {
            return Err("Source 2 block table exceeds file bounds".to_string());
        }

        let mut blocks = Vec::with_capacity(block_count);
        for i in 0..block_count {
            let entry_pos = table_start + i * 12;
            let block_type = [
                data[entry_pos],
                data[entry_pos + 1],
                data[entry_pos + 2],
                data[entry_pos + 3],
            ];
            let rel_offset = u32_le(data, entry_pos + 4) as usize;
            let size = u32_le(data, entry_pos + 8) as usize;
            // Offset is relative to the start of the Offset field itself (entry_pos + 4).
            let abs_offset = (entry_pos + 4).saturating_add(rel_offset);
            blocks.push(Source2Block {
                block_type,
                offset: abs_offset,
                size,
            });
        }

        Ok(Self {
            file_size,
            header_version,
            version,
            blocks,
        })
    }

    pub fn block_data<'a>(&self, data: &'a [u8], fourcc: &[u8; 4]) -> Option<&'a [u8]> {
        let block = self.blocks.iter().find(|b| &b.block_type == fourcc)?;
        let end = block.offset.checked_add(block.size)?;
        if end <= data.len() {
            Some(&data[block.offset..end])
        } else {
            None
        }
    }

    /// Streaming data (texture mips / audio buffers) follows immediately after `file_size`.
    pub fn streaming_data<'a>(&self, data: &'a [u8]) -> &'a [u8] {
        let start = (self.file_size as usize).min(data.len());
        &data[start..]
    }

    /// Parses the `RERL` (External Resource List) block to reveal linked materials/textures/meshes.
    pub fn parse_rerl_references(&self, data: &[u8]) -> Vec<String> {
        let mut refs = Vec::new();
        let Some(block) = self.blocks.iter().find(|b| &b.block_type == b"RERL") else {
            return refs;
        };
        if block.offset + 8 > data.len() {
            return refs;
        }
        let rel_list_offset = u32_le(data, block.offset) as usize;
        let count = u32_le(data, block.offset + 4) as usize;
        let list_start = block.offset.saturating_add(rel_list_offset);

        for i in 0..count.min(4096) {
            let entry_pos = list_start.saturating_add(i * 16);
            if entry_pos + 16 > data.len() {
                break;
            }
            let name_rel = u32_le(data, entry_pos + 8) as usize;
            let str_pos = (entry_pos + 8).saturating_add(name_rel);
            if str_pos >= data.len() {
                continue;
            }
            let end = data[str_pos..]
                .iter()
                .position(|&b| b == 0)
                .map(|p| str_pos + p)
                .unwrap_or(data.len());
            let s = String::from_utf8_lossy(&data[str_pos..end]).into_owned();
            if !s.is_empty() {
                refs.push(s);
            }
        }
        refs
    }
}

pub fn u16_le(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

pub fn u32_le(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}
