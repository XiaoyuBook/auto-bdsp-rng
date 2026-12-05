//! 当前 Windows 用户的凭据加密适配器。

use notifier::{NotificationError, SecretCipher};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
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
use zeroize::{Zeroize, Zeroizing};

// 版本头后依次保存 HMAC-SHA256 和 DPAPI 密文，密文中的前 32 字节明文是本记录的随机 HMAC 密钥。
// Windows 可忽略部分 DPAPI 头部和尾随数据，必须验证整个原始密文，才能拒绝这些篡改。
const FORMAT: &[u8] = b"BDSP-DPAPI\x01";
const KEY_LEN: usize = 32;
const TAG_LEN: usize = 32;

/// Windows DPAPI 当前用户作用域。同用户通常可跨进程恢复密文。
/// 加解密均禁止显示系统界面，Win32 失败及损坏密文以脱敏错误返回。
#[derive(Clone, Copy, Debug, Default)]
pub struct DpapiCipher;

impl SecretCipher for DpapiCipher {
    fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>, NotificationError> {
        let len = plaintext
            .len()
            .checked_add(KEY_LEN)
            .filter(|&len| u32::try_from(len).is_ok() && len <= isize::MAX as usize)
            .ok_or_else(input_length_error)?;
        let mut payload = Zeroizing::new(vec![0; len]);
        let (key, data) = payload.split_at_mut(KEY_LEN);
        SystemRandom::new()
            .fill(key)
            .map_err(|_| NotificationError::new("dpapi_random", "无法生成凭据完整性密钥。"))?;
        data.copy_from_slice(plaintext);

        let input = input_blob(&payload)?;
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: 输入在调用期间保持有效，DPAPI 只读取输入。成功结果交给 OutputBlob 释放。
        unsafe {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
        .map_err(|_| NotificationError::new("dpapi_protect", "无法加密当前用户的凭据。"))?;
        let output = OutputBlob {
            blob: output,
            clear_plaintext: false,
        };
        let ciphertext = output.bytes()?;
        let key = hmac::Key::new(hmac::HMAC_SHA256, &payload[..KEY_LEN]);
        let tag = hmac::sign(&key, ciphertext);
        let mut framed = Vec::with_capacity(FORMAT.len() + TAG_LEN + ciphertext.len());
        framed.extend_from_slice(FORMAT);
        framed.extend_from_slice(tag.as_ref());
        framed.extend_from_slice(ciphertext);
        Ok(framed)
    }

    fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>, NotificationError> {
        let (tag, ciphertext) = ciphertext
            .strip_prefix(FORMAT)
            .and_then(|body| body.split_at_checked(TAG_LEN))
            .filter(|(_, body)| !body.is_empty())
            .ok_or_else(decrypt_error)?;
        let input = input_blob(ciphertext)?;
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: 输入在调用期间保持有效，DPAPI 只读取输入。成功输出交给 OutputBlob 清零和释放。
        unsafe {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
        .map_err(|_| decrypt_error())?;
        let output = OutputBlob {
            blob: output,
            clear_plaintext: true,
        };
        let (key, plaintext) = output
            .bytes()?
            .split_at_checked(KEY_LEN)
            .ok_or_else(decrypt_error)?;
        let key = hmac::Key::new(hmac::HMAC_SHA256, key);
        hmac::verify(&key, ciphertext, tag).map_err(|_| decrypt_error())?;
        Ok(plaintext.to_vec())
    }
}

fn input_length_error() -> NotificationError {
    NotificationError::new("dpapi_input_length", "待处理的凭据数据过长。")
}

fn decrypt_error() -> NotificationError {
    NotificationError::new("dpapi_unprotect", "无法解密当前用户的凭据。")
}

fn input_blob(input: &[u8]) -> Result<CRYPT_INTEGER_BLOB, NotificationError> {
    let cb_data = u32::try_from(input.len()).map_err(|_| input_length_error())?;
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
    fn bytes(&self) -> Result<&[u8], NotificationError> {
        let len = self.blob.cbData as usize;
        if len == 0 {
            return Ok(&[]);
        }
        if self.blob.pbData.is_null() || len > isize::MAX as usize {
            return Err(NotificationError::new(
                "dpapi_output",
                "Windows 返回了无效的凭据缓冲区。",
            ));
        }
        // SAFETY: 成功的 DPAPI 调用为该指针分配了 cbData 字节，生命周期由 self 管理。
        Ok(unsafe { slice::from_raw_parts(self.blob.pbData, len) })
    }
}

impl Drop for OutputBlob {
    fn drop(&mut self) {
        if self.blob.pbData.is_null() {
            return;
        }
        let len = self.blob.cbData as usize;
        // SAFETY: 非空的成功输出由 DPAPI 使用 LocalAlloc 分配，此处唯一持有，释放前清除明文。
        unsafe {
            if self.clear_plaintext && len <= isize::MAX as usize {
                slice::from_raw_parts_mut(self.blob.pbData, len).zeroize();
            }
            let _ = LocalFree(Some(HLOCAL(self.blob.pbData.cast())));
        }
    }
}
