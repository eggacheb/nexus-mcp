# 0024. 复合目标句柄子代理无状态归属（补充 ADR-0021 / ADR-0023）

Status: accepted
日期：2026-12-22
补充：ADR-0021 决策 1、ADR-0023

## 背景

云端**连接器**（如 Gemini 网页版）的 MCP 传输层采用无状态后端连接池。实测 5 波共 12 个后台子代理、390 次工具调用表明：

1. 主对话与子代理各自拥有物理隔离的 `Mcp-Session-Id` 连接池（主子 `sid` 交集为 0），但单个子代理在同一轮并发调用多个只读工具（`read` / `glob` / `grep` / `bash`）时，云端会并发发送 `initialize` 新建 3~6 条独立**会话**（`Mcp-Session-Id`）。
2. 现有子代理归属依赖子代理首轮单次调用 `target_bind(is_subagent: true, agent_role: ...)`，仅能标记第 1 条连接（实测仅覆盖约 25%~30% 的连接与调用）；其余并发新连接因已通过显式 `target_id` 直接执行工具而从未调用 `target_bind`，在 `sessions` 表中缺少子代理元数据，进而被**面板**聚类逻辑当作主对话漂移连接并入主会话泳道。
3. 与此同时，受 `ADR-0021` JSON Schema `required` 约束，子代理在全部 390 次调用中对 `target_id` 的携带率为 100%，且 `validate_target_id` 限定合法**工作目标** ID 仅含字母、数字与 `._-`（外加保留字 `default`），字符 `#` 与所有合法目标 ID 天然互斥。

## 决策

1. **支持复合目标能力句柄语法 `<base_target>#<subagent_scope>`**：
   - 在所有接受 `target_id`（含 `file_transfer` 的 `src_target_id` / `dst_target_id` 与 `target_bind` 的 `target_id`）的内置工具入口，允许在基础**工作目标** ID（已配置的命名目标 ID 或保留字 `default`）后附加 `#<subagent_scope>` 片段：
     - 标准形态：`<base_target>#<role>`（如 `"prj_l7nbzmpk#Spec-1"`、`"default#Standards-1"`，`<role>` 内允许包含空格、中文与 `/`）；
     - 显式父窗口锚定形态：`<base_target>#c_<16..32hex>/<role>` 或 `<base_target>#sid:<8..64chars>/<role>`，供多主窗口同时操作同一**工作目标**时无歧义绑定父对话。
   - `#` 两侧任一为空（如 `"#Spec-1"` 或 `"prj_l7nbzmpk#"`）时直接返回明确参数错误，不静默降级。
2. **主控入口单点剥离，下游与持久化保持纯净目标口径**：
   - 在统一目标解析入口剥离 `#<subagent_scope>`，仅使用 `<base_target>` 执行**沙箱根**验根、**工作节点**路由、`requireTargetBinding` 校验以及 `history.db`（`sessions.target_id`、`tool_calls.target_id`）存储归一化（`"default#..."` 仍按 `ADR-0023` 归一化为 `NULL`），**执行层**与前端工作区目录树无需感知 `#` 后缀。
3. **跨连接池首触自动打标与父会话关联**：
   - 当工具调用携带有效 `#<subagent_scope>` 且 `<base_target>` 通过目标路由校验时（无论该次工具本身返回成功或业务错误），若当前**会话**未显式声明为主会话（`is_subagent != Some(false)` 且无主窗口独立 `web_chat_id`），**主控**自动将该 `Mcp-Session-Id` 绑定至 `<base_target>`（非 `default` 时）、写入 `is_subagent = true` 与清洗截断后的 `agent_role`，优先按显式父锚点匹配同目标下的主会话写入 `parent_session_id`（无显式父锚点时按已解析出的 `<base_target>` 执行 `auto_crystallize_parent_locked`），并抑制自动生成非子代理摘要标题。
   - `history.db` 的 `target_bind` 参数重放与启动回填同步剥离 `#<subagent_scope>` 并提取子代理角色，保持冷热路径行为一致；`MCP_SERVER_INSTRUCTIONS`、工具 `target_id` 参数说明与 `target_bind` 子代理回执同步引导 `#<角色名>` 用法。

## Considered Options

- **为全部 11 个内置工具新增可选 `agent_role` Schema 字段**：被否决。既增加常规单代理对话的 Schema 体积，又因可选字段不受结构化解码 `required` 强约束，轻量级子代理模型在多轮检索中漏传一次就会重新漏回主会话。
- **服务端按主会话空闲时间窗猜测子代理归属**：被否决。当同一**工作目标**并发运行 2~4 个子代理时，服务端无法从时间戳区分新连接属于哪个子代理角色，且主子并发操作时会产生误判。
- **要求子代理单轮仅串行调用 1 个工具**：被否决。会成倍拉长只读审查与调研耗时，且云端切换后端 worker 时仍会丢失标记。

## Consequences

- 主会话派发子代理时直接下发 `target_id: "<target>#<Role>"` 即可省去子代理首轮单独调用 `target_bind` 的握手回合，同时让前端既有按 `agentRole` 聚合多 `sid` 的泳道逻辑 100% 捕获并发调用。
- `validate_target_id` 既有字符白名单（`[A-Za-z0-9._-]+`）成为复合句柄无歧义切分的前置不变量，后续不得放宽允许 `#` 进入自定义**工作目标** ID。
