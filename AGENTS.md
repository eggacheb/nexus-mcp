# nexus-mcp

给云端 AI（Gemini 网页版自定义 MCP、ChatGPT 连接器）用的纯 Rust 多节点沙箱 MCP 服务与 Tauri 2 跨平台桌面工作台，暴露 11 个核心沙箱与跨机工具：
`read` / `write` / `edit` / `bash` / `glob` / `grep` / `job_start` / `job_output` / `job_kill` / `target_bind` / `file_transfer`。

工具描述的目标读者是模型，不是人：工具描述要短、参数要少、返回要能直接读懂，且内置工具描述严禁出现裸 ASCII 句点与内部治理元数据。

## 已拍板架构四项铁律（ADR-0018..0024）

1. **后端 100% 纯 Rust，TS 严格仅写前端**：后端、节点、执行层与进程监管全部使用 Rust；TypeScript 严格只用于 `web/` 前端 UI，严禁重新引入遗留 Node.js 后端或单文件打包链路。
2. **彻底去网页化与编译期解耦**：`crates/hub` 不内嵌 `web/dist/index.html`，不提供浏览器网页版界面；本地 `:8788` 仅提供纯 JSON 管理 API（须携带**本地面板令牌**与同源校验），解除 Rust 后端对 Node/前端构建产物的编译期耦合。
3. **两大产品形态分离**：(1) 独立**无头服务端** `nexus-server`（对外提供 MCP 协议、工作节点反向 WebSocket 与远程管理接口）+ 独立**工作节点** `nexus-node`；(2) 统一 Tauri 2 跨平台桌面端 `nexus-mcp`（**面板** + **托盘宿主** + **审批小窗**）。
4. **双模运行与三类令牌隔离**：桌面端 `nexus-mcp` 支持「本地一体化模式（默认，含本地**主控**）」与「远程纯客户端模式（零本地服务端、直连远端**无头服务端**、支持置顶**审批小窗**与可选挂载本机**工作节点**）」热切换，底层在 `src-tauri` 通过 Cargo feature `local-engine` 实现编译期物理隔离。三类密钥（**MCP 令牌** `token`、**本地面板令牌**、**远程管理令牌** `remoteAdminToken`）严格隔离，严禁复用。

## UI 视觉与历史治理约定

- **单层聚合表面（方案 A，零盒中盒）**：全局主色调为克制的皇家蓝 / 钴蓝色系（不使用紫罗兰色调），正文字号基准 `14px`，所有样式令牌统一使用 `--nx-*` / `nx-*`（`web/src/styles/nexus-*.css`）。同一视觉区域最多 1 层圆角卡片边框，卡片内部条目用 `1px` 细横线或 `.st-flush-split` 竖线分隔，展开区使用无框通栏 `.st-flush-band` + `<ShellCode frameless />`，不在卡片内嵌套描边子卡片。
- **沉浸式桌面窗口与零 GPU 休眠**：采用无边框圆角窗口 + 自绘极简顶栏（仅保留拖拽区、窗口置顶、最小化 / 最大化还原 / 关闭缩进托盘）；最小化或缩进托盘时隐藏 WebView 停止后台出帧；高危命令触发时自动弹出独立置顶**审批小窗**（`approval`），队列清空后立即自动隐藏，且仅放行 `main` / `approval` 双窗调用特权桌面命令。
- **SQLite `history.db` Schema v2 与三层自动巡检**：Zlib 按需压缩存储工具调用参数与输出摘要，归档（`archived_at`）与物理删除解耦，置顶（`pinned`）按主会话簇级保护。后台每 15 分钟执行三层巡检：`autoArchiveIdleHours`（默认 24h）自动归档空闲非置顶会话、`logRetentionDays`（默认 7d + 活跃日志超 10 MiB 按 UTF-8 行边界原地截断留 2 MiB，经 `LIVE_SPILL_PATHS` 保护活跃输出）、`historyRetentionDays`（默认 7d，置顶整簇豁免）+ `incremental_vacuum`。新增或修改 `sessions` 派生字段写时回填时，同步评估 `crates/hub/src/history_db/schema.rs` 启动幂等存量回填。

## 目录

