# `opencode` 与 `codex` 全工具体验优化深度调研（含最新拉取增量）

> 调研日期：2026-11-29（已同步拉取最新提交：`cankaoproject/opencode` `edacc868 → 4679fea0`、`cankaoproject/codex` `ddfaef91 → 8b2a4a40`）。严格只读分析两个参考仓全部核心工具源码，对照 `nexus-mcp` 现有 9 个工具（`read` / `write` / `edit` / `bash` / `glob` / `grep` / `job_start` / `job_output` / `job_kill`），系统梳理所有值得吸收的体验优化点。

## 总览：两个参考仓的设计哲学与本次拉取核心新发现

- **`opencode`（完整工具面：`read` / `write` / `edit` / `patch` / `glob` / `grep` / `shell`）**：把「减少模型低级试错轮次」做到极致。**本次拉取（`edacc868 → 4679fea0`）最重要新发现**：
  1. **`grep` 三连升级（P0）**：超长行不再从行首截断，改为以首个匹配点 `submatches[0].start` 为中心的 **2,000 字符居中窗口**（`a386d7f6`）；同行多匹配追加 `(N matches, showing the first)`（`f3a34aab`）；输出增加 **50 KB 整条边界字节上限**（`d63a39e2`）。
  2. **`read` 重大纠偏（`816d7774`）**：**撤销了对普通行的 2,000 字符截断**（因为会破坏 `edit` 匹配），改为整行不超 50 KB 就不截断；仅当单行自身超过 50 KB 时才单独返回前 2,000 字符摘录 + `offset: N+1` 续读引导。
  3. **小元数据字段置顶（`5756d59a`、`9aaa3301`）**：把 `exitCode` / `killed` / `offset` / `next` / 纠偏提示放输出头部，防尾部截断吞掉关键状态。
  4. **其他高价值细节**：`shell` 显式暴露 `killed`/终止原因（`dcb24c74`）、落盘清理按需唤醒（`f6e7f87b`）、缺必填键时保留并回显未知键名（`2c97d2de`）、Windows 显式拦截 `C:sub` 盘符相对路径（`c4d994d7`）。
- **`codex`（极简工具面：`exec_command` / `write_stdin` / `apply_patch` / `view_image`）**：当前快照依然未重新引入 `read_file` / `grep_files` / `list_dir`（`codex-rs/core/src/tools/handlers/mod.rs:1-38`、`spec_plan.rs:1137-1415`）。**本次拉取（`ddfaef91 → 8b2a4a40`）最重要新发现**：
  1. **Windows `pwsh -Command` 原生退出码透传修复（P0，`653def34`）**：修复 PowerShell 把外部命令非零退出码（如 `2`）折叠为 `1` 的问题，`nexus-mcp/crates/executor/src/main.rs:191-199` 存在完全相同的 bug。
  2. **防御与底层模式**：`ErrorContextBudget` 多错误 UTF-8 安全预算截断（`357fe240`）、Windows `GetFinalPathNameByHandleW(..., VOLUME_NAME_NT)` 零权限目录身份比对（`8cae463a`）、MCP Streamable HTTP 服务端对 Reply POST 返回 `202/204` 与过期会话返回 `404` 核查（`6fd58416`、`358e3dd0`、`3d5a786a`）。

---

## 一、`bash` / `job_*`（命令与后台任务）

