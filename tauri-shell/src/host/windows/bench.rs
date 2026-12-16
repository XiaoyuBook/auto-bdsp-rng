//! 用发布页面测量本地 WebView2。每次启动使用独立进程和用户数据目录。

use super::*;
use crate::host::{host_commands, protocol};
use ::windows::Win32::System::Threading::CREATE_NO_WINDOW;
use ::windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use bdsp_core_gateway::{CoreGateway, GatewayOptions, SYNTHETIC_VIDEO_ID};
use serde_json::{Value, json};
use std::{
    env, fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const CHILD: &str = "BDSP_WEBVIEW_SAMPLE_DIR";
const TIMEOUT: Duration = Duration::from_secs(10);

fn wait(reason: &str, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + TIMEOUT;
    while !ready() {
        assert!(Instant::now() < end, "等待超时：{reason}");
        thread::park_timeout(Duration::from_millis(10));
    }
}

fn eval(window: &WebviewWindow, script: &str) -> Value {
    let (tx, rx) = mpsc::channel();
    window
        .eval_with_callback(script, move |result| tx.send(result).unwrap())
        .unwrap();
    let json = rx.recv_timeout(TIMEOUT).expect("WebView2 脚本回执");
    serde_json::from_str(&json).unwrap()
}

// 非激活显示，所有窗口使用同一隔离配置。复用生产关窗分支和页面，手柄只展示待机状态。
fn open(app: &AppHandle, label: &'static str) -> WebviewWindow {
    let window = async_runtime::block_on(on_main(app.clone(), move |app| {
        let window = match app.get_webview_window(label) {
            Some(window) => window,
            None => {
                let (path, w, h) = match label {
                    // 监看栏在 1180 CSS 像素以上默认展开，双预览测量需要两个活跃画布。
                    MAIN => ("index.html", 1280.0, 720.0),
                    PREVIEW => ("index.html#/preview", 800.0, 480.0),
                    PAD => ("index.html#/pad", 100.0, 100.0),
                    _ => unreachable!(),
                };
                WebviewWindowBuilder::new(app, label, WebviewUrl::App(path.into()))
                    .title("Auto BDSP RNG · WebView2 基准")
                    .inner_size(w, h)
                    .decorations(label == PREVIEW)
                    .transparent(label == PAD)
                    .visible(false)
                    .focusable(false)
                    .focused(false)
                    .data_directory(PathBuf::from(env::var_os(CHILD).unwrap()).join("webview"))
                    .initialization_script(include_str!("probe.js"))
                    .initialization_script(INPUT_SCRIPT)
                    .build()
                    .map_err(error)?
            }
        };
        PreparedPad(window.hwnd().map_err(error)?).show();
        Ok(window)
    }))
    .unwrap();
    let ready = match label {
        MAIN => {
            "!!document.querySelector('[data-testid=monitor]') && performance.getEntriesByName('first-paint').length > 0"
        }
        PREVIEW => "window.bench?.paints > 0 && !document.hidden",
        PAD => "document.querySelector('[data-testid=pad-overlay]')?.dataset.active === 'false'",
        _ => unreachable!(),
    };
    let deadline = Instant::now() + TIMEOUT;
    while eval(&window, ready) != true {
        assert!(
            Instant::now() < deadline,
            "{label} 未就绪：{}",
            eval(
                &window,
                "({width:innerWidth, ready:document.readyState, hidden:document.hidden, paint:performance.getEntriesByType('paint'), state:window.bench, text:document.body?.innerText.slice(0,120)})"
            )
        );
        thread::park_timeout(Duration::from_millis(10));
    }
    assert!(!window.is_focused().unwrap());
    window
}

fn stats(mut values: Vec<u64>) -> [u64; 2] {
    values.sort_unstable();
    [values[values.len() / 2], *values.last().unwrap()]
}

// 单次 CIM 查询也有独立截止时间。标准输出仅包含一行 JSON，错误直接送到测试终端。
fn process_memory() -> Value {
    let script = include_str!("memory.ps1");
    let mut child = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(format!("& {{\n{script}\n}} {}", std::process::id()))
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + TIMEOUT;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("CIM 计数器超时");
        }
        thread::park_timeout(Duration::from_millis(20));
    }
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    let row: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert!(row["private"].as_f64().unwrap() > 0.0, "{row}");
    row
}

