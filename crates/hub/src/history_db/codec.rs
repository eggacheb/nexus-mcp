//! 历史库载荷按需压缩编解码：`< 1 KiB` 存原始 UTF-8，`**>= 1 KiB**` 走 Zlib (level 4) 压缩并仅在净省空间时落盘压缩体。

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use nexus_executor::truncate_middle_utf8;

pub const ENCODING_RAW: i64 = 0;
pub const ENCODING_ZLIB: i64 = 1;
pub const COMPRESS_THRESHOLD_BYTES: usize = 1_024;
pub const MIN_COMPRESSION_SAVINGS: usize = 32;

pub const MAX_TOOL_ARGS_STORAGE_BYTES: usize = 16 * 1024;
pub const MAX_TOOL_RESULT_STORAGE_BYTES: usize = 32 * 1024;
pub const MAX_JOB_COMMAND_STORAGE_BYTES: usize = 32 * 1024;
pub const MAX_JOB_OUTPUT_STORAGE_BYTES: usize = 256 * 1024;
pub const MAX_LOG_LINE_STORAGE_BYTES: usize = 4 * 1024;

/// 将已脱敏字符串做 UTF-8 头尾有界截断，返回 `(截断后文本, 是否发生截断)`。
pub fn cap_utf8_text(raw: &str, max_bytes: usize) -> (String, bool) {
    if raw.len() <= max_bytes {
        (raw.to_string(), false)
    } else {
        (truncate_middle_utf8(raw, max_bytes), true)
    }
}

/// 按阈值自动选择原样 UTF-8 或 Zlib 压缩，返回 `(encoding, blob, raw_bytes_len)`。
pub fn encode_text(text: &str) -> (i64, Vec<u8>, usize) {
    let raw = text.as_bytes();
    let raw_len = raw.len();
    if raw_len < COMPRESS_THRESHOLD_BYTES {
        return (ENCODING_RAW, raw.to_vec(), raw_len);
    }
    let mut encoder = ZlibEncoder::new(Vec::with_capacity(raw_len / 2), Compression::new(4));
    if encoder.write_all(raw).is_ok()
        && let Ok(compressed) = encoder.finish()
        && compressed.len().saturating_add(MIN_COMPRESSION_SAVINGS) < raw_len
    {
        return (ENCODING_ZLIB, compressed, raw_len);
    }
    (ENCODING_RAW, raw.to_vec(), raw_len)
}

/// 解码压缩或原样字节块，严格受 `max_out` 上限保护以防异常膨胀。
pub fn decode_text(encoding: i64, blob: &[u8], max_out: usize) -> String {
    if blob.is_empty() || max_out == 0 {
        return String::new();
    }
    match encoding {
        ENCODING_ZLIB => {
            let mut decoder = ZlibDecoder::new(blob).take((max_out.saturating_add(1)) as u64);
            let mut buf = Vec::with_capacity(blob.len().saturating_mul(2).min(max_out));
            if decoder.read_to_end(&mut buf).is_err() {
                return String::new();
            }
            if buf.len() > max_out {
                buf.truncate(max_out);
            }
            String::from_utf8_lossy(&buf).into_owned()
        }
        _ => {
            let slice = if blob.len() > max_out {
                &blob[..max_out]
            } else {
                blob
            };
            String::from_utf8_lossy(slice).into_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_text_stays_raw_and_large_repetitive_text_compresses_losslessly() {
        let short = "git status --short";
        let (enc_s, blob_s, raw_s) = encode_text(short);
        assert_eq!(enc_s, ENCODING_RAW);
        assert_eq!(raw_s, short.len());
        assert_eq!(decode_text(enc_s, &blob_s, 4096), short);

        let large = "2026-12-15T12:00:00Z [INFO] [tool.ok] sid=abcd1234 tool=read ms=1\n".repeat(80);
        let (enc_l, blob_l, raw_l) = encode_text(&large);
        assert_eq!(enc_l, ENCODING_ZLIB);
        assert!(blob_l.len() * 3 < raw_l, "重复日志应显著压缩: {} vs {}", blob_l.len(), raw_l);
        assert_eq!(decode_text(enc_l, &blob_l, raw_l + 64), large);
    }
}
