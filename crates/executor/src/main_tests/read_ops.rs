use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use crate::handle_request;

use super::{cleanup, edit_request_line, make_escape_paths, read_request_line, temp_root};

#[test]
fn read_op_returns_numbered_lines_matching_real_positions() {
    let root = temp_root("read-numbered");
    fs::write(root.join("n.txt"), "l1\nl2\nl3\n").unwrap();
    let response = handle_request(&read_request_line(
        &root,
        &root.join("n.txt"),
        None,
        None,
        64 * 1024,
    ));
    assert_eq!(response["ok"], json!(true));
    assert_eq!(response["total_lines"], json!(3));
    assert_eq!(response["start_line"], json!(1));
    assert_eq!(response["end_line"], json!(3));
    let content = response["content"].as_str().unwrap();
    assert!(content.contains("     1\tl1"), "实际: {content}");
    assert!(content.contains("     2\tl2"));
    assert!(content.contains("     3\tl3"));
    cleanup(&root);
}

#[test]
fn read_op_offset_limit_slice_keeps_real_line_numbers() {
    let root = temp_root("read-slice");
    let lines: Vec<String> = (1..=10).map(|i| format!("第{i}行")).collect();
    let file = root.join("s.txt");
    fs::write(&file, format!("{}\n", lines.join("\n"))).unwrap();
    let response = handle_request(&read_request_line(&root, &file, Some(4), Some(3), 64 * 1024));
    assert_eq!(response["ok"], json!(true));
    assert_eq!(response["start_line"], json!(4));
    assert_eq!(response["end_line"], json!(6));
    let content = response["content"].as_str().unwrap();
    assert!(content.contains("     4\t第4行"));
    assert!(content.contains("     6\t第6行"));
    assert!(!content.contains("第3行"));
    assert!(!content.contains("第7行"));
    cleanup(&root);
}

#[test]
fn read_op_offset_beyond_eof_falls_back_to_tail_lines() {
    let root = temp_root("read-eof");
    let file = root.join("t.txt");
    fs::write(&file, "一\n二\n三\n").unwrap();
    let partial = handle_request(&read_request_line(&root, &file, Some(2), Some(50), 64 * 1024));
    assert_eq!(partial["ok"], json!(true));
    assert_eq!(partial["start_line"], json!(2));
    assert_eq!(partial["end_line"], json!(3));
    assert!(partial["content"].as_str().unwrap().contains("     3\t三"));

    // 3 行文件传 offset=99：自动回退从第 1 行读到第 3 行
    let beyond = handle_request(&read_request_line(&root, &file, Some(99), None, 64 * 1024));
    assert_eq!(beyond["ok"], json!(true));
    assert_eq!(beyond["start_line"], json!(1));
    assert_eq!(beyond["end_line"], json!(3));
    assert_eq!(beyond["offset_fallback_from"], json!(99));
    assert!(beyond["content"].as_str().unwrap().contains("     3\t三"));

    // 150 行文件传 offset=999：默认回退末尾 100 行（51..=150）；传 limit=10 回退末尾 10 行
    let big = root.join("many.txt");
    let lines: Vec<String> = (1..=150).map(|i| format!("row-{i}")).collect();
    fs::write(&big, format!("{}\n", lines.join("\n"))).unwrap();
    let tail100 = handle_request(&read_request_line(&root, &big, Some(999), None, 64 * 1024));
    assert_eq!(tail100["ok"], json!(true));
    assert_eq!(tail100["start_line"], json!(51));
    assert_eq!(tail100["end_line"], json!(150));
    assert_eq!(tail100["offset_fallback_from"], json!(999));

    let tail10 = handle_request(&read_request_line(&root, &big, Some(999), Some(10), 64 * 1024));
    assert_eq!(tail10["ok"], json!(true));
    assert_eq!(tail10["start_line"], json!(141));
    assert_eq!(tail10["end_line"], json!(150));
    assert_eq!(tail10["offset_fallback_from"], json!(999));

    let empty_path = root.join("empty.txt");
    fs::write(&empty_path, "").unwrap();
    let empty = handle_request(&read_request_line(&root, &empty_path, None, None, 64 * 1024));
    assert_eq!(empty["ok"], json!(true));
    assert_eq!(empty["total_lines"], json!(0));
    cleanup(&root);
}

