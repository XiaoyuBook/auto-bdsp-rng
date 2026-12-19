use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use crate::{ImageLabel, TextDocument, strip_comment};

/// 将字节写入同目录临时文件、同步数据，再原子替换目标。
/// 目标父目录必须存在。Windows 分享冲突会短暂重试，最终失败保留原目标。
/// 保证读者看到完整文件，掉电后目录项是否持久化依操作系统与文件系统而定。
pub fn atomic_write_bytes(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    let path = path.as_ref();
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::Builder::new()
        .prefix(".script-")
        .tempfile_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    for attempt in 0..=3 {
        match temp.persist(path) {
            Ok(_) => return Ok(()),
            Err(error)
                if cfg!(windows)
                    && attempt < 3
                    && matches!(error.error.raw_os_error(), Some(5 | 32)) =>
            {
                temp = error.file;
                std::thread::sleep(std::time::Duration::from_millis(5 << attempt));
            }
            Err(error) => return Err(error.error),
        }
    }
    unreachable!()
}

/// 以无 BOM 的 UTF-8 原子替换目标，原样写入换行。保留原编码请用 `TextDocument::write`。
pub fn atomic_write_text(path: impl AsRef<Path>, text: &str) -> io::Result<()> {
    atomic_write_bytes(path, text.as_bytes())
}

fn denied(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message.into())
}

/// 将跨平台相对路径标准化成 `/` 分隔形式。拦截绝对路径、遍历、Windows 设备名、
/// 数据流、尾空格和尾点。路径不存在也可校验。链接在仓库访问时检查。
pub fn validate_asset_path(name: &str) -> io::Result<String> {
    let parts = name.split(['/', '\\']);
    for part in parts {
        let stem = part
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_ascii_uppercase();
        let device = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|n| {
                matches!(
                    n,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            });
        if part.is_empty()
            || part.ends_with(['.', ' '])
            || device
            || part
                .chars()
                .any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
        {
            return Err(denied(format!("无效的相对资产路径 {name:?}")));
        }
    }
    Ok(name.replace('\\', "/"))
}

/// 元数据（须由 `symlink_metadata` 取得）是否为符号链接或 Windows 重解析点（目录联接点等）。
/// 资产与脚本包都拒绝这类路径，避免跳出根目录读入未校验的文件。
pub fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // 目录联接点等重解析点也可能跳出根目录。
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

fn checked(root: &Path, name: &str, create_parents: bool) -> io::Result<PathBuf> {
    if create_parents {
        fs::create_dir_all(root)?;
    }
    let mut path = root.to_path_buf();
    let mut parts = name.split('/').peekable();
    let root_meta = fs::symlink_metadata(root);
    if let Ok(meta) = &root_meta
        && (!meta.is_dir() || is_link(meta))
    {
        return Err(denied(format!("资产根目录无效 {}", root.display())));
    }
    if let Err(error) = root_meta
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error);
    }
    while let Some(part) = parts.next() {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(meta) if is_link(&meta) => {
                return Err(denied(format!("资产路径包含链接 {}", path.display())));
            }
            Ok(meta) if parts.peek().is_some() && !meta.is_dir() => {
                return Err(denied(format!("资产父路径不是目录 {}", path.display())));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if create_parents && parts.peek().is_some() {
                    fs::create_dir(&path)?;
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(path)
}

fn label_filename(name: &str) -> io::Result<String> {
    if name.is_empty() || name.contains(['/', '\\']) {
        return Err(denied(format!("无效的标签名 {name:?}")));
    }
    validate_asset_path(&format!("{name}.IL"))
}

fn label_stem(filename: &str) -> &str {
    Path::new(filename)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .expect("已验证 UTF-8")
}

fn labels_in(root: &Path) -> io::Result<BTreeMap<String, String>> {
    let mut labels = BTreeMap::new();
    let dir = checked(root, "ImgLabel", false)?;
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(labels),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let path = Path::new(&name);
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("IL"))
            && let Some(stem) = path.file_stem().and_then(|stem| stem.to_str())
        {
            let kind = entry.file_type()?;
            if !kind.is_file() && !kind.is_symlink() {
                continue;
            }
            let filename = name.to_str().expect("已验证 UTF-8");
            // 同层存在仅大小写不同的遗留文件时，使用固定顺序选择。
            let selected = labels
                .entry(stem.to_lowercase())
                .or_insert_with(|| filename.to_owned());
            if filename < selected.as_str() {
                *selected = filename.to_owned();
            }
        }
    }
    Ok(labels)
}

