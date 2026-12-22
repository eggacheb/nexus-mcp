use std::fs;
use std::path::PathBuf;
use std::thread;

use serde_json::json;

use crate::{file_lock, handle_request};

use super::{cleanup, edit_request_line, make_escape_paths, temp_root, write_request_line};

#[test]
fn write_op_creates_overwrites_and_preserves_line_endings_exactly() {
    let root = temp_root("write-basic");
    let file = root.join("crlf.txt");
    let first = handle_request(&write_request_line(&root, &file, "第一行\r\nsecond\r\n"));
    assert_eq!(first["ok"], json!(true));
    assert_eq!(first["bytes_written"], json!("第一行\r\nsecond\r\n".len()));
    assert_eq!(fs::read(&file).unwrap(), "第一行\r\nsecond\r\n".as_bytes());

    let overwrite = handle_request(&write_request_line(&root, &file, "only"));
    assert_eq!(overwrite["ok"], json!(true));
    assert_eq!(fs::read(&file).unwrap(), b"only");
    cleanup(&root);
}

#[test]
fn write_op_auto_creates_missing_parent_dirs_within_sandbox() {
    let root = temp_root("write-parent");
    let target = root.join("no-such-dir").join("deep").join("child.txt");
    let response = handle_request(&write_request_line(&root, &target, "nested-ok"));
    assert_eq!(response["ok"], json!(true), "响应: {response}");
    assert_eq!(response["bytes_written"], json!("nested-ok".len()));
    assert_eq!(fs::read_to_string(&target).unwrap(), "nested-ok");
    cleanup(&root);
}

#[test]
fn write_op_rejects_parent_component_that_is_existing_file() {
    let root = temp_root("write-parent-file");
    let blocker = root.join("blocker.txt");
    fs::write(&blocker, "keep-me").unwrap();
    let target = blocker.join("sub").join("child.txt");
    let response = handle_request(&write_request_line(&root, &target, "x"));
    assert_eq!(response["ok"], json!(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("文件") || error.contains("目录"), "实际: {error}");
    assert_eq!(fs::read_to_string(&blocker).unwrap(), "keep-me");
    cleanup(&root);
}

#[test]
fn write_op_rejects_nested_missing_dir_under_escape_symlink() {
    let root = temp_root("write-link-nested");
    let outside = temp_root("write-link-nested-out");
    let Some((_, write_path)) = make_escape_paths(&root, &outside) else {
        eprintln!("跳过：造不出逃逸链接（无特权且 junction 失败）");
        cleanup(&root);
        cleanup(&outside);
        return;
    };
    let parent_link = write_path.parent().unwrap();
    // 只有当逃逸入口是目录链接（如 junction）时才构造嵌套缺失子目录
    if parent_link != root {
        let nested = parent_link.join("should-not-create").join("deep.txt");
        let response = handle_request(&write_request_line(&root, &nested, "x"));
        assert_eq!(response["ok"], json!(false));
        let error = response["error"].as_str().unwrap();
        assert!(error.contains("越界"), "实际: {error}");
        assert!(!outside.join("should-not-create").exists());
    }
    cleanup(&root);
    cleanup(&outside);
}

#[test]
fn write_op_rejects_root_itself() {
    let root = temp_root("write-root");
    let response = handle_request(&write_request_line(&root, &root, "x"));
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("根目录"));
    // 带尾部分隔符的同义写法同样拒绝
    let with_slash = PathBuf::from(format!("{}{}", root.to_string_lossy(), std::path::MAIN_SEPARATOR));
    let response = handle_request(&write_request_line(&root, &with_slash, "x"));
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("根目录"));
    cleanup(&root);
}

#[test]
fn write_op_rejects_existing_directory_target() {
    let root = temp_root("write-dir");
    fs::create_dir_all(root.join("docs")).unwrap();
    let response = handle_request(&write_request_line(&root, &root.join("docs"), "x"));
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("目录"));
    cleanup(&root);
}

