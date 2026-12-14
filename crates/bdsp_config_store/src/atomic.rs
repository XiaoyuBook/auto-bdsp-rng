use crate::StoreError;
use serde::{
    Serialize,
    de::{DeserializeOwned, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor},
};
use std::{
    collections::BTreeSet,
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

// SPEC-9C：Value 和映射会只保留同名字段的最后一个值。读项目文件时先按原始字节
// 核对每层对象的字段名，防止改一项设置就丢掉另一份档案或整桶校准样本。
// 只保留正在解析的各层对象的键，不另建一份大型样本树。Project_Xs 等外部格式仍走 read_json。
#[derive(Clone, Copy)]
pub(crate) enum Keys {
    Hunt,
    Scripts,
    Tid,
    Ocr,
    Regions,
    All,
}

impl<'de> DeserializeSeed<'de> for Keys {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Keys {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("字段名唯一的 JSON 配置")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut seen = BTreeSet::new();
        // SPEC-20/24：旧录像槽与训练家证识别字段已退役。仅在所属位置跳过，
        // 同名扩展字段或仍在使用的脚本和坐标不能借此绕过检查。
        while let Some(key) = map.next_key::<String>()? {
            let nested = match (self, key.as_str()) {
                (Self::Hunt, "scripts") => Self::Scripts,
                (Self::Ocr, "regions") => Self::Regions,
                (Self::Scripts, "record")
                | (Self::Regions, "displayTid")
                | (Self::Tid, "ocrEnabled" | "displayTid") => {
                    map.next_value::<IgnoredAny>()?;
                    continue;
                }
                _ => Self::All,
            };
            if !seen.insert(key) {
                return Err(serde::de::Error::custom("配置对象含重复字段"));
            }
            map.next_value_seed(nested)?;
        }
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element_seed(Self::All)?.is_some() {}
        Ok(())
    }

    // SPEC-9C：此处只判断重名，各字段的类型、范围与旧版别名仍由原解码器校验。
    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, StoreError> {
    read_with_keys(path, None)
}

/// SPEC-9C：对同一次读取的字节检查重复字段再解码。文件不存在返回 None，坏文件返回错误且不写盘。
pub(crate) fn read_with_keys<T: DeserializeOwned>(
    path: &Path,
    keys: Option<Keys>,
) -> Result<Option<T>, StoreError> {
    match fs::read(path) {
        Ok(bytes) => {
            let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
            if let Some(keys) = keys {
                keys.deserialize(&mut serde_json::Deserializer::from_slice(bytes))?;
            }
            Ok(Some(serde_json::from_slice(bytes)?))
        }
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
