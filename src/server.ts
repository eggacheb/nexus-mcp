import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { CallToolRequestSchema, ListToolsRequestSchema } from "@modelcontextprotocol/sdk/types.js";
import type { CallToolResult, ListToolsResult } from "@modelcontextprotocol/sdk/types.js";
import type { AppConfig } from "./config.js";
import { formatToolValidationError } from "./errorFormat.js";
import { serverIcons } from "./icon.js";
import { logDebug, logInfo, logWarn, sanitizeErrorText, summarizeText } from "./log.js";
import { configuredShellLabel, hostOsLabel } from "./shell.js";
import { registerTools } from "./tools.js";
import type { RegisterToolsOptions } from "./tools.js";
import { createToolCallStore } from "./toolCalls.js";
import type { ToolCallStore } from "./toolCalls.js";
import { BUILTIN_TOOL_NAMES } from "./upstreamManager.js";
import type { UpstreamManager } from "./upstreamManager.js";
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
    "如配置了多目标，可用 target_bind 查看或切换当前会话的工作目标，或在工具中传 target_id 临时指定。",
  ].join("\n");
}

interface InternalToolErrorServer {
  createToolError?: (errorMessage: string) => {
    content: Array<{ type: "text"; text: string }>;
    isError: true;
  };
}

export type UpstreamResultTransformer = (
  result: CallToolResult,
  meta: { exposedToolName: string },
) => CallToolResult | Promise<CallToolResult>;

export interface CreateServerOptions extends RegisterToolsOptions {
  /** 共享的上游 MCP 管理器（HTTP 与 stdio 模式均可注入） */
  upstreamManager?: UpstreamManager;
  /** 上游工具结果转换钩子（供上游图片转内存型临时媒体链等扩展点接入） */
  transformUpstreamResult?: UpstreamResultTransformer;
  /** 结构化工具调用起止追踪缓冲（HTTP 会话共享同一实例；省略则创建局部实例） */
  toolCallStore?: ToolCallStore;
}

type NativeRequestHandler = (request: unknown, extra: unknown) => Promise<unknown>;

function getNativeToolHandlers(server: McpServer): {
  listHandler: NativeRequestHandler;
  callHandler: NativeRequestHandler;
} {
  const internal = server.server as unknown as { _requestHandlers?: unknown };
  if (!(internal._requestHandlers instanceof Map)) {
    throw new Error(
      "无法读取 @modelcontextprotocol/sdk 内部 _requestHandlers Map，请检查 SDK 版本兼容性",
    );
  }
  const listHandler = internal._requestHandlers.get("tools/list");
  const callHandler = internal._requestHandlers.get("tools/call");
  if (typeof listHandler !== "function" || typeof callHandler !== "function") {
    throw new Error(
      "McpServer 未初始化原生 tools/list 或 tools/call handler，无法挂载上游工具聚合包装层",
    );
  }
  return {
    listHandler: listHandler as NativeRequestHandler,
    callHandler: callHandler as NativeRequestHandler,
  };
}

