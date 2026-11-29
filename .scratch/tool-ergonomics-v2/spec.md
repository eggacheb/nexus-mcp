# 工具体验升级 v2（`read` / `edit` 智能容错加固、`glob.hidden` 与严格入参校验）规格

Status: ready-for-agent

## Problem Statement

在「工具体验升级 v1」完成 `bash` / `job_*` / `grep` / `write` 加固之后，云端 AI **连接器**在日常读写与修改本地文件时，仍存在几类高频摩擦点导致无谓的多轮试错：

1. **`read` 缺乏自恢复与防污染护栏**：
   - 传入目录路径时直接报错，模型不得不退回去用 `glob` 或 `bash` 列目录；
   - 传入超出文件末尾的 `offset` 时只返回空内容，模型必须再补一轮负 `offset` 重试；
   - 文件名拼错或中间目录拼错时只报「文件不存在」，缺少同目录/最近存在父目录的相似项提示；
   - 遇到 minified JS / 单行 JSON 这类超过 `maxOutputBytes`（默认 64 KiB）的超大单行时，按 64 KiB 硬截断既浪费大量上下文，又无清晰跳过引导；
   - 不会剥离文件头 UTF-8 BOM（`\uFEFF`），也不通过 NUL 字节提前拦截二进制文件；
   - 行范围与截断提示写在输出尾部，存在被外层尾部截断吞掉的风险（尚未对齐 v1 的元数据置顶规范）。
2. **`edit` 缺少 UTF-8 BOM 闭环与边界防护**：
   - 虽然**执行层**的匹配逻辑（`edit_match`）已具备三级匹配（精确 → Unicode 归一化 → 行级 `trim_end`）、混合 CRLF/LF 的 LCS 行尾保真、`miss_hint` 与多匹配前 10 处行号提示，但读入时未剥离前导 UTF-8 BOM、写回时未保留原有 BOM——一旦 `read` 剥离 BOM，编辑带 BOM 文件的首行就会匹配失败或覆写丢 BOM；
   - 未拦截含 NUL 字节的二进制文件；超大型文件匹配失败时 `miss_hint` 全文归一化扫描存在内存与 CPU 峰值风险；文件不存在时也缺少 `Did you mean` 建议。
3. **`glob` 与入参校验轻量缺口**：
   - `glob` 当前默认包含隐藏文件/目录（除 `.git`），但未提供 `hidden` 开关让模型按需排除隐藏条目；
   - 工具入参校验由 MCP SDK 默认剥离未知键，模型把 `old_string` 拼成 `oldString` 或把 `path` 拼成 `file_path` 时，报错仅提示缺失必填字段而不点出拼错的未知键名，增加盲猜重试轮次。

## Solution

坚持 **9 个稳定工具**不膨胀（不新增列目录工具，也不照搬 Codex 退化为纯 shell），在**协议层**与**执行层**落地「工具体验升级 v2」：

1. **`read` 全面升级为带自恢复的读文件/列目录入口**：
   - 传目录路径时自动分页列出直属子项（目录优先带 `/` + 字母序，不套 `.gitignore`，过滤越界/悬空符号链接，默认单页 200 项上限 2000）；
   - `offset > total_lines` 时自动回退读取末尾最多 100 行，并在头部注明总行数与回退事实；
   - 文件不存在时不做静默改读，而是在**沙箱根**内定位同目录或首个缺失父目录（对命中的最近存在祖先目录先做 `canonicalize` 验根，防止越界目录符号链接泄露），按四级相似度算法给出最多 3 条 `Did you mean` 建议；
   - 普通长行（≤ `maxOutputBytes`）保持完整返回以保护 `edit` 匹配；仅当单行自身超过 `maxOutputBytes` 时，位于中间行则停在上一行引导 `offset=N`，位于首行则摘录前 2,000 字符（并受 `maxOutputBytes` 字节预算双上限钳制）并引导 `offset=N+1`；
   - 自动剥离文件头单个 UTF-8 BOM、通过 NUL 字节提前拦截二进制文件，并将行范围/回退/截断/目录分页元数据统一置顶到输出第 1 行。
