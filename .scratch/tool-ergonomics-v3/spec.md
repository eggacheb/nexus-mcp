# 工具体验升级 v3（Agent 信息面、搜索与后台任务闭环）规格

Status: ready-for-agent

## Problem Statement

在「工具体验升级 v1 / v2」完成 `bash` 转后台/落盘与 `read` / `edit` 基础容错之后，云端 AI **连接器**（以及本地 MCP 客户端）在日常使用 `nexus-mcp` 9 个工具时，仍存在一批影响顺手度与回合效率的信息面摩擦点：

1. **协议元数据与发现阶段失真**：
   - Gemini 延迟工具发现清单按裸 ASCII 句点 `.` 截断摘要，导致 `glob`（`遵循 .gitignore`）与 `read`（`列根目录传 "."`）在展开前被拦腰截断；
   - 服务端未提供 `instructions`，且 5 个写/执行工具（`write`、`edit`、`bash`、`job_start`、`job_kill`）完全缺失 `ToolAnnotations`（缺省被客户端视作最保守的破坏性/开放世界操作，也缺少正确的幂等重试信号）；
   - 新会话没有长期记忆时，模型在调用第一个工具前完全不知道本机**沙箱根**的绝对路径与宿主 OS，用户粘贴绝对路径（如 `D:\code\Nexus\...`）时模型无法直接映射或预判越界；
   - 工具描述中的默认阈值（如 45000、2000、200）为硬编码文案，且缺少关键防呆提示（例如勿把 `read` 行号前缀抄进 `edit`、普通命令省略 `timeout_ms`、不必手写 `| head/tail`）。
2. **路径格式割裂与自纠错覆盖不全**：
   - **协议层**成功回执与 `Did you mean` 建议都用相对**沙箱根**正斜杠路径，但**执行层**报错直接回显完整本机绝对路径，导致同一条错误里上下路径风格打架；
   - `Did you mean` 仅覆盖 `read` 与 `edit`，而 `glob`（`path`）、`grep`（`path`）、`bash`（`cwd`）、`job_start`（`cwd`）缺失目录时均未给出相似建议；
   - 模型 JSON 序列化偶发传出字面量 `"null"` / `"undefined"` 作为可选 `path` / `cwd` 时直接报错；
   - macOS / Unicode 外观相似文件名（窄空格 `\u202f`、弯单引号、NFD/NFC 差异）仍会触发 `read` 失败；冗长报错或 Zod 校验错误未做长度与条目收敛。
3. **`edit` / `write` / `read` 反馈信息偏瘦或透明度不足**：
   - `edit` 成功仅回一行 `已编辑 <path>（第 X-Y 行）`，丢弃了**执行层**已算出的 `total_lines`，也不附带改动后的紧凑带行号片段，连续编辑同一文件时容易诱发多余的二次 `read`；多匹配报错只给行号不给该行预览；命中 Tier 2/3 模糊匹配时静默无提示；
   - `write` 成功只报字节数不报行数；
   - `read` 文件头未按需标注 BOM / CRLF，拒绝二进制文件时未附字节数与排查建议；目录模式不过滤 `.gitignore` 且包含 `.git/`，与 `glob` 行为不同却未在描述和头部明说。
4. **`grep` / `glob` 缺少轻量模式、计数与独立超时**：
   - **执行层**已支持 `max_results`（1..1000），但**协议层** schema 未透出 `limit`；
   - `grep` 缺少 `output_mode`（`files_with_matches` / `count`）与 `hidden` 开关，搜高频符号只能硬吃 50 KB 截断；非截断结果缺少汇总计数；0 匹配且 `pattern` 含正则元字符时未提示 `literal: true`；`glob` 误传 `*.ts` 0 匹配时未提示递归需用 `**/*.ts`；
   - `grep` 与 `glob` 均无独立搜索超时，慢正则或超大目录会卡到外层 IPC 粗超时。
