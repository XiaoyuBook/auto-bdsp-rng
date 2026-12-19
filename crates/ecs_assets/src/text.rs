use std::{fs, io, path::Path};

use encoding_rs::{GB18030, UTF_16BE, UTF_16LE};

use crate::atomic_write_bytes;

/// 脚本原始字符编码。两种 UTF-16 的字节序标记单独记录。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextEncoding {
    Utf8,
    Utf8Bom,
    Gb18030,
    Utf16Le { bom: bool },
    Utf16Be { bom: bool },
}

/// 插入新行时采用的行尾。原文中混合的行尾仍按每一行原样保留。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LineEnding {
    Lf,
    CrLf,
}

/// 已解码的脚本文档。保留原行尾和原始字节，无修改保存时逐字节往返。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextDocument {
    text: String,
    encoding: TextEncoding,
    line_ending: LineEnding,
    original: Option<(String, Vec<u8>)>,
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

impl TextDocument {
    /// 从 UTF-8 字符串创建文档。字符串中的换行符保持原样。
    pub fn new(text: impl Into<String>) -> Self {
        Self::with_encoding(text.into(), TextEncoding::Utf8)
    }

    fn with_encoding(text: String, encoding: TextEncoding) -> Self {
        let ending = text.find('\n').is_some_and(|i| text[..i].ends_with('\r'));
        Self {
            text,
            encoding,
            line_ending: if ending {
                LineEnding::CrLf
            } else {
                LineEnding::Lf
            },
            original: None,
        }
    }