2. **`edit` 补齐 BOM 闭环与大文件/二进制/缺失建议防护**：
   - 保持既有三级匹配（行首缩进严格一致，不引入忽略缩进的第 4 级）；
   - 读入时剥离文件头单个 UTF-8 BOM 参与匹配（含 `endings_only` 分支与 `miss_hint`），写回时原样保留至多一个前导 BOM；
   - 拦截含 NUL 字节的二进制文件；原始文件超过 1 MiB 且未命中时跳过 `miss_hint` 全文扫描并提示改用 `grep`；文件不存在时复用 `read` 的 `Did you mean` 建议。
3. **两项轻量增强**：
   - `glob` 新增可选 `hidden: boolean`（默认 `true` 保持向后兼容，传 `false` 跳过隐藏文件与目录，`.git` 始终排除）；
   - 全部 9 个工具的输入校验统一启用严格对象模式（`z.object(...).strict()`），导出 `additionalProperties: false` 并在传错键名时直接回显未知键名（仅键名、不回显值）。

## User Stories

1. 作为调用 `read` 的模型，我想直接传入目录路径就能看到按「目录优先（带 `/`）+ 字母序」分页排列的直属子项（含点文件与 `.scratch/`，且不泄露指向**沙箱根**外的符号链接），以便零新增工具就能快速浏览目录结构。
2. 作为调用 `read` 的模型，我想传入超出文件总行数的正 `offset` 时自动收到文件末尾最多 100 行并在输出顶部看到总行数与回退说明，以便一轮拿到内容、不再额外重试。
3. 作为拼错文件名或子目录名的模型，我想 `read` 和 `edit` 在文件不存在时直接给出**沙箱根**内同目录或最近存在父目录下最相似的最多 3 个 `Did you mean` 候选路径，以便一轮自愈而不暴露沙箱外任何目录。
4. 作为读取含压缩 JS 或单行 JSON 文件的模型，我想普通长行不被随意截断（保证后续 `edit` 能精确匹配），而单行自身超过 `maxOutputBytes` 时既不把 64 KiB 垃圾灌进上下文，又能看到前 2,000 字符摘录和 `offset=N+1` 跳过引导。
5. 作为在 Windows 上读写带 UTF-8 BOM 文件的开发者与模型，我想 `read` 自动剥离文件头 `\uFEFF`，且 `edit` 在修改首行或任意行时既不因 BOM 匹配失败、写回后又能原样保留单个 UTF-8 BOM。
6. 作为操作大文件或二进制文件的模型，我想 `read` 与 `edit` 能通过 NUL 字节提前拦截二进制文件，且编辑超过 1 MiB 的大文件匹配失败时能快速返回提示改用 `grep`，不因全文投票扫描卡顿。
7. 作为调用 `glob` 的模型，我想在默认保持搜索隐藏文件（向后兼容）的同时，能够传 `hidden: false` 过滤隐藏文件与目录（且 `.git` 始终排除）。
8. 作为调用任意工具的模型，我想在不小心把参数名拼错（如 `oldString`、`file_path`）时，校验错误直接点出多余的未知键名且不泄露字段值，以便立刻修正重试。

## Implementation Decisions

- **保持 9 个稳定工具不新增工具**：不新增 `list_dir` 工具，目录枚举完全融进 `read`；严格维持**协议层**不触碰沙箱磁盘（ADR-0001），所有目录遍历、相似度建议、BOM/NUL 处理均在**执行层**完成。
- **`read` 协议层透传与参数契约**：
  - `path` 保持必填，空串/纯空白继续在**协议层**报 `path 不能为空`（列**沙箱根**传 `"."`）；同步更新 `read` 的 `path`/`offset`/`limit` 字段描述。
  - **协议层**不再为 `read` 提前填充默认 `limit: 2000` 或默认 `offset: 1`，而是将 `offset` 与 `limit` 按需透传给**执行层**（未传时省略），由**执行层**判定目标为文件或目录后分别套用默认 `2000` / `200` 条上限，并准确区分空文件是否显式传入了 `offset > 1`。
