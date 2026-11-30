# 01: 协议层 `instructions`、9 工具注解与描述防截断

**What to build:** 为 MCP 服务端补齐跨工具 `instructions` 与全部 9 个工具的显式 `ToolAnnotations`，重写工具描述以消除 Gemini 延迟工具清单的裸 ASCII `.` 截断并双保险曝光**沙箱根**绝对路径与 `OS / Shell`，用共享常量消除描述阈值漂移，同时在 `McpServer` 层收口 Zod `.strict()` 参数校验错误为最多 5 条字段清单与修正重试引导。

**Blocked by:** None (可立即开工)

**Status:** ready-for-agent

- [ ] `initialize` 返回非空 `instructions`：第 1 行严格 `<= 200` 字符且包含**沙箱根**绝对路径、宿主 OS（如 Windows / macOS）与当前 Shell；后续数行仅含跨工具协作约定（不重复单工具细节，不承担安全边界）
- [ ] `tools/list` 按固定确定性顺序返回全部 9 个工具，全部不导出 `outputSchema`，且与**面板** `TOOL_SUMMARY` 注册顺序保持一致（保留 `TOOL_SUMMARY` 既有关键文案如 `"自动建父目录"`）
- [ ] 全部 9 个工具均具备显式 `ToolAnnotations`：`read`/`glob`/`grep`/`job_output` 为 `{ readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false }`；`write` 为 `{ readOnlyHint: false, destructiveHint: true, idempotentHint: false, openWorldHint: false }`；`edit` 为 `{ readOnlyHint: false, destructiveHint: false, idempotentHint: false, openWorldHint: false }`；`bash`/`job_start` 为 `{ readOnlyHint: false, destructiveHint: true, idempotentHint: false, openWorldHint: true }`；`job_kill` 为 `{ readOnlyHint: false, destructiveHint: true, idempotentHint: true, openWorldHint: false }`
- [ ] `read`、`glob` 等全部工具的描述核心句置顶且不含裸 ASCII `.`（避免 Gemini 延迟清单截断）；`read`、`bash`、`job_start` 在描述后半句动态附带**沙箱根**绝对路径与 `OS / Shell`（即使**沙箱根**目录名含 `.` 也不截断前半句核心描述）；同步把描述中遗留禁词「工作目录」统一改为「执行目录 / 沙箱根」
- [ ] 工具描述中的默认超时、行数/目录项上限、等待范围均引用配置或共享常量动态拼接；补齐**当前已存在行为**的防呆微文案与可选参数「省略则……」说明：`read` 注明行号前缀非文件内容、大文件先 `grep`；`edit` 警告 `old_string`/`new_string` 勿带行号前缀、换行写 `\n` 自动保留原文件行尾、失败必返 `isError: true`；`write` 注明局部改用 `edit`；`bash` 注明命令提前结束立刻返回、普通命令省略 `timeout_ms`、依赖自动截断/落盘不必手写 `| head/tail`（注：`job_output` 5s 默认等待与可选 `job_id` 描述留待票 06 实现时同步更新，避免中间态文案超前）
- [ ] 鉴于 `@modelcontextprotocol/sdk` 在 `McpServer.validateToolInput` 内硬编码全量拼接 Zod issues，在 `server.ts` 中对私有 `createToolError` 做薄封装（配独立回归测试防 SDK 升级断裂），对 `Input validation error:` 做后处理：返回 `isError: true`，最多列出 5 条紧凑字段问题（回显未知键名、绝不回显字段值）、末尾附「请修正参数后重试」，并对协议层校验错套用 `4_096` 字节 UTF-8 中间截断上限（`... 已省略 N 字节 ...`，与票 02 共享同一协议层截断辅助）
- [ ] 端到端测试（`tests/mcp.test.ts`、`tests/panel.test.ts`）覆盖上述契约且全绿

**References (只读参考，严禁修改 `cankaoproject/`):**
- `nexus-mcp/docs/research/mcp-agent-info-ergonomics.md`（§二 P0-1/P0-2、§四 4.1、§五 #1/#6）
- `cankaoproject/codex/codex-rs/core/src/context/world_state/tools.rs`（外部 MCP `instructions` 首行 250 字符截断规则）
- `cankaoproject/codex/codex-rs/core/src/tools/handlers/shell_spec.rs`（参数「省略则……」与平台条件提示）
- `cankaoproject/opencode/packages/core/src/tool/plugin/{read,edit,write,glob,grep,shell}.ts`（工具防呆微文案与动态 OS/Shell 注入）
- `cankaoproject/opencode/packages/core/src/tool/runtime.ts`（参数校验错误最多 5 条字段清单 + 修正重试提示）
