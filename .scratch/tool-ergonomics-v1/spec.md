# 工具体验升级 v1（`bash` 转后台、大输出落盘、Windows Shell 与 `grep` 强化）规格

Status: ready-for-agent

## Problem Statement

`nexus-mcp` 在 Windows 上通过公网**隧道**服务云端 AI **连接器**时，现有工具体验存在几类高频摩擦点：

1. **云端 60 秒硬超时导致长命令白跑**：实测云端 MCP **连接器**在 60 秒处硬性断开（`DEADLINE_EXCEEDED: MCP request timed out`），而当前 `bash` 默认超时 120 秒且到期直接**树杀**，长构建/长测试要么被云端提前掐断、要么中途被终止白跑。
2. **大输出截断永久丢失中间报错**：`bash` 超过 `maxOutputBytes`（默认 64 KiB）后内存头尾缓冲会丢弃中间内容，模型想查中间报错只能改命令重跑；同时不能破坏**沙箱根**红线或污染代码仓 `git status`。
3. **Windows Shell 摩擦频发**：`git-bash` 硬编码 `MSYS_NO_PATHCONV=1` 导致 `D:` 盘下调用 `C:` 盘 `npm` 报 `D:\c\...\npm-cli.js`；`pwsh -Command` 会把外部原生命令非零退出码（如 `2`）折叠为 `1`；孙进程继承 stdout/stderr 管道句柄时主进程退出后仍会永久卡死；缺少 `PAGER=cat` 类环境变量时 `git log`/`gh` 可能进入交互分页器假死；模型从静态工具描述里看不出当前是 `git-bash` 还是 `pwsh`。
4. **`grep` 在真实大仓与压缩文件中体验受限**：`context` 上限仅 5 行；超长行（如 minified JS / 单行 JSON）从行首截断导致看不到第 5 万字符处的真实命中；缺少总字节上限时 100 条长行易撑爆上下文；搜字面量需手动转义正则；每行重复完整文件路径浪费 token。
5. **轻量边界缺口**：`write` 回执未区分新建与覆写、覆写时未保留已有 UTF-8 BOM；需核查并加固**沙箱根**对 Windows `C:sub` 盘符相对路径的拦截。

## Solution

依据 `docs/adr/0013-bash-background-promotion-and-output-spilling.md`，保持 **9 个稳定工具**不膨胀，在**协议层**与**执行层**落地「工具体验升级 v1」：

1. **`bash` 默认 45 秒自动转后台**：默认超时调整为 45 秒（抢在云端 60 秒硬超时前），到期默认不终止进程，直接转入**后台任务**注册表返回 `job_id` 与已采集输出；保留 `kill_on_timeout: true` 可选硬超时**树杀**。
2. **大输出沙箱外落盘 + `job_output` 分段回查**：`bash` 与 `job_start` 共用配置目录旁的 `logs/outputs/` 落盘存储（单条上限 10 MB，常驻执行器启动时清理超 24 小时或超 50 份旧文件），绝不污染**沙箱根** `git status`；截断时保留头尾各半预览并附只读 `job_id`，模型直接用 `job_output(job_id, offset)` 翻看任意片段。
3. **Windows Shell 与管道全面加固**：移除 `git-bash` 硬编码 `MSYS_NO_PATHCONV=1`；`pwsh -Command` 透传原生非零退出码（豁免含命名块脚本）；注入 `PAGER=cat`/`GIT_PAGER=cat`/`GH_PAGER=cat`/`TERM=dumb`/`COLORTERM=""`；主进程退出后给 stdout/stderr 读取线程 1 秒排空宽限防孙进程卡死；动态注入当前 Shell 到 `bash`/`job_start` 工具描述；输出头部置顶小元数据并明确异常终止原因。
4. **`grep` 体验全面强化**：`context` 上限放宽到 10；超长行改为以首个匹配点为中心的 2,000 字符居中窗口并提示同行多匹配数；叠加 50 KB 整条边界字节上限；新增 `literal` 字面量搜索；按文件分组输出；保持 `--no-config` 与 `--` 参数隔离。
5. **轻量加固**：`write` 区分新建/覆盖回执并保留原文件 UTF-8 BOM；在路径展开之前拦截 Windows `C:sub` 盘符相对路径。

## User Stories

