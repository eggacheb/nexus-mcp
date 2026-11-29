# 03: `bash` 默认 45 秒超时自动转后台、`kill_on_timeout` 开关与状态元数据置顶

**What to build:** 将 `bash` 默认超时调整为 45 秒以抢在云端 MCP 60 秒硬超时前优雅交权；超时默认不终止进程而是无缝转入**后台任务**返回 `promoted_to_job: true`、`job_id` 与已有输出（保留 `kill_on_timeout: true` 硬超时**树杀**开关）；统一将 `bash` / `job_output` / `job_kill` 的小元数据置顶于大段输出前，并在无退出码时明确给出终止原因。

**Blocked by:** 02

**Status:** ready-for-agent

- [ ] `config.ts` 中 `defaultTimeoutMs` 默认值由 `120_000` 调整为 `45_000`（用户 `config.json` 显式配置值与 `bash` 单次 `timeout_ms` 参数优先覆写）；同步更新 `AGENTS.md` 中的默认超时说明，以及 `tests/packaging.test.ts` 与 `tests/panel.test.ts` 中硬编码断言 `defaultTimeoutMs === 120_000` 的用例。
- [ ] `JobRegistry` 明确运行中任务并发上限 `MAX_RUNNING_JOBS = 32`（只读已完成归档与已退出任务不计入该并发上限）。
- [ ] `bash` 新增可选布尔参数 `kill_on_timeout`（默认 `false`）：达到 `timeout_ms` 且 `kill_on_timeout === false` 时，将运行中的子进程、Job Object、读取线程与 02 号票已建立的流式落盘输出无缝移交 `JobRegistry` 注册为**后台任务**，立刻返回 `promoted_to_job: true`、`job_id`、已采集输出以及 `job_output`/`job_kill` 续查引导。
- [ ] 若超时转后台时运行中任务已达 `MAX_RUNNING_JOBS` 上限无法注册，降级执行 Job Object **树杀**并返回 `timed_out: true` 及明确原因说明；传 `kill_on_timeout: true` 时保持超时立即**树杀**并返回 `timed_out: true`。
- [ ] `bash`、`job_output`、`job_kill` 返回文本统一将小元数据字段（`status` / `exit_code` / `terminated_reason` / `elapsed` / `job_id` / 截断提示）置顶于大段命令输出之前；进程无退出码时明确给出终止原因（如 `timeout`、`killed`、`executor_restarted`），不留裸空状态。
- [ ] 同步更新既有 `tests/bash.test.ts` 中依赖「默认超时直接树杀」的断言，并补齐主缝隙端到端测试（超时默认转后台返回 `promoted_to_job` 与 `job_id` 并可被 `job_output`/`job_kill` 接管、`kill_on_timeout: true` 树杀、达 `MAX_RUNNING_JOBS` 上限降级树杀、元数据置顶与终止原因断言），全量测试通过。
