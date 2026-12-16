//! 在本机测量从合成采集到协议交付的帧率。驱动和 WebView 绘制需要实机测量。
#![cfg(windows)]

use std::{
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use bdsp_core_gateway::{CoreGateway, GatewayOptions, PREVIEW_ORIGIN};
use tauri::http::{Request, Response, StatusCode};
use tauri_shell::host::protocol::ProtocolState;
use video_hub::{
    CaptureSource, FrameHub,
    synthetic::{Fault, SyntheticSource},
};
use windows::Win32::{
    Foundation::FILETIME,
    System::Threading::{GetCurrentProcess, GetProcessTimes},
};

/// Windows 用户态和内核态累计 CPU 时间，以秒计，含进程内采集与编码线程。
fn cpu_seconds() -> f64 {
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    }
    .unwrap();
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    (ticks(kernel) + ticks(user)) as f64 / 10_000_000.0
}

/// 使用与 Windows 宿主相同的网关、编码器配置和协议状态。
fn fixture() -> (tempfile::TempDir, Arc<CoreGateway>, ProtocolState) {
    let dir = tempfile::tempdir().unwrap();
    let mut options = GatewayOptions::new(dir.path(), dir.path());
    options.live_preview = true;
    let gateway = Arc::new(CoreGateway::new(options).unwrap());
    let state = ProtocolState::from_gateway(gateway.clone());
    (dir, gateway, state)
}

fn live(state: &ProtocolState, generation: u64, after: Option<u64>) -> Response<Vec<u8>> {
    let mut url = format!("{PREVIEW_ORIGIN}/live/{generation}");
    if let Some(seq) = after {
        url.push_str(&format!("?after={seq}"));
    }
    state.respond(&Request::get(url).body(()).unwrap())
}

