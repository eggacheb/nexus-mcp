# 02: `bash` 退出后 1 秒管道防卡死、沙箱外统一输出落盘（`logs/outputs/`）与大输出 `job_output` 回查

**What to build:** 消除 Windows 孙进程继承管道句柄导致的 `bash` 永久卡死，并在**执行层**落地位于**沙箱根**之外的统一流式输出落盘存储（`logs/outputs/`），使 `job_start` 与 `run_bash` 共用同一套落盘写入器与 `JobObject`——大输出截断时保留头尾预览并附只读 `job_id`，模型可直接用 `job_output(job_id, offset)` 翻看中间任意片段而不污染仓库 `git status`。

**Blocked by:** 01

**Status:** done

- [x] `bash` 主进程退出后，对 stdout/stderr 读取线程实施共享 **1 秒宽限期**；宽限到期仍无 EOF（孙进程继承管道句柄）时立即放弃阻塞等待并返回已收集输出，后台丢弃剩余数据。
- [x] 常驻 `ExecutorClient` 启动 `nexus-executor` 时经环境变量（如 `NEXUS_OUTPUT_DIR`）传入 `config.json` 同级的 `logs/outputs/` 路径（测试可覆写以隔离）；`probeExecutorHandshake` 临时探活进程不传该环境变量，不触发目录扫描或清理。
- [x] 在**执行层**落地统一流式输出落盘存储：单条输出硬上限 **10 MB**，超限后停写并记录标记，读取到尾部时明确提示「输出已达 10 MB 落盘上限，后续字节已省略」；常驻执行器启动时（仅当收到落盘目录环境变量）清理超过 **24 小时** 或超出最近 **50 份** 的旧文件（无常驻空闲定时器）。
- [x] `jobs.rs` 中 `Job.child` 调整为 `Option<Child>` 以承载无运行进程的只读已完成归档；`job_start` 与 `run_bash` 共用同一套流式落盘写入器与 `JobObject`（为 03 号票超时直接移交铺路），`job_output(job_id, offset)` 按偏移分段读取完整落盘历史。
- [x] `bash` 正常结束但输出超过 `maxOutputBytes` 时，将已落盘输出在 `JobRegistry` 中登记为只读已完成**后台任务**（不计入运行中并发上限）并返回 `job_id`，工具响应保留头尾各半预览，并在输出头部置顶总字节数与 `job_output(job_id, offset)` 续读引导；**沙箱根**内不产生任何临时文件。
- [x] 补齐主缝隙端到端测试（孙进程继承句柄 ~1 秒返回不卡死、大输出截断返回头尾预览 + `job_id` 且通过 `job_output` 读回中间内容、沙箱内零新增文件）及 Rust 单元测试（10 MB 硬上限截停、临时目录模拟清理超 24 小时与超 50 份旧文件、无环境变量探活不清理），全量测试通过。

## Comments

- 2026-11-29 验收对应测试：
  - 1 秒管道排空宽限防孙进程卡死：`tests/bash.test.ts` > `bash 工具 > 孙进程继承管道句柄时，主进程退出后约 1 秒返回不卡死到超时`（实测 1.16s 返回）
  - 沙箱外 `logs/outputs/` 落盘、大输出头尾预览 + `job_id` 置顶 + `job_output` 读回中间段 + 沙箱零临时文件：`tests/bash.test.ts` > `bash 工具 > 大输出截断返回头尾预览与 job_id，通过 job_output 读回完整中间内容且沙箱根零临时文件`
  - `job_start` 复用落盘存储完整读回中间段：`tests/jobs.test.ts` > `job_start / job_output 工具 > 超长输出落盘保存：job_output 分段读回完整头中尾内容不丢中间段`
  - `probeExecutorHandshake` 探活隔离不触发清理：`tests/bash.test.ts` > `bash 工具 > probeExecutorHandshake 临时探活不传入 NEXUS_OUTPUT_DIR，不触发旧落盘文件清理`
  - 落盘硬上限、UTF-8 跨页边界、24h/50 份启动清理与无目录纯内存回退：`crates/executor/src/output_store.rs` > `output_store::tests::{spill_hard_cap_stops_writing_and_flags_cap_reached, spill_preserves_multibyte_utf8_across_page_boundaries, cleanup_removes_files_older_than_24h_and_excess_over_50, no_output_dir_uses_memory_only_without_creating_files}`
