//! 仅测量 Windows 进程内的网关启动和空闲成本，配置、脚本目录与玩家数据隔离。

use super::*;
use std::{cell::Cell, env, process::Command};

thread_local! {
    // 只统计基准线程主动执行的扫描，排除同时运行的观察线程。
    static STATUS_BUILDS: Cell<usize> = const { Cell::new(0) };
    pub(super) static REFERENCE: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn count_status(event: &Value) {
    if matches!(
        event["type"].as_str(),
        Some("device.status" | "controller.output" | "app.activity")
    ) {
        STATUS_BUILDS.set(STATUS_BUILDS.get() + 1);
    }
}

#[test]
#[ignore = "已连接设备稳态下 device.status 复用与参照重建对照（1001 轮）"]
fn bench_connected_device_status_reuse() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = GatewayOptions::new(dir.path(), dir.path());
    options.synthetic.enabled = true;
    options.live_preview = true;
    options.ocr = Some(Arc::new(vision_ops::ocr::MockOcrEngine::fixed("", 1.0)));
    let gateway = CoreGateway::new(options).unwrap();
    gateway.set_opening_video_for_test(None);
    let generation = gateway.frames.generation();
    let frame = Arc::new(video_hub::RawFrame {
        source_id: generation.to_string(),
        video_generation: generation,
        frame_id: 1,
        frame_seq: 1,
        captured_at_ms: video_hub::monotonic_ms(),
        width: 1920,
        height: 1080,
        pixel_format: video_hub::PixelFormat::Bgra8,
        planes: vec![video_hub::PlaneLayout {
            offset: 0,
            stride: 1920 * 4,
        }],
        bytes: vec![0; 1920 * 1080 * 4].into(),
    });
    gateway.frames.publish(frame).unwrap();
    gateway
        .request(
            "devices.connectEasyCon",
            json!({"port":crate::synthetic::VIRTUAL_EASYCON_PORT}),
        )
        .unwrap();
    // 预热一次使稳态缓存就绪，统计稳态 1001 轮的 JSON 构造次数与耗时。
    gateway.scan_devices_for_test();

    let mut builds = [0; 2];
    let mut times: [Vec<u128>; 2] = [Vec::with_capacity(1001), Vec::with_capacity(1001)];
    for round in 0..1001 {
        for index in [round % 2, 1 - round % 2] {
            REFERENCE.set(index == 0);
            STATUS_BUILDS.set(0);
            let start = Instant::now();
            gateway.scan_devices_for_test();
            times[index].push(start.elapsed().as_nanos());
            builds[index] += STATUS_BUILDS.get();
        }
    }
    REFERENCE.set(false);
    assert_eq!(builds, [1001, 0]);
    let stats = |mut samples: Vec<u128>| {
        samples.sort_unstable();
        [samples[500], samples[950], samples[990], samples[1000]]
    };
    for (index, samples) in times.into_iter().enumerate() {
        println!(
            "connected_device_status reference={} n=1001 status_json={} ns(median/p95/p99/max)={:?}",
            index == 0,
            builds[index],
            stats(samples)
        );
    }
    gateway.shutdown_drain().unwrap();
}

#[test]
#[ignore = "分段计时一次空闲扫描，记录真正构造的状态事件数"]
fn bench_observer_scan() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = GatewayOptions::new(dir.path(), dir.path());
    options.ocr = Some(Arc::new(vision_ops::ocr::MockOcrEngine::fixed("", 1.0)));
    let gateway = CoreGateway::new(options).unwrap();
    let events = gateway.subscribe_events();
    let steps: [fn(&CoreGateway); 6] = [
        CoreGateway::sync_manual_taps,
        CoreGateway::sync_controller,
        CoreGateway::scan_devices_for_test,
        CoreGateway::sync_activity,
        CoreGateway::sync_logs,
        CoreGateway::persist_logs,
    ];
    let mut builds = [0; 2];
    let mut samples: [[Vec<_>; 6]; 2] =
        std::array::from_fn(|_| std::array::from_fn(|_| Vec::with_capacity(1001)));
    let mut totals = [Vec::new(), Vec::new()];
    for round in 0..1001 {
        for index in [round % 2, 1 - round % 2] {
            REFERENCE.set(index == 0);
            STATUS_BUILDS.set(0);
            let scan = Instant::now();
            for (step, times) in steps.iter().zip(&mut samples[index]) {
                let start = Instant::now();
                step(&gateway);
                times.push(start.elapsed().as_nanos());
            }
            totals[index].push(scan.elapsed().as_nanos());
            builds[index] += STATUS_BUILDS.get();
        }
    }
    REFERENCE.set(false);
    assert!(events.try_recv().is_err());
    assert_eq!(builds, [3003, 0]);
    let stats = |mut times: Vec<u128>| {
        times.sort_unstable();
        [times[500], times[950], times[990], times[1000]]
    };
    for (index, (steps, total)) in samples.into_iter().zip(totals).enumerate() {
        println!(
            "observer_scan reference={} n=1001 status_json={} sent=0 ns(median/p95/p99/max) total={:?} taps/controller/devices/activity/logs/persist={:?}",
            index == 0,
            builds[index],
            stats(total),
            steps.map(stats)
        );
    }
    gateway.shutdown_drain().unwrap();
}

