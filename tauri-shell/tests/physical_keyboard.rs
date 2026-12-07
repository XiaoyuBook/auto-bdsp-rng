//! 跨进程物理键验收。默认只创建隐藏的 Win32 EDIT 并核对其归属与内容。
//! 交互验收使用英文直接输入，在外部编辑框中按标题提示轻点 L、P、Esc。
//! `cargo test --manifest-path tauri-shell/Cargo.toml --test physical_keyboard -- --ignored --exact physical_keys_in_external_edit --nocapture`
#![cfg(windows)]

use std::{
    env,
    process::{self, Child, Command},
    thread,
    time::{Duration, Instant},
};

use controller_port::{
    ControllerPort, ManualChannelState, MockEasyConTransport, SwitchButton, SwitchReport,
};
use tauri_shell::host::keyboard_hook::{KeyboardActions, KeyboardHook, Keymap};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        UI::WindowsAndMessaging::*,
    },
    core::{HSTRING, PCWSTR, w},
};

const FIXTURE: &str = "BDSP_PHYSICAL_EDIT_FIXTURE_MODE";
const HUMAN_TIMEOUT: Duration = Duration::from_secs(60);

fn fixture_title(pid: u32) -> HSTRING {
    format!("手柄验收 {pid} — 请先切到英文输入，再主动点击本窗口的编辑框").into()
}