- **`read` 目录模式契约**：
  - 入口路径校验改为允许文件或目录（先完成**沙箱根**词法与 `canonicalize` 双道验根）。
  - 命中目录时：若传入负 `offset` 直接报错（提示负偏移仅适用于文件）；仅列直属子项（非递归），不套用 `.gitignore`（保留点文件与隐藏目录可见），过滤指向**沙箱根**外或悬空的符号链接以及非文件/目录/链接的特殊条目；目录名末尾追加 `/`；排序为「目录优先 + 大小写不敏感字母序（同字母序再按原字符串稳定决胜）」。
  - 目录分页与预算：复用 `offset`（默认 `1`）与 `limit`（目录未传 `limit` 时默认 `200`，上限仍为 `2000`），同时受 `maxOutputBytes` 字节上限约束（在整项边界截停并给 `offset=<next>` 引导）；空目录或 `offset` 超出总项数返回 `0` 项（不报错、不回退，头部注明 `共 0 项` 或 `共 <total> 项，offset=<offset> 超出末尾`，不拼出 `第 0-0 项`）。
- **`read` 文件模式容错与元数据置顶**：
  - **二进制与 UTF-8 校验**：读入字节后先检 NUL 字节（`0x00`），命中直接报二进制文件不支持读取（文案明确说明检测到二进制/NUL 字节、仅支持 UTF-8 文本）；随后校验 UTF-8。
  - **UTF-8 BOM 剥离**：与 `edit` 口径完全一致，仅剥离文件开头单个前导 UTF-8 BOM（`strip_prefix('\u{FEFF}')`），正文中间行内的 `\uFEFF` 原样保留；纯 3 字节 BOM 文件视作 0 行空文件。
  - **越界 `offset` 自动回退**：当文件非空（`total_lines > 0`）且正 `offset > total_lines` 时，自动回退读取末尾 `min(limit, 100)` 行（总行数不足时从第 1 行起读至末尾），并在响应中标明回退状态与原始请求的 `offset`；空文件（`total_lines == 0`）保持空文件提示（显式传 `offset > 1` 时附超尾说明）。
  - **超大单行摘录（按单行字节 > `maxOutputBytes` 触发）**：
    - 普通长行只要整行可放进 `maxOutputBytes`（默认 64 KiB）就完整输出，不做 2,000 字符硬截断，保护后续 `edit` 匹配。
    - 单行自身字节数超过 `maxOutputBytes` 时：若该行位于本页**中间行**（本页已渲染 ≥1 行），直接停在上一行并返回，引导下次以 `offset=N` 单独读取该行；若该行位于本页**首行**（`offset` 指向该行），按 UTF-8 字符边界摘录前 `2,000` 字符并受「`maxOutputBytes` 扣除行号前缀后的剩余字节」双重钳制，返回该行原始字节数、摘录标记与 `offset=N+1` 续读引导。
    - 当越界回退与超大单行同时命中（例如末尾页首行或中间行超过 `maxOutputBytes`），头部元数据同时保留回退说明与超大单行摘录/`offset` 引导。
  - **输出头部元数据置顶**：在**协议层**格式化 `read` 响应时，将所有状态元数据统一放在正文第 1 行（而非尾部）：
    - 文件：`[文件 <path> | 第 <start>-<end> 行，共 <total> 行]`（如有越界回退、超大单行摘录、字节上限省略或后续行续读，直接在头部同行附加清晰引导）。
    - 目录：`[目录 <path> | 第 <start>-<end> 项，共 <total> 项]`（0 项时用 `[目录 <path> | 共 <total> 项...]`；有下一页在头部同行附加 `用 offset=<next> 继续`）。
- **缺失文件 `Did you mean` 只读建议（`read` 与 `edit` 共用）**：
  - **不做静默改读**：文件不存在一律返回错误，仅在错误文本后附加建议。
  - **首个缺失父目录定位与双重沙箱硬边界**：仅在词法校验已确认目标位于**沙箱根**内且目标不存在时触发；若直接父目录存在则定位直接父目录，否则逐级上溯直至最近存在的祖先节点，**上溯严格硬停在沙箱根**；**在 `read_dir` 之前必须先对该最近存在祖先节点执行 `canonicalize` 并用 `classify(&root.canonical, ...)` 验根**——若其真实路径落在沙箱根外（如经由指向根外的目录符号链接访问不存在子路径），直接返回路径越界错误、绝不枚举；若最近存在祖先是普通文件或目标为悬空符号链接，跳过建议直接返回原错。
  - **四级 `similar` 排序算法**：统一转小写并提取去扩展名的 `stem`（无 stem 如 `.gitignore` 退回原名），拼写容错上限 `typos = len < 3 ? 0 : len < 5 ? 1 : 2`。优先级：① 大小写不敏感相等 → ② 同 stem 不同扩展名 → ③ 子串包含（要求双方较短长度 ≥ 3，完整名或 stem 互为子串）→ ④ stem 的 Levenshtein 编辑距离 `<= typos`（且长度差 `<= typos`）。同级按完整小写名编辑距离升序、字典序升序，**最多返回 3 条**；候选以相对**沙箱根**正斜杠路径展示（目录候选末尾带 `/`），过滤指向沙箱外或悬空的符号链接。