- `crates/executor/` — Rust **执行层**：唯一接触**沙箱根**磁盘与子进程的部分（支持**主控**进程内 0ms 直调与独立 `nexus-executor` 二进制；路径边界在 `sandbox.rs`；共享脱敏在 `redact.rs`；统一输出落盘在 `output_store.rs`，经 `NEXUS_OUTPUT_DIR` 传入；子进程壳层由 `env_builder.rs` 注入 `NEXUS_IN_EXECUTOR=1` 并剔除 `NEXUS_OUTPUT_DIR`；rg 自动下载见 `ripgrep.rs`；并发上限测试钩子 `NEXUS_MAX_RUNNING_JOBS` 见 `jobs.rs`）。
- `crates/hub/` — Rust **主控**：Axum + Tokio + SQLite WAL（`history.db`）的 MCP 协议与**会话**管理、**工作节点**反向 WebSocket 调度、零落盘**跨机传输**、OAuth 2.1 鉴权、**审批小窗**仲裁（上限 20 条）、HTTP **上游 MCP** 聚合（仅 Streamable HTTP）与纯 JSON 管理接口。
- `crates/node/` — Rust 独立**工作节点**（`nexus-node`），支持局域网免码敲门与 `nxp1_` 一次性配对码反向接入，配置默认目录统一为 `nexus-mcp-node`（只读兼容旧 `nexus-node/node.json`）。
- `crates/server/` — Rust 独立**无头服务端**入口（`nexus-server`），支持默认模式、`--mode hub`（关闭本地管理接口与局域网 UDP 发现）及 `--stdio` 模式；集成冒烟测试见 `crates/server/tests/smoke.rs`。
- `crates/tray/` — Rust 纯进程生命周期与**热切换**监管库（`ManagedServer`、`.tray-control.json`、`status_mapper`、`autostart`，不含手写平台 GUI）。
- `src-tauri/` — 标准 Tauri 2 跨平台桌面端（`nexus-mcp`），通过 Cargo feature `local-engine` 实现本地一体化与远程纯客户端编译期隔离。
- `web/` — React 19 + Vite 桌面前端 UI（TypeScript 严格仅用于此目录，随 Tauri 打包）。
- `scripts/` — 隔离试跑（`dev-isolated.mjs`）、三平台打包与冒烟（`package.mjs` / `package-linux-wsl.mjs`）、本机热切换（`deploy-local.mjs`）、发布（`release.mjs` / `build-macos-codemagic.mjs`）、macOS 交叉 clippy（`lint-rs-macos.mjs`）与本地 Git 钩子（`hooks/`）。

## 命令

原样对应 `package.json`：

- 前端开发与类型检查：`npm run dev:web`、`npm run typecheck`、`npm run build:web`
- 独立隔离试跑：`npm run dev:isolated`（随机临时端口与独立临时目录拉起服务，不碰本机在线实例与仓库根 `config.json`）
- 编译：`npm run build`（依次执行 `build:server` 编译 `nexus-server`/`nexus-node`/`nexus-executor` 与 `build:desktop` 构建前端和 Tauri 桌面端）；纯客户端编译：`npm run build:client`
- Rust 测试与静态检查：`npm run test:rs`（`crates` + `src-tauri` 全部单元与集成测试，含 `crates/server/tests/smoke.rs`；单跑用例传 `cwd: "crates"` 或 `--manifest-path crates/Cargo.toml`）、`npm run lint:rs`（workspace + `src-tauri` 双特性 clippy `-D warnings`）、`npm run lint:rs:macos`（`aarch64-apple-darwin` 交叉 clippy）
- 脚本单元测试：`npm run test:scripts`（经 `scripts/run-script-tests.mjs` 自动发现并运行全部 `scripts/*.test.mjs`）
- 打包与成品冒烟：`npm run package`（产出 Windows 安装包、绿色 zip 与无头精简包）、`npm run package:stage`（仅产出 `build/package/` 四件套跳过 NSIS）、`npm run package:smoke`（隔离临时端口实测 `/health`、`initialize`、`tools/list`、`tools/call read`）、`npm run package:linux:headless`（经 WSL 构建 Linux 无头精简包）
- 本地一键发布：`npm run release`（默认创建 Draft，支持 `--update-draft` / `--publish` / `--subtitle` / `--highlights-file`，同步 5 类版本号，详见 `docs/guides/development-and-release.md`）
- macOS 远端打包：`npm run package:macos:remote [-- --branch <branch> | --tag vX.Y.Z]`（走 GitLab 镜像仓 + Codemagic 免费版 `mac_mini_m2` 手动触发 `macos-arm64` 并拉回 `release/`）
- 本机一键**热切换**：`npm run deploy:local`（`node scripts/deploy-local.mjs`，四件套打包 → 临时端口 `package:smoke` → 托盘内换核或脱离切换，保**隧道**不断、10 秒 `/health` 失败自动回滚，零改动 `config.json` / `oauth-store.json`）；快速跳过冒烟：`npm run deploy:fast`（即 `node scripts/deploy-local.mjs --skip-smoke`）；刚跑完打包未改源码可加 `--reuse-stage`
- 本地完整 CI：`npm run check`（`build:web` + `lint:rs` + `lint:rs:macos` + `test:rs` + `test:scripts` + 写入 `.git/last-check-ok`）
- 提交钩子：`git config core.hooksPath scripts/hooks`（每台机器克隆后执行一次）。`pre-commit` 拦截构建产物、GitHub Actions 工作流、隐私字面量、`GLOSSARY.md` 禁用词、外部残留与文档漂移，并运行 `typecheck` + `lint:rs`；`pre-push` 跑全量 `npm run check`（工作区干净且 `HEAD` 命中 `.git/last-check-ok` 时自动跳过），严禁 `--no-verify` 绕过。
- **本机运行指纹与只读诊断接口**：`GET http://127.0.0.1:8787/health` 返回 `{ version, buildId, startedAt, pid }`；只读核查在线 `history.db` 统一运行 `node scripts/inspect-history.mjs [--chat c_<16hex>] [--job job-N]`（自动脱敏 `session_id`、按整型 `seq` 倒序并排除二进制列）；本地纯 JSON 管理 API（`http://127.0.0.1:8788/api/status`、`/api/logs`、`/api/hotswap`）须携带**本地面板令牌**，不提供浏览器网页。
- **通过本服务自举执行时**：跨盘符 `npm`/`npx`/`pnpm` 可直接运行（向 Windows 原生工具传 `/flag` 时写 `//flag` 或前缀 `MSYS_NO_PATHCONV=1`；调用 WSL 统一写 `wsl.exe -- bash -s << 'EOF'` 经标准输入传脚本，避开 MSYS 路径改写与引号剥离）；耗时构建、全量检查与未命中 `.git/last-check-ok` 的 `git push` 走 `job_start` + `job_output(tail_only: true, wait_for_exit: true, wait_ms: 50000)`（服务端上限 75000，Gemini 网页端**连接器**单次请求受约 60 秒宿主超时限制取 50000 轮询至退出）。

