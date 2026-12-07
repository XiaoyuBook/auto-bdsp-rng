//! 用仓内 EasyCon C# 回调实际生成的结果检验捕获入口。按键只进入内存队列。
use super::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct Reference {
    cases: Vec<Case>,
}

#[derive(Debug, Deserialize)]
struct Case {
    vk: u32,
    sys: bool,
    flags: [u32; 3],
    down: [bool; 3],
    consumed: [bool; 3],
    actions: Vec<String>,
}

#[test]
fn active_keyboard_matches_easycon_callback_vectors() {
    let reference: Reference =
        serde_json::from_str(include_str!("../../../tests/fixtures/easycon-capture.json")).unwrap();
    // 一次按下、一次自动重复和一次松开。枚举每一步分别位于主窗或外窗。
    for case in reference.cases {
        for focus in 0..8 {
            let (_hook, mut input) = KeyboardHook::test_fixture();
            let gate = input.producer.gate.clone();
            gate.hwnd.store(42, Release);
            gate.probe_active.store(true, Release);
            gate.mode.store(GAMEPLAY, Release);
            let mut actions = Vec::new();
            for step in 0..3 {
                let message = match (case.sys, case.down[step]) {
                    (false, true) => WM_KEYDOWN,
                    (false, false) => WM_KEYUP,
                    (true, true) => WM_SYSKEYDOWN,
                    (true, false) => WM_SYSKEYUP,
                };
                let data = KBDLLHOOKSTRUCT {
                    vkCode: case.vk,
                    flags: windows::Win32::UI::WindowsAndMessaging::KBDLLHOOKSTRUCT_FLAGS(
                        case.flags[step],
                    ),
                    time: system_tick_ms() as u32,
                    ..Default::default()
                };
                let foreground = if focus & (1 << step) == 0 { 42 } else { 43 };
                let consumed = input.producer.hardware(
                    &data,
                    message_down(message).unwrap(),
                    || foreground,
                    |_| false,
                );
                assert_eq!(
                    consumed, case.consumed[step],
                    "{case:?} step={step} focus={focus}"
                );
                while let Some(edge) = gate.edges.pop() {
                    assert_eq!(u32::from(edge.vk), case.vk);
                    actions.push(match (edge.vk, edge.down) {
                        (ESC, true) => "close",
                        (_, true) => "down",
                        (_, false) => "up",
                    });
                }
            }
            assert_eq!(actions, case.actions, "{case:?} focus={focus}");
        }
    }
}
