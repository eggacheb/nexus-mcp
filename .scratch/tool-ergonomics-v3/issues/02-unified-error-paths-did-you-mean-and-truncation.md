# 02: 报错相对路径统一、全工具路径建议与 4 KB 截断保护

**What to build:** 统一**执行层**所有面向模型的非越界错误为相对**沙箱根**正斜杠路径（仅越界报错保留**沙箱根**绝对路径），为**执行层**与**协议层**全部报错文本增加 `4_096` 字节 UTF-8 中间截断保护，将 `Did you mean` 与缺失父目录提示扩展至 `glob`/`grep`/`bash`/`job_start`，并在**协议层**对 4 个可选目录/起点参数静默清洗字面量 `"null"`/`"undefined"`。

**Blocked by:** None (可立即开工)

**Status:** done

- [x] **执行层**所有非越界错误（文件/目录不存在、类型不符、二进制/非 UTF-8、读写失败、`edit` 未命中/无改动等）统一输出相对**沙箱根**的正斜杠路径；路径越界报错仍保留真实指向与**沙箱根**绝对路径
- [x] `glob`（`path`）、`grep`（`path`）、`bash`（`cwd`）、`job_start`（`cwd`）在目标目录/起点不存在时返回最多 3 条相对正斜杠 `Did you mean` 建议
- [x] 当任意工具的直接父目录不存在时，除 `Did you mean` 外同步点明首个缺失目录与最近存在父目录（均用相对正斜杠路径；上溯硬停在**沙箱根**，且枚举前先对最近存在祖先做 `canonicalize` 验根，越界目录符号链接直接报越界、绝不枚举）
- [x] **协议层**仅对 4 个可选参数（`glob.path`、`grep.path`、`bash.cwd`、`job_start.cwd`）将字面量 `"null"` / `"undefined"`（忽略首尾空白与大小写）静默视为未传（回退到**沙箱根**）；必填 `path` 参数（`read`、`write`、`edit`）不做此回退；不影响 `.strict()` 对未知键的拦截
- [x] 报错文本统一施加 `4_096` 字节 UTF-8 字符边界安全中间截断（保留首尾并使用中文省略标记 `... 已省略 N 字节 ...`，绝不切碎多字节中文，且不截伤常规 `edit` `miss_hint`）；按层分离职责：**执行层**截断自身错误，**协议层**仅截断自身产生的入参/校验错（执行层错误直接透传，不重复截断）
- [x] Rust 单元测试与 MCP 端到端测试（`tests/read-write.test.ts`、`tests/glob-grep.test.ts`、`tests/bash.test.ts`、`tests/jobs.test.ts`）覆盖上述行为并同步更新受影响的既有断言后全绿

## Comments

- **验收清单与测试映射**：
  1. 非越界错误相对正斜杠路径、越界保留绝对路径：`sandbox::tests::non_escape_errors_use_relative_paths_and_all_tools_suggest_with_missing_parent`、`tests/read-write.test.ts`（「read 目标不存在时给出最多 3 条 Did you mean 建议...」「越界路径一律拒绝...」）、`tests/glob-grep.test.ts`、`tests/bash.test.ts`、`tests/jobs.test.ts`。
  2. 全工具 `Did you mean`（`glob`/`grep`/`bash`/`job_start`）：`sandbox::tests::non_escape_errors_use_relative_paths_and_all_tools_suggest_with_missing_parent`、`tests/glob-grep.test.ts`、`tests/bash.test.ts`、`tests/jobs.test.ts`。
  3. 缺失父目录首缺失与最近存在父目录 + 越界软链验根：`sandbox::tests::non_escape_errors_use_relative_paths_and_all_tools_suggest_with_missing_parent`、`tests/read-write.test.ts`、`tests/bash.test.ts`（逃逸目录链接下缺失子目录直接报越界）。
  4. 可选路径字面量 `"null"`/`"undefined"` 清洗（必填 `path` 不回退）：`tests/glob-grep.test.ts`、`tests/bash.test.ts`、`tests/jobs.test.ts`、`tests/read-write.test.ts`。
  5. 4 KB UTF-8 中间截断与双层职责分离：`string::tests::truncate_middle_utf8_preserves_head_tail_and_multibyte_boundaries`、`tests/read-write.test.ts`（`truncateMiddleUtf8` 边界与协议层超长盘符相对路径截断）。
  6. 全绿验证：`cargo test --manifest-path crates/executor/Cargo.toml`（159 passed）与 `vitest --pool=vmThreads`（4 文件 71 passed）。
- **双轴审查结论**：Standards 轴 0 硬违规（3 条低风险坏味道暂缓），Spec 轴 0 缺失/0 边界缺陷（`工作目录 -> 执行目录` 与 `GLOSSARY.md` 对齐予以保留）；首轮通过，无需聚焦复核。

**References (只读参考，严禁修改 `cankaoproject/`):**
- `nexus-mcp/docs/research/mcp-agent-info-ergonomics.md`（§二 P0-3、§四 4.2、§五 #3/#6）
- `cankaoproject/opencode/packages/core/src/tool/plugin/read.ts`（`missingFolder` 首个缺失父目录与最近存在父目录上溯提示）
- `cankaoproject/opencode/packages/core/src/tool/plugin/glob.ts`（可选 `path` 字面 `"null"`/`"undefined"` 清洗）
- `cankaoproject/codex/codex-rs/utils/string/src/truncate.rs`（UTF-8 字符边界安全中间截断）
