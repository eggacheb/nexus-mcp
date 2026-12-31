//! 多节点执行调度器（`ExecutorRouter`）：
//! - `local` 走进程内双车道 `nexus_executor`（0ms IPC）；
//! - 远端节点经 `NodeHub` 反向 WebSocket 转发，并将远端任务 ID 无状态命名空间化为 `<nodeId>:job-N`；
//! - 统一封装 5 种拓扑组合下的零主控落盘、端到端 SHA-256 校验流式文件对拷（`transfer_file`）。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use axum::body::Body;
use bytes::Bytes;
use futures_util::StreamExt;
use nexus_executor::wire::{NodeToHubFrame, SourceFileFingerprint};
use nexus_executor::{
    commit_verified_write_stream, format_partial_move_failure, handle_value_with_cancel,
    is_control_value, open_strict_move_file_for_stream, open_verified_file_for_stream,
    prepare_verified_write_for_stream,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Semaphore, mpsc};

use crate::node_hub::NodeHub;

const LOCAL_LANE_CONCURRENCY: usize = 16;
const TRANSFER_CHUNK_BYTES: usize = 64 * 1024;
/// 单文件跨机流式传输体积硬上限（2 GiB），防止受控或异常远端节点发超长流耗尽本机磁盘。
pub const MAX_STREAM_TRANSFER_BYTES: u64 = 2 * 1024 * 1024 * 1024;

pub struct FileTransferSpec {
    pub src_node_id: String,
    pub src_root: String,
    pub src_path: String,
    pub dst_node_id: String,
    pub dst_root: String,
    pub dst_path: String,
    pub overwrite: bool,
    pub delete_source: bool,
}

pub struct FileTransferOutcome {
    pub bytes: u64,
    pub sha256: String,
    pub created: bool,
}

struct LocalCancelGuard(Arc<AtomicBool>);

impl Drop for LocalCancelGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct TempPartCleanup {
    path: std::path::PathBuf,
    committed: bool,
}

impl Drop for TempPartCleanup {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

async fn write_bounded_stream_to_part(
    part_path: &std::path::Path,
    body: Body,
    expected_bytes: u64,
    max_bytes: u64,
) -> Result<(u64, String), String> {
    if expected_bytes > max_bytes {
        return Err(format!(
            "源文件声明体积 ({expected_bytes} B) 超过单文件流式传输上限 ({max_bytes} B)"
        ));
    }

    let mut part_file = tokio::fs::File::create(part_path)
        .await
        .map_err(|e| format!("创建本机临时文件失败: {e}"))?;

    let mut data_stream = body.into_data_stream();
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;

    while let Some(chunk_res) = data_stream.next().await {
        match chunk_res {
            Ok(chunk) => {
                let next_written = written.saturating_add(chunk.len() as u64);
                if next_written > expected_bytes || next_written > max_bytes {
                    drop(part_file);
                    let _ = std::fs::remove_file(part_path);
                    let msg = if next_written > max_bytes {
                        format!(
                            "远端上传数据流超出单文件传输上限（上限 {max_bytes} B，实收已达 {next_written} B），已中止并清理临时文件"
                        )
                    } else {
                        format!(
                            "远端上传数据流超出源文件声明大小（期望 {expected_bytes} B，实收已达 {next_written} B），已中止并清理临时文件"
                        )
                    };
                    return Err(msg);
                }
                if let Err(e) = part_file.write_all(&chunk).await {
                    drop(part_file);
                    let _ = std::fs::remove_file(part_path);
                    return Err(format!("写入本机临时文件失败: {e}"));
                }
                hasher.update(&chunk);
                written = next_written;
            }
            Err(e) => {
                drop(part_file);
                let _ = std::fs::remove_file(part_path);
                return Err(format!("接收远端上传数据流中断: {e}"));
            }
        }
    }

    if let Err(e) = part_file.flush().await {
        drop(part_file);
        let _ = std::fs::remove_file(part_path);
        return Err(format!("刷新本机临时文件失败: {e}"));
    }
    drop(part_file);

    if written != expected_bytes {
        let _ = std::fs::remove_file(part_path);
        return Err(format!(
            "接收字节数与源文件声明大小不一致（期望 {expected_bytes} B，实际 {written} B）"
        ));
    }

    Ok((written, format!("{:x}", hasher.finalize())))
}

pub struct ExecutorRouter {
    node_hub: Arc<NodeHub>,
    local_enabled: bool,
    local_control_sem: Arc<Semaphore>,
    local_ordinary_sem: Arc<Semaphore>,
    local_seq: AtomicU64,
}

/// 解析可能带 `<nodeId>:job-N` 前缀的任务 ID：
/// - 若含 `:`（如 `"node_mac:job-3"`），返回 `("node_mac", "job-3")`（即使冒号右侧为空也保留 `nid`，避免误回落到 `local`）；
/// - 若不含 `:`（如 `"job-3"`），沿用 `fallback_node_id`。
pub fn split_namespaced_job_id<'a>(raw_job_id: &'a str, fallback_node_id: &'a str) -> (&'a str, &'a str) {
    let trimmed = raw_job_id.trim();
    if let Some((nid, inner)) = trimmed.split_once(':')
        && !nid.is_empty()
    {
        return (nid, inner);
    }
    (fallback_node_id, trimmed)
}

