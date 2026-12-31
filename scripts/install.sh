#!/bin/sh
# nexus-mcp 通用智能一键安装脚本（支持 macOS / Linux，自动识别架构与环境，双源优雅回退）
# 用法示例：
#   curl -fsSL https://raw.githubusercontent.com/eggacheb/nexus-mcp/main/scripts/install.sh | sh
#   curl -fsSL ... | sh -s -- --server https://mcp.example.com --code nxp1_xxx --mode auto --source auto
#   curl -fsSL ... | sh -s -- --mode headless --version 2.1.0
set -eu
umask 077

REPO="${NEXUS_REPO:-eggacheb/nexus-mcp}"
SERVER_URL="${NEXUS_SERVER_URL:-}"
PAIR_CODE="${NEXUS_PAIR_CODE:-}"
TICKET="${NEXUS_DIST_TICKET:-}"
MODE="${NEXUS_INSTALL_MODE:-auto}"
SOURCE="${NEXUS_INSTALL_SOURCE:-auto}"
VERSION="${NEXUS_VERSION:-}"
INSTALL_DIR="${NEXUS_INSTALL_DIR:-}"
DO_KNOCK=0

log() { printf "[nexus-install] %s
" "$1"; }
warn() { printf "[nexus-install] ⚠ %s
" "$1" >&2; }
fail() { printf "[nexus-install] ✗ 安装失败：%s
" "$1" >&2; exit 1; }

usage() {
  cat <<EOF
用法: install.sh [选项]
  --server <HUB_URL>     主控 Hub 地址（支持优先从服务端托管目录拉取）
  --code <PAIR_CODE>     一次性配对码（nxp1_...），用于服务端下载鉴权与自动配对
  --pair <PAIR_CODE>     同 --code，安装后自动执行 --install --pair
  --ticket <TICKET>      服务端 HMAC 短效签名票据
  --mode <auto|desktop|headless|node>
                         安装形态（默认 auto：macOS 装桌面端 .app，Linux 无桌面装 headless/node）
  --source <auto|server|github>
                         下载源策略（默认 auto：优先服务端，404/未托管时自动回退 GitHub Releases）
  --knock                安装完成后发起局域网免码敲门（仅 node/headless）
  --version <TAG>        指定 GitHub Releases 版本号（如 2.1.0 或 v2.1.0）
  --repo <OWNER/REPO>    指定 GitHub 仓库（默认 eggacheb/nexus-mcp）
  --install-dir <DIR>    自定义安装目录
  -h, --help             显示本帮助
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --server) [ $# -ge 2 ] || fail "--server 需要参数"; SERVER_URL="$2"; shift 2 ;;
    --code|--pair) [ $# -ge 2 ] || fail "$1 需要参数"; PAIR_CODE="$2"; shift 2 ;;
    --ticket) [ $# -ge 2 ] || fail "--ticket 需要参数"; TICKET="$2"; shift 2 ;;
    --mode) [ $# -ge 2 ] || fail "--mode 需要参数"; MODE="$2"; shift 2 ;;
    --source) [ $# -ge 2 ] || fail "--source 需要参数"; SOURCE="$2"; shift 2 ;;
    --version) [ $# -ge 2 ] || fail "--version 需要参数"; VERSION="$2"; shift 2 ;;
    --repo) [ $# -ge 2 ] || fail "--repo 需要参数"; REPO="$2"; shift 2 ;;
    --install-dir) [ $# -ge 2 ] || fail "--install-dir 需要参数"; INSTALL_DIR="$2"; shift 2 ;;
    --knock) DO_KNOCK=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) fail "未知参数：$1（使用 --help 查看用法）" ;;
  esac
done

case "$MODE" in auto|desktop|headless|node) ;; *) fail "不支持的 --mode：$MODE" ;; esac
case "$SOURCE" in auto|server|github) ;; *) fail "不支持的 --source：$SOURCE" ;; esac
if [ -n "$SERVER_URL" ]; then
  case "$SERVER_URL" in
    http://*|https://*) ;;
    *) fail "非法的 --server 地址（仅允许 http:// 或 https://）" ;;
  esac
  if printf "%s" "$SERVER_URL" | grep -Eq "[[:space:]'\"\`\$;]"; then
    fail "--server 地址包含非法字符"
  fi
fi
if [ -n "$PAIR_CODE" ]; then
  printf "%s" "$PAIR_CODE" | grep -Eq '^[A-Za-z0-9._-]+$' || fail "--pair/--code 格式非法"
fi
if [ -n "$TICKET" ]; then
  printf "%s" "$TICKET" | grep -Eq '^[A-Za-z0-9._-]+$' || fail "--ticket 格式非法"
fi

