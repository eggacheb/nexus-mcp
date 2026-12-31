//! 服务端统一账号密码认证与密码学原语（纯 Rust RFC 2898 PBKDF2-HMAC-SHA256，零额外依赖）。
//!
//! 哈希持久化格式：`pbkdf2-sha256$<iterations>$<salt_b64url>$<dk_b64url>`。
//! - 每次哈希使用 16 字节 OS CSPRNG 随机盐与 100,000 次迭代，输出 32 字节派生密钥；
//! - 校验全程恒定时间比对，并对未知账号提供虚拟校验（`dummy_verify_password`）以抵御基于时序的用户名枚举。

use std::sync::OnceLock;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use crate::oauth::safe_equal;

pub const PBKDF2_PREFIX: &str = "pbkdf2-sha256";
pub const DEFAULT_PBKDF2_ITERATIONS: u32 = 100_000;
const MIN_PBKDF2_ITERATIONS: u32 = 10_000;
const MAX_PBKDF2_ITERATIONS: u32 = 2_000_000;
const SALT_BYTES: usize = 16;
const DK_BYTES: usize = 32;
pub const MIN_PASSWORD_LEN: usize = 8;
pub const MAX_PASSWORD_LEN: usize = 128;
const MAX_CONCURRENT_PBKDF2: usize = 4;

const COMMON_WEAK_PASSWORDS: &[&str] = &[
    "12345678",
    "123456789",
    "1234567890",
    "11111111",
    "00000000",
    "password",
    "password1",
    "password123",
    "qwerty123",
    "qwertyui",
    "admin123",
    "admin1234",
    "root1234",
    "abc12345",
    "abcd1234",
    "letmein1",
    "welcome1",
    "iloveyou",
    "nexus123",
    "nexusmcp",
];

fn pbkdf2_semaphore() -> &'static Semaphore {
    static SEM: OnceLock<Semaphore> = OnceLock::new();
    SEM.get_or_init(|| Semaphore::new(MAX_CONCURRENT_PBKDF2))
}

/// 校验并归一化登录账号（小写 ASCII 字母/数字/下划线/连字符，长度 2..=32，首位须为字母或数字）。
pub fn validate_username(raw: &str) -> Result<String, String> {
    let norm = raw.trim().to_ascii_lowercase();
    let bytes = norm.as_bytes();
    if bytes.len() < 2 || bytes.len() > 32 {
        return Err("账号长度须在 2-32 个字符之间".to_string());
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return Err("账号必须以字母或数字开头".to_string());
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    {
        return Err("账号仅允许小写字母、数字、下划线与连字符".to_string());
    }
    Ok(norm)
}

/// 校验登录密码强度与字符安全边界：
/// - 长度 8..=128，禁止控制字符；
/// - 至少包含两类字符（小写字母 / 大写字母 / 数字 / 符号）；
/// - 拒绝常见弱口令与全相同字符。
pub fn validate_password(raw: &str) -> Result<(), String> {
    let len = raw.chars().count();
    if len < MIN_PASSWORD_LEN {
        return Err(format!("密码长度至少需要 {MIN_PASSWORD_LEN} 位"));
    }
    if len > MAX_PASSWORD_LEN {
        return Err(format!("密码长度不能超过 {MAX_PASSWORD_LEN} 位"));
    }
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("密码不能包含控制字符".to_string());
    }
    let mut chars = raw.chars();
    if let Some(first) = chars.next()
        && chars.all(|c| c == first)
    {
        return Err("密码不能全部由相同字符组成".to_string());
    }
    let lower_trimmed = raw.trim().to_ascii_lowercase();
    if COMMON_WEAK_PASSWORDS.contains(&lower_trimmed.as_str()) {
        return Err("密码过于常见，请使用更复杂的组合".to_string());
    }
    let has_lower = raw.chars().any(|c| c.is_ascii_lowercase());
    let has_upper = raw.chars().any(|c| c.is_ascii_uppercase());
    let has_digit = raw.chars().any(|c| c.is_ascii_digit());
    let has_symbol = raw
        .chars()
        .any(|c| !c.is_ascii_alphanumeric());
    let classes = usize::from(has_lower)
        + usize::from(has_upper)
        + usize::from(has_digit)
        + usize::from(has_symbol);
    if classes < 2 {
        return Err("密码至少需包含字母、数字、符号中的两类字符".to_string());
    }
    Ok(())
}

