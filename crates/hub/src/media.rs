//! 一次性短时媒体下载链接存储（`/media/:token`，180 秒 TTL，单次消费即焚，主控零磁盘中转）。

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use bytes::Bytes;
use rand::RngCore;

use crate::oauth::now_ms;

pub const MEDIA_LINK_TTL_SECONDS: u64 = 180;
const MEDIA_LINK_TTL_MS: u64 = MEDIA_LINK_TTL_SECONDS * 1000;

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

struct StoredMedia {
    record: MediaRecord,
    expires_at: u64,
    buffer_bytes: usize,
}

struct MediaInner {
    max_buffer_item_bytes: usize,
    max_buffer_total_bytes: usize,
    current_buffer_bytes: usize,
    items: HashMap<String, StoredMedia>,
    order: VecDeque<String>,
}

pub struct MediaLinkStore {
    inner: Mutex<MediaInner>,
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
        Self {
            inner: Mutex::new(MediaInner {
                max_buffer_item_bytes: max_buffer_item_bytes.max(1024 * 1024),
                max_buffer_total_bytes: max_buffer_total_bytes.max(max_buffer_item_bytes),
                current_buffer_bytes: 0,
                items: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }

    pub fn update_limits(&self, max_item_bytes: usize, max_total_bytes: usize) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.max_buffer_item_bytes = max_item_bytes.max(1024 * 1024);
            guard.max_buffer_total_bytes = max_total_bytes.max(guard.max_buffer_item_bytes);
            Self::prune_locked(&mut guard, now_ms());
        }
    }

    fn prune_locked(guard: &mut MediaInner, now: u64) {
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
        if let Ok(mut guard) = self.inner.lock() {
            Self::prune_locked(&mut guard, now);
            guard.items.insert(
                token.clone(),
                StoredMedia {
                    record: MediaRecord::File {
                        node_id,
                        root,
                        target_path,
                        mime_type,
                        expected_bytes,
                    },
                    expires_at,
                    buffer_bytes: 0,
                },
            );
            guard.order.push_back(token.clone());
        }
        (token, expires_at)
    }

    pub fn issue_buffer(&self, data: Bytes, mime_type: String) -> Option<(String, u64)> {
        let len = data.len();
        let now = now_ms();
        let mut guard = self.inner.lock().ok()?;
        Self::prune_locked(&mut guard, now);
        if len == 0 || len > guard.max_buffer_item_bytes || len > guard.max_buffer_total_bytes {
            return None;
        }
        while guard.current_buffer_bytes + len > guard.max_buffer_total_bytes {
            let Some(oldest_key) = guard.order.pop_front() else {
                break;
            };
            if let Some(removed) = guard.items.remove(&oldest_key) {
                guard.current_buffer_bytes = guard
                    .current_buffer_bytes
                    .saturating_sub(removed.buffer_bytes);
            }
        }
        if guard.current_buffer_bytes + len > guard.max_buffer_total_bytes {
            return None;
        }
        let expires_at = now + MEDIA_LINK_TTL_MS;
        let token = generate_media_token();
        guard.current_buffer_bytes += len;
        guard.items.insert(
            token.clone(),
            StoredMedia {
                record: MediaRecord::Buffer { data, mime_type },
                expires_at,
                buffer_bytes: len,
            },
        );
        guard.order.push_back(token.clone());
        Some((token, expires_at))
    }

    /// 一次性消费：无论后续下载成功或中断，令牌立刻从内存抹除，杜绝重放。
    pub fn consume(&self, token: &str) -> Option<MediaRecord> {
        let now = now_ms();
        let mut guard = self.inner.lock().ok()?;
        Self::prune_locked(&mut guard, now);
        let stored = guard.items.remove(token)?;
        guard.current_buffer_bytes = guard
            .current_buffer_bytes
            .saturating_sub(stored.buffer_bytes);
        if stored.expires_at <= now {
            None
        } else {
            Some(stored.record)
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.items.clear();
            guard.order.clear();
            guard.current_buffer_bytes = 0;
        }
    }
}
