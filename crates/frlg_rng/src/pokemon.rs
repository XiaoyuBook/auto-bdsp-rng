//! 由 PID 与个体值派生的属性：闪光、性别、觉醒力量和野生遭遇槽位。

use crate::ivs::Ivs;

/// 闪光类别：0 不闪，1 星闪，2 方闪（PSV 与 TSV 完全相同）。
pub fn shiny(pid: u32, tsv: u16) -> u8 {
    let psv = ((pid >> 16) ^ (pid & 0xFFFF)) as u16;
    if psv == tsv {
        2
    } else if (psv ^ tsv) < 8 {
        1
    } else {
        0
    }
}

/// 性别：0 雄，1 雌，2 无性别。`ratio` 为种族性别阈值，255 无性别、254 全雌、0 全雄。
pub fn gender(pid: u32, ratio: u8) -> u8 {
    match ratio {
        255 => 2,
        254 => 1,
        0 => 0,
        _ => u8::from((pid & 0xFF) < u32::from(ratio)),
    }
}

/// 觉醒力量的 `(属性编号, 威力)`；属性编号 0..=15，威力 30..=70。
/// 第三世代按 HP / 攻击 / 防御 / 速度 / 特攻 / 特防 的位序取值。
pub fn hidden_power(ivs: &Ivs) -> (u8, u8) {
    const ORDER: [usize; 6] = [0, 1, 2, 5, 3, 4];
    let mut kind = 0u32;
    let mut power = 0u32;
    for (bit, index) in ORDER.iter().enumerate() {
        kind |= u32::from(ivs[*index] & 1) << bit;
        power |= u32::from((ivs[*index] >> 1) & 1) << bit;
    }
    ((kind * 15 / 63) as u8, (30 + power * 40 / 63) as u8)
}

/// 野生遭遇方式，编号与参考实现相同。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EncounterType {
    Grass = 0,
    Surfing = 1,
    OldRod = 2,
    GoodRod = 3,
    SuperRod = 4,
    RockSmash = 5,
}

impl EncounterType {
    /// 参考实现的英文名称；未知名称按草丛处理，与参考实现一致。
    pub fn from_name(name: &str) -> Self {
        match name {
            "Surfing" => Self::Surfing,
            "OldRod" => Self::OldRod,
            "GoodRod" => Self::GoodRod,
            "SuperRod" => Self::SuperRod,
            "RockSmash" => Self::RockSmash,
            _ => Self::Grass,
        }
    }

    /// 槽位的累计百分比上界（第 i 个槽位覆盖 `[上一个上界, thresholds[i])`）。
    fn thresholds(self) -> &'static [u8] {
        match self {
            Self::Grass => &[20, 40, 50, 60, 70, 80, 85, 90, 94, 98, 99, 100],
            Self::Surfing | Self::RockSmash => &[60, 90, 95, 99, 100],
            Self::OldRod => &[70, 100],
            Self::GoodRod => &[60, 80, 100],
            Self::SuperRod => &[40, 80, 95, 99, 100],
        }
    }
}

/// 由遭遇随机数（已对 100 取模或未取模均可）得到槽位序号，只覆盖无特性领头的情况。
pub fn encounter_slot(rand: u32, encounter: EncounterType) -> usize {
    let value = (rand % 100) as u8;
    encounter
        .thresholds()
        .iter()
        .position(|bound| value < *bound)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shiny_classes() {
        assert_eq!(shiny(0x0000_1234, 0x1234), 2);
        assert_eq!(shiny(0x0000_1234, 0x1233), 1);
        assert_eq!(shiny(0x0000_1234, 0x1230 ^ 0x8), 0);
    }

    #[test]
    fn hidden_power_extremes() {
        assert_eq!(hidden_power(&[31; 6]), (15, 70));
        assert_eq!(hidden_power(&[0; 6]), (0, 30));
    }

    #[test]
    fn grass_slots_cover_all_hundredths() {
        let mut counts = [0; 12];
        for value in 0..100 {
            counts[encounter_slot(value, EncounterType::Grass)] += 1;
        }
        assert_eq!(counts, [20, 20, 10, 10, 10, 10, 5, 5, 4, 4, 1, 1]);
    }
}
