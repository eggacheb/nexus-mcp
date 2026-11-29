# 04: `edit` UTF-8 BOM 闭环、NUL 二进制拦截与 1 MiB 大文件 `miss_hint` 保护

**What to build:** 补齐 `edit` 在**执行层**的真正缺口：读入先检 NUL 拦截二进制并剥离文件头单个 UTF-8 BOM 参与三级匹配（含 `endings_only`、行号计算与 `miss_hint`），写回时按 `orig_had_bom || replaced.starts_with('\u{FEFF}')` 保留至多一个前导 UTF-8 BOM 并以最终落盘字节判定无改动；对原始字节超过 1 MiB 的大文件在未命中时跳过 `miss_hint` 全文扫描并引导使用 `grep`；补齐大文件、多匹配、混合 CRLF+LF 与首行 BOM 的组合回归测试。

**Blocked by:** 01 (`read` 文件容错与元数据置顶)

**Status:** ready-for-agent

- [ ] **UTF-8 BOM 读写闭环（与 `read` 口径一致）**：`edit` 读入带前导 `EF BB BF` 的 UTF-8 文件时，与 `read` 一致剥离文件头单个前导 `\uFEFF` 再执行匹配、行号定位、`endings_only` 与 `miss_hint`（使 `read` 读出的首行原文可直接用于 `edit`）；完成替换后以 `want_bom = orig_had_bom || replaced.starts_with('\u{FEFF}')` 规范为至多一个前导 UTF-8 BOM 构造最终落盘字节（非首行含 `\uFEFF` 不误给文件头加 BOM），并以最终落盘字节与原始文件字节比对判定无改动（避免零字节变动误报成功）。
- [ ] **NUL 字节二进制拦截**：目标文件含 `0x00` 字节时直接拒绝编辑并返回明确错误，不修改原文件。
- [ ] **1 MiB 大文件 `miss_hint` 保护**：按原始文件字节数判定（`bytes.len() > 1_048_576`），超限且 `old_string` 未命中时跳过 `miss_hint` 全文归一化与投票扫描，改为提示文件较大请先用 `grep` 定位后重试；1 MiB 及以下文件保持原有 `miss_hint`（已应用检测 + 12 行投票定位）行为不变。
- [ ] **保留既有三级匹配与组合边界回归**：不新增忽略行首缩进的第 4 级匹配；补齐「首行 UTF-8 BOM + `\uFEFF\nfoo` 行号对齐 + 混合 CRLF/LF + 多匹配行号提示 + `replace_all` + `endings_only` + 非首行 `\uFEFF` 不误加 BOM」的 Rust 单测与 MCP 客户端端到端测试。
- [ ] **测试与本地质量门全绿**：`npm run build`、`npm run lint:rs`、`npm run test:rs` 与 `npm run test:vitest` 全绿。
