use super::*;

#[test]
fn rejects_windows_drive_relative_paths_before_join() {
    assert!(is_windows_drive_relative("C:sub"));
    assert!(is_windows_drive_relative("d:foo/bar"));
    assert!(is_windows_drive_relative("D:"));
    assert!(!is_windows_drive_relative("C:\\sub"));
    assert!(!is_windows_drive_relative("C:/sub"));
    assert!(!is_windows_drive_relative("sub/file.txt"));

    let root = env!("CARGO_MANIFEST_DIR");
    for bad in ["C:sub", "D:sub", "d:foo/bar"] {
        let err = open_within_sandbox(root, bad, Some(1)).unwrap_err();
        assert!(err["error"].as_str().unwrap().contains("盘符相对路径"));

        let err = resolve_write_target(root, bad, Some(2)).unwrap_err();
        assert!(err["error"].as_str().unwrap().contains("盘符相对路径"));

        let err = resolve_work_dir(root, bad, Some(3)).unwrap_err();
        assert!(err["error"].as_str().unwrap().contains("盘符相对路径"));

        let err = resolve_search_dir(root, Some(bad), Some(4)).unwrap_err();
        assert!(err["error"].as_str().unwrap().contains("盘符相对路径"));

        let err = resolve_grep_target(root, Some(bad), Some(5)).unwrap_err();
        assert!(err["error"].as_str().unwrap().contains("盘符相对路径"));
    }
}

#[test]
fn classify_handles_macos_case_insensitive_apfs_and_posix_boundaries() {
    assert_eq!(
        classify_with_case(Path::new("/private/tmp/Root"), Path::new("/private/tmp/root"), true),
        Containment::RootItself
    );
    assert_eq!(
        classify_with_case(Path::new("/private/tmp/Root"), Path::new("/private/tmp/root/sub/a.txt"), true),
        Containment::Inside
    );
    assert_eq!(
        classify_with_case(Path::new("/private/tmp/Root"), Path::new("/private/tmp/root2/a.txt"), true),
        Containment::Outside
    );
    assert_eq!(
        classify_with_case(Path::new("/private/tmp/Root"), Path::new("/private/tmp/root/sub/a.txt"), false),
        Containment::Outside
    );
    // macOS / Unix 上反斜杠是合法文件名字符，绝不能当作路径分隔符放行越界兄弟目录
    assert_eq!(
        classify_with_options(
            Path::new("/tmp/app"),
            Path::new(r"/tmp/app\evil/secret.txt"),
            true,
            false,
        ),
        Containment::Outside
    );
}

