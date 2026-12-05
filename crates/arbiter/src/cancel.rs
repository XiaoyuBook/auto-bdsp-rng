use std::{
    future::{Future, poll_fn},
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    task::{Poll, Waker},
    time::Instant,
};

/// 一个任务的协作取消信号。克隆共享状态，子令牌继承父取消但可单独取消。
/// 阻塞 I/O 由调用方按预算收尾；提交不可逆输出前也应核对当前租约与取消状态。
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<CancelState>);

#[derive(Debug, Default)]
struct CancelState {
    parent: Option<Arc<CancelState>>,
    cancelled: AtomicBool,
    listeners: Mutex<Listeners>,
    changed: Condvar,
}

type Waiter = Mutex<Option<Waker>>;

#[derive(Debug, Default)]
struct Listeners {
    children: Vec<Weak<CancelState>>,
    waiters: Vec<Weak<Waiter>>,
}

impl CancelToken {
    /// 首次取消本令牌及其子树并返回 `true`。重复取消返回 `false`，状态不可复位。
    pub fn cancel(&self) -> bool {
        let (changed, wakers) = self.signal();
        wake_all(wakers);
        changed
    }

    fn signal(&self) -> (bool, Vec<Waker>) {
        let mut pending = vec![self.0.clone()];
        let mut wakers = Vec::new();
        let mut changed = false;
        while let Some(state) = pending.pop() {
            let listeners = {
                let mut listeners = state.listeners.lock().unwrap();
                if state.cancelled.swap(true, Ordering::AcqRel) {
                    continue;
                }
                std::mem::take(&mut *listeners)
            };
            changed = true;
            state.changed.notify_all();
            pending.extend(listeners.children.iter().filter_map(Weak::upgrade));
            for waiter in listeners.waiters.iter().filter_map(Weak::upgrade) {
                wakers.extend(waiter.lock().unwrap().take());
            }
        }
        (changed, wakers)
    }

    pub(crate) fn cancel_group(tokens: impl IntoIterator<Item = Self>) {
        let wakers: Vec<_> = tokens
            .into_iter()
            .flat_map(|token| token.signal().1)
            .collect();
        if wakers.is_empty() {
            return;
        }
        // 先同步标记和通知阻塞等待者。异步执行器可在唤醒时重入停机 API，
        // 因此把这些回调移出收尾线程，避免执行器占用停机预算或等待同一排空结果。
        let wakers = Arc::new(Mutex::new(Some(wakers)));
        let worker_wakers = wakers.clone();
        if std::thread::Builder::new()
            .name("arbiter-cancel".into())
            .spawn(move || {
                let pending = worker_wakers.lock().unwrap().take().unwrap();
                wake_all(pending);
            })
            .is_err()
        {
            let pending = wakers.lock().unwrap().take().unwrap();
            wake_all(pending);
        }
    }

    /// 无锁查询本令牌的取消状态；`true` 对此令牌永久有效。
    pub fn is_cancelled(&self) -> bool {
        let mut current = Some(self.0.as_ref());
        while let Some(state) = current {
            if state.cancelled.load(Ordering::Acquire) {
                return true;
            }
            current = state.parent.as_deref();
        }
        false
    }

    /// 派生子令牌。父取消后创建的子令牌立即为已取消，子取消不会改变父令牌。
    pub fn child_token(&self) -> Self {
        let mut listeners = self.0.listeners.lock().unwrap();
        // 子令牌保活父链，防止中间令牌销毁后根取消无法通知仍存活的后代。
        let child = Self(Arc::new(CancelState {
            parent: Some(self.0.clone()),
            ..CancelState::default()
        }));
        if !self.is_cancelled() {
            listeners.children.retain(|entry| entry.strong_count() != 0);
            listeners.children.push(Arc::downgrade(&child.0));
        } else {
            child.0.cancelled.store(true, Ordering::Release);
        }
        child
    }

    /// 异步等待取消。支持多个等待者和任何 Rust 执行器；已取消时立即完成。
    pub fn cancelled(&self) -> impl Future<Output = ()> + Send + '_ {
        let waiter = Arc::new(Mutex::<Option<Waker>>::new(None));
        let mut registered = false;
        poll_fn(move |context| {
            let next_waker = context.waker().clone();
            let mut listeners = self.0.listeners.lock().unwrap();
            if self.is_cancelled() {
                return Poll::Ready(());
            }
            if !registered {
                listeners.waiters.retain(|entry| entry.strong_count() != 0);
                listeners.waiters.push(Arc::downgrade(&waiter));
                registered = true;
            }
            // 与取消共享注册锁，覆盖首次轮询与 signal 交错的竞态。
            let old_waker = waiter.lock().unwrap().replace(next_waker);
            drop(listeners);
            drop(old_waker);
            Poll::Pending
        })
    }

    /// 阻塞当前线程，直到取消生效。异步任务应使用 [`Self::cancelled`]。
    pub fn wait_cancelled(&self) {
        drop(
            self.0
                .changed
                .wait_while(self.0.listeners.lock().unwrap(), |_| !self.is_cancelled())
                .unwrap(),
        );
    }

    /// 阻塞至取消或真实单调时钟的 `deadline`；未观察到取消时返回 `false`。
    pub fn wait_cancelled_until(&self, deadline: Instant) -> bool {
        let mut listeners = self.0.listeners.lock().unwrap();
        while !self.is_cancelled() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            listeners = self.0.changed.wait_timeout(listeners, remaining).unwrap().0;
        }
        true
    }
}

fn wake_all(wakers: Vec<Waker>) {
    for waker in wakers {
        // 某个执行器异常退出时，继续通知其他等待者。
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| waker.wake()));
    }
}

/// 创建并持有一组任务信号的取消源；令牌和源的克隆共享同一取消状态。
#[derive(Clone, Debug, Default)]
pub struct CancelSource(CancelToken);

impl CancelSource {
    /// 创建尚未取消的根取消源。
    pub fn new() -> Self {
        Self::default()
    }

    /// 取得关联令牌，可将其克隆给同步或异步消费者。
    pub fn token(&self) -> CancelToken {
        self.0.clone()
    }

    /// 首次广播返回 `true`，重复广播返回 `false`。
    pub fn cancel(&self) -> bool {
        self.0.cancel()
    }
}