/// 针对特定账号校验密码（额外禁止密码与账号相同或直接包含账号名）。
pub fn validate_password_for_user(raw: &str, username: Option<&str>) -> Result<(), String> {
    validate_password(raw)?;
    if let Some(u) = username.map(str::trim).filter(|s| s.len() >= 3) {
        let lower_pw = raw.to_ascii_lowercase();
        let lower_u = u.to_ascii_lowercase();
        if lower_pw == lower_u || lower_pw.contains(&lower_u) {
            return Err("密码不能与账号相同或直接包含账号名".to_string());
        }
    }
    Ok(())
}

/// 生成 16 位高熵易读随机密码（剔除易混淆字符 `0/O/1/l/I`，确保至少包含大小写与数字）。
pub fn generate_random_password() -> String {
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let limit = (256usize / ALPHABET.len()) * ALPHABET.len();
    loop {
        let mut out = String::with_capacity(16);
        let mut buf = [0u8; 32];
        while out.len() < 16 {
            rand::rngs::OsRng.fill_bytes(&mut buf);
            for &b in &buf {
                if (b as usize) < limit {
                    out.push(ALPHABET[(b as usize) % ALPHABET.len()] as char);
                    if out.len() == 16 {
                        break;
                    }
                }
            }
        }
        if validate_password(&out).is_ok() {
            return out;
        }
    }
}

pub(crate) fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(key);
        key_block[..32].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    let out = outer.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

/// 标准 RFC 2898 PBKDF2-HMAC-SHA256 派生 32 字节密钥（单块 `INT_32_BE(1)`）。
fn pbkdf2_hmac_sha256_32(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut salt_block = Vec::with_capacity(salt.len() + 4);
    salt_block.extend_from_slice(salt);
    salt_block.extend_from_slice(&1u32.to_be_bytes());

    let mut u = hmac_sha256(password, &salt_block);
    let mut out = u;
    for _ in 1..iterations {
        u = hmac_sha256(password, &u);
        for (dst, src) in out.iter_mut().zip(u.iter()) {
            *dst ^= *src;
        }
    }
    out
}

/// 校验存储哈希格式合法性（用于配置加载与防损坏检测）。
pub fn validate_password_hash_format(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let parts: Vec<&str> = trimmed.split('$').collect();
    if parts.len() != 4 || parts[0] != PBKDF2_PREFIX {
        return Err("密码哈希格式无效（应为 pbkdf2-sha256$<iter>$<salt>$<dk>）".to_string());
    }
    let iter = parts[1]
        .parse::<u32>()
        .map_err(|_| "密码哈希迭代次数无效".to_string())?;
    if !(MIN_PBKDF2_ITERATIONS..=MAX_PBKDF2_ITERATIONS).contains(&iter) {
        return Err(format!(
            "密码哈希迭代次数超出允许范围（{MIN_PBKDF2_ITERATIONS}..={MAX_PBKDF2_ITERATIONS}）"
        ));
    }
    let salt = URL_SAFE_NO_PAD
        .decode(parts[2])
        .map_err(|_| "密码哈希盐值解码失败".to_string())?;
    let dk = URL_SAFE_NO_PAD
        .decode(parts[3])
        .map_err(|_| "密码哈希派生密钥解码失败".to_string())?;
    if salt.len() < 8 || dk.len() != DK_BYTES {
        return Err("密码哈希盐值或密钥长度非法".to_string());
    }
    Ok(trimmed.to_string())
}

/// 为明文密码生成带随机盐的 PBKDF2-HMAC-SHA256 持久化哈希字符串。
pub fn hash_password(password: &str) -> String {
    let mut salt = [0u8; SALT_BYTES];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    let dk = pbkdf2_hmac_sha256_32(password.as_bytes(), &salt, DEFAULT_PBKDF2_ITERATIONS);
    format!(
        "{PBKDF2_PREFIX}${DEFAULT_PBKDF2_ITERATIONS}${}${}",
        URL_SAFE_NO_PAD.encode(salt),
        URL_SAFE_NO_PAD.encode(dk)
    )
}