pub fn qualify_job_id(node_id: &str, inner_job_id: &str) -> String {
    if node_id == "local" || inner_job_id.contains(':') {
        inner_job_id.to_string()
    } else {
        format!("{node_id}:{inner_job_id}")
    }
}

fn qualify_job_tokens_in_text(node_id: &str, text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 32);
    for (idx, line) in text.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if let Some(rest) = line.strip_prefix("- job-") {
            out.push_str("- ");
            out.push_str(node_id);
            out.push_str(":job-");
            out.push_str(rest);
        } else {
            out.push_str(line);
        }
    }
    out
}

fn namespace_response_job_ids(node_id: &str, resp: &mut Value) {
    if node_id == "local" {
        return;
    }
    let Some(obj) = resp.as_object_mut() else {
        return;
    };
    if let Some(jid) = obj.get("job_id").and_then(Value::as_str).map(String::from) {
        obj.insert("job_id".to_string(), json!(qualify_job_id(node_id, &jid)));
    }
    if let Some(jobs_arr) = obj.get_mut("jobs").and_then(Value::as_array_mut) {
        for item in jobs_arr {
            if let Some(item_obj) = item.as_object_mut()
                && let Some(jid) = item_obj.get("job_id").and_then(Value::as_str).map(String::from)
            {
                item_obj.insert("job_id".to_string(), json!(qualify_job_id(node_id, &jid)));
            }
        }
    }
    if let Some(txt) = obj
        .get("active_jobs_text")
        .and_then(Value::as_str)
        .map(|s| qualify_job_tokens_in_text(node_id, s))
    {
        obj.insert("active_jobs_text".to_string(), json!(txt));
    }
}

impl ExecutorRouter {
    pub fn new(node_hub: Arc<NodeHub>) -> Arc<Self> {
        Self::new_with_local_enabled(node_hub, true)
    }

    pub fn new_with_local_enabled(node_hub: Arc<NodeHub>, local_enabled: bool) -> Arc<Self> {
        Arc::new(Self {
            node_hub,
            local_enabled,
            local_control_sem: Arc::new(Semaphore::new(LOCAL_LANE_CONCURRENCY)),
            local_ordinary_sem: Arc::new(Semaphore::new(LOCAL_LANE_CONCURRENCY)),
            local_seq: AtomicU64::new(1),
        })
    }

    pub fn is_local_enabled(&self) -> bool {
        self.local_enabled
    }

    pub fn node_hub(&self) -> &Arc<NodeHub> {
        &self.node_hub
    }

    pub fn output_store(&self) -> nexus_executor::JobOutputStore {
        nexus_executor::JobOutputStore::current()
    }

