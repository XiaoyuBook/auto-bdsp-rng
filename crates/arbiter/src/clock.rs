use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

/// 共享的单调时钟。整数时间相对同一原点，同一刻度可重复返回；不同原点不可直接比较。
pub trait Clock: Send + Sync {
    /// 自原点起的毫秒数，超出 `u64` 时饱和。
    fn now_ms(&self) -> u64;

    /// 自原点起的微秒数，超出 `u64` 时饱和。已有毫秒实现默认按毫秒粒度换算。
    fn now_us(&self) -> u64 {
        self.now_ms().saturating_mul(1_000)
    }

    /// 当前单调时刻。基于虚拟时间的实现应重写本方法；旧实现默认使用真实单调时钟。
    fn now_instant(&self) -> Instant {
        Instant::now()
    }
}

/// 生产单调时钟。建立一次并跨线程共享；克隆沿用原点，重新创建则建立新原点。
#[derive(Clone, Debug)]
pub struct MonotonicClock {
    origin: Instant,
}

/// 生产单调时钟的名称，兼容既有 `MonotonicClock` 入口。
pub type SystemClock = MonotonicClock;

impl Default for MonotonicClock {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Clock for MonotonicClock {
    fn now_ms(&self) -> u64 {
        self.origin
            .elapsed()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    }

    fn now_us(&self) -> u64 {
        self.origin
            .elapsed()
            .as_micros()
            .try_into()
            .unwrap_or(u64::MAX)
    }
}

/// 由回放和测试显式推进的线程安全时钟。初始值为零，所有读取均保持时钟不变。
#[derive(Debug)]
pub struct VirtualClock {
    origin: Instant,
    elapsed: Mutex<Duration>,
}

impl Default for VirtualClock {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
            elapsed: Mutex::new(Duration::ZERO),
        }
    }
}

impl VirtualClock {
    /// 将时钟推进到 `target_ms` 毫秒。相同值返回 `true`，回拨或不可表示的值返回 `false`。
    pub fn advance_to(&self, target_ms: u64) -> bool {
        self.advance(|_| Some(Duration::from_millis(target_ms)))
    }

    /// 将时钟推进到 `target_us` 微秒。相同值返回 `true`，回拨或不可表示的值返回 `false`。
    pub fn advance_to_us(&self, target_us: u64) -> bool {
        self.advance(|_| Some(Duration::from_micros(target_us)))
    }

    /// 原子地推进 `delta` 时长。溢出或超过 `Instant` 范围时返回 `false`，保留原值。
    pub fn advance_by(&self, delta: Duration) -> bool {
        self.advance(|current| current.checked_add(delta))
    }

    fn advance(&self, update: impl FnOnce(Duration) -> Option<Duration>) -> bool {
        let mut current = self.elapsed.lock().unwrap();
        if let Some(next) = update(*current)
            && next >= *current
            && self.origin.checked_add(next).is_some()
        {
            *current = next;
            return true;
        }
        false
    }
}

impl Clock for VirtualClock {
    fn now_ms(&self) -> u64 {
        self.elapsed
            .lock()
            .unwrap()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    }

    fn now_us(&self) -> u64 {
        self.elapsed
            .lock()
            .unwrap()
            .as_micros()
            .try_into()
            .unwrap_or(u64::MAX)
    }

    fn now_instant(&self) -> Instant {
        self.origin + *self.elapsed.lock().unwrap()
    }
}