| 优化项 | 来源与精确位置 | 机制 | 对 `nexus-mcp` 的价值 |
| --- | --- | --- | --- |
| **1. 去掉 `MSYS_NO_PATHCONV=1`** | `opencode` 全仓不设；`nexus-mcp` `crates/executor/src/main.rs:188` | 保留 MSYS2 自动路径转换，根治 `D:` 盘下 `npm` 报 `D:\c\...\npm-cli.js` | **必做（P0）**：已现场实测 `env -u MSYS_NO_PATHCONV npm --version` 秒过 |
| **2. Windows `pwsh -Command` 透传原生退出码** ★新 | `codex` `653def34`（`codex-rs/hooks/src/engine/command_runner.rs:472-508`） | `pwsh -Command` 尾部追加 `if ($?) { exit 0 }; if ($LASTEXITCODE) { exit $LASTEXITCODE }; exit 1`（跳过含 `begin`/`process`/`end`/`clean`/`dynamicparam` 命名块的脚本） | **必做（P0）**：修复 `pwsh` 模式下 `rg`/`git`/`eslint` 非零退出码被折叠为 `1` |
| **3. 注入防交互假死环境变量** | `codex` `unified_exec/process_manager.rs:90-101` | 除现有 `NO_COLOR=1` + UTF-8 外，一并注入 **`PAGER=cat`、`GIT_PAGER=cat`、`GH_PAGER=cat`、`TERM=dumb`、`COLORTERM=""`** | **必做（P0，5 行代码）**：消灭 `git log`/`git diff`/`gh` 进入 `less` 卡死 |
| **4. 退出后 1 秒管道排空宽限** | `opencode` `cross-spawn-spawner.ts:438-465`（1s）；`codex` `process_manager.rs:1575, 1624-1643`（50ms） | 主进程退出后若孙进程继承 stdout/stderr 句柄不给 EOF，最多等 1s 即返回，不再死卡 `reader.join()` | **必做（P0）**：消灭 Windows MSBuild/守护进程卡死 |
| **5. `bash` 45s 默认超时自动转后台** | `opencode` `tool/plugin/shell.ts:472-530`；`codex` `unified_exec/process_manager.rs:620-672` | 超过默认 45s（抢在云端 MCP 60s 硬超时前）不杀进程，转入 `JobRegistry` 返回 `job_id` + 已采集输出；支持 `kill_on_timeout: true` | **必做（P0）**：彻底告别长构建/测试被云端 60s 断线白跑 |
| **6. 大输出沙箱外落盘 + `job_output` 回查 + 按需清理** ★更新 | `opencode` `tool-output.ts:40-196`（`f6e7f87b`）、`shell.ts:298, 826-884` | `bash` 截断与 `job_start` 输出统一落盘到 `logs/outputs/`（单条 10 MB 上限，启动清理超 24h / 50 份，空闲不空转定时器），返回头尾预览 + `job_id`，直接 `job_output` 分段翻看 | **必做（P0）**：不丢中间报错、不污染仓库 `git status`、不破沙箱红线 |
| **7. 工具描述动态感知当前 Shell** ★更新 | `opencode` `825986a3`（`shell/select.ts:56-59`、`tool/plugin/shell.ts:403-427`）；`codex` `shell_spec.rs:54-59` | 注册 `bash`/`job_start` 时动态注入当前生效的 `git-bash` 或 `pwsh` | **必做（P0）**：模型不再猜错 Windows shell 语法 |
| **8. 明确异常终止原因（`killed` / `reason`）** ★新 | `opencode` `dcb24c74`（`tool/plugin/shell.ts:101-104, 124`） | 无退出码时显式说明原因（`timeout` / `killed` / `executor_restarted`），不留裸 `exit_code: null` | **推荐（P1）**：模型不用瞎猜命令为何没退出码 |
| **9. 后台任务池保护最近活跃会话** | `codex` `process_manager.rs:1720-1791` | 达到上限淘汰时优先淘汰已退出最久未用任务，绝不淘汰运行中任务 | **可选（P2）** |

---

## 二、`grep`（内容搜索 — 本次拉取收获最大）

