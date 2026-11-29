# 工具体验升级 v2 规划对话导出

> 导出时间：2026-11-29。记录「工具体验升级 v2」规划过程中的代码基线核实、双仓一手源码调研核心发现与用户拍板的全部边界取舍，供后续实现核查溯源。

## 一、勘察核实的既有代码基线

1. **`edit_match.rs` 已具备的核心能力**：
   - 已完整移植 `opencode` 三级匹配：精确 → Unicode 归一化（28 个码点）→ 行级 `trim_end` + Unicode 归一化（05 号票既有决策明确保持行首缩进严格一致，不引入忽略缩进第 4 级）。
   - 已具备混合 CRLF/LF 的 LCS 行尾保真（`with_region_endings` / `align_lines`）、`endings_only` 原字节分支、`miss_hint`（`new_string` ≥ 20 字符已应用检测 + 12 行投票定位）以及多匹配报前 10 处行号。
   - **真实缺口**：`run_edit` 未处理 UTF-8 BOM（未剥离前导 BOM 也未在写回时保留）、未拦截 NUL 字节二进制文件、大文件未命中时 `miss_hint` 无扫描保护上限、缺失文件无 `Did you mean` 建议。
2. **`glob_search.rs` 基线**：
   - 已基于 `ignore::WalkBuilder::build_parallel()` 并硬编码 `.hidden(false)`（即当前默认包含隐藏文件/目录，仅显式排除 `.git` 并剪枝越界/悬空 symlink）。
3. **`@modelcontextprotocol/sdk` v1.32.2 入参校验基线**：
   - `registerTool` 原生支持传入完整 `z.object(shape).strict()`，`tools/list` 通过 `toJsonSchemaCompat` 导出 `additionalProperties: false`，`validateToolInput` 校验失败时直接抛出包含未知键名的 `InvalidParams` 错误（不回显字段值）。

## 二、两份一手源码调研沉淀

1. `docs/research/tool-ergonomics-v2-opencode-vs-codex.md`：
   - 核实 `opencode` `read-filesystem.ts` / `read.ts` / `edit.ts` / `glob.ts` / `tool-input-repair.ts` 与 `codex` `text_file.rs` / `seek_sequence.rs` / `file-search` / `ErrorContextBudget` 的逐行实现。
   - 关键警示：`opencode` 列目录未过滤越界 symlink、`missingFolder` 向上追溯未在 workspace root 处截断——`nexus-mcp` 移植时必须补齐**沙箱根**硬边界。
2. `docs/research/codex-shell-replacement-for-read-list.md`：
   - 核实 `codex` 在 `rust-v0.117.0` 退役 `read_file`/`grep_files` 后，100% 改用 `exec_command` + `write_stdin`（`unified_exec`）配合 `apply_patch`、OS 级沙箱免审批与 `parse_command` 语义折叠。
   - 明确结论：`nexus-mcp` 运行在 Windows 单目录应用层沙箱且服务通用云端模型，不应删工具退化为纯 shell，应坚持 **9 工具黄金平衡**（目录枚举融进 `read`，不增第 10 工具）。

## 三、用户拍板的 10 项关键决策（Q1–Q10）

- **Q1（`read` 超大单行阈值）**：仅当单行自身超过 `maxOutputBytes`（默认 64 KiB）时才触发 2,000 字符摘录；普通未超限长行完整返回以保护 `edit` 精确匹配。
- **Q2（`read` 目录模式契约）**：列直属子项（非递归）、目录优先带 `/` + 大小写不敏感字母序、**不套 `.gitignore`**（点文件与 `.scratch/` 可见）、过滤越界/悬空符号链接、目录默认单页 **200 项**（上限 2,000）。
- **Q3（`read` 其余容错与版式）**：全部纳入——越界正 `offset` 自动回退末尾最多 100 行、缺失文件 `Did you mean`（最多 3 条、上溯硬停在**沙箱根**）、剥离文件头 UTF-8 BOM、NUL 字节拦截二进制、元数据统一置顶至输出第 1 行。
- **Q4（`edit` 加固边界）**：保留现有三级匹配（不增忽略缩进第 4 级）；补齐 UTF-8 BOM 剥离匹配与写回保留单个 BOM；NUL 字节拦截；复用 `read` 的 `Did you mean`；补齐混合 CRLF+LF + 多匹配 + 首行 BOM 组合测试。
- **Q5（两个轻量项）**：`glob` 纳入 `hidden` 开关且默认 **`true`**（保持向后兼容，传 `false` 跳过隐藏条目，`.git` 始终排除）；入参校验回显未知键名纳入 v2。
- **Q6（目录边界、超大单行分流与元数据模板）**：目录传负 `offset` 报错，空目录/越界返回 0 项；超大单行位于中间行时停在上一行引导 `offset=N`，位于首行时摘录前 2,000 字符并引导 `offset=N+1`；头部统一用 `[文件 <path> | ...]` / `[目录 <path> | ...]` 单行置顶格式。
- **Q7（缺失文件不做静默改读）**：不做 `opencode` 式的 `canonical()` 静默替身读取，文件不存在一律报错并附 `Did you mean` 建议。
- **Q8（`edit` 大文件 `miss_hint` 上限）**：文件超过 **1 MiB** 且未命中时跳过 `miss_hint` 全文扫描，提示改用 `grep` 定位后重试。
- **Q9（入参严格校验策略）**：全部 9 个工具统一使用 `z.object(shape).strict()`，导出 `additionalProperties: false` 并在传错键名时直接回显未知键名（不回显字段值）。
- **Q10（领域文档与 ADR）**：不修改 `GLOSSARY.md`（无新增跨模块领域概念），不新增 ADR（所有策略局限在单工具行为边界内、后续调整成本低）。

## 四、拆票审核确认

用户确认 5 张垂直切片任务票（`01`–`05`）粒度、顺序与依赖无误，按本地 Markdown 模式落盘于 `.scratch/tool-ergonomics-v2/issues/`。
