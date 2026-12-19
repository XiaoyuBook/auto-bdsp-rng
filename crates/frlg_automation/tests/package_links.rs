//! FR-29：脚本包里的符号链接不能绕过 33 文件与指纹校验，也不能被复制或加载执行。

#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

use frlg_automation::package::{inspect_package, load_bundle, script_corpus};

struct Temp(PathBuf);
impl Temp {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "frlg-links-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 最小的包形目录：两个入口、`lib/` 两个库、`ImgLabel/` 一个标签。
fn package(root: &Path) {
    fs::create_dir_all(root.join("lib")).unwrap();
    fs::create_dir_all(root.join("ImgLabel")).unwrap();
    fs::write(root.join("NS火叶全自动一键乱数2.0.ecs"), "A 30\n").unwrap();
    fs::write(root.join("NS火叶全自动一键乱数2.0-时间轴.ecs"), "A 30\n").unwrap();
    fs::write(root.join("main.ecs"), "A 30\n").unwrap();
    fs::write(root.join("lib/01_甲.ecs"), "FUNC 甲\nENDFUNC\n").unwrap();
    fs::write(root.join("lib/02_乙.ecs"), "FUNC 乙\nENDFUNC\n").unwrap();
    fs::write(root.join("ImgLabel/标签.IL"), "{}").unwrap();
}

#[test]
fn links_anywhere_in_the_package_are_rejected_by_check_and_load() {
    // 没有链接时三者都正常。
    let clean = Temp::new("clean");
    package(&clean.0);
    assert!(inspect_package(&clean.0).problem.is_none());
    assert_eq!(script_corpus(&clean.0).unwrap().count, 4);
    assert_eq!(
        load_bundle(&clean.0, "main.ecs").unwrap().libraries.len(),
        2
    );

    let outside = Temp::new("outside");
    fs::write(outside.0.join("外部.ecs"), "FUNC 外部\nA 30\nENDFUNC\n").unwrap();
    fs::create_dir_all(outside.0.join("dir")).unwrap();
    fs::write(outside.0.join("dir/嵌套.ecs"), "A 30\n").unwrap();
    // 评审反例：lib/99_extra.ecs 链到包外文件。另检查目录链接、整个 lib 目录、入口与标签。
    let cases: [(&str, &str, bool); 5] = [
        ("lib/99_extra.ecs", "外部.ecs", true),
        ("lib/子目录", "dir", true),
        ("ImgLabel/外部.IL", "外部.ecs", false),
        ("NS火叶全自动一键乱数2.0.ecs", "外部.ecs", false),
        ("lib", "dir", true),
    ];
    for (link, target, loads) in cases {
        let dir = Temp::new("case");
        package(&dir.0);
        let path = dir.0.join(link);
        if path.is_dir() {
            fs::remove_dir_all(&path).unwrap();
        } else if path.exists() {
            fs::remove_file(&path).unwrap();
        }
        symlink(outside.0.join(target), &path).unwrap();
        let info = inspect_package(&dir.0);
        assert!(
            info.problem.as_deref().is_some_and(|p| p.contains("链接")),
            "{link}: {info:?}"
        );
        if link != "ImgLabel/外部.IL" {
            let error = script_corpus(&dir.0).unwrap_err();
            assert!(error.to_string().contains("链接"), "{link}: {error}");
        }
        if loads {
            let error = load_bundle(&dir.0, "main.ecs").unwrap_err();
            assert!(error.to_string().contains("链接"), "{link}: {error}");
        }
    }
}

/// 真实 0.0.3 包加一个链到包外的库：生成工程拒绝复制（需要 `FRLG_SCRIPT_PACKAGE`）。
#[test]
fn project_generation_refuses_to_copy_linked_libraries() {
    use frlg_automation::project::{Entry, PlanSummary, RunOptions, write_project};
    use frlg_rng::planner::{PlanRequest, search_best_plan};
    let Some(package) = std::env::var_os("FRLG_SCRIPT_PACKAGE").map(PathBuf::from) else {
        eprintln!("未设置 FRLG_SCRIPT_PACKAGE，跳过链接复制检查");
        return;
    };
    fn copy(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), target).unwrap();
            }
        }
    }
    let dir = Temp::new("real");
    let pkg = dir.0.join("files");
    copy(&package, &pkg);
    let outside = dir.0.join("外部.ecs");
    fs::write(&outside, "FUNC 外部\nA 30\nENDFUNC\n").unwrap();
    symlink(&outside, pkg.join("lib/99_extra.ecs")).unwrap();
    let request = PlanRequest {
        game: "fr_nx".into(),
        sid: 38448,
        method: "All Wild Methods".into(),
        category: "Grass".into(),
        location: "Cerulean Cave 1F".into(),
        pokemon: "Golbat".into(),
        min_advances: 3000,
        direct_mode: true,
        direct_seed: Some("7422".into()),
        direct_advances: Some(25296),
        ..PlanRequest::default()
    };
    let summary = PlanSummary::from_plan(&search_best_plan(&request, &|| false).unwrap()).unwrap();
    assert!(script_corpus(&pkg).is_err());
    let error = write_project(
        &pkg,
        &dir.0.join("out"),
        Entry::Formal,
        &summary,
        &RunOptions::default(),
        serde_json::json!({}),
    )
    .unwrap_err();
    assert!(error.contains("链接"), "{error}");
    assert!(!dir.0.join("out/lib/99_extra.ecs").exists());
}