RAW_OS="$(uname -s)"
case "$RAW_OS" in
  Darwin) OS="macos" ;;
  Linux)  OS="linux" ;;
  *) fail "暂不支持的操作系统：$RAW_OS" ;;
esac

RAW_ARCH="$(uname -m)"
case "$RAW_ARCH" in
  x86_64|amd64) ARCH="x86_64" ;;
  arm64|aarch64) ARCH="aarch64" ;;
  *) fail "暂不支持的 CPU 架构：$RAW_ARCH" ;;
esac
# Apple Silicon Mac 若运行在 Rosetta 2 终端中，uname -m 会回报 x86_64，纠正为原生 aarch64
if [ "$OS" = "macos" ] && [ "$ARCH" = "x86_64" ]; then
  if [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = "1" ]; then
    ARCH="aarch64"
  fi
fi

if [ "$MODE" = "auto" ]; then
  if [ "$OS" = "macos" ]; then
    MODE="desktop"
  elif [ -n "${DISPLAY:-}" ] || [ -n "${WAYLAND_DISPLAY:-}" ]; then
    MODE="headless"
  else
    MODE="headless"
  fi
fi

log "检测环境：os=$OS arch=$ARCH mode=$MODE source=$SOURCE"

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print tolower($1)}'
  else
    fail "未找到 sha256sum 或 shasum，无法校验文件完整性"
  fi
}

resolve_github_release_tag() {
  if [ -n "$VERSION" ]; then
    VER="${VERSION#v}"
    TAG="v$VER"
  else
    EFF_URL="$(curl -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/$REPO/releases/latest" 2>/dev/null || true)"
    TAG=""
    case "$EFF_URL" in
      */releases/tag/*)
        TAG="${EFF_URL##*/releases/tag/}"
        TAG="${TAG%%[?#]*}"
        TAG="${TAG%/}"
        ;;
    esac
    if [ -z "$TAG" ]; then
      TAG="$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" 2>/dev/null | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1 || true)"
    fi
    [ -n "$TAG" ] || fail "无法从 GitHub Releases 获取最新版本，请通过 --version 显式指定"
    VER="${TAG#v}"
  fi
  printf "%s" "$VER" | grep -Eq '^[0-9]+.[0-9]+.[0-9]+([-.][A-Za-z0-9.-]+)?$' || fail "版本号格式不合法：$VER"
}

TMP_BASE="${TMPDIR:-/tmp}"
TMP_DIR="$(mktemp -d "${TMP_BASE%/}/nexus-install.XXXXXX")"
STAGED_APP=""
cleanup() {
  rm -rf "$TMP_DIR"
  if [ -n "$STAGED_APP" ]; then rm -rf "$STAGED_APP"; fi
}
trap cleanup EXIT INT TERM

CLEAN_SERVER="${SERVER_URL%/}"
AUTH_QS=""
if [ -n "$TICKET" ]; then
  AUTH_QS="&ticket=$TICKET"
elif [ -n "$PAIR_CODE" ]; then
  AUTH_QS="&code=$PAIR_CODE"
fi

verify_header_sha256() {
  _hdr="$1"; _file="$2"
  _exp="$(awk 'tolower($1)=="x-nexus-sha256:" {gsub(/\r/,"",$2); print tolower($2)}' "$_hdr" | tail -n 1)"
  [ -n "$_exp" ] || fail "服务端响应缺少 X-Nexus-Sha256 校验头，出于安全策略中止"
  _act="$(sha256_file "$_file")"
  [ "$_act" = "$_exp" ] || fail "SHA-256 校验失败（期望 $_exp，实际 $_act）"
}