| 优化项 | 来源与精确位置 | 机制 | 对 `nexus-mcp` 的价值 |
| --- | --- | --- | --- |
| **1. 超长行居中窗口截断（2,000 字符）** ★新 | `opencode` `a386d7f6`（`packages/core/src/ripgrep.ts:48-71, 291-299`） | 超长行以 `submatches[0].start`（UTF-8 字节偏移）为中心截取前后各 ~1,000 字符，两端补 `...`（彻底替代行首截断） | **必做（P0）**：命中 minified JS / 单行 JSON 第 5 万字符处时模型也能一眼看到命中内容 |
| **2. 超长行多子匹配计数提示** ★新 | `opencode` `f3a34aab`（`ripgrep.ts:21-22`、`tool/plugin/grep.ts:43-48, 60`） | 超长行存在 ≥2 个子匹配时，在行号旁追加 `(N matches, showing the first)`（超 100 写 `100+`） | **必做（P0，10 行代码）**：避免模型误以为该行只有一处命中 |
| **3. 50 KB 整条边界字节上限** ★新 | `opencode` `d63a39e2`（`tool/plugin/grep.ts:52-75, 144-161`） | 除 100 条上限外叠加 50 KB 字节预算，停在完整匹配边界并附截断提示 | **必做（P0）**：防止 100 条 × 2,000 字符撑爆上下文 |
| **4. 放宽 `context` 上限（0–5 → 0–10）** | 针对 `nexus-mcp` `src/tools.ts:389` | 允许一次查看命中行前后各最多 10 行上下文，减少补调 `read` | **必做（P0，改动极小）** |
| **5. `literal` 字面量搜索选项** | `opencode` `grep.ts:31`、`ripgrep.ts:245` | 可选 `literal: true` 传 `--fixed-strings` 给 `rg`，搜 `foo.bar[0](x)` 免手动转义正则 | **强烈推荐（P1）** |
| **6. 按文件分组输出 + `--no-config`/`--`** | `opencode` `grep.ts:45-62`、`ripgrep.ts:241-251` | 同文件多条命中共用一个路径头省 30%–50% token；`--no-config` 与 `--` 防宿主机配置干扰与 `-pattern` 误判 | **强烈推荐（P1）** |

---

## 三、`read`（读文件 — 含本次拉取重要纠偏）

| 优化项 | 来源与精确位置 | 机制 | 对 `nexus-mcp` 的价值 |
| --- | --- | --- | --- |
| **1. 传目录路径自动列目录** | `opencode` `tool/read-filesystem.ts:116-143` | `read(path)` 发现目标是目录时不报错，按「目录优先 + 字母序」分页列出目录项（目录带 `/`） | **强烈推荐（P1）**：零新增工具解决列目录 |
| **2. 越界 `offset` 自动回退末尾 100 行** | `opencode` `tool/read-filesystem.ts:293-312`、`read.ts:384-393` | `offset > total_lines` 时不返回空，回退返回末尾最多 100 行并注明总行数 | **强烈推荐（P1）**：少跑一轮重试 |
| **3. 缺失文件自恢复建议（`Did you mean`）** | `opencode` `tool/plugin/read.ts:202-339`、`c4d994d7` | 找不到文件时定位第一个缺失目录，并按 Windows 大小写不敏感 / 同 stem / 子串 / 编辑距离给出最多 3 个最相似文件名 | **强烈推荐（P1）**：拼错文件名一轮自愈 |
| **4. 超大单行（>50 KB）摘录 + 跳过引导（纠偏）** ★更新 | `opencode` `816d7774`（`read-filesystem.ts:18-20, 229-271`、`read.ts:379-429`） | **不对普通长行做 2,000 字符截断**（避免破坏 `edit` 匹配）；仅当单行自身超过单页 50 KB 时才单独返回前 2,000 字符摘录 + `[第 N 行共 X KB，仅显示前 2000 字符；用 offset=N+1 继续]` | **推荐（P1）**：比旧版 2,000 字符硬截断更合理，兼顾 `edit` 完整性和防 minified 污染 |
| **5. 剥离 UTF-8 BOM + 二进制 NUL 检测 + 元数据置顶** ★更新 | `opencode` `read-filesystem.ts:193, 263-266`、`5756d59a` | 剥离首行 `\uFEFF` 防坑 `edit`；NUL 字节速判二进制；把行范围/截断状态放到头部而非仅放尾部 | **推荐（P1）** |
| **6. 分块指数递增扫描（256 KB → 4 MB）** ★新 | `opencode` `4332e24f`（`read-filesystem.ts:16, 282-287`） | 超大日志文件大 `offset` 跳过前段时分块 4x 递增至 4 MB | **可选（P2）** |

