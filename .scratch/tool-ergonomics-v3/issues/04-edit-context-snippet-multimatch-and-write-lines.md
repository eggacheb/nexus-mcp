# 04: `edit` 改动片段/多匹配预览与 `write` 行数回报

**What to build:** 提升 `edit` 与 `write` 的操作回执信息密度：单处 `edit` 成功基于替换后的 `body` 计算新行号区间并附带前后各 2 行紧凑片段、新总行数与降级匹配说明；多匹配失败对前 5 处附单行预览；`write` 补充行数回报，减少模型验证性的二次 `read`。

**Blocked by:** 02: 报错相对路径统一、全工具路径建议与 4 KB 截断保护

**Status:** ready-for-agent

- [ ] 单处 `edit` 替换成功时，基于**替换后的 `body`** 重新计算 `start_line`/`end_line`（确保增删行后首行区间与新片段行号严格一致），首行回报 `已编辑 <path>（第 X-Y 行，共 <total_lines> 行）`，并在下方附带改动区间及前后各 `2` 行的带新行号紧凑片段（沿用 `read` 同款行号风格，单行超过 `200` 字符时按 UTF-8 边界截断防刷屏）
- [ ] 若 `edit` 命中 Tier 2（Unicode 归一化）或 Tier 3（行尾空白容忍）降级匹配，在首行括号内简短注明实际匹配层级；Tier 1 精确匹配不加额外噪声
- [ ] `replace_all: true` 多处替换成功时，仅回报替换次数、首处行号与新 `total_lines`（及降级匹配说明，如有），不展开全部替换片段防刷屏
- [ ] `edit` 多匹配失败（`replacements > 1` 且未设 `replace_all`）时，在保留匹配总数与前 10 处行号的同时，对前 5 处各附带该行的精简单行预览（单行截断至 `120` 字符）
- [ ] `write` 成功回执在 `已新建` / `已覆盖` 与 `bytes_written` 旁补充写入行数（如 `共 N 行`，空文件为 `0 行`）
- [ ] `tests/edit.test.ts`、`tests/read-write.test.ts` 及 Rust 单元测试覆盖全部新增与变更断言并全绿

**References (只读参考，严禁修改 `cankaoproject/`):**
- `nexus-mcp/docs/research/mcp-agent-info-ergonomics.md`（§二 P1-2、§四 4.2）
- `cankaoproject/opencode/packages/core/src/tool/plugin/edit.ts`（三级匹配层级与回执参考）
- `cankaoproject/opencode/packages/core/src/tool/plugin/write.ts`（新建/覆写回执参考）
