//! Ten Lines 生成的启动 Seed 表（`*_nx.bin` 等）的解析与内置数据。
//!
//! 表记录每种启动设置（按键、声音、帮助等组合）下，各启动时刻得到的 16 位初始 Seed。

use std::{collections::HashMap, sync::OnceLock};

/// 表中的一项：某启动设置在某时刻得到的初始 Seed。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeedEntry {
    /// 启动设置名，例如 `stereo_a_start`。
    pub key: String,
    /// 设置名第二段（`a` / `h` / `r`），没有下划线时为 `a`。
    pub button_mode: String,
    /// Switch 表为毫秒，GBA 表为帧数乘 16。
    pub seed_time: u32,
    pub initial_seed: u16,
}

/// 解析后的 Seed 表。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SeedTable {
    by_seed: HashMap<u16, Vec<SeedEntry>>,
    /// 按文件中出现顺序保存每个设置的连续条目（已去除无效项和相邻重复项）。
    contiguous: Vec<(String, Vec<SeedEntry>)>,
}

/// 数据截断或设置名不是 ASCII。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeedTableError(pub &'static str);

impl std::fmt::Display for SeedTableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Seed 表格式错误：{}", self.0)
    }
}

impl std::error::Error for SeedTableError {}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn take(&mut self, len: usize) -> Result<&[u8], SeedTableError> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|end| *end <= self.data.len())
            .ok_or(SeedTableError("数据被截断"))?;
        let bytes = &self.data[self.pos..end];
        self.pos = end;
        Ok(bytes)
    }
    fn u8(&mut self) -> Result<u8, SeedTableError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, SeedTableError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32, SeedTableError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
}

/// Switch 表的时刻偏移（毫秒），与 Ten Lines 相同。
const NX_TIME_OFFSET: u32 = 5737;

impl SeedTable {
    /// 解析原始字节。`nx_format` 为真时按 Switch 版格式（共享时刻表、无起始帧）。
    pub fn parse(data: &[u8], nx_format: bool) -> Result<Self, SeedTableError> {
        let mut reader = Reader { data, pos: 0 };
        let mut seed_times = Vec::new();
        if nx_format {
            let count = reader.u32()?;
            for _ in 0..count {
                seed_times.push(reader.u16()?);
            }
        }
        let mut table = Self::default();
        let mut seen = std::collections::HashSet::new();
        while reader.pos < data.len() {
            let rest = &data[reader.pos..];
            let key_len = rest
                .iter()
                .position(|b| *b == 0)
                .ok_or(SeedTableError("设置名缺少结束符"))?;
            let key = std::str::from_utf8(&rest[..key_len])
                .ok()
                .filter(|key| key.is_ascii())
                .ok_or(SeedTableError("设置名不是 ASCII"))?
                .to_owned();
            reader.pos += key_len + 1;
            // 同名设置重复出现说明文件有误；按位置覆盖会让按 Seed 查到的旧条目与连续表不一致（FR-44）。
            if !seen.insert(key.clone()) {
                return Err(SeedTableError("设置名重复"));
            }
            let button_mode = key.split('_').nth(1).unwrap_or("a").to_owned();
            let (starting_frame, frame_size) = if nx_format {
                (0u32, 1u32)
            } else {
                (u32::from(reader.u16()?), u32::from(reader.u8()?))
            };
            if frame_size == 0 {
                return Err(SeedTableError("每帧条目数为 0"));
            }
            let count = reader.u32()?;
            if nx_format && count as usize > seed_times.len() {
                return Err(SeedTableError("条目数超过时刻表长度"));
            }
            let mut entries = Vec::new();
            let mut previous = None;
            for index in 0..count {
                let seed = reader.u16()?;
                let invalid = reader.u8()? != 0;
                if invalid || previous == Some(seed) {
                    continue;
                }
                previous = Some(seed);
                let seed_time = if nx_format {
                    u32::from(seed_times[index as usize]) + NX_TIME_OFFSET
                } else {
                    (starting_frame + index / frame_size)
                        .checked_mul(16)
                        .ok_or(SeedTableError("启动帧超出范围"))?
                };
                let entry = SeedEntry {
                    key: key.clone(),
                    button_mode: button_mode.clone(),
                    seed_time,
                    initial_seed: seed,
                };
                table.by_seed.entry(seed).or_default().push(entry.clone());
                entries.push(entry);
            }
            // 同名设置再次出现时覆盖原位置，与参考实现的字典语义一致。
            match table.contiguous.iter_mut().find(|(name, _)| *name == key) {
                Some(slot) => slot.1 = entries,
                None => table.contiguous.push((key, entries)),
            }
        }
        Ok(table)
    }

