# 04: `edit` UTF-8 BOM 闭环、NUL 二进制拦截与 1 MiB 大文件 `miss_hint` 保护

**What to build:** 补齐 `edit` 在**执行层**的真正缺口：读入先检 NUL 拦截二进制并剥离文件头单个 UTF-8 BOM 参与三级匹配（含 `endings_only`、行号计算与 `miss_hint`），写回时按 `orig_had_bom || replaced.starts_with('\u{FEFF}')` 保留至多一个前导 UTF-8 BOM 并以最终落盘字节判定无改动；对原始字节超过 1 MiB 的大文件在未命中时跳过 `miss_hint` 全文扫描并引导使用 `grep`；补齐大文件、多匹配、混合 CRLF+LF 与首行 BOM 的组合回归测试。

**Blocked by:** 01 (`read` 文件容错与元数据置顶)

**Status:** done

- [x] **UTF-8 BOM 读写闭环（与 `read` 口径一致）**：`edit` 读入带前导 `EF BB BF` 的 UTF-8 文件时，与 `read` 一致剥离文件头单个前导 `\uFEFF` 再执行匹配、行号定位、`endings_only` 与 `miss_hint`（使 `read` 读出的首行原文可直接用于 `edit`）；完成替换后以 `want_bom = orig_had_bom || replaced.starts_with('\u{FEFF}')` 规范为至多一个前导 UTF-8 BOM 构造最终落盘字节（非首行含 `\uFEFF` 不误给文件头加 BOM），并以最终落盘字节与原始文件字节比对判定无改动（避免零字节变动误报成功）。
- [x] **NUL 字节二进制拦截**：目标文件含 `0x00` 字节时直接拒绝编辑并返回明确错误，不修改原文件。
- [x] **1 MiB 大文件 `miss_hint` 保护**：按原始文件字节数判定（`bytes.len() > 1_048_576`），超限且 `old_string` 未命中时跳过 `miss_hint` 全文归一化与投票扫描，改为提示文件较大请先用 `grep` 定位后重试；1 MiB 及以下文件保持原有 `miss_hint`（已应用检测 + 12 行投票定位）行为不变。
- [x] **保留既有三级匹配与组合边界回归**：不新增忽略行首缩进的第 4 级匹配；补齐「首行 UTF-8 BOM + `\uFEFF\nfoo` 行号对齐 + 混合 CRLF/LF + 多匹配行号提示 + `replace_all` + `endings_only` + 非首行 `\uFEFF` 不误加 BOM」的 Rust 单测与 MCP 客户端端到端测试。
- [x] **测试与本地质量门全绿**：`npm run build`、`npm run lint:rs`、`npm run test:rs` 与 `npm run test:vitest` 全绿。

## Comments

- **UTF-8 BOM 读写闭环（与 `read` 口径一致）**：
  - `crates/executor/src/main_tests.rs`: `edit_op_bom_loop_nul_guard_and_large_file_miss_hint`（覆盖首行 BOM 替换、混合 CRLF/LF、`endings_only`、零字节变动拦截、`\uFEFF\nfoo` 行号对齐及非首行 `\uFEFF` 不误加头 BOM）
  - `tests/edit.test.ts`: `edit 对带 UTF-8 BOM 文件支持首行替换/多匹配/replace_all/混合行尾并保留单个 BOM，非首行 BOM 不误加头 BOM`
- **NUL 字节二进制拦截**：
  - `crates/executor/src/main_tests.rs`: `edit_op_bom_loop_nul_guard_and_large_file_miss_hint`
  - `tests/edit.test.ts`: `edit 拦截含 NUL 字节的二进制文件，且超过 1 MiB 大文件未命中时跳过近似行扫描并提示用 grep`
- **1 MiB 大文件 `miss_hint` 保护**：
  - `crates/executor/src/main_tests.rs`: `edit_op_bom_loop_nul_guard_and_large_file_miss_hint`
  - `tests/edit.test.ts`: `edit 拦截含 NUL 字节的二进制文件，且超过 1 MiB 大文件未命中时跳过近似行扫描并提示用 grep`
- **保留既有三级匹配与组合边界回归**：
  - `crates/executor/src/edit_match.rs`: 既有 `match_view_line_tier_requires_exact_indentation_like_opencode` 持续通过；组合边界回归见上述 Rust 与 MCP 测试。
- **本地质量门**：`npm run build`、`npm run lint:rs`、`npm run test:rs`（139 + 6 + 1 + 3 全绿）与 `npm run test:vitest`（19 文件 233 用例全绿）均通过。