/// 一份已打包的脚本。键为 `/` 分隔的包内路径，库按依赖优先顺序排列。
/// 标签键不含扩展名。包只含内存数据，可在磁盘资源不可写的环境中使用。
#[derive(Clone, Debug)]
pub struct ScriptBundle {
    pub entry: String,
    pub main: TextDocument,
    pub libraries: Vec<(String, TextDocument)>,
    pub labels: BTreeMap<String, ImageLabel>,
    /// 未能读取的可见标签，键为不含扩展名的标签名，值为读取或解析失败的原因。
    pub label_errors: BTreeMap<String, String>,
}

impl ScriptBundle {
    /// 用编辑器里的 UTF-8 文本创建独立脚本包。带导入的脚本请由仓库打包。
    pub fn standalone(entry: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            entry: entry.into(),
            main: TextDocument::new(text),
            libraries: Vec::new(),
            labels: BTreeMap::new(),
            label_errors: BTreeMap::new(),
        }
    }
}

/// 只读内置目录及可写用户覆盖目录。相同包内路径优先读取覆盖层。
/// 宿主应为覆盖目录提供用户私有的物理路径，所有操作拒绝路径中的重解析点。
#[derive(Clone, Debug)]
pub struct ScriptRepository {
    builtin: PathBuf,
    overrides: PathBuf,
}

impl ScriptRepository {
    /// 保存调用方提供的两个目录路径，暂不访问文件系统。
    pub fn new(builtin: impl Into<PathBuf>, overrides: impl Into<PathBuf>) -> Self {
        Self {
            builtin: builtin.into(),
            overrides: overrides.into(),
        }
    }

