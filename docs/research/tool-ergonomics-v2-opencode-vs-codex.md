# 工具体验升级 v2：`opencode` 与 `codex` 一手源码深度调研

> 调研日期：2026-11-29。严格只读勘察本机参考仓 `cankaoproject/opencode/` 与 `cankaoproject/codex/`，对照 `nexus-mcp` 现有实现基线，为「工具体验升级 v2」（`read` 智能容错、`edit` 容错与 BOM 加固、`glob` `hidden` 开关、工具入参校验未知键回显）提供精确到文件与行号的源码依据。

---

## 一、`read`（读文件与目录自恢复）

### 1.1 `opencode` 完整实现机制

核心源码：`cankaoproject/opencode/packages/core/src/tool/read-filesystem.ts`、`cankaoproject/opencode/packages/core/src/tool/plugin/read.ts`、`cankaoproject/opencode/packages/core/src/environment/local.ts`、`cankaoproject/opencode/packages/util/src/text-boundary.ts`

#### 1) 传目录自动列目录
- **判定与分发**（`read-filesystem.ts:118-131`、`local.ts:20-21`）：先尝试读首块，`local.ts` 通过 `fs.stat`（跟随符号链接）发现非普通文件时抛 `Environment.WrongKind`：
  - `actual !== "directory"` → 报 `Path is not a file or directory`。
  - `page.offset < 0` → 报 `A negative offset only works for files, and <path> is a directory`。
  - 否则调用 `files.list` → `list()`。
- **过滤与符号链接**（`local.ts:42-48, 101-106`、`read-filesystem.ts:360-365`）：
  - 直接 `fs.readdir(path, { withFileTypes: true })`，**不遵循 `.gitignore`，不过滤隐藏文件/点文件**。
  - 仅过滤 `item.type === "other"`（FIFO/socket/设备），保留 `file` / `directory` / `symlink`。
  - 对目录内条目不 follow symlink（断链与指向外部的 symlink 均作为普通条目列出、不加 `/`）。
  - **对 `nexus-mcp` 的启示**：`nexus-mcp` 是强单目录沙箱，列目录时应额外按 `glob_search.rs` 同口径过滤指向**沙箱根**外或悬空的符号链接，不泄露沙箱外目标。
- **排序与后缀**（`read-filesystem.ts:124, 360-366`）：
  - 目录名追加路径分隔符（`/`），文件与符号链接不加后缀。
  - 排序：`Number(b.directory) - Number(a.directory) || a.name.localeCompare(b.name)`（**目录优先 + 字母序**）。
- **分页与边界**（`read-filesystem.ts:12, 357-373`、`read.ts:71, 404-414`）：
  - 默认 `limit = MAX_READ_LINES = 2_000`（上限 2,000，`limit === 0` 报错），`offset` 默认 1。
  - 空目录或 `offset` 超出目录项数均返回 `0 entries`（不报错、不回退）。
  - 输出模板：
    - 非空：`Read directory <path>, entries <start>-<end>\n<entry1>\n...`（有下一页时末尾附 `[Output truncated. Continue reading with offset: <next>]`）
    - 空/越界：`Read directory <path>, 0 entries`

#### 2) `offset` 超出文件末尾回退（与负 `offset`）
- **常量与公式**（`read-filesystem.ts:17, 324-343`）：
  - `TAIL_LINES = 100`。
  - 扫描完统计总行数 `total` 后，当 `requested > total`（超尾回退，`tail = true`）或 `requested < 0`（负偏移）：
    `from = Math.max(1, total + 1 + (tail ? -Math.min(page.limit || TAIL_LINES, TAIL_LINES) : requested))`
  - 超尾回退最多回退 `min(limit || 100, 100)` 行；总行数不足时钳制为第 1 行；若回退收集字节超过 `MAX_READ_BYTES`（50 KB），从头部 `shift()` 并 `from++`（保留至少 1 行直至文件末尾）。
  - 空文件（`total === 0`）且显式传 `offset > 1` 时，输出 `0 lines (offset <offset> is past the end; the file has 0 lines)`。
- **元数据位置**（`read.ts:416-440`）：超尾提示直接写在**第 1 行元数据头部括号内**，防止外层尾部截断吞掉提示：
  `Read file <path>, lines <start>-<total> (offset <offset> is past the end; the file has <total> lines)`