5. **`bash` 与后台任务衔接存在重复读、空轮询与失联盲区**：
   - `bash` 超时转后台已展示头尾预览，却引导模型传 `offset=0` 重读已看过的内容，且未提示 `wait_ms` / `wait_for_exit: true` 与「切勿重复启动同一命令」；
   - `job_output` 未传 `wait_ms` 时默认 `0` 秒回，容易诱发高频空轮询；分页尾注缺少 `total_bytes` 与剩余字节进度；
   - 触及 32 并发上限或长会话压缩遗忘 `job_id` 时，没有任何方式查看当前运行中或近期的**后台任务**清单；
   - 截断预览缺少流式总行数（`total_lines`），Unix 信号终止被笼统折叠为 `terminated`，空输出留白，且未注入 `GIT_TERMINAL_PROMPT=0`。

## Solution

坚持 **9 个稳定工具**不膨胀，以完全向后兼容、可逆的增量升级方式，在**协议层**与**执行层**落地「工具体验升级 v3」：

1. **协议元数据与双保险环境坐标**：
   - 补齐服务端 `instructions`（首行 ≤200 字符浓缩 `沙箱根 / OS / Shell`，照顾 Codex 延迟摘要 250 字符首行截断，后续几行写跨工具协作约定），并在 `read`、`bash`、`job_start` 的描述后半句动态带出**沙箱根**绝对路径与 `OS / Shell`，兜底不注入 `instructions` 的云端**连接器**；
   - 重写 `glob`、`read` 等工具描述，确保核心能力前置且不含会触发 Gemini 延迟工具清单截断的裸 ASCII `.`；共享常量动态拼接阈值；补齐防呆微文案与可选参数默认说明；
   - 为全部 9 个工具显式配置 `ToolAnnotations`；保持 `tools/list` 确定性顺序；不引入 `outputSchema` / `structuredContent`（避免 Claude Code 覆盖 `TextContent` 与 Gemini 压平差异）。
2. **统一相对路径报错、全工具 `Did you mean` 与静默防呆**：
   - 平时成功回执与非越界报错统一使用相对**沙箱根**的正斜杠路径（仅越界报错与开局环境坐标亮出**沙箱根**绝对路径）；
   - 将 `Did you mean` 扩展至 `glob`、`grep`、`bash`（`cwd`）、`job_start`（`cwd`），并在缺失父目录时点明首个缺失目录与最近存在父目录；可选 `path` / `cwd` 静默清洗字面量 `"null"` / `"undefined"`；
   - `read` 增加同目录单文件唯一 `canonical`（NFC + 弯引号/NBSP 归一）静默恢复；报错文本增加 4 KB UTF-8 中间截断保护，并精简 Zod `.strict()` 校验提示（最多列 5 个字段 + 修正重试引导）。
3. **提升 `edit` / `write` / `read` 信息密度**：
   - 单处 `edit` 成功附带改动区间及前后各 2–3 行的带新行号紧凑片段、新 `total_lines` 以及命中 Tier 2/3 模糊匹配时的简短说明；`replace_all` 仅报替换次数、首处行号与新 `total_lines`；多匹配报错对前 5 处附带单行精简预览；`write` 补充行数回报；
   - `read` 文件头仅在文件含 UTF-8 BOM 或 CRLF 时按需标注；二进制拒绝附字节大小与 `bash` 排查建议；目录模式保持真实目录视图不额外过滤，在描述与目录头明说「包含隐藏与 gitignore 条目」。
4. **增强 `grep` / `glob` 搜索模式与超时保护**：
   - 透出可选 `limit`（1..1000，默认 100）；为 `grep` 增加 `output_mode`（`content` | `files_with_matches` | `count`，默认 `content`）、`hidden` 开关（默认 `true`）与非截断汇总计数；补齐 `grep` / `glob` 0 匹配自纠错提示；
   - 为 `grep` 与 `glob` 增加独立 30 秒搜索超时，返回清晰可操作的超时报错，与结果截断严格区分。