#[test]
fn write_op_rejects_dotdot_escape_and_names_the_path() {
    let root = temp_root("write-dotdot");
    let outside = root.join("..").join("write-escape-payload.txt");
    let response = handle_request(&write_request_line(&root, &outside, "x"));
    assert_eq!(response["ok"], json!(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("越界"), "实际: {error}");
    assert!(error.contains("write-escape-payload.txt"), "实际: {error}");
    assert!(!root.join("..").join("write-escape-payload.txt").exists());
    cleanup(&root);
}

#[test]
fn write_op_rejects_symlink_escape_and_names_the_path() {
    let root = temp_root("write-link");
    let outside = temp_root("write-link-out");
    fs::write(outside.join("target.txt"), "secret").unwrap();
    let Some((_, write_path)) = make_escape_paths(&root, &outside) else {
        eprintln!("跳过：造不出逃逸链接（无特权且 junction 失败）");
        cleanup(&root);
        cleanup(&outside);
        return;
    };
    let response = handle_request(&write_request_line(&root, &write_path, "x"));
    assert_eq!(response["ok"], json!(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("越界"), "实际: {error}");
    assert!(error.contains("leak"), "实际: {error}");
    cleanup(&root);
    cleanup(&outside);
}

#[test]
fn write_op_rejects_dangling_symlink_instead_of_writing_through() {
    let root = temp_root("write-dangling");
    // Windows 文件符号链接需要特权；没有就跳过（junction 只能指目录，造不出悬空文件链接）
    #[cfg(windows)]
    {
        use std::os::windows::fs::symlink_file;
        let link = root.join("dangling.md");
        if symlink_file(root.join("gone.txt"), &link).is_err() {
            eprintln!("跳过：无符号链接特权");
            cleanup(&root);
            return;
        }
        let response = handle_request(&write_request_line(&root, &link, "x"));
        assert_eq!(response["ok"], json!(false));
        assert!(response["error"].as_str().unwrap().contains("符号链接"));
        assert!(!root.join("gone.txt").exists());
    }
    #[cfg(not(windows))]
    {
        let link = root.join("dangling.md");
        std::os::unix::fs::symlink(root.join("gone.txt"), &link).unwrap();
        let response = handle_request(&write_request_line(&root, &link, "x"));
        assert_eq!(response["ok"], json!(false));
        assert!(response["error"].as_str().unwrap().contains("符号链接"));
        assert!(!root.join("gone.txt").exists());
    }
    cleanup(&root);
}

#[test]
fn read_write_ops_missing_fields_give_readable_errors() {
    let response = handle_request(r#"{"id":11,"op":"read"}"#);
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("read 请求字段有误"));

    let response = handle_request(r#"{"id":12,"op":"write"}"#);
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("write 请求字段有误"));
}

// ---------- edit op 测试 ----------

#[test]
fn edit_op_replaces_unique_match_and_reports_location() {
    let root = temp_root("edit-unique");
    let file = root.join("u.txt");
    fs::write(&file, "alpha\nbeta\ngamma\n").unwrap();
    let response = handle_request(&edit_request_line(&root, &file, "beta", "BETA", false));
    assert_eq!(response["ok"], json!(true), "实际: {response}");
    assert_eq!(response["replacements"], json!(1));
    assert_eq!(response["start_line"], json!(2));
    assert_eq!(response["end_line"], json!(2));
    assert_eq!(fs::read(&file).unwrap(), b"alpha\nBETA\ngamma\n");
    cleanup(&root);
}

#[test]
fn edit_op_reports_count_for_ambiguous_match_and_keeps_file() {
    let root = temp_root("edit-multi");
    let file = root.join("m.txt");
    fs::write(&file, "x\nx\nx\n").unwrap();
    let response = handle_request(&edit_request_line(&root, &file, "x", "y", false));
    assert_eq!(response["ok"], json!(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("匹配到 3 处"), "实际: {error}");
    assert!(error.contains("第 1、2、3 行"), "实际: {error}");
    assert_eq!(fs::read(&file).unwrap(), b"x\nx\nx\n");

    // replace_all 放行并报数量
    let response = handle_request(&edit_request_line(&root, &file, "x", "y", true));
    assert_eq!(response["ok"], json!(true), "实际: {response}");
    assert_eq!(response["replacements"], json!(3));
    assert_eq!(fs::read(&file).unwrap(), b"y\ny\ny\n");
    cleanup(&root);
}

#[test]
fn edit_op_rejects_empty_old_string_and_missing_file() {
    let root = temp_root("edit-guard");
    let file = root.join("g.txt");
    fs::write(&file, "keep\n").unwrap();
    let response = handle_request(&edit_request_line(&root, &file, "", "x", false));
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("old_string"));
    assert_eq!(fs::read(&file).unwrap(), b"keep\n");

    let missing = handle_request(&edit_request_line(
        &root,
        &root.join("ghost.txt"),
        "a",
        "b",
        false,
    ));
    assert_eq!(missing["ok"], json!(false));
    assert!(missing["error"].as_str().unwrap().contains("不存在"));

    let response = handle_request(r#"{"id":14,"op":"edit"}"#);
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("edit 请求字段有误"));
    cleanup(&root);
}

#[test]
fn edit_op_preserves_crlf_and_mixed_endings() {
    let root = temp_root("edit-endings");
    let file = root.join("e.txt");
    fs::write(&file, "one\r\ntwo\nthree\r\n").unwrap();
    let response = handle_request(&edit_request_line(&root, &file, "two", "TWO", false));
    assert_eq!(response["ok"], json!(true), "实际: {response}");
    assert_eq!(fs::read(&file).unwrap(), "one\r\nTWO\nthree\r\n".as_bytes());

    // 完全匹配不到时给缩进/空白差异提示
    let response = handle_request(&edit_request_line(&root, &file, "nope", "x", false));
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("缩进"));
    cleanup(&root);
}

#[test]
fn edit_op_bom_loop_nul_guard_and_large_file_miss_hint() {
    let root = temp_root("edit-v2");

    // 1. 首行带 UTF-8 BOM + 混合 CRLF/LF：按 read 剥离后的首行原文编辑，保留单个 BOM 与原行尾
    let bom_file = root.join("bom-mixed.txt");
    let mut initial = Vec::from(&b"\xEF\xBB\xBF"[..]);
    initial.extend_from_slice(b"first\r\nsecond\nthird\r\n");
    fs::write(&bom_file, &initial).unwrap();
    let res = handle_request(&edit_request_line(&root, &bom_file, "first", "FIRST", false));
    assert_eq!(res["ok"], json!(true), "实际: {res}");
    assert_eq!(res["start_line"], json!(1));
    assert_eq!(res["end_line"], json!(1));
    assert_eq!(fs::read(&bom_file).unwrap(), b"\xEF\xBB\xBFFIRST\r\nsecond\nthird\r\n");

    // endings_only 在首行带 BOM 时同样生效且保留 BOM
    let end_res = handle_request(&edit_request_line(
        &root,
        &bom_file,
        "FIRST\r\n",
        "FIRST\n",
        false,
    ));
    assert_eq!(end_res["ok"], json!(true), "实际: {end_res}");
    assert_eq!(fs::read(&bom_file).unwrap(), b"\xEF\xBB\xBFFIRST\nsecond\nthird\r\n");

    // 零字节变动（把已带 BOM 文件的首行替成 \uFEFF + 原文）不误报成功；连续多个前导 \uFEFF 折叠为单个 BOM
    let noop_res = handle_request(&edit_request_line(
        &root,
        &bom_file,
        "FIRST",
        "\u{FEFF}FIRST",
        false,
    ));
    assert_eq!(noop_res["ok"], json!(false));

    let multi_bom_res = handle_request(&edit_request_line(
        &root,
        &bom_file,
        "FIRST",
        "\u{FEFF}\u{FEFF}SECOND",
        false,
    ));
    assert_eq!(multi_bom_res["ok"], json!(true), "实际: {multi_bom_res}");
    assert_eq!(fs::read(&bom_file).unwrap(), b"\xEF\xBB\xBFSECOND\nsecond\nthird\r\n");

    // \u{FEFF}\nfoo\n 行号与 read 对齐（第 2 行）
    let bom_nl = root.join("bom-nl.txt");
    fs::write(&bom_nl, b"\xEF\xBB\xBF\nfoo\n").unwrap();
    let nl_res = handle_request(&edit_request_line(&root, &bom_nl, "foo", "bar", false));
    assert_eq!(nl_res["ok"], json!(true), "实际: {nl_res}");
    assert_eq!(nl_res["start_line"], json!(2));
    assert_eq!(fs::read(&bom_nl).unwrap(), b"\xEF\xBB\xBF\nbar\n");

    // 非 BOM 文件第 2 行含 \uFEFF，编辑后不误给文件头加 BOM
    let inner_bom = root.join("inner-bom.txt");
    fs::write(&inner_bom, "head\n\u{FEFF}body\n").unwrap();
    let inner_res = handle_request(&edit_request_line(&root, &inner_bom, "head", "HEAD", false));
    assert_eq!(inner_res["ok"], json!(true));
    assert_eq!(fs::read(&inner_bom).unwrap(), "HEAD\n\u{FEFF}body\n".as_bytes());

    // 2. NUL 字节二进制拦截，不修改原文件
    let nul_file = root.join("bin.dat");
    fs::write(&nul_file, b"abc\x00def").unwrap();
    let nul_res = handle_request(&edit_request_line(&root, &nul_file, "abc", "xyz", false));
    assert_eq!(nul_res["ok"], json!(false));
    let nul_err = nul_res["error"].as_str().unwrap();
    assert!(nul_err.contains("NUL") || nul_err.contains("二进制"), "实际: {nul_err}");
    assert_eq!(fs::read(&nul_file).unwrap(), b"abc\x00def");

    // 3. > 1 MiB 大文件未命中时跳过 miss_hint 并提示用 grep
    let huge = root.join("huge.txt");
    let line = "const needle = 12345;\n";
    let mut big_buf = String::with_capacity(1_100_000);
    big_buf.push_str(line);
    while big_buf.len() <= 1_048_576 {
        big_buf.push_str("padding_line_0123456789_abcdefghijklmnopqrstuvwxyz\n");
    }
    fs::write(&huge, &big_buf).unwrap();
    let big_miss = handle_request(&edit_request_line(
        &root,
        &huge,
        "const needle = 99999;",
        "const needle = 12345;",
        false,
    ));
    assert_eq!(big_miss["ok"], json!(false));
    let big_err = big_miss["error"].as_str().unwrap();
    assert!(big_err.contains("grep"), "实际: {big_err}");
    assert!(!big_err.contains("最接近的原文"), "大文件应跳过 miss_hint 扫描: {big_err}");

    cleanup(&root);
}

// ---------- 多路并发、双车道与按文件写锁测试 ----------

#[test]
fn concurrent_edits_same_file_do_not_lose_updates() {
    let root = temp_root("concurrent-edit-lock");
    let file = root.join("shared.txt");
    let initial = (0..12)
        .map(|i| format!("slot-{i}: before"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&file, &initial).unwrap();

    let handles: Vec<_> = (0..12)
        .map(|i| {
            let root = root.clone();
            let file = file.clone();
            thread::spawn(move || {
                handle_request(&edit_request_line(
                    &root,
                    &file,
                    &format!("slot-{i}: before"),
                    &format!("slot-{i}: after"),
                    false,
                ))
            })
        })
        .collect();

    for (i, h) in handles.into_iter().enumerate() {
        let resp = h.join().unwrap();
        assert_eq!(resp["ok"], json!(true), "第 {i} 个并发 edit 失败: {resp}");
    }
    let final_text = fs::read_to_string(&file).unwrap();
    for i in 0..12 {
        assert!(
            final_text.contains(&format!("slot-{i}: after")),
            "并发编辑丢失第 {i} 行改动:\n{final_text}"
        );
    }
    let canonical_file = fs::canonicalize(&file).unwrap();
    assert!(
        !file_lock::table().contains(&canonical_file),
        "锁释放后条目应自动清理"
    );
    cleanup(&root);
}

#[test]
fn ticket04_edit_multi_hunk_atomic_crlf_overlap_and_validation() {
    let root = temp_root("edit-multi-hunk");
    let file = root.join("multi.txt");
    let orig = "alpha = 1\r\nbeta = 2\r\ngamma = 3\r\ndup = x\r\ndup = x\r\n";
    fs::write(&file, orig).unwrap();

    let send = |body: serde_json::Value| -> serde_json::Value {
        handle_request(&serde_json::to_string(&body).unwrap())
    };
    let root_s = root.to_string_lossy().into_owned();
    let file_s = file.to_string_lossy().into_owned();

    // 1. 正常多段原子替换（含 replace_all: true）且保留原文件 CRLF
    let ok = send(json!({
        "id": 1,
        "op": "edit",
        "root": root_s,
        "path": file_s,
        "edits": [
            { "old_string": "alpha = 1", "new_string": "alpha = 10\nalpha_extra = 11" },
            { "old_string": "dup = x", "new_string": "dup = y", "replace_all": true }
        ]
    }));
    assert_eq!(ok["ok"], json!(true), "多段编辑应成功: {ok}");
    assert_eq!(ok["hunks_applied"], json!(2));
    assert_eq!(ok["replacements"], json!(3));
    let after = fs::read_to_string(&file).unwrap();
    assert_eq!(
        after,
        "alpha = 10\r\nalpha_extra = 11\r\nbeta = 2\r\ngamma = 3\r\ndup = y\r\ndup = y\r\n"
    );

    // 2. 区间重叠（含两条相同 old_string 命中同一区间）整批报错且不修改磁盘文件
    let snapshot_before_err = fs::read(&file).unwrap();
    let overlap = send(json!({
        "id": 2,
        "op": "edit",
        "root": root_s,
        "path": file_s,
        "edits": [
            { "old_string": "beta = 2\ngamma = 3", "new_string": "beta = 20\ngamma = 30" },
            { "old_string": "gamma = 3", "new_string": "gamma = 99" }
        ]
    }));
    assert_eq!(overlap["ok"], json!(false));
    let overlap_err = overlap["error"].as_str().unwrap();
    assert!(
        overlap_err.contains("区间重叠") && overlap_err.contains("edits[0]") && overlap_err.contains("edits[1]"),
        "区间重叠应标明冲突序号: {overlap_err}"
    );
    assert_eq!(fs::read(&file).unwrap(), snapshot_before_err);

    // 3. 任一段未命中或非唯一（未设 replace_all）整批报错且不修改磁盘文件
    let partial_miss = send(json!({
        "id": 3,
        "op": "edit",
        "root": root_s,
        "path": file_s,
        "edits": [
            { "old_string": "beta = 2", "new_string": "beta = 22" },
            { "old_string": "not_found_anywhere", "new_string": "zzz" }
        ]
    }));
    assert_eq!(partial_miss["ok"], json!(false));
    assert!(partial_miss["error"].as_str().unwrap().contains("edits[1]"));
    assert_eq!(fs::read(&file).unwrap(), snapshot_before_err);

    let partial_ambig = send(json!({
        "id": 4,
        "op": "edit",
        "root": root_s,
        "path": file_s,
        "edits": [
            { "old_string": "beta = 2", "new_string": "beta = 22" },
            { "old_string": "dup = y", "new_string": "dup = z" }
        ]
    }));
    assert_eq!(partial_ambig["ok"], json!(false));
    assert!(partial_ambig["error"].as_str().unwrap().contains("edits[1]"));
    assert_eq!(fs::read(&file).unwrap(), snapshot_before_err);

    // 4. 参数互斥、edits: []、EditHunk 未知键拦截
    let conflict = send(json!({
        "id": 5,
        "op": "edit",
        "root": root_s,
        "path": file_s,
        "old_string": "beta = 2",
        "new_string": "beta = 22",
        "edits": [{ "old_string": "gamma = 3", "new_string": "gamma = 33" }]
    }));
    assert_eq!(conflict["ok"], json!(false));
    assert!(conflict["error"].as_str().unwrap().contains("互斥"));

    let conflict_ra = send(json!({
        "id": 6,
        "op": "edit",
        "root": root_s,
        "path": file_s,
        "replace_all": false,
        "edits": [{ "old_string": "gamma = 3", "new_string": "gamma = 33" }]
    }));
    assert_eq!(conflict_ra["ok"], json!(false));
    assert!(conflict_ra["error"].as_str().unwrap().contains("互斥"));

    let empty_edits = send(json!({
        "id": 7,
        "op": "edit",
        "root": root_s,
        "path": file_s,
        "edits": []
    }));
    assert_eq!(empty_edits["ok"], json!(false));

    let unknown_hunk_key = send(json!({
        "id": 8,
        "op": "edit",
        "root": root_s,
        "path": file_s,
        "edits": [{ "old_string": "gamma = 3", "new_string": "gamma = 33", "bogus": 1 }]
    }));
    assert_eq!(unknown_hunk_key["ok"], json!(false));
    assert_eq!(fs::read(&file).unwrap(), snapshot_before_err);

    cleanup(&root);
}

#[test]
fn edit_multimatch_preview_includes_preceding_context_outer_fn_and_head_tail_sampling() {
    let root = temp_root("edit-multimatch-headtail");
    let file = root.join("suite_tests.rs");
    let mut blocks = Vec::new();
    for i in 1..=7 {
        blocks.push(format!(
            "#[test]\nfn test_case_{i}() {{\n    let setup = {i};\n    let marker = \"case_tag_{i}\";\n\n    assert_eq!(setup, {i});\n    cleanup(&root);\n}}\n"
        ));
    }
    fs::write(&file, blocks.join("\n")).unwrap();

    // 单段模式命中 7 处（> 5）：应展示前 3 处 + 最后 2 处，且每处携带上方非空前置上下文与最近外层函数签名
    let single_resp = handle_request(&edit_request_line(
        &root,
        &file,
        "    cleanup(&root);",
        "    cleanup_after(&root);",
        false,
    ));
    assert_eq!(single_resp["ok"], json!(false));
    let single_err = single_resp["error"].as_str().unwrap();
    assert!(single_err.contains("匹配到 7 处"), "实际: {single_err}");
    for expected in [
        "fn test_case_1()",
        "case_tag_1",
        "fn test_case_2()",
        "case_tag_2",
        "fn test_case_3()",
        "case_tag_3",
        "fn test_case_6()",
        "case_tag_6",
        "fn test_case_7()",
        "case_tag_7",
    ] {
        assert!(
            single_err.contains(expected),
            "单段多匹配预览应包含头 3 尾 2 的函数签名与非空前置上下文 ({expected}):\n{single_err}"
        );
    }
    assert!(
        !single_err.contains("case_tag_4") && !single_err.contains("case_tag_5"),
        "超过 5 处时中间第 4、5 处应被头尾采样折叠:\n{single_err}"
    );

    // 多段 edits[i] 模式共享同一套头尾采样与前置上下文预览
    let multi_resp = handle_request(
        &json!({
            "id": 2,
            "op": "edit",
            "root": root.to_string_lossy(),
            "path": file.to_string_lossy(),
            "edits": [
                { "old_string": "    cleanup(&root);", "new_string": "    cleanup_after(&root);" }
            ]
        })
        .to_string(),
    );
    assert_eq!(multi_resp["ok"], json!(false));
    let multi_err = multi_resp["error"].as_str().unwrap();
    assert!(
        multi_err.contains("fn test_case_1()")
            && multi_err.contains("fn test_case_7()")
            && multi_err.contains("case_tag_7")
            && !multi_err.contains("case_tag_4"),
        "多段 edits 多匹配预览也应包含头 3 尾 2 与外层函数签名:\n{multi_err}"
    );

    cleanup(&root);
}