fn delivered_seq(response: &Response<Vec<u8>>) -> u64 {
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.body().starts_with(b"\xff\xd8\xff"));
    response.headers()["x-frame-seq"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn gateway_encodes_only_the_latest_requested_frame_across_windows() {
    let (_dir, gateway, state) = fixture();
    let hub = gateway.frame_hub();
    let generation = hub.generation();
    let mut source =
        SyntheticSource::color_bars("controlled-bars", generation, 1920, 1080, 30, Fault::None)
            .unwrap();
    let encodes = || state.capture().lock().unwrap().preview_encodes();
    // 手动发布让两个窗口精确读到同一原帧。每轮跨过多个编码周期，泄漏的订阅有机会编码。
    let mut publish_while_idle = || {
        let before = encodes();
        let mut seq = 0;
        for _ in 0..4 {
            let frame = source.next_frame(1_000).unwrap();
            seq = frame.frame_seq;
            hub.publish(frame).unwrap();
            thread::sleep(Duration::from_millis(40));
        }
        assert_eq!(encodes(), before, "未请求的原帧触发了 JPEG 编码");
        seq
    };
    let first_seq = publish_while_idle();
    let first = live(&state, generation, None);
    assert_eq!(delivered_seq(&first), first_seq);
    let second_window = live(&state, generation, None);
    assert_eq!(delivered_seq(&second_window), first_seq);
    assert_eq!(second_window.body(), first.body());
    let unchanged = live(&state, generation, Some(first_seq));
    assert_eq!(unchanged.status(), StatusCode::NO_CONTENT);
    assert!(unchanged.body().is_empty());
    assert_eq!(encodes(), 1);

    let latest_seq = publish_while_idle();
    assert!(latest_seq > first_seq + 1);
    assert_eq!(
        delivered_seq(&live(&state, generation, Some(first_seq))),
        latest_seq
    );
    assert_eq!(encodes(), 2, "恢复预览时只应编码最新一帧");
    hub.advance_generation();
    assert_eq!(
        live(&state, generation, Some(latest_seq)).status(),
        StatusCode::CONFLICT
    );
    assert_eq!(encodes(), 2);
    gateway.shutdown_drain().unwrap();
}

#[test]
#[ignore = "本机预览性能测量，请在空闲时运行"]
fn bench_1080p_preview_delivery() {
    for source_fps in [30, 60] {
        let mut rates = [0.0; 3];
        let mut preview = [0.0; 3];
        let mut idle = [0.0; 3];
        let mut delivered_total = 0;
        let mut encoded_total = 0;
        let (_dir, gateway, state) = fixture();
        let mut capture = state.capture().lock().unwrap();
        let source = SyntheticSource::color_bars(
            "bars",
            capture.hub().generation(),
            1920,
            1080,
            source_fps,
            Fault::None,
        )
        .unwrap();
        let generation = capture.start(source, 2_500).unwrap();
        drop(capture);

        let period = Duration::from_secs_f64(1.0 / 30.0);
        // 每种输入分别预热到 5 张不同 JPEG，再开始测量取帧、编码和协议交付。
        let next = |after: Option<u64>| {
            let response = live(&state, generation, after);
            match response.status() {
                StatusCode::OK => {
                    let seq = delivered_seq(&response);
                    assert!(after.is_none_or(|prior| seq > prior));
                    Some(seq)
                }
                StatusCode::NO_CONTENT => None,
                StatusCode::SERVICE_UNAVAILABLE
                    if after.is_none() && response.body() == b"NO_FRAMES" =>
                {
                    None
                }
                status => panic!("意外预览响应 {status}"),
            }
        };
        let mut after = None;
        let mut warmed = 0;
        let warm_start = Instant::now();
        while warmed < 5 {
            assert!(
                warm_start.elapsed() < Duration::from_secs(10),
                "1080p/{source_fps} 预热超时，交付 {warmed} 张"
            );
            if let Some(seq) = next(after) {
                after = Some(seq);
                warmed += 1;
            }
            thread::sleep(period);
        }
        // 每轮都独立检查交付下限和停止请求后的编码数，保留最慢一轮的失败信号。
        for index in 0..rates.len() {
            let initial_encodes = state.capture().lock().unwrap().preview_encodes();
            let mut delivered = 0;
            let initial_cpu = cpu_seconds();
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(4) {
                let tick = Instant::now();
                if let Some(seq) = next(after) {
                    after = Some(seq);
                    delivered += 1;
                }
                thread::sleep(period.saturating_sub(tick.elapsed()));
            }
            let elapsed = start.elapsed().as_secs_f64();
            preview[index] = (cpu_seconds() - initial_cpu) * 100.0 / elapsed;
            let encodes = state.capture().lock().unwrap().preview_encodes();
            encoded_total += encodes - initial_encodes;
            delivered_total += delivered;
            let fps = f64::from(delivered) / elapsed;
            rates[index] = fps;
            assert!(
                fps >= 20.0,
                "1080p/{source_fps} 实测 {fps:.2} FPS，低于 20 FPS；{elapsed:.2} 秒交付 {delivered} 张不同 JPEG"
            );
            let idle_cpu = cpu_seconds();
            let idle_start = Instant::now();
            thread::sleep(Duration::from_secs(1));
            idle[index] = (cpu_seconds() - idle_cpu) * 100.0 / idle_start.elapsed().as_secs_f64();
            assert_eq!(
                state.capture().lock().unwrap().preview_encodes(),
                encodes,
                "停止请求后仍在编码"
            );
        }
        rates.sort_by(f64::total_cmp);
        preview.sort_by(f64::total_cmp);
        idle.sort_by(f64::total_cmp);
        println!(
            "1080p/{source_fps} n=3 × 4s delivered={delivered_total} encoded={encoded_total} median/max fps={:.2}/{:.2} process_cpu_pct={:.2}/{:.2} capture_only_pct={:.2}/{:.2}",
            rates[1], rates[2], preview[1], preview[2], idle[1], idle[2],
        );
        gateway.shutdown_drain().unwrap();
    }
}
