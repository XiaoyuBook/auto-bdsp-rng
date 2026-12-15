use super::OcrRegion;
use crate::delay_store::{DelayStrategy, MultiCandidatePolicy};
use serde::{Deserialize, de::Error as _};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

// SPEC-9C/22：Serde 的结构体可按字段顺序接收数组，包括 ["infinite"]。配置契约按名称
// 读写，flatten 只允许对象。磁盘文件在解码前检查各层重名，避免先转 Value 合并字段。
#[derive(Deserialize)]
pub(super) struct JsonObject<T> {
    #[serde(flatten)]
    pub(super) value: T,
}

pub(super) fn named_object<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    JsonObject::deserialize(deserializer).map(|object| object.value)
}

// SPEC-9C：选项只读字符串，避免把 {"script":null} 当作从脚本开始。仍由原枚举解析旧别名。
pub(super) fn enum_name<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    let name = String::deserialize(deserializer)?;
    T::deserialize(serde::de::IntoDeserializer::into_deserializer(name))
}

// SPEC-24: 废弃的训练家证框连旧值也不校验，避免阻塞其他 OCR 框加载。
pub(super) fn deserialize_regions<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, OcrRegion>, D::Error> {
    let mut regions = Map::<String, Value>::deserialize(deserializer)?;
    regions.remove("displayTid");
    // SPEC-24/9C：先移除已退役的字段，再校验其余框，避免错误的坐标数组在下一次编辑时被写回。
    if regions.values().any(|region| !region.is_object()) {
        return Err(D::Error::custom("OCR 区域必须为对象"));
    }
    serde_json::from_value(Value::Object(regions)).map_err(D::Error::custom)
}

// SPEC-9C：省略或 null 保留缺省多候选策略，显式选择按字符串枚举读取。
pub(super) fn optional_policy<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<MultiCandidatePolicy>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .map(|name| {
            MultiCandidatePolicy::deserialize(serde::de::IntoDeserializer::into_deserializer(name))
        })
        .transpose()
}

pub(super) mod frontend_strategy {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub(in crate::configs) fn serialize<S: Serializer>(
        strategy: &DelayStrategy,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let name = match strategy {
            DelayStrategy::Fixed => "fixed",
            DelayStrategy::Last => "last",
            DelayStrategy::Mode => "mode",
            DelayStrategy::Median => "median",
            DelayStrategy::Mean => "rolling",
            DelayStrategy::Ema => "ema",
            DelayStrategy::TrimmedMean => "trimmed",
            DelayStrategy::DenseInterval => "dense",
        };
        serializer.serialize_str(name)
    }

    pub(in crate::configs) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<DelayStrategy, D::Error> {
        enum_name(deserializer)
    }
}

pub(super) fn tid_targets<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<u32>, D::Error> {
    Vec::<Value>::deserialize(deserializer)?
        .into_iter()
        .map(|value| {
            if let Some(number) = value.as_u64().and_then(|number| u32::try_from(number).ok()) {
                return Ok(number);
            }
            if let Some(text) = value.as_str().map(str::trim)
                && (1..=6).contains(&text.len())
                && text.bytes().all(|b| b.is_ascii_digit())
            {
                return text.parse().map_err(D::Error::custom);
            }
            Err(D::Error::custom(
                "Display TID 必须为整数或由 1–6 位数字组成。",
            ))
        })
        .collect()
}
