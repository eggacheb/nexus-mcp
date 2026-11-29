# 04: `grep` 全面强化（`context` 0–10、超长行居中窗口、多匹配计数、50 KB 字节上限、`literal` 与分组输出）

**What to build:** 升级 `grep` 工具在真实大仓、压缩文件与特殊符号搜索场景下的可用性与省 token 表现：放宽上下文行数上限到 10、支持字面量搜索、超长行以首个匹配点居中截断并提示同行多匹配数、增加 50 KB 整条边界字节上限、按文件分组输出，并保留 `--no-config` 与 `--` 参数隔离。

**Blocked by:** None (可立即开工)

**Status:** done

- [x] `grep` 的 `context` 参数范围从 `0–5` 放宽至 `0–10`；新增可选 `literal: boolean`（默认 `false`，为 `true` 时传 `--fixed-strings` 给 `rg`）；同步更新 `AGENTS.md` 中的 `grep context` 上限说明。
- [x] 保留 `grep_search.rs` 已内置的 `--no-config` 与 `--` 参数隔离，并补齐以 `-` 开头 `pattern` 的回归测试。
- [x] 超长行（超过 2,000 字符）改为以 `submatches[0].start` 为中心的 **2,000 字符居中窗口**（严守 UTF-8 字符边界，两端按需补 `...`）；`GrepMatch` 增补单行子匹配计数字段，当超长行单行子匹配数 ≥2 时，在行号旁追加 `(N matches, showing the first)`（达单行子匹配上限 100 时标 `100+`）。
- [x] 除既有 100 条匹配上限外，叠加 **50 KB 整条边界字节上限**，超预算时停在完整匹配边界并在输出中给出截断提示。
- [x] `grep` 输出改为按文件分组格式（单文件头下展示匹配行与上下文行），减少重复完整路径 token 占用；同步更新既有 `tests/glob-grep.test.ts` 中对旧输出格式的断言。
- [x] 补齐主缝隙端到端测试（`context=10`、超长行第 5000+ 字符处居中窗口、同行多匹配计数、50 KB 整条边界截断、`literal: true` 搜正则元字符、按文件分组输出、`-pattern` 搜索）及 Rust 多字节中文 UTF-8 居中窗口边界单测，全量测试通过。

## Comments

- 2026-11-29 验收对应测试：
  - `context` 放宽至 0–10 与按文件分组输出：`tests/glob-grep.test.ts` > `glob/grep 工具 > grep 支持 context 最大 10 行（按文件分组、上下文行用 line- 标记）`、`grep 返回按文件分组的匹配行内容`、`结果数量超限时截断并说明还有更多`
  - 超长行居中窗口与同行多匹配计数（含 `100+` 上限）：`tests/glob-grep.test.ts` > `glob/grep 工具 > grep 超长行居中窗口展示第 5000+ 字符处命中，并标注同行多匹配数（含 100+ 上限）`
  - 多字节中文 UTF-8 居中窗口边界单测：`crates/executor/src/grep_search.rs` > `grep_search::tests::centered_window_preserves_multibyte_chinese_utf8_boundaries`
  - 50 KB 整条边界字节上限：`tests/glob-grep.test.ts` > `glob/grep 工具 > grep 叠加 50 KB 整条边界字节上限，截断在完整匹配行且不撑爆上下文`
  - `literal: true` 字面量搜索与 `-` 开头 `pattern` 隔离：`tests/glob-grep.test.ts` > `glob/grep 工具 > grep 支持 literal: true 字面量搜索与以 - 开头的 pattern 隔离`
  - `AGENTS.md` 已同步更新 `grep context` 上限与 `literal` 说明。
