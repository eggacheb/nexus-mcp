# 02: macOS 沙箱根规范化、程序/数据目录分离与 `ripgrep` 探测

**What to build:** 修复 macOS 文件系统边界与目录规范：**执行层**对**沙箱根**与目标路径双端 `canonicalize()` 消除 `/tmp`→`/private/tmp`、`/var`→`/private/var` 前缀失配并拒绝用户目录内越界嵌套软链，兼顾默认大小写不敏感 APFS 的边界校验与每文件写锁键归一化；`ripgrep` 查找补充 `/opt/homebrew/bin` 与 `/usr/local/bin`；**协议层**拆分程序二进制目录 `appRoot` 与默认数据目录 `dataDir`，在 macOS 打包态将 `config.json`、`oauth-store.json`、`logs/` 与默认 `workspace/` 统一收口至 `~/Library/Application Support/nexus-mcp/`（开发态沿用仓库根，始终支持 `NEXUS_MCP_CONFIG` 覆盖）。

**Blocked by:** None (可立即开工)

**Status:** done

## Acceptance Criteria

- [x] **沙箱根**设为 `/tmp/...` 或 `/var/...`（含 macOS 系统顶层符号链接）时，`read`、`write`、`edit`、`glob`、`grep`、`bash`、`job_start` 均能正确解析路径且不误报越界；指向**沙箱根**外部的用户嵌套符号链接仍被严格拒绝。
- [x] 在默认大小写不敏感 APFS 卷上，大小写不同但指向同一物理路径的访问与未创建文件词法边界判断一致，且每文件写锁对同一物理文件归一化到同一锁键。
- [x] `ripgrep` 查找在 macOS 下优先兼容 `/opt/homebrew/bin` 与 `/usr/local/bin`（即使启动环境 `PATH` 精简），但当 `NEXUS_MCP_RG_SKIP_DOWNLOAD` 非空时跳过 Homebrew 固定路径兜底（或置于该测试钩子之后，避免在预装 Homebrew `rg` 的 macOS runner 上撞红 `tests/glob-grep.test.ts` 的「未安装 rg」用例）；并将 `crates/executor/src/ripgrep.rs` 的 `cache_bin_dir()` 在 macOS 收口至 `~/Library/Application Support/nexus-mcp/bin`（对齐 ADR-0014 单目录收口及 03 票 `cloudflared` 路径），缺失时仍走既有 `macos-aarch64` 自动下载校验链路。
- [x] `src/paths.ts` 统一导出程序目录 `appRoot`（定位同目录 `nexus-executor`）与默认数据目录 `dataDir`（供 `src/config.ts`、`src/log.ts` 与 03 票 `src/quickTunnel.ts` 复用，避免各处手拼）：Windows 保持 `dataDir === appRoot`；macOS 打包态在未传 `NEXUS_MCP_CONFIG` 时将 `config.json`、`oauth-store.json`、`logs/` 与默认 `workspace/` 收口于 `~/Library/Application Support/nexus-mcp/`（绝不写入 `.app/Contents/MacOS/`），开发态沿用仓库根，传入 `NEXUS_MCP_CONFIG` 严格走隔离路径。
- [x] 同步更新 `tests/packaging.test.ts` 的 `appRoot` / `configFilePath` 跨平台断言，将 `tests/read-write.test.ts` 中反斜杠路径分隔符断言（`sub\\back.txt`、`sub\\..\\crlf.txt`）按 `win32` 条件化，并通过 MCP 客户端入口与 Rust 单元测试覆盖 `/private/*` 别名、越界软链拒绝、写锁归一化与 macOS 默认数据目录解析，本机 `npm run check` 全绿。

## Comments

- AC1（沙箱根双端 canonicalize 对齐与越界软链拒绝）：`crates/executor/src/sandbox.rs`（`canonicalize_nearest_ancestor`、`ensure_lexically_within`、`resolve_write_target`）；对应测试 `sandbox::tests::sandbox_accepts_canonical_alias_and_rejects_outside_escape`、`tests::read_op_rejects_symlink_escape_and_names_the_path`、`tests::write_op_rejects_symlink_escape_and_names_the_path`。
- AC2（macOS APFS 大小写不敏感边界与写锁归一化）：`crates/executor/src/sandbox.rs`（`classify_with_case`）、`crates/executor/src/file_lock.rs`（`normalize_key_with_case`）；对应测试 `sandbox::tests::classify_handles_macos_case_insensitive_apfs_and_posix_boundaries`、`file_lock::tests::normalize_key_folds_case_for_case_insensitive_filesystems`。
- AC3（ripgrep Homebrew 探测、`NEXUS_MCP_RG_SKIP_DOWNLOAD` 顺序与 macOS 缓存目录收口）：`crates/executor/src/ripgrep.rs`；对应测试 `ripgrep::tests::cache_bin_dir_for_macos_uses_application_support`、`tests/glob-grep.test.ts`「ripgrep 未安装时返回明确提示，不当作空结果」。
- AC4（`src/paths.ts` `appRoot`/`dataDir` 分离）：`src/paths.ts`、`src/config.ts`、`src/log.ts`；对应测试 `tests/packaging.test.ts`「macOS 打包态将 dataDir 与日志目录收口至 Application Support，Windows 保持与 appRoot 一致」。
- AC5（跨平台测试改造与回归）：`tests/packaging.test.ts`、`tests/read-write.test.ts`；已通过 `cargo clippy`、`cargo test`（148 passed）、`npm run typecheck` 与 vitest 3 文件 48 passed。

## References (只读参考，严禁在 `cankaoproject/` 内修改或构建)

- `docs/research/macos-support.md`
- `docs/research/codex-opencode-cross-platform.md`
- `docs/adr/0014-macos-support-and-zero-cost-distribution.md`
- `cankaoproject/codex/codex-rs/sandboxing/src/seatbelt.rs`
- `cankaoproject/codex/codex-rs/uds/src/daemon_directory.rs`
- `cankaoproject/opencode/packages/opencode/src/file/ripgrep.ts`
