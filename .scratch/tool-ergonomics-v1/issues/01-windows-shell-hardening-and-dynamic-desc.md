# 01: Windows Shell 环境加固（移除 `MSYS_NO_PATHCONV=1`、`pwsh` 退出码透传、防分页器假死与动态工具描述）

**What to build:** 修复 Windows 下 `git-bash` 与 `pwsh` 的高频环境摩擦：移除 `git-bash` 硬编码的 `MSYS_NO_PATHCONV=1` 使跨盘符 `npm` 开箱即用；为 `pwsh -Command` 补齐原生非零退出码透传（豁免含命名块的脚本）；统一注入防交互分页器假死环境变量；让 `bash` / `job_start` 工具描述安全动态反映当前生效的 Shell。

**Blocked by:** None (可立即开工)

**Status:** ready-for-agent

- [ ] **执行层** `build_shell_command` 的 `git-bash` 分支移除 `MSYS_NO_PATHCONV=1`（保留 `LANG=zh_CN.UTF-8`、`LC_ALL=C.UTF-8` 与 `NO_COLOR=1`），并核查既有测试不受移除影响。
- [ ] `pwsh` 分支在 `-Command` 包装尾部追加 `if ($?) { exit 0 }; if ($LASTEXITCODE) { exit $LASTEXITCODE }; exit 1`；拼接前跳过前导注释（`#` / `<# ... #>`）与 `param`/`using`/`[...]` 声明，若检测到顶层命名块（`begin`/`process`/`end`/`clean`/`dynamicparam` 后接 `{`）则跳过尾缀透传原脚本。
- [ ] 所有 shell 命令统一注入 `PAGER=cat`、`GIT_PAGER=cat`、`GH_PAGER=cat`、`TERM=dumb`、`COLORTERM=""`。
- [ ] **协议层**注册 `bash` 与 `job_start` 工具时，仅凭 `config.shell` 安全推断当前 Shell（`git-bash` 或 `pwsh`）并动态写入工具描述，不调用会因缺失 Git Bash 而抛错的 `resolveShell()`（确保不阻断非 shell 工具注册，且保持 `TOOL_SUMMARY` 工具名一致）。
- [ ] 同步更新 `AGENTS.md` 中关于 `MSYS_NO_PATHCONV=1` 与 `npm.cmd` 的旧说明。
- [ ] 补齐主缝隙端到端测试（验证未注入 `MSYS_NO_PATHCONV`、`pwsh` 透传非零退出码如 `2` 且命名块脚本可执行、分页器/终端环境变量存在、动态工具描述含当前 Shell 且缺 Git Bash 不阻断其他工具）及 Rust 命名块检测边界单测，全量测试通过。
