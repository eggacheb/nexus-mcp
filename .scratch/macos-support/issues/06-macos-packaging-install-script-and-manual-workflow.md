# 06: macOS `darwin-arm64` Node SEA / `.app` 打包、`scripts/install-macos.sh` 与完整手动发布 workflow

**What to build:** 打通零成本 Apple Silicon（`darwin-arm64`）打包、无头冒烟、安装脚本与手动发布闭环：扩展 `scripts/package.ts` 与 `scripts/smoke-package.ts` 在 macOS 上产出 ad-hoc 签名的 Node SEA `nexus-server` 与三件套 `Nexus MCP.app`（`ditto` 打 `darwin-arm64.zip` + 独立校验和 `SHA256SUMS-darwin-arm64.txt`），新增免浏览器 quarantine 的 `scripts/install-macos.sh`（`curl | sh` 装入 `~/Applications/Nexus MCP.app`），在 `scripts/release.mjs` Release Notes 模板补充 macOS 安装指引，并扩展 `.github/workflows/build-macos.yml` 完成全量 `npm run check`、打包、无头 `package:smoke` 与附挂产物到 Draft Release。

**Blocked by:** 03-macos-panel-tunnel-and-proxy, 05-macos-menubar-tray-backend

**Status:** done

## Acceptance Criteria

- [x] `scripts/package.ts` 支持 `darwin-arm64`（含 `--stage-only`，建议将 macOS 打包逻辑拆为独立子模块避免单文件发散变化）：构建 Rust **执行层**与**托盘宿主**，对 Node SEA 执行 `codesign --remove-signature` → `postject --macho-segment-name NODE_SEA` → `codesign --sign -`，并对三件套全部完成 ad-hoc 签名；提供高分辨率（如 1024×1024，切勿直接放大 `src/icon.ts` 的 64×64 PNG）源图并在打包期用 macOS `sips` + `iconutil` 生成 `Contents/Resources/nexus-mcp.icns`（或在 `assets/` 预置高分辨率 `.icns`），组装 `Nexus MCP.app`（`Contents/MacOS/{nexus-mcp, nexus-server, nexus-executor}`、`Contents/Resources/nexus-mcp.icns`、`Info.plist` 含 `CFBundleIconFile`、`LSUIElement = true` 及 Desktop/Documents/Downloads TCC 描述），经 `ditto -c -k --keepParent` 产出 `nexus-mcp-<ver>-darwin-arm64.zip` 与独立校验和 `SHA256SUMS-darwin-arm64.txt`（绝不覆盖 Windows `SHA256SUMS.txt`）；Windows 打包链保持不变。
- [x] `scripts/smoke-package.ts` 跨平台化：macOS 下定位 `Nexus MCP.app/Contents/MacOS/{nexus-mcp,nexus-server,nexus-executor}`，在精简环境注入隔离的临时 `HOME`、`TMPDIR`、`PATH=/usr/bin:/bin` 并以 `NEXUS_TRAY_HEADLESS=1` 拉起三件套，验证首次运行在 `$HOME/Library/Application Support/nexus-mcp/` 生成 `config.json` 与 `workspace/`（不污染 `.app` 内部）、`/health`、MCP 工具调用与退出全停；同步解除 04 票在 `tests/deploy-local.test.ts` 中对 macOS `package:stage` 的中间态条件守卫。
- [x] 新增 `scripts/install-macos.sh`（严格兼容 POSIX `#!/bin/sh`，支持 `curl -fsSL ... | sh` 与 `curl -fsSL ... | bash`）：校验 `uname -m == arm64`（非 `arm64` 给出清晰报错）、下载指定或最新 Release 的 `nexus-mcp-<ver>-darwin-arm64.zip` 与 `SHA256SUMS-darwin-arm64.txt` 核验 SHA-256、升级覆盖前优先经 `.tray-control.json` 优雅停止旧实例且绝不触碰 `~/Library/Application Support/nexus-mcp/` 下的用户配置与凭证，解压安装至 `~/Applications/Nexus MCP.app`。
- [x] `scripts/release.mjs` 保持 Windows 本机创建 Draft Release 的既有产物契约（确保 `tests/release.test.ts` 在 Windows 与 macOS 均全绿），仅在 Release Notes 模板中补充 macOS `curl | sh` 安装命令及浏览器手动下载的 `xattr -dr com.apple.quarantine` 放行说明；同步更新 `README.md` 补充 macOS 安装、菜单栏、`LaunchAgents` 与 `xattr` 指引。
- [x] 扩展 03 票落地的 `.github/workflows/build-macos.yml`（继续严格**仅限 `workflow_dispatch`**，声明 `permissions: contents: write`，接收可选 `release_tag` 参数）：在 `macos-arm64` runner 上依次跑全量 `npm run check`、打包 `darwin-arm64.zip` + `SHA256SUMS-darwin-arm64.txt`、跑 `npm run package:smoke`；当 `release_tag` 非空时上传产物与独立校验和至对应 Draft Release，留空则仅执行构建与验绿跳过上传。
- [x] `tests/packaging.test.ts` 与 `tests/release.test.ts` 覆盖 macOS 打包清单、`build-macos.yml` 仅允许 `workflow_dispatch` 静态断言与发布说明模板校验，Windows 本机 `npm run check` 全绿。

## Comments

- AC1（macOS `darwin-arm64` 打包子模块、Node SEA ad-hoc 签名、1024×1024 源图 + `icns`、`Info.plist` 与独立 `SHA256SUMS-darwin-arm64.txt`）：`scripts/package-macos.ts`、`scripts/package.ts`；对应测试 `tests/packaging.test.ts`「macOS 打包清单、install-macos.sh 与 build-macos.yml 符合 ADR-0014 与 ADR-0003 边界」。
- AC2（`scripts/smoke-package.ts` 跨平台化与解除 `tests/deploy-local.test.ts` 中间态守卫）：`scripts/smoke-package.ts`、`tests/deploy-local.test.ts`；对应测试 `tests/deploy-local.test.ts` 2 条全绿。
- AC3（POSIX `scripts/install-macos.sh`）：`scripts/install-macos.sh`；已通过 `sh -n scripts/install-macos.sh` 语法校验及 `tests/packaging.test.ts` 静态断言。
- AC4（`scripts/release.mjs` Release Notes 与 `README.md`）：`scripts/release.mjs`、`README.md`；对应测试 `tests/release.test.ts`「Release Notes 模板包含 macOS curl|sh 安装命令与 xattr 放行说明」及 `tests/packaging.test.ts`。
- AC5 & AC6（完整手动触发 `.github/workflows/build-macos.yml` 与全量验证）：`.github/workflows/build-macos.yml`、`tests/packaging.test.ts`、`tests/release.test.ts`。

## References (只读参考，严禁在 `cankaoproject/` 内修改或构建)

- `docs/research/macos-support.md`
- `docs/research/codex-opencode-cross-platform.md`
- `docs/adr/0014-macos-support-and-zero-cost-distribution.md`
- `docs/adr/0003-no-github-actions.md`
- `cankaoproject/opencode/.github/workflows/publish.yml`
