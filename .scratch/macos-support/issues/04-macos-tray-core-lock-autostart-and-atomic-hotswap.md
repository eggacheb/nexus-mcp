# 04: 托盘宿主 macOS 非 UI 底座与新 inode 原子热切换

**What to build:** 解除 `crates/tray/` 全部非 GUI 的 Windows 耦合，使**托盘宿主**的无头模式（`NEXUS_TRAY_HEADLESS=1`）在 macOS 端到端可用：按平台拼接二进制名（去掉 `.exe` 硬编码），把托盘运行期数据与控制文件收口到 `~/Library/Application Support/nexus-mcp/`（保持 `.app` 包只读），实现 macOS `/usr/bin/open` 打开**面板**与日志目录、Unix 进程组监管**协议层**子进程、`flock(2)` 单实例锁、`~/Library/LaunchAgents/com.nexus-mcp.tray.plist` 开机自启，以及 `hotswap.rs` 与 `scripts/deploy-local.mjs` 的写临时文件 → `chmod 0o755` → `rename` 新 inode 原子**热切换**与回滚（防 Mach-O 签名缓存 `SIGKILL` 并保**隧道**不断）。

**Blocked by:** 02-macos-sandbox-paths-config-and-rg

**Status:** done

## Acceptance Criteria

- [x] **托盘宿主**与 `scripts/deploy-local.mjs` 按当前平台收口二进制命名 helper（决定 `nexus-mcp`/`nexus-server`/`nexus-executor`/`crash-helper` 是否带 `.exe` 后缀）；macOS 未传 `NEXUS_MCP_CONFIG` / `NEXUS_TRAY_WORKDIR` 时，在 `crates/tray/src/main.rs` 与 `hotswap.rs`（`HotswapPlan` / `start_control_server`）明确拆分 **`data_dir`**（`~/Library/Application Support/nexus-mcp/`，存放 `config.json`、`logs/`、`.tray-control.json`、`last-hotswap.json` 与 `flock` 锁）与 **`bin_dir`**（`exe_dir()`，定位与热切换替换 `nexus-server` / `nexus-executor`），严禁混用单一 `runtime_dir` 导致热切换错位；打开**面板**与日志目录调用 `/usr/bin/open`。
- [x] Unix 侧 `ManagedServer` 以独立进程组启动**协议层**子进程，停服超时时按进程组执行**树杀**；`/spawn-worker` 在 Unix 侧脱离当前进程组，确保**热切换**期间外部**隧道**不断；`scripts/deploy-local.mjs` 超时强停改用 Unix `SIGTERM` → `SIGKILL` 替代 `taskkill`，macOS 下默认 `--stage-dir` 对齐 `build/package/Nexus MCP.app/Contents/MacOS`（与 06 票 `--stage-only` 产出一致）、默认目标目录改为 `~/Applications/Nexus MCP.app/Contents/MacOS` 且支持二进制目录与数据/控制目录分离。
- [x] macOS 单实例互斥改为基于应用数据目录锁文件的 `flock(2)` 实现，并对传入锁名（如 `Local\nexus-...`）做安全文件名归一化（替换 `\`/`/`），进程异常退出后内核自动释放锁；重入实例可识别已有实例并唤起浏览器**面板**。
- [x] macOS 开机自启改为管理 `~/Library/LaunchAgents/com.nexus-mcp.tray.plist`（写入 `--minimized` 与 `RunAtLoad`）并经 `launchctl bootstrap gui/$UID` / `bootout` 生效；Rust 单元测试传入临时目录验证 plist 读写与清理，绝不触碰宿主机真实 `~/Library/LaunchAgents`。
- [x] macOS **热切换**与回滚在 `crates/tray/src/hotswap.rs`（抽出跨平台原子替换原语隔离双端，`copy_with_retry` + `restore_file`）及 `scripts/deploy-local.mjs`（守住 Windows `dataDir === targetDir` 零回归，`copyWithRetry` + `detached-worker` 回滚分支）均采用「写入同目录临时文件 → `chmod 0o755` → `rename` 原子替换」产生新 inode，严禁原地覆写已签名 Mach-O；单测断言替换前后目标文件 inode 变更且**隧道**保活。
- [x] 跨平台改造 `crates/tray/tests/lifecycle.rs`（补 Unix `kill(pid, 0)` 存活检测与锁名清理）、`crates/tray/tests/hotswap.rs`（去掉 `nexus-executor.exe` 硬编码）与 `tests/deploy-local.test.ts`（去掉 `.exe` 硬编码，且在 06 票补齐 macOS `package:stage` 前对依赖 `package:stage` 的 macOS 端到端用例做条件守卫并用独立单测验证原子 `rename` 换核与回滚），Windows 本机 `npm run check` 全绿。

## Comments

- AC1（二进制命名、`data_dir`/`bin_dir` 拆分与 `/usr/bin/open`）：`crates/tray/src/platform.rs`、`crates/tray/src/main.rs`、`crates/tray/src/hotswap.rs`、`scripts/deploy-local.mjs`；对应测试 `platform::tests::bin_name_and_default_data_dir_follow_platform_rules`、`tests/deploy-local.test.ts`「deploy-local 跨平台命名与原子临时文件 rename 替换」。
- AC2（Unix 进程组监管与 `/spawn-worker` 脱离、`deploy-local.mjs` 跨平台）：`crates/tray/src/server_proc.rs`、`crates/tray/src/hotswap.rs`、`scripts/deploy-local.mjs`；对应测试 `crates/tray/tests/lifecycle.rs::unresponsive_server_is_tree_killed_after_timeout_without_orphans`、`tests/deploy-local.test.ts` 全部 2 条用例。
- AC3（`flock(2)` 单实例锁与锁名归一化）：`crates/tray/src/single_instance.rs`；对应测试 `single_instance::tests::sanitize_lock_filename_replaces_slashes_and_backslashes`、`crates/tray/tests/lifecycle.rs::single_instance_intercepts_second_launch_and_opens_panel`。
- AC4（`LaunchAgents` plist 生成与自启切换）：`crates/tray/src/autostart.rs`；对应测试 `autostart::tests::render_launch_agent_plist_contains_label_minimized_and_run_at_load`、`autostart::tests::toggle_autostart_creates_and_removes_entry_in_temp_dir`。
- AC5（新 inode 原子热切换与回滚）：`crates/tray/src/platform.rs`、`crates/tray/src/hotswap.rs`、`scripts/deploy-local.mjs`；对应测试 `platform::tests::atomic_replace_via_temp_rename_replaces_content_and_changes_inode_on_unix`、`crates/tray/tests/hotswap.rs::in_place_hotswap_upgrades_and_bad_binary_rolls_back_preserving_user_data`、`tests/deploy-local.test.ts`。
- AC6（跨平台测试改造与回归）：`crates/tray/tests/{lifecycle,hotswap}.rs`、`tests/deploy-local.test.ts`；已通过 `cargo clippy`、`cargo test`（14 passed）、`npm run typecheck` 与 `tests/deploy-local.test.ts`（2 passed）。

## References (只读参考，严禁在 `cankaoproject/` 内修改或构建)

- `docs/research/macos-support.md`
- `docs/adr/0014-macos-support-and-zero-cost-distribution.md`
- `cankaoproject/codex/codex-rs/core/src/spawn.rs`
