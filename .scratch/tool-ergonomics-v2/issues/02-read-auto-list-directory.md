# 02: `read` 传入目录自动分页列直属子项

**What to build:** 让 `read` 在传入目录路径时不再直接报错，而是由**协议层**按需透传 `limit`（未传时不预填 2000），在**执行层**经**沙箱根**双道验根后自动分页列出该目录的直属子项（非递归、不套 `.gitignore`、目录带 `/` 排在前面 + 字母序、过滤越界/悬空符号链接），并在**协议层**输出置顶目录元数据头；同步更新 `read` 工具描述、字段描述、**面板**摘要与既有目录报错测试。

**Blocked by:** 01 (`read` 文件容错与元数据置顶)

**Status:** done

- [x] **协议层 `limit` 透传与路径契约**：`src/tools.ts` 调用 `read` 执行器请求时仅在调用方显式传入 `limit` 时透传（未传省略，由**执行层**按文件 2000 / 目录 200 分别应用默认值）；`path` 仍为必填，传空串或纯空白继续报 `path 不能为空`，传 `"."` 列出**沙箱根**；同步更新 `read` 工具描述、`path`/`offset`/`limit` 参数描述、`sandboxPath.ts` 相关注释与**面板** `TOOL_SUMMARY`。
- [x] **目录自动识别与沙箱验根**：`read` 传入目录路径（含相对路径、`.` 及指向沙箱内目录的符号链接）经词法与真实路径双道验根后进入目录枚举；指向**沙箱根**外的目录或越界符号链接仍被直接拒绝。
- [x] **直属子项过滤与排序**：仅列直属子项（非递归），不套用 `.gitignore`（点文件、`.scratch/` 等可见），过滤指向**沙箱根**外或悬空的符号链接以及非文件/目录/链接的特殊条目；目录名末尾追加 `/`；按「目录优先 + 大小写不敏感字母序（同序按原名稳定决胜）」排序。
- [x] **分页、字节上限与边界处理**：复用 `offset`（默认 `1`）与 `limit`（目录未传默认 `200`，上限 `2000`），同时受 `maxOutputBytes` 字节上限在整项边界截停并给 `offset=<next>` 引导；传入负 `offset` 直接报错提示负偏移仅适用于文件；空目录或 `offset` 超出总项数返回 `0` 项且不报错、不回退，头部格式清晰（不拼出 `第 0-0 项`）。
- [x] **元数据置顶与既有测试同步**：**协议层**输出头部置顶 `[目录 <path> | 第 <start>-<end> 项，共 <total> 项]`（0 项时用 `[目录 <path> | 共 <total> 项...]`，有下一页附 `用 offset=<next> 继续`）；同步更新 `crates/executor/src/main_tests.rs` 中原断言 `read` 传目录报错的用例（`read_op_missing_file_and_directory_are_clean_errors`）。
- [x] **测试与本地质量门全绿**：MCP 客户端端到端测试与 Rust 单测覆盖目录排序、默认 200 项分页、点文件可见、越界/悬空 symlink 过滤、负 `offset` 报错、`"."` 与 `""` 边界，`npm run build`、`npm run lint:rs`、`npm run test:rs` 与 `npm run test:vitest` 全绿。

## Comments

- **协议层 `limit` 透传与路径契约**：
  - `tests/read-write.test.ts`: `read 传入目录路径时自动按「目录优先带 / + 字母序」分页列直属子项，支持 '.' 且空串仍报错`
  - `tests/panel.test.ts`: 面板 `TOOL_SUMMARY` 与 MCP 工具列表对齐检查全绿
- **目录自动识别与沙箱验根**：
  - `crates/executor/src/main_tests.rs`: `read_op_missing_file_is_clean_error_and_directory_lists_entries`、`read_op_directory_sorts_paginates_filters_escapes_and_rejects_negative_offset`
  - `tests/read-write.test.ts`: `read 传入目录路径时自动按「目录优先带 / + 字母序」分页列直属子项，支持 '.' 且空串仍报错`、`越界路径一律拒绝，错误信息说明被拒绝的路径`
- **直属子项过滤与排序**：
  - `crates/executor/src/main_tests.rs`: `read_op_directory_sorts_paginates_filters_escapes_and_rejects_negative_offset`
  - `tests/read-write.test.ts`: `read 传入目录路径时自动按「目录优先带 / + 字母序」分页列直属子项，支持 '.' 且空串仍报错`
- **分页、字节上限与边界处理**：
  - `crates/executor/src/main_tests.rs`: `read_op_directory_sorts_paginates_filters_escapes_and_rejects_negative_offset`（覆盖默认 200 项分页、字节上限整项截停、负 `offset` 报错、越界返回 0 项）
  - `tests/read-write.test.ts`: `read 传入目录路径时自动按「目录优先带 / + 字母序」分页列直属子项，支持 '.' 且空串仍报错`（覆盖默认 200 项分页 + `offset=201` 续读、空目录与超尾不拼 `0-0`、负 `offset` 报错）
- **元数据置顶与既有测试同步**：
  - `crates/executor/src/main_tests.rs`: `read_op_missing_file_is_clean_error_and_directory_lists_entries`
  - `tests/read-write.test.ts`: `read 传入目录路径时自动按「目录优先带 / + 字母序」分页列直属子项，支持 '.' 且空串仍报错`
- **本地质量门**：`npm run build`、`npm run lint:rs`、`npm run test:rs`（135 + 6 + 1 + 3 全绿）与 `npm run test:vitest`（19 文件 229 用例全绿）均通过。
