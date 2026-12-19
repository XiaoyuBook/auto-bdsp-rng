//! 启动设置、2.0 脚本的 Seed 模式编号，以及面向界面的初始 Seed 路线。
//!
//! 对应参考实现 `tenlines_utils.GameSettings`、`initial_seed`、`automation/seed_modes.py`
//! 与 `planner.select_seed_mode_for_seed`。时间换算沿用 Ten Lines 的 Switch 计时常数。

use std::collections::HashSet;

use crate::{
    data::python_int,
    initial_seed::{InitialSeedError, frlg_seeds, held_button_offsets},
    seed_table::SeedTable,
};

/// 一组启动设置：声音、按键模式、Seed 按键和启动时按住的额外按键。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GameSettings {
    pub sound: String,
    pub button_mode: String,
    pub seed_button: String,
    pub extra_button: String,
}

impl GameSettings {
    pub fn new(sound: &str, button_mode: &str, seed_button: &str, extra_button: &str) -> Self {
        Self {
            sound: sound.to_owned(),
            button_mode: button_mode.to_owned(),
            seed_button: seed_button.to_owned(),
            extra_button: extra_button.to_owned(),
        }
    }

    /// Seed 表中的设置名，例如 `mono_h_a`。
    pub fn setting_key(&self) -> String {
        format!("{}_{}_{}", self.sound, self.button_mode, self.seed_button)
    }

    /// 路线筛选用的完整键，例如 `mono_h_a_blackout_r`。
    pub fn route_key(&self) -> String {
        format!("{}_{}", self.setting_key(), self.extra_button)
    }

    /// 由路线键拆出设置。前三段固定，其余原样作为额外按键（`blackout_r` 自带下划线）；
    /// 段数不足时与参考实现一样回退为 `mono_a_a_none`。
    pub fn from_route_key(key: &str) -> Self {
        let parts: Vec<&str> = key.splitn(4, '_').collect();
        match parts.as_slice() {
            [sound, mode, seed, extra] => Self::new(sound, mode, seed, extra),
            _ => Self::new("mono", "a", "a", "none"),
        }
    }
}

/// 2.0 脚本 `$Seed模式` 的 0–9 与启动设置的对应。
const SEED_MODES: [(&str, &str, &str, &str); 10] = [
    ("mono", "h", "a", "none"),
    ("stereo", "h", "a", "none"),
    ("mono", "h", "start", "none"),
    ("stereo", "h", "start", "none"),
    ("mono", "h", "a", "blackout_r"),
    ("mono", "h", "a", "blackout_l"),
    ("stereo", "h", "a", "blackout_r"),
    ("stereo", "h", "a", "blackout_l"),
    ("mono", "h", "start", "blackout_r"),
    ("mono", "h", "start", "blackout_l"),
];

/// Seed 模式编号对应的启动设置；超出 0–9 返回 `None`。
pub fn seed_mode_settings(mode: u8) -> Option<GameSettings> {
    let (sound, button, seed, extra) = *SEED_MODES.get(usize::from(mode))?;
    Some(GameSettings::new(sound, button, seed, extra))
}

/// 启动设置对应的 Seed 模式编号；脚本不支持的组合返回 `None`。
pub fn settings_seed_mode(settings: &GameSettings) -> Option<u8> {
    SEED_MODES
        .iter()
        .position(|&(sound, button, seed, extra)| {
            settings.sound == sound
                && settings.button_mode == button
                && settings.seed_button == seed
                && settings.extra_button == extra
        })
        .map(|index| index as u8)
}

/// 主机型号。Switch 2 的启动画面比 Switch 早 750 毫秒。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Console {
    Switch,
    Switch2,
}

impl Console {
    /// 按游戏版本名的后缀判断：`*_nx2` 为 Switch 2，其余为 Switch。
    pub fn for_game(game: &str) -> Self {
        if game.ends_with("nx2") {
            Self::Switch2
        } else {
            Self::Switch
        }
    }

    fn offset_ms(self) -> f64 {
        match self {
            Self::Switch => 0.0,
            Self::Switch2 => -750.0,
        }
    }
}

