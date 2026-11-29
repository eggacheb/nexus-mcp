# 05: `glob` `hidden` 开关与全部 9 工具严格入参校验回显未知键名

**What to build:** 为 `glob` 新增可选 `hidden` 开关（默认 `true` 保持向后兼容，传 `false` 跳过隐藏文件与目录，`.git` 始终排除）；在**协议层**将全部 9 个工具的 `inputSchema` 统一封装为严格对象模式（`z.object(...).strict()`），使 `tools/list` 导出 `additionalProperties: false` 且入参含拼错键名时直接回显未知键名（不回显字段值）。

**Blocked by:** 02 (`read` 传入目录自动分页列直属子项，避免与 02 并发改动 `src/tools.ts` 的 `read` schema 与描述)

**Status:** done

- [x] **`glob` 新增 `hidden` 参数**：**协议层** `glob` schema 新增可选 `hidden: boolean`（默认 `true`）并同步更新工具描述（**面板** `TOOL_SUMMARY` 保持 `"按通配符找文件"` 不变）；**执行层** `WalkBuilder` 按 `hidden` 参数控制隐藏文件/目录遍历，`.git` 目录与越界/悬空符号链接在 `hidden: true/false` 下均始终被排除。
- [x] **全部 9 个工具启用严格入参校验**：在**协议层**通过统一辅助函数将 `read` / `write` / `edit` / `bash` / `glob` / `grep` / `job_start` / `job_output` / `job_kill` 的 `inputSchema` 封装为 `z.object(...).strict()`（与 `read.offset` 的 `.refine()` 兼容），`tools/list` 导出的每个工具 JSON Schema 均包含 `additionalProperties: false`。
- [x] **未知键名回显与脱敏验证**：调用工具传入未声明键名（如 `read` 传 `file_path`、`edit` 传 `oldString` 或同时缺少必填键）时，SDK 返回 `result.isError === true` 的文本错误（不 reject），明确列出未知键名且不泄露传入的字段值；合法参数调用全部保持原有行为不变。
- [x] **测试与本地质量门全绿**：MCP 客户端端到端测试覆盖 `glob` 默认与 `hidden: false`、`.git` 排除、全部 9 工具 `additionalProperties: false` 与未知键名回显，`npm run build`、`npm run lint:rs`、`npm run test:rs`、`npm run test:vitest` 与 `npm run smoke` 全绿。

## Comments

- **`glob` 新增 `hidden` 参数**：
  - `crates/executor/src/main_tests.rs`: `glob_op_hidden_flag_toggles_dotfiles_and_always_excludes_git`
  - `tests/glob-grep.test.ts`: `glob 默认包含隐藏文件，传 hidden: false 跳过隐藏文件与隐藏目录，且始终排除 .git`
  - `tests/panel.test.ts`: `TOOL_SUMMARY` 对齐校验通过（`glob` 摘要保持 `"按通配符找文件"`）
- **全部 9 个工具启用严格入参校验 & 未知键名回显与脱敏验证**：
  - `tests/glob-grep.test.ts`: `全部 9 个工具 schema 导出 additionalProperties: false，传入未知键时回显键名且不回显字段值`
- **本地质量门**：`npm run check`（`build` + `lint:rs` + `test:vitest` 19 文件 235 用例 + `test:rs` 140 + 6 + 1 + 3 用例 + `smoke`）全绿。
