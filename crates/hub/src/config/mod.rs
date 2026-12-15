//! 配置模型、路径解析、跨平台 Shell 探测与未知字段无损写盘（100% 兼容既有 `config.json` 并扩展多节点与生命周期治理配置）。

mod io;
mod normalize;
mod shell;
mod types;
#[cfg(test)]
mod tests;

pub use io::*;
pub use normalize::*;
pub use shell::*;
pub use types::*;
