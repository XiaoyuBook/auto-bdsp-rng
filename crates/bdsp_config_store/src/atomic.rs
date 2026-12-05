use crate::StoreError;
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};
use tempfile::NamedTempFile;

pub(crate) fn write(path: &Path, bytes: &[u8], create: bool) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let mut temporary = NamedTempFile::with_suffix_in(".tmp", parent)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    if create {
        // 原子发布且禁止覆盖，避免 create 与其他写入者竞争时改写已有文件。
        temporary
            .persist_noclobber(path)
            .map_err(|error| error.error)?;
    } else {
        temporary.persist(path).map_err(|error| error.error)?;
    }
    Ok(())
}

pub(crate) fn write_json<T: Serialize>(
    path: &Path,
    value: &T,
    create: bool,
) -> Result<(), StoreError> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(write(path, &bytes, create)?)
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, StoreError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(
            bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes),
        )?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomically_replaces_in_unicode_directory_and_preserves_failed_create() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("用户 数据").join("配置 文件.json");
        write(&path, br#"{"version":1}"#, true).unwrap();
        write(&path, br#"{"version":2}"#, false).unwrap();
        assert_eq!(
            write(&path, b"new", true).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            read_json::<serde_json::Value>(&path).unwrap(),
            Some(serde_json::json!({"version": 2}))
        );
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }
}
