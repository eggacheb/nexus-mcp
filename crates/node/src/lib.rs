//! `nexus-node` 纯 Rust 轻量客户端节点核心库。
//!
//! 职责：
//! 1. 凭一次性配对码（`nxp1_...`）或局域网免码敲门（`/node/knock`）换取长效 `node_token` 并持久化到 `node.json`；
//! 2. 通过反向 WebSocket（`ws://` / `wss://.../node/ws`）长连主控，内置 15s 心跳保活与指数退避重连；
//! 3. 进程内零 IPC 调用 `nexus_executor`（双车道 16+16 信号量隔离 + 断线/取消原子传播）；
//! 4. 通过独立 HTTP 流式管道（`POST | GET /node/stream/:ticket`）完成大文件与媒体流零内存积压传输。

pub mod cli;
pub mod install;
mod lan_knock;
mod pairing;
mod rpc_dispatch;
mod stream_server;
mod ws_loop;

pub use cli::run_node_cli;
pub use lan_knock::knock_and_wait;
pub use pairing::{
    NodeCredentials, detect_default_shell_label, detect_hostname, detect_os_label,
    load_node_credentials, redeem_pair_code, redeem_pair_code_with_server, save_node_credentials,
};
pub use ws_loop::{NodeAgentOptions, run_node_agent};