1. 作为在 `D:` 盘使用 Git Bash 的开发者，我想在 `bash` 里直接执行 `npm` / `npx` / `pnpm` 而不必每次改写 `npm.cmd`，以便日常命令开箱即用。
2. 作为切换到 `pwsh` 模式的用户，我想 `rg` / `git` / `eslint` 返回退出码 `2` 时 `bash` 如实返回 `exit_code: 2`（而非被折叠为 `1`），且不破坏含 `begin`/`process`/`end` 命名块的 PowerShell 脚本。
3. 作为使用云端 AI **连接器**的用户，我想 `bash` 跑到 45 秒还没结束时自动转入**后台任务**并返回 `job_id` 与已有输出，以便在云端 60 秒断线前平滑交接，后续用 `job_output` 跟进或 `job_kill` 终止；需要硬超时**树杀**时可传 `kill_on_timeout: true`。
4. 作为在 Windows 上运行构建/脚本的用户，我想当子进程派生了继承管道句柄的孙进程时，主进程退出后 `bash` 最多等 1 秒即返回已读输出，不再永久卡到超时；同时 `git log`/`gh` 等命令不再进入交互分页器假死。
5. 作为查看长构建报错的模型与用户，我想 `bash` 输出超过 `maxOutputBytes` 时，既看到头尾各半预览，又能用返回的 `job_id` 调 `job_output(job_id, offset)` 翻看中间任意报错行，同时我的代码仓库里不会多出任何临时文件。
6. 作为调用工具的模型，我想从 `bash` / `job_start` 工具描述里直接知道当前底层是 `git-bash` 还是 `pwsh`，且在所有命令返回头部优先看到 `exit_code` / `status` / `elapsed` / 终止原因等关键状态，不被尾部截断吞掉。
7. 作为用 `grep` 搜代码的模型，我想能传 `context` 最多 10 行看清函数上下文、用 `literal: true` 搜含特殊符号的字面量、在压缩 JS/长 JSON 里直接看到匹配点前后居中窗口及同行总匹配数、按文件分组省 token，且单次结果不超过 50 KB 不撑爆上下文。
8. 作为写文件与关注沙箱安全的用户，我想 `write` 明确回报是「已新建」还是「已覆盖」并在覆写带 UTF-8 BOM 的文件时保留 BOM，且任何工具传入 Windows `C:sub` 驱动器相对路径都会被**沙箱根**边界直接拒绝。

## Implementation Decisions

- **保持 9 个稳定工具不新增工具**：不增加第 10 个工具；大输出回查与超时转后台全部复用到现有 `job_output` / `job_kill` 契约。
- **Windows Shell 与环境变量加固（`build_shell_command`）**：
  - `git-bash` 分支移除硬编码的 `MSYS_NO_PATHCONV=1`（保留 `LANG=zh_CN.UTF-8`、`LC_ALL=C.UTF-8`、`NO_COLOR=1`），并同步更新 `AGENTS.md` 中的自举命令提示。
  - `pwsh` 分支在 `-Command` 包装尾部追加 `if ($?) { exit 0 }; if ($LASTEXITCODE) { exit $LASTEXITCODE }; exit 1`；拼接前扫描跳过前导注释（`#` / `<# ... #>`）与 `param`/`using`/`[...]` 声明，若检测到顶层命名块（`begin`/`process`/`end`/`clean`/`dynamicparam` 后接 `{`）则跳过尾缀透传原脚本。
  - 所有 shell 命令统一注入 `PAGER=cat`、`GIT_PAGER=cat`、`GH_PAGER=cat`、`TERM=dumb`、`COLORTERM=""`。
- **退出后 1 秒管道排空宽限**：
  - `bash` 主进程退出后，对 stdout/stderr 读取线程设置共享 **1 秒宽限期**；宽限到期仍未收到 EOF（孙进程继承句柄）则放弃阻塞等待，直接返回已收集输出，后台丢弃剩余管道数据。
