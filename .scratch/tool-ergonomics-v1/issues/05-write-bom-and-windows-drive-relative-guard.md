# 05: `write` 新建/覆盖回执、BOM 保留与沙箱拦截 Windows `C:sub` 盘符相对路径

**What to build:** 补齐两处高频轻量边界体验与安全细节：让 `write` 明确回报「已新建」还是「已覆盖」并在覆写已有 UTF-8 BOM 文件时保留 BOM；加固**协议层**与**执行层**的**沙箱根**路径校验，在路径展开前显式拒绝 Windows 驱动器相对路径（如 `C:sub`、`d:foo/bar`）。

**Blocked by:** None (可立即开工)

**Status:** done

- [x] `write` 返回文本明确区分「已新建」与「已覆盖」（同时保留写入路径与字节数信息）。
- [x] 当目标文件已存在且以 UTF-8 BOM（`EF BB BF`）开头时，`write` 覆写后保留单个 UTF-8 BOM（若传入内容本身已带 BOM 则不重复叠加）；新建文件不额外添加 BOM。
- [x] **协议层** `sandboxPath.ts` 在调用 `path.resolve` 之前、以及**执行层** `sandbox.rs` 在调用 `join` 之前，显式拦截匹配 `/^[A-Za-z]:(?![\\/])/` 的 Windows 驱动器相对路径（如 `C:sub`、同盘 `D:sub`、`d:foo/bar`），返回清晰越界/非法路径错误。
- [x] 补齐主缝隙端到端测试（`write` 新建/覆盖不同回执、覆写带 BOM 文件保留 BOM 且不重复叠加、`read`/`write`/`edit`/`glob`/`grep`/`bash`/`job_start` 传入异盘与同盘 `C:sub` / `D:sub` 盘符相对路径均被拒绝），全量测试通过。

## Comments

- 2026-11-29 验收对应测试：
  - `write` 区分已新建/已覆盖、覆写带 UTF-8 BOM 保留单个 BOM 且不重复叠加、新建不加 BOM：`tests/read-write.test.ts` > `read/write 工具 > write 区分已新建与已覆盖，并在覆写带 UTF-8 BOM 的文件时保留单个 BOM`
  - 协议层 + 执行层拦截异盘与同盘 Windows 盘符相对路径（覆盖全部 7 个路径类工具）：`tests/read-write.test.ts` > `read/write 工具 > 所有路径类工具均拒绝异盘与同盘 Windows 盘符相对路径（如 C:sub / D:sub）`
  - Rust 执行层 `sandbox.rs` 在 `join` 前拦截盘符相对路径单测：`crates/executor/src/sandbox.rs` > `sandbox::tests::rejects_windows_drive_relative_paths_before_join`