---

## 四、`edit`（精准编辑）

| 优化项 | 来源与精确位置 | 机制 | 对 `nexus-mcp` 的价值 |
| --- | --- | --- | --- |
| **1. `missHint` 失败定位（行投票 + 已应用检测）** | `opencode` `tool/plugin/edit.ts:188-239, 333-345` | 未命中时先检测 `new_string`（≥20 字符）是否已在文件中（提示可能已应用），否则用行投票把最接近的最多 12 行带行号直接回显 | **强烈推荐（P1）**：消灭「失败 → 重新 `read` → 再 `edit`」 |
| **2. 三级递减模糊匹配** | `opencode` `edit.ts:45-98, 166-186`；`codex` `seek_sequence.rs:12-111` | ① 精确匹配 → ② 排版字符归一化（弯引号/破折号/NBSP → ASCII）→ ③ 逐行忽略行尾空白（仅唯一命中时生效） | **强烈推荐（P1）** |
| **3. 混合行尾（CRLF/LF）精确保留 + UTF-8 BOM 保留** | `opencode` `edit.ts:101-160`、`file-write.ts:82-89`；`codex` `text_file.rs:3-109` | LF 视图匹配，回写逐行保留原行尾符与原有 BOM | **推荐（P1）** |
| **4. 多匹配报告精确命中次数与行号** | `opencode` `edit.ts:321-330` | 命中多处时报告次数与各处行号，引导加背景或设 `replace_all: true` | **推荐（P1）** |

---

## 五、`write`、`glob` 与跨工具通用防御

| 优化项 | 来源与精确位置 | 机制 | 对 `nexus-mcp` 的价值 |
| --- | --- | --- | --- |
| **`write` 区分新建/覆盖 + 保留 BOM** | `opencode` `write.ts:61-67`、`file-write.ts:82-89` | 返回明确区分「已新建」与「已覆盖」，覆写已有文件保留 UTF-8 BOM | **推荐（P1/P2，改动极小）** |
| **`glob` 可选 `hidden` 开关 + 排除 `.git/**`** | `opencode` `glob.ts:26`、`ripgrep.ts:187-197` | 避开 `rg --glob` 覆盖隐藏过滤的坑，同时允许显式开关隐藏目录 | **推荐（P2）** |
| **小元数据字段置顶** ★新 | `opencode` `5756d59a`、`9aaa3301` | `bash`/`job_output`/`read` 的状态、行范围、截断与纠偏提示一律放输出头部 | **强烈推荐（P1）**：防止外层截断吞掉关键元数据 |
| **入参缺必填键时回显未知键名** ★新 | `opencode` `2c97d2de`（`tool-input-repair.ts:161-173`） | 模型把 `old_string` 写成 `oldString` 或 `path` 写成 `file_path` 时，报错直接点出多余键名加速自愈 | **推荐（P1）** |
| **Windows `C:sub` 盘符相对路径拦截核查** ★新 | `opencode` `c4d994d7`（`environment/path.ts:14-44`） | 核查 `crates/executor/src/sandbox.rs` 严禁放行 `C:foo` 类驱动器相对路径，且前缀比对大小写不敏感 | **强烈推荐（P1，安全+体验）** |
| **多错误 `ErrorContextBudget` 截断** ★新 | `codex` `357fe240`（`utils/output-truncation/src/lib.rs:21-46`） | 单条上限 + 总字节预算 + UTF-8 字符边界安全截断 | **可选（P2）** |
| **保持 9 工具极简面** | `codex` 工具收敛哲学 + `nexus-mcp` `AGENTS.md` | 目录枚举融进 `read`、大输出回查融进 `job_output`，**零新增工具** | **核心原则** |
