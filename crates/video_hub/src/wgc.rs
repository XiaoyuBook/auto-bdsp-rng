//! OBS 投影窗口标题识别及 Windows Graphics Capture 视频源。

/// 判断标题是否以已知的 OBS 投影或多视图名称开头。比较忽略英文大小写及首尾空白。
/// 仅用于发现候选窗口，调用方仍需选择具体窗口句柄。
pub fn is_obs_projector_title(title: &str) -> bool {
    let title = title.trim().to_ascii_lowercase();
    [
        "projector (",
        "projector -",
        "windowed projector",
        "fullscreen projector",
        "multiview -",
        "投影 -",
        "投影（",
        "投影 (",
        "窗口投影",
        "全屏投影",
        "全螢幕投影",
        "全屏幕投影",
        "視窗投影",
        "多視圖 -",
        "多视图 -",
        "プロジェクター",
        "ウィンドウプロジェクター",
        "全画面プロジェクター",
        "フルスクリーンプロジェクター",
        "マルチビュー -",
    ]
    .iter()
    .any(|prefix| title.starts_with(prefix))
}

#[cfg(windows)]
mod native;
#[cfg(all(windows, any(test, feature = "capture-bench")))]
pub(crate) use native::bench_bgra;
#[cfg(windows)]
pub use native::{ObsWindow, enumerate_windows, open};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_localized_titles_and_archive_prefixes() {
        for title in [
            " Windowed Projector (Source) ",
            "Fullscreen Projector (Preview)",
            "PROJECTOR - Preview",
            "Projector (Program)",
            "Multiview - OBS",
            "投影 - 源：窗口采集",
            "窗口投影（预览）",
            "全屏投影（预览）",
            "視窗投影（來源）",
            "全螢幕投影（預覽）",
            "プロジェクター (ソース)",
            "ウィンドウプロジェクター (プレビュー)",
        ] {
            assert!(is_obs_projector_title(title), "{title}");
        }
        assert!(!is_obs_projector_title("OBS 32.0 - 主窗口"));
        assert!(!is_obs_projector_title("Notes on Projector - Preview"));
    }
}
