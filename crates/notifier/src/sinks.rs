use std::{collections::HashMap, sync::Mutex};

use zeroize::Zeroizing;

use crate::{NotificationError, SecretCipher, TerminalEvent, ToastSink};

/// 丢弃本地通知的无头实现。`show` 总是返回 `Ok(())`。
#[derive(Debug, Default)]
pub struct NoopToastSink;

impl ToastSink for NoopToastSink {
    fn show(&self, _event: &TerminalEvent) -> Result<(), NotificationError> {
        Ok(())
    }
}

/// 无头测试用的本地通知接收端。按接收顺序保留工作线程传入的事件。
#[derive(Debug, Default)]
pub struct MemoryToastSink(Mutex<Vec<TerminalEvent>>);

impl MemoryToastSink {
    /// 复制截至当前已接收的全部事件。并发投递在下一次调用中可见。
    pub fn events(&self) -> Vec<TerminalEvent> {
        self.0.lock().unwrap_or_else(|err| err.into_inner()).clone()
    }
}

impl ToastSink for MemoryToastSink {
    fn show(&self, event: &TerminalEvent) -> Result<(), NotificationError> {
        self.0
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .push(event.clone());
        Ok(())
    }
}

/// 无头测试用的进程内凭据桩。保护操作返回进程内句柄，仅当前实例可恢复。
/// 明文只保存在内存。生产中保存凭据时请注入宿主提供的加密实现。
#[derive(Default)]
pub struct MemorySecretCipher(Mutex<MemorySecrets>);

#[derive(Default)]
struct MemorySecrets {
    entries: HashMap<[u8; 16], Zeroizing<Vec<u8>>>,
}

impl SecretCipher for MemorySecretCipher {
    fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>, NotificationError> {
        let mut storage = self.0.lock().unwrap_or_else(|err| err.into_inner());
        // 获得独立于实例和进程的随机句柄，避免不同实例意外恢复到另一个同序号条目。
        let mut handle = [0; 16];
        loop {
            getrandom::fill(&mut handle).map_err(|_| {
                NotificationError::new("memory_secret_random", "无法生成内存凭据句柄。")
            })?;
            if let std::collections::hash_map::Entry::Vacant(slot) = storage.entries.entry(handle) {
                slot.insert(Zeroizing::new(plaintext.to_vec()));
                return Ok(handle.to_vec());
            }
        }
    }

    fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>, NotificationError> {
        let storage = self.0.lock().unwrap_or_else(|err| err.into_inner());
        let handle = <&[u8; 16]>::try_from(ciphertext).ok();
        handle
            .and_then(|handle| storage.entries.get(handle))
            .map(|secret| secret.to_vec())
            .ok_or_else(|| {
                NotificationError::new("memory_secret_unknown", "内存凭据句柄无效或已过期。")
            })
    }
}