- **沙箱外统一输出落盘（`logs/outputs/`）与 `job_output` 复用**：
  - 路径传递与探活隔离：常驻 `ExecutorClient` 启动 `nexus-executor` 时通过环境变量（如 `NEXUS_OUTPUT_DIR`）传入 `config.json` 同级的 `logs/outputs/` 目录（测试可显式覆写以隔离）；`probeExecutorHandshake` 临时探活进程不传该环境变量，不触发落盘目录扫描或清理。
  - 单条任务/命令落盘硬上限 **10 MB**；超出后停止继续追加写盘并记录已达上限标记（读取到尾部时明确提示「输出已达 10 MB 落盘上限，后续字节已省略」）。
  - 自动清理：常驻执行器启动时（仅当收到落盘目录环境变量）扫一次 `logs/outputs/`，删除超过 **24 小时** 或超出最近 **50 份** 的旧文件（无常驻空闲定时器）。
  - 统一写入器与只读归档：`run_bash` 与 `job_start` 共用同一套流式落盘写入器与 `JobObject`；`jobs.rs` 中 `Job.child` 调整为 `Option<Child>` 以承载只读已完成归档（无运行进程）。`bash` 正常结束但输出超过 `maxOutputBytes` 时，将已落盘输出在 `JobRegistry` 中登记为只读已完成**后台任务**返回 `job_id`，工具响应保留头尾各半预览并置顶给出总字节数与 `job_output(job_id, offset)` 续读提示（未超限的小输出清理临时落盘文件或按需触发落盘）；`job_start` 与超时转后台共用同一套落盘读取。
- **`bash` 45 秒默认超时与自动转后台**：
  - `config.ts` 中 `defaultTimeoutMs` 默认值由 `120_000` 调整为 `45_000`（用户 `config.json` 显式配置值与 `bash` 单次 `timeout_ms` 参数优先覆写）。
  - `bash` 新增可选布尔参数 `kill_on_timeout`（默认 `false`）；`JobRegistry` 设定运行中任务并发上限 **`MAX_RUNNING_JOBS = 32`**（只读已完成归档与已退出任务不计入该并发上限）。
  - 达到 `timeout_ms` 时：若 `kill_on_timeout === true`，执行原有 Job Object **树杀**并返回 `timed_out: true` 与明确终止原因；若 `kill_on_timeout === false`（默认），将运行中的子进程、Job Object、读取线程与已落盘输出无缝移交至 `JobRegistry` 注册为**后台任务**，立刻返回 `promoted_to_job: true`、`job_id`、已采集输出及 `job_output`/`job_kill` 引导提示。若运行中任务已达 `MAX_RUNNING_JOBS` 上限无法注册，则降级执行**树杀**并返回 `timed_out: true` 及明确原因说明。
- **动态工具描述、小元数据置顶与明确终止原因**：
  - 注册 `bash` / `job_start` 工具时，仅凭 `config.shell`（不调用会因缺失 Git Bash 而抛错的 `resolveShell()`，避免阻断其他非 shell 工具注册）安全推断并动态写入当前 Shell（`git-bash` 或 `pwsh`）到工具描述。
  - `bash` / `job_output` / `job_kill` 返回文本将小元数据字段（`status` / `exit_code` / `terminated_reason` / `elapsed` / `job_id` / 截断提示）统一放在大段命令输出之前，确保不被外层尾部截断裁掉；无退出码时明确给出终止原因（如 `timeout`、`killed`、`executor_restarted`），不留裸空状态。
- **`grep` 强化**：
  - `context` 参数范围从 `0–5` 放宽至 `0–10`；新增可选 `literal: boolean`（默认 `false`，为 `true` 时传 `--fixed-strings` 给 `rg`）。
  - 保留 `grep_search.rs` 已内置的 `--no-config` 与 `--` 参数隔离并补齐回归测试。
  - 超长行（超过 2,000 字符）改为以 `submatches[0].start` 为中心的 **2,000 字符居中窗口**（按 UTF-8 字符边界切片，两端按需补 `...`）；`GrepMatch` 增补单行子匹配计数字段，当超长行单行子匹配数 ≥2 时，在行号旁追加 `(N matches, showing the first)`（达单行子匹配上限 100 时标 `100+`）。
  - 除既有 100 条匹配上限外，叠加 **50 KB 整条边界字节上限**，超预算时停在完整匹配边界并给出截断提示。
  - 输出改为按文件分组格式（单文件头下展示匹配行与上下文行），减少重复路径 token 占用。
- **`write` 与**沙箱根**轻量加固**：
  - `write` 返回明确区分「已新建」与「已覆盖」；覆写已存在且含 UTF-8 BOM（`EF BB BF`）的文件时自动保留单个 BOM（不重复叠加）。
  - 在**协议层** `sandboxPath.ts` 调用 `path.resolve` 之前、以及**执行层** `sandbox.rs` 调用 `join` 之前，显式拦截匹配 `/^[A-Za-z]:(?![\\/])/` 的 Windows 驱动器相对路径（如 `C:sub`、`d:foo/bar`），防止同盘相对路径被提前展开绕过校验。

