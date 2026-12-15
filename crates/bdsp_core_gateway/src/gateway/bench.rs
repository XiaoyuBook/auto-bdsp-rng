//! 仅测量 Windows 进程内的网关启动和空闲成本，配置、脚本目录与玩家数据隔离。

use super::*;
use std::{env, process::Command, sync::OnceLock};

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
