# 0024. 复合目标句柄子代理无状态归属（补充 ADR-0021 / ADR-0023）

Status: accepted
日期：2026-12-22
补充：ADR-0021 决策 1、ADR-0023（不改变 ADR-0021 决策 3 命令策略与工具注解规则）

## 背景

云端**连接器**（如 Gemini 网页版）的 MCP 传输层采用无状态后端连接池。实测 5 波共 12 个后台子代理、390 次工具调用表明：

1. 主对话与子代理各自拥有物理隔离的 `Mcp-Session-Id` 连接池（主子 `sid` 交集为 0），但单个子代理在同一轮并发调用多个只读工具（`read` / `glob` / `grep` / `bash`）时，云端会并发发送 `initialize` 新建 3~6 条独立**会话**（`Mcp-Session-Id`）。
2. 现有子代理归属依赖子代理首轮单次调用 `target_bind(is_subagent: true, agent_role: ...)`，仅能标记第 1 条连接（实测仅覆盖约 25%~30% 的连接与调用）；其余并发新连接因已通过显式 `target_id` 直接执行工具而从未调用 `target_bind`，在 `sessions` 表中缺少子代理元数据，进而被**面板**聚类逻辑当作主对话漂移连接并入主会话泳道。
3. 与此同时，受 `ADR-0021` JSON Schema `required` 约束，子代理在全部 390 次调用中对 `target_id` 的携带率为 100%，且 `validate_target_id` 限定合法**工作目标** ID 仅含字母、数字与 `._-`（外加保留字 `default`），字符 `#` 与所有合法目标 ID 天然互斥。

## 决策

1. **支持复合目标能力句柄语法 `<base_target>#<subagent_scope>`**：
   - 在所有接受 `target_id`（含 `file_transfer` 的 `src_target_id` / `dst_target_id` 与 `target_bind` 的 `target_id`）的内置工具入口，允许在基础**工作目标** ID（已配置的命名目标 ID 或保留字 `default`）后按首个 `#` 附加 `<subagent_scope>` 片段：
     - 标准形态：`<base_target>#<role>`（如 `"prj_l7nbzmpk#Spec-1"`、`"default#Standards-1"`，`<role>` 内允许包含空格、中文、额外 `#` 与 `/`）；
     - 显式父**会话**锚定形态：`<base_target>#c_<16..32 lower hex>/<role>` 或 `<base_target>#sid:<8..64 non-space>/<role>`，供多主窗口同时操作时无歧义绑定父**会话**。
   - `<base_target>` 与剥离可选父锚点前缀后的 `<role>` 均须拒绝控制字符（将 `\r`/`\n`/`\t` 拒绝或视作非法控制字符）且 `trim()` 后非空；凡 `#` 任一侧为空、纯空白、含控制字符、显式父锚点 `/` 后 `<role>` 为空，或 `file_transfer` 的 `src_target_id` 与 `dst_target_id` 同时携带不相等的 `#<subagent_scope>` 时，均直接返回 `isError: true` 参数错误，不静默降级、不污染当前**会话**状态。
2. **主控入口单点剥离，下游与持久化保持纯净目标口径**：
   - 在统一目标解析入口与 `mcp.rs` `start_call` 的 `initial_tid` 预提取阶段同步调用复合句柄校验并剥离 `#<subagent_scope>`（`initial_tid` 仅在句柄语法合法且 `<base_target>` 命中已配置的 `config.targets` 时填入规范目标 ID；当句柄语法非法、`<base_target>` 未知或命中保留字 `default` 时置 `None`，省略参数时才回退 `session.get_target()`，确保任何报错早退且 `eff_tid == None` 时 `tool_calls.target_id` 既无 `#` 残留也不写入未知目标名），仅使用纯净 `<base_target>` 执行**沙箱根**验根、**工作节点**路由、`requireTargetBinding` 校验以及 `history.db`（`sessions.target_id`、`tool_calls.target_id`）存储归一化（`"default#..."` 仍按 `ADR-0023` 归一化为 `NULL`），**执行层**与前端工作区目录树无需感知 `#` 后缀。