## Testing Decisions

- **好测试标准**：仅断言外部可观察行为（MCP 工具返回文本、退出码、文件内容与 BOM、磁盘隔离与清理结果），不耦合内部私有结构。
- **缝隙 1（主缝隙：真实 MCP 客户端端到端入口，复用既有 `tests/bash.test.ts`、`tests/jobs.test.ts`、`tests/glob-grep.test.ts`、`tests/read-write.test.ts`）**：
  - `bash` / `job_*`：验证不再注入 `MSYS_NO_PATHCONV=1`；验证 `pwsh` 透传非零退出码（如 `exit 2`）且命名块脚本不报错；验证 `PAGER=cat`/`GIT_PAGER=cat`/`GH_PAGER=cat`/`TERM=dumb` 存在；验证孙进程继承 stdout 句柄时主进程退出后 ~1 秒返回不卡死；验证超时默认转入**后台任务**返回 `promoted_to_job: true` 与 `job_id` 并可被 `job_output`/`job_kill` 接管，且 `kill_on_timeout: true` 仍立即**树杀**返回 `timed_out: true`；验证大输出截断返回头尾预览 + `job_id`、通过 `job_output` 可读完整中间内容且**沙箱根**内零临时文件；验证动态工具描述含当前 Shell（且缺 Git Bash 时不阻断非 shell 工具注册）、小元数据置顶与终止原因。
  - `grep`：验证 `context=10`、超长行居中窗口（命中点在第 5000+ 字符处仍清晰可见）、同行多匹配计数提示、50 KB 字节上限整条边界截断、`literal: true` 搜 `[a-z](1)+$`、按文件分组输出、以 `-` 开头的 `pattern` 正常搜索。
  - `write` 与**沙箱根**：验证新建/覆盖不同回执、覆写带 UTF-8 BOM 文件保留 BOM、`read`/`write`/`edit`/`glob`/`grep`/`bash`/`job_start` 拒绝 `C:sub` 与同盘 `D:sub` 盘符相对路径。
- **缝隙 2（Rust 执行层单元测试缝隙：`cargo test`）**：
  - 落盘输出存储模块：通过临时目录与可注入时间戳验证 10 MB 硬上限截停标注，以及启动清理超过 24 小时或超过 50 份的旧文件（无环境变量时不清理）。
  - `pwsh` 命名块检测与 `grep` 居中窗口多字节 UTF-8 字符边界切片的边界单测。
- **既有测试先例**：遵循 `AGENTS.md`（vitest 固定 `--pool=vmThreads`，禁用 `.toBeInstanceOf(Error)`，子进程超时 ≥ 15_000ms；Rust 侧真实 spawn 用例走 `SPAWN_LOCK` 串行；修改 `src/` 或 Rust 后先构建再测）。

## Out of Scope

- **工具体验升级 v2（`read` 与 `edit` 智能容错）**：`edit` 三级模糊匹配、`missHint` 行投票定位/已应用检测、混合 CRLF/LF 与 BOM 保留、多匹配行号；`read` 传目录自动列目录、越界 `offset` 回退末尾 100 行、缺失文件 `Did you mean`、超 50 KB 单行 2,000 字符摘录与剥离 BOM——留待 v2 独立规格演进。
- `glob` 新增 `hidden` 开关与入参校验缺键回显未知键名——按需纳入后续迭代。
- 跨执行器重启的**后台任务**恢复（`reattach`）或完整 PTY 终端仿真。

## Further Notes

- 关联领域与调研文档：`GLOSSARY.md`（**后台任务**）、`docs/adr/0013-bash-background-promotion-and-output-spilling.md`、`docs/research/mcp-60s-timeout-root-cause.md`、`docs/research/tool-ergonomics-opencode-vs-codex.md`。
- 既有测试同步更新点：`tests/packaging.test.ts` 与 `tests/panel.test.ts` 中断言默认 `defaultTimeoutMs === 120_000` 的用例、`tests/bash.test.ts` 中依赖默认超时直接**树杀**的用例、`tests/glob-grep.test.ts` 中断言旧非分组 `grep` 输出格式的用例，均需随对应票同步更新。
- 同步更新 `AGENTS.md` 中关于 `MSYS_NO_PATHCONV=1`、`npm.cmd`、`defaultTimeoutMs`（45s）与 `grep context`（0–10）的说明。
