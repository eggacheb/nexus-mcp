# nexus-mcp

> **必读长期架构记忆**：本仓库最新已拍板的完整架构路线（**100% 纯 Rust 后端 / TS 仅写前端 + 彻底去网页化 + 独立纯服务端/无头节点 + Tauri 2 双模桌面端** + `study 3.0` 方案 A 单层去套盒视觉铁律 + SQLite `history.db` 自动治理）已持久化保存在 [`docs/PROJECT_MEMORY.md`](docs/PROJECT_MEMORY.md)、[`docs/adr/0018-tauri-v2-desktop-app.md`](docs/adr/0018-tauri-v2-desktop-app.md) 与 [`docs/adr/0019-pure-rust-webfree-dual-mode.md`](docs/adr/0019-pure-rust-webfree-dual-mode.md)。每次新会话或上下文压缩恢复后请优先查阅，且任何新拍板的架构决策均须同步落盘更新至 `docs/PROJECT_MEMORY.md`。

给云端 AI（Gemini 自定义 MCP、ChatGPT 连接器）用的纯 Rust 多节点 MCP 服务与 Tauri 2 桌面工作台，暴露核心沙箱与跨机工具：
`read` / `write` / `edit` / `bash` / `glob` / `grep` / `job_start` / `job_output` / `job_kill` / `target_bind` / `file_transfer`。

目标读者是模型，不是人：工具描述要短、参数要少、返回要能直接读懂。

## 已拍板架构四项铁律（ADR-0019）

1. **后端 100% 纯 Rust，TS 严格仅写前端**：彻底移除遗留 `src/` Node.js/TS 后端与旧 SEA 打包链路；TypeScript 严格只用于 `web/` 前端 UI。
2. **彻底去网页化与编译期解耦**：彻底移除 `crates/hub` 内嵌的 `web/dist/index.html` 与 `:8788` 浏览器网页服务，解除 Rust 后端对 Node/前端构建产物的编译期耦合；移除桌面端顶栏重复状态徽章与「在浏览器中打开」入口。
3. **两大产品形态分离**：(1) 独立无头纯服务端 `nexus-server`（无网页，对外提供 MCP 协议、Node 反向 WebSocket 与 Bearer 鉴权远程管理 API）+ 独立无头节点 `nexus-node`；(2) 统一 Tauri 2 桌面端 `nexus-mcp`。
4. **桌面双模热切换与编译期隔离**：`nexus-mcp` 支持「本地一体化模式（默认，含本地服务核心）」与「远程纯客户端模式（零本地服务端、直连远程纯服务端、支持置顶高危授权小窗与可选挂载本机工作节点）」热切换，底层在 `src-tauri` 通过 Cargo feature `local-engine` 实现编译期物理隔离。

## 目录

- `crates/executor/` — Rust 执行层：唯一接触沙箱磁盘与子进程的部分（支持主控进程内 0ms 直调与独立 `nexus-executor` 二进制；沙箱路径边界在 `sandbox.rs`；统一输出落盘在 `output_store.rs`，经 `NEXUS_OUTPUT_DIR` 传入且探活不传；rg 缺失自动下载与测试钩子见 `ripgrep.rs` 头注释；运行中并发上限测试钩子 `NEXUS_MAX_RUNNING_JOBS` 见 `jobs.rs`）
- `crates/hub/` — Rust 主控核心：Axum + Tokio + SQLite WAL（`history.db`）的 MCP 协议与会话管理、多节点反向 WebSocket 调度、零落盘跨机流式传输、OAuth 2.1 鉴权与纯 API 管理端点（**无内嵌网页、不托管浏览器 HTML**）
- `crates/node/` — Rust 独立无头工作节点（`nexus-node`），支持局域网免码敲门与 `nxp1_` 一次性配对码反向接入
- `crates/server/` — Rust 独立无头纯服务端入口（`nexus-server`，无网页，对外提供 MCP 协议、Node 反向 WebSocket 与 Bearer 鉴权远程管理 API）
- `crates/tray/` — Rust 纯进程生命周期与热切换监管库（`ManagedServer`、`.tray-control.json`、`status_mapper`、`autostart`，不含手写平台 GUI）
- `src-tauri/` — 标准 Tauri 2 跨平台桌面端（`nexus-mcp`），支持本地一体化模式与远程纯客户端模式热切换，经 Cargo feature `local-engine` 实现编译期物理隔离
- `web/` — React 19 + Vite 桌面前端 UI（**TypeScript 严格只用于此目录**，随 Tauri 打包）
- `scripts/` — 打包、热切换部署、自检与本地 CI 钩子

