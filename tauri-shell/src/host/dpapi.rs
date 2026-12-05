//! 当前 Windows 用户的凭据加密适配器。

use notifier::{NotificationError, SecretCipher};
use std::slice;
use windows::{
    Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    },
    core::PCWSTR,
};
use zeroize::Zeroize;

/// Windows DPAPI 当前用户作用域。同用户通常可跨进程恢复密文。
/// 加解密均禁止显示系统界面，Win32 失败及损坏密文以脱敏错误返回。
#[derive(Clone, Copy, Debug, Default)]
pub struct DpapiCipher;

impl SecretCipher for DpapiCipher {
    fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>, NotificationError> {
        let input = input_blob(plaintext)?;
        let mut output = OutputBlob::new(false);
        // SAFETY: 输入在调用期间保持有效，DPAPI 只读取输入。输出缓冲由系统分配，交给 OutputBlob 释放。
        unsafe {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output.blob,
            )
        }
        .map_err(|_| NotificationError::new("dpapi_protect", "无法加密当前用户的凭据。"))?;
        output.copy_bytes()
    }

    fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>, NotificationError> {
        let input = input_blob(ciphertext)?;
        let mut output = OutputBlob::new(true);
        // SAFETY: 输入在调用期间保持有效，DPAPI 只读取输入。无需申请描述，明文输出由 OutputBlob 清零和释放。
        unsafe {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output.blob,
            )
        }
        .map_err(|_| NotificationError::new("dpapi_unprotect", "无法解密当前用户的凭据。"))?;
        output.copy_bytes()
    }
}

fn input_blob(input: &[u8]) -> Result<CRYPT_INTEGER_BLOB, NotificationError> {
    let cb_data = u32::try_from(input.len())
        .map_err(|_| NotificationError::new("dpapi_input_length", "待处理的凭据数据过长。"))?;
    Ok(CRYPT_INTEGER_BLOB {
        cbData: cb_data,
        // Win32 复用同一个结构描述输入和输出，输入的 pbData 实际只读。
        pbData: input.as_ptr().cast_mut(),
    })
}

struct OutputBlob {
    blob: CRYPT_INTEGER_BLOB,
    clear_plaintext: bool,
}

impl OutputBlob {
    fn new(clear_plaintext: bool) -> Self {
        Self {
            blob: CRYPT_INTEGER_BLOB::default(),
            clear_plaintext,
        }
    }

    fn copy_bytes(&self) -> Result<Vec<u8>, NotificationError> {
        let len = self.blob.cbData as usize;
        if len == 0 {
            return Ok(Vec::new());
        }
        if self.blob.pbData.is_null() || len > isize::MAX as usize {
            return Err(NotificationError::new(
                "dpapi_output",
                "Windows 返回了无效的凭据缓冲区。",
            ));
        }
        // SAFETY: 成功的 DPAPI 调用为该指针分配了 cbData 字节，生命周期由 self 管理。
        Ok(unsafe { slice::from_raw_parts(self.blob.pbData, len) }.to_vec())
    }
}

impl Drop for OutputBlob {
    fn drop(&mut self) {
        if self.blob.pbData.is_null() {
            return;
        }
        let len = self.blob.cbData as usize;
        // SAFETY: 非空的输出指针由 DPAPI 使用 LocalAlloc 分配，此处唯一持有，请求释放前清除明文。
        unsafe {
            if self.clear_plaintext && len <= isize::MAX as usize {
                slice::from_raw_parts_mut(self.blob.pbData, len).zeroize();
            }
            let _ = LocalFree(Some(HLOCAL(self.blob.pbData.cast())));
        }
    }
}
