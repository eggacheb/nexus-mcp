# 开发、本地构建与双端发布指南

本指南面向希望从源码编译、修改调试、本机热切换或发布 Windows / macOS 预编译包的开发者。动手改代码前，建议先速读根目录的 `AGENTS.md` 与 `GLOSSARY.md`。

> **零 GitHub Actions 原则（ADR-0003）**：本仓库彻底不启用 GitHub Actions（禁止添加 `.github/workflows/*`）。日常检查全部在本地 `npm run check` 执行；macOS（`darwin-arm64`）预编译包按 `docs/adr/0014-macos-support-and-zero-cost-distribution.md` 通过 GitLab 镜像仓 + Codemagic 免费版手动触发构建。

---

## 一、环境准备与目录结构

### 1. 打包与开发环境要求

目标运行机器不需要任何运行时环境；开发机与打包机需要：

- **Node.js 24**（协议层运行与 Node SEA 单文件打包）
- **Rust 工具链**（由根目录 `rust-toolchain.toml` 锁定版本与 `clippy` 组件，含 Apple Silicon 交叉检查目标）
- **Windows**：安装 [Git for Windows](https://git-scm.com/download/win)（提供 `git-bash`）；发布 GitHub Release 需安装并登录 `gh`（GitHub CLI）
- **macOS 远端打包**：需配置 GitLab 镜像远端（`gitlab`）与 Codemagic 个人 API 令牌（详见第五节）

克隆仓库后，先安装依赖并启用本地 Git 提交钩子（每台机器只需执行一次）：

```bash
npm install
git config core.hooksPath scripts/hooks
```

### 2. 核心目录分层

| 目录 / 文件 | 职责 |
|---|---|
| `src/` | TypeScript **协议层**：MCP 协议、9 个内置工具、HTTP 传输、OAuth 2.1、**面板**、**隧道**编排与 HTTP **上游 MCP** 聚合 |
| `crates/executor/` | Rust **执行层**：唯一直接访问**沙箱根**磁盘与派生子进程的二进制，经 stdio 单行 JSON 与协议层通信 |
| `crates/tray/` | Rust **托盘宿主**：Windows 系统托盘 / macOS 菜单栏常驻宿主、单实例防重、开机自启与原子**热切换** |
| `scripts/` | 打包（`package.ts` / `package-macos.ts`）、冒烟（`smoke.ts` / `smoke-package.ts`）、本机热切换（`deploy-local.mjs`）、Windows 发布（`release.mjs`）与 Codemagic 远端触发（`build-macos-codemagic.mjs`） |
| `tests/` | Vitest 端到端集成测试与契约测试（固定走 `--pool=vmThreads`） |
| `docs/guides/` | 面向终端用户与开发者的详细教程 |
| `docs/adr/` | 架构决策记录（ADR） |

---

## 二、日常开发、本地检查与提交钩子

### 1. 常用命令

```bash
npm run build         # 先 cargo build --release（执行层 + 托盘宿主），再 tsc 编译协议层
npm run typecheck     # 协议层与测试代码的 TypeScript 类型检查
npm run lint:rs       # Rust workspace 全目标 clippy（-D warnings）
npm run lint:rs:macos # 在 Windows 上对 aarch64-apple-darwin 做交叉 clippy 检查
npm run test          # Vitest 全量集成测试（需先 build，拉起真实 dist/index.js）
npm run test:rs       # Rust 执行层与托盘宿主单元测试
npm run smoke         # 拉起 stdio 服务、列出 9 工具并实调一次 read
npm run check         # 本地完整 CI：build + typecheck + lint:rs + test + test:rs + smoke
```

定向运行单个测试文件：

```bash
./node_modules/.bin/vitest run --pool=vmThreads tests/packaging.test.ts
```

> **Windows 重编译锁文件提示**：如果旧的 `crates/target/release/nexus-executor.exe` 正被占用导致 `cargo build --release` 报 `os error 5`，将其原地重命名为 `nexus-executor.running.exe` 即可解锁。

### 2. 提交钩子与 `.git/last-check-ok` 印记

启用 `scripts/hooks` 后：

- **`pre-commit`（约 5–10 秒）**：拦截误暂存的 `target/` 产物、不带隔离配置的 `stdio` 测试、跨 realm `.toBeInstanceOf(...)`、未等退出即删目录的跨平台陷阱、隐私路径与 `GLOSSARY.md` 禁用术语，并执行 `typecheck` + `lint:rs`（改动 `README.md` 时额外跑 `tests/packaging.test.ts`）。
- **`pre-push`（约 50 秒）**：执行全量 `npm run check`。当工作区干净且 `HEAD` 与 `.git/last-check-ok` 一致时会自动跳过重复检查；建议先 `git commit` 再由 `git push` 触发一次全检，避免提交前后重复跑两遍。严禁使用 `--no-verify` 绕过钩子。

---

## 三、本机一键热切换（Windows 日常部署）

如果你本机已经通过安装包在 `%LOCALAPPDATA%\Programs\nexus-mcp\` 常驻运行托盘服务，改完源码后直接执行：

```bash
node scripts/deploy-local.mjs
```

脚本会依次执行最小三件套打包（`build/package/`）、临时端口 `package:smoke` 冒烟，再通过托盘宿主完成原子换核：
- 保持当前公网**隧道**不断线，不修改 `config.json` 与 `oauth-store.json`；
- 10 秒内 `/health` 未就绪会自动回滚到上一版本；
- 刚跑完打包且未改源码时可加 `--reuse-stage` 跳过重复编译，约 15 秒完成。

---

## 四、Windows 本地打包与发布

### 1. 仅本地打包与冒烟

```bash
npm run package        # 产出 release/nexus-mcp_<版本>_x64-setup.exe 与 nexus-mcp-<版本>-win64.zip
npm run package:smoke  # 在最小隔离环境下验证打包产物的 stdio 与 HTTP 入口
```

### 2. 一键创建 / 更新 GitHub Release

`scripts/release.mjs` 会自动同步版本号（`package.json`、`src/version.ts` 与两个 `Cargo.toml`）、执行全量检查（命中 `.git/last-check-ok` 自动复用）、打包并生成 `release/SHA256SUMS.txt`，然后调用本机 `gh` 创建 Release：

```bash
# 1. 创建 Draft 草稿并附带版本副标题与更新亮点（推荐）
npm run release -- 0.8.0 --subtitle "功能主题" --highlights-file .scratch/highlights.md

# 2. 已有 Draft 需要替换 Windows 产物并转为正式发布
npm run release -- --update-draft --publish

# 3. 直接发布正式版（跳过 Draft）
npm run release -- 0.8.0 --subtitle "功能主题" --highlights-file .scratch/highlights.md --publish
```

> 建议每次发版都传入 `--subtitle` 与 `--highlights-file`，让 GitHub Release 顶部展示清晰的「更新亮点」，方便用户一眼判断升级内容。

---

## 五、macOS (`darwin-arm64`) 零 GitHub Actions 远端构建

本仓库采用 **GitLab.com 私有镜像仓 + Codemagic 个人免费版（Apple Silicon `mac_mini_m2`，每月 500 分钟免信用卡）** 构建 macOS 预编译包，配置文件为根目录 `codemagic.yaml`（仅手动触发，严禁配置 `triggering:` 自动构建）。

### 1. 一次性初始化

1. 在 GitLab.com 创建私有镜像仓库，并通过 `glab auth login` 完成本机凭据授权，将本地远端命名为 `gitlab`（不改动 GitHub `origin`）。
2. 在 Codemagic 绑定该 GitLab 仓库（项目类型选 `Other` / 使用 `codemagic.yaml`），记录页面 URL 中的 Application ID，并在 Codemagic 个人设置中生成 API Token。
3. 将两个值写入本机用户级环境变量（**切勿写入仓库文件或 `config.json`**）：
   - `CODEMAGIC_API_TOKEN`：Codemagic 个人 API Token
   - `CODEMAGIC_APP_ID`：Codemagic Application ID

### 2. 触发远端构建并附挂到 GitHub Release

```bash
# 1. 将最新提交推送到 GitLab 镜像仓
git push gitlab main

# 2. 触发 Codemagic macos-arm64 工作流、自动轮询并在完成后拉回 release/
node scripts/build-macos-codemagic.mjs --branch main
# 若需追踪已有构建或补拉产物：
# node scripts/build-macos-codemagic.mjs --build-id <build_id>

# 3. 核验拉回的 macOS 产物 SHA-256
(cd release && sha256sum -c SHA256SUMS-darwin-arm64.txt)

# 4. 上传到对应的 GitHub Release（Draft 或已发布版本均可）
gh release upload v0.7.0 release/nexus-mcp-0.7.0-darwin-arm64.zip release/SHA256SUMS-darwin-arm64.txt --clobber
```

构建脚本会自动使用 Codemagic REST API v3（`https://codemagic.io/api/v3/...`）触发与轮询：
- 构建失败时会自动拉取失败步骤末尾日志直接打印在终端；
- 构建成功后会自动下载 `nexus-mcp-<版本>-darwin-arm64.zip`，并把 Codemagic 打包的 `bundle` 压缩包中的 `SHA256SUMS-darwin-arm64.txt` 自动解包到 `release/` 目录。
