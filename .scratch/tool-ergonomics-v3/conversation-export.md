# 规划对话导出：工具体验升级 v3（`tool-ergonomics-v3`）

> 导出日期：2026-11-30。记录本轮 `/research` + `/grill-with-docs` + `/to-spec` + `/to-tickets` 规划中的核心实测事实、用户拍板决策与范围边界，供后续实现期怀疑某条结论概括失真时回查。

## 一、原始诉求与实测发现

- 用户要求结合实际使用体验与多路子代理调研，系统排查 `nexus-mcp` 提供给 LLM/Agent 的全部信息面（协议元数据、工具描述、注解、成功回执、报错与提示、搜索与后台任务反馈），把「有一点点不顺手的地方」都尽量优化。
- 实测真坑（Gemini 延迟工具发现列表）：`src/tools.ts` 中 `glob` 的 `遵循 .gitignore` 与 `read` 的 `列根目录传 "."` 触发了 Gemini 按裸 ASCII `.` 截断延迟摘要，展开前工具描述被拦腰截断。
- 源码审计与外部/本地一手源码对照已全部沉淀至 `nexus-mcp/docs/research/mcp-agent-info-ergonomics.md`（覆盖 MCP `2025-03-26`–`2026-07-28` 规范、主流 Agent 文档，以及 8 路只读子代理对 `cankaoproject/codex` 与 `cankaoproject/opencode` 的逐行核查）。

## 二、用户逐项拍板决策（Q1–Q7）

1. **Q1（优化范围）**：P0 + P1 + P2 全部打包为「工具体验升级 v3」一次推进，不上会破坏兼容性的 `outputSchema` / `structuredContent`（Claude Code 会覆盖 `TextContent`，Gemini Web 会压平为纯文本）。
2. **Q2（沙箱根绝对路径与 OS/Shell 曝光）**：
   - 用户追问「不写本机绝对路径时，新会话无记忆怎么认出 `D:\code\Nexus\cankaoproject\codex`？」；随后经四路源码子代理核实，`codex`（`<environment_context>`）与 `opencode`（`<env>`）均直接向模型注入完整本机绝对路径，且 `codex` 消费外部 MCP `instructions` 时在延迟 `<tools>` 块仅保留第 1 行并截断至 250 字符。
   - **拍板双保险方案**：① 服务端 `instructions` 第 1 行（≤200 字符）写 `沙箱根：<abs_root>｜系统：<OS>｜Shell：<shell>`，后续几行写跨工具约定；② `read`、`bash`、`job_start` 描述后半句动态附带沙箱根绝对路径与 `OS / Shell`（放后半句防目录名含 `.` 截断前半句核心能力）；③ 平时成功回执与非越界报错统一使用相对正斜杠路径，仅越界报错与开局环境坐标亮出沙箱根绝对路径。
3. **Q3（活跃后台任务可见性）**：保持 9 工具不膨胀——并发上限（32）报错自带活跃任务清单，同时允许 `job_output` 省略 `job_id` 返回活跃与近期已完成任务概览。
4. **Q4（`edit` / `write` 信息密度）**：单处 `edit` 成功附带改动区间及前后各 2–3 行带新行号片段 + 新 `total_lines`（命中 Tier 2/3 简短注明）；`replace_all` 仅报替换次数、首处行号与新 `total_lines`；多匹配前 5 处附单行预览；`write` 补行数。
5. **Q5（`grep` 模式默认值与 `read` 目录模式）**：`grep` 新增 `output_mode` 默认维持 `content`（兼容现状，可选 `files_with_matches` / `count`）；`read` 目录模式保持真实视图不额外过滤 `.gitignore`/`.git/`，仅在描述与目录头明说「包含隐藏与 gitignore 条目」。
6. **Q6（`GLOSSARY.md` 与 `docs/adr/`）**：均保持不动（无新术语冲突，改动全部向后兼容且可逆，不硬凑 ADR）。
7. **Q7（来自 `codex`/`opencode` 深挖的 6 项顺手微设计）**：全部合入 v3——① 工具描述防呆微文案与「省略则……」；② `job_output` 带 `job_id` 且缺省 `wait_ms` 时默认等待 5s（显式传 `0` 仍秒回）；③ `grep`/`glob` 独立 30s 搜索超时 + 可选路径 `"null"`/`"undefined"` 清洗；④ 流式 `total_lines` + Unix `128+sig (SIGNAME)` + `（无输出）` + `GIT_TERMINAL_PROMPT=0`（不注入 `CI=1`）；⑤ `read` 同目录单文件唯一 `canonical` 静默恢复；⑥ 报错 `4_096` 字节 UTF-8 中间截断保护（复审从 2 KB 放宽至 4 KB，防截伤 `edit` 提示）与精简 Zod 校验提示（最多 5 条字段）。

## 三、测试缝隙与拆票确认

- **测试缝隙**：2 个公开缝隙——① 真实 MCP 客户端端到端入口（复用 `tests/{mcp,panel,read-write,edit,glob-grep,bash,jobs,log}.test.ts`）；② Rust 执行层单元测试（`cargo test`，覆盖短超时注入、`canonical` 归一化、流式行数、4 KB UTF-8 截断、ADR-0011 车道路由、Unix 信号名）。
- **拆票清单**：6 张垂直切片票（`01`、`02` 无阻塞；`03`/`05`/`06` 依赖 `01, 02`；`04` 依赖 `02`），均已获用户确认并通过双轴复审。
