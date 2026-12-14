//! `nexus-node` 纯 Rust 轻量客户端节点可执行入口。

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(err) = nexus_node::run_node_cli(&args).await {
        eprintln!("[nexus-node] 启动失败: {err}");
        std::process::exit(1);
    }
}