5. **打通 `bash` 与后台任务闭环**：
   - `bash` 超时转后台返回精确 `next_offset`（预览未截断时指向预览之后，预览已截断时保持 `0` 并说明），并在提示中给出 `wait_ms` / `wait_for_exit: true` 用法与「切勿重复启动同一命令」警告；
   - `job_output` 允许省略 `job_id` 返回当前活跃与近期已完成任务概览；运行中任务未显式传 `wait_ms` 时默认等待 `5_000` ms（显式传 `0` 仍立刻返回）；分页尾注展示 `total_bytes` 与剩余进度；32 并发上限报错自带活跃任务清单；
   - 输出汇聚器流式零重扫统计 `total_lines`，Unix 信号死亡透出 `128+sig (SIGNAME)`，空输出标 `（无输出）`，并补注入 `GIT_TERMINAL_PROMPT=0`（不注入 `CI=1`）。

## User Stories

1. 作为通过 Gemini 延迟工具清单发现工具的模型，我想展开前就能看到完整的 `read`、`glob` 等工具核心描述，不被裸 ASCII `.` 拦腰截断，以便准确选用工具。
2. 作为新会话中首次连接服务的模型，我想在首轮就能从服务端 `instructions` 或 `read`/`bash`/`job_start` 描述中获知本机**沙箱根**绝对路径、宿主 OS 与当前 Shell，以便用户直接贴出绝对路径时无需盲猜或额外探测即可映射并判断是否越界。
3. 作为依赖工具注解做权限确认或断连重试的 MCP 客户端，我想全部 9 个工具都声明准确的 `ToolAnnotations`（仅真正幂等的工具标 `idempotentHint: true`，本地文件与 `job_kill` 标 `openWorldHint: false`），以便安全处理审批与重试。
4. 作为拼错路径或在 `glob`/`grep`/`bash`/`job_start` 中传入不存在目录的模型，我想报错里统一展示简洁的相对正斜杠路径，并直接获得最多 3 条 `Did you mean` 建议（缺失多级父目录时同时告知最近存在的父目录），以便一轮自纠错。
5. 作为在 macOS 或含排版字符文件名下调用 `read` 的模型，我想当同目录存在唯一 `canonical` 匹配文件时能静默成功读取并在首行注明真实路径；遇到 BOM/CRLF 文件或二进制文件时能看到按需元信息与大小/排查提示；列目录时明确知道结果包含隐藏与 gitignore 条目。
6. 作为连续编辑同一文件的模型，我想单处 `edit` 成功后直接看到改动区间前后 2–3 行的带新行号片段、新总行数及是否触发了模糊匹配；多匹配报错时看到前 5 处的单行预览；`write` 成功后看到写入行数，以便省去多余的二次 `read`。
7. 作为在大型仓库中搜索的模型，我想用 `grep` 的 `output_mode: "files_with_matches"` / `"count"`、`hidden` 开关和 `limit` 控制上下文开销，并在非截断结果中看到汇总计数、在 0 匹配或 30 秒搜索超时时得到针对性纠错提示。
8. 作为执行长命令与轮询**后台任务**的模型，我想 `bash` 超时转后台后拿到精确 `next_offset` 与防重复启动提示；调 `job_output` 漏传 `wait_ms` 时自动温和等待 5 秒而非高频空刷；分页时看到总字节数与剩余进度；遗忘 `job_id` 或撞上 32 并发上限时能直接看到活跃任务清单。
9. 作为调用方模型，我想任何冗长报错或参数校验错误都控制在紧凑长度内并明确列出错误字段与修正指引，避免上下文被报错刷爆。

## Implementation Decisions

### 1. 协议层元数据、`instructions` 与 `ToolAnnotations`
- **服务端 `instructions`**：在创建 MCP 服务实例时传入精简 `instructions`：
  - 第 1 行严格控制在 `<= 200` 字符内，格式包含 `沙箱根：<abs_root>｜系统：<OS>｜Shell：<shell>`（适配 Codex 延迟工具摘要截断第 1 行 250 字符的约束）；
  - 后续 3–5 行仅写跨工具协作约定（优先 `glob`/`grep` 替代 shell 搜索、先 `read` 再 `edit`、长任务用 `job_start` + `job_output(wait_ms, wait_for_exit)`、切勿重复启动运行中任务），不重复单工具细则、不依赖 `instructions` 承担安全边界。
