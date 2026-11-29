# 0013: `bash` 45 秒自动转后台、沙箱外输出落盘与 Windows Shell 体验加固

Status: accepted

## Context

2026-11-29 结合线上实测与 `opencode` / `codex` 最新源码调研（见 `docs/research/mcp-60s-timeout-root-cause.md`、`docs/research/tool-ergonomics-opencode-vs-codex.md`），确认了 `nexus-mcp` 在 Windows 上作为云端 MCP 服务运行时的几处结构性痛点：

1. **云端 MCP 60 秒硬超时**：线上实测 58.2 秒的 `bash` 正常返回、65.3 秒虽本机跑通但云端以 `DEADLINE_EXCEEDED: MCP request timed out` 断开（Gemini / Claude / ChatGPT 远程**连接器**均存在 ~60 秒上限，且不因 SSE 心跳或 `notifications/progress` 延长）。此前 `bash` 默认 120 秒超时且到期直接**树杀**，导致长构建既易被云端提前断线、又可能白跑。
2. **大输出截断永久丢中间信息**：超过 `maxOutputBytes` 后仅保留内存头尾缓冲，中间报错行丢失；但受**沙箱根**红线约束，不能让 `read` 越界读沙箱外路径，也不宜在用户代码仓内生成临时目录污染 `git status`。
3. **Windows Shell 摩擦点**：`git-bash` 硬编码 `MSYS_NO_PATHCONV=1` 导致跨盘符 `npm` 报 `D:\c\...\npm-cli.js`（实测移除后立刻恢复）；`pwsh -Command` 会把外部原生命令的非零退出码折叠为 `1`；子进程退出后孙进程继承管道句柄会导致 `reader.join()` 无限卡死；缺少 `PAGER=cat` 类环境变量时 `git log`/`gh` 可能进入交互分页器假死。

## Decision

保持 **9 个稳定工具**不膨胀，在**执行层**与**协议层**实施以下长期契约：

1. **前景 `bash` 默认 45 秒自动转后台**：将 `bash` 默认超时从 `120_000` ms 调整为 **`45_000` ms**（保留 `timeout_ms` 与 `config.json` 的 `defaultTimeoutMs` 覆写），抢在云端 MCP 60 秒硬超时前优雅交权；到期时默认不终止进程，直接转入**后台任务**注册表并返回 `job_id` 与已采集输出（提供可选 `kill_on_timeout: true` 保留硬超时**树杀**能力；若运行中后台任务达并发上限 `32` 则降级为**树杀**并明示原因）。
2. **大输出沙箱外落盘 + 复用 `job_output` 分段回查**：`bash` 与 `job_start` 共用位于配置目录旁的 `logs/outputs/` 落盘存储（由常驻 `ExecutorClient` 经环境变量传入路径，临时探活 `probeExecutorHandshake` 不传入也不触发清理；位于**沙箱根**之外，绝不污染仓库 `git status`）；单条落盘上限 **10 MB**（超限停写并标注），常驻执行器启动时按需清理超过 24 小时或超出最近 50 份的旧文件；`bash` 截断时保留头尾各半预览并附只读 `job_id`，模型直接用 `job_output(job_id, offset)` 翻看中间任意片段。
3. **Windows Shell 与管道防卡死加固**：
   - 移除 `git-bash` 硬编码的 `MSYS_NO_PATHCONV=1`（需传 Windows 原生 `/flag` 时按 Git Bash 惯例写 `//flag` 或单条命令显式前缀）。
   - `pwsh -Command` 包装尾部追加 `$?` / `$LASTEXITCODE` 退出码透传（自动跳过含 `begin`/`process`/`end`/`clean`/`dynamicparam` 命名块的脚本）。
   - 统一注入 `PAGER=cat`、`GIT_PAGER=cat`、`GH_PAGER=cat`、`TERM=dumb`、`COLORTERM=""`。
   - `bash` 子进程退出后给 stdout/stderr 读取线程 **1 秒宽限期**，到期仍无 EOF 即放行返回已读输出。
   - `bash` / `job_start` 工具描述安全动态注入当前 `config.shell`（不因缺失 Git Bash 阻断工具注册），输出头部置顶关键状态元数据并明确无退出码时的终止原因。

## Consequences

- 任何超过 45 秒的 `bash` 命令都不会再撞上云端 MCP 60 秒硬断线，模型收到 `job_id` 后可按需 `job_output` 跟进或 `job_kill` 终止；`bash` 大输出不再丢中间报错，也不引入第 10 个工具或污染仓库目录。
- 去掉 `MSYS_NO_PATHCONV=1` 后，跨盘符 `npm`/`npx`/`pnpm` 开箱即用；少数需要传原生 `/c` 参数的命令需改写为 `//c` 或临时加 `MSYS_NO_PATHCONV=1`，需同步更新 `AGENTS.md` 中的自举命令提示。
- 本决策界定为「工具体验升级 v1」（涵盖上述 `bash`/`job_*` 改进、`grep` 居中窗口/多匹配计数/50 KB 字节上限/`context` 放宽到 10/`literal`/分组输出、`write` 新建覆盖回执与 BOM 保留、以及 `sandbox.rs`/`sandboxPath.ts` 拦截 Windows `C:sub` 盘符相对路径）；`read` 与 `edit` 的智能容错升级留作 v2 独立演进。