fn sample(app: &AppHandle, name: &str) -> [Value; 2] {
    let rows: [_; 3] = std::array::from_fn(|_| {
        let mut row = process_memory();
        for key in ["urls", "listeners", "heap"] {
            row[key] = json!(0);
        }
        for window in app.webview_windows().values() {
            let js = eval(
                window,
                "({ ...window.bench, heap: performance.memory.usedJSHeapSize })",
            );
            for key in ["urls", "listeners", "heap"] {
                row[key] = json!(row[key].as_u64().unwrap() + js[key].as_u64().unwrap());
            }
        }
        row
    });
    let mut result = json!({});
    for key in [
        "processes",
        "private",
        "working",
        "gpuMax",
        "urls",
        "listeners",
        "heap",
    ] {
        let values: Vec<_> = rows
            .iter()
            .filter_map(|row| row[key].as_f64().map(|v| v as u64))
            .collect();
        if values.len() == rows.len() {
            result[key] = json!(stats(values));
        } else {
            assert_eq!(key, "gpuMax");
            result[key] = Value::Null;
        }
    }
    println!("webview {name} n=3 median/max bytes/counts={result}");
    [result["urls"].clone(), result["listeners"].clone()]
}

fn exercise(app: &AppHandle, gateway: &CoreGateway, start_ms: f64, dir: &Path) {
    let main = open(app, MAIN);
    let paint = eval(
        &main,
        "performance.timeOrigin + performance.getEntriesByName('first-paint')[0].startTime",
    );
    let first = paint.as_f64().unwrap() - start_ms;
    assert!(first > 0.0);
    fs::write(dir.join("paint"), first.round().to_string()).unwrap();
    if env::var_os("BDSP_WEBVIEW_WINDOWS").is_none() {
        return;
    }
    gateway
        .request(
            "devices.connectVideo",
            json!({"device":SYNTHETIC_VIDEO_ID, "api":"mf"}),
        )
        .unwrap();
    wait("主画布首张预览", || {
        eval(&main, "bench.paints > 0") == true
    });
    let main_counts = sample(app, "main");
    let mut latency = Vec::new();
    for _ in 0..20 {
        // 页面内切换识别框，下一次动画帧作为已提交交互的观察点。
        main.eval("(() => { const t = performance.now(); bench.latency = null; document.querySelector('[data-testid=monitor] input').click(); requestAnimationFrame(() => bench.latency = Math.round((performance.now() - t) * 1000)); })()").unwrap();
        wait("识别框交互", || {
            eval(&main, "bench.latency !== null") == true
        });
        latency.push(eval(&main, "bench.latency").as_u64().unwrap());
    }
    println!("interaction_us n=20 median/max={:?}", stats(latency));
    let mut first_close = None;
    for cycle in 1..=20 {
        let preview = open(app, PREVIEW);
        let before = eval(&preview, "bench.paints").as_u64().unwrap();
        wait("独立预览恢复交付", || {
            eval(&preview, "bench.paints").as_u64().unwrap() > before
        });
        if cycle == 1 {
            sample(app, "dual");
        }
        let pad = open(app, PAD);
        if cycle == 1 {
            sample(app, "dual+pad");
        }
        // 与非激活显示配对。直接显示原生窗口后 Tao 的 VISIBLE 标记仍为假，会跳过 hide。
        drop(pad);
        async_runtime::block_on(on_main(app.clone(), move |app| {
            let host = app.state::<HostState>();
            host.close_pad(app);
            host.focus(app, PREVIEW, false);
            let hwnd = preview.hwnd().map_err(error)?;
            // SAFETY: HWND 来自当前持有的独立预览窗，在同一次 UI 线程回调内立即使用，期间窗口仍然有效。
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            Ok(())
        }))
        .unwrap();
        wait("手柄销毁", || app.get_webview_window(PAD).is_none());
        wait("独立窗隐藏", || {
            !app.get_webview_window(PREVIEW)
                .unwrap()
                .is_visible()
                .unwrap()
        });
        if cycle == 1 {
            first_close = Some(sample(app, "closed-1"));
        } else if cycle == 20 {
            // 隐藏的预览保留当前图与恢复监听，重复开关应回到相同窗口集合的基线。
            assert_eq!(Some(sample(app, "closed-20")), first_close);
        }
    }
    main.minimize().unwrap();
    wait("主窗最小化", || main.is_minimized().unwrap());
    sample(app, "minimized");
    if let Some(preview) = app.get_webview_window(PREVIEW) {
        preview.destroy().unwrap();
        wait("独立预览销毁", || {
            app.get_webview_window(PREVIEW).is_none()
        });
    }
    assert_eq!(sample(app, "minimized-no-preview"), main_counts);
}