#[test]
#[ignore = "完整日志对话框查询返回的 UTF-8 字节数"]
fn bench_log_query_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = GatewayOptions::new(dir.path(), dir.path());
    options.ocr = Some(Arc::new(vision_ops::ocr::MockOcrEngine::fixed("", 1.0)));
    let gateway = CoreGateway::new(options).unwrap();
    for id in 1..=10_000 {
        let source = if id % 2 == 0 { "hunt" } else { "app" };
        gateway.logs.publish(LogMessage::new(
            1_700_000_000_000 + id,
            LogLevel::Info,
            source,
            format!("运行记录 {id}"),
        ));
        if id == 1000 || id == 10_000 {
            let sizes: [usize; 3] = std::array::from_fn(|_| {
                let rows = gateway
                    .request("logs.query", json!({"limit": 10_000}))
                    .unwrap();
                assert_eq!(rows.as_array().unwrap().len(), id as usize);
                serde_json::to_vec(&rows).unwrap().len()
            });
            assert_eq!(sizes, [sizes[0]; 3]);
            println!("logs.query rows={id} n=3 bytes(median=max)={}", sizes[0]);
        }
    }
    gateway.shutdown_drain().unwrap();
}

#[test]
#[ignore = "Windows 空闲进程基准，串行运行"]
fn bench_gateway_observer_idle() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = GatewayOptions::new(dir.path(), dir.path());
    options.ocr = Some(Arc::new(vision_ops::ocr::MockOcrEngine::fixed("", 1.0)));
    let gateway = CoreGateway::new(options).unwrap();
    idle::measure("gateway-observer");
    gateway.shutdown_drain().unwrap();
}

/// 读取当前工作集字节数。峰值会包含装载模型期间已释放的临时缓冲区。
fn working_set() -> i64 {
    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(
            process: isize,
            counters: *mut ProcessMemoryCounters,
            bytes: u32,
        ) -> i32;
    }
    let bytes = size_of::<ProcessMemoryCounters>() as u32;
    let mut counters = ProcessMemoryCounters {
        cb: bytes,
        ..Default::default()
    };
    // 使用当前进程伪句柄，缓冲区布局和长度均为 Win32 PROCESS_MEMORY_COUNTERS。
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, bytes) };
    assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
    counters.working_set_size as i64
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Cost {
    micros: u64,
    working_set_bytes: i64,
}

const OUTPUT: &str = "BDSP_BENCH_STARTUP_SAMPLE";
static OCR_COST: OnceLock<Cost> = OnceLock::new();

/// 每个测量子进程只构造一次网关。在同次启动中计时，避免跨进程调度差异扭曲 OCR 占比。
pub(super) struct OcrProbe {
    before: i64,
    start: Instant,
}

impl OcrProbe {
    pub(super) fn start() -> Option<Self> {
        env::var_os(OUTPUT).map(|_| Self {
            before: working_set(),
            start: Instant::now(),
        })
    }
}

impl Drop for OcrProbe {
    fn drop(&mut self) {
        assert!(OCR_COST.set(cost(self.before, self.start)).is_ok());
    }
}

/// 在资源仍存活时记录耗时（微秒）和工作集增量（字节）。
fn cost(before: i64, start: Instant) -> Cost {
    Cost {
        micros: start.elapsed().as_micros() as u64,
        working_set_bytes: working_set() - before,
    }
}

fn sample_startup() -> [Cost; 2] {
    let dir = tempfile::tempdir().unwrap();
    let resources = env::var_os("BDSP_BENCH_RESOURCE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("APPDATA").unwrap()).join("org.xiaoyubook.auto-bdsp-rng")
        });
    // 只读现有资源，缺模型时显式报错，避免误测失败路径。
    let mut options = GatewayOptions::new(dir.path(), dir.path());
    options.resource_dir = Some(resources.clone());
    let before = working_set();
    let start = Instant::now();
    let gateway = CoreGateway::new(options).unwrap();
    let sample = cost(before, start);
    assert!(
        gateway.ocr.is_some(),
        "OCR 加载失败，检查 {}",
        resources.display()
    );
    gateway.shutdown_drain().unwrap();
    let ocr = *OCR_COST.get().expect("未采集到 load_ocr 耗时");
    assert!(ocr.micros <= sample.micros);
    [sample, ocr]
}

#[test]
#[ignore = "需要发行包 OCR 资源，每次取样启动独立进程"]
fn bench_gateway_startup() {
    if let Some(path) = env::var_os(OUTPUT) {
        fs::write(path, serde_json::to_vec(&sample_startup()).unwrap()).unwrap();
        return;
    }
    // ONNX Runtime 在进程内复用。每次重新启动测试进程，让 DLL 与模型都参与首次加载。
    let samples: [[Cost; 2]; 5] = std::array::from_fn(|_| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.json");
        let result = Command::new(env::current_exe().unwrap())
            .args(["--ignored", "--exact", thread::current().name().unwrap()])
            .env(OUTPUT, &path)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    });
    for (index, name) in ["CoreGateway::new", "load_ocr"].into_iter().enumerate() {
        let mut times = samples.map(|sample| sample[index].micros);
        let mut sizes = samples.map(|sample| sample[index].working_set_bytes);
        times.sort_unstable();
        sizes.sort_unstable();
        println!(
            "{name} n=5 time_ms(median/max)={:.3}/{:.3} working_set_delta_MiB(median/max)={:.2}/{:.2}",
            times[2] as f64 / 1000.0,
            times[4] as f64 / 1000.0,
            sizes[2] as f64 / 1_048_576.0,
            sizes[4] as f64 / 1_048_576.0,
        );
    }
}
