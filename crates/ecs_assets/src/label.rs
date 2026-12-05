use std::{fs, io, path::Path};

use serde::{Deserialize, Serialize};

use crate::{TextDocument, atomic_write_bytes};

/// 搜图或 OCR 区域。坐标以画面左上角为原点，单位均为像素。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LabelRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// EasyCon `.IL` 标签结构。方法 107 时 `image_base64` 表示待识别原文，
/// 其他方法中表示模板图像。未知 JSON 扩展字段随文档往返。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImageLabel {
    #[serde(default)]
    pub name: String,
    #[serde(rename = "searchMethod")]
    pub search_method: i32,
    #[serde(default, rename = "ImgBase64")]
    pub image_base64: String,
    #[serde(rename = "RangeX")]
    pub range_x: i32,
    #[serde(rename = "RangeY")]
    pub range_y: i32,
    #[serde(rename = "RangeWidth")]
    pub range_width: i32,
    #[serde(rename = "RangeHeight")]
    pub range_height: i32,
    #[serde(rename = "TargetX")]
    pub target_x: i32,
    #[serde(rename = "TargetY")]
    pub target_y: i32,
    #[serde(rename = "TargetWidth")]
    pub target_width: i32,
    #[serde(rename = "TargetHeight")]
    pub target_height: i32,
    /// 原工具附带的选项及未经本库解释的字段。
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

impl ImageLabel {
    /// 解析 `.IL` 的 JSON 对象（可带 BOM）。数据或字段无效时返回 `InvalidData`。
    /// 解析只验证结构，图片内容和区域是否适配实际画面由求值器验证。
    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        let text = TextDocument::decode(bytes)?;
        let label: Self =
            serde_json::from_str(text.text()).map_err(|err| invalid(err.to_string()))?;
        label.validate()?;
        Ok(label)
    }

    /// 读取磁盘中的标签。若文件未保存名称，采用文件名去掉扩展名作为名称。
    pub fn read(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let mut label = Self::decode(&fs::read(path)?)
            .map_err(|error| invalid(format!("{}: {error}", path.display())))?;
        if label.name.is_empty() {
            label.name = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default()
                .to_owned();
        }
        Ok(label)
    }

    /// 序列化为 EasyCon 可读的 UTF-8 JSON。字段无效时不生成输出。
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        self.validate()?;
        serde_json::to_vec(self).map_err(|err| invalid(err.to_string()))
    }

    /// 将当前标签原子写入指定路径。字段无效或写盘失败保留原目标。
    pub fn write(&self, path: impl AsRef<Path>) -> io::Result<()> {
        atomic_write_bytes(path, &self.encode()?)
    }

    /// 搜索区域，单位为画面像素。
    pub fn range_rect(&self) -> LabelRect {
        LabelRect {
            x: self.range_x,
            y: self.range_y,
            width: self.range_width,
            height: self.range_height,
        }
    }

    /// 目标模板或 OCR 裁切区域，单位为画面像素。
    pub fn target_rect(&self) -> LabelRect {
        LabelRect {
            x: self.target_x,
            y: self.target_y,
            width: self.target_width,
            height: self.target_height,
        }
    }

    fn validate(&self) -> io::Result<()> {
        if !matches!(self.search_method, 0..=9 | 11..=14 | 107) {
            return Err(invalid(format!("未知的 .IL 方法 {}", self.search_method)));
        }
        if self.search_method != 107 && self.image_base64.is_empty() {
            return Err(invalid(".IL 缺少模板图片"));
        }
        Ok(())
    }
}
