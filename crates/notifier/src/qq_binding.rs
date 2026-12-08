use std::{
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{NotificationError, QqTarget};

const CODE_LIFETIME: Duration = Duration::from_secs(60);

/// 一次绑定的阶段；只有连接中和等待验证码可取消。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QqBindingStatus {
    /// 正在鉴权或等待网关就绪。
    Connecting,
    /// 正在监听对应类型的消息。
    Waiting,
    /// 已取得接收方，待宿主持久化。
    Bound,
    /// 已取消，晚到消息无效。
    Cancelled,
    /// 握手、鉴权或监听失败。
    Failed,
}

/// 供界面轮询的绑定快照，只在等待时提供验证码，只在成功时提供接收方。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QqBindingSnapshot {
    /// 当前阶段。
    pub status: QqBindingStatus,
    /// 期望收到的私聊或群聊事件。
    pub kind: QqTarget,
    /// 当前有效的六位数字验证码。
    pub code: Option<String>,
    /// 当前验证码剩余秒数（向上取整），无有效码时为零。
    pub remaining_seconds: u64,
    /// 本次监听已生成的验证码个数，首个从 1 开始。
    pub generation: u64,
    /// 成功取得的官方 OpenID 或 OneBot 数字 ID（字符串形式）。
    pub openid: Option<String>,
    /// 失败时的脱敏错误。
    pub error: Option<NotificationError>,
}

/// 后台 QQ 绑定句柄。宿主持有当前句柄并按快照保存对应接收方；丢弃即取消。
pub struct QqBinding(Arc<Mutex<BindingState>>);

impl QqBinding {
    /// 获取当前状态。到期时刷新验证码，旧码不再有效。
    pub fn status(&self) -> QqBindingSnapshot {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let now = Instant::now();
        state.maintain(now);
        state.snapshot(now)
    }

    /// 取消仍在进行的绑定并返回快照。已匹配或失败的结果保留。
    pub fn cancel(&self) -> QqBindingSnapshot {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        // SPEC-16: 与消息处理共用状态锁，取消领先时不能再保存迟到的接收人。
        if state.active() {
            state.status = QqBindingStatus::Cancelled;
        }
        state.snapshot(Instant::now())
    }

    pub(crate) fn spawn(
        kind: QqTarget,
        listen: impl FnOnce(&Mutex<BindingState>) -> Result<(), NotificationError> + Send + 'static,
    ) -> Result<Self, NotificationError> {
        let state = Arc::new(Mutex::new(BindingState::new(kind)));
        let worker = state.clone();
        thread::Builder::new()
            .name("qq-binding".into())
            .spawn(move || {
                if let Err(error) = listen(&worker) {
                    worker
                        .lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .fail(error);
                }
            })
            .map_err(|_| NotificationError::new("qq_binding_worker", "无法启动 QQ 绑定监听。"))?;
        Ok(Self(state))
    }
}

impl Drop for QqBinding {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub(crate) struct BindingState {
    status: QqBindingStatus,
    pub(crate) kind: QqTarget,
    code: u32,
    expires_at: Option<Instant>,
    generation: u64,
    openid: Option<String>,
    error: Option<NotificationError>,
}

impl BindingState {
    fn new(kind: QqTarget) -> Self {
        Self {
            status: QqBindingStatus::Connecting,
            kind,
            code: 0,
            expires_at: None,
            generation: 0,
            openid: None,
            error: None,
        }
    }

    pub(crate) fn active(&self) -> bool {
        matches!(
            self.status,
            QqBindingStatus::Connecting | QqBindingStatus::Waiting
        )
    }

    pub(crate) fn ready(&mut self, now: Instant) {
        // SPEC-16: 监听就绪才显示验证码，连接耗时不扣减用户实际输入时间。
        if self.status == QqBindingStatus::Connecting {
            self.status = QqBindingStatus::Waiting;
            self.renew(now);
        }
    }

    pub(crate) fn maintain(&mut self, now: Instant) -> bool {
        // SPEC-16: 每满 60 秒换成不同的码，即使轮询落后也不能接受过期码。
        if self.status == QqBindingStatus::Waiting && self.expires_at.is_some_and(|at| now >= at) {
            self.renew(now);
        }
        self.active()
    }

