# syntax=docker/dockerfile:1.7

# 阶段 1：在 Debian 12 构建环境编译纯 Rust 主控与同构节点分发二进制（Edition 2024）
FROM rust:1-bookworm AS builder

WORKDIR /src

COPY crates/ ./crates/

RUN cargo build --release --locked --manifest-path crates/Cargo.toml -p nexus-server -p nexus-node \
    && strip crates/target/release/nexus-server crates/target/release/nexus-node

# 阶段 2：无 Shell 的 Distroless 非 root 运行时镜像（UID/GID 65532，彻底消除容器内命令执行攻击面）
FROM gcr.io/distroless/cc-debian12:nonroot

COPY --from=builder /src/crates/target/release/nexus-server /usr/local/bin/nexus-server
COPY --from=builder /src/crates/target/release/nexus-node /usr/local/bin/nexus-node

# 强制禁用本机执行器，主控仅作为多租户公网中继与远端节点调度中心
ENV NEXUS_DISABLE_LOCAL_EXECUTOR=1 \
    NEXUS_MCP_CONFIG=/data/config.json \
    NEXUS_MCP_LOG_DIR=/data/logs

EXPOSE 8787

VOLUME ["/data"]

USER 65532:65532

ENTRYPOINT ["/usr/local/bin/nexus-server", "--mode", "hub", "--disable-local-executor", "--config", "/data/config.json"]
