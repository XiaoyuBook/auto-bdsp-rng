use super::*;
use ::windows::core::HSTRING;
use std::{borrow::Cow, sync::mpsc, time::Instant};
use tauri::{
    WebviewUrl, WebviewWindowBuilder,
    utils::assets::{AssetKey, AssetsIter, CspHash},
};

// 数据目录、测试页面和设备都属本次测试。使用隐藏的 WebView2，按键只发送给它的浏览器 target。
struct TestPage;
impl tauri::Assets<tauri::Wry> for TestPage {
    fn get(&self, key: &AssetKey) -> Option<Cow<'_, [u8]>> {
        (key.as_ref() == "/index.html").then_some(Cow::Borrowed(
            b"<!doctype html><title>Pad test</title><input id='text'>",
        ))
    }
    fn iter(&self) -> Box<AssetsIter<'_>> {
        Box::new(std::iter::empty())
    }
    fn csp_hashes(&self, _: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        Box::new(std::iter::empty())
    }
}

const TIMEOUT: Duration = Duration::from_secs(5);

fn eval(main: &WebviewWindow, js: &str) -> Value {
    let (tx, rx) = mpsc::channel();
    main.eval_with_callback(js, move |result| {
        let _ = tx.send(result);
    })
    .unwrap();
    let json = rx.recv_timeout(TIMEOUT).expect("等待 WebView2 脚本");
    serde_json::from_str(&json).unwrap_or(Value::String(json))
}

fn until(check: impl Fn() -> bool, expected: &str) {
    let deadline = Instant::now() + TIMEOUT;
    while !check() {
        assert!(Instant::now() < deadline, "等待超时：{expected}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn browser_key(main: &WebviewWindow, vk: u8, down: bool) {
    let key = if vk == 27 {
        "Escape".to_owned()
    } else {
        char::from(vk).to_ascii_lowercase().to_string()
    };
    let code = if vk == 27 {
        key.clone()
    } else {
        format!("Key{}", char::from(vk))
    };
    let mut params = json!({"type":if down {"keyDown"} else {"keyUp"}, "key":key, "code":code, "windowsVirtualKeyCode":vk, "nativeVirtualKeyCode":vk});
    if down && vk != 27 {
        params["text"] = json!(key);
    }
    cdp(main, "Input.dispatchKeyEvent", params);
}

fn cdp(main: &WebviewWindow, method: &'static str, params: Value) {
    let (tx, rx) = mpsc::channel();
    main.with_webview(move |target| {
        let completed = tx.clone();
        let handler = webview2_com::CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
            move |status, json| {
                let _ = completed.send(status.map(|_| json));
                Ok(())
            },
        ));
        // SAFETY: 调用仅指向测试控件所属线程及 COM 对象，参数在方法返回前有效。
        let result = unsafe {
            target.controller().CoreWebView2().and_then(|view| {
                view.CallDevToolsProtocolMethod(
                    &HSTRING::from(method),
                    &HSTRING::from(params.to_string()),
                    &handler,
                )
            })
        };
        if let Err(error) = result {
            let _ = tx.send(Err(error));
        }
    })
    .unwrap();
    let response = rx
        .recv_timeout(TIMEOUT)
        .expect("浏览器完成输入命令")
        .expect(method);
    eprintln!("CDP {method} {response}");
    let value: Value = serde_json::from_str(&response).unwrap();
    assert!(value.get("error").is_none(), "{method} {response}");
}

