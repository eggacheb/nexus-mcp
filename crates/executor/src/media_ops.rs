//! 媒体魔数嗅探与按需读字节操作（ADR-0016 / ADR-0001）。
//!
//! 仅识别白名单 PNG / JPEG / WebP / GIF / PDF 的文件头魔数，不依赖扩展名，不引入图像解码依赖。

use std::fs;
use std::io::{self, Read};
use std::path::Path;

use base64::Engine as _;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error_response;
use crate::sandbox::open_within_sandbox;

/// 临时媒体链单文件体积硬上限：40 MiB（41,943,040 字节）
pub(crate) const MAX_MEDIA_BYTES: u64 = 40 * 1024 * 1024;
/// 魔数与位图头部嗅探读取的文件头最大字节数（覆盖 PNG IHDR 24B / GIF 10B / WebP VP8/VP8L/VP8X 30B / JPEG 3B / PDF 5B）
const MAGIC_SNIFF_LEN: usize = 32;
/// Phase A 读取 JPEG 段头提取像素尺寸的最大总扫描字节预算：256 KiB（262,144 字节）
const MAX_JPEG_SCAN_BYTES: usize = 256 * 1024;

/// 按需读取媒体原始字节的内部 IPC 请求体（归属 ordinary 车道，严守 ADR-0001）。
#[derive(Deserialize)]
pub(crate) struct ReadMediaBytesRequest {
    pub(crate) id: u64,
    pub(crate) path: String,
    pub(crate) root: String,
}

/// 单句柄打开常规文件并做前 32 字节嗅探的结果；未命中时归还同一句柄与已读前缀消除二次打开与 TOCTOU。
pub(crate) enum MediaProbe {
    Media {
        mime_type: &'static str,
        bytes: u64,
        dimensions: Option<(u32, u32)>,
    },
    NotMedia {
        file: fs::File,
        prefix: Vec<u8>,
    },
}

enum SniffedOpenFile {
    Media {
        file: fs::File,
        prefix: Vec<u8>,
        mime_type: &'static str,
        meta_len: u64,
    },
    NotMedia {
        file: fs::File,
        prefix: Vec<u8>,
    },
}

/// 纯字节魔数嗅探，返回受支持白名单 MIME；不依赖文件扩展名。
pub(crate) fn sniff_media_mime(header: &[u8]) -> Option<&'static str> {
    if header.len() >= 8 && header.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("image/png");
    }
    if header.len() >= 3 && header.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if header.len() >= 6 && (header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a")) {
        return Some("image/gif");
    }
    if header.len() >= 12 && &header[..4] == b"RIFF" && &header[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if header.len() >= 5 && header.starts_with(b"%PDF-") {
        return Some("application/pdf");
    }
    None
}

