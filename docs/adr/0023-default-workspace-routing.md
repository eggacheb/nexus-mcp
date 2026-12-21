# 0023. 默认工作区显式保留目标路由（补充 ADR-0021）

Status: accepted
日期：2026-12-21
补充：ADR-0021 决策 1

## 背景

ADR-0021 规定在配置存在任意命名**工作目标**（`!config.targets.is_empty()`）时，8 个核心文件、搜索与命令工具强制要求 `target_id`（`file_transfer` 为 `src_target_id` / `dst_target_id`），以防止云端**连接器**短命**会话**省略 `target_id` 时静默退回本机默认根目录。

但该实现同时把通往**默认工作区**（`config.root`）的全部显式入口一并封死：传命名目标 ID 会将**沙箱根**收窄到子目录，省略 `target_id` 或 `target_bind(clear: true)` 会被非空强拦拒绝，传 `"default"` 又因不在 `config.targets` 中报错，导致**面板**侧边栏与工具描述仍展示**默认工作区**，核心工具却无法访问其下其他目录。

## 决策

1. **引入保留目标 ID `default`（大小写不敏感）**：
   - 照 `validate_node_id` 保留 `"local"` 的先例，`validate_target_id` 禁止用户新建名为 `"default"`（忽略大小写）的自定义**工作目标**。
   - 在 8 个必填目标工具中显式传入 `target_id: "default"`（以及 `file_transfer` 的 `src_target_id` / `dst_target_id`）时，路由至本机**默认工作区**（`root = config.root`，`node_id = "local"`）；省略 `target_id` 且无有效绑定时仍沿用 ADR-0021 拦截规则，绝不静默回落。
2. **存储与归组保持单一 `NULL` 口径**：
   - 协议入口显式接受 `"default"`，但落库 `tool_calls.target_id`、持久化 `sessions.target_id` 以及**面板**侧边栏归组统一归一化为 `None`（`NULL`），复用现有 `DEFAULT_WORKSPACE_ID`（`"__default__"`）与历史归档逻辑，不引入 `null` / `"default"` 双口径。
3. **`target_bind(target_id: "default")` 与 `requireTargetBinding: true` 语义**：
   - 调用 `target_bind(target_id: "default")` 视为**已显式绑定到默认工作区**（长**会话** / `--stdio` 后续免传 `target_id` 直接走 `config.root`，直到 `clear: true` 才回到未绑定态；在**面板**侧边栏仍归入**默认工作区**）。
   - 当配置主动开启 `requireTargetBinding: true` 时，拒绝 `target_id: "default"`（含 `target_bind(target_id: "default")`），保留该开关作为「禁用**默认工作区**、仅允许命名**工作目标**」的强隔离闸门；默认关闭时 `"default"` 正常可用。
4. **可见性与自纠提示**：
   - 在 `requireTargetBinding != true` 时，`target_bind{}` 无参查看列表与漏传 `target_id` 的自纠报错（`format_available_targets`）同步列出 `default（默认工作区）: <defaultRoot>`，消除模型对**默认工作区**路径与入口的盲区。
   - 跨项目参考目录（如 `cankaoproject/`）不强制要求额外只读白名单，可直接通过 `target_id: "default"` 常规访问。

## Considered Options

- **配置命名目标后彻底停用默认工作区**：被否决。与**面板**侧边栏常驻**默认工作区**及跨仓浏览需求冲突，迫使用户为外层根目录重复建目标。
- **在 `requireTargetBinding == false` 时允许省略 `target_id` 直接回落**：被否决。会削弱 ADR-0021 针对短命**会话**漏传 `target_id` 误改错目录的防线。
- **落库直接存字符串 `"default"`**：被否决。会导致 `history.db` 与前端同时存在 `null` 与 `"default"` 两套默认工作区表示，增加查询与迁移复杂度。

## Consequences

- `SessionBindingContext` / 运行态活跃会话需区分「未绑定」与「已显式绑定 `default`」，同时在持久化与面板 API 归组时归一化回**默认工作区**，避免 `--stdio` 调用 `target_bind(target_id: "default")` 后后续免参调用反被拦截。
- 本决策为 ADR-0021 决策 1 的增量补充，ADR-0021 原文保持不变；后续实现与契约测试需覆盖 `validate_target_id` 保留字拦截、`target_id: "default"` 路由、`requireTargetBinding: true` 拒绝以及 `format_available_targets` 展示。
