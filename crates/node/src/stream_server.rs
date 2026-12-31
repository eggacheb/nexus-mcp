use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use futures_util::StreamExt;
use nexus_executor::wire::{NodeToHubFrame, SourceFileFingerprint, StreamDirection};
use nexus_executor::{
    commit_verified_write_stream, open_verified_file_for_stream, prepare_verified_write_for_stream,
};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::ws_loop::{BoundedOutTx, NodeRuntimeState};

const STREAM_CHUNK_SIZE: usize = 64 * 1024;

pub(super) fn is_valid_stream_ticket(ticket: &str) -> bool {
    !ticket.is_empty()
        && ticket.len() <= 128
        && ticket
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_stream_open(
    state: Arc<NodeRuntimeState>,
    tx: BoundedOutTx,
    ticket: String,
    direction: StreamDirection,
    root: String,
    path: String,
    overwrite: bool,
    max_bytes: Option<u64>,
    strict_move_fingerprint: Option<SourceFileFingerprint>,
) {
    if !is_valid_stream_ticket(&ticket) {
        let err =
            "流传输 ticket 格式无效（仅允许 1-128 位 ASCII 字母、数字、下划线或连字符）"
                .to_string();
        let _ = tx.try_send(NodeToHubFrame::StreamReady {
            ticket: ticket.clone(),
            ok: false,
            bytes: None,
            mime_type: None,
            error: Some(err.clone()),
        });
        if matches!(direction, StreamDirection::Download) {
            let _ = tx.try_send(NodeToHubFrame::StreamDone {
                ticket,
                ok: false,
                bytes: 0,
                sha256: None,
                created: None,
                error: Some(err),
            });
        }
        return;
    }
    let pol = state.effective_policy(false);
    let stream_url = format!(
        "{}/node/stream/{}",
        state.creds.hub_url.trim_end_matches('/'),
        ticket
    );

    match direction {
        StreamDirection::Upload => {
            let verified = tokio::task::spawn_blocking(move || {
                open_verified_file_for_stream(
                    &root,
                    &path,
                    pol.as_ref(),
                    strict_move_fingerprint.as_ref(),
                )
            })
            .await;

            let opened = match verified {
                Ok(Ok(v)) => v,
                Ok(Err(err)) => {
                    let _ = tx.try_send(NodeToHubFrame::StreamReady {
                        ticket,
                        ok: false,
                        bytes: None,
                        mime_type: None,
                        error: Some(err),
                    });
                    return;
                }
                Err(e) => {
                    let _ = tx.try_send(NodeToHubFrame::StreamReady {
                        ticket,
                        ok: false,
                        bytes: None,
                        mime_type: None,
                        error: Some(format!("打开文件任务失败: {e}")),
                    });
                    return;
                }
            };

            if let Some(cap) = max_bytes
                && opened.bytes > cap
            {
                let _ = tx.try_send(NodeToHubFrame::StreamReady {
                    ticket,
                    ok: false,
                    bytes: Some(opened.bytes),
                    mime_type: opened.sniffed_mime.map(String::from),
                    error: Some(format!(
                        "文件体积 ({}) 超过流传输上限 ({cap} 字节)",
                        opened.bytes
                    )),
                });
                return;
            }

            let expected_len = opened.bytes;
            let _ = tx.try_send(NodeToHubFrame::StreamReady {
                ticket: ticket.clone(),
                ok: true,
                bytes: Some(expected_len),
                mime_type: opened.sniffed_mime.map(String::from),
                error: None,
            });

            let mut async_file = tokio::fs::File::from_std(opened.file);
            let (chunk_tx, chunk_rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
            let hash_handle = tokio::spawn(async move {
                let mut hasher = Sha256::new();
                let mut sent: u64 = 0;
                let mut buf = vec![0u8; STREAM_CHUNK_SIZE];
                loop {
                    match async_file.read(&mut buf).await {
                        Ok(0) => break,
                        Ok(n) => {
                            hasher.update(&buf[..n]);
                            sent += n as u64;
                            if chunk_tx
                                .send(Ok(Bytes::copy_from_slice(&buf[..n])))
                                .await
                                .is_err()
                            {
                                return Err("主控提前关闭了接收流".to_string());
                            }
                        }
                        Err(e) => {
                            let err_msg = format!("读取源文件流失败: {e}");
                            let _ = chunk_tx.send(Err(e)).await;
                            return Err(err_msg);
                        }
                    }
                }
                Ok((sent, format!("{:x}", hasher.finalize())))
            });

            let body_stream = futures_util::stream::unfold(chunk_rx, |mut rx| async move {
                rx.recv().await.map(|item| (item, rx))
            });

            let post_res = state
                .http_client
                .post(&stream_url)
                .bearer_auth(&state.creds.node_token)
                .header(http::header::CONTENT_LENGTH, expected_len)
                .body(reqwest::Body::wrap_stream(body_stream))
                .send()
                .await;

            match (post_res, hash_handle.await) {
                (Ok(resp), hash_res) => {
                    if !resp.status().is_success() {
                        let status = resp.status();
                        let err_text = resp.text().await.unwrap_or_default();
                        let _ = tx.try_send(NodeToHubFrame::StreamDone {
                            ticket,
                            ok: false,
                            bytes: 0,
                            sha256: None,
                            created: None,
                            error: Some(format!("流式上传失败 (HTTP {status}): {err_text}")),
                        });
                    } else {
                        match hash_res {
                            Ok(Ok((bytes, sha256))) => {
                                let _ = tx.try_send(NodeToHubFrame::StreamDone {
                                    ticket,
                                    ok: true,
                                    bytes,
                                    sha256: Some(sha256),
                                    created: None,
                                    error: None,
                                });
                            }
                            Ok(Err(err)) => {
                                let _ = tx.try_send(NodeToHubFrame::StreamDone {
                                    ticket,
                                    ok: false,
                                    bytes: 0,
                                    sha256: None,
                                    created: None,
                                    error: Some(err),
                                });
                            }
                            Err(e) => {
                                let _ = tx.try_send(NodeToHubFrame::StreamDone {
                                    ticket,
                                    ok: false,
                                    bytes: 0,
                                    sha256: None,
                                    created: None,
                                    error: Some(format!("流式读取任务崩溃: {e}")),
                                });
                            }
                        }
                    }
                }
                (Err(e), _) => {
                    let _ = tx.try_send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: false,
                        bytes: 0,
                        sha256: None,
                        created: None,
                        error: Some(format!("流式上传网络错误: {e}")),
                    });
                }
            }
        }
        StreamDirection::Download => {
            let prepared = tokio::task::spawn_blocking(move || {
                prepare_verified_write_for_stream(&root, &path, overwrite, pol.as_ref())
            })
            .await;

            let target = match prepared {
                Ok(Ok(t)) => t,
                Ok(Err(err)) => {
                    let _ = tx.try_send(NodeToHubFrame::StreamReady {
                        ticket: ticket.clone(),
                        ok: false,
                        bytes: None,
                        mime_type: None,
                        error: Some(err.clone()),
                    });
                    let _ = tx.try_send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: false,
                        bytes: 0,
                        sha256: None,
                        created: None,
                        error: Some(err),
                    });
                    return;
                }
                Err(e) => {
                    let err = format!("准备写入路径失败: {e}");
                    let _ = tx.try_send(NodeToHubFrame::StreamReady {
                        ticket: ticket.clone(),
                        ok: false,
                        bytes: None,
                        mime_type: None,
                        error: Some(err.clone()),
                    });
                    let _ = tx.try_send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: false,
                        bytes: 0,
                        sha256: None,
                        created: None,
                        error: Some(err),
                    });
                    return;
                }
            };

            let _ = tx.try_send(NodeToHubFrame::StreamReady {
                ticket: ticket.clone(),
                ok: true,
                bytes: None,
                mime_type: None,
                error: None,
            });

            let get_res = state
                .http_client
                .get(&stream_url)
                .bearer_auth(&state.creds.node_token)
                .send()
                .await;

            let resp = match get_res {
                Ok(r) if r.status().is_success() => r,
                Ok(r) => {
                    let status = r.status();
                    let body = r.text().await.unwrap_or_default();
                    let _ = tx.try_send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: false,
                        bytes: 0,
                        sha256: None,
                        created: None,
                        error: Some(format!("拉取下行流失败 (HTTP {status}): {body}")),
                    });
                    return;
                }
                Err(e) => {
                    let _ = tx.try_send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: false,
                        bytes: 0,
                        sha256: None,
                        created: None,
                        error: Some(format!("拉取下行流网络错误: {e}")),
                    });
                    return;
                }
            };

            struct TempPartCleanup {
                path: PathBuf,
                committed: bool,
            }
            impl Drop for TempPartCleanup {
                fn drop(&mut self) {
                    if !self.committed {
                        let _ = fs::remove_file(&self.path);
                    }
                }
            }

            let expected_content_len = resp.content_length();
            let mut part_guard = TempPartCleanup {
                path: target.part_path.clone(),
                committed: false,
            };

            let mut part_file = match tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target.part_path)
                .await
            {
                Ok(f) => f,
                Err(e) => {
                    let _ = tx.try_send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: false,
                        bytes: 0,
                        sha256: None,
                        created: None,
                        error: Some(format!("创建本地临时文件失败: {e}")),
                    });
                    return;
                }
            };

            let mut stream = resp.bytes_stream();
            let mut hasher = Sha256::new();
            let mut written: u64 = 0;

            while let Some(chunk_res) = stream.next().await {
                match chunk_res {
                    Ok(chunk) => {
                        if let Some(cap) = max_bytes
                            && written.saturating_add(chunk.len() as u64) > cap
                        {
                            drop(part_file);
                            let _ = tx.try_send(NodeToHubFrame::StreamDone {
                                ticket,
                                ok: false,
                                bytes: written,
                                sha256: None,
                                created: None,
                                error: Some(format!("下行数据超出体积上限 ({cap} 字节)")),
                            });
                            return;
                        }
                        if let Err(e) = part_file.write_all(&chunk).await {
                            drop(part_file);
                            let _ = tx.try_send(NodeToHubFrame::StreamDone {
                                ticket,
                                ok: false,
                                bytes: written,
                                sha256: None,
                                created: None,
                                error: Some(format!("写入本地临时文件失败: {e}")),
                            });
                            return;
                        }
                        hasher.update(&chunk);
                        written += chunk.len() as u64;
                    }
                    Err(e) => {
                        drop(part_file);
                        let _ = tx.try_send(NodeToHubFrame::StreamDone {
                            ticket,
                            ok: false,
                            bytes: written,
                            sha256: None,
                            created: None,
                            error: Some(format!("下行网络流中断: {e}")),
                        });
                        return;
                    }
                }
            }

            if let Some(exp_len) = expected_content_len
                && written != exp_len
            {
                drop(part_file);
                let _ = tx.try_send(NodeToHubFrame::StreamDone {
                    ticket,
                    ok: false,
                    bytes: written,
                    sha256: None,
                    created: None,
                    error: Some(format!(
                        "下行字节数不完整（期望 {exp_len} 字节，实收 {written} 字节）"
                    )),
                });
                return;
            }

            if let Err(e) = part_file.flush().await {
                drop(part_file);
                let _ = tx.try_send(NodeToHubFrame::StreamDone {
                    ticket,
                    ok: false,
                    bytes: written,
                    sha256: None,
                    created: None,
                    error: Some(format!("刷新临时文件失败: {e}")),
                });
                return;
            }
            drop(part_file);

            let commit_res =
                tokio::task::spawn_blocking(move || commit_verified_write_stream(&target)).await;

            match commit_res {
                Ok(Ok(created)) => {
                    part_guard.committed = true;
                    let _ = tx.try_send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: true,
                        bytes: written,
                        sha256: Some(format!("{:x}", hasher.finalize())),
                        created: Some(created),
                        error: None,
                    });
                }
                Ok(Err(err)) => {
                    let _ = tx.try_send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: false,
                        bytes: written,
                        sha256: None,
                        created: None,
                        error: Some(err),
                    });
                }
                Err(e) => {
                    let _ = tx.try_send(NodeToHubFrame::StreamDone {
                        ticket,
                        ok: false,
                        bytes: written,
                        sha256: None,
                        created: None,
                        error: Some(format!("提交目标文件崩溃: {e}")),
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_valid_stream_ticket;

    #[test]
    fn stream_ticket_validation_accepts_safe_tokens_and_rejects_traversal() {
        assert!(is_valid_stream_ticket("st_abc123-XYZ_09"));
        assert!(is_valid_stream_ticket(&"a".repeat(128)));

        assert!(!is_valid_stream_ticket(""));
        assert!(!is_valid_stream_ticket(&"a".repeat(129)));
        assert!(!is_valid_stream_ticket("../admin"));
        assert!(!is_valid_stream_ticket("abc/def"));
        assert!(!is_valid_stream_ticket("abc?x=1"));
        assert!(!is_valid_stream_ticket("abc#frag"));
        assert!(!is_valid_stream_ticket("abc def"));
        assert!(!is_valid_stream_ticket("abc%2fdef"));
    }
}