/// 从已打开句柄读取至多 `MAGIC_SNIFF_LEN` 字节作为魔数嗅探前缀。
fn read_magic_prefix(file: &mut fs::File) -> io::Result<Vec<u8>> {
    let mut prefix = Vec::with_capacity(MAGIC_SNIFF_LEN);
    let mut buf = [0u8; MAGIC_SNIFF_LEN];
    while prefix.len() < MAGIC_SNIFF_LEN {
        match file.read(&mut buf[prefix.len()..]) {
            Ok(0) => break,
            Ok(n) => prefix.extend_from_slice(&buf[prefix.len()..prefix.len() + n]),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(prefix)
}

fn open_and_sniff_media(
    canonical: &Path,
    display_path: &str,
    id: Option<u64>,
) -> Result<SniffedOpenFile, Value> {
    let mut file = match fs::File::open(canonical) {
        Ok(f) => f,
        Err(err) => return Err(error_response(id, format!("读取文件失败: {display_path} ({err})"))),
    };
    let prefix = match read_magic_prefix(&mut file) {
        Ok(p) => p,
        Err(err) => return Err(error_response(id, format!("读取文件失败: {display_path} ({err})"))),
    };
    let Some(mime_type) = sniff_media_mime(&prefix) else {
        return Ok(SniffedOpenFile::NotMedia { file, prefix });
    };
    let meta = match file.metadata() {
        Ok(meta) => meta,
        Err(err) => {
            return Err(error_response(
                id,
                format!("读取媒体元信息失败: {display_path} ({err})"),
            ));
        }
    };
    if !meta.is_file() {
        return Err(error_response(
            id,
            format!("路径不是常规文件: {display_path}"),
        ));
    }
    let meta_len = meta.len();
    if meta_len > MAX_MEDIA_BYTES {
        return Err(error_response(
            id,
            format!(
                "媒体文件超过 40 MiB 上限（当前 {meta_len} 字节），不支持通过临时媒体链读取: {display_path}"
            ),
        ));
    }
    Ok(SniffedOpenFile::Media {
        file,
        prefix,
        mime_type,
        meta_len,
    })
}

fn filter_nonzero_dimensions(width: u32, height: u32) -> Option<(u32, u32)> {
    (width > 0 && height > 0).then_some((width, height))
}

fn parse_png_dimensions(prefix: &[u8]) -> Option<(u32, u32)> {
    if prefix.len() < 24 || &prefix[12..16] != b"IHDR" {
        return None;
    }
    let ihdr_len = u32::from_be_bytes([prefix[8], prefix[9], prefix[10], prefix[11]]);
    if ihdr_len < 8 {
        return None;
    }
    let width = u32::from_be_bytes([prefix[16], prefix[17], prefix[18], prefix[19]]);
    let height = u32::from_be_bytes([prefix[20], prefix[21], prefix[22], prefix[23]]);
    filter_nonzero_dimensions(width, height)
}

fn parse_gif_dimensions(prefix: &[u8]) -> Option<(u32, u32)> {
    if prefix.len() < 10 {
        return None;
    }
    let width = u16::from_le_bytes([prefix[6], prefix[7]]) as u32;
    let height = u16::from_le_bytes([prefix[8], prefix[9]]) as u32;
    filter_nonzero_dimensions(width, height)
}

fn parse_webp_dimensions(prefix: &[u8]) -> Option<(u32, u32)> {
    if prefix.len() < 20 {
        return None;
    }
    let chunk_tag = &prefix[12..16];
    let chunk_size = u32::from_le_bytes([prefix[16], prefix[17], prefix[18], prefix[19]]);
    match chunk_tag {
        b"VP8 " => {
            if prefix.len() < 30 || chunk_size < 10 || prefix[23..26] != [0x9D, 0x01, 0x2A] {
                return None;
            }
            let width = (u16::from_le_bytes([prefix[26], prefix[27]]) & 0x3FFF) as u32;
            let height = (u16::from_le_bytes([prefix[28], prefix[29]]) & 0x3FFF) as u32;
            filter_nonzero_dimensions(width, height)
        }
        b"VP8L" => {
            if prefix.len() < 25 || chunk_size < 5 || prefix[20] != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes([prefix[21], prefix[22], prefix[23], prefix[24]]);
            let width = (bits & 0x3FFF).checked_add(1)?;
            let height = ((bits >> 14) & 0x3FFF).checked_add(1)?;
            filter_nonzero_dimensions(width, height)
        }
        b"VP8X" => {
            if prefix.len() < 30 || chunk_size < 10 {
                return None;
            }
            let w_minus_1 =
                (prefix[24] as u32) | ((prefix[25] as u32) << 8) | ((prefix[26] as u32) << 16);
            let h_minus_1 =
                (prefix[27] as u32) | ((prefix[28] as u32) << 8) | ((prefix[29] as u32) << 16);
            let width = w_minus_1.checked_add(1)?;
            let height = h_minus_1.checked_add(1)?;
            filter_nonzero_dimensions(width, height)
        }
        _ => None,
    }
}

struct JpegBudgetReader<'a> {
    prefix: &'a [u8],
    prefix_pos: usize,
    file: &'a mut fs::File,
    buf: [u8; 4096],
    buf_pos: usize,
    buf_len: usize,
    remaining: usize,
}

impl<'a> JpegBudgetReader<'a> {
    fn new(prefix: &'a [u8], file: &'a mut fs::File) -> Self {
        Self {
            prefix,
            prefix_pos: 0,
            file,
            buf: [0u8; 4096],
            buf_pos: 0,
            buf_len: 0,
            remaining: MAX_JPEG_SCAN_BYTES,
        }
    }

    fn next_byte(&mut self) -> Option<u8> {
        self.remaining = self.remaining.checked_sub(1)?;
        if self.prefix_pos < self.prefix.len() {
            let b = self.prefix[self.prefix_pos];
            self.prefix_pos += 1;
            return Some(b);
        }
        if self.buf_pos >= self.buf_len {
            let cap = self.buf.len().min(self.remaining.saturating_add(1));
            loop {
                match self.file.read(&mut self.buf[..cap]) {
                    Ok(0) => return None,
                    Ok(n) => {
                        self.buf_pos = 0;
                        self.buf_len = n;
                        break;
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => return None,
                }
            }
        }
        let b = self.buf[self.buf_pos];
        self.buf_pos += 1;
        Some(b)
    }

    fn skip_exact(&mut self, mut n: usize) -> Option<()> {
        self.remaining = self.remaining.checked_sub(n)?;
        if self.prefix_pos < self.prefix.len() {
            let take = n.min(self.prefix.len() - self.prefix_pos);
            self.prefix_pos += take;
            n -= take;
        }
        if n > 0 && self.buf_pos < self.buf_len {
            let take = n.min(self.buf_len - self.buf_pos);
            self.buf_pos += take;
            n -= take;
        }
        while n > 0 {
            let cap = self.buf.len().min(n);
            match self.file.read(&mut self.buf[..cap]) {
                Ok(0) => return None,
                Ok(read_n) => n -= read_n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
        }
        Some(())
    }
}

fn parse_jpeg_dimensions(prefix: &[u8], file: &mut fs::File) -> Option<(u32, u32)> {
    let mut reader = JpegBudgetReader::new(prefix, file);
    if reader.next_byte()? != 0xFF || reader.next_byte()? != 0xD8 {
        return None;
    }
    loop {
        if reader.next_byte()? != 0xFF {
            return None;
        }
        let mut marker = reader.next_byte()?;
        while marker == 0xFF {
            marker = reader.next_byte()?;
        }
        match marker {
            0x00 | 0xD9 | 0xDA => return None,
            0xD8 | 0xD0..=0xD7 | 0x01 => continue,
            _ => {
                let seg_len =
                    u16::from_be_bytes([reader.next_byte()?, reader.next_byte()?]) as usize;
                let payload_len = seg_len.checked_sub(2)?;
                let is_sof =
                    matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
                if is_sof {
                    if seg_len < 7 || payload_len > reader.remaining {
                        return None;
                    }
                    let _precision = reader.next_byte()?;
                    let height =
                        u16::from_be_bytes([reader.next_byte()?, reader.next_byte()?]) as u32;
                    let width =
                        u16::from_be_bytes([reader.next_byte()?, reader.next_byte()?]) as u32;
                    return filter_nonzero_dimensions(width, height);
                }
                reader.skip_exact(payload_len)?;
            }
        }
    }
}

fn extract_bitmap_dimensions(
    mime_type: &str,
    prefix: &[u8],
    file: &mut fs::File,
) -> Option<(u32, u32)> {
    match mime_type {
        "image/png" => parse_png_dimensions(prefix),
        "image/gif" => parse_gif_dimensions(prefix),
        "image/webp" => parse_webp_dimensions(prefix),
        "image/jpeg" => parse_jpeg_dimensions(prefix, file),
        _ => None,
    }
}

/// 阶段 A（`read` 探测）：单句柄打开并嗅探前 32 字节；命中白名单后再校验 40 MiB 硬上限并提取位图尺寸，不读全文。
pub(crate) fn probe_open_file(
    canonical: &Path,
    display_path: &str,
    id: Option<u64>,
) -> Result<MediaProbe, Value> {
    match open_and_sniff_media(canonical, display_path, id)? {
        SniffedOpenFile::Media {
            mut file,
            prefix,
            mime_type,
            meta_len,
        } => {
            let dimensions = extract_bitmap_dimensions(mime_type, &prefix, &mut file);
            Ok(MediaProbe::Media {
                mime_type,
                bytes: meta_len,
                dimensions,
            })
        }
        SniffedOpenFile::NotMedia { file, prefix } => Ok(MediaProbe::NotMedia { file, prefix }),
    }
}

/// 阶段 B（按需取字节）：重做沙箱双道校验、魔数复核与 40 MiB 硬上限检查，配合 `take(MAX_MEDIA_BYTES + 1)` 消 TOCTOU。
pub(crate) fn run_read_media_bytes(request: &ReadMediaBytesRequest) -> Value {
    let id = Some(request.id);
    let (canonical, rel_path) = match open_within_sandbox(&request.root, &request.path, id) {
        Ok(pair) => pair,
        Err(response) => return response,
    };
    let (file, prefix, mime_type, meta_len) = match open_and_sniff_media(&canonical, &rel_path, id)
    {
        Ok(SniffedOpenFile::Media {
            file,
            prefix,
            mime_type,
            meta_len,
        }) => (file, prefix, mime_type, meta_len),
        Ok(SniffedOpenFile::NotMedia { .. }) => {
            return error_response(id, format!("文件不是受支持的媒体格式: {rel_path}"));
        }
        Err(response) => return response,
    };

    let mut bytes = prefix;
    let remaining_hint = (meta_len as usize).saturating_sub(bytes.len());
    if bytes.try_reserve(remaining_hint).is_err() {
        return error_response(id, format!("内存不足，无法读取媒体文件: {rel_path}"));
    }
    let read_cap = (MAX_MEDIA_BYTES + 1).saturating_sub(bytes.len() as u64);
    if let Err(err) = file.take(read_cap).read_to_end(&mut bytes) {
        return error_response(id, format!("读取媒体文件失败: {rel_path} ({err})"));
    }
    if bytes.len() as u64 > MAX_MEDIA_BYTES {
        return error_response(
            id,
            format!("媒体文件超过 40 MiB 上限（读取期间体积已超出），拒绝读取: {rel_path}"),
        );
    }

    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    json!({
        "id": request.id,
        "ok": true,
        "mime_type": mime_type,
        "bytes": bytes.len() as u64,
        "data": encoded
    })
}