- **工具描述双保险与防截断**：
  - 所有工具描述将核心功能置顶，核心句内**禁止出现裸 ASCII `.`**（如 `.gitignore` 改写为 `gitignore 规则`，`"."` 改写为 `当前目录` 或放于参数说明中），防止 Gemini 延迟工具清单截断；
  - `read`、`bash`、`job_start` 在描述后半句动态附带 `沙箱根：<abs_root>` 与 `OS / Shell`（即使沙箱根目录名含 `.` 也不伤及前半句核心描述）；
  - 描述中的默认超时、默认行数/目录项上限、等待范围全部引用配置或共享常量动态拼接，消除文案与实现漂移；
  - 补齐关键防呆微文案与「省略则……」参数默认说明：`read` 注明行号前缀非文件内容、大文件先 `grep`；`edit` 警告 `old_string`/`new_string` 勿带行号前缀、换行写 `\n` 自动保留原文件行尾、失败必返 `isError: true`；`write` 注明局部改用 `edit`；`bash` 注明命令提前结束立刻返回、普通命令省略 `timeout_ms`、依赖自动截断/落盘不必手写 `| head/tail`（并同步把工具描述中遗留的禁词「工作目录」统一为「执行目录 / 沙箱根」；`job_output` 的 5s 默认等待与可选 `job_id` 描述随票 06 实现同步更新，避免中间态文案超前于运行时）。
  - 保留**面板** `TOOL_SUMMARY` 既有关键文案（如 `"自动建父目录"`）及与 `registerTools` 一致的注册顺序。
- **完整 `ToolAnnotations` 与兼容红线**：
  - 4 个只读工具（`read`、`glob`、`grep`、`job_output`）：`readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false`；
  - `write`：`readOnlyHint: false, destructiveHint: true, idempotentHint: false, openWorldHint: false`；
  - `edit`：`readOnlyHint: false, destructiveHint: false, idempotentHint: false, openWorldHint: false`；
  - `bash` / `job_start`：`readOnlyHint: false, destructiveHint: true, idempotentHint: false, openWorldHint: true`；
  - `job_kill`：`readOnlyHint: false, destructiveHint: true, idempotentHint: true, openWorldHint: false`；
  - 保持 9 个工具的固定注册顺序（保护 Prompt Cache 前缀）；**不添加** `outputSchema` / `structuredContent`。

### 2. 路径口径、自纠错与报错保护
- **相对路径统一**：**执行层**在构造所有面向模型的非越界错误（文件/目录不存在、类型不符、二进制/非 UTF-8、读写失败、`edit` 未命中/无改动等）时，统一输出相对**沙箱根**的正斜杠路径；仅路径越界报错继续展示真实指向与**沙箱根**绝对路径。
- **全工具 `Did you mean` 与缺失父目录提示**：
  - 将缺失路径相似度建议扩展至 `glob`（`path`）、`grep`（`path`）、`bash`（`cwd`）、`job_start`（`cwd`）；
  - 当直接父目录不存在时，除给出最多 3 条候选建议外，同步点明首个缺失目录与最近存在的父目录（均用相对正斜杠路径，上溯严格硬停在**沙箱根**，且在枚举前先对最近存在祖先做 `canonicalize` 验根）。
