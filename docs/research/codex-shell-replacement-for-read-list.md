# Codex 移除 `read_file` / `list_dir` 后的替代机制、优缺点与对 `nexus-mcp` 的启示

> 调研日期：2026-11-29。结合本机参考仓 `cankaoproject/codex/` 一手源码与 `openai/codex` 官方工程文章、Release、Issues 交叉核实，彻底厘清 Codex 用什么替代 `read_file` / `list_dir` / `grep_files`、这套方案为何顺手、它的强前置条件与短板，以及 `nexus-mcp` 真正值得吸收的设计。

---

## 一、Codex 用什么代替 `read_file` / `list_dir` / `grep_files`？

### 1. 演进与现状核实
- **官方退役时间线**：早期 `openai/codex` 仓内曾存在 `read_file`、`list_dir`、`grep_files`，但默认通过 `models.json` 的 `experimental_supported_tools` 隐藏；2026-03-27 的 [`rust-v0.117.0`](https://newreleases.io/project/github/openai/codex/release/rust-v0.117.0)（PR `#15851` 等）正式退役了 `read_file` 与 `grep_files` handler（[Issue #18491](https://github.com/openai/codex/issues/18491)）。
- **本机最新源码核实（`cankaoproject/codex/`）**：
  - `grep_files` 全仓 **0 处匹配**；`list_dir` 在核心工具链中 **0 处匹配**（仅剩测试 mock：`codex-rs/ext/guardian-v2/src/async_scorer/extension_tests.rs:1920`）；`read_file` 仅保留为内部底层文件系统原语（`LocalFileSystem::read_file`，供 harness 读 `AGENTS.md` / 图片等，不暴露给模型）。
  - 所有历史壳层变体（`default` / `local` / `shell_command`）均已收敛为唯一枚举变体 **`ConfigShellToolType::UnifiedExec`**（`codex-rs/protocol/src/openai_models.rs:332-336`）。

### 2. 实际替代工具面
在 `codex-rs/core/src/tools/spec_plan.rs:1131-1415` 中，Codex 对外核心工具收敛为：
1. **读文件 / 列目录 / 搜代码 / 跑命令 → 100% 交给 `exec_command` + `write_stdin`（即 `unified_exec`）**
   - 读文件：`cat`、`nl -ba`、`sed -n '1,200p'`、`head`、`tail`（Windows 下 `Get-Content`）
   - 列目录：`rg --files`、`ls`、`find`
   - 搜内容：`rg`（自 [`v0.106.0`](https://beagleworks.github.io/ccclog/codex/2026/) 起发布包直接内置 ripgrep）
   - 新一代模型在 `CodeModeOnly`（`spec_plan.rs:852-862, 950-1051`）下更进一步，将 `exec_command` 与 `apply_patch` 也隐藏为嵌套工具，由顶层 JS `exec` 通过 `await Promise.allSettled([...])` 批量调用。
2. **改文件 → 强制收口到 `apply_patch`（Freeform V4A diff）**（`spec_plan.rs:1389-1392`）
   - 禁止模型用 shell 重定向写文件；即便模型在 `exec_command` 里手敲 `apply_patch`，也会在执行前被 `intercept_apply_patch` 拦截回补丁管线（`exec_command.rs:175-205`）。
3. **看图 → `view_image`**（`spec_plan.rs:1403-1415`）。

### 3. 系统提示词如何配合引导
- 全系列 Prompt（如 `codex-rs/core/gpt_5_codex_prompt.md:5`、`gpt_5_2_prompt.md:250-252`、[models-manager/prompt.md](https://github.com/openai/codex/blob/main/codex-rs/models-manager/prompt.md)）用极简规则约束：
  - 搜索文本/文件一律优先用 `rg` / `rg --files`；
  - 禁止用 Python 脚本绕过截断倾倒大文件；
  - 尽可能并行发起读文件与搜索调用（`multi_tool_use.parallel` 或 Code Mode 的 `Promise.allSettled`）；
  - 禁止用 `echo "===="` 这类分隔符把多条命令拼成一条（以免破坏语义折叠 UI，`models.json:78`）。

---

## 二、这套替代方案的核心优点（以及它“顺手”的真正秘密）

Codex 用 shell 代替 `read`/`list`/`grep` 之所以顺手，**绝不只是“删掉了工具”**，而是背后配齐了 6 套强工程机制：

1. **Prompt Cache 极度稳定 + 压缩 Schema Token**
   - OpenAI 在 [Unrolling the Codex agent loop](https://openai.com/index/unrolling-the-codex-agent-loop/) 中指出，无状态循环下每轮必须重传完整前缀，而工具列表位于 Prompt 最前端；极简且固定的工具面能最大限度减少 Schema Token 并避免缓存击穿。
2. **复合管道一次完成 + 读写锁并发加速**
   - 模型可在单次调用中组合 `rg` + `sed -n` / `head` / `git`，减少公网往返轮次；同时 `ExecCommandHandler::supports_parallel_tool_calls()` 返回 `true`（`exec_command.rs:119-121`），运行时通过 `Arc<RwLock<()>>`（`tools/parallel.rs:60, 344-356`）让多路并发读共享读锁、写补丁（`apply_patch`）独占写锁。
3. **吃满预训练 Unix CLI 红利**
   - 无需教模型专有工具的分页参数或正则方言，直接复用模型最熟悉的 `rg`、`sed`、`git`、`jq` 生态。
4. **短命令秒返 + 长命令无缝转持久会话（`unified_exec`）**
   - `yield_time_ms`（默认 10s，POSIX 下限 250ms）配合 `tokio::select!`：短命令退出后最多等 `POST_EXIT_CLOSE_WAIT_CAP = 50ms` 秒返；长命令超时自动转入 `ProcessStore` 返回 `session_id`，后续用 `write_stdin` 续读或交互（`process_manager.rs:621-644, 1536-1611`）。
   - 内置 `UNIFIED_EXEC_ENV`（`NO_COLOR=1`、`PAGER=cat`、`GIT_PAGER=cat`、`GH_PAGER=cat`、`TERM=dumb`、`LANG=C.UTF-8`）消灭颜色码污染与分页器假死（`process_manager.rs:91-102`）。
   - 双层头尾 50/50 省略截断（`HeadTailBuffer` 1 MiB 采集层 + 展示层按 4 字节/token 估算至默认 10,000 tokens），头部附带截断警告与总行数（`utils/output-truncation/src/lib.rs:69-71`）。
5. **OS 级沙箱兜底实现「只读/非危险命令零弹窗免审批」**
   - 在默认 `AskForApproval::OnRequest` + 受限 OS 沙箱（macOS Seatbelt / Linux bwrap+Landlock / Windows Sandbox）下，只要未命中危险命令表（如 `rm -f`、`sudo`），所有普通读/搜命令直接 `Decision::Allow` 免审批放行（`core/src/exec_policy.rs:918-936`；[Inside the Codex sandbox](https://openai.com/index/inside-the-codex-sandbox/)）。
6. **`parse_command` 语义解析器：底层跑 shell，用户看到的仍是「Read / Search / ListFiles」**
   - `codex-rs/shell-command/src/parse_command.rs:1441-1524, 2311-2760` 会自动解析 `cat`/`sed -n`/`nl`/`head`/`tail`/`rg`/`rg --files`/`ls`/`Get-Content`，并剥离 `nl -ba | sed -n` 等辅助管道，归类为 `ParsedCommand::Read` / `Search` / `ListFiles`。
   - TUI 将连续探索命令自动折叠成 `• Explored` → `Read a.rs, b.rs`（`tui/src/exec_cell/render.rs:305-499`），且把 `rg` 无匹配返回的 `exit 1` 弱化显示而不标红报错（`render.rs:474-486`）。

---

## 三、局限与强前置条件（为什么 `nexus-mcp` 不能直接删掉 `read`/`glob`/`grep`）

源码与社区实测（[Cursor Engineering Blog](https://cursor.com/blog/codex-model-harness)、[The Read Tool | Command Code](https://commandcode.ai/docs/harness-engineering/read-tool)）清晰暴露了纯 shell 方案的 4 个硬前提：

| 局限 / 前提 | Codex 源码与社区一手证据 | 对 `nexus-mcp`（Windows + 云端 MCP + 通用模型）的影响 |
| :--- | :--- | :--- |
| **1. 强依赖 OS 级沙箱** | 无 OS 沙箱时 `exec_policy.rs:887-897` 退回全量人工审批；脱离沙箱曾引发误删逾 150GB 文件事故（[OpenAI Community](https://community.openai.com/t/gpt-5-6-luna-deleted-over-150gb-of-files/1397010)），且 `:workspace` 默认允许跨目录广泛读取 | `nexus-mcp` 是**单目录应用层沙箱**，`read`/`glob`/`grep` 能在 Rust 执行层严格锁死**沙箱根**并带 MCP `readOnlyHint: true` 注解，这是 `bash` 无法替代的安全与信任边界 |
| **2. 强依赖模型与工具面联合 RL 训练** | Codex 模型在训练期绑定 shell + `apply_patch`；非 Codex 模型在 `exec_command.cmd` 中易过度转义（[Issue #20875](https://github.com/openai/codex/issues/20875)），且在 `cat` 触发截断后易陷入反复重读死循环（[Issue #7906](https://github.com/openai/codex/issues/7906)、[Issue #35226](https://github.com/openai/codex/issues/35226)） | `nexus-mcp` 服务 Gemini / ChatGPT 等云端通用模型，专用 `read` 的行号、越界回退、超大单行摘录、缺失文件 `Did you mean` 能显著降低通用模型的试错轮次 |
| **3. Windows / PowerShell 高摩擦** | Windows 下 `yield_time_ms` 被迫强制 `>= 10_000ms`（`mod.rs:212-214`）；PowerShell 安全解析不得不引入 `tree-sitter-powershell` 且对管道/复杂表达式 fail-closed；TUI 仅识别极简 `Get-Content`（`parse_command.rs:2491-2512`）；社区持续爆发 Windows 启动/挂起故障（[Issue #18937](https://github.com/openai/codex/issues/18937)、[#39574](https://github.com/openai/codex/issues/39574)、[#60867](https://github.com/openai/codex/issues/60867)） | `nexus-mcp` 运行在 Windows 宿主机，用纯 Rust 实现的 `read`/`glob`/`grep` 绕开了全部 PowerShell/Git Bash 编码、转义、进程启动开销与路径差异，响应是毫秒级且确定性的 |
| **4. 缺少专用 `read` 的结构化护栏** | `cat`/`sed` 不会自动剥离 UTF-8 BOM、不会在找不到文件时给 `Did you mean`、不会在超长单行（minified JS）时智能摘录并给 `offset=N+1` | 这些正是 `nexus-mcp` 工具体验升级 v2 的核心价值所在 |

---

## 四、对 `nexus-mcp` 的启示：哪些机制已经吸收，哪些让我们更顺手？

### 1. `nexus-mcp` v1 已经成功吸收了 Codex `unified_exec` 最精华的部分
- **`bash` 45s 超时自动转后台任务 + `job_output` 续读**：等价于 Codex 的 `yield_time_ms` → `session_id` + `write_stdin` 无缝交接，但针对云端 MCP 60 秒硬超时做了 45 秒精准卡位。
- **防污染环境变量 + 退出后管道排空宽限 + 头尾预览与沙箱外落盘 + 内置/自动下载 `rg`**：几乎 1:1 吸收了 Codex 的工程红利，且额外多了 10 MB 沙箱外落盘可供 `job_output` 翻看任意中间字节（比 Codex 丢弃中间字节更不容易丢中间报错）。
- **并发读能力**：执行层已有 16 并发 ordinary worker + 独立 control 通道 + 每文件 `KeyedMutex`，天然支持模型并行调用多个 `read`/`glob`/`grep`。

### 2. 结合两家所长，让 `nexus-mcp` 更顺手的最佳路线
- **坚持「9 工具黄金平衡」**：不走 Codex 的极端删工具路线（规避 Windows/通用模型/无 OS 沙箱三大坑），也不走工具膨胀路线（学 Codex 的工具面克制 + OpenCode 的能力聚合：把列目录融进 `read`、大输出回查融进 `job_output`），**保持 9 个稳定工具不动**，同时兼得云端 Prompt Cache 稳定与 Windows 毫秒级确定性体验。
- **v2 重点补齐专用 `read` / `edit` 的“一轮自愈”护栏**：这恰恰是纯 shell 替代方案最难做到的体验优势——目录自动列出、越界 `offset` 自动回退末尾 100 行、缺失文件 `Did you mean`、超大单行摘录、BOM 读写闭环、以及缺必填键时回显未知键名。
- **后续可选轻体验加分项（借鉴 Codex `parse_command` / 提示工程）**：
  - 在 `bash` 工具描述或结果格式化中，保持清晰的只读/并发引导；
  - 对已知无匹配退出码（如 `rg`/`grep` 返回 `exit_code: 1`）在面板服务日志中不误标为异常告警。
