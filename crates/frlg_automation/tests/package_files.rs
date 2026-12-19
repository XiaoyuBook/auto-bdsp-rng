//! FR-42：脚本包读取的编码、去重、目录读取错误、同名目录与指纹的流式计算。

use std::{
    fs,
    path::{Path, PathBuf},
};

use frlg_automation::package::{
    MAX_SCRIPT_FILE_BYTES, inspect_package, load_bundle, script_corpus,
};
use sha2::{Digest, Sha256};

struct Temp(PathBuf);
impl Temp {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "frlg-files-{tag}-{}-{:?}",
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

const FORMAL: &str = "NS火叶全自动一键乱数2.0.ecs";
const TIMELINE: &str = "NS火叶全自动一键乱数2.0-时间轴.ecs";

fn package(root: &Path) {
    fs::create_dir_all(root.join("lib")).unwrap();
    fs::create_dir_all(root.join("ImgLabel")).unwrap();
    fs::write(root.join(FORMAL), "A 30\n").unwrap();
    fs::write(root.join(TIMELINE), "A 30\n").unwrap();
    fs::write(root.join("lib/01_甲.ecs"), "FUNC 甲\nENDFUNC\n").unwrap();
    fs::write(root.join("ImgLabel/标签.IL"), "{}").unwrap();
}

/// `$火叶 = 1` 的 GB18030 编码（原版脚本包可能是这种编码）。
const GB18030: [u8; 10] = [36, 187, 240, 210, 182, 32, 61, 32, 49, 10];

#[test]
fn libraries_are_decoded_like_the_entry_and_imports_are_not_loaded_twice() {
    let dir = Temp::new("load");
    package(&dir.0);
    fs::write(dir.0.join("main.ecs"), "IMPORT \"lib/01_甲.ecs\"\nA 30\n").unwrap();
    fs::write(dir.0.join("lib/02_乙.ecs"), GB18030).unwrap();
    let bundle = load_bundle(&dir.0, "main.ecs").unwrap();
    let names: Vec<&str> = bundle
        .libraries
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    // 修复前：GB18030 的库按 UTF-8 读取报错；`IMPORT` 过的 01_甲 又被追加一次。
    assert_eq!(names, ["lib/01_甲.ecs", "lib/02_乙.ecs"]);
    assert_eq!(bundle.libraries[1].1.text(), "$火叶 = 1\n");
}

#[test]
fn inspection_reports_unreadable_directories_and_ignores_directories_named_like_files() {
    let dir = Temp::new("inspect");
    package(&dir.0);
    // 同名目录不算库或标签。
    fs::create_dir_all(dir.0.join("lib/假的.ecs")).unwrap();
    fs::create_dir_all(dir.0.join("ImgLabel/假的.IL")).unwrap();
    let info = inspect_package(&dir.0);
    assert_eq!(
        (info.libraries, info.labels, info.problem.as_deref()),
        (1, 1, None)
    );
    // lib 不是目录：修复前读错被吞掉，误报成“缺少 lib 目录”。
    fs::remove_dir_all(dir.0.join("lib")).unwrap();
    fs::write(dir.0.join("lib"), "").unwrap();
    let problem = inspect_package(&dir.0).problem.unwrap();
    assert!(problem.starts_with("读取 lib 目录失败"), "{problem}");
    // 真的没有 lib 目录时仍是原来的说明。
    fs::remove_file(dir.0.join("lib")).unwrap();
    assert_eq!(
        inspect_package(&dir.0).problem.as_deref(),
        Some("脚本包缺少 lib 目录或其中没有 .ecs")
    );
}

/// 原版 `inspect_script_corpus` 的整文件公式，作为流式计算的参照。
fn reference(files: &[(String, Vec<u8>)]) -> String {
    let mut digest = Sha256::new();
    for (name, data) in files {
        digest.update((name.len() as u32).to_be_bytes());
        digest.update(name.as_bytes());
        digest.update((data.len() as u64).to_be_bytes());
        digest.update(data);
    }
    digest
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn property_streamed_fingerprint_matches_the_whole_file_formula() {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for trial in 0..24 {
        let dir = Temp::new(&format!("hash{trial}"));
        package(&dir.0);
        let mut files = Vec::new();
        for name in [FORMAL, TIMELINE] {
            let data: Vec<u8> = (0..next() % 200_000).map(|_| next() as u8).collect();
            fs::write(dir.0.join(name), &data).unwrap();
            files.push((name.to_owned(), data));
        }
        let mut libs = Vec::new();
        for index in 0..(1 + next() % 4) {
            // 跨过 64 KiB 读缓冲的边界。
            let len = [0, 1, 65_535, 65_536, 65_537, 300_000][(next() % 6) as usize];
            let data: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            let name = format!("lib/{index:02}.ecs");
            libs.push((name, data));
        }
        fs::remove_file(dir.0.join("lib/01_甲.ecs")).unwrap();
        for (name, data) in &libs {
            fs::write(dir.0.join(name), data).unwrap();
        }
        files.extend(libs);
        let corpus = script_corpus(&dir.0).unwrap();
        assert_eq!(corpus.sha256, reference(&files), "{trial}");
        assert_eq!(
            corpus.bytes,
            files.iter().map(|(_, d)| d.len() as u64).sum::<u64>()
        );
    }
}

#[test]
fn oversized_script_files_are_rejected_without_reading_them() {
    let dir = Temp::new("big");
    package(&dir.0);
    let file = fs::File::create(dir.0.join("lib/大文件.ecs")).unwrap();
    file.set_len(MAX_SCRIPT_FILE_BYTES + 1).unwrap();
    let error = script_corpus(&dir.0).unwrap_err();
    assert!(error.to_string().contains("脚本文件过大"), "{error}");
}
