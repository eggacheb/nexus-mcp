# 工具体验升级 v3 热切换后实机联调验证报告

- **验证时间**：2026-11-30
- **验证对象**：已通过 `node scripts/deploy-local.mjs`（`mode: in-place`）热切换部署到 `C:\Users\Administrator\AppData\Local\Programs\nexus-mcp` 的在线 Nexus MCP 实例
- **对应提交**：`2c1811c`（`feat(tools): implement tool-ergonomics-v3 across all 6 tickets`）
- **验证方式**：直接通过实时 MCP 工具调用（`read` / `write` / `edit` / `glob` / `grep` / `bash` / `job_start` / `job_output` / `job_kill`）与工具声明检查，覆盖全部 6 张任务票可测项；临时测试夹具已于验证后清理（`nexus-mcp/.scratch/tmp-v3-verify` 已删除）。

---

## 总览结论

| 票号 | 模块主题 | 实测项数 | 结果 | 说明 |
| --- | --- | :---: | :---: | --- |
| Ticket 01 | 工具描述、Schema 与环境动态提示 | 3 | 全部通过 | 9 个工具描述与参数 Schema 均已生效；`initialize.instructions` 由客户端握手层消费，已在单测/smoke 覆盖，在线会话侧不可直接回读 |
| Ticket 02 | 相对路径错误、缺失父目录、`Did you mean` 与 `"null"` 清洗 | 5 | 全部通过 | `read` / `glob` / `bash` 实机均返回相对路径与精准纠错提示，无绝对沙箱前缀泄露 |
| Ticket 03 | `read` 目录/文件元信息、二进制提示与同目录唯一形态静默恢复 | 4 | 全部通过 | `UTF-8 BOM` / `CRLF`、目录隐藏条目标注、NUL 二进制字节数与 `bash` 引导、弯引号+NBSP 唯一静默恢复全部实测通过 |
| Ticket 04 | `write` 行数统计、`edit` 多匹配预览、成功上下文与行尾空白容忍 | 4 | 全部通过 | 新建行数统计、多匹配行号预览、成功返回改动行号与前后 2 行上下文、`trailing_whitespace` 降级标注全部实测通过 |
| Ticket 05 | `glob` / `grep` 三种输出模式、`limit`、汇总尾注与 0 匹配引导 | 6 | 全部通过 | `limit` 截断、顶层通配符提示、`files_with_matches` / `count` / `content` 三模式、正则元字符 `literal: true` 引导均生效 |
| Ticket 06 | `bash` 非交互环境、大输出落盘、超时转后台与 `job_output` / `job_kill` | 9 | 全部通过 | `GIT_TERMINAL_PROMPT=0`、`CI` 不注入、空输出提示、大输出头尾预览+只读归档、超时转后台无缝续读、概览排序与脱敏（含 URL authority 边界）、空轮询提示、读至末尾区分、`job_kill` 即时回执均实测通过 |

**合计**：31 项实机检查全部通过，未发现热切换残留或行为偏差。

---

## 分票实机验证记录

### Ticket 01：工具描述、参数 Schema 与动态环境后缀

1. **动态环境后缀生效**：实机拉取的 9 个工具声明中，`read`、`bash`、`job_start` 均附带动态后缀 `（沙箱根：D:\code\Nexus｜系统：Windows｜Shell：git-bash）`。
2. **描述文案收敛与无裸 `.`**：全部 9 个工具描述均无「工作目录」旧措辞，且不包含易触发客户端误解析的裸 ASCII `.`（列沙箱根写作 `传当前目录` / 参数说明写 `传 "."`）。
3. **新增与更新的 Schema 字段全部上线**：
   - `glob` 暴露 `limit`（1–1000，默认 100）与 `hidden`（默认 `true`）；
   - `grep` 暴露 `output_mode`（`content` / `files_with_matches` / `count`）、`limit`（1–1000，默认 100）、`hidden`（默认 `true`），且 `context` 上限校验生效（实测传 `context: 12` 返回 `Number must be less than or equal to 10 at context`）；
   - `job_output` 的 `job_id` 已变为可选，省略时返回任务概览；传入 `job_id` 且省略 `wait_ms` 时默认等待 `5000ms`。
4. **不可在会话内直测项说明**：MCP `initialize` 响应中的 `instructions`（由 `buildServerInstructions` 生成）仅在客户端建连握手时消费，工具调用面无直接回读接口；该项已由 `npm run check`（Vitest + smoke）验证通过。

---

### Ticket 02：相对路径错误、`Did you mean`、缺失父目录与 `"null"` 清洗

