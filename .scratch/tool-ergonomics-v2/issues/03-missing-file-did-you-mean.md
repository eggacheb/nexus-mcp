# 03: `read` 与 `edit` 缺失文件 `Did you mean` 相似路径建议

**What to build:** 在**执行层**新增只读相似路径建议模块，当 `read` 或 `edit` 的目标路径在**沙箱根**内不存在时（不做静默改读），定位直接父目录或首个缺失父目录（上溯硬停在**沙箱根**并对命中的最近存在祖先目录先做 `canonicalize` 验根防止越界目录符号链接泄露），按四级相似度排序给出最多 3 条 `Did you mean` 建议并附在错误信息中。

**Blocked by:** 02 (`read` 传入目录自动分页列直属子项)

**Status:** done

- [x] **四级 `similar` 排序算法与候选格式**：统一转小写并提取去扩展名 `stem`（无 stem 如 `.gitignore` 退回原名），容错上限 `typos = len < 3 ? 0 : len < 5 ? 1 : 2`；按「① 大小写不敏感相等 → ② 同 stem 不同扩展名 → ③ 较短长度 ≥ 3 的子串包含 → ④ stem 的 Levenshtein 编辑距离 `<= typos`（且长度差 `<= typos`）」排序，同级按完整小写名编辑距离与字典序决胜，最多返回 3 条；候选以相对**沙箱根**正斜杠路径展示（目录候选末尾带 `/`）。
- [x] **首个缺失父目录上溯与双重沙箱硬边界**：仅在词法校验确认目标位于**沙箱根**内后触发；直接父目录存在时在其中匹配文件名，否则逐级上溯直至最近存在的祖先节点并提示首个缺失目录，**上溯严格硬停在沙箱根**；**在 `read_dir` 之前必须先对该最近存在祖先节点做 `canonicalize` 并验根**（对齐 `resolve_write_target` 逻辑）——若真实路径落在**沙箱根**外（例如经由指向根外的目录符号链接访问不存在文件），直接返回路径越界错误，绝不枚举；同时过滤目录内指向沙箱外或悬空的符号链接。
- [x] **退化边界与双工具统一接入**：`read` 与 `edit` 在目标文件不存在时均保持返回错误（不做静默改读）并附带 `Did you mean` 建议；对空串、沙箱根自身、路径中段祖先为普通文件（如 `existing.txt/child.ts`）或目标是悬空符号链接等退化场景，安全跳过建议返回原错不崩溃。
- [x] **测试与本地质量门全绿**：Rust 单元测试覆盖四级打分、编辑距离边界、**沙箱根**硬停与越界目录符号链接验根拦截；MCP 客户端端到端测试覆盖 `read` / `edit` 拼错文件名、拼错子目录名与越界 symlink 不泄露，`npm run build`、`npm run lint:rs`、`npm run test:rs` 与 `npm run test:vitest` 全绿。

## Comments

- **四级 `similar` 排序算法与候选格式**：
  - `crates/executor/src/suggest.rs`: `suggest::tests::four_tiers_and_cap_of_three_work_in_priority_order`、`suggest::tests::typo_limit_thresholds_and_dotfile_stem_fallback`
- **首个缺失父目录上溯与双重沙箱硬边界**：
  - `crates/executor/src/main_tests.rs`: `read_and_edit_missing_path_returns_did_you_mean_and_blocks_escape_symlink`（覆盖首个缺失父目录提示 `src/` 与越界目录链接返回越界且不泄露沙箱外文件）
- **退化边界与双工具统一接入**：
  - `crates/executor/src/main_tests.rs`: `read_and_edit_missing_path_returns_did_you_mean_and_blocks_escape_symlink`（覆盖 `read`/`edit` 缺失文件建议、普通文件祖先跳过建议不崩溃）
  - `tests/read-write.test.ts`: `read 目标不存在时给出最多 3 条 Did you mean 建议，不静默改读且不经由越界链接泄露`
  - `tests/edit.test.ts`: `edit 目标文件不存在时返回错误并附带 Did you mean 相似路径建议`
- **本地质量门**：`npm run build`、`npm run lint:rs`、`npm run test:rs`（138 + 6 + 1 + 3 全绿）与 `npm run test:vitest`（19 文件 231 用例全绿）均通过。
