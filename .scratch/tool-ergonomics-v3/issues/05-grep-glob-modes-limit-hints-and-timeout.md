# 05: `grep`/`glob` 轻量模式、`limit` 透出与 30s 独立超时

**What to build:** 为 `glob` 与 `grep` 透出 `limit`（1..1000）参数与 30 秒独立搜索超时保护，为 `grep` 补齐 `output_mode`（`content` | `files_with_matches` | `count`）、`hidden` 开关、非截断汇总计数与中文多匹配标注，以及两者的 0 匹配针对性自纠错提示。

**Blocked by:** 01: 协议层 `instructions`、9 工具注解与描述防截断, 02: 报错相对路径统一、全工具路径建议与 4 KB 截断保护

**Status:** done

- [x] `glob` 与 `grep` 的协议层 schema 均新增可选 `limit: integer`（`1..1000`，省略默认 `100`），直连**执行层** `max_results` 生效，同步更新工具/参数描述且不破坏票 01 的无裸 ASCII `.` 护栏
- [x] `grep` 新增可选 `output_mode: "content" | "files_with_matches" | "count"`（省略默认 `"content"`）：`files_with_matches` 每行输出匹配文件相对路径（`limit` 限制返回文件数，超限时给一致截断提示）；`count` 每行输出 `<path>: <count>`（`limit` 限制返回文件数，超限时给一致截断提示）并附总匹配数与文件数；`content` 非截断时在尾部补充 `共 X 处匹配，分布于 Y 个文件` 汇总，并把超长行多匹配英文标注（`(100+ matches, showing the first)`）统一为中文
- [x] `grep` 新增可选 `hidden: boolean`（省略默认 `true`，`.git` 始终排除；传 `false` 排除隐藏文件与隐藏目录），与 `glob` 语义一致
- [x] `grep` 0 匹配且未传 `literal: true`、同时 `pattern` 含正则元字符时，提示可尝试 `literal: true`；`glob` 0 匹配且 `pattern` 不含 `/` 与 `**` 时，提示递归匹配请用 `**/<pattern>`
- [x] `grep` 与 `glob` 在**执行层**内置 `30_000` ms 独立搜索超时（支持测试注入短超时；`grep` 必须在 `resolve_rg()` 返回后再启动 30s 计时，不把首次下载 `rg` 计入超时，协议层 `GREP_TIMEOUT_MS` 保持宽裕）；超时后立即终止 `rg` 子进程或通知 `WalkBuilder` 退出，返回明确超时错误并引导缩小 `path` / `glob` / `pattern`，绝不误报为 0 匹配或普通截断
- [x] Rust 短超时单元测试与 `tests/glob-grep.test.ts`（含同步更新多匹配中文标注断言）端到端用例全绿

## Comments

- **验收清单与测试映射**：
  1. `glob` / `grep` `limit`（1..1000，默认 100）与描述无裸 ASCII `.` 护栏：`tests/glob-grep.test.ts`（「glob/grep 支持 limit...」）、`tests/mcp.test.ts`。
  2. `grep` `output_mode`（`content` 汇总计数 + 中文多匹配标注、`files_with_matches`、`count` 均受 `limit` 限制）：`tests/glob-grep.test.ts`（「grep 超长行居中窗口...」「glob/grep 支持 limit...」）。
  3. `grep` `hidden: false` 排除隐藏文件与隐藏目录（`.git` 始终排除）：`tests/glob-grep.test.ts`（覆盖 `.env.sample` 与 `.secret-dir/inside.txt`）。
  4. `grep` 正则元字符 0 匹配提示 `literal: true`、`glob` 顶层模式 0 匹配提示 `**/<pattern>`：`tests/glob-grep.test.ts`。
  5. `glob` / `grep` 30s 独立搜索超时（`grep` 在 `resolve_rg()` 返回后计时）：`glob_search::tests::glob_timeout_returns_explicit_error_not_empty_result`、`grep_search::tests::grep_timeout_returns_explicit_error_not_empty_result`。
- **双轴审查结论**：Standards 轴指出 `glob` 0 匹配提示排除反斜杠 `\` 与 `parse_match_row` 复用 `extract_display_path`；Spec 轴指出 `content` 文件数改用 `Set` 去重及补充隐藏目录测试断言。已全部微调修复并复测全绿（微调，跳过聚焦复核）。

**References (只读参考，严禁修改 `cankaoproject/`):**
- `nexus-mcp/docs/research/mcp-agent-info-ergonomics.md`（§二 P1-3、§五 #3）
- `cankaoproject/opencode/packages/core/src/tool/search.ts`（`ToolSearch.bounded` 30s 独立搜索超时与截断分流）
- `cankaoproject/opencode/packages/core/src/tool/plugin/{grep,glob}.ts` 与 `cankaoproject/opencode/packages/core/src/ripgrep.ts`（`limit`、`hidden`、长行居中窗口与多匹配标注）