#[test]
fn sandbox_accepts_canonical_alias_and_rejects_outside_escape() {
    // 用真实临时目录的 canonical 与原路径测试双端 canonicalize 验根（在 macOS 上 /tmp <-> /private/tmp）
    let base = std::env::temp_dir().join(format!("nexus-sb-alias-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(base.join("sub")).unwrap();
    let file = base.join("sub").join("hello.txt");
    fs::write(&file, "hi").unwrap();
    let canonical_base = PathBuf::from(display_path(&fs::canonicalize(&base).unwrap()));
    let canonical_file = canonical_base.join("sub").join("hello.txt");

    // 传入 canonical_base 作 root、原始 file（或反向）都能通过双端 canonicalize 校验
    let opened = open_within_sandbox(
        &canonical_base.to_string_lossy(),
        &file.to_string_lossy(),
        Some(1),
    );
    assert!(opened.is_ok(), "合法别名路径不应误拒: {opened:?}");

    let opened_rev = open_within_sandbox(
        &base.to_string_lossy(),
        &canonical_file.to_string_lossy(),
        Some(2),
    );
    assert!(opened_rev.is_ok(), "反向别名路径不应误拒: {opened_rev:?}");

    let new_target = canonical_base.join("sub").join("newdir").join("new.txt");
    let write_ok = resolve_write_target(
        &base.to_string_lossy(),
        &new_target.to_string_lossy(),
        Some(3),
    );
    assert!(write_ok.is_ok(), "未创建目标的合法别名路径不应误拒: {write_ok:?}");

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn non_escape_errors_use_relative_paths_and_all_tools_suggest_with_missing_parent() {
    let base = std::env::temp_dir().join(format!("nexus-sb-relerr-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(base.join("docs")).unwrap();
    fs::write(base.join("docs").join("readme.md"), "hi").unwrap();
    let root_str = base.to_string_lossy().into_owned();

    // bash/job_start resolve_work_dir: 相对路径 + Did you mean + 缺失父目录
    let work_err = resolve_work_dir(&root_str, &base.join("docss").join("sub").to_string_lossy(), Some(1))
        .unwrap_err()["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!work_err.contains(&root_str), "非越界错误不应包含沙箱根绝对路径: {work_err}");
    assert!(work_err.contains("docss/sub"));
    assert!(work_err.contains("首个缺失目录：docss；最近存在父目录：."));
    assert!(work_err.contains("Did you mean:"));
    assert!(work_err.contains("docs/"));

    // glob resolve_search_dir & grep resolve_grep_target 同样返回相对路径与 Did you mean
    let glob_err = resolve_search_dir(&root_str, Some(&base.join("docss").to_string_lossy()), Some(2))
        .unwrap_err()["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!glob_err.contains(&root_str));
    assert!(glob_err.contains("Did you mean:"));
    assert!(glob_err.contains("docs/"));

    let grep_err = resolve_grep_target(
        &root_str,
        Some(&base.join("docs").join("radme.md").to_string_lossy()),
        Some(3),
    )
    .unwrap_err()["error"]
    .as_str()
    .unwrap()
    .to_string();
    assert!(!grep_err.contains(&root_str));
    assert!(grep_err.contains("docs/radme.md"));
    assert!(grep_err.contains("Did you mean:"));
    assert!(grep_err.contains("docs/readme.md"));

    // 越界错误仍保留沙箱根绝对路径
    let esc_err = open_within_sandbox(&root_str, &base.join("..").join("escape.txt").to_string_lossy(), Some(4))
        .unwrap_err()["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(esc_err.contains("路径越界"));
    assert!(esc_err.contains("超出根目录"));

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn canonical_filename_and_unique_read_recovery_enforce_nfc_and_uniqueness() {
    assert_eq!(
        canonical_filename("cafe\u{0301}\u{202F}\u{2019}s.txt"),
        "caf\u{00E9} 's.txt"
    );
    assert_eq!(
        canonical_filename("a\u{00A0}\u{2018}b\u{2019}.txt"),
        "a 'b'.txt"
    );

    let base = std::env::temp_dir().join(format!("nexus-sb-canon-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).unwrap();
    let root_str = base.to_string_lossy().into_owned();

    // 跨平台排版字符（窄不换行空格 + 弯单引号）静默恢复；edit 不静默改读
    let typo_file = base.join("shot\u{202F}1\u{2019}s.txt");
    fs::write(&typo_file, "ok").unwrap();
    match open_read_target(&root_str, "shot 1's.txt", Some(1)) {
        Ok(ReadTarget::File { auto_matched, .. }) => assert!(auto_matched),
        other => panic!("期望跨平台 canonical 唯一静默恢复，实际: {other:?}"),
    }
    assert!(open_within_sandbox(&root_str, "shot 1's.txt", Some(2)).is_err());

    // NFD/NFC 文件名静默恢复（macOS APFS 本身做规范化无关查找会直接命中，跳过该分支）
    #[cfg(not(target_os = "macos"))]
    {
        let nfd_file = base.join("cafe\u{0301}.txt");
        fs::write(&nfd_file, "ok").unwrap();
        match open_read_target(&root_str, "caf\u{00E9}.txt", Some(3)) {
            Ok(ReadTarget::File { auto_matched, .. }) => assert!(auto_matched),
            other => panic!("期望 NFC 唯一静默恢复，实际: {other:?}"),
        }
        assert!(open_within_sandbox(&root_str, "caf\u{00E9}.txt", Some(4)).is_err());
    }

    // 越界父目录绝不触发 canonical 恢复
    let outside = std::env::temp_dir().join(format!("nexus-sb-canon-out-{}", std::process::id()));
    let _ = fs::remove_dir_all(&outside);
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret\u{202F}1.txt"), "no").unwrap();
    assert!(
        open_read_target(
            &root_str,
            &outside.join("secret 1.txt").to_string_lossy(),
            Some(5),
        )
        .is_err()
    );

    let _ = fs::remove_dir_all(&outside);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn missing_path_with_duplicated_root_dir_prefix_errors_and_prioritizes_stripped_path() {
    let parent = std::env::temp_dir().join(format!("nexus-sb-dup-root-{}", std::process::id()));
    let _ = fs::remove_dir_all(&parent);
    let base = parent.join("nexus-mcp-pr1");
    fs::create_dir_all(base.join("crates").join("hub")).unwrap();
    fs::write(base.join("AGENTS.md"), "# agents").unwrap();
    fs::write(base.join("crates").join("hub").join("Cargo.toml"), "[package]").unwrap();
    // 放入同名近似干扰项，确认去前缀精确路径稳居 Did you mean 第一条
    fs::write(base.join("nexus-mcp-pr1-notes.md"), "distractor").unwrap();
    let root_str = base.to_string_lossy().into_owned();

    // 1. read / edit 传入重复目标目录名前缀（含主控拼接后的绝对路径形态）：严禁静默裁剪，必须报错且首条推荐去前缀精确路径
    for input in [
        "nexus-mcp-pr1/AGENTS.md".to_string(),
        base.join("nexus-mcp-pr1").join("AGENTS.md").to_string_lossy().into_owned(),
    ] {
        let read_err = open_read_target(&root_str, &input, Some(1))
            .expect_err("不得静默裁剪重复根目录前缀")["error"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            read_err.contains("当前工作目标沙箱根已是 nexus-mcp-pr1"),
            "应注明当前工作目标沙箱根已是该目录: {read_err}"
        );
        assert!(
            read_err.contains("Did you mean:\n- AGENTS.md"),
            "去前缀后的精确相对路径必须排在 Did you mean 第一条: {read_err}"
        );

        let edit_err = open_within_sandbox(&root_str, &input, Some(2))
            .expect_err("edit 不得静默裁剪重复根目录前缀")["error"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            edit_err.contains("Did you mean:\n- AGENTS.md"),
            "edit 也应把去前缀路径排在第一条: {edit_err}"
        );
    }

    // 2. 目录参数（resolve_work_dir / resolve_search_dir）命中真实子目录时带末尾 `/` 排第一；指向普通文件时不误推为执行目录
    let cwd_err = resolve_work_dir(&root_str, "nexus-mcp-pr1/crates/hub", Some(3))
        .unwrap_err()["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        cwd_err.contains("当前工作目标沙箱根已是 nexus-mcp-pr1")
            && cwd_err.contains("Did you mean:\n- crates/hub/"),
        "目录去前缀建议应带 `/` 排第一: {cwd_err}"
    );
    let cwd_file_err = resolve_work_dir(&root_str, "nexus-mcp-pr1/AGENTS.md", Some(4))
        .unwrap_err()["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        !cwd_file_err.contains("- AGENTS.md"),
        "执行目录报错不应把普通文件推荐为目录: {cwd_file_err}"
    );

    // 3. Windows / macOS 忽略首段大小写；去前缀后目标不存在时不虚构建议
    #[cfg(any(windows, target_os = "macos"))]
    {
        let upper_err = open_read_target(&root_str, "NEXUS-MCP-PR1/crates/hub/Cargo.toml", Some(5))
            .unwrap_err()["error"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            upper_err.contains("Did you mean:\n- crates/hub/Cargo.toml"),
            "大小写不敏感平台应识别大写首段重复前缀: {upper_err}"
        );
    }
    let ghost_err = open_read_target(&root_str, "nexus-mcp-pr1/does-not-exist.rs", Some(6))
        .unwrap_err()["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        !ghost_err.contains("- does-not-exist.rs") && !ghost_err.contains("当前工作目标沙箱根已是"),
        "去前缀后仍不存在的路径绝不能塞进 Did you mean: {ghost_err}"
    );

    let _ = fs::remove_dir_all(&parent);
}

#[test]
fn missing_rs_or_ts_file_with_module_directory_suggests_both_entry_file_and_dir() {
    let base = std::env::temp_dir().join(format!("nexus-sb-moddir-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(base.join("src").join("sandbox")).unwrap();
    fs::write(base.join("src").join("sandbox").join("mod.rs"), "// mod").unwrap();
    // 放入多个同前缀干扰文件，确认不会把 mod.rs 与 sandbox/ 挤出前 3 条建议
    fs::write(base.join("src").join("sandbox_a.rs"), "").unwrap();
    fs::write(base.join("src").join("sandbox_b.rs"), "").unwrap();
    fs::write(base.join("src").join("sandbox_c.rs"), "").unwrap();

    fs::create_dir_all(base.join("web").join("panel")).unwrap();
    fs::write(base.join("web").join("panel").join("index.tsx"), "export {}").unwrap();

    fs::create_dir_all(base.join("src").join("no_entry")).unwrap();
    fs::write(base.join("src").join("no_entry").join("helper.rs"), "").unwrap();

    let root_str = base.to_string_lossy().into_owned();

    // 1. 缺失 src/sandbox.rs 而 src/sandbox/mod.rs 存在：read 与 edit 均同时列出 src/sandbox/mod.rs 与 src/sandbox/
    for err in [
        open_read_target(&root_str, "src/sandbox.rs", Some(1)).unwrap_err()["error"]
            .as_str()
            .unwrap()
            .to_string(),
        open_within_sandbox(&root_str, "src/sandbox.rs", Some(2)).unwrap_err()["error"]
            .as_str()
            .unwrap()
            .to_string(),
    ] {
        assert!(
            err.contains("- src/sandbox/mod.rs") && err.contains("- src/sandbox/"),
            "拆目录后的 .rs 模块应同时提示 mod.rs 与目录:\n{err}"
        );
    }

    // 2. 缺失 web/panel.ts 而 web/panel/index.tsx 存在：同时列出 web/panel/index.tsx 与 web/panel/
    let ts_err = open_read_target(&root_str, "web/panel.ts", Some(3))
        .unwrap_err()["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        ts_err.contains("- web/panel/index.tsx") && ts_err.contains("- web/panel/"),
        "拆目录后的 .ts 模块应同时提示 index.{{ts,tsx,mjs,js}} 与目录:\n{ts_err}"
    );

    // 3. 同名目录存在但内部无 mod.rs 时，仅提示目录，不虚构 mod.rs
    let plain_dir_err = open_read_target(&root_str, "src/no_entry.rs", Some(4))
        .unwrap_err()["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        plain_dir_err.contains("- src/no_entry/") && !plain_dir_err.contains("no_entry/mod.rs"),
        "无 mod.rs 时不得虚构入口文件:\n{plain_dir_err}"
    );

    let _ = fs::remove_dir_all(&base);
}