fn run(dir: PathBuf) {
    let mut ctx = tauri::generate_context!();
    ctx.config_mut().identifier = format!("org.xiaoyubook.bench-{}", std::process::id());
    let builder = tauri::Builder::default()
        .any_thread()
        .manage(HostState::default())
        .invoke_handler(tauri::generate_handler![
            host_commands::host_request,
            host_commands::host_input,
            host_commands::host_snapshot,
            host_commands::host_pad_capture_state,
        ])
        .on_window_event(handle_event);
    let app = protocol::register_managed(builder).build(ctx).unwrap();
    let config = dir.join("config");
    let mut options = GatewayOptions::new(&config, &dir);
    options.live_preview = true;
    options.synthetic.enabled = true;
    options.resource_dir = Some(
        env::var_os("BDSP_BENCH_RESOURCE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env::var_os("APPDATA").unwrap()).join("org.xiaoyubook.auto-bdsp-rng")
            }),
    );
    let start = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let gateway = Arc::new(CoreGateway::new(options).unwrap());
    let host = app.state::<HostState>();
    let configure = Instant::now();
    host.configure(app.handle(), config).unwrap();
    println!("host.configure_us={}", configure.elapsed().as_micros());
    host.attach_gateway(gateway.clone());
    host.forward_events(app.handle().clone(), &gateway).unwrap();
    app.manage(protocol::ProtocolState::from_gateway(gateway.clone()));
    let handle = app.handle().clone();
    let worker = thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            exercise(&handle, &gateway, start.as_secs_f64() * 1000.0, &dir);
        }));
        let drained = gateway.shutdown_drain();
        handle.state::<HostState>().teardown();
        handle.exit(0);
        drained.unwrap();
        result
    });
    app.run_return(|_, _| {});
    if let Err(failure) = worker.join().unwrap() {
        std::panic::resume_unwind(failure);
    }
}

#[test]
#[ignore = "真实发布前端和 Windows WebView2，非激活显示窗口，20 次开关"]
fn bench_webview_memory() {
    if let Some(dir) = env::var_os(CHILD) {
        run(dir.into());
        return;
    }
    // Tao 每个进程只创建一次事件循环。父进程监督截止时间，进程退出后再清理浏览器目录。
    let exe = env::current_exe().unwrap();
    let end = Instant::now() + Duration::from_secs(150);
    let mut paints = Vec::new();
    for index in 0..3 {
        let temp = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let mut cmd = Command::new(&exe);
        cmd.args([
            "--exact",
            thread::current().name().unwrap(),
            "--ignored",
            "--nocapture",
        ])
        .env(CHILD, temp.path())
        .env("WEBVIEW2_USER_DATA_FOLDER", temp.path().join("webview"));
        if index == 2 {
            cmd.env("BDSP_WEBVIEW_WINDOWS", "1");
        }
        let mut child = cmd.spawn().unwrap();
        let success = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status.success();
            }
            if Instant::now() >= end {
                child.kill().unwrap();
                child.wait().unwrap();
                break false;
            }
            thread::park_timeout(Duration::from_millis(20));
        };
        let paint = fs::read_to_string(temp.path().join("paint"));
        let dir = temp.keep();
        wait("释放 WebView2 配置目录", || {
            fs::remove_dir_all(&dir).is_ok() || !dir.exists()
        });
        assert!(success, "WebView2 测量子进程失败或超时");
        paints.push(paint.unwrap().parse().unwrap());
    }
    println!("first_paint_ms n=3 median/max={:?}", stats(paints));
}