/// 恒定时间校验明文密码与存储哈希是否匹配。
pub fn verify_password(password: &str, stored_hash: &str) -> bool {
    let parts: Vec<&str> = stored_hash.trim().split('$').collect();
    if parts.len() != 4 || parts[0] != PBKDF2_PREFIX {
        return false;
    }
    let Ok(iter) = parts[1].parse::<u32>() else {
        return false;
    };
    if !(MIN_PBKDF2_ITERATIONS..=MAX_PBKDF2_ITERATIONS).contains(&iter) {
        return false;
    }
    let Ok(salt) = URL_SAFE_NO_PAD.decode(parts[2]) else {
        return false;
    };
    let Ok(expected_dk) = URL_SAFE_NO_PAD.decode(parts[3]) else {
        return false;
    };
    if salt.len() < 8 || expected_dk.len() != DK_BYTES {
        return false;
    }
    let actual_dk = pbkdf2_hmac_sha256_32(password.as_bytes(), &salt, iter);
    let expected_b64 = URL_SAFE_NO_PAD.encode(expected_dk);
    let actual_b64 = URL_SAFE_NO_PAD.encode(actual_dk);
    safe_equal(&actual_b64, &expected_b64)
}

/// 当登录账号不存在或已停用时执行同等计算量的虚拟校验，防止通过响应耗时枚举有效用户名。
pub fn dummy_verify_password(password: &str) {
    let _ = pbkdf2_hmac_sha256_32(
        password.as_bytes(),
        b"nexus-mcp-dummy-salt",
        DEFAULT_PBKDF2_ITERATIONS,
    );
}

/// 将 CPU 密集型 PBKDF2 校验隔离到阻塞线程池并受并发信号量限流，避免高并发暴力登录饿死异步主循环。
pub async fn verify_password_async(password: String, stored_hash: String) -> bool {
    let Ok(_permit) = pbkdf2_semaphore().acquire().await else {
        return false;
    };
    tokio::task::spawn_blocking(move || verify_password(&password, &stored_hash))
        .await
        .unwrap_or(false)
}

/// 异步隔离版虚拟密码校验（与 `verify_password_async` 同等并发限流与耗时特征）。
pub async fn dummy_verify_password_async(password: String) {
    let Ok(_permit) = pbkdf2_semaphore().acquire().await else {
        return;
    };
    let _ = tokio::task::spawn_blocking(move || dummy_verify_password(&password)).await;
}

/// 异步隔离版 PBKDF2 密码哈希生成。
pub async fn hash_password_async(password: String) -> String {
    let _permit = pbkdf2_semaphore().acquire().await;
    tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .unwrap_or_else(|_| String::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn pbkdf2_hmac_sha256_matches_standard_test_vectors() {
        // RFC 7914 / standard PBKDF2-HMAC-SHA256 vectors (c=1, c=2, c=4096)
        assert_eq!(
            to_hex(&pbkdf2_hmac_sha256_32(b"password", b"salt", 1)),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        assert_eq!(
            to_hex(&pbkdf2_hmac_sha256_32(b"password", b"salt", 2)),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );
        assert_eq!(
            to_hex(&pbkdf2_hmac_sha256_32(b"password", b"salt", 4096)),
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
        );
    }

    #[test]
    fn hash_and_verify_roundtrip_and_reject_wrong_password() {
        let h1 = hash_password("MyStr0ng!Pass");
        let h2 = hash_password("MyStr0ng!Pass");
        assert_ne!(h1, h2, "同明文两次哈希必须使用不同随机盐");
        assert!(validate_password_hash_format(&h1).is_ok());
        assert!(verify_password("MyStr0ng!Pass", &h1));
        assert!(verify_password("MyStr0ng!Pass", &h2));
        assert!(!verify_password("WrongPass123", &h1));
        assert!(!verify_password("", &h1));
    }

    #[test]
    fn validate_username_and_password_boundaries() {
        assert_eq!(validate_username("Admin_01").unwrap(), "admin_01");
        assert!(validate_username("a").is_err());
        assert!(validate_username("-bad").is_err());
        assert!(validate_username("alice/bob").is_err());
        assert!(validate_password("1234567").is_err());
        assert!(validate_password("12345678").is_err(), "常见纯数字弱口令必须拒绝");
        assert!(validate_password("aaaaaaaa").is_err(), "单一字符密码必须拒绝");
        assert!(validate_password("password123").is_err(), "常见弱口令必须拒绝");
        assert!(validate_password("abcdefgh").is_err(), "仅单一字符类密码必须拒绝");
        assert!(validate_password("NexusPass2026").is_ok());
        assert!(
            validate_password_for_user("alice2026", Some("alice")).is_err(),
            "包含账号名的密码必须拒绝"
        );
        assert!(validate_password_for_user("Strong!2026", Some("alice")).is_ok());
        let rand_pw = generate_random_password();
        assert_eq!(rand_pw.len(), 16);
        assert!(validate_password(&rand_pw).is_ok());
    }
}