| 检查项 | 实机调用 | 实测输出（关键摘录） | 结论 |
| --- | --- | --- | :---: |
| `read` 拼写错误返回相对路径 + `Did you mean` | `read(path="nexus-mcp/packge.json")` | `文件或目录不存在: nexus-mcp/packge.json`<br>`Did you mean:`<br>`- nexus-mcp/package.json` | 通过 |
| `glob` 清洗 `"null"` 目录参数 | `glob(pattern="*.json", path="null", limit=3)` | 正常回退到沙箱根，返回 3 条路径 + `共 1639 个匹配，按修改时间从新到旧显示前 3 个...` | 通过 |
| `glob` 多级缺失父目录诊断 | `glob(path="nexus-mcp/src/nonexistent_dir/sub", pattern="*.ts")` | `搜索起点不存在或不是目录: nexus-mcp/src/nonexistent_dir/sub`<br>`首个缺失目录：nexus-mcp/src/nonexistent_dir；最近存在父目录：nexus-mcp/src` | 通过 |
| `bash` 缺失 `cwd` 相对路径报错 | `bash(command="echo hi", cwd="nexus-mcp/src/no_such_dir")` | `执行目录不存在或不是目录: nexus-mcp/src/no_such_dir` | 通过 |
| `bash` 拼写错误 `cwd` 返回 `Did you mean` | `bash(command="echo hi", cwd="nexus-mcp/srcc")` | `执行目录不存在或不是目录: nexus-mcp/srcc`<br>`Did you mean:`<br>`- nexus-mcp/src/` | 通过 |

---

### Ticket 03：`read` 元信息、二进制提示与同目录唯一形态静默恢复

| 检查项 | 实机调用 | 实测输出（关键摘录） | 结论 |
| --- | --- | --- | :---: |
| 目录模式头信息 | `read(path="nexus-mcp", limit=5)` | `[目录 nexus-mcp \| 第 1-5 项，共 36 项（包含隐藏与 gitignore 条目）；用 offset=6 继续]` | 通过 |
| `UTF-8 BOM` + `CRLF` 文件头标注 | `read(path="nexus-mcp/.scratch/tmp-v3-verify/My_Demo-File.txt")` | `[文件 nexus-mcp/.scratch/tmp-v3-verify/My_Demo-File.txt \| 第 1-2 行，共 2 行；UTF-8 BOM；CRLF]` | 通过 |
| 二进制文件字节数与 `bash` 引导 | `read(path="nexus-mcp/.scratch/tmp-v3-verify/sample.bin")` | `文件包含 NUL 字节，疑似二进制文件（10 字节），read 只支持 UTF-8 文本: nexus-mcp/.scratch/tmp-v3-verify/sample.bin；如需查看文件类型或元信息，请用 bash（如 file / ls -lh）排查` | 通过 |
| 同目录唯一形态静默恢复（弯单引号 `\u2019` + NBSP `\u00A0`） | `read(path="nexus-mcp/.scratch/tmp-v3-verify/user’s\u00A0note.txt")` | `[文件 nexus-mcp/.scratch/tmp-v3-verify/user's note.txt \| 第 1-1 行，共 1 行；已按相似文件名自动匹配]` | 通过 |

*补充观察*：当差异超出归一化白名单（例如 `_` 与空格、或 `-` 与 en-dash `\u2013`）时，`read` 不会误做静默恢复，而是安全回退到 `Did you mean:` 候选项，符合 `sandbox.rs`（`canonical_filename` 仅归一化 NFC、`\u00A0`/`\u202F`、`\u2018`/`\u2019`）的设计边界。

---

### Ticket 04：`write` 行数统计与 `edit` 反馈体验

| 检查项 | 实机调用 | 实测输出（关键摘录） | 结论 |
| --- | --- | --- | :---: |
| `write` 新建返回字节数 + 行数 | `write(path=".../edit-test.txt", content="line1\nfoo\nline3\nfoo\nline5\n")` | `已新建 nexus-mcp/.scratch/tmp-v3-verify/edit-test.txt（26 字节，共 5 行）` | 通过 |
| `edit` 多匹配行号预览 | `edit(path=".../edit-test.txt", old_string="foo", new_string="bar")` | `old_string 匹配到 2 处（第 2、4 行），要求唯一...`<br>`前 2 处匹配行预览：`<br>`  2: foo`<br>`  4: foo` | 通过 |
| `edit` 唯一替换返回改动行号 + 前后 2 行上下文 | `edit(path=".../edit-test.txt", old_string="line3", new_string="line3-edited")` | `已编辑 nexus-mcp/.scratch/tmp-v3-verify/edit-test.txt（第 3 行，共 5 行）`<br>附带第 1–5 行带行号片段 | 通过 |
| `edit` 行尾空白容忍降级标注 | `edit(path=".../edit-test.txt", old_string="line5   ", new_string="line5-edited")` | `已编辑 nexus-mcp/.scratch/tmp-v3-verify/edit-test.txt（第 5 行，共 5 行，经行尾空白容忍匹配）`<br>附带第 3–5 行上下文 | 通过 |

---

### Ticket 05：`glob` 与 `grep` 输出模式、`limit` 与 0 匹配引导

