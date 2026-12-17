//! nexus-mcp 独立执行器二进制入口：委托 `nexus_executor::run_stdio_main()` 运行 stdin/stdout 单行 JSON 协议。

fn main() {
    nexus_executor::run_stdio_main();
}
