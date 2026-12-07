//! 两种 Windows 采集后端共用的默认模式排序；数值较小的模式先试。

pub(super) const TARGET_FPS: u32 = 30;
const TARGET_MILLIFPS: u64 = TARGET_FPS as u64 * 1000;
// 29.97 FPS 与整数 30 FPS 的采集模式视为同档，也容纳 100 ns 帧间隔的舍入误差。
const TOLERANCE_MILLIFPS: u64 = 100;

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct ModeRank {
    shortfall_millifps: u64,
    size_distance_px: u64,
    excess_millifps: u64,
    subtype_priority: usize,
}

pub(super) fn rank(
    width: u32,
    height: u32,
    fps_numerator: u32,
    fps_denominator: u64,
    subtype_priority: usize,
) -> ModeRank {
    let millifps = (u64::from(fps_numerator) * 1000).checked_div(fps_denominator);
    let rate = millifps.filter(|_| fps_numerator > 0);
    ModeRank {
        // 帧率都不足时，先选最快的；未声明帧率的模式仍可在已知模式不可用时尝试。
        shortfall_millifps: rate.map_or(u64::MAX, |fps| {
            (TARGET_MILLIFPS - TOLERANCE_MILLIFPS).saturating_sub(fps)
        }),
        size_distance_px: u64::from(width.abs_diff(1920)) + u64::from(height.abs_diff(1080)),
        excess_millifps: rate
            .unwrap_or(0)
            .saturating_sub(TARGET_MILLIFPS + TOLERANCE_MILLIFPS),
        subtype_priority,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smooth_target_beats_slow_native_format_and_4k() {
        let mjpeg = rank(1920, 1080, 30, 1, 2);
        assert!(mjpeg < rank(1920, 1080, 5, 1, 0));
        assert!(mjpeg < rank(3840, 2160, 30, 1, 0));
        assert!(rank(1280, 720, 30, 1, 2) < rank(1920, 1080, 5, 1, 0));
        assert!(rank(1280, 720, 30, 1, 2) < rank(3840, 2160, 30, 1, 0));
    }

    #[test]
    fn fractional_target_uses_format_tiebreaker_before_driver_order() {
        let ntsc = rank(1920, 1080, 30_000, 1001, 0);
        assert_eq!(ntsc, rank(1920, 1080, 30, 1, 0));
        assert!(ntsc < rank(1920, 1080, 30, 1, 1));
        assert!(rank(1920, 1080, 30, 1, 2) < rank(1920, 1080, 60, 1, 0));
    }

    #[test]
    fn prioritizes_fastest_slow_mode_and_keeps_unknown_rate_as_fallback() {
        assert!(rank(1280, 720, 25, 1, 2) < rank(1920, 1080, 15, 1, 0));
        assert!(rank(1280, 720, 5, 1, 2) < rank(1920, 1080, 0, 0, 0));
        assert!(rank(1920, 1080, 0, 1, 2) < rank(3840, 2160, 30, 0, 0));
    }
}