| 检查项 | 实机调用 | 实测输出（关键摘录） | 结论 |
| --- | --- | --- | :---: |
| `glob` `limit` 截断与倒序说明 | `glob(pattern="*.ts", path="nexus-mcp/src", limit=2)` | 返回 2 条路径 + `共 26 个匹配，按修改时间从新到旧显示前 2 个...` | 通过 |
| `glob` 0 匹配顶层模式引导 | `glob(pattern="package.json", path="nexus-mcp/src")` | `没有匹配「package.json」的文件（已遵守 .gitignore；该模式仅匹配搜索起点顶层，递归匹配请用 **/package.json）。` | 通过 |
| `grep` `files_with_matches` 模式 | `grep(pattern="registerTool", path="nexus-mcp/src", output_mode="files_with_matches", limit=5)` | `nexus-mcp/src/server.ts`<br>`nexus-mcp/src/tools.ts`<br>`共 2 个匹配文件。` | 通过 |
| `grep` `count` 模式 | `grep(pattern="registerTool", path="nexus-mcp/src", output_mode="count", limit=5)` | `nexus-mcp/src/server.ts: 2`<br>`nexus-mcp/src/tools.ts: 11`<br>`共 13 处匹配，分布于 2 个文件。` | 通过 |
| `grep` `content` 模式汇总尾注 | `grep(pattern="buildServerInstructions", path="nexus-mcp/src", output_mode="content")` | 2 处匹配 + `共 2 处匹配，分布于 1 个文件。` | 通过 |
| `grep` 0 匹配正则元字符提示 | `grep(pattern="foo(bar)baz_never_exists", path="nexus-mcp/src")` | `...pattern 含正则元字符，若想按原文搜索请传 literal: true）。` | 通过 |

---

### Ticket 06：`bash` 稳定性与 `job_output` / `job_kill` 后台任务闭环

| 检查项 | 实机调用 | 实测输出（关键摘录） | 结论 |
| --- | --- | --- | :---: |
| 非交互环境变量注入（且不设 `CI`） | `bash` 打印 `GIT_TERMINAL_PROMPT` 与 `CI` | `GIT_TERMINAL_PROMPT=0\|CI=UNSET` | 通过 |
| 空输出明确标注 | `bash(command="true")` | `status: exited` / `exit_code: 0` / `（无输出）` | 通过 |
| 大输出自动头尾预览 + 落盘只读归档 + 分段续读 | `bash(command="seq 1 20000")` → `job_output(job_id="job-1", offset=0)` | 返回 `job_id: job-1`、`... 已省略 43358 字节 ...`；续读返回 `[已读 65536 / 108894 字节，剩余约 43358 字节；下次调用用 offset=65536 继续读取]` | 通过 |
| `bash` 超时自动转后台 + 无重复续读 | `bash(command="echo before-promote; sleep 2; echo after-promote", timeout_ms=1000)` → `job_output(job_id="job-2", offset=15)` | 首次返回 `status: running`、`promoted_to_job: true`、`job_id: job-2`、`before-promote`；续读从 `offset=15` 仅返回 `after-promote`，`status: exited`、`total_bytes: 29`，零重复 | 通过 |
| 已退出任务读至末尾区分提示 | `job_output(job_id="job-2", offset=29)` | `status: exited` / `total_bytes: 29` / `（已读至输出末尾）`（与空输出的 `（无输出）` 明确区分） | 通过 |
| 运行中任务 `wait_ms=0` 空轮询提示与进度尾注 | `job_output(job_id="job-4", offset=26, wait_ms=0)` | `（暂无新输出；可传 wait_ms 或 wait_for_exit: true 等待任务进展，避免高频空轮询）`<br>`[已读 26 / 26 字节，剩余约 0 字节；下次调用用 offset=26 继续读取]` | 通过 |
| `job_output()` 概览排序（运行中优先） | `job_output()`（无参数） | `后台任务概览（运行中 1 个，共 4 条）：` 首条为 `job-4 \| running`，随后按时间倒序列出 `job-3` / `job-2` / `job-1` | 通过 |
| 概览命令预览敏感信息脱敏 + URL authority 边界 | `job-3`（含 `TOKEN=...`、`https://alice:pw@example.com/api`）与 `job-4`（含 `https://example.com/u/a@b`） | `job-3` 脱敏为 `TOKEN=[REDACTED] echo https://[REDACTED]@example.com/api; ...`；`job-4` 完整保留 `https://example.com/u/a@b`（无误脱敏） | 通过 |
| `job_kill` 即时回执与退出确认 | `job_start("sleep 120")` → `job_kill("job-6")` → `job_output("job-6", wait_for_exit=true)` | `job_kill` 返回 `killed: true` / `terminated_reason: killed`；`job_output` 确认 `status: exited` / `terminated_reason: killed` / `（无输出）` | 通过 |
