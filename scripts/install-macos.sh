#!/bin/sh
# nexus-mcp macOS (Apple Silicon / darwin-arm64) 零成本安装脚本
# 用法：curl -fsSL https://raw.githubusercontent.com/eggacheb/nexus-mcp/main/scripts/install-macos.sh | sh
# 可选指定版本：curl -fsSL https://raw.githubusercontent.com/eggacheb/nexus-mcp/main/scripts/install-macos.sh | NEXUS_VERSION=0.3.0 sh
set -eu

REPO="${NEXUS_REPO:-eggacheb/nexus-mcp}"
INSTALL_ROOT="${NEXUS_INSTALL_DIR:-$HOME/Applications}"
APP_NAME="Nexus MCP.app"
DATA_DIR="$HOME/Library/Application Support/nexus-mcp"
CONTROL_FILE="$DATA_DIR/.tray-control.json"

fail() {
  printf '安装失败：%s\n' "$1" >&2
  exit 1
}

OS_NAME="$(uname -s)"
ARCH_NAME="$(uname -m)"
if [ "$OS_NAME" != "Darwin" ]; then
  fail "本脚本仅支持 macOS（当前系统：$OS_NAME）。"
fi
if [ "$ARCH_NAME" != "arm64" ]; then
  fail "按 ADR-0014，官方预编译包仅支持 Apple Silicon (arm64)，当前架构为 $ARCH_NAME。Intel Mac 请自行从源码构建。"
fi

VERSION="${NEXUS_VERSION:-${1:-}}"
if [ -z "$VERSION" ]; then
  # 优先从 releases/latest 重定向 URL 提取 tag，避开未认证 GitHub REST API 的 60 次/小时限流
  EFFECTIVE_URL="$(curl -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/$REPO/releases/latest" 2>/dev/null || true)"
  case "$EFFECTIVE_URL" in
    */releases/tag/*)
      TAG="${EFFECTIVE_URL##*/releases/tag/}"
      TAG="${TAG%%[?#]*}"
      TAG="${TAG%/}"
      ;;
    *)
      TAG=""
      ;;
  esac
  if [ -z "$TAG" ]; then
    API_URL="https://api.github.com/repos/$REPO/releases/latest"
    TAG="$(curl -fsSL "$API_URL" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"
  fi
  if [ -z "$TAG" ]; then
    fail "无法从 GitHub Releases 获取最新版本，请通过 NEXUS_VERSION=x.y.z 显式指定版本号。"
  fi
  VERSION="${TAG#v}"
else
  VERSION="${VERSION#v}"
  TAG="v$VERSION"
fi
if ! printf '%s' "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+([-.][A-Za-z0-9.-]+)?$'; then
  fail "版本号格式不合法：$VERSION（示例：0.3.0）"
fi

ZIP_NAME="nexus-mcp-${VERSION}-darwin-arm64.zip"
SUM_NAME="SHA256SUMS-darwin-arm64.txt"
BASE_URL="https://github.com/$REPO/releases/download/$TAG"

TMP_BASE="${TMPDIR:-/tmp}"
TMP_DIR="$(mktemp -d "${TMP_BASE%/}/nexus-mcp-install.XXXXXX")"
STAGED_APP=""
cleanup() {
  rm -rf "$TMP_DIR"
  if [ -n "$STAGED_APP" ]; then
    rm -rf "$STAGED_APP"
  fi
}
trap cleanup EXIT INT TERM

printf '== 下载 %s (%s)\n' "$ZIP_NAME" "$TAG"
curl -fsSL "$BASE_URL/$ZIP_NAME" -o "$TMP_DIR/$ZIP_NAME"
curl -fsSL "$BASE_URL/$SUM_NAME" -o "$TMP_DIR/$SUM_NAME"

