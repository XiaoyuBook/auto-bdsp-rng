//! 用户安装的 2.0 脚本包与生成工程的读取。
//!
//! 原版运行在伊机控 1.6.4a 上，入口所在目录 `lib/` 下的全部 `.ecs` 按不区分大小写的文件名顺序
//! 自动加载，`ImgLabel/` 下的 `.IL` 是搜图标签。这里按同样的规则组装成 [`ScriptBundle`]。

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use ecs_assets::{ScriptBundle, ScriptRepository, TextDocument, is_link};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::project::Entry;

/// 读取不跟随链接的元数据；符号链接或目录联接点直接拒绝（FR-29）。
///
/// 指纹、文件数与生成、加载必须看同一批真实文件。跟随链接复制或加载会让包外文件绕过
/// 33 文件与 0.0.3 指纹校验，所以检查、复制与加载共用这一处判断。
pub(crate) fn no_link(path: &Path) -> io::Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    if is_link(&meta) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("脚本包含符号链接或目录联接点：{}", path.display()),
        ));
    }
    Ok(meta)
}

/// 目录下（含子目录）第一个符号链接或目录联接点。
fn find_link(dir: &Path) -> io::Result<Option<PathBuf>> {
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        if is_link(&fs::symlink_metadata(&dir)?) {
            return Ok(Some(dir));
        }
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            let meta = fs::symlink_metadata(&path)?;
            if is_link(&meta) {
                return Ok(Some(path));
            }
            if meta.is_dir() {
                pending.push(path);
            }
        }
    }
    Ok(None)
}

/// 脚本包检查结果，供界面在生成前提示缺失项。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageInfo {
    pub dir: String,
    /// 两个入口是否存在，顺序为正式版、时间轴版。
    pub formal: bool,
    pub timeline: bool,
    pub libraries: usize,
    pub labels: usize,
    /// 无法使用时的原因，`None` 表示可以生成工程。
    pub problem: Option<String>,
}

/// 检查脚本包目录。只读取文件名，不解析脚本。
pub fn inspect_package(dir: &Path) -> PackageInfo {
    // 只数真正的文件（同名目录不算）；目录不存在记 0，其他读取错误如实报告，不当成“缺少”（FR-42）。
    let count = |name: &str, ext: &str| -> Result<usize, String> {
        let read = |error: io::Error| format!("读取 {name} 目录失败：{error}");
        let entries = match fs::read_dir(dir.join(name)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(read(error)),
        };
        let mut n = 0;
        for entry in entries {
            let entry = entry.map_err(read)?;
            let path = entry.path();
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(ext))
                && fs::symlink_metadata(&path).map_err(read)?.is_file()
            {
                n += 1;
            }
        }
        Ok(n)
    };
    let formal = dir.join(Entry::Formal.file_name()).is_file();
    let timeline = dir.join(Entry::Timeline.file_name()).is_file();
    let (libraries, library_error) = match count("lib", "ecs") {
        Ok(n) => (n, None),
        Err(error) => (0, Some(error)),
    };
    let (labels, label_error) = match count("ImgLabel", "IL") {
        Ok(n) => (n, None),
        Err(error) => (0, Some(error)),
    };
    let link = [
        dir.join("lib"),
        dir.join("ImgLabel"),
        dir.join(Entry::Formal.file_name()),
        dir.join(Entry::Timeline.file_name()),
    ]
    .iter()
    .filter(|path| fs::symlink_metadata(path).is_ok())
    .find_map(|path| find_link(path).ok().flatten());
    let problem = if !dir.is_dir() {
        Some("脚本包目录不存在".to_owned())
    } else if let Some(link) = link {
        Some(format!("脚本包含符号链接或目录联接点：{}", link.display()))
    } else if let Some(error) = library_error.or(label_error) {
        Some(error)
    } else if !formal && !timeline {
        Some("目录中没有 2.0 入口脚本".to_owned())
    } else if libraries == 0 {
        Some("脚本包缺少 lib 目录或其中没有 .ecs".to_owned())
    } else if labels == 0 {
        Some("脚本包缺少 ImgLabel 目录或其中没有 .IL".to_owned())
    } else {
        None
    };
    PackageInfo {
        dir: dir.display().to_string(),
        formal,
        timeline,
        libraries,
        labels,
        problem,
    }
}

/// 原版生成器要求的主脚本与 `lib` 文件数（两个入口加 31 个库，见 frlg-auto-rng `5a5383f`
/// `EXPECTED_SCRIPT_FILE_COUNT`）。数量不符说明不是本应用对齐的 2.0 版本，拒绝生成。
pub const EXPECTED_SCRIPT_FILE_COUNT: usize = 33;