/// GBA 帧率（每秒帧数），Switch 版沿用。
const FRAME_RATE: f64 = 16_777_216.0 / 280_896.0;

/// 帧数换算为毫秒，含机型的固定偏移。
pub fn frame_to_ms(frames: f64, console: Console) -> f64 {
    (frames / FRAME_RATE) * 1000.0 + console.offset_ms()
}

/// 与 Python 浮点 `divmod` 相同：余数与除数同号，商向下取整。
fn py_divmod(a: f64, b: f64) -> (f64, f64) {
    let mut rem = a % b;
    let mut div = (a - rem) / b;
    if rem != 0.0 {
        if (b < 0.0) != (rem < 0.0) {
            rem += b;
            div -= 1.0;
        }
    } else {
        rem = 0.0_f64.copysign(b);
    }
    let floor = if div != 0.0 {
        let mut floor = div.floor();
        if div - floor > 0.5 {
            floor += 1.0;
        }
        floor
    } else {
        0.0_f64.copysign(a / b)
    };
    (floor, rem)
}

/// 毫秒显示为 `时:分:秒.毫秒`，例如 `00:01:02.345`。负值按 Python 的向下取整规则显示。
pub fn ms_to_time_str(ms: f64) -> String {
    let total = ms / 1000.0;
    let hours = py_divmod(total, 3600.0).0 as i64;
    let minutes = py_divmod(py_divmod(total, 3600.0).1, 60.0).0 as i64;
    let seconds = py_divmod(total, 60.0).1;
    format!("{hours:02}:{minutes:02}:{seconds:06.3}")
}

/// 面向界面的一条初始 Seed 路线。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitialSeedResult {
    /// 四位大写十六进制初始 Seed。
    pub seed: String,
    /// 指定 Seed 模式下可由用户输入，可能超过 32 位。
    pub advances: u64,
    /// 启动等待折算的帧数加上前进帧数，四舍六入五成双。
    pub total_frames: i64,
    pub total_time: String,
    pub seed_time: u32,
    pub settings: GameSettings,
}

/// 由目标 Seed 列出可达路线并换算时间（参考 `tenlines_utils.initial_seed`）。
///
/// `settings` 为 `Some` 时只保留该设置；`game` 必须有内置 Seed 表，否则返回 `None`。
pub fn initial_seed_results(
    game: &str,
    target_seed: u32,
    result_count: usize,
    offset: i64,
    settings: Option<&GameSettings>,
    cancelled: &dyn Fn() -> bool,
) -> Option<Result<Vec<InitialSeedResult>, InitialSeedError>> {
    let table = SeedTable::bundled(game)?;
    let console = Console::for_game(game);
    let filter: Option<HashSet<String>> = settings.map(|s| HashSet::from([s.route_key()]));
    let routes = match frlg_seeds(
        target_seed,
        result_count,
        offset,
        game,
        0,
        table,
        filter.as_ref(),
        cancelled,
    ) {
        Ok(routes) => routes,
        Err(error) => return Some(Err(error)),
    };
    Some(Ok(routes
        .into_iter()
        .map(|route| {
            let frames = if route.seed_time != 0 {
                f64::from(route.seed_time) / 16.0 + f64::from(route.advances)
            } else {
                f64::from(route.advances)
            };
            InitialSeedResult {
                seed: format!("{:04X}", route.initial_seed),
                advances: u64::from(route.advances),
                total_frames: frames.round_ties_even() as i64,
                total_time: ms_to_time_str(frame_to_ms(frames, console)),
                seed_time: route.seed_time,
                settings: GameSettings::from_route_key(&route.key),
            }
        })
        .collect()))
}

