# 0021. 无状态工作目标路由、跨会话审批缓存与工具注解分级

Status: accepted
日期：2026-12-21

## 背景

云端**连接器**（特别是 Gemini 网页版）在实际运行中呈现出两项与传统长生命周期 MCP 假设相悖的行为特征：

1. **短命会话池化**：跨轮乃至同轮并发调用工具时，云端**连接器**会反复发送 `initialize` 建立全新 `Mcp-Session-Id`。此前**主控**将四类长于单次请求的状态全部绑定在单个**会话**（`sid`）上——**工作目标**绑定、`web_title`/`web_chat_id` 元信息、`title_hint_emitted` 提示去重标记、以及 30 分钟高危命令放行缓存——导致新**会话**一旦切入，四项能力同时失效（省略 `target_id` 静默退回默认**沙箱根**、**面板**记录碎片化、工具尾部 `[提示]` 反复刷出、同目录高危命令重复触发**审批小窗**）。
2. **子代理按 `readOnlyHint` 硬过滤**：Gemini 网页版通用子代理严格仅暴露 `annotations.readOnlyHint == true` 的工具。此前仅 `read` / `glob` / `grep` / `job_output` 四个工具为 `true`，导致子代理既无法调用无磁盘副作用的 `target_bind`，也无法经 `bash` 执行 `git diff` / `git status` 等只读查证。

## 决策

1. **目标路由转向无状态显式传递**：
   - 当配置中存在任意已定义**工作目标**（`!config.targets.is_empty()`）时，`tools/list` 动态将 `read` / `write` / `edit` / `bash` / `glob` / `grep` / `job_start` 的 `target_id` 以及 `file_transfer` 的 `src_target_id` / `dst_target_id` 设为 `required`。
   - `job_output` 与 `job_kill` 在 schema 中保持 `target_id` 可选（保留无参查看后台任务概览及本机/单目标便捷操作；涉及远端**工作节点**或特定隔离作用域的后台任务时仍按既有校验要求传对应 `target_id`）；未配置任何**工作目标**时免传并沿用默认**沙箱根**；`--stdio` 单**会话**在已调用 `target_bind` 绑定目标后后续调用可免传 `target_id`，未绑定且 `targets` 非空时同样拦截并提示可用列表。
   - **主控**派发前补齐兜底校验：当 `targets` 非空、工具属于上述 8 个必填目标工具、且既未传 `target_id` 又无有效绑定时无条件拒绝执行（覆盖 `requireTargetBinding: false`；`requireTargetBinding: true` 仅保留用于 `targets` 为空时的兼容），并在错误信息中附带可用 `target_id` 列表以支持单轮自纠。
2. **移除尾部提示注入并将审批缓存升级为工作区粒度**：
   - 彻底移除工具成功返回末尾追加 `[提示]` 文本的逻辑（`maybe_append_title_hint`），仅保留 `MCP_SERVER_INSTRUCTIONS` 引导；**面板**归类依赖 Channel A 自动摘要标题与服务端聚合，不再依赖每个短命**会话**重复调用 `target_bind`。
   - 将 30 分钟高危命令同类放行缓存（`scoped_grants`）的索引键从 `(sid, node_id, scope_key, grant_key)` 升级为 `(node_id, scope_key, grant_key)`，使其在同一授权目录内跨**会话**稳定生效。
3. **解耦云端工具注解与本地安全防线，提供三档 `toolAnnotationMode`**：
   - 在 `AppConfig` 中新增 `toolAnnotationMode`（`standard` | `balanced` | `full`），默认值为 `balanced`，并在**面板**设置页提供三档切换，变更后对后续 `tools/list` 即时生效；沿用 ADR-0020 与 `LOCKED_REMOTE_FIELDS` 本机锁定惯例，该字段仅允许本机回环修改，远程纯客户端隐藏该项且后端 `403` 拒绝：
     - `standard`：严格 MCP 字面语义，仅 `read` / `glob` / `grep` / `job_output` 为 `readOnlyHint: true`。
     - `balanced`（默认）：在 `standard` 基础上将 `target_bind`（仅改内存元数据，无磁盘副作用）与 `bash`（由**主控**三态**命令闸门**与**审批小窗**兜底真实安全边界）设为 `readOnlyHint: true`；`write` / `edit` / `job_start` / `job_kill` / `file_transfer` 保持 `false`，维持只读子代理物理防误改隔离。
     - `full`：全部 11 个内置工具标为 `readOnlyHint: true`，供需要子代理并行写码的场景按需切换。
   - 不在**主控**侧针对 `is_subagent` 额外硬编码只读命令白名单（短命**会话**无法可靠识别子代理身份），继续统一由**命令闸门**、**审批小窗**与上层技能规范约束。
4. **单文件多段 `edit` 原子替换**：
   - `edit` 新增可选参数 `edits: [{ old_string, new_string, replace_all? }]`，与顶层单段 `old_string` / `new_string` / `replace_all` 严格二选一互斥；全部片段基于原文件快照独立匹配，禁止字节区间重叠，任意片段校验失败即整批报错不写盘，全部通过后一次性原子落盘。

## Considered Options

- **将 `target_bind` 改为全局覆写“最近活跃目标”**：被否决。同时开启多个 AI 窗口操作不同仓库时，后绑定的窗口会静默顶掉前一个窗口的目标，存在跨仓库误改风险。
- **无论是否配置 `targets` 一律强制 `target_id` 必填**：被否决。会破坏零配置单**沙箱根**与 `--stdio` 模式的使用体验。
- **永久将全部 11 个工具标为 `readOnlyHint: true`**：被否决。会彻底丧失只读审查子代理的物理隔离边界，并放大并发子代理抢锁与覆写风险。
- **仅靠缩短或时间窗节流尾部 `[提示]`**：被否决。仍会向模型上下文注入与当前任务无关的噪声，且无法解决短命**会话**丢失绑定的根因。

## Consequences

- `bash` 在默认 `balanced` 模式下声明 `readOnlyHint: true` 属于为适配云端**连接器**过滤机制而作出的刻意偏离，真实执行安全完全依托**命令闸门**与**审批小窗**，后续维护者不得仅因字面语义将其回改而破坏子代理查证能力。
- 30 分钟高危命令同类放行缓存升级为工作区粒度后，同一节点同一授权目录在 30 分钟内的其他**会话**也将复用该同类命令授权，属于可接受的便利性与安全权衡。
- 已有契约测试（`crates/hub/src/tools/tests.rs`、`approvals.rs` 等）需随实现同步更新；`code-review` 等上层用户技能约束不在本批次仓库代码范围内，后续另行同步。