printf '== 校验 SHA-256 (%s)\n' "$SUM_NAME"
EXPECTED_SHA="$(awk -v f="$ZIP_NAME" '$2 == f || $2 == ("*" f) { print $1; exit }' "$TMP_DIR/$SUM_NAME")"
if [ -z "$EXPECTED_SHA" ]; then
  fail "在 $SUM_NAME 中找不到 $ZIP_NAME 的校验和记录。"
fi
ACTUAL_SHA="$(shasum -a 256 "$TMP_DIR/$ZIP_NAME" | awk '{ print $1 }')"
if [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
  fail "SHA-256 校验失败（期望 $EXPECTED_SHA，实际 $ACTUAL_SHA），已中止安装。"
fi

# 升级覆盖前优先通过 .tray-control.json 优雅停止旧实例，绝不触碰 DATA_DIR 下的 config.json 与 oauth-store.json
if [ -f "$CONTROL_FILE" ]; then
  CTRL_PORT="$(sed -n 's/.*"port"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$CONTROL_FILE" | head -n 1)"
  CTRL_TOKEN="$(sed -n 's/.*"token"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$CONTROL_FILE" | head -n 1)"
  CTRL_PID="$(sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$CONTROL_FILE" | head -n 1)"
  if [ -n "$CTRL_PORT" ] && [ -n "$CTRL_TOKEN" ] && [ -n "$CTRL_PID" ] && kill -0 "$CTRL_PID" 2>/dev/null \
    && ps -p "$CTRL_PID" -o comm= 2>/dev/null | grep -q 'nexus-mcp'; then
    printf '== 优雅停止旧版托盘宿主 (pid=%s)\n' "$CTRL_PID"
    curl -fsS -m 3 -X POST \
      -H "Content-Type: application/json" \
      -H "X-Tray-Token: $CTRL_TOKEN" \
      -d '{"includeTunnel":true}' \
      "http://127.0.0.1:${CTRL_PORT}/quit" >/dev/null 2>&1 || true
    i=0
    while [ "$i" -lt 25 ]; do
      if ! kill -0 "$CTRL_PID" 2>/dev/null; then
        break
      fi
      /bin/sleep 0.2
      i=$((i + 1))
    done
    if kill -0 "$CTRL_PID" 2>/dev/null; then
      fail "旧版托盘宿主 (pid=$CTRL_PID) 在 5 秒内未退出，请先在菜单栏手动退出后再重试安装。"
    fi
  fi
fi

printf '== 安装至 %s/%s\n' "$INSTALL_ROOT" "$APP_NAME"
mkdir -p "$INSTALL_ROOT"
EXTRACT_DIR="$TMP_DIR/extracted"
mkdir -p "$EXTRACT_DIR"
ditto -x -k "$TMP_DIR/$ZIP_NAME" "$EXTRACT_DIR"
if [ ! -d "$EXTRACT_DIR/$APP_NAME" ]; then
  fail "解压后未找到 $APP_NAME。"
fi

DEST_APP="$INSTALL_ROOT/$APP_NAME"
STAGED_APP="$INSTALL_ROOT/.${APP_NAME}.new.$$"
PREV_APP="$INSTALL_ROOT/.${APP_NAME}.prev.$$"
rm -rf "$STAGED_APP" "$PREV_APP"
ditto "$EXTRACT_DIR/$APP_NAME" "$STAGED_APP"
if [ -d "$DEST_APP" ]; then
  mv "$DEST_APP" "$PREV_APP"
fi
if ! mv "$STAGED_APP" "$DEST_APP"; then
  rm -rf "$STAGED_APP"
  STAGED_APP=""
  if [ -d "$PREV_APP" ]; then
    mv "$PREV_APP" "$DEST_APP" || true
  fi
  fail "无法将新版 $APP_NAME 替换到 $DEST_APP，已恢复旧版。"
fi
STAGED_APP=""
rm -rf "$PREV_APP"

printf '\n安装完成：%s\n' "$DEST_APP"
printf '运行数据与配置目录：%s（升级已保留原有配置与凭证）\n' "$DATA_DIR"
printf '启动方式：open "%s"\n' "$DEST_APP"