/// 某设置在 Seed 表中的连续条目：`(加上按住按键偏移后的初始 Seed, 启动时刻)`。
///
/// 指定 `initial_seed` 时只返回得到该 Seed 的条目，保留表内顺序和重复的时刻。
/// 设置不在表中时为空；按住按键在该版本没有偏移记录时按 0 处理，与参考实现一致。
pub fn contiguous_seed_list(
    table: &SeedTable,
    setting_key: &str,
    game: &str,
    held_button: &str,
    initial_seed: Option<u16>,
) -> Vec<(u16, u32)> {
    let Some((_, entries)) = table
        .contiguous()
        .iter()
        .find(|(key, _)| key == setting_key)
    else {
        return Vec::new();
    };
    let button_mode = setting_key.split('_').nth(1).unwrap_or("a");
    let held_offset = held_button_offsets(game)
        .iter()
        .find(|(mode, held, _)| *mode == button_mode && *held == held_button)
        .map_or(0, |&(_, _, offset)| offset);
    let shift = |seed: u16| (i32::from(seed) + held_offset) as u16;
    match initial_seed {
        Some(seed) => {
            let unoffset = (i32::from(seed) - held_offset) as u16;
            table
                .entries_for(unoffset)
                .iter()
                .filter(|entry| entry.key == setting_key)
                .map(|entry| (shift(entry.initial_seed), entry.seed_time))
                .collect()
        }
        None => entries
            .iter()
            .map(|entry| (shift(entry.initial_seed), entry.seed_time))
            .collect(),
    }
}

/// 为用户指定的初始 Seed 选出的启动模式。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeedModeSelection {
    /// 四位大写十六进制。
    pub seed: String,
    pub seed_mode: u8,
    pub seed_time: u32,
    pub settings: GameSettings,
    /// 能到达该 Seed 的模式数。
    pub reachable_mode_count: usize,
}

/// 指定 Seed 时的错误，文字与参考实现一致。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SeedModeError {
    UnsupportedGame(String),
    InvalidSeed,
    InvalidMode,
    Unreachable {
        seed: String,
        game: String,
    },
    NotInMode {
        seed: String,
        game: String,
        mode: u8,
    },
}

impl std::fmt::Display for SeedModeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedGame(game) => write!(f, "不支持的 Seed 表游戏版本: '{game}'"),
            Self::InvalidSeed => f.write_str("指定 Seed 必须是 0000-FFFF 的十六进制数"),
            Self::InvalidMode => f.write_str("Seed 模式必须在 0-9 之间"),
            Self::Unreachable { seed, game } => {
                write!(
                    f,
                    "指定 Seed {seed} 在 {game} 的所有可用 Seed 模式中均不可达"
                )
            }
            Self::NotInMode { seed, game, mode } => {
                write!(f, "指定 Seed {seed} 不在 {game} 的 Seed 表/模式 {mode} 中")
            }
        }
    }
}

impl std::error::Error for SeedModeError {}

/// 去掉一层 `0X` 前缀（输入已转大写）。前缀之后再出现 `0X` 或正负号（如 `0x0x74`、`0x+74`、`0x-0`）
/// 返回 `None`：原版会交给 `int(..., 16)` 再剥一次，这里不接受（FR-44）。不带前缀的 `+001` 等仍按原版处理。
pub(crate) fn strip_hex_prefix(upper: &str) -> Option<&str> {
    match upper.strip_prefix("0X") {
        Some(rest) if rest.starts_with(['+', '-']) || rest.starts_with("0X") => None,
        Some(rest) => Some(rest),
        None => Some(upper),
    }
}

/// 解析用户输入的初始 Seed：去掉首尾空白和一层 `0x` 前缀，1–4 位十六进制，其余按 Python `int(..., 16)`。
pub fn parse_seed_text(text: &str) -> Result<u16, SeedModeError> {
    let upper = text.trim().to_uppercase();
    let digits = strip_hex_prefix(&upper).ok_or(SeedModeError::InvalidSeed)?;
    if digits.is_empty() || digits.chars().count() > 4 {
        return Err(SeedModeError::InvalidSeed);
    }
    python_int(digits, 16)
        .and_then(|value| u16::try_from(value).ok())
        .ok_or(SeedModeError::InvalidSeed)
}

/// 与 [`select_seed_mode`] 相同，但 Seed 为用户输入的文本，检查顺序与原版一致：版本、Seed、模式。
pub fn select_seed_mode_text(
    game: &str,
    seed: &str,
    requested_mode: Option<u8>,
) -> Result<SeedModeSelection, SeedModeError> {
    if SeedTable::bundled(game).is_none() {
        return Err(SeedModeError::UnsupportedGame(game.to_owned()));
    }
    select_seed_mode(game, parse_seed_text(seed)?, requested_mode)
}

