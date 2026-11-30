# Nexus MCP 面向 Agent 的信息面审计与优化调研

> 调研日期：2026-11-30。结合 `nexus-mcp` 协议层（`src/`）与执行层（`crates/executor/src/`）源码审计、Gemini 实战使用痛点，以及 MCP 官方规范（`2025-03-26` 至 `2026-07-28`）与主流编程 Agent（Claude Code、OpenAI Codex CLI、OpenCode、Cline、Roo Code、Aider、SWE-agent）的一手资料，系统梳理所有可优化的信息反馈与工具人体工学细节。

## 一、`nexus-mcp` 已经做得很好的部分（保持不动、避免过度设计）

1. **工具数量与命名克制**：9 个职责清晰的工具（`read`、`write`、`edit`、`bash`、`glob`、`grep`、`job_start`、`job_output`、`job_kill`）远低于 OpenAI/Gemini（~20–30 个）与 Anthropic（30–50 个）工具选择准确率开始下降的阈值（[Claude Tool Search](https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-search-tool)，[Gemini Function Calling](https://aistudio.google.com/docs/function-calling)），短 `snake_case` 名称也避开了 Claude Code 64 字符 `mcp__<server>__<tool>` 截断问题（[claude-code issue #19882](https://github.com/anthropics/claude-code/issues/19882)）与 Gemini 的 `snake_case` 要求（[Gemini Function Calling](https://aistudio.google.com/docs/function-calling)）。
2. **`read` 行号与安全边界**：`{number:>6}\t{line}` 对齐 Claude Code（[Claude Code Tools Reference](https://code.claude.com/docs/en/tools-reference)）与 SWE-agent（[SWE-agent str_replace_editor](https://github.com/SWE-agent/SWE-agent/blob/main/tools/edit_anthropic/bin/str_replace_editor)），避免 OpenCode V2 去掉行号后引发的模型行号幻觉（[OpenCode #38346](https://github.com/anomalyco/opencode/issues/38346)）；默认 2,000 行 / 64 KB、单行超大 2,000 字符摘录、负 `offset` 与超尾回退、空文件明确提示均已是行业第一梯队。
3. **`edit` 三级匹配与行尾/BOM 保真**：精确 → Unicode 归一化 → 行级 `trimEnd`、CRLF/LF 双向保真、单 BOM 保留、`miss_hint`（已应用检测 + 12 行投票 + >1 MiB 跳过保护）对标 OpenCode 与 Aider（[OpenCode Tool System](https://deepwiki.com/onel/anomalyco-opencode/3.3-tool-system)，[Aider #827](https://github.com/Aider-AI/aider/issues/827)，[Aider #3450](https://github.com/Aider-AI/aider/issues/3450)），且避开了 SWE-agent 破坏 Tab/CRLF 的坑（[SWE-agent #1647](https://github.com/SWE-agent/SWE-agent/issues/1647)，[SWE-agent #1648](https://github.com/SWE-agent/SWE-agent/issues/1648)）。
4. **`glob` / `grep` 排序与防爆**：`glob` 按 `mtime` 倒序对齐 OpenCode（[OpenCode Tool System](https://deepwiki.com/onel/anomalyco-opencode/3.3-tool-system)），`grep` 的 2,000 字符居中窗口与 50 KB 预算有效防压缩单行文件刷爆上下文（[Cline Workspace Search & Indexing](https://deepwiki.com/cline/cline/8.3-workspace-search-and-indexing)）。
5. **`bash` 超时转后台与统一落盘**：45s 自动转后台任务、头尾预览 + 10 MB 沙箱外落盘、非 TTY 环境自动注入 `NO_COLOR=1` / `PAGER=cat` / `TERM=dumb`、退出后 1s 管道排空宽限（避免 Codex 短命进程丢 stdout 的竞态，[Codex #57413](https://github.com/openai/codex/issues/57413)）均表现稳健（[Claude Code Tools Reference](https://code.claude.com/docs/en/tools-reference)，[Codex Unified Exec](https://deepwiki.com/openai/codex/5.3-unified-exec-process-management)）。

---

## 二、按优先级整理的 8 类可优化痛点（源码核实 + 外部依据）

### P0-1：Gemini 延迟工具清单被 ASCII `.` 拦腰截断（实测真坑）

- **现状与源码**：`src/tools.ts:140`（`read`）末尾含 `列根目录传 "."`，`src/tools.ts:432`（`glob`）含 `遵循 .gitignore`。在 Gemini 延迟工具发现列表（仅展示工具名与描述，[Gemini Function Calling](https://aistudio.google.com/docs/function-calling)）中，摘要提取器会按 ASCII 句点 `.` 截断，导致模型展开前看到的 `glob` 描述只剩 `按通配符查找文件路径，遵循 .`，`read` 尾句被截成 `列根目录传 ".`。
- **优化方向**：改写 `glob` 与 `read` 描述，避免在前导核心句出现裸 ASCII `.`（例如改为 `遵循 gitignore 规则`、`传单点路径可列根目录` 或把核心能力放在最前），同时遵守「核心信息前置」原则以兼顾 Claude Code 4,096 字符截断阈值（[Claude Code MCP description limit](https://codedtx.com/insights/claude-code-mcp-description-limit-4096)）。

### P0-2：服务端 `instructions` 空白 & 5 个写/执行工具缺少 `ToolAnnotations`

- **现状与源码**：
  - `src/server.ts:11-18` 创建 `McpServer` 时未传入 `instructions`。
  - `src/tools.ts:21-26` 仅给 4 个只读工具（`read`、`glob`、`grep`、`job_output`）设置了 `READ_ONLY_ANNOTATIONS`，其余 5 个工具（`write`、`edit`、`bash`、`job_start`、`job_kill`）完全省略 `annotations`。
- **外部规范依据**：
  - MCP `2025-11-25`（`InitializeResult.instructions`）与 `2026-07-28`（`DiscoverResult.instructions`）均建议用简短 `instructions` 传达**跨工具协作约定与全局边界**（例如 OS/Shell 类型、优先 `glob`/`grep` 而非 `bash` 跑 `find`/`rg`、长任务走 `job_start` + `job_output(wait_ms, wait_for_exit)`），但不重复单工具描述，也不把安全规则寄托在 `instructions` 上（[MCP Blog: Server Instructions](https://blog.modelcontextprotocol.io/posts/2025-11-03-using-server-instructions/)，[MCP 2026-07-28 Discovery](https://modelcontextprotocol.io/specification/2026-07-28/server/discover)）。
  - 注意：`claude.ai` 自定义连接器（[claude-ai-mcp issue #93](https://github.com/anthropics/claude-ai-mcp/issues/93)）、OpenCode（[opencode issue #30084](https://github.com/anomalyco/opencode/issues/30084)）及跳过 `server/discover` 的客户端会忽略 `instructions`，因此**关键单工具约束仍必须保留在各自 `description` 中**。
  - `ToolAnnotations` 缺省值在规范中默认为最保守的 `readOnlyHint: false, destructiveHint: true, idempotentHint: false, openWorldHint: true`（[MCP Blog: Tool Annotations](https://blog.modelcontextprotocol.io/posts/2026-03-16-tool-annotations/)）。显式声明所有 9 个工具的注解既能改善客户端确认弹窗体验，也能避免误触发自动重试——Claude Code v2.1.307+ 会在 HTTP 断连时对 `readOnlyHint: true` 或 `idempotentHint: true` 的调用自动重试（[claude-howto MCP reference](https://github.com/luongnv89/claude-howto/blob/main/05-mcp/README.md)），因此**只有真正幂等的工具（`read`、`glob`、`grep`、`job_output`、`job_kill`）才能标 `idempotentHint: true`**，`write`/`edit`/`bash`/`job_start` 必须标 `false`；本地文件工具与 `job_kill` 应标 `openWorldHint: false`。

### P0-3：报错路径与成功路径割裂 + `Did you mean` 未覆盖 `glob`/`grep`/`bash`/`job_start`

- **现状与源码**：
  - TS 侧所有成功输出与 `suggest.rs` 的 `Did you mean:` 都使用相对沙箱根的正斜杠路径（`nexus-mcp/src/tools.ts`）；
  - 但 Rust 执行层几乎所有错误（`sandbox.rs:404,418,428`、`fs_ops.rs:100,105,113,367,407,461,464,471`）回显的是 TS `resolveRequiredFileTarget` 转换后的完整 Windows 绝对路径（`D:\code\Nexus\...`），导致同一条错误里上半句是 `D:\code\Nexus\foo.ts`、下半句 `Did you mean:` 是 `nexus-mcp/foo.ts`。
  - `sandbox.rs:474,689,718` 中，`bash` (`cwd`)、`job_start` (`cwd`)、`glob` (`path`)、`grep` (`path`) 全部传了 `suggest_on_missing: false`，只有 `read` 和 `edit` 享受了 `Did you mean` 建议。
- **优化方向**：统一所有面向模型的报错路径为相对沙箱根正斜杠路径（既更短、格式一致，也避免暴露宿主绝对路径）；同时对 `glob`/`grep`/`bash`/`job_start` 的目录/起点缺失错误开启 `suggest_on_missing: true`（遵循可自纠错错误设计原则，[Anthropic: Writing Effective Tools](https://www.anthropic.com/research/writing-tools-for-agents)）。

### P1-1：`bash` 转后台与 `job_output` 衔接存在重复读与轮询陷阱

- **现状与源码**：
  - `src/tools.ts:372`：`bash` 超过 45s 自动转入后台时，响应正文**已经**附带了头尾预览输出，但 `note` 写的是 `用 job_output(job_id="...", offset=0) 查看输出`，引导模型从字节 0 重读一遍，且未提示 `wait_ms` / `wait_for_exit: true`。
  - `src/tools.ts:585`（`job_start`）与 `src/tools.ts:647-651`（`job_output`）：启动回执和运行中空轮询均未提示可用 `wait_ms`（最长 30s）与 `wait_for_exit: true`，实战中模型很容易反复用默认 `wait_ms=0` 刷屏空轮询。
  - `src/tools.ts:649-651`：分页尾注 `[下次调用用 offset=65536 继续读取]` 没有告诉模型总字节数和剩余多少（例如 `已读 65536 / 180000 字节，剩余约 114 KB`），退出态也未展示 `total_bytes`。
  - `crates/executor/src/jobs.rs:229`：当运行中任务触及上限（32 个）或会话上下文压缩遗忘 `job_id` 时，报错让模型用 `job_kill` 终止旧任务，但**没有任何工具或报错字段能列出当前存活的 `job_id`**。
- **优化方向**：
  - `promoted_to_job` 时由 Rust 返回 `next_offset`（未截断预览时直接等于当前已读字节数；若预览已截断则仍给 `0` 并说明），并在 `note` 中给出带 `wait_ms` / `wait_for_exit: true` 的精确下一步调用示例（对齐 Roo Code `#10239` 精确下一步参数语法与 Codex `yield_time_ms` 思路，[Roo Code #10239](https://github.com/RooCodeInc/Roo-Code/issues/10239)，[Codex Unified Exec](https://deepwiki.com/openai/codex/5.3-unified-exec-process-management)）。
  - `job_output` 头部或分页尾注补充 `total_bytes` / 剩余字节进度，且在 `status: running` 且 `wait_ms == 0` 返回空输出时提示传 `wait_ms` / `wait_for_exit: true`。
  - 解决「找不到 `job_id`」问题：至少在达到并发上限报错时列出当前运行中的 `job_id`、命令摘要与已运行时长；并可评估是否让 `job_output` 支持无 `job_id`（或 `job_id="list"`）列出活跃/近期任务，避免增加第 10 个工具。

### P1-2：`edit` / `write` 反馈过瘦，容易诱发多余的二次 `read`

- **现状与源码**：
  - `crates/executor/src/fs_ops.rs:484` 已经计算并返回了 `total_lines`，但 `src/tools.ts:318` 把它丢弃了，只返回 `已编辑 <path>（第 X-Y 行）`，既没有新总行数，也没有改动后的紧凑带行号上下文片段。
  - `crates/executor/src/fs_ops.rs:416-430` 多匹配报错只给行号（`第 12、45、88 行`），没有每处 1 行代码预览，模型通常要补一次 `read` 或 `grep` 才能写出唯一上下文。
  - `write`（`src/tools.ts:273`）只报字节数不报行数。
- **外部依据**：SWE-agent 编辑成功后返回 `SNIPPET_LINES=4` 的 `cat -n` 片段（[SWE-agent str_replace_editor](https://github.com/SWE-agent/SWE-agent/blob/main/tools/edit_anthropic/bin/str_replace_editor)），Cline 与 OpenCode 返回精简统一 diff（[Cline File Editing Tools](https://deepwiki.com/cline/cline/8.1-file-operations)，[OpenCode Tool System](https://deepwiki.com/onel/anomalyco-opencode/3.3-tool-system)），能省掉后续验证性 `read`。
- **优化方向**：`edit` 成功时附带改动区间及前后 2–3 行的带行号片段 + 新 `total_lines`（以及若走了 Tier 2/3 模糊匹配或保留了 BOM/CRLF 时简短注明）；多匹配报错对前 5 处附带该行精简内容预览；`write` 补充行数回报。

### P1-3：`grep` / `glob` 缺少轻量模式、计数摘要与 `max_results` 透出

- **现状与源码**：
  - Rust 层 `glob_search.rs:33` 与 `grep_search.rs:41` 均已实现 `max_results`（1..1000，默认 100），但 `src/tools.ts` 未在 schema 中透出。
  - `grep` 只有明细行输出模式，缺少 Claude Code 标志性的 `output_mode: "files_with_matches" | "count" | "content"`（[Claude Code Tools Reference](https://code.claude.com/docs/en/tools-reference)）；非截断结果末尾也没有 `共 X 处匹配，分布于 Y 个文件` 摘要（而 `glob` 有）；0 匹配且 `pattern` 含正则元字符（如 `(`、`[`、`.`、`$`）时未提示 `literal: true`；未暴露 `hidden` 开关且描述未注明默认搜索隐藏文件并遵守 gitignore。
  - `glob` 在 0 匹配且 `pattern` 不含 `/` 或 `**`（例如误传 `*.ts` 想递归找全仓）时未提示递归需写 `**/*.ts`。
- **优化方向**：透出 `limit`（映射 Rust `max_results`）；为 `grep` 增加可选 `output_mode`（默认保持 `content` 兼容现状，支持 `files_with_matches` 与 `count`）及结果汇总计数；补充 0 匹配时的针对性自纠错提示。

### P2-1：`read` 元信息透明化与目录模式边界说明

- **现状与源码**：
  - `read` 目录模式（`sandbox.rs:254-289`）直接 `fs::read_dir` 仅过滤越界/悬空符号链接，**不过滤 `.gitignore` 也不排除 `.git/`**，与 `glob`/`grep` 语义不同，但描述和目录头均未说明。
  - `read` 文件模式拒绝 NUL 二进制文件时（`fs_ops.rs:105`）未附带文件字节大小或进一步排查提示（如借助 `bash` 查看元信息）；文本文件头未标注 CRLF/BOM 等可能影响编辑的元信息（仅在有 BOM 或 CRLF 时按需标注即可，避免普通 LF 文件增加噪声）。
  - `bash` / `job_start` 已标注当前 Shell，但未标注宿主 OS（如 `Windows / git-bash` 或 `macOS / zsh`）。

### P2-2：文案语言统一与动态常量防漂移

- **现状与源码**：整体输出以中文为主，但混入少量英文片段（`Did you mean:`、`... N bytes omitted ...`、`(100+ matches, showing the first)`、英文 `title`）。此外 OpenCode（`#15888`、`#30376`）与 Roo Code（`#5004`）均因描述文案写死阈值与实现漂移导致模型白跑轮次（[OpenCode #15888](https://github.com/anomalyco/opencode/issues/15888)，[Roo Code #5004](https://github.com/RooCodeInc/Roo-Code/issues/5004)），`tools.ts` 中 `45000`、`2000`、`200` 等默认值宜直接引用常量拼接（例如 `config.defaultTimeoutMs`）。

---

## 三、关键技术取舍与客户端兼容性红线

1. **暂不启用 `outputSchema` / `structuredContent`**：MCP `2026-07-28` 允许结构化输出（[MCP 2026-07-28 Tools](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)），但 Claude Code 会用 `JSON.stringify(structuredContent)` 覆盖掉可读的 `TextContent`（[claude-code issue #103809](https://github.com/anthropics/claude-code/issues/103809)），而 Gemini Web 自定义连接器会无条件压平为 `TextContent`。维持干净的结构化纯文本 `TextContent` 兼容性最好。
2. **保持 `z.object(...).strict()` 但绝不把可选参数塞进 `required`**：`strict()` 只拦未知键名（已有防幻觉收益），而把 `offset`/`limit` 强塞进 `required` 会重演 Roo Code `#11191` 中模型瞎编小 `limit` 白跑分页的坑（[Roo Code #11191](https://github.com/RooCodeInc/Roo-Code/issues/11191)）。
3. **不往 `tool.description` 里塞长篇示例块**：Anthropic 与 OpenAI 在「描述里放示例」上结论相反（Anthropic 称有效，OpenAI 警告可能伤及推理模型，[Anthropic Advanced Tool Use](https://www.anthropic.com/research/advanced-tool-use)，[OpenAI Function Calling](https://developers.openai.com/api/docs/guides/function-calling)）。把精确的下一步调用语法放在**截断与报错回执**里（按需出现），对所有模型都只有收益没有上下文污染。
4. **保持 `tools/list` 注册顺序确定性**：MCP `2026-07-28` 强调确定性顺序以保护 Prompt Cache 前缀命中（[MCP 2026-07-28 Tools](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)），`registerTools` 应维持固定注册次序。

---

## 四、本地参考仓 `cankaoproject/codex` 与 `cankaoproject/opencode` 一手源码核查

> 2026-11-30 只读勘察本地参考仓，精确核对两家在「工作区根路径/环境信息注入」「外部 MCP `instructions` 消费」「工具回执与后台会话」上的源码实现。

### 4.1 工作区根路径、OS、Shell 注入对比

| 维度 | `cankaoproject/codex` | `cankaoproject/opencode` | 对 `nexus-mcp` 的直接启示 |
| :--- | :--- | :--- | :--- |
| **工作区绝对路径** | **直接注入完整绝对路径**：`<environment_context>` 中输出 `<cwd>{abs_path}</cwd>`（`codex-rs/core/src/context/world_state/environment.rs:399-402`）及 `<workspace_roots><root>{abs_path}</root></workspace_roots>`（`environment_context.rs:69-93`），`cwd` 变化时按 diff 增量重发（`environment.rs:160-262`）。 | **直接注入完整绝对路径**：系统提示词 `<env>` 块输出 `Working directory: ${local.directory}`、`Workspace root folder: ${local.projectDirectory}`、`Is directory a git repo`、`Platform: ${local.platform}`（`packages/core/src/instructions/builtins.ts:81-101`）。 | **应当直接向已授权模型公开沙箱根绝对路径**。否则新会话无记忆时无法把用户粘贴的 `D:\code\Nexus\...` 直接映射为沙箱内路径，也无法提前判断是否越界。 |
| **OS 与 Shell 提示** | `<environment_context>` 含 `<shell>`（`environment.rs:417-422`），无独立 `<os>` 标签，由路径风格与 `exec_command` 描述隐式传达。 | `Platform` 在 `<env>`，而人类可读 OS + Shell 动态拼进 `shell` 工具描述：`Commands run on ${OS} using ${shell}.`（`packages/core/src/tool/plugin/shell.ts:35-46`）。 | 在 `bash`/`job_start` 描述中直接写 `（Windows / git-bash）` 或 `（macOS / zsh）`，同时在 `instructions` 首行写清 `沙箱根 / OS / Shell`。 |
| **消费外部 MCP `instructions`** | 读取 `initialize_result.instructions` 挂到命名空间描述（`codex-mcp/src/rmcp_client.rs:1162-1181,1381`）；但在延迟工具摘要 `<tools>` 块中**仅保留第 1 行且截断至 250 字符**（`core/src/context/world_state/tools.rs:50-85`）。 | 读取 `client.getInstructions()`（`packages/core/src/mcp/client.ts:726`），包进 `<mcp_instructions><server name="...">...</server></mcp_instructions>` 注入系统提示词（`packages/core/src/mcp/instructions.ts:19-45`）；但**会丢弃 `ToolAnnotations` 与 `title`**（`packages/core/src/tool/mcp.ts:55-60`）。 | **`instructions` 第 1 行必须浓缩核心环境坐标（≤200 字符）**，确保 Codex 延迟摘要截断后依然保留沙箱根、OS、Shell；同时在单工具描述里也透出沙箱根与 Shell，兜底不注入 `instructions` 的连接器（如 Gemini Web / `claude.ai`）。 |

### 4.2 工具回执与后台会话源码对照

- **后台会话可见性**：Codex 通过 `<command_sessions>` world-state 块（最多列 16 条，`{id}: running` / `exited; poll to collect`，`codex-rs/core/src/context/world_state/command_sessions.rs:104-149`）向模型展示当前活跃会话；64 并发上限采用静默 LRU 淘汰（保护最近 8 条，`unified_exec/process_manager.rs:1664-1735`）。`nexus-mcp` 作为 MCP 服务无法主动推送 world-state，因此「并发上限报错附清单 + `job_output` 省略 `job_id` 返回任务概览」是最契合 MCP 协议的等价设计。
- **`edit` / `write` 成功回执**：OpenCode `edit.ts:360` 只回 `Edited ${result.resource} (${replacements} replacement...)`（diff 仅放 UI `metadata`），Codex `apply-patch/src/lib.rs:826-841` 只回 git 风格 `M {path}`。两者都偏极简，但 `nexus-mcp` 作为云端连接器往返延迟高于本地 CLI，在单处 `edit` 成功时附带前后 2–3 行带新行号片段 + `total_lines`（对齐 SWE-agent）能实打实省掉一次云端往返 `read`。
- **路径格式口径**：OpenCode `edit`/`write` 输出用相对路径（内部）或绝对路径（外部），但 `glob`/`grep` 输出转回绝对路径（`glob.ts:108`、`grep.ts:151`）；Codex `apply_patch` 成功回执原样保留入参路径拼写，I/O 报错用解析后的绝对路径。`nexus-mcp` 是强单目录沙箱，平时所有成功输出与非越界报错统一用相对沙箱根的正斜杠路径（仅越界报错与开局环境信息带出沙箱根绝对路径），最省 token 且不会出现同一条报错里绝对路径与相对路径打架的问题。

---

## 五、工具「顺手度」微设计深挖：`codex` 与 `opencode` 实战技巧对照

> 2026-11-30 四路只读子代理进一步深挖两家代码库中「让模型很少踩坑、很少浪费回合」的微设计，剔除 `nexus-mcp` 已经具备的能力（如 `edit` 三级匹配、`miss_hint` 已应用检测、`grep` 居中窗口与多匹配标注、`bash` 自动转后台与 `NO_COLOR`/`PAGER=cat`），提炼出 **6 项尚未吸收的高性价比技巧**：

| 技巧 | 一手源码出处 | 解决什么顺手度痛点 | `nexus-mcp` 吸收建议 |
| :--- | :--- | :--- | :--- |
| **1. 工具描述「防呆微文案」与「省略则……」** | OpenCode `read.ts:41-42`、`edit.ts:279`、`shell.ts:47-50,150`；Codex `shell_spec.rs:10-14,55-66`、`gpt_5_2_prompt.md:130` | 防止模型把 `read` 行号前缀抄进 `edit.old_string`；防止给普通命令瞎填短 `timeout_ms` 或手写 `\| head/tail`；防止转后台后重复启动同一构建。 | 写入 `src/tools.ts` 描述与 `promoted_to_job` 提示（「切勿在任务运行中重复启动同一命令」），每个可选参数注明默认行为。 |
| **2. 运行中空轮询默认等待下限** | Codex `unified_exec/mod.rs:72`、`process_manager.rs:1031-1033`（`MIN_EMPTY_YIELD_TIME_MS = 5_000`） | 防止模型漏传 `wait_ms` 时陷入高频 `wait_ms=0` 空轮询刷屏。 | `job_output` 在**未传 `wait_ms` 且任务运行中**时默认等待 `5_000` ms（仍允许显式传 `wait_ms: 0` 秒回探测），并维持 `wait_for_exit: true` 能力。 |
| **3. `grep`/`glob` 独立 30s 超时 + `"null"`/`"undefined"` 路径清洗** | OpenCode `tool/search.ts:24-32`（30s 超时与截断分流）、`glob.ts:64` | 避免慢正则/大目录卡死到外层 IPC 粗报错；避免模型 JSON 序列化误传 `"null"`/`"undefined"` 字符串报目录不存在。 | 为 `run_grep`/`run_glob` 增加 30s 内部超时并返回可操作提示；TS 可选 `path`/`cwd` 清洗字面 `"null"`/`"undefined"`。 |
| **4. 流式零重扫行数计数 + Unix 信号 `128+sig` + `(no output)` + `GIT_TERMINAL_PROMPT=0`** | OpenCode `shell.ts:957,1079-1085`、`shell/result.ts:59-64`；Codex `output-truncation/src/lib.rs:67-71`、`process_manager.rs:101` | 截断头可同时报 `total_lines` 与字节规模；Unix 信号死亡能区分 OOM (`137 SIGKILL`) / 崩溃 (`139 SIGSEGV`) / 终止 (`143 SIGTERM`)；空输出不再留白；防 `git` 弹交互凭据卡死。 | 在 `OutputSink::push_chunk` 顺手累计换行数；Unix 透出信号名；空输出显示 `（无输出）`；注入 `GIT_TERMINAL_PROMPT=0`（注：不盲目注入 `CI=1`，以免改变 `vitest`/构建工具默认行为）。 |
| **5. `read` `alternatePath` 静默恢复与缺失父目录上溯** | OpenCode `read.ts:136-158,267-296` | macOS 截图名含窄空格 `\u202f` 或弯引号导致 `read` 失败时，唯一匹配直接静默成功并在首行注明真实路径；父目录缺失时点明最近存在父目录。 | 在 `sandbox.rs` 缺失路径处理里复用 `list_sandbox_dir_entries` 增加单文件唯一 `canonical` 匹配静默恢复（严守沙箱边界）。 |
| **6. 报错长度保护 + 精简 Zod 校验提示** | Codex `exec_command.rs:50,277-283`（900 B 中间截断）；OpenCode `tool/runtime.ts:101-113`（最多列 5 个错字段 + 修正重试提示） | 防止冗长 OS/PowerShell/参数错误栈刷屏污染上下文，并让模型一轮改对入参。 | 对 `error_response` 超长文本做 UTF-8 中间截断（如 2 KB 上限），统一精简 Zod `.strict()` 报错格式。 |


