# 01: Windows Shell 环境加固（移除 `MSYS_NO_PATHCONV=1`、`pwsh` 退出码透传、防分页器假死与动态工具描述）

**What to build:** 修复 Windows 下 `git-bash` 与 `pwsh` 的高频环境摩擦：移除 `git-bash` 硬编码的 `MSYS_NO_PATHCONV=1` 使跨盘符 `npm` 开箱即用；为 `pwsh -Command` 补齐原生非零退出码透传（豁免含命名块的脚本）；统一注入防交互分页器假死环境变量；让 `bash` / `job_start` 工具描述安全动态反映当前生效的 Shell。

**Blocked by:** None (可立即开工)

**Status:** done

- [x] **执行层** `build_shell_command` 的 `git-bash` 分支移除 `MSYS_NO_PATHCONV=1`（保留 `LANG=zh_CN.UTF-8`、`LC_ALL=C.UTF-8` 与 `NO_COLOR=1`），并核查既有测试不受移除影响。
- [x] `pwsh` 分支在 `-Command` 包装尾部追加 `if ($?) { exit 0 }; if ($LASTEXITCODE) { exit $LASTEXITCODE }; exit 1`；拼接前跳过前导注释（`#` / `<# ... #>`）与 `param`/`using`/`[...]` 声明，若检测到顶层命名块（`begin`/`process`/`end`/`clean`/`dynamicparam` 后接 `{`）则跳过尾缀透传原脚本。
- [x] 所有 shell 命令统一注入 `PAGER=cat`、`GIT_PAGER=cat`、`GH_PAGER=cat`、`TERM=dumb`、`COLORTERM=""`。
- [x] **协议层**注册 `bash` 与 `job_start` 工具时，仅凭 `config.shell` 安全推断当前 Shell（`git-bash` 或 `pwsh`）并动态写入工具描述，不调用会因缺失 Git Bash 而抛错的 `resolveShell()`（确保不阻断非 shell 工具注册，且保持 `TOOL_SUMMARY` 工具名一致）。
- [x] 同步更新 `AGENTS.md` 中关于 `MSYS_NO_PATHCONV=1` 与 `npm.cmd` 的旧说明。
- [x] 补齐主缝隙端到端测试（验证未注入 `MSYS_NO_PATHCONV`、`pwsh` 透传非零退出码如 `2` 且命名块脚本可执行、分页器/终端环境变量存在、动态工具描述含当前 Shell 且缺 Git Bash 不阻断其他工具）及 Rust 命名块检测边界单测，全量测试通过。

## Comments

- 2026-11-29 验收对应测试：
  - 移除 `MSYS_NO_PATHCONV=1` 与统一注入 `PAGER`/`GIT_PAGER`/`GH_PAGER`/`TERM`/`COLORTERM`：`tests/bash.test.ts` > `bash 工具 > Git Bash 环境变量按约定设置：不注入 MSYS_NO_PATHCONV，注入防分页器与终端变量`
  - `pwsh` 退出码透传、命名块脚本与分页器变量：`tests/bash.test.ts` > `shell 配置校验 > shell 为 pwsh 时命令经 PowerShell 7 执行且中文不乱码、透传非零退出码且支持命名块`
  - `pwsh` 命名块检测与包装边界单测：`crates/executor/src/main_tests.rs` > `tests::pwsh_named_block_detection_and_wrapping`
  - 动态工具描述（`git-bash`/`pwsh`）与缺 Git Bash 不阻断注册：`tests/bash.test.ts` > `shell 配置校验 > 动态工具描述含当前 Shell，且缺 Git Bash 时注册工具不阻断非 shell 工具`
  - `AGENTS.md` 已同步移除 `MSYS_NO_PATHCONV=1` 与 `npm.cmd` 旧说明。