- **`edit` 加固**：
  - 保留现有三级匹配（精确 → Unicode 归一化 → 行级 `trim_end`，行首缩进必须严格一致）与混合 CRLF/LF 的 LCS 行尾保真。
  - **UTF-8 BOM 闭环**：读入字节先做 NUL 字节二进制拦截与 UTF-8 解码，随后按与 `read` 一致的口径剥离文件头单个前导 `\uFEFF` 再进入匹配（含 `endings_only` 分支、行号计算与 `miss_hint`）；完成替换后按 `want_bom = orig_had_bom || replaced.starts_with('\u{FEFF}')` 规范为至多一个前导 UTF-8 BOM 构造最终落盘字节（避免第 2 行含 `\uFEFF` 误给文件头加 BOM），并用最终落盘字节与原始文件字节比对判定是否无实际改动。
  - **大文件 `miss_hint` 防护**：按原始文件字节数判定（`bytes.len() > 1_048_576`，即 **1 MiB**），超限且 `old_string` 未命中时跳过 `miss_hint` 全文扫描，改为提示「文件较大已跳过近似行扫描，请用 `grep` 定位后重试」。
  - **缺失文件建议**：目标文件不存在时复用同一套 `Did you mean` 辅助函数附加最多 3 条建议。
- **`glob` 新增 `hidden` 开关**：
  - Schema 新增可选 `hidden: z.boolean().optional()`（默认 `true`，保持既有行为向后兼容）。
  - **执行层** `WalkBuilder` 将硬编码的 `.hidden(false)` 改为 `.hidden(!request.hidden)`；`.git` 排除与越界/悬空符号链接剪枝在 `hidden: true/false` 下均保持无条件生效。
- **全部 9 个工具统一严格入参校验**：
  - **协议层** `registerTools` 通过统一辅助函数将全部 9 个工具的 `inputSchema` 封装为 `z.object(shape).strict()`（`@modelcontextprotocol/sdk` v1.32.2 原生支持，与 `read.offset` 的 `.refine()` 兼容），在 `tools/list` 导出 `additionalProperties: false`，校验失败时由 SDK 返回 `CallToolResult { isError: true }` 并包含未知键名与缺失字段说明（仅回显键名、绝不回显字段值，满足日志与报错脱敏红线）。
- **工具描述同步精简更新**：同步更新 `read` 工具描述与**面板** `TOOL_SUMMARY`（注明支持读文件与列目录）；更新 `glob` 工具描述（注明 `hidden` 参数默认包含隐藏文件，**面板** `TOOL_SUMMARY` 的 `"按通配符找文件"` 保持不变）。

## Testing Decisions