install_macos_desktop_zip() {
  _zip="$1"
  _dest_root="${INSTALL_DIR:-$HOME/Applications}"
  _app_name="Nexus MCP.app"
  _data_dir="$HOME/Library/Application Support/nexus-mcp"
  _ctrl_file="$_data_dir/.tray-control.json"
  if [ -f "$_ctrl_file" ]; then
    _port="$(sed -n 's/.*"port"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$_ctrl_file" | head -n 1)"
    _tok="$(sed -n 's/.*"token"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$_ctrl_file" | head -n 1)"
    _pid="$(sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$_ctrl_file" | head -n 1)"
    if [ -n "$_port" ] && [ -n "$_tok" ] && [ -n "$_pid" ] && kill -0 "$_pid" 2>/dev/null && ps -p "$_pid" -o comm= 2>/dev/null | grep -q "nexus-mcp"; then
      log "优雅停止旧版托盘宿主 (pid=$_pid)"
      curl -fsS -m 3 -X POST -H "Content-Type: application/json" -H "X-Tray-Token: $_tok" -d '{"includeTunnel":true}' "http://127.0.0.1:${_port}/quit" >/dev/null 2>&1 || true
      _i=0
      while [ "$_i" -lt 25 ]; do
        kill -0 "$_pid" 2>/dev/null || break
        /bin/sleep 0.2
        _i=$((_i + 1))
      done
    fi
  fi
  mkdir -p "$_dest_root" "$TMP_DIR/extracted"
  ditto -x -k "$_zip" "$TMP_DIR/extracted"
  [ -d "$TMP_DIR/extracted/$_app_name" ] || fail "解压后未找到 $_app_name"
  _dest_app="$_dest_root/$_app_name"
  STAGED_APP="$_dest_root/.${_app_name}.new.$$"
  _prev_app="$_dest_root/.${_app_name}.prev.$$"
  rm -rf "$STAGED_APP" "$_prev_app"
  ditto "$TMP_DIR/extracted/$_app_name" "$STAGED_APP"
  xattr -cr "$STAGED_APP" 2>/dev/null || true
  if [ -d "$_dest_app" ]; then mv "$_dest_app" "$_prev_app"; fi
  if ! mv "$STAGED_APP" "$_dest_app"; then
    rm -rf "$STAGED_APP"; STAGED_APP=""
    if [ -d "$_prev_app" ]; then mv "$_prev_app" "$_dest_app" || true; fi
    fail "替换 $_dest_app 失败，已恢复旧版"
  fi
  STAGED_APP=""
  rm -rf "$_prev_app"
  log "✓ 已安装至 $_dest_app（已清理 quarantine 属性并保留原有配置）"
  printf "启动方式：open \"%s\"
" "$_dest_app"
}

post_install_node() {
  _bin="$1"
  if [ -n "$PAIR_CODE" ]; then
    log "使用配对码自动接入主控…"
    if [ -n "$CLEAN_SERVER" ]; then
      "$_bin" --install --server "$CLEAN_SERVER" --pair "$PAIR_CODE"
    else
      "$_bin" --install --pair "$PAIR_CODE"
    fi
  elif [ "$DO_KNOCK" = "1" ] && [ -n "$CLEAN_SERVER" ]; then
    log "发起局域网免码敲门…"
    "$_bin" --install --knock "$CLEAN_SERVER"
  else
    log "二进制已就绪：$_bin"
  fi
}

