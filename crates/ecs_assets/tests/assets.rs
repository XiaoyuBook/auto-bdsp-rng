use std::{fs, io, path::Path};

use ecs_assets::{
    ImageLabel, LineEnding, ScriptRepository, TextDocument, TextEncoding, atomic_write_bytes,
    atomic_write_text, validate_asset_path,
};

#[test]
fn real_labels_round_trip() -> io::Result<()> {
    let labels = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../script/ImgLabel");
    let mut count = 0;
    for entry in fs::read_dir(labels)? {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("IL"))
        {
            let label = ImageLabel::read(&path)?;
            assert!(label.range_rect().width > 0, "{}", path.display());
            assert!(label.target_rect().height > 0, "{}", path.display());
            assert_eq!(ImageLabel::decode(&label.encode()?)?, label);
            count += 1;
        }
    }
    assert_eq!(count, 7);
    Ok(())
}

#[test]
fn gb18030_parameter_edits_preserve_layout_and_encoding() -> io::Result<()> {
    let text = "# 注释\r\n  _闪帧  =  100  # 设定\r\nWAIT _闪帧\r\n";
    let encoded = encoding_rs::GB18030.encode(text).0;
    let mut doc = TextDocument::decode(&encoded)?;
    assert_eq!(doc.encoding(), TextEncoding::Gb18030);
    assert_eq!(doc.line_ending(), LineEnding::CrLf);
    assert_eq!(doc.encode()?, encoded.as_ref());
    assert_eq!(doc.parameters()[0].line, 2);
    doc.set_parameter("_闪帧", "125")?;
    let updated = encoding_rs::GB18030
        .encode(&text.replace("100", "125"))
        .0
        .into_owned();
    assert_eq!(doc.encode()?, updated);
    assert!(doc.set_parameter("_闪帧", "1 # WAIT 0").is_err());
    assert_eq!(doc.encode()?, updated);
    Ok(())
}

#[test]
fn unicode_boms_and_endianness_round_trip() -> io::Result<()> {
    let text = "_参数 = 7\r\nWAIT _参数\r\n";
    for (le, bom) in [(true, true), (false, true), (true, false), (false, false)] {
        let bytes: Vec<_> = bom
            .then_some(0xfeff)
            .into_iter()
            .chain(text.encode_utf16())
            .flat_map(|word| {
                if le {
                    word.to_le_bytes()
                } else {
                    word.to_be_bytes()
                }
            })
            .collect();
        let doc = TextDocument::decode(&bytes)?;
        assert_eq!(
            doc.encoding(),
            if le {
                TextEncoding::Utf16Le { bom }
            } else {
                TextEncoding::Utf16Be { bom }
            }
        );
        assert_eq!(doc.text(), text);
        assert_eq!(doc.encode()?, bytes);
    }
    let mut bytes = vec![0xef, 0xbb, 0xbf];
    bytes.extend_from_slice(text.as_bytes());
    let doc = TextDocument::decode(&bytes)?;
    assert_eq!(doc.encoding(), TextEncoding::Utf8Bom);
    assert_eq!(doc.encode()?, bytes);
    Ok(())
}

#[test]
fn path_checks_cover_windows_forms_on_all_hosts() {
    for bad in [
        "../target",
        "lib/../../x",
        "lib\\..\\x",
        "./file",
        "/abs",
        "C:\\file",
        "\\\\server\\file",
        "foo:stream",
        "a//b",
        "nul.txt",
        "lib/CoM9.ecs",
        "lpt¹",
        "lib/aux .txt",
        "PRN",
        "a /ok",
        "a.",
    ] {
        assert_eq!(
            validate_asset_path(bad).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied,
            "{bad}"
        );
    }
    assert_eq!(
        validate_asset_path("lib\\中文 空格.ecs").unwrap(),
        "lib/中文 空格.ecs"
    );
}