- **好测试标准**：只断言外部可观察行为（MCP 工具返回文本与头部元数据、错误提示、落盘字节与 BOM/行尾、JSON Schema 导出与校验错误），不耦合私有函数结构。
- **缝隙 1（主缝隙：真实 MCP 客户端端到端入口，复用既有 `tests/read-write.test.ts`、`tests/glob-grep.test.ts`、`tests/panel.test.ts`）**：
  - `read`：验证传目录自动列直属子项（目录带 `/` 优先 + 字母序、含点文件、过滤越界/悬空 symlink、默认 200 项分页、`offset`/`limit`、负 `offset` 报错、空目录与越界返回 0 项、`""` 仍报不能为空、`"."` 列出根目录）；验证正 `offset` 超出文件末尾自动回退末尾 100 行及头部提示（含回退 + 超大单行叠加）；验证缺失文件与缺失多级目录给出最多 3 条 `Did you mean` 建议且绝不经由越界目录 symlink 或上溯泄露沙箱外目录；验证普通长行（如 5,000 字符）完整返回不被截断、单行超 `maxOutputBytes` 位于中间行停在上一行、位于首行返回前 2,000 字符摘录（受字节上限双钳制）并引导 `offset=N+1`；验证自动剥离文件头单个 UTF-8 BOM（含纯 BOM 空文件与 BOM+空行）、NUL 字节拦截二进制、头部元数据置顶。
  - `edit`：验证带 UTF-8 BOM 文件可正常编辑首行（含 `endings_only` 与 `miss_hint`）且写回保留单个 BOM，且非首行含 `\uFEFF` 不误给文件头加 BOM、零字节变动不误报成功；验证含 NUL 字节文件被拒；验证缺失文件给出 `Did you mean` 建议；验证大文件（>1 MiB）未命中跳过 `miss_hint` 给出 `grep` 引导；补齐混合 CRLF+LF + 多匹配 + 首行 BOM 的组合回归用例。
  - `glob`：验证不传 `hidden` 默认保持包含隐藏文件（向后兼容）、传 `hidden: false` 跳过隐藏文件与隐藏目录、无论真假 `.git` 均被排除。
  - 严格入参校验：验证对 `read`/`edit`/`glob` 等工具传入未知键（如 `file_path`、`oldString`）或同时缺必填键时，返回 `result.isError === true` 且文本明确回显未知键名、不回显字段值，且 `tools/list` 导出的全部 9 个工具 schema 均含 `additionalProperties: false`。
- **缝隙 2（Rust 执行层单元测试缝隙：`cargo test`）**：
  - 四级 `similar` 建议与编辑距离打分、首个缺失父目录在**沙箱根**硬停与越界目录 symlink 验根拦截、超大单行 2,000 字符 + 字节预算双上限多字节 UTF-8 安全切片、`edit` BOM 剥离与写回保留、`miss_hint` 1 MiB 原始字节阈值跳过等纯逻辑边界单测。
- **既有测试先例与同步更新点**：
  - 遵循 `AGENTS.md`（先构建再跑 `vitest --pool=vmThreads`，禁用 `.toBeInstanceOf(Error)`，子进程超时 `>= 15_000ms`）。
  - 需同步更新的既有测试断言：
    - `crates/executor/src/main_tests.rs`：`read_op_offset_beyond_eof_returns_existing_part`（原断言 `offset=99` 返回空）、`read_op_rejects_non_utf8_with_readable_error`（原夹具含 `0x00` 且断言 `"UTF-8"`）、`read_op_missing_file_and_directory_are_clean_errors`（原断言 `read` 传目录返回 `ok: false`）。
    - `tests/read-write.test.ts`：非 UTF-8 夹具（原含 `0x00` 且断言 `"UTF-8"`）、单行超限与截断/续读提示位置断言（尾部迁至头部）。

## Out of Scope

- 不新增第 10 个工具（如独立 `list_dir`），也不像 Codex 那样移除 `read`/`glob`/`grep` 退化为纯 shell。
- `read` 不做 `opencode` 式的 `canonical()` 静默替身改读，也不引入图片/PDF 媒体解码或分块指数递增扫描（当前文件全量 UTF-8 读取与 `maxOutputBytes` 分页已满足高频场景，按需延后）。
- `edit` 不新增忽略行首缩进的第 4 级模糊匹配（沿用既有 05 号票决策，靠 `miss_hint` 纠偏）。
- 不引入 `codex` 的 `ErrorContextBudget` 多错误预算结构体或 `parse_command` 面板语义折叠。
- 不修改 `GLOSSARY.md`（无新增跨模块领域概念），不新增 ADR（所有策略均局限在单工具行为边界内，后续调整成本低）。

## Further Notes

- 关联一手源码调研文档：
  - `docs/research/tool-ergonomics-v2-opencode-vs-codex.md`（`opencode` 与 `codex` 在 `read`/`edit`/`glob`/入参校验上的逐行源码对照）
  - `docs/research/codex-shell-replacement-for-read-list.md`（Codex 退役 `read_file`/`list_dir` 后的替代机制与对 `nexus-mcp` 9 工具边界的启示）
  - `docs/research/tool-ergonomics-opencode-vs-codex.md`（v1/v2 全景调研）
- 严守仓库红线：不读取/打印 `config.json`、不启用 GitHub Actions、`cankaoproject/` 严格只读、不经明确许可不执行 `git commit` / `git push`。