- **可选路径字面量清洗**：在**协议层**处理 4 个可选目录/起点参数（`glob.path`、`grep.path`、`bash.cwd`、`job_start.cwd`）时，将字面量 `"null"`、`"undefined"`（忽略首尾空白与大小写）静默视为未传（回退到**沙箱根**）；必填 `path` 参数（`read`、`write`、`edit`）不做此回退；不破坏 `.strict()` 对未知键的拦截。
- **`read` 唯一 `canonical` 静默恢复**：当 `read` 目标文件不存在且直接父目录在**沙箱根**内存在时，先对目标文件名做归一化（Unicode NFC，通过**执行层**引入零传递依赖的 `unicode-normalization` crate 实现 + `\u00A0`/`\u202F` → 普通空格 + 弯单引号 `\u2018`/`\u2019` → `'`）比对同级普通文件（不含目录，跳过越界/悬空符号链接）；**仅当恰好唯一命中 1 个文件时**静默改读该真实文件，并在第 1 行文件头注明实际读取的相对路径（如 `已按相似文件名自动匹配`）。`edit` 不做静默改读，仍只返回 `Did you mean`。
- **报错长度保护与精简 Zod 校验**：
  - 统一 `4_096` 字节 UTF-8 字符边界安全中间截断上限与中文省略标记 `... 已省略 N 字节 ...`（既防止冗长 OS/栈信息刷屏，又不截伤 `edit` 12 行 `miss_hint` 与多匹配 5 行预览）；职责按层分离：**执行层**负责截断自身产生的报错，**协议层**仅截断自身产生的入参/校验报错（直接透传执行层报错，避免双层重复截断与文案漂移）；
  - 鉴于 `@modelcontextprotocol/sdk` 在 `McpServer.validateToolInput` 内部硬编码全量拼接 Zod issues 并经私有 `createToolError` 返回，**协议层**在 `server.ts` 中对 `createToolError` 做薄封装（并配独立回归测试防 SDK 升级断裂），对 `Input validation error:` 做后处理：收敛为最多 5 条紧凑字段问题（回显未知键名、绝不回显字段值）、末尾附「请修正参数后重试」，并套用 `4_096` 字节上限。

### 3. `edit` / `write` / `read` 信息增强
- **`edit` 反馈**：
  - **单处替换成功**：基于**替换后的 `body`** 重新计算 `start_line` / `end_line`（保证增删行后首行区间与新片段行号严格一致），首行回报 `已编辑 <path>（第 X-Y 行，共 <total_lines> 行）`，下方附带改动区间及前后各 `2` 行带新行号的紧凑片段（沿用 `read` 同款行号风格，超长单行截断至 `200` 字符防刷屏）；若命中 Tier 2（Unicode 归一化）或 Tier 3（行尾空白容忍），在首行括号内简短注明匹配层级。
  - **`replace_all` 多处替换成功**：仅报替换次数、首处行号与新 `total_lines`（以及若命中降级层级的简短注明），不展开全部片段防刷屏。
  - **多匹配失败**：保留总数与前 10 处行号，并对前 5 处各附带该行的精简单行预览（单行截断至 `120` 字符），帮助模型一轮写出唯一上下文。
- **`write` 反馈**：在 `已新建` / `已覆盖` 与 `bytes_written` 旁补充写入行数（`共 N 行`）。
- **`read` 反馈**：
  - 文件头在文件含前导 UTF-8 BOM 或 CRLF 行尾时按需标注（如 `UTF-8 BOM` / `CRLF`；普通无 BOM 的 LF 文件不加额外噪声）；
  - 二进制 NUL 拒绝报错补充文件字节大小与建议（如通过 `bash` 查看文件类型/元信息）；
  - 目录模式保持真实目录视图不额外过滤 `.gitignore` / `.git/`，但在工具描述与目录头明确注明「包含隐藏与 gitignore 条目」。

