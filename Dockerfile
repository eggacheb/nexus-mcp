# syntax=docker/dockerfile:1.7

# 阶段 1：在 Debian 12 构建环境仅编译纯 Rust 服务端主控（不内置也不分发任何客户端二进制）
FROM rust:1-bookworm AS builder

WORKDIR /src

COPY crates/ ./crates/

RUN cargo build --release --locked --manifest-path crates/Cargo.toml -p nexus-server \
    && strip crates/target/release/nexus-server

# 阶段 2：无 Shell 的 Distroless 非 root 运行时镜像（UID/GID 65532，彻底消除容器内命令执行攻击面）
FROM gcr.io/distroless/cc-debian12:nonroot

COPY --from=builder /src/crates/target/release/nexus-server /usr/local/bin/nexus-server

# 强制禁用本机执行器与客户端分发：纯服务端仅作为多租户公网中继，客户端统一从 GitHub Releases 获取
ENV NEXUS_DISABLE_LOCAL_EXECUTOR=1 \
    NEXUS_DISABLE_NODE_DIST=1 \
    NEXUS_MCP_CONFIG=/data/config.json \
    NEXUS_MCP_LOG_DIR=/data/logs

EXPOSE 8787

VOLUME ["/data"]

USER 65532:65532

ENTRYPOINT ["/usr/local/bin/nexus-server", "--mode", "hub", "--disable-local-executor", "--disable-node-dist", "--config", "/data/config.json"]
