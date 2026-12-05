use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use controller_port::{ControllerPort, ManualChannelState, MockEasyConTransport, NeutralReceipt};
use tauri_shell::host::keyboard_hook::{
    InputBlock, KeyboardActions, KeyboardHook, KeyboardHookError,
};

#[test]
fn real_win32_hook_initializes_releases_and_reinstalls() {
    // 使用本机原生消息泵。测试不注入桌面按键，也不抢焦点。
    let (mode_tx, mode_rx) = mpsc::channel();
    let actions = KeyboardActions {
        mode_changed: Arc::new(move |mode| {
            let _ = mode_tx.send(mode);
        }),
        ..KeyboardActions::default()
    };
    let hook = KeyboardHook::start(actions).expect("安装真实 WH_KEYBOARD_LL");
    assert_eq!(hook.mode(), ManualChannelState::Closed);
    assert!(matches!(
        KeyboardHook::start(KeyboardActions::default()),
        Err(KeyboardHookError::AlreadyInstalled)
    ));

    let port = ControllerPort::new();
    let transport = MockEasyConTransport::new();
    port.connect_with("COM-hook-test", Box::new(transport.clone()))
        .unwrap();
    hook.attach(Some(port.clone()));
    hook.set_block(InputBlock::Typing, true);
    hook.set_block(InputBlock::Ime, true);
    hook.set_mode(ManualChannelState::Enabled).unwrap();
    assert_eq!(
        mode_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        ManualChannelState::Enabled
    );
    assert_eq!(port.output().manual_state, ManualChannelState::Standby);

    let lease = port.acquire().unwrap();
    assert!(matches!(
        lease.release_with_deadline(Instant::now() + Duration::from_secs(2)),
        NeutralReceipt::SerialWrite { .. }
    ));
    hook.set_block(InputBlock::Typing, false);
    hook.set_block(InputBlock::Ime, false);
    assert_eq!(hook.mode(), ManualChannelState::Standby);
    assert_eq!(
        mode_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        ManualChannelState::Standby
    );

    drop(hook);
    // 分发线程已退出（最后一个回调发送方也销毁），原生线程则可再次安装。
    match mode_rx.try_recv() {
        Ok(ManualChannelState::Closed) => {
            assert_eq!(mode_rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        }
        other => assert_eq!(other, Err(mpsc::TryRecvError::Disconnected)),
    }
    assert_eq!(port.output().manual_state, ManualChannelState::Closed);
    let reopened = KeyboardHook::start(KeyboardActions::default()).unwrap();
    assert_eq!(reopened.mode(), ManualChannelState::Closed);
    drop(reopened);
}