#[test]
fn read_op_line_cap_stops_at_limit_and_byte_cap_marks_omitted() {
    let root = temp_root("read-cap");
    let file = root.join("big.txt");
    let lines: Vec<String> = (1..=2100).map(|i| format!("line-{i}")).collect();
    fs::write(&file, format!("{}\n", lines.join("\n"))).unwrap();
    let response = handle_request(&read_request_line(&root, &file, None, None, 64 * 1024));
    assert_eq!(response["ok"], json!(true));
    assert_eq!(response["total_lines"], json!(2100));
    assert_eq!(response["end_line"], json!(2000));
    let content = response["content"].as_str().unwrap();
    assert!(content.contains("2000\tline-2000"));
    assert!(!content.contains("line-2001"));

    let byte_capped =
        handle_request(&read_request_line(&root, &file, None, Some(50), 200));
    assert_eq!(byte_capped["ok"], json!(true));
    assert!(byte_capped["omitted_lines"].as_u64().unwrap() > 0);
    let capped_content = byte_capped["content"].as_str().unwrap();
    assert!(!capped_content.contains('\u{FFFD}'));
    // 行号前缀与换行也计入预算，总输出不超过上限
    assert!(capped_content.len() <= 200, "实际 {} 字节", capped_content.len());
    cleanup(&root);
}

