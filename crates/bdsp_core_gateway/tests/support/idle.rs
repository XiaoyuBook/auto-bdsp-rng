//! Windows 空闲基准。网关和宿主在各自的测试进程里串行运行。

use std::{
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

static WAITS: Mutex<u64> = Mutex::new(0);
static STARTED: Condvar = Condvar::new();

/// 第一次进入等待仅标记线程就绪。之后每次重新进入等待对应一次实际唤醒。
pub fn before_wait() {
    let mut waits = WAITS.lock().unwrap();
    *waits += 1;
    if *waits == 1 {
        STARTED.notify_one();
    }
}

/// 取当前进程内核态和用户态 CPU 时间之和，单位为 100 ns。
fn process_ticks() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetProcessTimes(
            process: isize,
            creation: *mut u64,
            exit: *mut u64,
            kernel: *mut u64,
            user: *mut u64,
        ) -> i32;
    }
    let (mut creation, mut exit, mut kernel, mut user) = (0, 0, 0, 0);
    // Windows 小端 FILETIME 由低、高两个 DWORD 组成。四个写入缓冲区独立且按 u64 对齐。
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
    kernel + user
}

/// 等线程真正进入等待后取三个连续空闲窗口。固定时长只界定采样范围。
pub fn measure(name: &str) {
    // 同一测试进程可能已构造过其他网关，等本轮观察线程进入一次完整的等待。
    let mut waits = WAITS.lock().unwrap();
    *waits = 0;
    let (waits, _) = STARTED
        .wait_timeout_while(waits, Duration::from_secs(10), |n| *n == 0)
        .unwrap();
    assert!(*waits > 0, "{name} 未进入等待");
    let mut previous = *waits;
    drop(waits);
    let mut wakes = [0; 3];
    let mut cpu_ms = [0.0; 3];
    let start = Instant::now();
    for (count, cpu) in wakes.iter_mut().zip(&mut cpu_ms) {
        let before = process_ticks();
        std::thread::sleep(Duration::from_secs(3));
        *cpu = (process_ticks() - before) as f64 / 10_000.0;
        let current = *WAITS.lock().unwrap();
        *count = current - previous;
        previous = current;
    }
    wakes.sort_unstable();
    cpu_ms.sort_by(f64::total_cmp);
    println!(
        "{name} n=3 × 3s elapsed={:.3}s wakes(total/median/max)={}/{}/{} process_cpu_ms(total/median/max)={:.3}/{:.3}/{:.3}",
        start.elapsed().as_secs_f64(),
        wakes.iter().sum::<u64>(),
        wakes[1],
        wakes[2],
        cpu_ms.iter().sum::<f64>(),
        cpu_ms[1],
        cpu_ms[2],
    );
}
