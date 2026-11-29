# 01: `read` 文件容错与元数据置顶（BOM 剥离、NUL 拦截、越界回退与超大单行摘录）

**What to build:** 升级 `read` 工具的文件读取路径，在**执行层**实现 NUL 字节二进制拦截、文件头单个 UTF-8 BOM 剥离、正 `offset` 超出文件末尾自动回退读末尾最多 100 行，以及仅在单行自身超过 `maxOutputBytes` 时触发的 2,000 字符摘录（中间行停在上一行引导 `offset=N`，首行受 2,000 字符与 `maxOutputBytes` 双上限钳制并引导 `offset=N+1`，普通长行保持完整）；在**协议层**按需透传 `offset`/`limit` 并将所有行范围、回退、摘录与续读提示统一置顶至输出第 1 行。

**Blocked by:** None (可立即开工)

**Status:** done

- [x] **NUL 字节二进制拦截与既有 UTF-8 测试兼容**：读取含 `0x00` 字节的文件（即使其余字节恰好合法 UTF-8）直接返回可读错误（文案明确说明检测到二进制/NUL 字节且仅支持 UTF-8 文本），同步整理 `tests/read-write.test.ts` 与 `crates/executor/src/main_tests.rs` 中原先混有 `0x00` 的非 UTF-8 夹具并补齐独立 NUL 二进制用例。
- [x] **文件头单个 UTF-8 BOM 剥离**：与 `edit` 统一口径，仅剥离文件开头单个前导 `EF BB BF`（`strip_prefix('\u{FEFF}')`）；正文中间行内出现的 `\uFEFF` 保持原样；覆盖纯 3 字节 BOM 空文件（0 行）与 `\uFEFF\nfoo`（行号与 `edit` 对齐）边界用例。
- [x] **越界正 `offset` 自动回退**：非空文件传入 `offset > total_lines` 时，自动回退读取末尾 `min(limit, 100)` 行（总行数不足时从第 1 行读至末尾），并在输出头部注明总行数与越界回退说明；空文件（0 行）保持空文件提示（**协议层**透传可选 `offset`，显式 `offset > 1` 时注明超尾）；同步更新 `main_tests.rs` 中原断言 `offset=99` 返回空的用例。
- [x] **超大单行智能摘录（普通长行不截断 + 双上限钳制）**：普通长行（如 5,000 字符且未超 `maxOutputBytes`）完整返回，不破坏后续 `edit` 匹配；当单行自身超过 `maxOutputBytes` 时，位于本页中间行则停在上一行并提示用 `offset=N` 单独查看该行，位于本页首行则按 UTF-8 字符边界安全摘录前 2,000 字符并同时钳制在「`maxOutputBytes` 扣除行号前缀后的剩余字节」内，提示单行字节数及 `offset=N+1` 续读；当越界回退与超大单行同时发生时，头部同时保留回退与摘录/续读提示。
- [x] **输出头部元数据置顶**：`read` 返回文本将 `[文件 <path> | 第 <start>-<end> 行，共 <total> 行]` 及回退/摘录/字节上限/续读提示统一置顶于正文第 1 行，不再仅放于尾部；同步更新 `tests/read-write.test.ts` 中既有单行超限与尾部提示断言。
- [x] **测试与本地质量门全绿**：Rust 单测与 MCP 客户端端到端测试覆盖上述全部场景，`npm run build`、`npm run lint:rs`、`npm run test:rs` 与 `npm run test:vitest` 全绿。

## Comments

- **NUL 字节二进制拦截与既有 UTF-8 测试兼容**：
  - `crates/executor/src/main_tests.rs`: `read_op_rejects_nul_binary_even_if_valid_utf8`、`read_op_rejects_non_utf8_with_readable_error`
  - `tests/read-write.test.ts`: `read 自动剥离文件头单个 UTF-8 BOM 并拦截含 NUL 字节的二进制文件与非 UTF-8 文件`
- **文件头单个 UTF-8 BOM 剥离**：
  - `crates/executor/src/main_tests.rs`: `read_op_strips_single_leading_utf8_bom_and_keeps_inner_bom`（覆盖首行 BOM、第 2 行行内 BOM、纯 3 字节 BOM 空文件及 `\uFEFF\nfoo`）
  - `tests/read-write.test.ts`: `read 自动剥离文件头单个 UTF-8 BOM 并拦截含 NUL 字节的二进制文件与非 UTF-8 文件`
- **越界正 `offset` 自动回退**：
  - `crates/executor/src/main_tests.rs`: `read_op_offset_beyond_eof_falls_back_to_tail_lines`
  - `tests/read-write.test.ts`: `offset 超出文件末尾时自动回退读取末尾最多 100 行并在头部标注，空文件提示空文件`
- **超大单行智能摘录（普通长行不截断 + 双上限钳制）**：
  - `crates/executor/src/main_tests.rs`: `read_op_oversized_single_line_excerpt_and_normal_long_line`（含普通 5,000 字符长行、中间行停在上一行、首行 2,000 字符 + `max_output_bytes` 双上限多字节安全摘录、越界回退叠加超大单行）
  - `tests/read-write.test.ts`: `普通长行完整返回；单行超字节上限时中间行停在上一行，首行摘录前 2000 字符并在头部引导续读`
- **输出头部元数据置顶**：
  - `tests/read-write.test.ts`: `offset 超出文件末尾时自动回退读取末尾最多 100 行并在头部标注，空文件提示空文件`、`单次读取行数有上限，超限时在头部提示用 offset 继续`、`普通长行完整返回；单行超字节上限时中间行停在上一行，首行摘录前 2000 字符并在头部引导续读`
- **本地质量门**：`npm run build`、`npm run lint:rs`、`npm run test:rs`（134 + 6 + 1 + 3 全绿）与 `npm run test:vitest`（19 文件 228 用例全绿）均通过。