    /// 探活本机进程内执行器，返回耗时毫秒。
    pub async fn ping_local(&self) -> Result<u64, String> {
        if !self.local_enabled {
            return Err("本机执行器已禁用（纯远端中继模式）".to_string());
        }
        let started = std::time::Instant::now();
        let resp = self
            .exec("local", json!({ "op": "ping" }), Duration::from_secs(5))
            .await?;
        if resp.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(started.elapsed().as_millis() as u64)
        } else {
            Err("执行器探活未返回 ok".to_string())
        }
    }

    /// 统一执行入口：按 `node_id` 路由到本机进程内执行器或远端 WebSocket 节点，并自动完成 `<nodeId>:job-N` 转换。
    pub async fn exec(
        &self,
        node_id: &str,
        mut payload: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        if node_id == "local" {
            if !self.local_enabled {
                return Err(
                    "当前主控已禁用本机执行器（禁止访问宿主机文件或执行本机命令），请绑定并使用已配对的远端设备节点工作目标"
                        .to_string(),
                );
            }
            let req_id = self.local_seq.fetch_add(1, Ordering::Relaxed);
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("id".to_string(), json!(req_id));
            }
            let sem = if is_control_value(&payload) {
                Arc::clone(&self.local_control_sem)
            } else {
                Arc::clone(&self.local_ordinary_sem)
            };
            let permit = sem
                .acquire_owned()
                .await
                .map_err(|_| "本机执行器调度队列已关闭".to_string())?;
            let cancel = Arc::new(AtomicBool::new(false));
            let _drop_guard = LocalCancelGuard(Arc::clone(&cancel));
            let cf = Arc::clone(&cancel);

            let res = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                handle_value_with_cancel(payload, &cf)
            })
            .await
            .map_err(|e| format!("本机执行器任务异常: {e}"))?;
            return Ok(res);
        }

        let mut resp = self.node_hub.exec_on_node(node_id, payload, timeout).await?;
        namespace_response_job_ids(node_id, &mut resp);
        Ok(resp)
    }

    /// 浏览指定设备节点上的目录树（`local` 与远端节点共用同一返回结构）。
    pub async fn browse_dir(
        &self,
        node_id: &str,
        path: Option<String>,
        bypass_grants: bool,
    ) -> Result<Value, String> {
        if node_id == "local" && !self.local_enabled {
            return Err("当前主控已禁用本机执行器，禁止浏览宿主机目录".to_string());
        }
        let resp = if node_id == "local" {
            self.exec(
                "local",
                json!({
                    "op": "list_dir",
                    "path": path,
                }),
                Duration::from_secs(10),
            )
            .await?
        } else {
            self.node_hub
                .browse_on_node(node_id, path, bypass_grants)
                .await?
        };

        if resp.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(resp)
        } else {
            let err = resp
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("目录浏览失败");
            Err(err.to_string())
        }
    }

    async fn precheck_remote_move_source(
        &self,
        src_node_id: &str,
        src_root: &str,
        src_path: &str,
    ) -> Result<SourceFileFingerprint, String> {
        let resp = self
            .exec(
                src_node_id,
                json!({
                    "op": "file_move_precheck",
                    "root": src_root,
                    "path": src_path,
                }),
                Duration::from_secs(15),
            )
            .await?;
        if resp.get("ok").and_then(Value::as_bool) != Some(true) {
            let err = resp
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("移动预检失败（远端工作节点拒绝或版本不支持 delete_source）");
            return Err(err.to_string());
        }
        let fp_val = resp
            .get("fingerprint")
            .cloned()
            .ok_or_else(|| "远端工作节点未返回有效的源文件指纹".to_string())?;
        serde_json::from_value::<SourceFileFingerprint>(fp_val)
            .map_err(|e| format!("解析远端源文件指纹失败: {e}"))
    }

    async fn unlink_verified_move_source(
        &self,
        src_node_id: &str,
        src_root: &str,
        src_path: &str,
        fingerprint: &SourceFileFingerprint,
        verified_bytes: u64,
        verified_sha256: &str,
    ) -> Result<(), String> {
        let res = self
            .exec(
                src_node_id,
                json!({
                    "op": "file_unlink_verified",
                    "root": src_root,
                    "path": src_path,
                    "fingerprint": fingerprint,
                    "expected_bytes": verified_bytes,
                }),
                Duration::from_secs(30),
            )
            .await;
        match res {
            Ok(resp) if resp.get("ok").and_then(Value::as_bool) == Some(true) => Ok(()),
            Ok(resp) => {
                let reason = resp
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("删除源文件失败");
                Err(format_partial_move_failure(
                    verified_bytes,
                    verified_sha256,
                    reason,
                ))
            }
            Err(rpc_err) => Err(format_partial_move_failure(
                verified_bytes,
                verified_sha256,
                &rpc_err,
            )),
        }
    }

    /// 执行跨节点或同节点零落盘流式文件传输，并在两侧核对 SHA-256 一致性。
    pub async fn transfer_file(&self, spec: FileTransferSpec) -> Result<FileTransferOutcome, String> {
        if !self.local_enabled && (spec.src_node_id == "local" || spec.dst_node_id == "local") {
            return Err(
                "当前主控已禁用本机执行器，禁止读写宿主机文件；仅支持远端设备节点之间流式传输"
                    .to_string(),
            );
        }
        // 情况 1 & 2：源与目标位于同一节点（本机或同一远端节点）→ 直接在该节点本地完成 64KiB 分块流式复制或移动
        if spec.src_node_id == spec.dst_node_id {
            let resp = self
                .exec(
                    &spec.src_node_id,
                    json!({
                        "op": "file_copy",
                        "src_root": spec.src_root,
                        "src_path": spec.src_path,
                        "dst_root": spec.dst_root,
                        "dst_path": spec.dst_path,
                        "overwrite": spec.overwrite,
                        "delete_source": spec.delete_source,
                    }),
                    Duration::from_secs(600),
                )
                .await?;

            if resp.get("ok").and_then(Value::as_bool) != Some(true) {
                let err = resp
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("文件复制失败");
                return Err(err.to_string());
            }
            return Ok(FileTransferOutcome {
                bytes: resp.get("bytes").and_then(Value::as_u64).unwrap_or(0),
                sha256: resp
                    .get("sha256")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                created: resp.get("created").and_then(Value::as_bool).unwrap_or(true),
            });
        }

        // 情况 3：本机 (local) → 远端节点
        if spec.src_node_id == "local" {
            let src_root = spec.src_root.clone();
            let src_path = spec.src_path.clone();
            let delete_source = spec.delete_source;
            let (verified, frozen_fp) = tokio::task::spawn_blocking(move || {
                if delete_source {
                    open_strict_move_file_for_stream(&src_root, &src_path, None)
                        .map(|(v, fp)| (v, Some(fp)))
                } else {
                    open_verified_file_for_stream(&src_root, &src_path, None, None)
                        .map(|v| (v, None))
                }
            })
            .await
            .map_err(|e| format!("打开本机源文件失败: {e}"))??;

            let expected_len = verified.bytes;
            let mut async_file = tokio::fs::File::from_std(verified.file);
            let (chunk_tx, chunk_rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);

            let reader_task = tokio::spawn(async move {
                let mut hasher = Sha256::new();
                let mut total: u64 = 0;
                let mut buf = vec![0u8; TRANSFER_CHUNK_BYTES];
                loop {
                    match async_file.read(&mut buf).await {
                        Ok(0) => break,
                        Ok(n) => {
                            hasher.update(&buf[..n]);
                            total += n as u64;
                            if chunk_tx
                                .send(Ok(Bytes::copy_from_slice(&buf[..n])))
                                .await
                                .is_err()
                            {
                                return Err("远端接收流提前关闭".to_string());
                            }
                        }
                        Err(e) => {
                            let msg = format!("读取本机源文件失败: {e}");
                            let _ = chunk_tx.send(Err(e)).await;
                            return Err(msg);
                        }
                    }
                }
                Ok((total, format!("{:x}", hasher.finalize())))
            });

            let stream = futures_util::stream::unfold(chunk_rx, |mut rx| async move {
                rx.recv().await.map(|item| (item, rx))
            });

            let (dst_bytes, dst_sha256, created) = self
                .node_hub
                .push_stream_to_node(
                    &spec.dst_node_id,
                    spec.dst_root,
                    spec.dst_path,
                    spec.overwrite,
                    Some(expected_len),
                    Body::from_stream(stream),
                )
                .await?;

            let (src_bytes, src_sha256) = reader_task
                .await
                .map_err(|e| format!("本机读取任务异常: {e}"))??;

            if src_bytes != dst_bytes || dst_sha256.is_empty() || src_sha256 != dst_sha256 {
                return Err(format!(
                    "跨节点传输校验不一致：源 ({src_bytes} B, {src_sha256}) != 目标 ({dst_bytes} B, {dst_sha256})"
                ));
            }
            if let Some(ref fp) = frozen_fp {
                self.unlink_verified_move_source(
                    "local",
                    &spec.src_root,
                    &spec.src_path,
                    fp,
                    dst_bytes,
                    &src_sha256,
                )
                .await?;
            }

            return Ok(FileTransferOutcome {
                bytes: dst_bytes,
                sha256: src_sha256,
                created,
            });
        }

        // 情况 4：远端节点 → 本机 (local)
        if spec.dst_node_id == "local" {
            let frozen_fp = if spec.delete_source {
                Some(
                    self.precheck_remote_move_source(
                        &spec.src_node_id,
                        &spec.src_root,
                        &spec.src_path,
                    )
                    .await?,
                )
            } else {
                None
            };
            let dst_root = spec.dst_root.clone();
            let dst_path = spec.dst_path.clone();
            let overwrite = spec.overwrite;
            let target = tokio::task::spawn_blocking(move || {
                prepare_verified_write_for_stream(&dst_root, &dst_path, overwrite, None)
            })
            .await
            .map_err(|e| format!("准备本机写入目标失败: {e}"))??;

            let mut part_cleanup = TempPartCleanup {
                path: target.part_path.clone(),
                committed: false,
            };

            let (expected_bytes, _mime, incoming, done_rx) = self
                .node_hub
                .request_node_upload_stream(
                    &spec.src_node_id,
                    spec.src_root.clone(),
                    spec.src_path.clone(),
                    Some(MAX_STREAM_TRANSFER_BYTES),
                    frozen_fp.clone(),
                )
                .await?;

            if let Some(cl) = incoming.content_length
                && (cl > expected_bytes || cl > MAX_STREAM_TRANSFER_BYTES)
            {
                let msg = format!(
                    "远端上传 Content-Length ({cl} B) 超出允许上限（声明 {expected_bytes} B，上限 {MAX_STREAM_TRANSFER_BYTES} B）"
                );
                let _ = incoming.done_ack.send(Err(msg.clone()));
                return Err(msg);
            }

            let (written, local_sha256) = match write_bounded_stream_to_part(
                &target.part_path,
                incoming.body,
                expected_bytes,
                MAX_STREAM_TRANSFER_BYTES,
            )
            .await
            {
                Ok(res) => {
                    let _ = incoming.done_ack.send(Ok(()));
                    res
                }
                Err(err) => {
                    let _ = incoming.done_ack.send(Err(err.clone()));
                    return Err(err);
                }
            };

            match tokio::time::timeout(Duration::from_secs(15), done_rx).await {
                Ok(Ok(NodeToHubFrame::StreamDone {
                    ok: true,
                    bytes: src_bytes,
                    sha256: Some(src_sha),
                    ..
                })) if !src_sha.is_empty() => {
                    if src_bytes != written || src_sha != local_sha256 {
                        return Err(format!(
                            "跨节点传输 SHA-256 校验失败：源 ({src_bytes} B, {src_sha}) != 本机 ({written} B, {local_sha256})"
                        ));
                    }
                }
                Ok(Ok(NodeToHubFrame::StreamDone {
                    ok: false,
                    error,
                    ..
                })) => {
                    return Err(error.unwrap_or_else(|| "源节点读取流异常中断".to_string()));
                }
                Ok(Ok(_)) => {
                    return Err("源节点未返回完整的 SHA-256 校验摘要".to_string());
                }
                Ok(Err(_)) => {
                    return Err("等待源节点流完成确认时连接中断".to_string());
                }
                Err(_) => {
                    return Err("等待源节点流完成确认超时".to_string());
                }
            }

            let created =
                tokio::task::spawn_blocking(move || commit_verified_write_stream(&target))
                    .await
                    .map_err(|e| format!("提交本机文件异常: {e}"))??;
            part_cleanup.committed = true;

            if let Some(ref fp) = frozen_fp {
                self.unlink_verified_move_source(
                    &spec.src_node_id,
                    &spec.src_root,
                    &spec.src_path,
                    fp,
                    written,
                    &local_sha256,
                )
                .await?;
            }

            return Ok(FileTransferOutcome {
                bytes: written,
                sha256: local_sha256,
                created,
            });
        }

        // 情况 5：远端节点 A → 主控内存零落盘管道 → 远端节点 B
        let frozen_fp = if spec.delete_source {
            Some(
                self.precheck_remote_move_source(
                    &spec.src_node_id,
                    &spec.src_root,
                    &spec.src_path,
                )
                .await?,
            )
        } else {
            None
        };
        let (expected_bytes, _mime, incoming, src_done_rx) = self
            .node_hub
            .request_node_upload_stream(
                &spec.src_node_id,
                spec.src_root.clone(),
                spec.src_path.clone(),
                None,
                frozen_fp.clone(),
            )
            .await?;

        let relay_body = crate::node_hub::wrap_upload_body_with_ack(incoming);
        let (dst_bytes, dst_sha256, created) = self
            .node_hub
            .push_stream_to_node(
                &spec.dst_node_id,
                spec.dst_root,
                spec.dst_path,
                spec.overwrite,
                Some(expected_bytes),
                relay_body,
            )
            .await?;

        match tokio::time::timeout(Duration::from_secs(15), src_done_rx).await {
            Ok(Ok(NodeToHubFrame::StreamDone {
                ok: true,
                bytes: src_bytes,
                sha256: Some(src_sha),
                ..
            })) if !src_sha.is_empty() => {
                if src_bytes != dst_bytes || dst_sha256.is_empty() || src_sha != dst_sha256 {
                    return Err(format!(
                        "跨节点直通管道 SHA-256 校验失败：源 ({src_bytes} B, {src_sha}) != 目标 ({dst_bytes} B, {dst_sha256})"
                    ));
                }
            }
            Ok(Ok(NodeToHubFrame::StreamDone {
                ok: false,
                error,
                ..
            })) => {
                return Err(error.unwrap_or_else(|| "源节点读取流异常中断".to_string()));
            }
            Ok(Ok(_)) => {
                return Err("源节点未返回完整的 SHA-256 校验摘要".to_string());
            }
            Ok(Err(_)) => {
                return Err("等待源节点流完成确认时连接中断".to_string());
            }
            Err(_) => {
                return Err("等待源节点流完成确认超时".to_string());
            }
        }

        if let Some(ref fp) = frozen_fp {
            self.unlink_verified_move_source(
                &spec.src_node_id,
                &spec.src_root,
                &spec.src_path,
                fp,
                dst_bytes,
                &dst_sha256,
            )
            .await?;
        }

        Ok(FileTransferOutcome {
            bytes: dst_bytes,
            sha256: dst_sha256,
            created,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespaced_job_id_parses_and_qualifies_cleanly() {
        assert_eq!(split_namespaced_job_id("job-1", "local"), ("local", "job-1"));
        assert_eq!(
            split_namespaced_job_id("node_mbp:job-7", "local"),
            ("node_mbp", "job-7")
        );
        assert_eq!(qualify_job_id("local", "job-1"), "job-1");
        assert_eq!(qualify_job_id("node_mbp", "job-1"), "node_mbp:job-1");
        assert_eq!(
            qualify_job_id("node_mbp", "node_mbp:job-1"),
            "node_mbp:job-1"
        );
    }

    #[tokio::test]
    async fn bounded_stream_aborts_and_removes_part_file_on_overflow() {
        let dir = std::env::temp_dir().join(format!(
            "nexus-router-stream-cap-{}-{}",
            std::process::id(),
            crate::oauth::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        // 1. 正常流写入并核对 SHA-256
        let ok_part = dir.join("ok.part");
        let ok_chunks = vec![
            Ok::<Bytes, std::io::Error>(Bytes::from_static(b"hello ")),
            Ok::<Bytes, std::io::Error>(Bytes::from_static(b"world")),
        ];
        let ok_body = Body::from_stream(futures_util::stream::iter(ok_chunks));
        let (written, sha) = write_bounded_stream_to_part(&ok_part, ok_body, 11, 1024)
            .await
            .expect("正常流应成功写入");
        assert_eq!(written, 11);
        assert_eq!(std::fs::read(&ok_part).unwrap(), b"hello world");
        assert_eq!(sha, format!("{:x}", Sha256::digest(b"hello world")));

        // 2. 实际流超出 expected_bytes：中途立即中止并删除 .part 文件
        let over_expected = dir.join("over_expected.part");
        let over_chunks = vec![
            Ok::<Bytes, std::io::Error>(Bytes::from_static(b"12345")),
            Ok::<Bytes, std::io::Error>(Bytes::from_static(b"67890")),
        ];
        let over_body = Body::from_stream(futures_util::stream::iter(over_chunks));
        let err = write_bounded_stream_to_part(&over_expected, over_body, 8, 1024)
            .await
            .expect_err("超出 expected_bytes 必须立即报错");
        assert!(err.contains("超出源文件声明大小"));
        assert!(!over_expected.exists(), "超限中止后 .part 文件必须已被删除");

        // 3. 声明体积超过绝对上限 max_bytes：直接拒绝且不落盘 .part
        let over_cap = dir.join("over_cap.part");
        let cap_body = Body::from(Bytes::from_static(b"abc"));
        let err_cap = write_bounded_stream_to_part(&over_cap, cap_body, 2048, 1024)
            .await
            .expect_err("超出绝对上限必须直接拒绝");
        assert!(err_cap.contains("超过单文件流式传输上限"));
        assert!(!over_cap.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
