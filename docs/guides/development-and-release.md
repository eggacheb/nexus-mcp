# 开发、本地构建与三平台发布指南

本指南面向希望从源码编译、隔离调试、本机**热切换**或发布 Windows / macOS / Linux 预编译包的开发者。动手改代码前，建议先速读根目录的 `AGENTS.md` 与 `GLOSSARY.md`。

> **本地日常检查 + 仅 tag 触发三平台发版 CI（ADR-0003）**：日常开发与 PR 检查全部在本地执行 `npm run check`，严禁在 GitHub Actions 中配置 `branches` / `pull_request` / `schedule` 自动触发器。正式发版时，推送 `v*` 版本 tag 会自动触发 `.github/workflows/release.yml` 并行产出 Windows (`x64` setup + portable zip)、macOS (`darwin-arm64` zip) 与 Linux (`x64` musl 静态 headless tar.gz) 并发布 GitHub Release；同时保留本地打包脚本与 Codemagic（`codemagic.yaml`）手动备用通道。

---

## 一、环境准备与目录结构

### 1. 打包与开发环境要求

目标运行机器不需要任何运行时环境；开发机与打包机需要：

- **Rust 工具链**（由根目录 `rust-toolchain.toml` 锁定版本，含 `clippy` 与 `aarch64-apple-darwin` 交叉检查目标）
- **Node.js >= 22.13** 与 **pnpm**（仅用于 `web/` React 19 + Vite 前端构建及 `scripts/` 打包/发布/诊断脚本；Rust 后端不依赖 Node 运行时）
- **Windows**：安装 [Git for Windows](https://git-scm.com/download/win)（提供 `git-bash`）；发布 GitHub Release 需安装并登录 `gh`（GitHub CLI）；打包 Linux 无头包可选启用 WSL
- **macOS 远端打包**：需配置 GitLab 镜像远端（`gitlab`）与 Codemagic 个人 API 令牌（详见第五节）

克隆仓库后，先安装前端依赖并启用本地 Git 提交钩子（每台机器只需执行一次）：

```bash
pnpm --dir web install
git config core.hooksPath scripts/hooks
```

### 2. 核心目录分层

| 目录 / 文件 | 职责 |
|---|---|
| `crates/executor/` | Rust **执行层**：唯一直接访问**沙箱根**磁盘与派生子进程的库/二进制（支持**主控**进程内 0ms 直调） |
| `crates/hub/` | Rust **主控**：MCP 协议、11 个内置工具、OAuth 2.1、SQLite `history.db`、**工作节点**反向 WebSocket、**审批小窗**仲裁、**隧道**编排、HTTP **上游 MCP** 聚合与纯 JSON 管理接口 |
| `crates/node/` | Rust 独立**工作节点**（`nexus-node`） |
| `crates/server/` | Rust 独立**无头服务端**（`nexus-server`）与真启动集成冒烟测试（`tests/smoke.rs`） |
| `crates/tray/` | Rust 纯进程生命周期与**热切换**监管库 |
| `src-tauri/` | Tauri 2 跨平台桌面端（`nexus-mcp`），经 Cargo feature `local-engine` 实现本地一体化与远程纯客户端编译期隔离 |
| `web/` | React 19 + Vite 桌面前端 UI（TypeScript 严格仅用于此目录） |
| `scripts/` | 隔离试跑（`dev-isolated.mjs`）、脚本测试自动发现（`run-script-tests.mjs`）、三平台打包与冒烟（`package.mjs` / `package-linux-wsl.mjs`）、本机热切换（`deploy-local.mjs`）、发布（`release.mjs` / `build-macos-codemagic.mjs`）、macOS 交叉检查（`lint-rs-macos.mjs`）与 Git 钩子 |
| `docs/guides/` | 面向终端用户与开发者的详细教程 |
| `docs/adr/` | 架构决策记录（ADR） |

---

## 二、日常开发、隔离试跑与本地门禁

### 1. 常用命令

```bash
npm run dev:isolated  # 随机临时端口 + 临时目录隔离试跑，绝不碰宿主机在线服务与仓库根 config.json
npm run dev:web       # 前端 Vite 热更新开发服务器
npm run typecheck     # web/ 前端 TypeScript 类型检查
npm run build:web     # 构建 web/ 前端静态资源
npm run build:server  # 编译 nexus-server Release 二进制（Linux 无头包打包脚本另行以 musl 静态编译 nexus-server + nexus-node）
npm run build:desktop # 构建前端并编译完整版 Tauri 桌面端（含 local-engine）
npm run build:client  # 构建前端并编译远程纯客户端版 Tauri 桌面端（不含 local-engine）
npm run build         # build:server + build:desktop
npm run lint:rs       # Rust workspace + src-tauri 双特性 clippy（-D warnings）
npm run lint:rs:macos # 交叉检查 aarch64-apple-darwin clippy（-D warnings）
npm run test:rs       # 运行全部 crates + src-tauri 单元与集成测试（含 smoke.rs）
npm run test:scripts  # 自动发现并运行全部 scripts/*.test.mjs 脚本契约测试
npm run check         # 本地完整 CI：build:web + lint:rs + lint:rs:macos + test:rs + test:scripts + 写入 .git/last-check-ok
```

> **Windows 重编译锁文件提示**：如果旧的 `crates/target/release/nexus-executor.exe` 正被占用导致 `cargo build --release` 报 `os error 5`，将其原地重命名为 `nexus-executor.running.exe` 即可解锁。

### 2. 提交钩子与 `.git/last-check-ok` 印记

启用 `scripts/hooks` 后：

- **`pre-commit`**：拦截误暂存的 `target/` 产物、非 `release.yml` 的 GitHub Actions 工作流（或含非 tag 触发器的修改）、隐私字面量、`GLOSSARY.md` 禁用术语、外部项目残留与文档漂移，并执行 `npm run typecheck` + `npm run lint:rs`。
- **`pre-push`**：执行全量 `npm run check`。当工作区干净且 `HEAD` 与 `.git/last-check-ok` 一致时会自动跳过重复检查。严禁使用 `--no-verify` 绕过钩子。

---

## 三、本机一键热切换（Windows 日常部署）

如果你本机已经通过安装包在 `%LOCALAPPDATA%\Programs\nexus-mcp\` 常驻运行桌面端，改完源码后直接执行：

```bash
npm run deploy:local
```

脚本会依次执行四件套最小打包（`build/package/`：`nexus-mcp.exe`、`nexus-server.exe`、`nexus-node.exe`、`nexus-executor.exe`）、隔离端口 `package:smoke` 冒烟，再通过**托盘宿主**完成原子换核：
- 保持当前公网**隧道**不断线，不修改 `config.json` 与 `oauth-store.json`；
- 10 秒内 `/health` 未就绪会自动回滚到上一版本；
- 刚跑完打包且未改源码时可加 `--reuse-stage` 跳过重复编译；需跳过冒烟快速切换时可运行 `npm run deploy:fast`（即 `node scripts/deploy-local.mjs --skip-smoke`）；
- **自举安全闸门**：若在 `nexus-executor` 派生的 shell 子进程中（`NEXUS_IN_EXECUTOR=1`）执行热切换且委托**托盘宿主**失败，或控制面返回 `409` 冷却 / 已建连传输异常，`deploy-local.mjs` 会主动阻断本地 `spawn` 回退以保旧实例不中断（此时直接在本机终端执行 `npm run deploy:local -- --reuse-stage` 即可）。

---

## 四、Windows / Linux 本地打包与发布

### 1. 本地打包与成品冒烟

```bash
npm run package:stage          # 仅组装 build/package/ 桌面双二进制（跳过 NSIS）
npm run package                # 产出 release/ 下 Windows NSIS 安装包、绿色便携 zip 与 SHA256SUMS.txt
npm run package:smoke          # 隔离临时端口实测打包产物的 /health、initialize、tools/list 与 tools/call read
npm run package:linux:headless # 经 WSL2 以 x86_64-unknown-linux-musl 静态编译打包 release/nexus-mcp-headless-<版本>-linux-x64.tar.gz 及校验和
```

### 2. 一键创建 / 更新 GitHub Release

`scripts/release.mjs` 会同步 5 类版本号（`package.json`、`web/package.json`、`crates/Cargo.toml`、`src-tauri/Cargo.toml`、`src-tauri/tauri.conf.json`）、执行全量检查（命中 `.git/last-check-ok` 自动复用）、打包并生成 `release/SHA256SUMS.txt`，然后调用本机 `gh` 创建 Release（**默认创建 Draft 草稿**）：

```bash
# 1. 创建 Draft 草稿（推荐，支持附带版本副标题与更新亮点）
npm run release -- 2.0.0-alpha.1 --subtitle "纯 Rust 桌面端试跑" --highlights-file .scratch/highlights.md

# 2. 已有 Draft 需要替换产物并转为正式发布
npm run release -- --update-draft --publish

# 3. 直接发布正式版（跳过 Draft）
npm run release -- 2.0.0 --subtitle "正式发布" --highlights-file .scratch/highlights.md --publish
```

---

## 五、三平台发版：Tag 自动发版 CI 与手动备用通道

### 1. 推荐：推送 `v*` Tag 触发 GitHub Actions 三平台并行发版

`.github/workflows/release.yml` 仅在推送 `v*` tag 时触发（绝不在普通分支 push 或 PR 时运行），并行构建并发布以下 5 个核心产物与 3 份校验和：

- **Windows (`x64`)**：`nexus-mcp_<版本>_x64-setup.exe`、`nexus-mcp-<版本>-win64.zip`、`SHA256SUMS.txt`
- **macOS (`darwin-arm64`)**：`nexus-mcp-<版本>-darwin-arm64.zip`、`SHA256SUMS-darwin-arm64.txt`
- **Linux (`x64` 桌面端 + Headless)**：`nexus-mcp-<版本>-linux-x64.tar.gz`、`nexus-mcp-headless-<版本>-linux-x64.tar.gz`（musl 全静态）、`SHA256SUMS-linux-x64.txt`

```bash
# 确认 9 份清单版本已同步且本地 npm run check 全绿后打 tag 并推送
git tag v2.1.0
git push origin v2.1.0
```

### 2. 手动备用通道：Codemagic 构建 macOS (`darwin-arm64`)

若需在不打 tag 时单独拉起 macOS 构建，仍可使用 GitLab 私有镜像仓 + Codemagic 免费版（`codemagic.yaml`，仅手动触发）：

1. 配置本机用户级环境变量 `CODEMAGIC_API_TOKEN` 与 `CODEMAGIC_APP_ID`（**切勿写入仓库文件或 `config.json`**）。
2. 推送分支并手动触发：

```bash
git push gitlab <分支名>
npm run package:macos:remote -- --branch <分支名>
(cd release && sha256sum -c SHA256SUMS-darwin-arm64.txt)
gh release upload v2.1.0 release/nexus-mcp-2.1.0-darwin-arm64.zip release/SHA256SUMS-darwin-arm64.txt --clobber
```

---

## 六、`v2.0.0-alpha` → `v2.0.0` 切主 5 项硬放行清单

先在 `v2-desktop` 分支发布 `v2.0.0-alpha`（GitHub Pre-release）进行数日真实日用试跑；以下 5 项全部通过后方可合并 `main` 发布正式版 `v2.0.0`：

1. `npm run check` 全绿（含 `build:web`、`lint:rs` 双特性、`lint:rs:macos`、`test:rs`、`test:scripts` 与 `crates/server/tests/smoke.rs`）。
2. 独立端口隔离试跑（`npm run dev:isolated`）验收通过。
3. 真实 Gemini 网页版**连接器**实测全部 11 个内置工具无描述截断且可正常调用。
4. Windows / macOS / Linux 三平台发布产物（含桌面端与三平台无头精简包）冒烟与 `SHA256SUMS` 校验通过。
5. 现有 v0.7 `config.json` 与 `oauth-store.json` 零重配无缝升级验证通过（既有**连接器**与**命名隧道**无需重配即可工作）。