#[test]
fn read_only_builtin_under_unicode_path_and_recursive_override() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let builtin = temp.path().join("内置 资源");
    let overrides = temp.path().join("用户 目录/script-overrides");
    fs::create_dir_all(builtin.join("lib"))?;
    let main_path = builtin.join("主 脚本.txt");
    let main = "IMPORT '二级 帮助.ecs'\nCALL 帮助";
    for (name, text) in [
        (&main_path, main),
        (
            &builtin.join("lib/二级 帮助.ecs"),
            "IMPORT '一级.ecs'\nFUNC 帮助\nCALL 一级\nENDFUNC",
        ),
        (&builtin.join("lib/一级.ecs"), "FUNC 一级\nWAIT 50\nENDFUNC"),
    ] {
        fs::write(name, text)?;
        let mut permissions = fs::metadata(name)?.permissions();
        permissions.set_readonly(true);
        fs::set_permissions(name, permissions)?;
    }
    let repo = ScriptRepository::new(&builtin, &overrides);
    let initial = repo.bundle("主 脚本.txt")?;
    assert!(!overrides.exists());
    assert_eq!(
        initial
            .libraries
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["lib/一级.ecs", "lib/二级 帮助.ecs"]
    );
    assert_eq!(repo.list()?, ["主 脚本.txt"]);
    repo.save(
        "lib/一级.ecs",
        &TextDocument::new("FUNC 一级\nWAIT 10\nENDFUNC"),
    )?;
    assert!(
        repo.bundle("主 脚本.txt")?.libraries[0]
            .1
            .text()
            .contains("WAIT 10")
    );
    assert!(repo.restore("lib/一级.ecs")?);
    assert!(!repo.restore("lib/一级.ecs")?);
    assert_eq!(repo.bundle("主 脚本.txt")?.libraries, initial.libraries);
    assert_eq!(fs::read_to_string(main_path)?, main);
    Ok(())
}

#[test]
fn rejects_import_cycles_and_links_and_atomically_replaces() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let builtin = temp.path().join("内置");
    let overrides = temp.path().join("覆盖");
    fs::create_dir_all(builtin.join("lib"))?;
    fs::create_dir_all(&overrides)?;
    let main = builtin.join("脚本.ecs");
    atomic_write_text(&main, "IMPORT first")?;
    atomic_write_bytes(&main, b"IMPORT first\n")?;
    assert_eq!(fs::read(&main)?, b"IMPORT first\n");
    atomic_write_text(builtin.join("lib/first.ecs"), "IMPORT first")?;
    let repo = ScriptRepository::new(&builtin, &overrides);
    assert!(
        repo.bundle("脚本.ecs")
            .unwrap_err()
            .to_string()
            .contains("循环导入")
    );
    let link = overrides.join("escaping.ecs");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&main, &link)?;
    #[cfg(windows)]
    if let Err(err) = std::os::windows::fs::symlink_file(&main, &link) {
        // 未开启开发者模式的 Windows 无权创建符号链接，目录联接点不需要该权限。
        if err.raw_os_error() != Some(1314) {
            return Err(err);
        }
        let join = overrides.join("junction");
        assert!(
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&join)
                .arg(&builtin)
                .output()?
                .status
                .success()
        );
        assert_eq!(
            repo.read("junction/脚本.ecs").unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        fs::remove_dir(join)?;
        return Ok(());
    }
    assert_eq!(
        repo.read("escaping.ecs").unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    Ok(())
}

/// FR-31：配对的引号内 `#` 属于字符串；没有右引号的引号按普通字符处理，其后 `#` 仍是注释。
#[test]
fn strip_comment_treats_unpaired_quotes_as_text() {
    use ecs_assets::strip_comment;
    for (line, code) in [
        ("A 1 # 注释", "A 1 "),
        ("PRINT \"a#b\" # 说明", "PRINT \"a#b\" "),
        ("PRINT \"a\\\"#b\" # 说明", "PRINT \"a\\\"#b\" "),
        ("PRINT 还差 & 3 & \" 帧 # 注释", "PRINT 还差 & 3 & \" 帧 "),
        ("PRINT it's # 注释", "PRINT it's "),
        ("PRINT \"abc\\\" # 注释", "PRINT \"abc\\\" "),
        ("PRINT '它\"' # 注释 \"", "PRINT '它\"' "),
    ] {
        assert_eq!(strip_comment(line), code, "{line}");
    }
}