#### 3) 缺失文件 `Did you mean` 自恢复建议
源码：`read.ts:136-158, 223-368`
- **静默恢复 `alternatePath`**（`read.ts:140-157, 223-232, 351-356`）：对缺失文件先用 `canonical()`（NFC + 弯单引号/NBSP 归一化）比对同目录 `type === "file"` 条目，仅当**唯一命中**时静默改读真实文件。
- **定位首个缺失父目录**（`read.ts:267-316`）：
  - 若直接父目录存在：在父目录条目中跑 `similar()`，拼出完整候选路径。
  - 若直接父目录不存在：从 `child = folder`、`parent = dirname(folder)` 向上追溯，直到找到最近存在的 `parent`（遇到非 NotFound 错误则停止），对 `parent` 的子项与 `basename(child)` 跑 `similar()`，并附加提示 `The folder <child> does not exist. The nearest folder that does is <parent>.`。
  - **沙箱边界警示**：`opencode` 的 `while (parent !== child)` 未在 workspace root 处截断；`nexus-mcp` 移植时**必须把上溯硬停在沙箱根**，绝不列出沙箱根之外的任何目录项。
- **四级 `similar()` 打分算法**（`read.ts:322-368`）：
  - 转小写，计算 `wanted = stem(name)`（去扩展名；`.gitignore` 类无 stem 退回原名），拼写容错上限 `typos = wanted.length < 3 ? 0 : wanted.length < 5 ? 1 : 2`。
  - 四级优先级（跳过原名自身与 `canonical` 相等项）：
    1. **Tier 1**：大小写不敏感完全相等（`candidate === name`）
    2. **Tier 2**：同 stem 不同扩展名（`stem(candidate) === wanted`）
    3. **Tier 3**：子串包含（要求 `min(found.length, wanted.length) >= 3`，完整名或 stem 互为子串）
    4. **Tier 4**：stem 的 Levenshtein 编辑距离（`typos > 0 && |len_diff| <= typos && editDistance(found, wanted) <= typos`）
  - 排序：`rank` 升序 → 完整小写名编辑距离升序 → 字典序；**最多返回 3 条**（不区分文件与目录）。

#### 4) 超大单行摘录（`816d7774` 纠偏）
源码：`read-filesystem.ts:13, 18-20, 148-157, 223-267, 300-305`、`read.ts:419-429`
- **常量**：`MAX_READ_BYTES = 50 * 1024`（51,200 B）、`EXCERPT_CHARS = 2_000`、`EXCERPT_BYTES = 4 * (EXCERPT_CHARS + 1) = 8_004` B。
- **触发条件**：**仅当单行原始字节数 > `MAX_READ_BYTES`（50 KB）时触发**；2,000 字符 ~ 50 KB 的普通长行**不截断**，保持原文完整以免破坏 `edit` 精确匹配。
- **首行 vs 中间行分流**：
  - **中间行超大**（当前页已有 `entries.length > 0`）：**不截断也不拼入当前页**，直接停在上一行并设 `next = line`（扫描循环也有提前短路，不等 `\n`），引导模型下次用 `offset = line` 单独读这一行。
  - **首行超大**（`entries.length === 0`）：仅解码前 `EXCERPT_BYTES`，按码点安全边界截取前 `2,000` 字符记为 `oversized = { line, bytes, excerpt }`，设 `next = line + 1`（若文件后还有字节），本页仅返回该行摘录：
    ```text
    Read file <path>, line <N>
    <N>: [line <N> is <size>; only its first 2,000 characters are shown below]
    <excerpt>
    [Output truncated. Continue reading with offset: <N+1>]
    ```
  - **超尾回退遇到超大行**：清空之前的 `entries` 并把 `from = line + 1`；若该超大行本身就是末行，则最终展示该超大行摘录。

#### 5) UTF-8 BOM、二进制判定、元数据置顶与分块扫描
- **UTF-8 BOM**（`read-filesystem.ts:151, 195, 245-249`）：全文快路径通过 `TextDecoder` 默认剥离；分页路径仅剥离文件开头（`start === 0`）或多块非超尾页首行的 `\uFEFF`，中间行正文内的 `\uFEFF` 保留。
- **二进制判定**（`read-filesystem.ts:134-150, 193, 284-287, 341, 345`）：不看扩展名、不按控制字符比例拒绝，非媒体文件**唯一判定条件是 NUL 字节（`0x00`）**（分页路径仅在 `firstNul < consumed` 时报错）。
- **分块指数递增扫描**（`read-filesystem.ts:15-16, 277-315`）：`FIRST_CHUNK = 256 KiB` → `4x` 递增至 `MAX_SCAN_CHUNK = 4 MiB`；在接近目标行收集时回落 256 KiB，并记录 `checkpoints` 供超尾/负偏移重读。

