# 03: `read` 唯一形态静默恢复与文件/目录元信息

**What to build:** 为 `read` 补齐同目录单文件唯一 `canonical` 形态静默恢复（引入 `unicode-normalization` 支持 NFC）、按需 BOM/CRLF 头部标注、二进制文件大小与排查建议，以及目录模式「包含隐藏与 gitignore 条目」的显式透明说明。

**Blocked by:** 01: 协议层 `instructions`、9 工具注解与描述防截断, 02: 报错相对路径统一、全工具路径建议与 4 KB 截断保护

**Status:** ready-for-agent

- [ ] **执行层**引入零传递依赖的 `unicode-normalization` crate（保持 `Cargo.lock` 更新且 `aarch64-apple-darwin` 交叉检查通过）
- [ ] `read` 目标文件不存在且直接父目录在**沙箱根**内存在时，对目标文件名做归一化（Unicode NFC + `\u00A0`/`\u202F` → 普通空格 + 弯单引号 `\u2018`/`\u2019` → `'`）比对同级普通文件（不含目录，跳过越界/悬空符号链接）；仅当恰好唯一命中 1 个文件时静默读取该真实文件，并在第 1 行文件头注明实际读取的相对路径与自动匹配说明
- [ ] 同级目录存在 0 个或 >=2 个 `canonical` 命中（或命中目标为目录）时不做静默改读，回退到标准缺失报错与 `Did you mean` 建议；`edit` 保持不做静默改读
- [ ] `read` 文件头仅在文件包含前导 UTF-8 BOM 或 CRLF 行尾时按需标注（如 `UTF-8 BOM` / `CRLF`）；普通无 BOM 的 LF 文件不增加额外头部噪声
- [ ] `read` 拒绝含 NUL 字节的二进制文件时，报错文本包含文件字节大小与进一步排查建议（例如借助 `bash` 查看文件类型或元信息）
- [ ] `read` 目录模式保持真实目录视图（不过滤 `.gitignore` 也不排除 `.git/`），并在目录头元数据与 `read` 工具描述中明确注明「包含隐藏与 gitignore 条目」（不引入破坏票 01 护栏的裸 ASCII `.`）
- [ ] Rust 单元测试与 `tests/read-write.test.ts`、`tests/mcp.test.ts` 端到端用例全绿

**References (只读参考，严禁修改 `cankaoproject/`):**
- `nexus-mcp/docs/research/mcp-agent-info-ergonomics.md`（§二 P2-1、§五 #5）
- `cankaoproject/opencode/packages/core/src/tool/plugin/read.ts`（`canonical()` 归一化与 `alternatePath` 单文件唯一静默恢复）
- `cankaoproject/opencode/packages/core/src/tool/read-filesystem.ts`（文件/目录模式边界处理）
