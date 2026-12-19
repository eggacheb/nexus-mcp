//! 一次性短时媒体下载链接存储（`/media/:token`，180 秒 TTL，单次消费即焚，主控零磁盘中转）。
//!
//! 按 ADR-0016 拆分为独立双池：
//! - `File` 池：上限 128 条，180s TTL，消费即焚，先清过期再 FIFO 淘汰；
//! - `Buffer` 池：上限 64 条 + 单张上限（默认 20 MiB）+ 总内存预算（默认 128 MiB），
//!   支持配置热更新，180s TTL，消费即焚，满额或超预算仅淘汰 `Buffer` 池最旧项，绝不波及 `File` 池。

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use bytes::Bytes;
use rand::RngCore;

use crate::oauth::now_ms;

pub const MEDIA_LINK_TTL_SECONDS: u64 = 180;
const MEDIA_LINK_TTL_MS: u64 = MEDIA_LINK_TTL_SECONDS * 1000;
pub const MAX_FILE_MEDIA_LINKS: usize = 128;
pub const MAX_BUFFER_MEDIA_LINKS: usize = 64;

#[derive(Debug, Clone)]
pub enum MediaRecord {
    File {
        node_id: String,
        root: String,
        target_path: String,
        mime_type: String,
        expected_bytes: u64,
    },
    Buffer {
        data: Bytes,
        mime_type: String,
    },
}

struct StoredFileMedia {
    record: MediaRecord,
    expires_at: u64,
}

struct StoredBufferMedia {
    record: MediaRecord,
    expires_at: u64,
    buffer_bytes: usize,
}

struct FilePoolInner {
    items: HashMap<String, StoredFileMedia>,
    order: VecDeque<String>,
}

struct BufferPoolInner {
    max_buffer_item_bytes: usize,
    max_buffer_total_bytes: usize,
    current_buffer_bytes: usize,
    items: HashMap<String, StoredBufferMedia>,
    order: VecDeque<String>,
}

pub struct MediaLinkStore {
    file_pool: Mutex<FilePoolInner>,
    buffer_pool: Mutex<BufferPoolInner>,
}

fn generate_media_token() -> String {
    use base64::Engine as _;
    let mut buf = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut buf);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}

pub fn parse_media_token(pathname: &str) -> Option<&str> {
    let tok = pathname.strip_prefix("/media/")?;
    if tok.is_empty() || tok.contains('/') || tok.len() < 16 {
        None
    } else {
        Some(tok)
    }
}