### 1.2 `codex` 对照
- `codex` 当前未向模型暴露 `read_file` / `list_dir` 工具（`codex-rs/core/src/tools/handlers/mod.rs:1-89`）。
- 底层 `LocalFileSystem`（`codex-rs/exec-server/src/local_file_system_read.rs:13-70`、`local_file_system.rs:724-909`）：
  - 单文件读取硬上限 `MAX_READ_FILE_BYTES = 512 MiB`（`metadata.len()` + `take(MAX + 1)` 双阶段校验），按 `FILE_READ_CHUNK_SIZE = 1 MiB` 分块可取消读；文本校验仅靠 `String::from_utf8`（无 NUL 字节检测）。
  - `read_directory` 不排序、不分页、不过滤隐藏文件、静默跳过悬空符号链接；递归 `sync_walk` 有硬上限（深度 64、目录 10,000、条目 50,000、响应 4 MiB）与每层字典序排序。

---

## 二、`edit`（精准编辑与容错）

### 2.1 `opencode` vs `codex` vs `nexus-mcp` 核心对比

| 维度 | `opencode` (`edit.ts` / `file-write.ts` / `bom.ts`) | `codex` (`apply-patch/src/{seek_sequence,text_file,file_update}.rs`) | `nexus-mcp` 现状 (`edit_match.rs` / `main.rs`) |
| :--- | :--- | :--- | :--- |
| **匹配层级** | 3 级：精确 → Unicode 归一化 → 行级 `trimEnd` + Unicode 归一化（**行首缩进必须一致**） | 4 级：精确 → `trim_end` → `trim`（忽略行首缩进）→ `trim` + Unicode 归一化（**贪心首次命中，无唯一性检查**） | **已完整对齐 `opencode` 3 级**（Unicode 字符表与 `opencode`/`codex` 完全一致，共 28 个码点） |
| **多匹配处理** | 报匹配总数，要求补充上下文或设 `replaceAll: true`（不报行号） | 不报错，从游标 `line_index` 起替换第 1 处 | **已优于 `opencode`**：报总数 + 前 10 处行号 |
| **UTF-8 BOM** | 读入 `Bom.split(/^\uFEFF+/)` 剥离后再匹配（含 `endingsOnly`）；写回读磁盘前 3 字节保留至多 1 个 BOM | `text_file.rs` **未做 BOM 剥离与保留**（首行替换会丢 BOM） | **缺口**：`run_edit` 未剥离也未保留 BOM（`run_write` 已在 v1 实现保留） |
| **混合 CRLF/LF** | LF 视图匹配 + LCS `alignLines` 继承原行尾，新行回退局部/全文件主行尾；`endingsOnly` 原字节匹配 | `SourceFile` 逐行记录 `Lf`/`CrLf`/`Cr`，未改行与上下文行原样保留，新行取首个出现行尾 `preferred_ending` | **已完整对齐 `opencode`**（LF 视图 + LCS 对齐 + `endings_only` 分支） |
| **失败提示 `missHint`** | `newString.trim().length >= 20` 已应用检测 + 含字母/数字行投票（`count * 2 >= wanted`），输出最多 12 行（单行 200 字符截断）；无大文件上限 | 仅报 `Failed to find context / expected lines`，无行投票定位 | **已完整对齐 `opencode`**（含已应用检测与 12 行投票）；无大文件扫描保护 |
| **缺失文件 / 二进制** | `File not found`（**`edit` 不给 `Did you mean`**）；`isUtf8` 拒非法 UTF-8（无 NUL 检测） | `Failed to read file to update`；`String::from_utf8` 拒非法 UTF-8 | `文件不存在`；`String::from_utf8` 拒非法 UTF-8（无 NUL 检测） |

> 关键结论：`nexus-mcp` 的 `edit_match.rs` 已基本完整移植 `opencode` 的核心引擎，且多匹配行号提示已优于 `opencode`。**真正的缺口**集中在：
> 1. **UTF-8 BOM 闭环**（`run_edit` 读入剥离前导 BOM 参与匹配/行号/`miss_hint`，写回时保留单个 BOM；注意当 `read` 剥离 BOM 后，若 `edit` 不剥离 BOM，编辑带 BOM 文件的第 1 行会直接失败）。
> 2. **二进制 NUL 拦截与大文件 `miss_hint` 防护**（避免大文件匹配失败时全文 `replace` + `normalize_for_match` 造成内存/CPU 峰值）。
> 3. **缺失文件是否复用 `read` 的 `Did you mean` 建议**（`opencode` 未给，但 `nexus-mcp` 在执行层复用同一辅助函数成本极低）。

---

## 三、`glob` 与 `hidden` 开关

