import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import type { AppConfig } from "./config.js";
import { formatToolValidationError } from "./errorFormat.js";
import { serverIcons } from "./icon.js";
import { configuredShellLabel, hostOsLabel } from "./shell.js";
import { registerTools } from "./tools.js";
import type { RegisterToolsOptions } from "./tools.js";
import { VERSION } from "./version.js";

/** instructions 首行字符数上限（照顾 Codex 延迟工具摘要 250 字符首行截断，留安全余量） */
const MAX_INSTRUCTIONS_FIRST_LINE_CHARS = 200;

/** 构造服务端跨工具 instructions：首行浓缩沙箱根/系统/Shell，后续几行仅写跨工具协作约定 */
export function buildServerInstructions(
  config: AppConfig,
  platform: NodeJS.Platform = process.platform,
): string {
  const osLabel = hostOsLabel(platform);
  const shellLabel = configuredShellLabel(config.shell, platform);
  const suffix = `｜系统：${osLabel}｜Shell：${shellLabel}`;
  const prefix = "沙箱根：";
  const available = MAX_INSTRUCTIONS_FIRST_LINE_CHARS - prefix.length - suffix.length;
  let firstLine: string;
  if (available <= 3) {
    firstLine = `${prefix}${config.root}${suffix}`.slice(0, MAX_INSTRUCTIONS_FIRST_LINE_CHARS);
  } else {
    const rootDisplay =
      config.root.length <= available ? config.root : `...${config.root.slice(-(available - 3))}`;
    firstLine = `${prefix}${rootDisplay}${suffix}`;
  }

  return [
    firstLine,
    "查找文件与搜索内容优先用 glob / grep，避免在 bash 中手写 find 或递归 grep。",
    "局部修改代码先 read 确认上下文再用 edit，整文件重写或新建才用 write。",
    "耗时构建或全量测试用 job_start 启动，再配合 job_output(wait_ms, wait_for_exit) 跟进。",
    "切勿重复启动仍在运行的后台任务；需要中止时调用 job_kill。",
  ].join("\n");
}

interface InternalToolErrorServer {
  createToolError?: (errorMessage: string) => {
    content: Array<{ type: "text"; text: string }>;
    isError: true;
  };
}

/** 每个连接建一个实例，工具注册与配置在这里收敛，传输层只管挂载 */
export function createServer(config: AppConfig, options?: RegisterToolsOptions): McpServer {
  const base = options?.baseUrl ?? `http://127.0.0.1:${config.port}`;
  const server = new McpServer(
    {
      name: "nexus-mcp",
      version: VERSION,
      icons: serverIcons(base),
    },
    {
      capabilities: { tools: {} },
      instructions: buildServerInstructions(config),
    },
  );
  // 鉴于 @modelcontextprotocol/sdk 在 validateToolInput 内硬编码全量拼接 Zod issues 并经 createToolError 返回，
  // 在此处做薄封装对参数校验错误做最多 5 条收敛与 4 KB 截断保护（tests/mcp.test.ts 有独立回归测试防 SDK 升级断裂）
  const internal = server as unknown as InternalToolErrorServer;
  if (typeof internal.createToolError === "function") {
    const originalCreateToolError = internal.createToolError.bind(server);
    internal.createToolError = (errorMessage: string) =>
      originalCreateToolError(formatToolValidationError(errorMessage));
  }
  registerTools(server, config, options);
  return server;
}