/// 为指定初始 Seed 选出启动等待最短的可达模式（参考 `select_seed_mode_for_seed`）。
///
/// `requested_mode` 为 `Some` 时只检查该模式；否则日文版只检查模式 0，其余检查 0–9。
/// 排序依次为启动毫秒、是否需要额外按键、模式编号。
pub fn select_seed_mode(
    game: &str,
    seed: u16,
    requested_mode: Option<u8>,
) -> Result<SeedModeSelection, SeedModeError> {
    let table =
        SeedTable::bundled(game).ok_or_else(|| SeedModeError::UnsupportedGame(game.to_owned()))?;
    let normalized = format!("{seed:04X}");
    if requested_mode.is_some_and(|mode| mode > 9) {
        return Err(SeedModeError::InvalidMode);
    }
    let modes: Vec<u8> = match requested_mode {
        Some(mode) => vec![mode],
        None if game.contains("_jpn_") => vec![0],
        None => (0..10).collect(),
    };
    let mut candidates = Vec::new();
    for mode in modes {
        let settings = seed_mode_settings(mode).expect("模式已检查在 0–9 之间");
        let times = contiguous_seed_list(
            table,
            &settings.setting_key(),
            game,
            &settings.extra_button,
            Some(seed),
        );
        if let Some(&(_, time)) = times.iter().min_by_key(|(_, time)| *time) {
            candidates.push((time, settings.extra_button != "none", mode, settings));
        }
    }
    let count = candidates.len();
    let Some((seed_time, _, seed_mode, settings)) = candidates.into_iter().min() else {
        return Err(match requested_mode {
            None => SeedModeError::Unreachable {
                seed: normalized,
                game: game.to_owned(),
            },
            Some(mode) => SeedModeError::NotInMode {
                seed: normalized,
                game: game.to_owned(),
                mode,
            },
        });
    };
    Ok(SeedModeSelection {
        seed: normalized,
        seed_mode,
        seed_time,
        settings,
        reachable_mode_count: count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_modes_round_trip() {
        for mode in 0..10 {
            let settings = seed_mode_settings(mode).unwrap();
            assert_eq!(settings_seed_mode(&settings), Some(mode));
        }
        assert_eq!(seed_mode_settings(10), None);
        assert_eq!(
            GameSettings::from_route_key("mono_h_start_blackout_r"),
            seed_mode_settings(8).unwrap()
        );
    }

    #[test]
    fn time_strings_follow_python_floor_division() {
        assert_eq!(ms_to_time_str(62_345.0), "00:01:02.345");
        assert_eq!(ms_to_time_str(3_723_000.5), "01:02:03.001");
        // 负值：Python 中 -0.5 // 3600 为 -1，-0.5 % 60 为 59.5。
        assert_eq!(ms_to_time_str(-500.0), "-1:59:59.500");
    }

    #[test]
    fn seed_text_parsing() {
        assert_eq!(parse_seed_text(" 0x7422 "), Ok(0x7422));
        assert_eq!(parse_seed_text("f"), Ok(0xF));
        assert_eq!(parse_seed_text(""), Err(SeedModeError::InvalidSeed));
        assert_eq!(parse_seed_text("12345"), Err(SeedModeError::InvalidSeed));
        assert_eq!(parse_seed_text("XYZ"), Err(SeedModeError::InvalidSeed));
        assert_eq!(parse_seed_text("00_F"), Ok(0xF));
        assert_eq!(parse_seed_text("+001"), Ok(1));
        assert_eq!(parse_seed_text("-000"), Ok(0));
        assert_eq!(parse_seed_text("-001"), Err(SeedModeError::InvalidSeed));
        // FR-44：前缀只剥一层，前缀后不能再有前缀或正负号。
        for text in ["0x0x74", "0X0X74", "0x+74", "0x-0", "0x-74"] {
            assert_eq!(
                parse_seed_text(text),
                Err(SeedModeError::InvalidSeed),
                "{text}"
            );
        }
    }
}