### 4. `grep` / `glob` 搜索增强与 30s 超时
- **`limit` 参数透出**：`glob` 与 `grep` 的 schema 均新增可选 `limit: integer`（`1..1000`，省略默认 `100`），直连**执行层**已有的 `max_results`。
- **`grep` 新增参数与输出**：
  - 新增可选 `output_mode: "content" | "files_with_matches" | "count"`（省略默认 `"content"`）：
    - `files_with_matches`：每行输出一个匹配文件相对路径（`limit` 限制返回文件数，超限时给一致的截断提示）；
    - `count`：每行输出 `<path>: <count>`（`limit` 限制返回文件数，超限时给一致的截断提示）并附总匹配数与文件数；
    - `content`：保持现有按文件分组格式，非截断时在尾部补充 `共 X 处匹配，分布于 Y 个文件` 汇总，并把超长行多匹配英文标注（`(100+ matches, showing the first)`）统一为中文。
  - 新增可选 `hidden: boolean`（省略默认 `true`，`.git` 始终排除；传 `false` 时排除隐藏文件与目录，与 `glob` 对齐）。
  - 0 匹配提示：当未传 `literal: true` 且 `pattern` 含正则元字符（如 `(`、`[`、`{`、`.`、`$`、`^`、`+`、`*`、`?`、`\`、`|`）时，额外提示可尝试 `literal: true`。
- **`glob` 0 匹配提示**：当 0 匹配且 `pattern` 不含 `/` 与 `**`（如 `*.ts`）时，提示该模式只匹配搜索起点顶层，递归匹配请使用 `**/<pattern>`。
- **30 秒独立搜索超时**：`grep` 与 `glob` 在**执行层**内置 `30_000` ms 搜索超时（支持测试通过内部参数或环境变量缩短以便快测；`grep` 必须在 `resolve_rg()` 返回后才启动 30s 计时，不把首次自动下载 `rg` 算进搜索超时，**协议层**外层 `GREP_TIMEOUT_MS` 保持宽裕）；超时后立即终止 `rg` 子进程或通知 `WalkBuilder` 退出，返回明确超时错误（引导缩小 `path`、加 `glob` 过滤或换更精确 `pattern`），绝不伪装为 0 匹配或结果截断。

### 5. `bash` 与后台任务闭环
- **`bash` 转后台精确续读与防重入**：
  - `promoted_to_job: true` 时在单次 `sink.lock()` 内原子拍取 `is_preview_truncated()`、`render_preview()` 与 `total_bytes()`（不用 `preview.len()` 防 lossy UTF-8 偏移漂移）：若预览未截断则 `next_offset = total_bytes()`（后续调用直接接续新输出、不重复读）；若预览已截断则 `next_offset = 0` 并注明已截断需从头或按需分段读取；
  - 提示文案明确写出推荐的下一步调用（带 `offset=<next_offset>`、`wait_ms`、`wait_for_exit: true`）并警告「**切勿在任务仍在运行时重复启动同一命令**」。
- **`job_output` 活跃任务概览、默认等待（严守 ADR-0011 双车道）与分页进度**：
  - `job_id` 改为可选参数：省略 `job_id` 时在入口即分流至独立概览子函数（不与单任务 `offset`/`wait_ms` 逻辑纠缠）并走 `control` 车道，返回当前运行中与近期已完成任务的精简概览表（`job_id`、状态、退出码/终止原因、已运行时长、总字节数、经脱敏的截断命令摘要，运行中优先排前）；
  - 传入 `job_id` 且**未显式传入 `wait_ms`** 时，**协议层**一律显式填充 `wait_ms: 5_000` 下发 IPC（不依赖协议层感知任务状态；已退出任务由**执行层**立刻返回，运行中任务温和等待最多 5s），同时**执行层**双车道路由器将带 `job_id` 且缺省 `wait_ms` 的 `job_output` 划入 `ordinary` 车道，严防阻塞等待饿死 ADR-0011 的 `control` 车道；显式传入 `wait_ms: 0` 则保持走 `control` 车道立刻返回；
  - 分页尾注与退出头补齐进度信息（如 `已读 <next_offset> / <total_bytes> 字节，剩余约 <remain>`），运行中空返回且 `wait_ms == 0` 时提示可传 `wait_ms` 或 `wait_for_exit: true`；
  - 任务注册表为每条任务记录截断后的命令摘要（严守 `AGENTS.md` 脱敏要求，剥离令牌、密码及不区分大小写的 `Authorization` 头），用于概览列表与并发上限报错。
- **32 并发上限报错自带清单**：`job_start` 与 `bash` 转后台触发 `MAX_RUNNING_JOBS` 上限时，在错误文本中直接列出当前运行中的 `job_id`、已运行时长与脱敏命令摘要，模型可直接针对性调用 `job_kill`。
- **流式行数、Unix 信号、空输出与防卡环境**：
  - `OutputSink` 在 `push_chunk` 时顺手统计换行数（零额外读盘），截断提示同时展示 `total_bytes` 与 `total_lines`；
  - `terminated_reason` 调整为 `Option<String>`（或 `Cow<'static, str>`），Unix 平台子进程被信号终止时（`exit_code == None`）通过 `#[cfg(unix)] std::os::unix::process::ExitStatusExt::signal()` 透出 `128 + sig (SIGNAME)`（如 `137 (SIGKILL)`、`139 (SIGSEGV)`、`143 (SIGTERM)`），同时保证 Windows 与 `aarch64-apple-darwin` 交叉检查零警告；
  - `bash` 与 `job_output` 已退出且输出为空时，正文显式展示 `（无输出）` 而非留白；
  - Shell 环境统一补注入 `GIT_TERMINAL_PROMPT=0`（不注入 `CI=1`，以免改变 `vitest`/构建工具默认行为）；
  - 文案语言统一：将 `head_tail_buffer` 的省略字节标记统一为中文 `... 已省略 N 字节 ...`（与报错 4 KB 截断标记一致）。

