use std::fs;

use serde_json::{Value, json};

use crate::runtime::is_control_request;
use crate::{handle_request, ripgrep};

use super::{cleanup, search_root, temp_root};

#[test]
fn glob_op_respects_gitignore_and_reports_relpaths() {
    let root = search_root("glob-ok");
    let line = json!({
        "id": 20, "op": "glob", "root": root.to_string_lossy(),
        "pattern": "**/*.txt", "max_results": 10
    })
    .to_string();
    let response = handle_request(&line);
    assert_eq!(response["ok"], json!(true), "实际: {response}");
    let paths: Vec<&str> = response["paths"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(paths.contains(&"src/a.txt"), "实际: {paths:?}");
    assert!(!paths.iter().any(|p| p.contains("ignored/")), "实际: {paths:?}");
    assert_eq!(response["total_matches"], json!(1));
    assert_eq!(response["truncated"], json!(false));
    cleanup(&root);
}

#[test]
fn glob_op_hidden_flag_toggles_dotfiles_and_always_excludes_git() {
    let root = search_root("glob-hidden");
    fs::create_dir(root.join(".hidden-dir")).unwrap();
    fs::write(root.join(".hidden-dir").join("h.txt"), "hidden\n").unwrap();
    fs::write(root.join(".dotfile.txt"), "dot\n").unwrap();

    // 默认（不传 hidden）：包含隐藏文件与隐藏目录，但始终排除 .git
    let default_line = json!({
        "id": 201, "op": "glob", "root": root.to_string_lossy(),
        "pattern": "**/*", "max_results": 50
    })
    .to_string();
    let default_resp = handle_request(&default_line);
    assert_eq!(default_resp["ok"], json!(true), "实际: {default_resp}");
    let default_paths: Vec<&str> = default_resp["paths"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(default_paths.contains(&".dotfile.txt"), "实际: {default_paths:?}");
    assert!(default_paths.contains(&".hidden-dir/h.txt"), "实际: {default_paths:?}");
    assert!(!default_paths.iter().any(|p| p.starts_with(".git/") || *p == ".git"));

    // hidden: false：跳过隐藏文件与隐藏目录，.git 仍排除
    let no_hidden_line = json!({
        "id": 202, "op": "glob", "root": root.to_string_lossy(),
        "pattern": "**/*", "max_results": 50, "hidden": false
    })
    .to_string();
    let no_hidden_resp = handle_request(&no_hidden_line);
    assert_eq!(no_hidden_resp["ok"], json!(true), "实际: {no_hidden_resp}");
    let no_hidden_paths: Vec<&str> = no_hidden_resp["paths"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(no_hidden_paths.contains(&"src/a.txt"), "实际: {no_hidden_paths:?}");
    assert!(!no_hidden_paths.contains(&".dotfile.txt"), "实际: {no_hidden_paths:?}");
    assert!(!no_hidden_paths.contains(&".hidden-dir/h.txt"), "实际: {no_hidden_paths:?}");
    assert!(!no_hidden_paths.iter().any(|p| p.starts_with(".git/") || *p == ".git"));

    cleanup(&root);
}

#[test]
fn glob_op_rejects_escape_and_missing_start() {
    let root = search_root("glob-escape");
    let line = json!({
        "id": 21, "op": "glob", "root": root.to_string_lossy(),
        "path": root.join("..").join("elsewhere").to_string_lossy(),
        "pattern": "*.txt", "max_results": 10
    })
    .to_string();
    let response = handle_request(&line);
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("越界"));

    let line = json!({
        "id": 22, "op": "glob", "root": root.to_string_lossy(),
        "path": "no-such-dir-xyz", "pattern": "*.txt", "max_results": 10
    })
    .to_string();
    let response = handle_request(&line);
    assert_eq!(response["ok"], json!(false));
    assert!(response["error"].as_str().unwrap().contains("目录"));
    cleanup(&root);
}

#[test]
fn grep_op_rejects_invalid_regex_with_ripgrep_stderr() {
    // rg 在 PATH 上才跑；没有时静默通过（执行器会走下载兜底，测试不能联网）
    if ripgrep::find_in_path().is_none() {
        return;
    }
    let root = search_root("grep-invalid-regex");
    let line = json!({
        "id": 23, "op": "grep", "root": root.to_string_lossy(),
        "pattern": "([unclosed", "max_results": 10
    })
    .to_string();
    let response = handle_request(&line);
    assert_eq!(response["ok"], json!(false));
    let message = response["error"].as_str().unwrap();
    assert!(message.contains("ripgrep"), "实际: {message}");
    cleanup(&root);
}

#[test]
fn grep_op_accepts_single_file_within_sandbox() {
    if ripgrep::find_in_path().is_none() {
        return;
    }
    let root = temp_root("grep-file");
    let sub = root.join("src");
    fs::create_dir_all(&sub).unwrap();
    let target = sub.join("only.ts");
    fs::write(&target, "alpha\nconst needle = 42;\nomega\n").unwrap();
    fs::write(sub.join("other.ts"), "const needle = 99;\n").unwrap();

    let resp = handle_request(
        &json!({
            "id": 1, "op": "grep",
            "root": root.to_string_lossy(),
            "path": target.to_string_lossy(),
            "pattern": "needle"
        })
        .to_string(),
    );
    assert_eq!(resp["ok"], json!(true), "响应: {resp}");
    let matches = resp["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["path"], json!("src/only.ts"));
    assert_eq!(matches[0]["line"], json!(2));
    cleanup(&root);
}


#[test]
fn read_op_detects_media_magic_regardless_of_extension_and_omits_content() {
    let root = temp_root("read-media-magic");
    let png: &[u8] = &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D];
    let jpeg: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
    let webp: &[u8] = b"RIFF\x24\x00\x00\x00WEBPVP8 \x18\x00\x00\x00";
    let gif87: &[u8] = b"GIF87a\x01\x00\x01\x00\x00\x00\x00;";
    let gif89: &[u8] = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;";
    let pdf: &[u8] = b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n";

    let samples: [(&str, &[u8], &str); 6] = [
        ("no_ext_png", png, "image/png"),
        ("fake.txt", jpeg, "image/jpeg"),
        ("pic.bin", webp, "image/webp"),
        ("anim1", gif87, "image/gif"),
        ("anim2.md", gif89, "image/gif"),
        ("datasheet.unknown", pdf, "application/pdf"),
    ];

    for (idx, (name, bytes, expected_mime)) in samples.iter().enumerate() {
        let file = root.join(name);
        fs::write(&file, bytes).unwrap();
        let resp = handle_request(
            &json!({
                "id": idx + 1,
                "op": "read",
                "root": root.to_string_lossy(),
                "path": file.to_string_lossy()
            })
            .to_string(),
        );
        assert_eq!(resp["ok"], json!(true), "{name} 响应: {resp}");
        assert_eq!(resp["kind"], json!("media"), "{name} 响应: {resp}");
        assert_eq!(resp["mime_type"], json!(expected_mime), "{name} 响应: {resp}");
        assert_eq!(resp["bytes"], json!(bytes.len() as u64), "{name} 响应: {resp}");
        assert!(resp.get("data").is_none(), "read 阶段不得返回 data: {resp}");
        assert!(resp.get("content").is_none(), "read 媒体分支不得返回 content: {resp}");
    }

    // 同目录 canonical 静默恢复时，媒体分支同样返回 auto_matched_path
    let real_name = "diagram\u{202F}1\u{2019}s.png";
    fs::write(root.join(real_name), png).unwrap();
    let recovered = handle_request(
        &json!({
            "id": 99,
            "op": "read",
            "root": root.to_string_lossy(),
            "path": root.join("diagram 1's.png").to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(recovered["ok"], json!(true), "响应: {recovered}");
    assert_eq!(recovered["kind"], json!("media"));
    assert_eq!(recovered["mime_type"], json!("image/png"));
    assert_eq!(recovered["auto_matched_path"], json!(real_name));

    cleanup(&root);
}

#[test]
fn read_op_rejects_oversized_media_over_40mib_without_blocking_large_text() {
    let root = temp_root("read-media-40mib");
    let over_limit = 40 * 1024 * 1024 + 1;

    // 超 40 MiB 的 PDF 必须拒绝
    let big_pdf = root.join("huge.pdf");
    {
        use std::io::Write;
        let mut f = fs::File::create(&big_pdf).unwrap();
        f.write_all(b"%PDF-1.7\n").unwrap();
        f.set_len(over_limit as u64).unwrap();
    }
    let pdf_resp = handle_request(
        &json!({
            "id": 1,
            "op": "read",
            "root": root.to_string_lossy(),
            "path": big_pdf.to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(pdf_resp["ok"], json!(false), "超 40 MiB PDF 必须报错: {pdf_resp}");
    assert!(
        pdf_resp["error"].as_str().unwrap().contains("40 MiB"),
        "错误文案应说明 40 MiB 上限: {pdf_resp}"
    );

    // 超 32 MiB 的纯文本文件触发内存防 OOM 上限，返回明确错误提示
    let big_txt = root.join("huge.txt");
    {
        use std::io::Write;
        let mut f = fs::File::create(&big_txt).unwrap();
        let chunk = vec![b'a'; 1024 * 1024];
        f.write_all(b"first-line\n").unwrap();
        for _ in 0..33 {
            f.write_all(&chunk).unwrap();
            f.write_all(b"\n").unwrap();
        }
    }
    let txt_resp = handle_request(
        &json!({
            "id": 2,
            "op": "read",
            "root": root.to_string_lossy(),
            "path": big_txt.to_string_lossy(),
            "offset": 1,
            "limit": 1
        })
        .to_string(),
    );
    assert_eq!(txt_resp["ok"], json!(false), "超 32 MiB 纯文本应触发 OOM 防护拒绝: {txt_resp}");
    assert!(
        txt_resp["error"].as_str().unwrap().contains("32 MiB"),
        "错误文案应说明 32 MiB 上限: {txt_resp}"
    );

    // 32 MiB 以内的纯文本仍可正常分页读取
    let ok_txt = root.join("normal.txt");
    fs::write(&ok_txt, "first-line\nsecond-line\n").unwrap();
    let ok_resp = handle_request(
        &json!({
            "id": 3,
            "op": "read",
            "root": root.to_string_lossy(),
            "path": ok_txt.to_string_lossy(),
            "offset": 1,
            "limit": 1
        })
        .to_string(),
    );
    assert_eq!(ok_resp["ok"], json!(true), "常规纯文本应可正常分页读取: {ok_resp}");
    assert!(ok_resp["content"].as_str().unwrap().contains("first-line"));

    cleanup(&root);
}

#[test]
fn read_op_keeps_svg_as_text_and_rejects_docx_and_non_webp_riff() {
    let root = temp_root("read-media-exclusions");
    let svg = root.join("icon.svg");
    fs::write(&svg, "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>\n").unwrap();
    let svg_resp = handle_request(
        &json!({
            "id": 1,
            "op": "read",
            "root": root.to_string_lossy(),
            "path": svg.to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(svg_resp["ok"], json!(true));
    assert!(svg_resp.get("kind").is_none());
    assert!(svg_resp["content"].as_str().unwrap().contains("<svg"));

    // .docx (ZIP magic + NUL) 保持既有二进制拦截
    let docx = root.join("paper.docx");
    fs::write(&docx, b"PK\x03\x04\x14\x00\x00\x00\x08\x00word/document.xml").unwrap();
    let docx_resp = handle_request(
        &json!({
            "id": 2,
            "op": "read",
            "root": root.to_string_lossy(),
            "path": docx.to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(docx_resp["ok"], json!(false));
    assert!(docx_resp["error"].as_str().unwrap().contains("NUL"));

    // 非 WEBP 的 RIFF（如 WAV）保持既有二进制拦截
    let wav = root.join("clip.wav");
    fs::write(&wav, b"RIFF\x24\x00\x00\x00WAVEfmt \x10\x00\x00\x00").unwrap();
    let wav_resp = handle_request(
        &json!({
            "id": 3,
            "op": "read",
            "root": root.to_string_lossy(),
            "path": wav.to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(wav_resp["ok"], json!(false));
    assert!(wav_resp["error"].as_str().unwrap().contains("NUL"));

    cleanup(&root);
}

#[test]
fn read_media_bytes_op_reads_valid_media_and_enforces_sandbox_and_limits() {
    use base64::Engine as _;

    // 确认 read_media_bytes 归属 ordinary 车道，不占 control 车道
    assert!(!is_control_request(
        r#"{"id":1,"op":"read_media_bytes","root":"/tmp","path":"/tmp/a.png"}"#
    ));

    let root = temp_root("read-media-bytes");
    let png_bytes: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0xDE, 0xAD, 0xBE, 0xEF,
    ];
    let png_path = root.join("sample.png");
    fs::write(&png_path, png_bytes).unwrap();

    let ok_resp = handle_request(
        &json!({
            "id": 1,
            "op": "read_media_bytes",
            "root": root.to_string_lossy(),
            "path": png_path.to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(ok_resp["ok"], json!(true), "响应: {ok_resp}");
    assert_eq!(ok_resp["mime_type"], json!("image/png"));
    assert_eq!(ok_resp["bytes"], json!(png_bytes.len() as u64));
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(ok_resp["data"].as_str().unwrap())
        .unwrap();
    assert_eq!(decoded, png_bytes);

    // 非白名单文件被拒
    let txt_path = root.join("note.txt");
    fs::write(&txt_path, "hello world").unwrap();
    let non_media = handle_request(
        &json!({
            "id": 2,
            "op": "read_media_bytes",
            "root": root.to_string_lossy(),
            "path": txt_path.to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(non_media["ok"], json!(false));

    // 超 40 MiB 媒体被拒
    let big_png = root.join("big.png");
    {
        use std::io::Write;
        let mut f = fs::File::create(&big_png).unwrap();
        f.write_all(&png_bytes[..8]).unwrap();
        f.set_len(40 * 1024 * 1024 + 1).unwrap();
    }
    let over_resp = handle_request(
        &json!({
            "id": 3,
            "op": "read_media_bytes",
            "root": root.to_string_lossy(),
            "path": big_png.to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(over_resp["ok"], json!(false));

    // .. 越界被拒
    let esc_resp = handle_request(
        &json!({
            "id": 4,
            "op": "read_media_bytes",
            "root": root.to_string_lossy(),
            "path": root.join("..").join("escape.png").to_string_lossy()
        })
        .to_string(),
    );
    assert_eq!(esc_resp["ok"], json!(false));
    assert!(esc_resp["error"].as_str().unwrap().contains("路径越界"));

    // 逃逸符号链接被拒（若当前平台/权限允许创建）
    let outside = temp_root("read-media-outside");
    let secret_png = outside.join("secret.png");
    fs::write(&secret_png, png_bytes).unwrap();
    let link_path = root.join("escape-link.png");
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&secret_png, &link_path).is_ok();
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(&secret_png, &link_path).is_ok();
    if linked {
        let sym_resp = handle_request(
            &json!({
                "id": 5,
                "op": "read_media_bytes",
                "root": root.to_string_lossy(),
                "path": link_path.to_string_lossy()
            })
            .to_string(),
        );
        assert_eq!(sym_resp["ok"], json!(false));
        assert!(sym_resp["error"].as_str().unwrap().contains("路径越界"));
    }

    cleanup(&outside);
    cleanup(&root);
}
