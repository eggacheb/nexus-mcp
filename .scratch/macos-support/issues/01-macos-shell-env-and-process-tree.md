# 01: macOS Shell 启动、UTF-8/PATH 卫生与 Unix 进程组树杀

**What to build:** 打通**协议层**配置校验与**执行层**命令执行的 macOS 路径：在 macOS 下 `shell: "auto"` 自动读取 `$SHELL`、过滤非 POSIX 的 `fish`/`nu` 并回退 `/bin/zsh` → `/bin/bash`，命令执行采用 `-c` 并在启动期补齐常见 Homebrew/用户 `PATH`（短超时探测一次登录 Shell 补充，超时不丢保底 `PATH`），严禁注入 `LC_ALL=C.UTF-8`（兜底 `LANG=en_US.UTF-8`）；同时在 Unix 侧为 `bash`、`job_start`、`job_kill` 与**协议层**关闭 `nexus-executor` 实现独立进程组 + `killpg` 两阶段**树杀**、关闭多余继承 FD 与管道排空，并让全部核心 Shell/进程测试套件跨平台可跑。

**Blocked by:** None (可立即开工)

**Status:** done

## Acceptance Criteria

- [x] **协议层**与**执行层**支持 `zsh` 与 `bash` Shell 类型；macOS `shell: "auto"` 过滤 `fish`/`nu` 后回退 `/bin/zsh` → `/bin/bash`，开发态与运行态不再因缺少 `git-bash` 报错阻断启动；**命令闸门**将 `zsh`/`bash` 归入类 bash 语法分支，并在 `crates/executor/src/command_policy.rs`（`executable_lookup_key` 与 `wildcard_match`）中对 macOS 补齐大小写折叠（防大小写不敏感 APFS 上 `RM -rf` 绕过**内置危险表**与**黑名单**，附单元测试）。
- [x] macOS 命令执行使用 `-c`（避免 `/usr/libexec/path_helper` 重排 `PATH`），启动期默认补齐 `/opt/homebrew/bin`、`/usr/local/bin`、`~/.cargo/bin`、`~/.local/bin`（并支持短超时探测登录 Shell 补充，超时安全回退）；环境变量绝不注入 `LC_ALL=C.UTF-8`，继承宿主 UTF-8 或兜底 `LANG=en_US.UTF-8`。
- [x] Unix 侧**执行层**子进程在启动前建立独立进程组并关闭多余继承 FD，`bash` 超时强停、`job_kill` 与**执行层**退出均按进程组先发 `SIGTERM`、宽限后升级 `SIGKILL` 完成**树杀**并回收防僵尸，保留退出后管道排空超时防止孙进程持写端 FD 卡死；**协议层**（`src/executor.ts`）在 Unix 侧拉起 `nexus-executor` 时启用独立进程组（`detached: true`），超时关闭按进程组发送 `SIGKILL`。
- [x] `bash` / `job_start` 工具描述与错误提示按当前平台动态呈现，不再在 macOS 下硬编码 `git-bash` 或 `nexus-mcp.exe`。
- [x] 跨平台改造 `tests/bash.test.ts`、`tests/jobs.test.ts`、`tests/mcp.test.ts`、`tests/command-policy.test.ts`（`pwsh` 真实执行与 Windows 路径用例按平台条件化）及 `crates/executor/src/{main_tests,jobs_tests}.rs`，去除 `sleep.exe`/`PING.EXE`/`tasklist`/`C:\Program Files\Git\bin\bash.exe` 硬编码，确保本机 `npm run check`（含 `npm run smoke`）全绿且 Windows 回归零破坏。

## Comments

- AC1（Shell 扩展与命令闸门 APFS 大小写折叠）：`src/shell.ts`、`src/config.ts`、`crates/executor/src/command_policy.rs`；对应测试 `tests/bash.test.ts`「macOS 平台 Shell 解析过滤 fish/nu 并回退 /bin/zsh -> /bin/bash，且工具文案不含 Windows 硬编码」、`crates/executor/src/command_policy_tests.rs::zsh_and_bash_use_posix_command_policy_branch` 与 `macos_apfs_case_folding_in_executable_key_and_wildcard`。
- AC2（macOS `-c`、保底 PATH 合并与 UTF-8 兜底）：`crates/executor/src/main.rs`（`build_shell_command` / `augment_unix_path` / `probe_login_shell_path` / `unix_utf8_lang_fallback`）；对应测试 `crates/executor/src/main_tests.rs::unix_shell_command_uses_dash_c_and_never_injects_c_utf8` 与 `unix_path_augmentation_and_utf8_fallback`、`tests/bash.test.ts`「Shell 环境变量按约定设置」。
- AC3（Unix 进程组树杀、FD 卫生与协议层进程组关闭）：`crates/executor/src/unix_job.rs`、`crates/executor/src/jobs.rs`、`crates/executor/src/main.rs`、`src/executor.ts`；对应测试 `tests/jobs.test.ts`「服务退出时终止所有后台任务，不残留子进程」「树内 detached 孙进程随任务一起终止」、`crates/executor/src/main_tests.rs::timeout_kills_child_and_reports`、`crates/executor/src/jobs_tests.rs::kill_all_running_terminates_jobs`。
- AC4（动态工具描述与错误提示）：`src/shell.ts`、`src/tools.ts`、`src/executor.ts`；对应测试 `tests/bash.test.ts`「动态工具描述含当前 Shell」「macOS 平台 Shell 解析过滤 fish/nu 并回退 /bin/zsh -> /bin/bash，且工具文案不含 Windows 硬编码」。
- AC5（跨平台测试套件改造与回归验证）：`tests/{bash,jobs,mcp,command-policy}.test.ts`、`crates/executor/src/{main_tests,jobs_tests}.rs`；已通过 `cargo clippy`、`cargo test`（144 passed）、`npm run typecheck` 与 vitest 4 文件 59 passed。

## References (只读参考，严禁在 `cankaoproject/` 内修改或构建)

- `docs/research/macos-support.md`
- `docs/research/codex-opencode-cross-platform.md`
- `docs/adr/0014-macos-support-and-zero-cost-distribution.md`
- `cankaoproject/codex/codex-rs/core/src/shell.rs`
- `cankaoproject/codex/codex-rs/core/src/spawn.rs`
- `cankaoproject/codex/codex-rs/utils/pty/src/child_reaper.rs`
- `cankaoproject/opencode/packages/opencode/src/shell/shell.ts`
- `cankaoproject/opencode/packages/opencode/src/tool/bash.ts`