    /// 先识别 BOM，再检查无 BOM UTF-16 的交错零字节，然后尝试 UTF-8 与 GB18030。
    /// 无 BOM 且没有字节序线索的 UTF-16 与其他编码可重叠，此时按 UTF-8 / GB18030 处理。
    /// 拒绝无效字节序列，避免回写时用替代字符损坏文件。
    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        let (encoding, payload) = if let Some(rest) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
            (TextEncoding::Utf8Bom, rest)
        } else if let Some(rest) = bytes.strip_prefix(&[0xff, 0xfe]) {
            (TextEncoding::Utf16Le { bom: true }, rest)
        } else if let Some(rest) = bytes.strip_prefix(&[0xfe, 0xff]) {
            (TextEncoding::Utf16Be { bom: true }, rest)
        } else {
            let (even, odd) = bytes.chunks_exact(2).fold((0, 0), |(a, b), c| {
                (a + usize::from(c[0] == 0), b + usize::from(c[1] == 0))
            });
            let encoding =
                if bytes.len().is_multiple_of(2) && odd >= 2 && odd > even.saturating_mul(3) {
                    TextEncoding::Utf16Le { bom: false }
                } else if bytes.len().is_multiple_of(2) && even >= 2 && even > odd.saturating_mul(3)
                {
                    TextEncoding::Utf16Be { bom: false }
                } else if str::from_utf8(bytes).is_ok() {
                    TextEncoding::Utf8
                } else {
                    TextEncoding::Gb18030
                };
            (encoding, bytes)
        };
        let text = match encoding {
            TextEncoding::Utf8 | TextEncoding::Utf8Bom => str::from_utf8(payload)
                .map_err(|_| invalid("无效的 UTF-8 脚本"))?
                .to_owned(),
            other => {
                let codec = match other {
                    TextEncoding::Utf16Le { .. } => UTF_16LE,
                    TextEncoding::Utf16Be { .. } => UTF_16BE,
                    _ => GB18030,
                };
                codec
                    .decode_without_bom_handling_and_without_replacement(payload)
                    .ok_or_else(|| invalid("脚本编码无效"))?
                    .into_owned()
            }
        };
        let mut document = Self::with_encoding(text.clone(), encoding);
        document.original = Some((text, bytes.to_vec()));
        Ok(document)
    }

    /// 读取文件并检测编码。文件访问或解码失败时返回 I/O 错误。
    pub fn read(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::decode(&fs::read(path)?)
    }

    /// 返回未经换行转换的正文，不含 BOM。
    pub fn text(&self) -> &str {
        &self.text
    }

    /// 返回载入时检测到的编码。
    pub fn encoding(&self) -> TextEncoding {
        self.encoding
    }

    /// 返回第一个换行符的风格。单行文档默认使用 LF。
    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    /// 整体替换正文，并把编辑器提交的换行转换为原文的首行风格。
    pub fn replace_text(&mut self, text: &str) {
        if text == self.text {
            return;
        }
        let lf = text.replace("\r\n", "\n");
        self.text = match self.line_ending {
            LineEnding::Lf => lf,
            LineEnding::CrLf => lf.replace('\n', "\r\n"),
        };
    }

    /// 按载入时的编码和 BOM 规则生成字节。编码失败时报告错误，禁止静默替换。
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        if let Some((original, bytes)) = &self.original
            && original == &self.text
        {
            return Ok(bytes.clone());
        }
        let mut result = Vec::new();
        match self.encoding {
            TextEncoding::Utf8 | TextEncoding::Utf8Bom => {
                if self.encoding == TextEncoding::Utf8Bom {
                    result.extend([0xef, 0xbb, 0xbf]);
                }
                result.extend(self.text.as_bytes());
            }
            TextEncoding::Gb18030 => {
                let (bytes, _, errors) = GB18030.encode(&self.text);
                if errors {
                    return Err(invalid("文本不能用 GB18030 无损表示"));
                }
                result.extend(bytes.as_ref());
            }
            TextEncoding::Utf16Le { bom } | TextEncoding::Utf16Be { bom } => {
                let le = matches!(self.encoding, TextEncoding::Utf16Le { .. });
                for word in bom
                    .then_some(0xfeff)
                    .into_iter()
                    .chain(self.text.encode_utf16())
                {
                    result.extend(if le {
                        word.to_le_bytes()
                    } else {
                        word.to_be_bytes()
                    });
                }
            }
        }
        Ok(result)
    }

    /// 按原编码原子保存。只在写完并同步后替换目标。
    pub fn write(&self, path: impl AsRef<Path>) -> io::Result<()> {
        atomic_write_bytes(path, &self.encode()?)
    }

    /// 读取顶部 `_参数 = 值` 区域。值为原始表达式，名称含 `_`，行号从 1 开始。
    pub fn parameters(&self) -> Vec<ScriptParameter> {
        self.parameter_spans()
            .into_iter()
            .map(|(parameter, _)| parameter)
            .collect()
    }

    /// 只替换顶部已存在参数的值，保留注释、缩进、空格及每行换行。
    /// 参数不存在、重复定义、值为空、含换行或未引用的 `#` 时返回错误，文档保持原样。
    pub fn set_parameter(&mut self, name: &str, value: &str) -> io::Result<()> {
        if value.trim().is_empty() || value.contains(['\r', '\n']) || strip_comment(value) != value
        {
            return Err(invalid("参数值必须是单行表达式"));
        }
        let mut matches = self
            .parameter_spans()
            .into_iter()
            .filter(|(parameter, _)| parameter.name == name);
        let (_, range) = matches.next().ok_or_else(|| invalid("顶部参数不存在"))?;
        if matches.next().is_some() {
            return Err(invalid("顶部参数重复定义"));
        }
        self.text.replace_range(range, value.trim());
        Ok(())
    }

    fn parameter_spans(&self) -> Vec<(ScriptParameter, std::ops::Range<usize>)> {
        let mut result = Vec::new();
        let mut offset = 0;
        for (i, line) in self.text.split_inclusive('\n').enumerate() {
            let code = strip_comment(line);
            if !code.trim().is_empty() {
                let Some((key, raw)) = code.split_once('=') else {
                    break;
                };
                let key = key.trim();
                let value = raw.trim();
                if !key.strip_prefix('_').is_some_and(|name| {
                    !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
                }) || value.is_empty()
                    || value.starts_with('=')
                {
                    break;
                }
                let start = offset + code.len() - raw.len() + raw.len() - raw.trim_start().len();
                result.push((
                    ScriptParameter {
                        name: key.into(),
                        value: value.into(),
                        line: (i + 1) as u32,
                    },
                    start..start + value.len(),
                ));
            }
            offset += line.len();
        }
        result
    }
}

/// 可在脚本仓库中直接编辑的顶部参数。`line` 从 1 开始。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScriptParameter {
    pub name: String,
    pub value: String,
    pub line: u32,
}

/// 去除字符串字面量之外的 `#` 注释。保留原有前导与尾随空白。
/// 行内没有配对的引号按普通字符处理，其后的 `#` 仍是注释（如 `PRINT 还差 & " 帧 # 说明`）。
pub fn strip_comment(line: &str) -> &str {
    let mut quote = None;
    let mut escape = false;
    let mut unclosed = [false; 2];
    for (offset, ch) in line.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        match quote {
            Some(q) if q == ch => quote = None,
            Some(_) if ch == '\\' => escape = true,
            Some(_) => {}
            None if matches!(ch, '\'' | '"') => {
                let slot = usize::from(ch == '"');
                if !unclosed[slot] && closes(&line[offset + 1..], ch) {
                    quote = Some(ch);
                } else {
                    unclosed[slot] = true;
                }
            }
            None if ch == '#' => return &line[..offset],
            None => {}
        }
    }
    line
}

/// `rest` 中是否有未被反斜杠转义的 `quote`，即左侧引号能否配对。
pub fn closes(rest: &str, quote: char) -> bool {
    let mut escape = false;
    for ch in rest.chars() {
        if escape {
            escape = false;
        } else if ch == '\\' {
            escape = true;
        } else if ch == quote {
            return true;
        }
    }
    false
}