### 3.1 `opencode`（`tool/plugin/glob.ts:18-29`、`ripgrep.ts:212-228`）
- Schema：`hidden?: boolean`，描述为 `"Include hidden files and directories (default: false)."`。
- 底层调用 `rg --no-config --files`：
  - `hidden: true` → 追加 `--hidden`；不加 `!**/.*`。
  - `hidden: false`（默认）→ **显式追加 `--glob=!**/.*`**（源码注释：`Positive globs override rg's hidden-file filter; exclude before applying the result limit.`）。
  - **无论 `hidden` 真假，始终追加 `--glob=!**/.git/**`** 排除 `.git`。

### 3.2 `codex`（`file-search/src/lib.rs:444-483`）
- 使用 Rust `ignore::WalkBuilder`：硬编码 `.hidden(false)`（默认包含隐藏文件/目录）、`.follow_links(true)`、`.require_git(true)`。
- **注意坑点**：`codex` 的 `file-search` 未显式过滤 `.git`，除非调用方传入 `exclude`；而 `nexus-mcp` 的 `glob_search.rs:56-75` 在移植 `codex` 的 `WalkBuilder` 时**已正确补上了 `.git` 过滤与越界 symlink 剪枝**，并且目前硬编码 `.hidden(false)`（默认包含隐藏条目）。

### 3.3 对 `nexus-mcp` 的取舍含义
- `nexus-mcp` 底层走 Rust `WalkBuilder`（非 `rg --files`），因此天然不存在 `rg --glob` 覆盖隐藏过滤的坑；只需把 `builder.hidden(!request.hidden)` 接入即可，且 `.git` 排除与符号链接验根保持不变。
- 关键决策仅在于 **`hidden` 默认值是保持 `true`（向后兼容现有行为，允许显式传 `hidden: false` 跳过点文件）还是改为 `false`（对齐 `opencode`，但属于破坏性变更）**。

---

## 四、工具入参校验失败回显未知键名与错误预算

### 4.1 `opencode` 的精巧机制（`plugin/tool-input-repair.ts:150-194`）
- 触发时机：在 `execute.before` 钩子（Schema 校验**之前**）运行 `repairObject`。
- **核心策略（第 161、170-174 行）**：
  ```ts
  const missing = required.some((key) => !Object.hasOwn(parsed, key))
  // 仅当必填键齐全 (!missing) 时，静默剥离 closed object 的多余未知键；
  // 若缺了必填键 (missing === true)，刻意保留未知键交给下游 strict schema 报错！
  if (!declared && schema.additionalProperties === false && !patterned && !composed && !missing) {
    delete next[key]
  }
  ```
- **效果与安全**：
  - 模型多传了一个无关字段但必填键齐全 → 静默忽略、直接执行成功（容错）。
  - 模型把必填键拼错了（如 `old_string` 写成 `oldString`，`path` 写成 `file_path`）→ `missing` 为 `true`，未知键被保留下来进入下游 strict 校验，报错中直接列出缺失键名与多余未知键名；**只暴露键名、绝不暴露字段值**（满足日志与报错脱敏红线）。

### 4.2 `codex` 的机制（`core/src/tools/handlers/mod.rs:90-97`、`multi_agents_tests.rs:1885`）
- 无入参自动修复；严格型工具在 Rust 参数结构体上加 `#[serde(deny_unknown_fields)]`，报错直接透传：
  `failed to parse function arguments: unknown field 'interrupt', expected 'target' or 'message'`。
- 另外 `codex` 的 `ErrorContextBudget`（`utils/output-truncation/src/lib.rs:21-46`，单条 256 B / 总计 512 B UTF-8 边界截断）主要用于多环境错误注入上下文，当前 `nexus-mcp` 已有 `MAX_ERR_LOG_CHARS = 160`，暂不需要额外引入该结构体。

### 4.3 在 `nexus-mcp`（`@modelcontextprotocol/sdk` + Zod）中的落地评估
- `nexus-mcp` 当前通过 `server.registerTool(name, { inputSchema: { ... } }, handler)` 注册工具，MCP SDK 内部把 `inputSchema` 包装为 `z.object(shape)`（非 `.strict()`），会在进入 handler 前自动 strip 未知键，校验失败时只报缺失必填键（如 `Required`），模型看不到自己传错的键名（如 `file_path` / `oldString`）。
- 若要复刻 `opencode` 的最佳体验（**必填键齐全时宽容忽略未知键、缺必填键时在错误中点出多余未知键名**，或直接 `.strict()` 报错同时提示允许键名），可在**协议层** `src/tools.ts` 或 MCP 请求入口评估最小侵入实现方式（需核实当前 `@modelcontextprotocol/sdk` 版本对 `z.object().strict()` / `superRefine` 的支持行为）。