fn open(app: &AppHandle, data_dir: &std::path::Path) {
    let data_dir = data_dir.to_path_buf();
    let (tx, rx) = mpsc::channel();
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let host = handle.state::<HostState>();
        let generation = host.pad_generation.fetch_add(1, Ordering::AcqRel) + 1;
        let close_app = handle.clone();
        let hook = KeyboardHook::test_dispatcher(KeyboardActions {
            close: Arc::new(move || {
                let app = close_app.clone();
                let _ = close_app.run_on_main_thread(move || {
                    let host = app.state::<HostState>();
                    if generation == host.pad_generation.load(Ordering::Acquire) {
                        host.close_pad(&app);
                    }
                });
            }),
            ..Default::default()
        })
        .unwrap();
        host.install_pad_hook(hook).unwrap();
        host.sync_pad_ui(&handle);
        host.present_pad(
            true,
            || {
                WebviewWindowBuilder::new(&handle, PAD, WebviewUrl::App("index.html".into()))
                    .visible(false)
                    .focused(false)
                    .focusable(false)
                    .data_directory(data_dir)
                    .build()
                    .map_err(error)
            },
            |pad| assert!(!pad.is_visible().unwrap()),
        )
        .unwrap();
        host.emit_keyboard(&handle);
        tx.send(()).unwrap();
    })
    .unwrap();
    rx.recv_timeout(TIMEOUT).expect("启用测试手柄");
}

#[test]
#[ignore = "需要 Windows WebView2 运行时；只向隐藏的测试控件投递浏览器按键"]
fn hidden_webview_closes_on_first_escape_and_filters_mapped_text() {
    exercise(false);
}