#[test]
fn read_op_rejects_non_utf8_with_readable_error() {
    let root = temp_root("read-utf8");
    let file = root.join("non-utf8.dat");
    fs::write(&file, [0xFFu8, 0xFE, 0x41, 0x9A]).unwrap();
    let response = handle_request(&read_request_line(&root, &file, None, None, 64 * 1024));
    assert_eq!(response["ok"], json!(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("UTF-8"), "实际: {error}");
    assert!(!error.contains('\u{FFFD}'));
    cleanup(&root);
}

#[test]
fn read_op_rejects_nul_binary_even_if_valid_utf8() {
    let root = temp_root("read-nul");
    let file = root.join("has-nul.bin");
    fs::write(&file, b"hello\x00world").unwrap();
    let response = handle_request(&read_request_line(&root, &file, None, None, 64 * 1024));
    assert_eq!(response["ok"], json!(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("二进制") || error.contains("NUL"), "实际: {error}");
    assert!(error.contains("UTF-8"), "实际: {error}");
    cleanup(&root);
}

#[test]
fn read_op_strips_single_leading_utf8_bom_and_keeps_inner_bom() {
    let root = temp_root("read-bom");
    // 首行单个前导 BOM 剥离，第 2 行行内 BOM 保留
    let file = root.join("bom.txt");
    let mut bytes = Vec::from(&b"\xEF\xBB\xBF"[..]);
    bytes.extend_from_slice("first\n\u{FEFF}second\n".as_bytes());
    fs::write(&file, bytes).unwrap();
    let response = handle_request(&read_request_line(&root, &file, None, None, 64 * 1024));
    assert_eq!(response["ok"], json!(true));
    assert_eq!(response["total_lines"], json!(2));
    let content = response["content"].as_str().unwrap();
    assert!(content.starts_with("     1\tfirst\n"), "实际: {content:?}");
    assert!(content.contains("     2\t\u{FEFF}second"), "实际: {content:?}");

    // 纯 3 字节 BOM 视作 0 行空文件
    let only_bom = root.join("only-bom.txt");
    fs::write(&only_bom, b"\xEF\xBB\xBF").unwrap();
    let empty_resp = handle_request(&read_request_line(&root, &only_bom, None, None, 64 * 1024));
    assert_eq!(empty_resp["ok"], json!(true));
    assert_eq!(empty_resp["total_lines"], json!(0));

    // \u{FEFF}\nfoo -> 第 1 行为空，第 2 行为 foo（与 edit 行号一致）
    let bom_nl = root.join("bom-nl.txt");
    fs::write(&bom_nl, b"\xEF\xBB\xBF\nfoo\n").unwrap();
    let nl_resp = handle_request(&read_request_line(&root, &bom_nl, None, None, 64 * 1024));
    assert_eq!(nl_resp["ok"], json!(true));
    assert_eq!(nl_resp["total_lines"], json!(2));
    assert!(nl_resp["content"].as_str().unwrap().contains("     2\tfoo"));
    cleanup(&root);
}

#[test]
fn read_op_oversized_single_line_excerpt_and_normal_long_line() {
    let root = temp_root("read-oversized");
    // 1. 普通长行（5000 字符 < 64 KiB）完整返回，不截断
    let normal = root.join("normal-long.txt");
    let long_5k = "x".repeat(5_000);
    fs::write(&normal, format!("{long_5k}\n")).unwrap();
    let normal_resp = handle_request(&read_request_line(&root, &normal, None, None, 64 * 1024));
    assert_eq!(normal_resp["ok"], json!(true));
    assert_eq!(normal_resp["truncated_line_bytes"], json!(0));
    assert!(normal_resp["content"].as_str().unwrap().contains(&long_5k));

    // 2. 超大单行位于中间行（第 2 行 > 64 KiB）：停在第 1 行并标注 oversized_next_line=2
    let mid = root.join("mid-oversized.txt");
    let huge = "a".repeat(70_000);
    fs::write(&mid, format!("header\n{huge}\nfooter\n")).unwrap();
    let mid_resp = handle_request(&read_request_line(&root, &mid, None, None, 64 * 1024));
    assert_eq!(mid_resp["ok"], json!(true));
    assert_eq!(mid_resp["start_line"], json!(1));
    assert_eq!(mid_resp["end_line"], json!(1));
    assert_eq!(mid_resp["oversized_next_line"], json!(2));

    // 3. 超大单行位于首行（offset=2）：摘录前 2000 字符，报告原始字节数与省略字节数
    let head_resp = handle_request(&read_request_line(&root, &mid, Some(2), None, 64 * 1024));
    assert_eq!(head_resp["ok"], json!(true));
    assert_eq!(head_resp["start_line"], json!(2));
    assert_eq!(head_resp["end_line"], json!(2));
    assert_eq!(head_resp["oversized_line_bytes"], json!(70_000));
    assert_eq!(head_resp["truncated_line_bytes"], json!(68_000));
    let excerpt = head_resp["content"].as_str().unwrap();
    assert_eq!(excerpt, format!("     2\t{}", "a".repeat(2_000)));

    // 4. 多字节 UTF-8 超大单行受 max_output_bytes 双上限钳制，不产生乱码
    let utf8_file = root.join("cn-huge.txt");
    let cn_line = "汉".repeat(3_000); // 9000 字节
    fs::write(&utf8_file, format!("{cn_line}\n")).unwrap();
    let clamped = handle_request(&read_request_line(&root, &utf8_file, Some(1), None, 200));
    assert_eq!(clamped["ok"], json!(true));
    let clamped_content = clamped["content"].as_str().unwrap();
    assert!(clamped_content.len() <= 200, "实际 {} 字节", clamped_content.len());
    assert!(!clamped_content.contains('\u{FFFD}'));
    assert_eq!(clamped["oversized_line_bytes"], json!(9_000));
    assert!(clamped["truncated_line_bytes"].as_u64().unwrap() > 8_800);

    // 5. 越界回退与超大单行同时发生：同时保留 offset_fallback_from 与 oversized_next_line
    let combo = handle_request(&read_request_line(&root, &mid, Some(99), None, 64 * 1024));
    assert_eq!(combo["ok"], json!(true));
    assert_eq!(combo["offset_fallback_from"], json!(99));
    assert_eq!(combo["end_line"], json!(1));
    assert_eq!(combo["oversized_next_line"], json!(2));
    cleanup(&root);
}

#[test]
fn read_op_missing_file_is_clean_error_and_directory_lists_entries() {
    let root = temp_root("read-missing");
    let missing = handle_request(&read_request_line(
        &root,
        &root.join("ghost.txt"),
        None,
        None,
        64 * 1024,
    ));
    assert_eq!(missing["ok"], json!(false));
    assert!(missing["error"].as_str().unwrap().contains("不存在"));

    // 空目录返回 0 项，不报错
    let empty_dir = handle_request(&read_request_line(&root, &root, None, None, 64 * 1024));
    assert_eq!(empty_dir["ok"], json!(true), "实际: {empty_dir}");
    assert_eq!(empty_dir["kind"], json!("directory"));
    assert_eq!(empty_dir["total_entries"], json!(0));
    assert_eq!(empty_dir["start_entry"], json!(0));
    assert_eq!(empty_dir["end_entry"], json!(0));
    assert_eq!(empty_dir["entries"], json!([]));
    cleanup(&root);
}

#[test]
fn read_op_directory_sorts_paginates_filters_escapes_and_rejects_negative_offset() {
    let root = temp_root("read-dir-sort");
    let outside = temp_root("read-dir-out");
    fs::write(outside.join("secret.txt"), "secret").unwrap();

    fs::create_dir(root.join("Zebra")).unwrap();
    fs::create_dir(root.join("alpha")).unwrap();
    fs::create_dir(root.join(".scratch")).unwrap();
    fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
    fs::write(root.join("ignored.txt"), "still-visible").unwrap();
    fs::write(root.join("Beta.txt"), "b").unwrap();
    fs::write(root.join("a.txt"), "a").unwrap();
    // 孙目录里的文件不应出现在直属列举里
    fs::write(root.join("alpha").join("nested.txt"), "nested").unwrap();
    // 造一个指向沙箱外的目录链接（若系统允许）
    let _ = make_escape_paths(&root, &outside);

    let resp = handle_request(&read_request_line(&root, &root, None, None, 64 * 1024));
    assert_eq!(resp["ok"], json!(true), "实际: {resp}");
    assert_eq!(resp["kind"], json!("directory"));
    let entries: Vec<&str> = resp["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    // 目录带 / 且排在文件前面，按大小写不敏感字母序，包含点文件与 gitignored 文件，过滤越界链接
    assert_eq!(
        entries,
        vec![".scratch/", "alpha/", "Zebra/", ".gitignore", "a.txt", "Beta.txt", "ignored.txt"]
    );
    assert!(!entries.iter().any(|e| e.contains("leak")));
    assert!(!entries.iter().any(|e| e.contains("nested")));

    // 负 offset 报错
    let neg_req = json!({
        "id": 9, "op": "read",
        "path": root.to_string_lossy(),
        "root": root.to_string_lossy(),
        "offset": -5,
        "max_output_bytes": 64 * 1024
    })
    .to_string();
    let neg_resp = handle_request(&neg_req);
    assert_eq!(neg_resp["ok"], json!(false));
    assert!(neg_resp["error"].as_str().unwrap().contains("负"));

    // offset 超出总项数返回 0 项不回退
    let beyond = handle_request(&read_request_line(&root, &root, Some(99), None, 64 * 1024));
    assert_eq!(beyond["ok"], json!(true));
    assert_eq!(beyond["total_entries"], json!(7));
    assert_eq!(beyond["start_entry"], json!(0));
    assert_eq!(beyond["end_entry"], json!(0));
    assert_eq!(beyond["entries"], json!([]));

    // 字节上限在整项边界截停
    let capped = handle_request(&read_request_line(&root, &root, Some(1), Some(200), 18));
    assert_eq!(capped["ok"], json!(true));
    assert!(capped["omitted_entries"].as_u64().unwrap() > 0);
    assert!(capped["end_entry"].as_u64().unwrap() < 7);

    // 默认 limit=200 分页
    let many_dir = root.join("many");
    fs::create_dir(&many_dir).unwrap();
    for i in 1..=205 {
        fs::write(many_dir.join(format!("f-{i:03}.txt")), "x").unwrap();
    }
    let page1 = handle_request(&read_request_line(&root, &many_dir, None, None, 64 * 1024));
    assert_eq!(page1["ok"], json!(true));
    assert_eq!(page1["total_entries"], json!(205));
    assert_eq!(page1["start_entry"], json!(1));
    assert_eq!(page1["end_entry"], json!(200));

    cleanup(&root);
    cleanup(&outside);
}

#[test]
fn read_and_edit_missing_path_returns_did_you_mean_and_blocks_escape_symlink() {
    let root = temp_root("did-you-mean");
    let outside = temp_root("did-you-mean-out");
    fs::write(outside.join("secret-tools.ts"), "secret").unwrap();
    fs::create_dir(root.join("src")).unwrap();
    fs::create_dir(root.join("scripts")).unwrap();
    fs::write(root.join("src").join("tools.ts"), "export {};\n").unwrap();
    fs::write(root.join("src").join("tools.js"), "export {};\n").unwrap();
    fs::write(root.join("src").join("toolset.ts"), "export {};\n").unwrap();
    fs::write(root.join("src").join("other.txt"), "x\n").unwrap();
    fs::write(root.join("existing.txt"), "plain\n").unwrap();

    // 1. 拼错文件名：read 与 edit 均返回错误并附带 Did you mean（正斜杠相对路径，最多 3 条）
    let read_miss = handle_request(&read_request_line(
        &root,
        &root.join("src").join("toosl.ts"),
        None,
        None,
        64 * 1024,
    ));
    assert_eq!(read_miss["ok"], json!(false));
    let read_err = read_miss["error"].as_str().unwrap();
    assert!(read_err.contains("Did you mean"), "实际: {read_err}");
    assert!(read_err.contains("src/tools.ts"), "实际: {read_err}");

    let edit_miss = handle_request(&edit_request_line(
        &root,
        &root.join("src").join("toosl.ts"),
        "a",
        "b",
        false,
    ));
    assert_eq!(edit_miss["ok"], json!(false));
    let edit_err = edit_miss["error"].as_str().unwrap();
    assert!(edit_err.contains("Did you mean"), "实际: {edit_err}");
    assert!(edit_err.contains("src/tools.ts"), "实际: {edit_err}");

    // 2. 拼错中间子目录：上溯到首个缺失父目录并提示带 / 的目录候选
    let dir_miss = handle_request(&read_request_line(
        &root,
        &root.join("srct").join("nested").join("x.ts"),
        None,
        None,
        64 * 1024,
    ));
    assert_eq!(dir_miss["ok"], json!(false));
    let dir_err = dir_miss["error"].as_str().unwrap();
    assert!(dir_err.contains("Did you mean"), "实际: {dir_err}");
    assert!(dir_err.contains("src/"), "实际: {dir_err}");

    // 3. 中段祖先是普通文件：安全跳过建议返回原错不崩溃
    let file_ancestor = handle_request(&read_request_line(
        &root,
        &root.join("existing.txt").join("child.ts"),
        None,
        None,
        64 * 1024,
    ));
    assert_eq!(file_ancestor["ok"], json!(false));
    assert!(!file_ancestor["error"].as_str().unwrap().contains("Did you mean"));

    // 4. 经由指向沙箱外的目录链接访问不存在文件：必须报越界且绝不泄露沙箱外文件名
    if let Some((escape_read, _)) = make_escape_paths(&root, &outside) {
        let escape_missing = escape_read.parent().unwrap().join("secret-toosl.ts");
        let resp = handle_request(&read_request_line(&root, &escape_missing, None, None, 64 * 1024));
        assert_eq!(resp["ok"], json!(false));
        let err = resp["error"].as_str().unwrap();
        assert!(err.contains("越界"), "实际: {err}");
        assert!(!err.contains("secret-tools.ts"), "不得泄露沙箱外文件: {err}");
    }

    cleanup(&root);
    cleanup(&outside);
}

#[test]
fn read_op_rejects_dotdot_escape_and_names_the_path() {
    let root = temp_root("read-dotdot");
    let outside = root.join("..").join("read-escape-payload.txt");
    let response = handle_request(&read_request_line(&root, &outside, None, None, 64 * 1024));
    assert_eq!(response["ok"], json!(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("越界"), "实际: {error}");
    assert!(error.contains("read-escape-payload.txt"), "实际: {error}");
    cleanup(&root);
}

#[test]
fn read_op_rejects_symlink_escape_and_names_the_path() {
    let root = temp_root("read-link");
    let outside = temp_root("read-link-out");
    fs::write(outside.join("target.txt"), "secret").unwrap();
    let Some((read_path, _)) = make_escape_paths(&root, &outside) else {
        eprintln!("跳过：造不出逃逸链接（无特权且 junction 失败）");
        cleanup(&root);
        cleanup(&outside);
        return;
    };
    let response = handle_request(&read_request_line(&root, &read_path, None, None, 64 * 1024));
    assert_eq!(response["ok"], json!(false));
    let error = response["error"].as_str().unwrap();
    assert!(error.contains("越界"), "实际: {error}");
    assert!(error.contains("leak"), "实际: {error}");
    cleanup(&root);
    cleanup(&outside);
}

#[test]
fn read_op_accepts_dotdot_within_root_and_forward_slash_paths() {
    let root = temp_root("read-slash");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("sub").join("f.txt"), "inside").unwrap();
    // 反斜杠 + .. 留在根内
    let inner = root.join("sub").join("..").join("sub").join("f.txt");
    let response = handle_request(&read_request_line(&root, &inner, None, None, 64 * 1024));
    assert_eq!(response["ok"], json!(true));
    assert!(response["content"].as_str().unwrap().contains("inside"));
    // 正斜杠绝对路径（Windows 盘符 + /）
    let forward = format!("{}/sub/f.txt", root.to_string_lossy().replace('\\', "/"));
    let response = handle_request(&read_request_line(&root, Path::new(&forward), None, None, 64 * 1024));
    assert_eq!(response["ok"], json!(true), "实际: {response}");
    assert!(response["content"].as_str().unwrap().contains("inside"));
    cleanup(&root);
}

#[test]
fn read_op_negative_offset_reads_tail_and_rejects_zero() {
    let root = temp_root("read-neg");
    let file = root.join("lines.txt");
    let content = (1..=10)
        .map(|i| format!("line-{i}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&file, &content).unwrap();

    let tail = handle_request(
        &json!({
            "id": 1, "op": "read",
            "path": file.to_string_lossy(),
            "root": root.to_string_lossy(),
            "offset": -3
        })
        .to_string(),
    );
    assert_eq!(tail["ok"], json!(true));
    assert_eq!(tail["start_line"], json!(8));
    assert_eq!(tail["end_line"], json!(10));
    assert!(tail["content"].as_str().unwrap().contains("line-8"));
    assert!(tail["content"].as_str().unwrap().contains("line-10"));

    let clamped = handle_request(
        &json!({
            "id": 2, "op": "read",
            "path": file.to_string_lossy(),
            "root": root.to_string_lossy(),
            "offset": -99,
            "limit": 2
        })
        .to_string(),
    );
    assert_eq!(clamped["ok"], json!(true));
    assert_eq!(clamped["start_line"], json!(1));
    assert_eq!(clamped["end_line"], json!(2));

    let zero = handle_request(
        &json!({
            "id": 3, "op": "read",
            "path": file.to_string_lossy(),
            "root": root.to_string_lossy(),
            "offset": 0
        })
        .to_string(),
    );
    assert_eq!(zero["ok"], json!(false));
    assert!(zero["error"].as_str().unwrap().contains("0"));
    cleanup(&root);
}