#[test]
#[ignore = "父测试通过专用环境变量启动的编辑器子进程"]
fn edit_fixture_process() {
    let Ok(mode) = env::var(FIXTURE) else { return };
    let visible = mode == "interactive";
    // SAFETY: 仅创建当前线程自己的窗口；使用系统自带的对话框与 EDIT 窗口过程。
    unsafe {
        let frame = CreateWindowExW(
            WS_EX_APPWINDOW,
            w!("#32770"),
            &fixture_title(process::id()),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            700,
            140,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let text = if visible { w!("") } else { w!("fixture-ready") };
        CreateWindowExW(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            text,
            WS_CHILD | WS_VISIBLE | WS_TABSTOP,
            16,
            18,
            600,
            32,
            Some(frame),
            None,
            None,
            None,
        )
        .unwrap();
        if visible {
            SetWindowPos(
                frame,
                None,
                0,
                0,
                0,
                0,
                SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER,
            )
            .unwrap();
        }
        let mut msg = MSG::default();
        while IsWindow(Some(frame)).as_bool() && GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

struct Editor {
    child: Child,
    frame: HWND,
    edit: HWND,
}

impl Drop for Editor {
    fn drop(&mut self) {
        // 启动超时、断言失败和正常结束都只回收本次创建的子进程。
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Editor {
    fn launch(mode: &str) -> Self {
        let child = Command::new(env::current_exe().unwrap())
            .args(["--ignored", "--exact", "edit_fixture_process"])
            .env(FIXTURE, mode)
            .spawn()
            .unwrap();
        let title = fixture_title(child.id());
        let mut app = Self {
            child,
            frame: HWND::default(),
            edit: HWND::default(),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            // SAFETY: 查找刚启动的子进程，通过 PID 核对父窗和编辑框的所有者。
            unsafe {
                if let Ok(frame) = FindWindowW(w!("#32770"), &title)
                    && let Ok(edit) = FindWindowExW(Some(frame), None, w!("EDIT"), PCWSTR::null())
                {
                    app.check_owner(frame);
                    app.check_owner(edit);
                    app.frame = frame;
                    app.edit = edit;
                    return app;
                }
            }
            assert!(
                app.child.try_wait().unwrap().is_none(),
                "编辑框子进程提前退出"
            );
            assert!(Instant::now() < deadline, "编辑框子进程启动超时");
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn check_owner(&self, hwnd: HWND) -> u32 {
        let mut pid = 0;
        let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        assert_eq!(pid, self.child.id(), "测试窗口已关闭或句柄已更换");
        tid
    }

    fn focused(&self) -> bool {
        let tid = self.check_owner(self.edit);
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            GetForegroundWindow() == self.frame
                && GetGUIThreadInfo(tid, &mut gui).is_ok()
                && gui.hwndFocus == self.edit
        }
    }

    fn text(&self) -> String {
        self.check_owner(self.edit);
        let mut buf = [0u16; 64];
        let mut count = 0;
        // SAFETY: WM_GETTEXT 由 USER32 跨进程复制，目标是 fixture 的 EDIT，缓冲区按 UTF-16 单元计长。
        let sent = unsafe {
            SendMessageTimeoutW(
                self.edit,
                WM_GETTEXT,
                WPARAM(buf.len()),
                LPARAM(buf.as_mut_ptr() as isize),
                SMTO_ABORTIFHUNG,
                250,
                Some(&mut count),
            )
        };
        assert_ne!(sent.0, 0, "编辑框无响应");
        String::from_utf16_lossy(&buf[..count])
    }

    fn read_stage(&self, prompt: &str, expected: &str) {
        self.check_owner(self.frame);
        let title = HSTRING::from(prompt);
        // SAFETY: 系统在 WM_SETTEXT 调用期间复制标题，仅更新测试窗的操作提示。
        let sent = unsafe {
            SendMessageTimeoutW(
                self.frame,
                WM_SETTEXT,
                WPARAM(0),
                LPARAM(title.as_ptr() as isize),
                SMTO_ABORTIFHUNG,
                250,
                None,
            )
        };
        assert_ne!(sent.0, 0, "测试窗无响应");
        let deadline = Instant::now() + HUMAN_TIMEOUT;
        loop {
            assert!(self.focused(), "编辑框失焦，终止验收");
            let text = self.text().to_ascii_lowercase();
            assert!(
                expected.starts_with(&text),
                "{prompt}：编辑框收到 {text:?}，预期 {expected:?}"
            );
            if text == expected {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{prompt}：等待物理键超时，已收到 {text:?}"
            );
            thread::sleep(Duration::from_millis(15));
        }
    }
}

#[test]
fn reads_hidden_edit_from_another_process() {
    let editor = Editor::launch("hidden");
    assert!(!unsafe { IsWindowVisible(editor.frame) }.as_bool());
    assert_eq!(editor.text(), "fixture-ready");
}

#[test]
#[ignore = "交互验收，需要操作者主动点击测试窗并按物理键"]
fn physical_keys_in_external_edit() {
    let editor = Editor::launch("interactive");
    eprintln!("请在任务栏找到手柄验收窗，点击输入框，然后按标题操作。可关闭该窗口取消。");
    let deadline = Instant::now() + HUMAN_TIMEOUT;
    while !editor.focused() {
        assert!(Instant::now() < deadline, "等待操作者点击编辑框超时");
        thread::sleep(Duration::from_millis(20));
    }
    let transport = MockEasyConTransport::new();
    let port = ControllerPort::new();
    port.connect_with("COM-physical-qa", Box::new(transport.clone()))
        .unwrap();
    let (closed_tx, closed_rx) = std::sync::mpsc::channel();
    let hook = KeyboardHook::start(KeyboardActions {
        close: std::sync::Arc::new(move || {
            let _ = closed_tx.send(());
        }),
        ..Default::default()
    })
    .unwrap();
    hook.attach(Some(port.clone()));
    hook.set_keymap(Keymap::from_bindings(&[("l".into(), "A".into())].into()).unwrap());
    assert!(editor.focused());
    hook.set_mode(ManualChannelState::Enabled).unwrap();
    let start = transport.reports().len();
    editor.read_stage("已启用：轻点并松开 L，再轻点 P", "p");
    assert!(
        transport.wait_for_reports(start + 2, Instant::now() + Duration::from_secs(1)),
        "缺少 A 按下或松开的串口报告"
    );
    assert_eq!(
        &transport.reports()[start..],
        &[
            SwitchReport {
                buttons: vec![SwitchButton::A],
                ..SwitchReport::NEUTRAL
            },
            SwitchReport::NEUTRAL,
        ]
    );

    // 切换模式会异步排队一帧归中；把它与操作者随后按键产生的报告区分开。
    let standby = transport.reports().len();
    hook.set_mode(ManualChannelState::Standby).unwrap();
    assert!(transport.wait_for_reports(standby + 1, Instant::now() + Duration::from_secs(1)));
    editor.read_stage("待机：轻点并松开 L，再轻点 P", "plp");
    assert_eq!(&transport.reports()[standby..], &[SwitchReport::NEUTRAL]);

    // 在编辑器持续前台时重新启用。P 确认操作者已完成 Esc，再观察真正的关闭回调。
    hook.set_mode(ManualChannelState::Enabled).unwrap();
    let closed = transport.reports().len();
    editor.read_stage("恢复控制：轻点 Esc，再轻点 P", "plpp");
    closed_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("实体 Esc 未触发后台手柄关闭");
    assert_eq!(hook.mode(), ManualChannelState::Closed);
    drop(hook);
    assert!(transport.wait_for_reports(closed + 1, Instant::now() + Duration::from_secs(1)));
    editor.read_stage("已关闭：轻点并松开 L，再轻点 P", "plpplp");
    assert_eq!(&transport.reports()[closed..], &[SwitchReport::NEUTRAL]);
}