/** 每个连接建一个实例，工具注册与配置在这里收敛，传输层只管挂载 */
export function createServer(config: AppConfig, options?: CreateServerOptions): McpServer {
  const base = options?.baseUrl ?? `http://127.0.0.1:${config.port}`;
  const server = new McpServer(
    {
      name: "nexus-mcp",
      version: VERSION,
      icons: serverIcons(base),
    },
    {
      capabilities: { tools: { listChanged: true } },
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

  const upstreamManager = options?.upstreamManager;
  const toolCallStore = options?.toolCallStore ?? createToolCallStore();
  const { listHandler: builtinListHandler, callHandler: builtinCallHandler } =
    getNativeToolHandlers(server);

  if (upstreamManager) {
    server.server.setRequestHandler(ListToolsRequestSchema, async (request, extra) => {
      const builtinResult = (await builtinListHandler(request, extra)) as ListToolsResult;
      const upstreamTools = await upstreamManager.listTools();
      if (upstreamTools.length === 0) {
        return builtinResult;
      }
      const existingNames = new Set(builtinResult.tools.map((t) => t.name));
      const merged = [...builtinResult.tools];
      for (const tool of upstreamTools) {
        if (!existingNames.has(tool.name)) {
          existingNames.add(tool.name);
          merged.push(tool);
        }
      }
      return {
        ...builtinResult,
        tools: merged,
      };
    });
  }

  server.server.setRequestHandler(CallToolRequestSchema, async (request, extra) => {
    const name = request.params.name;
    const rawArgs = request.params.arguments as Record<string, unknown> | undefined;
    const rawSid = extra.sessionId ?? options?.sessionId?.();
    const fullSessionId = rawSid && rawSid.trim() ? rawSid.trim() : "stdio";
    const sid = fullSessionId === "stdio" ? "stdio" : fullSessionId.slice(0, 8);
    const isBuiltin = BUILTIN_TOOL_NAMES.has(name);
    const explicitTargetId =
      isBuiltin && rawArgs && typeof rawArgs.target_id === "string" && rawArgs.target_id.trim()
        ? rawArgs.target_id.trim()
        : undefined;
    const initialTargetId = explicitTargetId ?? options?.getSessionTarget?.();

    if (isBuiltin || !upstreamManager) {
      const started = toolCallStore.start({
        sessionId: fullSessionId,
        tool: name,
        source: "builtin",
        targetId: initialTargetId,
        arguments: rawArgs,
      });
      try {
        const result = (await builtinCallHandler(request, extra)) as CallToolResult;
        const finalTargetId =
          name === "target_bind"
            ? options?.getSessionTarget?.() ?? initialTargetId
            : initialTargetId;
        toolCallStore.finish(started.id, { result, targetId: finalTargetId });
        return result;
      } catch (err) {
        toolCallStore.finish(started.id, { error: err });
        throw err;
      }
    }

    const startedAt = Date.now();
    const initialRoute = upstreamManager.getRouteInfo(name);
    logDebug("tool.start", { sid, tool: name, upstream: initialRoute?.upstreamId });
    const started = toolCallStore.start({
      sessionId: fullSessionId,
      tool: name,
      source: "upstream",
      upstreamId: initialRoute?.upstreamId,
      targetId: options?.getSessionTarget?.(),
      arguments: rawArgs,
      startedAt,
    });

    try {
      let result = await upstreamManager.callTool(name, rawArgs, { signal: extra.signal });
      if (options?.transformUpstreamResult) {
        result = await options.transformUpstreamResult(result, { exposedToolName: name });
      }
      const routeInfo = upstreamManager.getRouteInfo(name) ?? initialRoute;
      toolCallStore.finish(started.id, {
        result,
        upstreamId: routeInfo?.upstreamId,
      });
      const ms = Date.now() - startedAt;
      if (result.isError === true) {
        const firstText = Array.isArray(result.content)
          ? result.content.find(
              (item): item is { type: "text"; text: string } =>
                Boolean(item) && item.type === "text" && typeof item.text === "string",
            )?.text
          : undefined;
        logWarn("tool.err", {
          sid,
          tool: name,
          upstream: routeInfo?.upstreamId,
          ms,
          err: sanitizeErrorText(summarizeText(firstText ?? "上游工具返回错误", 200)),
        });
      } else {
        logInfo("tool.ok", {
          sid,
          tool: name,
          upstream: routeInfo?.upstreamId,
          ms,
        });
      }
      return result;
    } catch (err) {
      const routeInfo = upstreamManager.getRouteInfo(name) ?? initialRoute;
      toolCallStore.finish(started.id, {
        error: err,
        upstreamId: routeInfo?.upstreamId,
      });
      logWarn("tool.err", {
        sid,
        tool: name,
        upstream: routeInfo?.upstreamId,
        ms: Date.now() - startedAt,
        err: sanitizeErrorText(summarizeText(err instanceof Error ? err.message : String(err), 200)),
      });
      throw err;
    }
  });

  return server;
}