    pub(crate) fn accept(&mut self, kind: QqTarget, content: &str, id: &str, now: Instant) {
        self.maintain(now);
        if self.status != QqBindingStatus::Waiting || self.kind != kind || id.trim().is_empty() {
            return;
        }
        let code = self.code.to_string();
        // SPEC-16: 完整的六位数字才可绑定，允许群消息的 @ 前缀和验证码周围文字。
        if content
            .split(|c: char| !c.is_numeric())
            .any(|digits| digits == code)
        {
            self.openid = Some(id.trim().to_owned());
            self.status = QqBindingStatus::Bound;
        }
    }

    fn renew(&mut self, now: Instant) {
        let random = match getrandom::u32() {
            Ok(value) => value,
            Err(_) => {
                self.fail(NotificationError::new(
                    "qq_binding_random",
                    "无法生成 QQ 绑定验证码。",
                ));
                return;
            }
        };
        const LOW: u32 = 100_000;
        const COUNT: u32 = 900_000;
        self.code = if self.code == 0 {
            LOW + random % COUNT
        } else {
            LOW + (self.code - LOW + 1 + random % (COUNT - 1)) % COUNT
        };
        self.expires_at = Some(now + CODE_LIFETIME);
        self.generation += 1;
    }

    fn fail(&mut self, error: NotificationError) {
        if self.active() {
            self.status = QqBindingStatus::Failed;
            self.error = Some(error);
        }
    }

    fn snapshot(&self, now: Instant) -> QqBindingSnapshot {
        let waiting = self.status == QqBindingStatus::Waiting;
        let remaining = self
            .expires_at
            .filter(|_| waiting)
            .map(|at| at.saturating_duration_since(now))
            .unwrap_or_default();
        QqBindingSnapshot {
            status: self.status,
            kind: self.kind,
            code: waiting.then(|| self.code.to_string()),
            remaining_seconds: remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0),
            generation: self.generation,
            openid: self.openid.clone(),
            error: self.error.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_current_whole_code_for_the_right_target_completes_binding() {
        let start = Instant::now();
        for (kind, other) in [
            (QqTarget::User, QqTarget::Group),
            (QqTarget::Group, QqTarget::User),
        ] {
            for elapsed in [
                Duration::ZERO,
                CODE_LIFETIME - Duration::from_millis(1),
                CODE_LIFETIME,
                CODE_LIFETIME + Duration::from_millis(1),
            ] {
                let mut state = BindingState::new(kind);
                state.accept(kind, "123456", "before-ready", start);
                assert_eq!(state.status, QqBindingStatus::Connecting);
                state.ready(start);
                let code = state.snapshot(start).code.unwrap();
                assert_eq!(code.len(), 6);
                assert!(code.bytes().all(|byte| byte.is_ascii_digit()));
                let now = start + elapsed;
                state.accept(kind, &code, "   ", now);
                state.accept(other, &code, "wrong-kind", now);
                let live = state.snapshot(now).code.unwrap();
                state.accept(kind, &format!("0{live}"), "digit-prefix", now);
                state.accept(kind, &format!("{live}0"), "digit-suffix", now);
                // 六位错误码也继续等待，过期边界上的旧码同样无效。
                let wrong = if live == "123456" { "654321" } else { "123456" };
                state.accept(kind, wrong, "wrong-code", now);
                if elapsed >= CODE_LIFETIME {
                    assert_ne!(code, live);
                    state.accept(kind, &code, "expired", now);
                }
                assert_eq!(state.status, QqBindingStatus::Waiting);
                state.accept(kind, &format!("<@bot> {live}"), "matched", now);
                state.accept(kind, &live, "too-late", now);
                state.fail(NotificationError::new("late", "迟到的网络断开"));
                let result = state.snapshot(now);
                assert_eq!(result.status, QqBindingStatus::Bound);
                assert_eq!(result.openid.as_deref(), Some("matched"));
                assert!(result.code.is_none());
            }
        }
    }

    #[test]
    fn cancel_and_match_have_one_winner() {
        for cancel_first in [false, true] {
            let now = Instant::now();
            let mut state = BindingState::new(QqTarget::User);
            state.ready(now);
            let code = state.snapshot(now).code.unwrap();
            let binding = QqBinding(Arc::new(Mutex::new(state)));
            if cancel_first {
                binding.cancel();
            }
            binding
                .0
                .lock()
                .unwrap()
                .accept(QqTarget::User, &code, "user", now);
            let result = binding.cancel();
            assert_eq!(
                result.status,
                if cancel_first {
                    QqBindingStatus::Cancelled
                } else {
                    QqBindingStatus::Bound
                }
            );
            assert_eq!(result.openid.as_deref(), (!cancel_first).then_some("user"));
        }
    }
}
