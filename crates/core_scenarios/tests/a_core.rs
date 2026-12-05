//! A-core 的契约冒烟入口。串口慢写与接管回放由手柄工作包接入。

use controller_port::{HatDir, StickPos, SwitchReport};

#[test]
fn neutral_report_releases_every_input() {
    let neutral = SwitchReport::NEUTRAL;
    assert!(neutral.buttons.is_empty());
    assert_eq!(neutral.hat, HatDir::Center);
    assert_eq!(neutral.left_stick, StickPos { x: 128, y: 128 });
    assert_eq!(neutral.right_stick, neutral.left_stick);
}
