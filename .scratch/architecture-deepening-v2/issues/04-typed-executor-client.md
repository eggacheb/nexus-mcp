# 04: 深化 ExecutorClient 为强类型 9 工具客户端接口

**What to build:** 将 `src/executor.ts` 从弱类型 `request<T>(Record<string, unknown>)` 透传层深化为覆盖全部 9 个工具的强类型深模块接口，收回 IPC `op` 路由、超时余量计算与 Shell 参数组装，使 `src/tools.ts` 退回只管 MCP Schema、服务日志与文本排版的薄注册层。

**Blocked by:** None (可立即开工)

**Status:** ready-for-agent

## 验收清单

- [ ] 在 `src/executor.ts` 中为全部 9 个工具（`read`、`write`、`edit`、`glob`、`grep`、`bash`、`job_start`、`job_output`、`job_kill`）定义强类型请求参数与响应类型，并在 `ExecutorClient` 上暴露对应的类型化方法。
- [ ] 拍板并统一错误契约：执行层返回 `ok: false` 时由 `ExecutorClient` 内部统一 `throw new Error(res.error)`；同时收敛 IPC `op` 字符串映射、`deadlineMs` 超时余量计算（覆盖 `bash` `timeout_ms`、`job_output` `wait_ms`、`grep` `300_000ms` 下载预算，并保留可选 `{ deadlineMs?: number }` 覆盖参数）与每次调用动态 `resolveShell(config)`（`getExecutor()` 单例严禁缓存 `AppConfig` 快照，保持缺失 Git Bash 不阻断工具注册）。
- [ ] 保留 IPC 多路复用按 `id` 路由、`closeExecutor()`、`probeExecutorHandshake()` 及测试依赖导出（如 `crashHelperBinaryPath`）；同步将 `src/tools.ts` 与 `tests/mcp.test.ts`（直接调用 `exec.request(...)` 的并发与超时用例）全面迁移到强类型方法，保持 9 个工具的 MCP 工具名、Zod Schema、返回文本格式与服务日志字段完全不变。
- [ ] `npm run typecheck`、既有全套工具端到端测试（`tests/read-write.test.ts`、`tests/edit.test.ts`、`tests/glob-grep.test.ts`、`tests/bash.test.ts`、`tests/jobs.test.ts`、`tests/mcp.test.ts`、`tests/log.test.ts`）与全量 `npm run check` 全部通过。
