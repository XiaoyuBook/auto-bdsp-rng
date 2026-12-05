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
fn dpapi_rejects_tampered_and_truncated_ciphertext() {
    let encrypted = DpapiCipher.encrypt(b"notification-secret").unwrap();
    let mut tampered = encrypted.clone();
    *tampered.last_mut().unwrap() ^= 1;
    assert_eq!(
        DpapiCipher.decrypt(&tampered).unwrap_err().code,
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