    fn resolved(&self, name: &str) -> io::Result<PathBuf> {
        let overridden = checked(&self.overrides, name, false)?;
        match fs::symlink_metadata(&overridden) {
            Ok(_) => Ok(overridden),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                checked(&self.builtin, name, false)
            }
            Err(error) => Err(error),
        }
    }

    /// 列出主目录下两层合并后的 `.txt`、`.ecs`、`.rng` 文件，按名称排序。
    pub fn list(&self) -> io::Result<Vec<String>> {
        self.list_files(None, &["txt", "ecs", "rng"])
    }

    fn list_files(&self, directory: Option<&str>, extensions: &[&str]) -> io::Result<Vec<String>> {
        let mut files = BTreeMap::new();
        for root in [&self.builtin, &self.overrides] {
            let path = checked(root, directory.unwrap_or(""), false)?;
            let entries = match fs::read_dir(path) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            for entry in entries {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    continue;
                };
                let extension = Path::new(name).extension().and_then(|ext| ext.to_str());
                if extension.is_some_and(|ext| {
                    extensions
                        .iter()
                        .any(|expected| ext.eq_ignore_ascii_case(expected))
                }) {
                    validate_asset_path(name)?;
                    let meta = fs::symlink_metadata(entry.path())?;
                    if is_link(&meta) {
                        return Err(denied(format!("资产路径包含链接 {name}")));
                    }
                    if meta.is_file() {
                        files.insert(name.to_lowercase(), name.to_owned());
                    }
                }
            }
        }
        Ok(files.into_values().collect())
    }

    /// 按覆盖优先规则读取并解码一个包内脚本。路径或编码错误直接返回。
    pub fn read(&self, name: &str) -> io::Result<TextDocument> {
        TextDocument::read(self.resolved(&validate_asset_path(name)?)?)
    }

    /// 仅在用户目录中原子保存文档，创建所需子目录。保留文档记录的编码。
    pub fn save(&self, name: &str, doc: &TextDocument) -> io::Result<()> {
        let name = validate_asset_path(name)?;
        doc.write(checked(&self.overrides, &name, true)?)
    }

    /// 删除用户覆盖。返回 `false` 表示并无覆盖；内置文件始终保持原样。
    pub fn restore(&self, name: &str) -> io::Result<bool> {
        let path = checked(&self.overrides, &validate_asset_path(name)?, false)?;
        match fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn label_tombstone(&self, key: &str, create: bool) -> io::Result<PathBuf> {
        let name = validate_asset_path(&format!("ImgLabel/{}.deleted", label_filename(key)?))?;
        checked(&self.overrides, &name, create)
    }

    fn visible_labels(&self) -> io::Result<BTreeMap<String, (&Path, String)>> {
        let mut labels = BTreeMap::new();
        for (key, name) in labels_in(&self.builtin)? {
            if !self.label_tombstone(&key, false)?.try_exists()? {
                labels.insert(key, (self.builtin.as_path(), name));
            }
        }
        for (key, name) in labels_in(&self.overrides)? {
            labels.insert(key, (self.overrides.as_path(), name));
        }
        Ok(labels)
    }

    /// 列出可见 `.IL`，逐文件返回解析结果，便于编辑器记录坏文件并继续加载。
    pub fn list_labels(&self) -> io::Result<Vec<(String, io::Result<ImageLabel>)>> {
        let mut labels: Vec<_> = self.visible_labels()?.into_values().collect();
        labels.sort_unstable_by(|(_, a), (_, b)| a.cmp(b));
        Ok(labels
            .into_iter()
            .map(|(root, file)| {
                let result = Self::read_label_at(root, &file);
                (file, result)
            })
            .collect())
    }

    /// 读取可见 `.IL`，并用磁盘文件名作为脚本可引用的标签名。找不到时返回 `NotFound`。
    pub fn read_label(&self, name: &str) -> io::Result<ImageLabel> {
        label_filename(name)?;
        let labels = self.visible_labels()?;
        let (root, name) = labels
            .get(&name.to_lowercase())
            .ok_or_else(|| missing_label(name))?;
        Self::read_label_at(root, name)
    }

    fn read_label_at(root: &Path, filename: &str) -> io::Result<ImageLabel> {
        let stem = label_stem(filename);
        let path = checked(
            root,
            &format!("ImgLabel/{}", validate_asset_path(filename)?),
            false,
        )?;
        if !fs::metadata(&path)?.is_file() {
            return Err(denied(format!("标签资产不是普通文件 {}", path.display())));
        }
        let mut label = ImageLabel::read(path)?;
        label.name = stem.to_owned();
        Ok(label)
    }

    /// 在用户层原子保存标签。`previous` 缺省时必须新建，否则更新或改名。
    /// 改名先保存新文件，再删除旧标签。删除失败时尝试撤回新文件。
    /// 调用方应在同一锁内串行保存、删除及打包。
    pub fn write_label(&self, label: &ImageLabel, previous: Option<&str>) -> io::Result<()> {
        label_filename(&label.name)?;
        let labels = self.visible_labels()?;
        let key = label.name.to_lowercase();
        let (filename, rename) = if let Some(previous) = previous {
            label_filename(previous)?;
            let (_, filename) = labels
                .get(&previous.to_lowercase())
                .ok_or_else(|| missing_label(previous))?;
            let stem = label_stem(filename);
            if label.name == stem {
                (filename.clone(), None)
            } else {
                (label_filename(&label.name)?, Some(stem))
            }
        } else {
            (label_filename(&label.name)?, None)
        };
        if (previous.is_none() || rename.is_some()) && labels.contains_key(&key) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("标签「{}」已存在。", label.name),
            ));
        }
        let target = checked(&self.overrides, &format!("ImgLabel/{filename}"), true)?;
        label.write(&target)?;
        if let Some(old) = rename
            && let Err(error) = self.delete_label(old)
        {
            return match fs::remove_file(target) {
                Ok(()) => Err(error),
                Err(rollback) => Err(io::Error::new(
                    error.kind(),
                    format!("{error}，且无法撤回新文件：{rollback}"),
                )),
            };
        }
        Ok(())
    }

    /// 删除用户文件，对内置标签写入持久删除标记。找不到可见标签时返回 `NotFound`。
    pub fn delete_label(&self, name: &str) -> io::Result<()> {
        label_filename(name)?;
        let key = name.to_lowercase();
        let labels = self.visible_labels()?;
        let (root, filename) = labels.get(&key).ok_or_else(|| missing_label(name))?;
        let path = checked(
            root,
            &format!("ImgLabel/{}", validate_asset_path(filename)?),
            false,
        )?;
        if labels_in(&self.builtin)?.contains_key(&key) {
            // 覆盖文件优先于标记。若删除覆盖失败，标签仍可访问，删除可以重试。
            atomic_write_bytes(self.label_tombstone(&key, true)?, b"")?;
        }
        if *root == self.overrides.as_path() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// 打包主脚本、递归 IMPORT 和 `ImgLabel` 中的标签。不创建任何磁盘副本。
    pub fn bundle(&self, entry: &str) -> io::Result<ScriptBundle> {
        let main = self.read(entry)?;
        self.bundle_document(entry, main)
    }

    /// 打包内存中的主文档和仓库中的依赖，供未保存的编辑器文本使用。
    pub fn bundle_document(&self, entry: &str, main: TextDocument) -> io::Result<ScriptBundle> {
        let entry = validate_asset_path(entry)?;
        let mut libraries = Vec::new();
        let mut stack = BTreeSet::new();
        self.load_imports(&entry, &main, &mut stack, &mut libraries)?;
        let mut labels = BTreeMap::new();
        let mut label_errors = BTreeMap::new();
        for (root, filename) in self.visible_labels()?.into_values() {
            // SPEC-24 / 实机审查 #7: 取名等纯按键脚本不能被无关的坏标签卡住，引用检查交给编译器。
            match Self::read_label_at(root, &filename) {
                Ok(label) => {
                    labels.insert(label.name.clone(), label);
                }
                Err(error) => {
                    label_errors.insert(label_stem(&filename).to_owned(), error.to_string());
                }
            }
        }
        Ok(ScriptBundle {
            entry,
            main,
            libraries,
            labels,
            label_errors,
        })
    }

    fn load_imports(
        &self,
        file: &str,
        document: &TextDocument,
        stack: &mut BTreeSet<String>,
        out: &mut Vec<(String, TextDocument)>,
    ) -> io::Result<()> {
        if stack.len() >= 128 || !stack.insert(file.to_lowercase()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("循环导入或导入过深 {file}"),
            ));
        }
        for (index, line) in document.text().lines().enumerate() {
            let name = import_path(line).map_err(|error| {
                io::Error::new(error.kind(), format!("{file}:{} {error}", index + 1))
            })?;
            if let Some(name) = name
                && !out
                    .iter()
                    .any(|(loaded, _)| loaded.eq_ignore_ascii_case(&name))
            {
                let doc = self.read(&name).map_err(|error| {
                    io::Error::new(error.kind(), format!("{file}:{} {name} {error}", index + 1))
                })?;
                self.load_imports(&name, &doc, stack, out)?;
                out.push((name, doc));
            }
        }
        stack.remove(&file.to_lowercase());
        Ok(())
    }
}