3. **跨连接池单锁原子首触打标、父会话关联与冷热路径一致重放**：
   - 当工具调用携带有效 `#<subagent_scope>` 且 `<base_target>` 通过目标路由校验时（不受工具自身业务错误 `is_tool_err` 阻断，在自动摘要标题合成前执行；`file_transfer` 单端或双端同范围携带 `#` 时目标绑定优先取非 `default` 的 `dst_target_id`，其次非 `default` 的 `src_target_id`），若当前**会话**未显式声明为主**会话**（`is_subagent != Some(false)` 且无主窗口独立 `web_chat_id` 与显式非自动 `web_title`），由 `SessionRegistry` 在**单次锁临界区内原子完成**：将未绑定**会话**的 `target_id` 设为非 `default` 的 `<base_target>`、写入 `is_subagent = true` 与经 `MAX_AGENT_ROLE_CHARS` 截断后的 `agent_role`，并在 `parent_session_id` 为空时**优先按显式父锚点**匹配非子代理**会话**（`c_<hex>` 匹配 `web_chat_id`、`sid:<prefix>` 匹配非自身 `session_id` 前缀，同 `<base_target>` 优先，未命中同目标非子代理主**会话**时允许跨目标匹配显式指定的父窗口以支持跨目标派发），仅在未提供显式父锚点或未命中任何候选时回退执行 `auto_crystallize_parent_locked`，从而同时抑制自动摘要标题生成并杜绝分步加锁导致的推测父**会话**提前抢锁。
   - `history.db` 冷路径保持职责正交：`apply_target_bind_call` 继续仅重放成功的 `target_bind`（`is_error = 0 AND status != 'error'`，供 `extract_target_bind_metadata`、`backfill_orphan_sessions_in_tx` 与仅回填 `target_id` 的 `backfill_unbound_session_targets_in_tx` 共用）并剥离其 `#<subagent_scope>`；对于仍缺子代理元数据的**会话**，由 `extract_target_bind_metadata`、`backfill_orphan_sessions_in_tx` 及新增独立启动回填步骤 `backfill_scoped_subagent_sessions_in_tx`（不限定 `sessions.target_id IS NULL`，仅筛选 `is_subagent IS NULL AND agent_role IS NULL` 且无主窗口 `web_chat_id` 的**会话**）统一按 `tool != 'target_bind' AND ((is_error = 0 AND status != 'error') OR (target_id IS NOT NULL AND TRIM(target_id) != ''))` 扫描 `tool_calls.args_blob` 恢复 `is_subagent = 1` 与 `agent_role`（利用已验目标非空不变量自动排除未知目标与被 `requireTargetBinding` 拒绝的 `"default#..."` 报错记录）；`MCP_SERVER_INSTRUCTIONS`、工具 `target_id` 系列参数说明与 `target_bind` 子代理回执同步引导 `#<角色名>` 用法。

## Considered Options

- **为全部 11 个内置工具新增可选 `agent_role` Schema 字段**：被否决。既增加常规单代理对话的 Schema 体积，又因可选字段不受结构化解码 `required` 强约束，轻量级子代理模型在多轮检索中漏传一次就会重新漏回主会话。
- **服务端按主会话空闲时间窗猜测子代理归属**：被否决。当同一**工作目标**并发运行 2~4 个子代理时，服务端无法从时间戳区分新连接属于哪个子代理角色，且主子并发操作时会产生误判。
- **要求子代理单轮仅串行调用 1 个工具**：被否决。会成倍拉长只读审查与调研耗时，且云端切换后端 worker 时仍会丢失标记。

## Consequences

- 主会话派发子代理时直接下发 `target_id: "<target>#<Role>"` 即可省去子代理首轮单独调用 `target_bind` 的握手回合，同时让前端既有按 `agentRole` 聚合多 `sid` 的泳道逻辑 100% 捕获并发调用。
- `validate_target_id` 既有字符白名单（`[A-Za-z0-9._-]+`）成为复合句柄无歧义切分的前置不变量，后续不得放宽允许 `#` 进入自定义**工作目标** ID。
