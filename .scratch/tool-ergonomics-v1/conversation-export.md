# 工具体验升级 v1 规划对话导出（Conversation Export）

> 导出时间：2026-11-29
> 用途：供后续新会话在怀疑 `spec.md` 或任务票中某条结论被概括得不准时回溯查证。

## 1. 实测与调研依据

- **线上云端 MCP 超时实测（2026-11-29 07:04:35Z–07:05:41Z）**：
  - 在当前 Gemini ↔ Cloudflare Tunnel ↔ `nexus-mcp` 链路并发实测 4 条 `bash`：
    - `sleep 50`：`ms=50238` → 云端成功
    - `sleep 55`：`ms=55195` → 云端成功
    - `sleep 58`：`ms=58215` → 云端成功
    - `sleep 65`：`ms=65251`（本机 `exit=0` 正常跑完）→ 云端报 `DEADLINE_EXCEEDED: MCP request timed out`
  - 结合一手调研（`docs/research/mcp-60s-timeout-root-cause.md`）：Cloudflare 边缘代理超时为 125s（HTTP `524`）、`cloudflared` 无 60s 请求超时；60s 硬超时来自云端 MCP 客户端/网关（Gemini、Claude、ChatGPT 与 TS SDK 默认均 ~60s），且 SSE 心跳 / `notifications/progress` 无法重置云端 60s 计时。
- **跨盘符 `npm` 根因现场复现与验证**：
  - `D:\code\Nexus\nexus-mcp` 下直接跑 `npm --version` 报 `Cannot find module 'D:\c\...\npm-cli.js'`（因 `crates/executor/src/main.rs:188` 硬编码 `MSYS_NO_PATHCONV=1`）；
  - 仅执行 `env -u MSYS_NO_PATHCONV npm --version` 立刻返回 `11.6.2`（`exit_code: 0`）。
- **参考仓拉取与全工具源码级调研（`docs/research/tool-ergonomics-opencode-vs-codex.md`）**：
  - 拉取 `cankaoproject/opencode`（`edacc868 → 4679fea0`）与 `cankaoproject/codex`（`ddfaef91 → 8b2a4a40`）最新提交后：
    - `opencode` 新增 `grep` 超长行以 `submatches[0].start` 为中心的 2,000 字符居中窗口（`a386d7f6`）、同行多匹配计数（`f3a34aab`）、50 KB 整条边界字节上限（`d63a39e2`）、撤销普通行 2,000 字符 `read` 截断（`816d7774`）、小元数据置顶（`5756d59a`）、明确 `killed` 终止原因（`dcb24c74`）、Windows `C:sub` 盘符相对路径拦截（`c4d994d7`）。
    - `codex` 新增 Windows `pwsh -Command` 原生非零退出码透传修复（`653def34`），且 `unified_exec` 默认注入 `PAGER=cat`/`GIT_PAGER=cat`/`GH_PAGER=cat`/`TERM=dumb`/`COLORTERM=""`。

## 2. 用户拍板决策（`@grill-with-docs`）

1. **分期边界**：采用「v1 / v2 两期拆分」——本期 v1 聚焦 `bash`/`job_*`、`grep`、`write` 新建覆盖与 BOM 保留、以及**沙箱根**拦截 Windows `C:sub` 盘符相对路径；`read` 与 `edit` 的智能容错升级留作 v2。
2. **`bash` 默认超时与转后台**：默认超时从 120s 降为 **45s**（抢在云端 60s 硬超时前），到期默认自动转入**后台任务**返回 `job_id` 与已有输出；提供可选 `kill_on_timeout: true`；保留 `timeout_ms` 与 `config.json` 的 `defaultTimeoutMs` 覆写。
3. **大输出落盘位置与回查方式**：落盘在**沙箱根**外的配置同级 `logs/outputs/`（绝不污染仓库 `git status`，也不破沙箱红线）；单条硬上限 10 MB，执行器启动时清理超 24 小时或超 50 份旧文件；`bash` 截断保留头尾各半预览并登记只读 `job_id` 复用 `job_output(job_id, offset)` 翻看，`job_start` 共用同一套落盘实现。
4. **去掉 `MSYS_NO_PATHCONV=1`**：直接彻底移除，不在 `config.json` 额外加开关。
5. **领域文档与测试缝隙**：已更新 `GLOSSARY.md`（**后台任务**）并写入 `docs/adr/0013-bash-background-promotion-and-output-spilling.md`；用户确认 2 条测试缝隙（主缝隙 MCP 客户端端到端 + Rust 执行层单元测试缝隙）。