fn missing_label(name: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("找不到标签「{name}」。"))
}

/// 从一行解析 `IMPORT`，返回 `lib/` 下的已校验 `.ecs` 路径。
/// 普通语句返回 `None`。支持引号中的名称及省略 `.ecs` 的旧写法。
pub fn import_path(line: &str) -> io::Result<Option<String>> {
    let mut words = strip_comment(line).trim().splitn(2, char::is_whitespace);
    if !words
        .next()
        .is_some_and(|head| head.eq_ignore_ascii_case("IMPORT"))
    {
        return Ok(None);
    }
    let argument = words.next().unwrap_or("").trim();
    let name = match argument.as_bytes().first() {
        Some(b'\'' | b'"') => argument
            .get(1..argument.len().saturating_sub(1))
            .filter(|_| argument.as_bytes().first() == argument.as_bytes().last())
            .ok_or_else(|| denied("IMPORT 引号不匹配"))?,
        _ => argument,
    };
    let mut name = validate_asset_path(name)?;
    if Path::new(&name).extension().is_none() {
        name.push_str(".ecs");
    }
    if !Path::new(&name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ecs"))
    {
        return Err(denied("IMPORT 仅接受 .ecs 库"));
    }
    Ok(Some(if name.starts_with("lib/") {
        name
    } else {
        format!("lib/{name}")
    }))
}