#[test]
fn pad01_first_escape_closes_and_stale_repeats_preserve_reopened_pad() {
    // Tao 每进程只建立一个事件循环。子进程复用同一测试可执行文件，避免与 Wry 注册用例冲突。
    const CHILD: &str = "BDSP_PAD01_IPC_CHILD";
    if std::env::var_os(CHILD).is_some() {
        exercise(true);
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            concat!(
                "host::host_commands::regression_tests::app_local_keys::",
                "pad01_first_escape_closes_and_stale_repeats_preserve_reopened_pad"
            ),
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn exercise(ipc_only: bool) {
    use controller_port::{MockEasyConTransport, SwitchButton, SwitchReport};
    let profile = tempfile::tempdir().unwrap();
    let data_dir = profile.path().join("webview");
    let mut context = tauri::generate_context!();
    context.config_mut().identifier = format!("org.xiaoyubook.pad-key-test-{}", std::process::id());
    context.set_assets(Box::new(TestPage));
    let app = tauri::Builder::default()
        .any_thread()
        .manage(HostState::default())
        .invoke_handler(tauri::generate_handler![host_input, host_pad_capture_state])
        .build(context)
        .unwrap();
    let main = WebviewWindowBuilder::new(app.handle(), MAIN, WebviewUrl::App("index.html".into()))
        .position(-32000.0, -32000.0)
        .inner_size(160.0, 90.0)
        .decorations(false)
        .skip_taskbar(true)
        .visible(false)
        .focused(false)
        .focusable(false)
        .data_directory(data_dir.clone())
        .initialization_script(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/host/window_input.js"
        )))
        .build()
        .unwrap();
    if !ipc_only {
        // 保持桌面前台不变，给测试控件一个可渲染的离屏表面。
        let hwnd = main.hwnd().unwrap();
        unsafe {
            let _ = ::windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                hwnd,
                ::windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE,
            );
        }
    }
    let wire = MockEasyConTransport::new();
    let port = ControllerPort::new();
    port.connect_with("in-memory", Box::new(wire.clone()))
        .unwrap();
    *app.state::<HostState>().controller.lock().unwrap() = Some(port.clone());
    let handle = app.handle().clone();
    let worker = thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            until(
                || {
                    eval(
                        &main,
                        "Boolean(document.querySelector('#text') && window.__bdspPadCapture)",
                    ) == json!(true)
                },
                "生产输入脚本和测试输入框",
            );
            if ipc_only {
                let invoke = |command: &str, argument: &str| {
                    let script = format!(
                        "window.reply=undefined;window.__TAURI_INTERNALS__.invoke({command:?},{argument}).then(x=>window.reply={{ok:x??null}},e=>window.reply={{error:String(e)}});null"
                    );
                    eval(&main, &script);
                    until(
                        || eval(&main, "typeof window.reply === 'object'") == json!(true),
                        "宿主 IPC 回执",
                    );
                    let reply = eval(&main, "window.reply");
                    assert!(reply.get("error").is_none(), "{command} {reply}");
                    reply["ok"].clone()
                };
                let close = |snap: &Value| {
                    invoke("host_input", &json!({"command":"closePadOnEscape","payload":{"generation":snap["generation"],"epoch":snap["epoch"]}}).to_string());
                };
                // 穷举请求长度与延迟旧事件的边界。每一项都单独打开、关闭、重开。
                for presses in [1, 2, 10] {
                    open(&handle, &data_dir);
                    let snapshot = invoke("host_pad_capture_state", "{}");
                    assert!(snapshot["keys"].as_array().unwrap().contains(&json!(27)));
                    let hwnd = handle.get_webview_window(PAD).unwrap().hwnd().unwrap();
                    close(&snapshot);
                    until(
                        || {
                            handle.get_webview_window(PAD).is_none()
                                && !unsafe {
                                    ::windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(hwnd))
                                }
                                .as_bool()
                        },
                        &format!("{presses} 次关闭序列中的首次请求销毁 HWND"),
                    );
                    open(&handle, &data_dir);
                    let next = invoke("host_pad_capture_state", "{}");
                    assert_ne!(snapshot["generation"], next["generation"]);
                    for _ in 1..presses {
                        close(&snapshot);
                    }
                    // 等同一窗口线程执行完先前请求，再检查当前窗口身份与控制态。
                    let (tx, rx) = mpsc::channel();
                    handle
                        .run_on_main_thread(move || {
                            let _ = tx.send(());
                        })
                        .unwrap();
                    rx.recv_timeout(TIMEOUT).unwrap();
                    assert!(
                        handle.get_webview_window(PAD).is_some(),
                        "{presses} 次序列误关新窗"
                    );
                    let host = handle.state::<HostState>();
                    assert!(host.keyboard_status().enabled);
                    let mut ll = host.keyboard.lock().unwrap().as_ref().unwrap().test_input();
                    for external in [false, true] {
                        let mut send = |vk, down| {
                            if external {
                                assert_eq!(ll.enqueue_in_foreground(vk, down, || -42), vk != b'P');
                            } else {
                                host.device_key(vk, down);
                            }
                        };
                        for (vk, button) in [(b'C', SwitchButton::Home), (b'L', SwitchButton::A)] {
                            let count = wire.reports().len();
                            // 未映射 P 与重复按下夹在已确认的两个发送边沿之间。最后的归中帧作为屏障。
                            for down in [true, true, false] {
                                send(b'P', down);
                            }
                            send(vk, true);
                            assert!(wire.wait_for_reports(count + 1, Instant::now() + TIMEOUT));
                            send(vk, true);
                            send(vk, false);
                            assert!(wire.wait_for_reports(count + 2, Instant::now() + TIMEOUT));
                            assert_eq!(
                                &wire.reports()[count..],
                                &[
                                    SwitchReport {
                                        buttons: vec![button],
                                        ..SwitchReport::NEUTRAL
                                    },
                                    SwitchReport::NEUTRAL
                                ],
                                "关闭次数={presses}，外窗={external}，VK={vk}"
                            );
                        }
                    }
                    close(&next);
                    until(
                        || handle.get_webview_window(PAD).is_none(),
                        "当前代请求销毁重开的浮窗",
                    );
                }
                return;
            }
            eprintln!(
                "首帧前绘制记录：{}",
                eval(
                    &main,
                    "JSON.stringify(performance.getEntriesByType('paint').map(e=>e.name))+' @'+Math.round(performance.now())"
                )
            );
            // Chromium 在页面首帧呈现前丢弃输入，CDP 对未入队的按键同样返回成功。刚加载的隐藏控件
            // 脚本已就绪但可能尚未绘制，等浏览器上报 first-paint 后再投递首个可信按键。
            until(
                || {
                    eval(
                        &main,
                        "performance.getEntriesByType('paint').some(e=>e.name==='first-paint')",
                    ) == json!(true)
                },
                "测试控件完成首帧绘制",
            );
            cdp(
                &main,
                "Page.setWebLifecycleState",
                json!({"state":"active"}),
            );
            cdp(
                &main,
                "Emulation.setFocusEmulationEnabled",
                json!({"enabled":true}),
            );
            // 只观察真实 trusted 标志与原生默认文本。聚焦 DOM 节点不会激活隐藏顶层窗口。
            assert_eq!(
                eval(
                    &main,
                    "(()=>{ window.padObserved=[]; window.addEventListener('keydown',e=>padObserved.push([e.code,e.isTrusted]),true);text.focus(); return document.activeElement===text })()"
                ),
                json!(true)
            );
            assert!(!main.is_focused().unwrap());
            // 用尚未映射的按键校验浏览器驱动及 DOM 默认编辑都已经就绪。
            cdp(
                &main,
                "Runtime.evaluate",
                json!({"expression":"({title:document.title,url:document.URL,input:document.querySelector('#text')?.value,observed:window.padObserved,focus:document.activeElement.id})","returnByValue":true}),
            );
            cdp(&main, "Page.getFrameTree", json!({}));
            browser_key(&main, b'P', true);
            browser_key(&main, b'P', false);
            cdp(
                &main,
                "Runtime.evaluate",
                json!({"expression":"({value:document.querySelector('#text')?.value,observed:window.padObserved})","returnByValue":true}),
            );
            eprintln!(
                "WebView2 首键观测：{}",
                eval(
                    &main,
                    "({value:text.value,observed:padObserved,active:document.activeElement.id,hasFocus:document.hasFocus(),visible:document.visibilityState})"
                )
            );
            until(
                || {
                    eval(
                        &main,
                        "text.value === 'p' && padObserved.some(e=>e[0]==='KeyP' && e[1])",
                    ) == json!(true)
                },
                "测试控件收到可信 P 并插入文本",
            );
            eval(&main, "text.value=''");
            open(&handle, &data_dir);
            for i in 0..10 {
                browser_key(&main, 27, true);
                browser_key(&main, 27, false);
                if i == 0 {
                    until(
                        || {
                            eval(&main, "padObserved.some(e=>e[0]==='Escape' && e[1])")
                                == json!(true)
                        },
                        "首次可信 Esc 到达 WebView2",
                    );
                    until(
                        || {
                            handle
                                .state::<HostState>()
                                .keyboard
                                .lock()
                                .unwrap()
                                .is_none()
                                && handle.get_webview_window(PAD).is_none()
                        },
                        "首次 Esc 关闭手柄并销毁浮窗",
                    );
                }
            }
            until(
                || {
                    eval(
                        &main,
                        "padObserved.filter(e=>e[0]==='Escape' && e[1]).length",
                    ) == json!(10)
                },
                "十个可信 Esc 均到达页面",
            );
            open(&handle, &data_dir);
            for (vk, button) in [(b'C', SwitchButton::Home), (b'L', SwitchButton::A)] {
                let count = wire.reports().len();
                browser_key(&main, vk, true);
                handle.state::<HostState>().device_key(vk, true);
                assert!(wire.wait_for_reports(count + 1, Instant::now() + TIMEOUT));
                assert_eq!(wire.reports().last().unwrap().buttons, vec![button]);
                browser_key(&main, vk, false);
                handle.state::<HostState>().device_key(vk, false);
                assert!(wire.wait_for_reports(count + 2, Instant::now() + TIMEOUT));
                assert_eq!(wire.reports().last(), Some(&SwitchReport::NEUTRAL));
            }
            let count = wire.reports().len();
            browser_key(&main, b'P', true);
            handle.state::<HostState>().device_key(b'P', true);
            browser_key(&main, b'P', false);
            handle.state::<HostState>().device_key(b'P', false);
            until(
                || eval(&main, "text.value") == json!("p"),
                "仅未映射 P 插入文本",
            );
            assert_eq!(wire.reports().len(), count);
            assert_eq!(
                eval(&main, "padObserved.slice(-3)"),
                json!([["KeyC", true], ["KeyL", true], ["KeyP", true]])
            );
            assert!(!main.is_focused().unwrap());
        }));
        handle.exit(0);
        result
    });
    app.run_return(|_, _| {});
    if let Err(failure) = worker.join().unwrap() {
        std::panic::resume_unwind(failure);
    }
}