try_download_from_server() {
  [ -n "$CLEAN_SERVER" ] && [ "$SOURCE" != "github" ] || return 1
  _manifest_url="$CLEAN_SERVER/node/manifest?os=$OS&arch=$ARCH$AUTH_QS"
  log "探测主控托管能力：$_manifest_url"
  _m_code="$(curl -sSL -w '%{http_code}' "$_manifest_url" -o "$TMP_DIR/manifest.json" 2>/dev/null || echo 000)"
  if [ "$_m_code" = "200" ]; then
    if grep -q '"available"[[:space:]]*:[[:space:]]*false' "$TMP_DIR/manifest.json" 2>/dev/null; then
      warn "主控未启用或未预置 $OS/$ARCH 安装包（available=false）"
      return 1
    fi
  elif [ "$_m_code" = "404" ]; then
    warn "主控未开放托管分发（HTTP 404），准备回退 GitHub Releases"
    return 1
  fi
  if [ "$MODE" = "desktop" ] && [ "$OS" = "macos" ]; then
    _pkg_url=""
    _use_cdn=0
    _manifest_sha=""
    if [ -f "$TMP_DIR/manifest.json" ]; then
      _pkg_url="$(sed -n 's/.*"cdnUrl"[[:space:]]*:[[:space:]]*"\(https:\/\/[^"]*\)".*/\1/p' "$TMP_DIR/manifest.json" | head -n 1 || true)"
      _manifest_sha="$(sed -n 's/.*"sha256"[[:space:]]*:[[:space:]]*"\([0-9a-fA-F]\{64\}\)".*/\1/p' "$TMP_DIR/manifest.json" | head -n 1 | tr '[:upper:]' '[:lower:]' || true)"
    fi
    if [ -z "$_pkg_url" ]; then
      _pkg_url="$CLEAN_SERVER/node/pkg?name=$OS-$ARCH$AUTH_QS"
    else
      _use_cdn=1
      log "命中外部 HTTPS CDN 加速地址：$_pkg_url"
    fi
    _code="$(curl -sSL --retry 3 --retry-delay 1 -D "$TMP_DIR/pkg.hdr" -w '%{http_code}' "$_pkg_url" -o "$TMP_DIR/pkg.zip" 2>/dev/null || echo 000)"
    if [ "$_code" = "200" ]; then
      if [ "$_use_cdn" = "1" ]; then
        [ -n "$_manifest_sha" ] || fail "外部 CDN 下载缺少 manifest sha256 校验值，中止安装"
        _act_sha="$(sha256_file "$TMP_DIR/pkg.zip")"
        [ "$_act_sha" = "$_manifest_sha" ] || fail "外部 CDN 安装包 SHA-256 校验失败"
      else
        verify_header_sha256 "$TMP_DIR/pkg.hdr" "$TMP_DIR/pkg.zip"
      fi
      install_macos_desktop_zip "$TMP_DIR/pkg.zip"
      return 0
    fi
    return 1
  fi
  _bin_url="$CLEAN_SERVER/node/bin?os=$OS&arch=$ARCH$AUTH_QS"
  _code="$(curl -sSL --retry 3 --retry-delay 1 -D "$TMP_DIR/bin.hdr" -w '%{http_code}' "$_bin_url" -o "$TMP_DIR/nexus-node" 2>/dev/null || echo 000)"
  if [ "$_code" = "200" ]; then
    verify_header_sha256 "$TMP_DIR/bin.hdr" "$TMP_DIR/nexus-node"
    if [ "$OS" = "macos" ]; then _ndir="${INSTALL_DIR:-$HOME/Library/Application Support/nexus-mcp-node}"
    else _ndir="${INSTALL_DIR:-$HOME/.local/share/nexus-mcp-node}"; fi
    mkdir -p "$_ndir"
    chmod 755 "$TMP_DIR/nexus-node"
    mv -f "$TMP_DIR/nexus-node" "$_ndir/nexus-node"
    log "✓ 已从主控高速拉取并校验 $_ndir/nexus-node"
    post_install_node "$_ndir/nexus-node"
    return 0
  fi
  return 1
}

download_from_github() {
  resolve_github_release_tag
  _gh_base="https://github.com/$REPO/releases/download/$TAG"
  if [ "$OS" = "macos" ] && [ "$ARCH" = "aarch64" ]; then
    _pkg="nexus-mcp-${VER}-darwin-arm64.zip"
    _sum="SHA256SUMS-darwin-arm64.txt"
  elif [ "$OS" = "linux" ] && [ "$ARCH" = "x86_64" ]; then
    _pkg="nexus-mcp-headless-${VER}-linux-x64.tar.gz"
    _sum="SHA256SUMS-linux-x64.txt"
  else
    fail "GitHub Releases 暂无 $OS/$ARCH 官方预编译包，请从源码构建或使用服务端托管分发"
  fi
  log "从 GitHub Releases 下载 $_pkg ($TAG)"
  curl -fsSL --retry 3 --retry-delay 1 "$_gh_base/$_pkg" -o "$TMP_DIR/$_pkg"
  curl -fsSL "$_gh_base/$_sum" -o "$TMP_DIR/$_sum"
  _exp="$(awk -v f="$_pkg" '$2 == f || $2 == ("*" f) { print tolower($1); exit }' "$TMP_DIR/$_sum")"
  [ -n "$_exp" ] || fail "在 $_sum 中未找到 $_pkg 的校验和"
  _act="$(sha256_file "$TMP_DIR/$_pkg")"
  [ "$_act" = "$_exp" ] || fail "SHA-256 校验失败（期望 $_exp，实际 $_act）"
  log "✓ SHA-256 校验通过"
  if [ "$OS" = "macos" ] && [ "$MODE" = "desktop" ]; then
    install_macos_desktop_zip "$TMP_DIR/$_pkg"
    return 0
  fi
  mkdir -p "$TMP_DIR/out"
  case "$_pkg" in
    *.zip) unzip -q -o "$TMP_DIR/$_pkg" -d "$TMP_DIR/out" ;;
    *.tar.gz) tar -xzf "$TMP_DIR/$_pkg" -C "$TMP_DIR/out" ;;
  esac
  if [ "$OS" = "macos" ]; then _ndir="${INSTALL_DIR:-$HOME/Library/Application Support/nexus-mcp-node}"
  else _ndir="${INSTALL_DIR:-$HOME/.local/share/nexus-mcp-node}"; fi
  mkdir -p "$_ndir"
  _found="$(find "$TMP_DIR/out" -type f \( -name "nexus-node" -o -name "nexus-server" \) | head -n 1 || true)"
  [ -n "$_found" ] || fail "解压后未找到 nexus-node 或 nexus-server 可执行文件"
  _target="$_ndir/$(basename "$_found")"
  cp "$_found" "$_target"
  chmod 755 "$_target"
  log "✓ 已安装至 $_target"
  post_install_node "$_target"
}

if [ -n "$CLEAN_SERVER" ] && [ "$SOURCE" != "github" ]; then
  if try_download_from_server; then
    exit 0
  fi
  if [ "$SOURCE" = "server" ]; then
    fail "指定了 --source server，但主控未能提供 $OS/$ARCH 安装包"
  fi
  log "主控未托管当前平台包，自动无缝回退至 GitHub Releases…"
fi

download_from_github