/// 计入指纹的单个文件上限。0.0.3 最大的文件不到 1 MB；超过上限说明不是脚本包，不再读下去。
pub const MAX_SCRIPT_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// 已核对的脚本指纹与对应脚本包版本。未登记的指纹与原版一样只警告、仍可运行。
pub const KNOWN_SCRIPT_CORPORA: &[(&str, &str)] = &[(
    "b4bef3a3fe178bb37eb6b66adada6bd1113a8f81d4efb8248143b1a62062f2e7",
    "0.0.3",
)];

/// 主脚本与 `lib` 的指纹（原版 `inspect_script_corpus`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptCorpus {
    pub count: usize,
    pub bytes: u64,
    pub sha256: String,
    /// 指纹已登记时的脚本包版本。
    pub version: Option<&'static str>,
}

/// 按原版规则计算指纹：先是两个入口，再是 `lib` 下除 `seed_backup` 以外的全部文件
/// （按相对路径排序）；每个文件依次写入名称长度（4 字节大端）、名称、内容长度（8 字节大端）、内容。
pub fn script_corpus(dir: &Path) -> io::Result<ScriptCorpus> {
    let mut files: Vec<(String, PathBuf)> = [Entry::Formal, Entry::Timeline]
        .iter()
        .map(|entry| (entry.file_name().to_owned(), dir.join(entry.file_name())))
        .collect();
    for (_, path) in &files {
        no_link(path)?;
    }
    let lib = dir.join("lib");
    no_link(&lib)?;
    let mut libraries = Vec::new();
    collect_files(&lib, &lib, &mut libraries)?;
    libraries.retain(|(parts, _)| parts.first().is_none_or(|first| first != "seed_backup"));
    // Python 的 Path 排序逐段比较。
    libraries.sort();
    files.extend(
        libraries
            .into_iter()
            .map(|(parts, path)| (format!("lib/{}", parts.join("/")), path)),
    );
    let mut digest = Sha256::new();
    let mut bytes = 0u64;
    for (name, path) in &files {
        // 边读边算，不把整个文件读进内存；长度先写入，读到的字节数须与之相同（FR-42）。
        let mut file = fs::File::open(path)?;
        let len = file.metadata()?.len();
        if len > MAX_SCRIPT_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("脚本文件过大（{len} 字节）：{name}"),
            ));
        }
        digest.update((name.len() as u32).to_be_bytes());
        digest.update(name.as_bytes());
        digest.update(len.to_be_bytes());
        let mut read = 0u64;
        let mut buffer = [0u8; 64 * 1024];
        let mut limited = io::Read::take(&mut file, len);
        loop {
            let n = io::Read::read(&mut limited, &mut buffer)?;
            if n == 0 {
                break;
            }
            digest.update(&buffer[..n]);
            read += n as u64;
        }
        if read != len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("脚本文件在读取时发生变化：{name}"),
            ));
        }
        bytes += len;
    }
    let sha256: String = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let version = KNOWN_SCRIPT_CORPORA
        .iter()
        .find(|(known, _)| *known == sha256)
        .map(|(_, version)| *version);
    Ok(ScriptCorpus {
        count: files.len(),
        bytes,
        sha256,
        version,
    })
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(Vec<String>, PathBuf)>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let meta = no_link(&path)?;
        if meta.is_dir() {
            collect_files(root, &path, out)?;
        } else if meta.is_file() {
            let parts = path
                .strip_prefix(root)
                .expect("目录项在根目录下")
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect();
            out.push((parts, path));
        }
    }
    Ok(())
}

/// 按伊机控 1.6.4a 的加载规则把工程目录组装为脚本包：入口为 `main.ecs`，
/// `lib/*.ecs` 按不区分大小写的文件名排序作为库，`ImgLabel/*.IL` 作为标签。
pub fn load_bundle(project_dir: &Path, entry: &str) -> io::Result<ScriptBundle> {
    // 生成的工程不提供覆盖层；指向不存在的目录即只读原工程。
    let repository = ScriptRepository::new(project_dir, project_dir.join(".no-overrides"));
    let mut bundle = repository.bundle(entry)?;
    let lib = project_dir.join("lib");
    no_link(&lib)?;
    let mut libraries = Vec::new();
    for entry in fs::read_dir(&lib)? {
        let path = entry?.path();
        // 链接一律拒绝，不能借它加载未经指纹校验的包外脚本（FR-29）。
        if no_link(&path)?.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("ecs"))
        {
            libraries.push(path);
        }
    }
    libraries.sort_by_key(|p| {
        p.file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    });
    for path in libraries {
        let name = format!(
            "lib/{}",
            path.file_name().expect("目录项有文件名").to_string_lossy()
        );
        // `IMPORT` 已经载入的库不再追加，否则同一份库加载两次（FR-42）。
        if bundle
            .libraries
            .iter()
            .any(|(loaded, _)| loaded.eq_ignore_ascii_case(&name))
        {
            continue;
        }
        // 与主脚本相同的编码检测（UTF-8 或 GB18030，去掉 BOM）。
        bundle.libraries.push((name, TextDocument::read(&path)?));
    }
    Ok(bundle)
}