## Testing Decisions

- **好测试标准**：只断言外部可观察行为（MCP `initialize` / `tools/list` 响应、工具返回文本与头部/尾部元数据、`isError` 标志与报错文案、落盘文件内容与行数、后台任务状态与耗时边界），不耦合私有实现细节。
- **缝隙 1（主缝隙：真实 MCP 客户端端到端入口，复用既有 `tests/mcp.test.ts`、`tests/panel.test.ts`、`tests/read-write.test.ts`、`tests/edit.test.ts`、`tests/glob-grep.test.ts`、`tests/bash.test.ts`、`tests/jobs.test.ts`、`tests/log.test.ts`）**：
  - `initialize` & `tools/list`：验证 `instructions` 首行 ≤200 字符且含**沙箱根**/OS/Shell；验证 9 个工具固定顺序、全部具备预期 `ToolAnnotations`、无 `outputSchema`、`read`/`glob` 描述核心句不含裸 ASCII `.`、`read`/`bash`/`job_start` 描述动态带出**沙箱根**与 OS/Shell，且**面板** `TOOL_SUMMARY` 与工具清单保持同步。
  - 路径与报错：验证非越界错误统一输出相对正斜杠路径、越界错误含**沙箱根**绝对路径；验证 `glob`/`grep`/`bash`/`job_start` 缺目录返回 `Did you mean` 及最近存在父目录；验证 `"null"`/`"undefined"` 可选 `path`/`cwd` 清洗；验证 Zod `.strict()` 报错精简且最多列 5 个字段、不回显值。
  - `read`：验证同目录唯一 `canonical`（弯引号/NBSP）文件静默恢复与首行标注、多候选不静默改读；验证 BOM/CRLF 按需标注、普通 LF 不加噪声；验证二进制文件报错附字节数；验证目录头注明含隐藏与 gitignore 条目。
  - `edit` / `write`：验证单处 `edit` 返回前后 2 行带新行号片段 + 新 `total_lines` + Tier 2/3 标注（增删行后首行行号区间与片段一致）；`replace_all` 仅报摘要；多匹配前 5 处带单行预览；`write` 报字节数与行数。
  - `grep` / `glob`：验证 `limit` 生效、`grep.output_mode` 三种模式（含 `files_with_matches`/`count` 受 `limit` 限制及默认 `content` 汇总计数）、`grep.hidden: false`、0 匹配正则元字符提示 `literal: true`、`glob` 裸 `*.ts` 0 匹配提示 `**/*.ts`。
  - `bash` / `job_*`：验证超时转后台返回精确 `next_offset`（未截断不重读、已截断给 `0`）与防重入提示；验证 `job_output` 省略 `job_id` 返回任务概览（走 `control` 车道）、运行中未传 `wait_ms` 默认等待 5s（可用 ~300ms 短任务快测，且不饿死 `control` 车道）与显式 `wait_ms: 0` 秒回、分页展示 `total_bytes`/剩余进度；验证 32 并发上限报错自带活跃任务清单；验证空输出显示 `（无输出）` 与 `GIT_TERMINAL_PROMPT=0` 生效。