## 命令

原样对应 `package.json`：

- 类型检查：`npm run typecheck`
- 编译：`npm run build`（构建 Rust workspace 二进制与 `web/` 前端产物；Rust 后端不依赖 Node/前端产物）
- 最小三件套打包：`npm run package:stage`（产出 `build/package/` 下的 `nexus-mcp.exe` + `nexus-server.exe` + `nexus-executor.exe`，跳过 NSIS）
- 本地一键发布：`npm run release`（支持 `--update-draft` / `--publish` / `--subtitle` / `--highlights-file`，详见 `docs/guides/development-and-release.md`）
- macOS 远端打包：`npm run package:macos:remote [-- --branch main | --tag vX.Y.Z]`（走 GitLab 镜像仓 + Codemagic 免费版 `mac_mini_m2` 手动触发 `macos-arm64` 并拉回 `release/`，详见 `docs/guides/development-and-release.md`）
- 本机一键热切换：`node scripts/deploy-local.mjs`（最小打包 → 临时端口 `package:smoke` → 托盘内换核或脱离切换，保隧道不断、10 秒 `/health` 失败自动回滚，零改动 `config.json` / `oauth-store.json`；刚跑完 `package` + `package:smoke` 未改源码时加 `--reuse-stage` 跳过重复构建与冒烟，约 15 秒完成）
- 运行指纹与自检：`GET http://127.0.0.1:8787/health` / `GET http://127.0.0.1:8788/api/status` 返回 `{ version, buildId, startedAt, pid }`；`GET http://127.0.0.1:8788/api/hotswap` 返回最近一次热切换脱敏结果（`logs/last-hotswap.json`）；`GET http://127.0.0.1:8788/api/logs` 支持 `?level=&limit=&q=` 过滤最近 1000 行服务日志（默认返回末尾 200 行）
- 测试：`npm run test`（vitest，跨组件验收一律走 MCP 客户端入口）；Rust 侧单独跑 `npm run test:rs`；macOS 交叉 clippy 跑 `npm run lint:rs:macos`
- 自检：`npm run smoke`（起服务、列出工具、调一次 `read`）
- 本地 CI：`npm run check`（`build` + `typecheck` + `lint:rs` + `test:vitest` + `test:rs` + `smoke`，全绿且工作区干净时写入 `.git/last-check-ok`）
- 提交钩子：`git config core.hooksPath scripts/hooks`（克隆后执行一次）。`pre-commit` 拦构建产物与常见测试陷阱 + 快速检查（`typecheck` + `lint:rs`）；`pre-push` 跑全量 `npm run check`（工作区干净且 `HEAD` 命中 `.git/last-check-ok` 时自动跳过；准备推送时先 `git commit` 再由 `pre-push` 跑一次，避免提交前后重复跑全量检查），别用 `--no-verify` 绕过。
- **通过本服务自举执行时**：跨盘符 `npm`/`npx`/`pnpm` 可直接运行（向 Windows 原生工具传 `/flag` 时写 `//flag` 或前缀 `MSYS_NO_PATHCONV=1`）；winget 新装的 CLI（如 `glab`）在托盘宿主重启前不会进入默认 `PATH`，可直接用 `%LOCALAPPDATA%\Programs\` 下的绝对路径；构建/全量测试/`git push` 走 `job_start` + `job_output(wait_for_exit: true)`（参考耗时：`check` ~55s、`package` ~60s、`deploy-local` ~25-55s、`--reuse-stage` ~15s）；定向跑单个测试文件用 `./node_modules/.bin/vitest run --pool=vmThreads <file>`。

## 不能碰

- **不要在 GitHub Actions 上跑任何 CI 或构建**（严禁添加 `.github/workflows/*`，CI 全部在本地 `npm run check` 跑）；macOS 预编译产物按 `docs/adr/0014-macos-support-and-zero-cost-distribution.md` 走 GitLab 镜像仓 + Codemagic 手动触发（`codemagic.yaml` 严禁配置 `triggering` 自动构建）。
- **不要读取或打印仓库根的 `config.json`**（含本机部署令牌与私有路径）；未经明确同意不执行 `git commit` / `git push` 或修改 git 配置。
- **`bash` 工具默认走 Git Bash**（`C:\Program Files\Git\bin\bash.exe`）。PowerShell 只在配置显式指定时使用，且必须是 PowerShell 7，不碰 5.1。
- **本机自举连接保护**：宿主机通过独立安装目录（`%LOCALAPPDATA%\Programs\nexus-mcp\`）的托盘宿主承载当前 MCP 会话，严禁手动终止 `8787`/`8788` 进程，更新一律走 `node scripts/deploy-local.mjs`；`cargo build --release` 若因旧执行器占用报 `os error 5`，将 `crates/target/release/nexus-executor.exe` 原地 `mv` 为 `nexus-executor.running.exe` 即可解锁重编。

## 约定

- 工具输出与子进程一律强制 UTF-8：Git Bash 设 `LANG=zh_CN.UTF-8`、`LC_ALL=C.UTF-8`；pwsh 7 设 `[Console]::OutputEncoding`。`tasklist`/`taskkill` 这类只做 ASCII 匹配的系统工具除外。
- 本机出网遵循系统代理环境变量（`HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY`），回环地址（`127.0.0.1` / `localhost`）免代理；严禁重新引入遗留 Node.js/TS 后端代码、旧 SEA 打包链路或 Rust 后端对 `web/dist` 的静态内嵌。
- 测试不得依赖机器状态：stdio 测试必须显式传 `NEXUS_MCP_CONFIG` 隔离配置，隧道用例用 `NEXUS_TUNNEL_EXTERNAL=off` / `isRunningExternal` 桩与真隧道隔离；Unix 上 `child.kill()` 发 `SIGTERM` 会异步落盘，删临时目录前必先等 `exit`，持久化/状态用例用独立 `mkdtempSync`，平台差异文案按 `process.platform` 断言。
- 工作台状态灯只读本地信号：隧道看 `127.0.0.1:20241/ready` 的 `readyConnections`，不拿公网往返驱动颜色（详见 `docs/guides/troubleshooting.md`）。
- 路径一律相对沙箱根解析，越界直接报错，不做静默裁剪；工具描述简洁直观，不带 `providerId`、`rpcMethod`、`safetyClassification` 等治理元数据。
- 日志与 `stderr` 严守脱敏边界：绝不输出令牌、密码、文件/补丁正文或 `"Authorization"`（不区分大小写，`tests/http.test.ts` 有强断言）字样。
- 先红后绿：新增能力或修 bug 先写失败测试亲眼确认变红，再写最小实现；改完 Rust 代码后必须先构建对应二进制再跑集成测试。
- `cargo test` 中真实 spawn 子进程的用例在模块内串行（照 `jobs_tests.rs` 的 `SPAWN_LOCK`）；vitest 固定走 `--pool=vmThreads`，跨 realm 异常只断言 `message` 内容，禁用 `.toBeInstanceOf(Error)`；凡在 vitest 用例中 `spawn` / `execFile` 子进程，必须显式设置 `>= 15_000` 超时且优先用异步 `execFile`（避免 `vmThreads` 工作线程下同步 `execFileSync` 在高并发时偶发管道卡顿）。
- 辅助脚本或托盘功能调用 `pwsh.exe` 回退 `powershell.exe` 时，必须同时处理 `NotFound` 与非零退出码（Git 钩子等精简环境下 `pwsh.exe` 可能启动失败）。
- 票据完成后在票面 `## Comments` 逐条注明验收清单对应的测试用例。
- 新增或调整核心匹配算法前：先读 `docs/adr/0007-command-policy-reuse-opencode-wildcard.md` 与 `docs/research/{codex,opencode}-reusable-parts.md`；本机参考仓 `cankaoproject/` 严格只读、禁止在其中执行构建。

## Agent skills

- **Issue tracker**：Issues 与 spec 以本地 Markdown 存放在 `.scratch/<feature-slug>/`，详见 `docs/agents/issue-tracker.md`。
- **Domain docs**：单上下文，根目录 `GLOSSARY.md` + `docs/adr/`，详见 `docs/agents/domain.md`。