impl MediaLinkStore {
    pub fn new(max_buffer_item_bytes: usize, max_buffer_total_bytes: usize) -> Self {
        let item_cap = max_buffer_item_bytes.max(1024 * 1024);
        let total_cap = max_buffer_total_bytes.max(item_cap);
        Self {
            file_pool: Mutex::new(FilePoolInner {
                items: HashMap::new(),
                order: VecDeque::new(),
            }),
            buffer_pool: Mutex::new(BufferPoolInner {
                max_buffer_item_bytes: item_cap,
                max_buffer_total_bytes: total_cap,
                current_buffer_bytes: 0,
                items: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }

    pub fn update_limits(&self, max_item_bytes: usize, max_total_bytes: usize) {
        if let Ok(mut guard) = self.buffer_pool.lock() {
            guard.max_buffer_item_bytes = max_item_bytes.max(1024 * 1024);
            guard.max_buffer_total_bytes = max_total_bytes.max(guard.max_buffer_item_bytes);
            Self::prune_buffer_locked(&mut guard, now_ms());
            while guard.current_buffer_bytes > guard.max_buffer_total_bytes {
                let Some(oldest_key) = guard.order.pop_front() else {
                    break;
                };
                if let Some(removed) = guard.items.remove(&oldest_key) {
                    guard.current_buffer_bytes = guard
                        .current_buffer_bytes
                        .saturating_sub(removed.buffer_bytes);
                }
            }
        }
    }

    fn prune_file_locked(guard: &mut FilePoolInner, now: u64) {
        let expired: Vec<String> = guard
            .items
            .iter()
            .filter_map(|(k, v)| if v.expires_at <= now { Some(k.clone()) } else { None })
            .collect();
        for k in expired {
            guard.items.remove(&k);
        }
        guard.order.retain(|k| guard.items.contains_key(k));
    }

    fn prune_buffer_locked(guard: &mut BufferPoolInner, now: u64) {
        let expired: Vec<String> = guard
            .items
            .iter()
            .filter_map(|(k, v)| if v.expires_at <= now { Some(k.clone()) } else { None })
            .collect();
        for k in expired {
            if let Some(removed) = guard.items.remove(&k) {
                guard.current_buffer_bytes = guard
                    .current_buffer_bytes
                    .saturating_sub(removed.buffer_bytes);
            }
        }
        guard.order.retain(|k| guard.items.contains_key(k));
    }

    pub fn issue_file(
        &self,
        node_id: String,
        root: String,
        target_path: String,
        mime_type: String,
        expected_bytes: u64,
    ) -> (String, u64) {
        let now = now_ms();
        let expires_at = now + MEDIA_LINK_TTL_MS;
        let token = generate_media_token();
        if let Ok(mut guard) = self.file_pool.lock() {
            Self::prune_file_locked(&mut guard, now);
            while guard.items.len() >= MAX_FILE_MEDIA_LINKS {
                let Some(oldest_key) = guard.order.pop_front() else {
                    break;
                };
                guard.items.remove(&oldest_key);
            }
            guard.items.insert(
                token.clone(),
                StoredFileMedia {
                    record: MediaRecord::File {
                        node_id,
                        root,
                        target_path,
                        mime_type,
                        expected_bytes,
                    },
                    expires_at,
                },
            );
            guard.order.push_back(token.clone());
        }
        (token, expires_at)
    }

    pub fn issue_buffer(&self, data: Bytes, mime_type: String) -> Option<(String, u64)> {
        let len = data.len();
        let now = now_ms();
        let mut guard = self.buffer_pool.lock().ok()?;
        Self::prune_buffer_locked(&mut guard, now);
        if len == 0 || len > guard.max_buffer_item_bytes || len > guard.max_buffer_total_bytes {
            return None;
        }
        while guard.items.len() >= MAX_BUFFER_MEDIA_LINKS
            || guard.current_buffer_bytes + len > guard.max_buffer_total_bytes
        {
            let Some(oldest_key) = guard.order.pop_front() else {
                break;
            };
            if let Some(removed) = guard.items.remove(&oldest_key) {
                guard.current_buffer_bytes = guard
                    .current_buffer_bytes
                    .saturating_sub(removed.buffer_bytes);
            }
        }
        if guard.items.len() >= MAX_BUFFER_MEDIA_LINKS
            || guard.current_buffer_bytes + len > guard.max_buffer_total_bytes
        {
            return None;
        }
        let expires_at = now + MEDIA_LINK_TTL_MS;
        let token = generate_media_token();
        guard.current_buffer_bytes += len;
        guard.items.insert(
            token.clone(),
            StoredBufferMedia {
                record: MediaRecord::Buffer { data, mime_type },
                expires_at,
                buffer_bytes: len,
            },
        );
        guard.order.push_back(token.clone());
        Some((token, expires_at))
    }

    /// 一次性消费：无论后续下载成功或中断，令牌立刻从对应池抹除，杜绝重放。
    pub fn consume(&self, token: &str) -> Option<MediaRecord> {
        let now = now_ms();
        if let Ok(mut f_guard) = self.file_pool.lock() {
            Self::prune_file_locked(&mut f_guard, now);
            if let Some(stored) = f_guard.items.remove(token) {
                f_guard.order.retain(|k| k != token);
                return (stored.expires_at > now).then_some(stored.record);
            }
        }
        if let Ok(mut b_guard) = self.buffer_pool.lock() {
            Self::prune_buffer_locked(&mut b_guard, now);
            if let Some(stored) = b_guard.items.remove(token) {
                b_guard.current_buffer_bytes = b_guard
                    .current_buffer_bytes
                    .saturating_sub(stored.buffer_bytes);
                b_guard.order.retain(|k| k != token);
                return (stored.expires_at > now).then_some(stored.record);
            }
        }
        None
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.file_pool.lock() {
            guard.items.clear();
            guard.order.clear();
        }
        if let Ok(mut guard) = self.buffer_pool.lock() {
            guard.items.clear();
            guard.order.clear();
            guard.current_buffer_bytes = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_pool_isolates_file_and_buffer_eviction_and_enforces_caps() {
        let store = MediaLinkStore::new(20 * 1024 * 1024, 128 * 1024 * 1024);

        // 先写入 5 条 File 令牌
        let mut file_tokens = Vec::new();
        for i in 0..5 {
            let (tok, _) = store.issue_file(
                "local".into(),
                "/tmp".into(),
                format!("f{i}.png"),
                "image/png".into(),
                1024,
            );
            file_tokens.push(tok);
        }

        // 连续写入超过 Buffer 上限（64 条）的令牌
        let mut buf_tokens = Vec::new();
        for _ in 0..70 {
            let (tok, _) = store
                .issue_buffer(Bytes::from(vec![1u8; 1024]), "image/png".into())
                .expect("issue_buffer should succeed");
            buf_tokens.push(tok);
        }

        // Buffer 最旧 6 条应被淘汰，最新条目仍可消费
        for evicted in &buf_tokens[..6] {
            assert!(store.consume(evicted).is_none(), "Buffer 池超 64 条应 FIFO 淘汰最旧项");
        }
        assert!(store.consume(&buf_tokens[69]).is_some(), "Buffer 最新条目应可消费");

        // File 池绝不能受 Buffer 淘汰波及
        for ft in &file_tokens {
            assert!(store.consume(ft).is_some(), "Buffer 淘汰绝不能误删 File 池令牌");
            assert!(store.consume(ft).is_none(), "消费即焚");
        }

        // File 池独立受 128 条上限约束
        let mut many_files = Vec::new();
        for i in 0..135 {
            let (tok, _) = store.issue_file(
                "local".into(),
                "/tmp".into(),
                format!("batch_{i}.png"),
                "image/png".into(),
                512,
            );
            many_files.push(tok);
        }
        for evicted in &many_files[..7] {
            assert!(store.consume(evicted).is_none(), "File 池超 128 条应 FIFO 淘汰最旧项");
        }
        assert!(store.consume(&many_files[134]).is_some(), "File 最新条目应可消费");

        // Buffer 池内存预算与热更新测试
        let small_store = MediaLinkStore::new(1024 * 1024, 2 * 1024 * 1024);
        assert!(
            small_store
                .issue_buffer(Bytes::from(vec![2u8; 1024 * 1024 + 1]), "image/png".into())
                .is_none(),
            "超过单张预算应拒绝"
        );
        let (b1, _) = small_store
            .issue_buffer(Bytes::from(vec![2u8; 1024 * 1024]), "image/png".into())
            .expect("1 MiB 应成功");
        let (b2, _) = small_store
            .issue_buffer(Bytes::from(vec![2u8; 1024 * 1024]), "image/png".into())
            .expect("第 2 张 1 MiB 应成功");
        let (b3, _) = small_store
            .issue_buffer(Bytes::from(vec![2u8; 1024 * 1024]), "image/png".into())
            .expect("第 3 张 1 MiB 应淘汰 b1 后成功");
        assert!(small_store.consume(&b1).is_none(), "超总内存预算应 FIFO 淘汰 b1");
        small_store.update_limits(1024 * 1024, 1024 * 1024);
        assert!(small_store.consume(&b2).is_none(), "热更新缩小总预算应立即淘汰最旧项 b2");
        assert!(small_store.consume(&b3).is_some(), "保留最新项 b3");
    }
}