    /// 某个初始 Seed 在各启动设置下的全部出现位置，按文件顺序。
    pub fn entries_for(&self, seed: u16) -> &[SeedEntry] {
        self.by_seed.get(&seed).map_or(&[], Vec::as_slice)
    }

    /// 按文件顺序列出设置名及其连续条目。
    pub fn contiguous(&self) -> &[(String, Vec<SeedEntry>)] {
        &self.contiguous
    }

    /// 内置的 Switch 版 Seed 表。支持 `fr_nx`、`lg_nx`、`fr_nx2`、`lg_nx2`
    /// 及对应的 `*_jpn_nx`、`*_jpn_nx2`；Switch 2 与 Switch 共用同一份表。
    pub fn bundled(game: &str) -> Option<&'static Self> {
        static TABLES: [OnceLock<SeedTable>; 4] = [
            OnceLock::new(),
            OnceLock::new(),
            OnceLock::new(),
            OnceLock::new(),
        ];
        let (index, bytes): (usize, &'static [u8]) = match game {
            "fr_nx" | "fr_nx2" => (0, include_bytes!("../resources/fr_eng_nx.bin")),
            "lg_nx" | "lg_nx2" => (1, include_bytes!("../resources/lg_eng_nx.bin")),
            "fr_jpn_nx" | "fr_jpn_nx2" => (2, include_bytes!("../resources/fr_jpn_nx.bin")),
            "lg_jpn_nx" | "lg_jpn_nx2" => (3, include_bytes!("../resources/lg_jpn_nx.bin")),
            _ => return None,
        };
        Some(
            TABLES[index]
                .get_or_init(|| Self::parse(bytes, true).expect("内置 Seed 表在测试中已校验")),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_tables_parse_and_cover_every_byte() {
        for game in ["fr_nx", "lg_nx", "fr_jpn_nx", "lg_jpn_nx"] {
            let table = SeedTable::bundled(game).expect(game);
            assert!(!table.contiguous().is_empty(), "{game}");
        }
    }

    /// FR-44：Switch 表的条目多于时刻表、同名设置重复都报错，不再补 0 或让按 Seed 查询留下旧条目。
    #[test]
    fn malformed_tables_are_rejected() {
        let nx = |times: u32, keys: &[&str], count: u32| {
            let mut data = times.to_le_bytes().to_vec();
            for t in 0..times {
                data.extend((t as u16).to_le_bytes());
            }
            for key in keys {
                data.extend(key.as_bytes());
                data.push(0);
                data.extend(count.to_le_bytes());
                for i in 0..count {
                    data.extend((i as u16 + 1).to_le_bytes());
                    data.push(0);
                }
            }
            SeedTable::parse(&data, true)
        };
        let table = nx(3, &["mono_h_a"], 3).unwrap();
        assert_eq!(table.entries_for(1)[0].seed_time, 5737);
        assert_eq!(
            nx(2, &["mono_h_a"], 3).unwrap_err().0,
            "条目数超过时刻表长度"
        );
        assert_eq!(
            nx(3, &["mono_h_a", "mono_h_a"], 3).unwrap_err().0,
            "设置名重复"
        );
        assert!(nx(3, &["mono_h_a", "stereo_h_a"], 3).is_ok());
    }

    #[test]
    fn truncated_data_is_rejected() {
        assert!(SeedTable::parse(&[1, 0, 0, 0], true).is_err());
        assert!(SeedTable::parse(b"key", false).is_err());
    }
}
