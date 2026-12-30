//! 极简云端纯中继子系统（零历史落盘、零业务状态、多路复用反向 HTTP-over-WSS 转发）。

pub mod server;
pub mod store;
#[cfg(test)]
mod tests;
pub mod wire;

pub use server::{RelayServerHandle, RelayStartOptions, start_relay_server};
pub use store::{RelayAccountPublic, RelayAccountStore, RelayAuthIdentity, RelayLoginSuccess};
pub use wire::{
    CHUNK_REQ, CHUNK_RES, MAX_CHUNK_BYTES, RELAY_PROTOCOL_VERSION, RelayControlFrame,
    decode_chunk_frame, encode_chunk_frame, is_relay_forwardable_path,
    sanitize_forwarded_req_headers, sanitize_forwarded_res_headers,
};
