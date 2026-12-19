//! 用户安装的 2.0 脚本包与生成工程的读取。
//!
//! 原版运行在伊机控 1.6.4a 上，入口所在目录 `lib/` 下的全部 `.ecs` 按不区分大小写的文件名顺序
//! 自动加载，`ImgLabel/` 下的 `.IL` 是搜图标签。这里按同样的规则组装成 [`ScriptBundle`]。

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use ecs_assets::{ScriptBundle, ScriptRepository, TextDocument};
use serde::Serialize;

use crate::project::Entry;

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
    let count = |name: &str, ext: &str| -> io::Result<usize> {
        let mut n = 0;
        for entry in fs::read_dir(dir.join(name))? {
            let path = entry?.path();
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(ext))
            {
                n += 1;
            }
        }
        Ok(n)
    };
    let formal = dir.join(Entry::Formal.file_name()).is_file();
    let timeline = dir.join(Entry::Timeline.file_name()).is_file();
    let libraries = count("lib", "ecs").unwrap_or(0);
    let labels = count("ImgLabel", "IL").unwrap_or(0);
    let problem = if !dir.is_dir() {
        Some("脚本包目录不存在".to_owned())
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

/// 按伊机控 1.6.4a 的加载规则把工程目录组装为脚本包：入口为 `main.ecs`，
/// `lib/*.ecs` 按不区分大小写的文件名排序作为库，`ImgLabel/*.IL` 作为标签。
pub fn load_bundle(project_dir: &Path, entry: &str) -> io::Result<ScriptBundle> {
    // 生成的工程不提供覆盖层；指向不存在的目录即只读原工程。
    let repository = ScriptRepository::new(project_dir, project_dir.join(".no-overrides"));
    let mut bundle = repository.bundle(entry)?;
    let mut libraries: Vec<PathBuf> = fs::read_dir(project_dir.join("lib"))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("ecs"))
        })
        .collect();
    libraries.sort_by_key(|p| {
        p.file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    });
    for path in libraries {
        let text = fs::read_to_string(&path)?;
        let name = format!(
            "lib/{}",
            path.file_name().expect("目录项有文件名").to_string_lossy()
        );
        bundle
            .libraries
            .push((name, TextDocument::new(text.trim_start_matches('\u{feff}'))));
    }
    Ok(bundle)
}