## 不能碰

- **严禁在 GitHub Actions 上跑任何 CI 或构建**（禁止添加 `.github/workflows/*`，见 ADR-0003）；CI 全部在本地 `npm run check` 跑，macOS 预编译产物走 GitLab 镜像仓 + Codemagic 手动触发（`codemagic.yaml` 严禁配置 `triggering:`）。
- **严禁读取或打印仓库根的 `config.json`**（含本机部署令牌与私有路径）；未经明确同意不执行 `git push` 或修改 `git config`。
- **`bash` 工具默认走 Git Bash**（`C:\Program Files\Git\bin\bash.exe`）。PowerShell 只在配置显式指定时使用，且必须是 PowerShell 7，不碰 5.1。
- **本机自举连接保护**：宿主机通过独立安装目录（`%LOCALAPPDATA%\Programs\nexus-mcp\`）的**托盘宿主**承载当前 MCP 会话，严禁手动终止 `8787`/`8788` 进程，更新一律走 `npm run deploy:local`；`cargo build --release` 若因旧执行器占用报 `os error 5`，将 `crates/target/release/nexus-executor.exe` 原地重命名为 `nexus-executor.running.exe` 即可解锁重编。

## 约定

- 工具输出与子进程一律强制 UTF-8：Git Bash 设 `LANG=zh_CN.UTF-8`、`LC_ALL=C.UTF-8`；pwsh 7 设 `[Console]::OutputEncoding`。`tasklist`/`taskkill` 这类只做 ASCII 匹配的系统工具除外。
- 本机出网遵循系统代理环境变量（`HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY`），回环地址（`127.0.0.1` / `localhost` / `[::1]`）免代理。
- 测试不得依赖机器状态：所有测试与试跑必须使用临时目录与随机/隔离端口（`NEXUS_MCP_CONFIG`），不触碰宿主机在线服务；`cargo test` 中真实 spawn 子进程的用例在模块内串行（照 `jobs_tests.rs` 的 `SPAWN_LOCK`）。
- 桌面**面板**状态灯只读本地信号：**命名隧道**看 `127.0.0.1:20241/ready` 的 `readyConnections`，不拿公网往返驱动颜色（详见 `docs/guides/troubleshooting.md`）。
- 路径一律相对**沙箱根**解析，越界直接报错，不做静默裁剪；日志、错误摘要与 `history.db` 严守脱敏边界，绝不输出令牌、密码、文件正文或 `"Authorization"` 明文字样。
- 先红后绿：新增能力或修 bug 先写失败测试确认变红，再写最小实现；票据完成后在票面 `## Comments` 逐条注明验收清单对应的测试用例。
- **平台与桌面契约（已由 `npm run test:scripts` 自动守护）**：进程标志、Winsock2 `accept`、外链打开、自启 COM 与打包/出网脚本契约详见 `scripts/{desktop-contracts,web-external-links,release-pipeline}.test.mjs`。 NSIS `nsExec` 单条命令上限 `1024` 字符，内嵌 PowerShell 用反引号外层定界 + 单引号/哈希表 `ConvertTo-Json` 避免双引号转义。
- 新增或调整核心匹配算法前：先读 `docs/adr/0007-command-policy-reuse-opencode-wildcard.md` 与 `docs/research/{codex,opencode}-reusable-parts.md`；本机参考仓 `cankaoproject/` 严格只读、禁止在其中执行构建。

## Agent skills

- **Issue tracker**：Issues 与 spec 以本地 Markdown 存放在 `.scratch/<feature-slug>/`，详见 `docs/agents/issue-tracker.md`。
- **Domain docs**：单上下文，根目录 `GLOSSARY.md` + `docs/adr/`，详见 `docs/agents/domain.md`。
