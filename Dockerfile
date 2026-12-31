# syntax=docker/dockerfile:1.7

# 阶段 1：在 Debian 12 构建环境编译纯 Rust 服务端主控
# 可选构建参数 WITH_CLIENT_DIST=1 用于标记预置客户端分发构建（默认 0 保持纯净零膨胀）
FROM rust:1-bookworm AS builder

ARG WITH_CLIENT_DIST=0

WORKDIR /src

COPY crates/ ./crates/

RUN cargo build --release --locked --manifest-path crates/Cargo.toml -p nexus-server \
    && strip crates/target/release/nexus-server \
    && mkdir -p /opt/nexus-dist \
    && if [ "$WITH_CLIENT_DIST" = "1" ]; then touch /opt/nexus-dist/.dist-enabled; fi

# 阶段 2：无 Shell 的 Distroless 非 root 运行时镜像（UID/GID 65532）
FROM gcr.io/distroless/cc-debian12:nonroot

COPY --from=builder /src/crates/target/release/nexus-server /usr/local/bin/nexus-server
COPY --from=builder --chown=65532:65532 /opt/nexus-dist /opt/nexus-dist

# 默认开启纯中继隔离模式（NEXUS_DISABLE_NODE_DIST=1，客户端自动回退 GitHub Releases）；
# 将 NEXUS_DISABLE_NODE_DIST 设为 0 并把客户端产物放入 /data/node-dist（或指定 NEXUS_DIST_DIR）即可开启服务端托管分发。
# 首次开启分发时自动在 /data/dist-secret.key 生成随机 HMAC-SHA256 签名密钥防爬虫盗刷（也可通过 NEXUS_DIST_SECRET 显式指定）。
ENV NEXUS_DISABLE_LOCAL_EXECUTOR=1 \
    NEXUS_DISABLE_NODE_DIST=1 \
    NEXUS_MCP_CONFIG=/data/config.json \
    NEXUS_MCP_LOG_DIR=/data/logs

EXPOSE 8787

VOLUME ["/data"]

USER 65532:65532

# 移除硬编码的 --disable-node-dist，完全交由 NEXUS_DISABLE_NODE_DIST 环境变量动态控制
ENTRYPOINT ["/usr/local/bin/nexus-server", "--mode", "hub", "--disable-local-executor", "--config", "/data/config.json"]