- **缝隙 2（辅助缝隙：Rust 执行层单元测试 `cargo test`）**：
  - 覆盖端到端不便真等时或纯算法边界：`grep`/`glob` 超时中断（短超时夹具验证退出且不误报 0 匹配）、`alternatePath` Unicode NFC 归一化与沙箱边界校验、`OutputSink` 流式 `total_lines` 统计、报错 4 KB UTF-8 多字节边界中间截断、ADR-0011 `is_control_request` 路由判定、Unix `128+sig (SIGNAME)` 格式化。
- **既有测试先例与约束**：
  - 遵循仓库测试规范（先 `npm run build` 再跑 `vitest --pool=vmThreads`，断言错误 `message` 字符串而非 `toBeInstanceOf(Error)`，子进程超时 `>= 15_000ms`）；
  - 同步更新因文案/默认行为升级而受影响的既有测试断言（含 `tests/log.test.ts` 与 `tests/panel.test.ts` 中对运行中任务调用 `job_output` 做即刻探测的用例需显式传 `wait_ms: 0`，以及 `tests/glob-grep.test.ts`、`tests/edit.test.ts`、`tests/read-write.test.ts`、`tests/jobs.test.ts` 等受影响断言）。

## Out of Scope

- 不新增第 10 个工具（活跃任务概览融进 `job_output` 可选 `job_id` 与并发上限报错）。
- 不启用 `outputSchema` / `structuredContent`（因 Claude Code 会覆盖可读 `TextContent` 且 Gemini Web 会压平为纯文本）。
- 不注入 `CI=1` 环境变量（避免改变 `vitest`/构建工具默认行为）。
- `edit` 不做 `read` 式的静默改读，也不新增忽略行首缩进的第 4 级匹配。
- 不修改 `GLOSSARY.md`（无新领域术语冲突），不新增 `docs/adr/`（全部改动向后兼容且可逆）。

## Further Notes

- 关联调研文档与只读参考源码（实现时按需查阅，严禁修改 `cankaoproject/`）：
  - 调研总览：`nexus-mcp/docs/research/mcp-agent-info-ergonomics.md`（含 MCP 官方规范 `2025-03-26`–`2026-07-28`、主流编程 Agent 调研，以及 `cankaoproject/codex` 与 `cankaoproject/opencode` 一手源码逐行对照）；
  - `cankaoproject/opencode` 参考文件：`packages/core/src/instructions/builtins.ts`、`packages/core/src/tool/runtime.ts`、`packages/core/src/tool/search.ts`、`packages/core/src/tool/plugin/{read,edit,write,glob,grep,shell}.ts`、`packages/core/src/shell.ts`、`packages/core/src/shell/result.ts`、`packages/core/src/ripgrep.ts`；
  - `cankaoproject/codex` 参考文件：`codex-rs/core/src/context/world_state/{environment,tools,command_sessions}.rs`、`codex-rs/core/src/tools/handlers/shell_spec.rs`、`codex-rs/core/src/unified_exec/{mod,process_manager}.rs`、`codex-rs/utils/string/src/truncate.rs`。
- 实施期注意事项：
  - 将 `沙箱根：<abs_root>` 放在 `read`/`bash`/`job_start` 描述后半句，确保即使**沙箱根**目录名含 `.` 也不会截断前半句核心能力描述；
  - 全部改动实现并经本地热切换部署后，在 Gemini 真机侧做一轮抽检（延迟工具清单完整性、相对路径 + `Did you mean`、超 45s 转后台 `next_offset` 与 `job_output()` 无参概览）。
- 严守仓库红线：不读取/打印 `config.json`、不启用 GitHub Actions、`cankaoproject/` 严格只读、不经明确许可不执行 `git commit` / `git push`。
