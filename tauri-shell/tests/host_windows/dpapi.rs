use notifier::SecretCipher;
use std::fs;
use tauri_shell::host::dpapi::DpapiCipher;

#[test]
fn dpapi_round_trip_persists_ciphertext_in_unicode_path() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("中文 临时目录");
    let path = directory.join("通知 凭据.bin");
    fs::create_dir(&directory).unwrap();

    let plaintext = "凭据 test\0🔐".as_bytes();
    let encrypted = DpapiCipher.encrypt(plaintext).unwrap();
    assert_ne!(encrypted, plaintext);
    fs::write(&path, encrypted).unwrap();

    let encrypted = fs::read(&path).unwrap();
    assert_eq!(DpapiCipher.decrypt(&encrypted).unwrap(), plaintext);
}

#[test]
fn dpapi_rejects_tampered_extended_and_truncated_ciphertext() {
    let encrypted = DpapiCipher.encrypt(b"notification-secret").unwrap();
    // 逐字节翻转覆盖封装头、标签和 Windows 自身忽略的 DPAPI 头字段。
    for offset in 0..encrypted.len() {
        let mut tampered = encrypted.clone();
        tampered[offset] ^= 1;
        assert_eq!(
            DpapiCipher.decrypt(&tampered).unwrap_err().code,
            "dpapi_unprotect",
            "改动偏移 {offset} 后仍应拒绝解密",
        );
    }
    let mut extended = encrypted.clone();
    extended.push(0);
    assert_eq!(
        DpapiCipher.decrypt(&extended).unwrap_err().code,
        "dpapi_unprotect"
    );
    assert_eq!(
        DpapiCipher
            .decrypt(&encrypted[..encrypted.len() / 2])
            .unwrap_err()
            .code,
        "dpapi_unprotect"
    );
}

#[test]
fn dpapi_round_trips_empty_payload() {
    let encrypted = DpapiCipher.encrypt(&[]).unwrap();
    assert!(DpapiCipher.decrypt(&encrypted).unwrap().is_empty());
}
