# 0022. 收窄内置审批表中的删除拦截边界，放行工作区内普通单/多文件删除

Status: accepted
日期：2026-12-21

## 背景

此前**内置审批表**将 `rm`、`del`/`erase`、`Remove-Item`/`ri`、`rmdir`/`rd`、`unlink`/`shred` 的全部调用均判定为 `Ask`，连工作区内删除单个临时文件（如 `.scratch/` 下的测试产物）也会触发**审批小窗**。由于 `write` 工具本身已具备覆盖单文件的能力，拦截工作区内普通字面路径删除既造成心智割裂，也在等待审批期间易触发云端**连接器**侧的短时 RPC 超时。

## 决策

1. **按破坏半径分级放行普通删除**：
   - 在跨平台与跨 Shell 间保持统一口径：不带递归标记且全部目标参数均为当前工作区内明确字面相对路径（允许 `./` 前缀与多个明确文件名）的 `rm`、`del`/`erase`、`Remove-Item`/`ri`、`unlink` 以及仅删空目录的 `rmdir`/`rd`，不再命中**内置审批表**，直接放行。
   - 保留以下高危删除场景在**内置审批表**中，继续触发**审批小窗**并按风险语义隔离 30 分钟放行缓存键（`grant_key`），多特征并存时严格按 **递归 > 越界/动态 > 批量** 归类：
     - **递归删除**：`rm -r`/`-rf`（`builtin:rm_rf`）、`rmdir /s`/`rd /s`（`builtin:rmdir_recursive`）、`del /s`/`erase /s`（含 `-s`、`/s/...` 及黏连开关如 `/sq`，`builtin:del_recursive`）、`Remove-Item -Recurse`（`builtin:remove_item_recursive`）。
     - **批量扫删**：含通配符参数（`*`/`?`/`[`）或非 `pwsh` 下未引号花括号展开（`{a,b}`、`{1..n}`）的删除、`Remove-Item`/`ri` 携带 `-Include`/`-Exclude`/`-Filter`、`find -delete`（`builtin:find_delete`），以及经 `xargs` / `find -exec`（含 `-execdir`/`-ok`/`-okdir` 及内部 wrapper/嵌套子 Shell）穿透展开的删除（`builtin:batch_delete`）。
     - **越界或动态路径删除**：参数含 `..` 路径段、POSIX 根路径 `/`、Windows 盘符根路径 `\`、家目录 `~`、Windows 盘符（含 `C:\...`、`D:/...`、`C:foo`）或 UNC 路径 `\\`/`//`，或含变量/命令替换（`$var`、`%VAR%`、反引号、`$(...)` 等无法静态确认在工作区内的路径），以及 `Remove-Item`/`ri` 遇无法识别且可能吞并路径值的开关（`builtin:outside_delete`）。
     - **粉碎覆写**：`shred`（`builtin:shred`）。
2. **保持策略分层不变**：**白名单**（`commandPolicy.allow`）仅负责准入判定，不绕过**内置审批表**；若用户仍希望对普通 `rm` 弹**审批小窗**，可通过自定义 `commandPolicy.ask`（如 `rm *`）显式收紧。

## Considered Options

- **仅对 `.scratch/` / `tmp/` 做路径白名单豁免**：被否决。路径特判难以覆盖不同项目的临时文件与构建产物命名，且无法消除与 `write` 单文件破坏面不对称的问题。
- **允许 `commandPolicy.allow` 绕过内置审批表**：被否决。用户配置宽泛白名单（如 `git *`）时会无意冲掉 `git reset --hard`、`git push --force` 等核心审批防线。

## Consequences

- 放行工作区内普通字面单文件删除后，误删未受 Git 跟踪的单个本地文件（如 `.env`）不再由**内置审批表**触发**审批小窗**兜底；已跟踪文件可通过 Git 恢复，敏感文件保护可通过自定义 `commandPolicy.ask` / `deny` 配置。
- **面板**高级设置页文案与 `command_policy` 契约测试需同步更新，避免继续宣称拦截普通 `rm`/`del`。
