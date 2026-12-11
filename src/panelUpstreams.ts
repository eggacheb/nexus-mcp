import type { IncomingMessage, ServerResponse } from "node:http";
import { errorMessage } from "./httpHelpers.js";
import { logError, redactText, sanitizeErrorText } from "./log.js";
import { isUpstreamFacadeError } from "./mcpService.js";
import type { McpService, UpstreamMutationInput } from "./mcpService.js";

export interface PanelUpstreamsContext {
  service: McpService;
  readWriteBody: (req: IncomingMessage, res: ServerResponse) => Promise<Record<string, unknown> | undefined>;
  sendJson: (res: ServerResponse, status: number, payload: unknown) => void;
}

function parseMutationInput(body: Record<string, unknown>): UpstreamMutationInput {
  return {
    id: typeof body.id === "string" ? body.id : "",
    ...(body.url !== undefined ? { url: body.url as string } : {}),
    ...(body.enabled !== undefined ? { enabled: body.enabled as boolean } : {}),
    ...(body.transport !== undefined ? { transport: body.transport as UpstreamMutationInput["transport"] } : {}),
    ...(body.headers !== undefined ? { headers: body.headers as Record<string, string | null> } : {}),
    ...(body.timeoutMs !== undefined ? { timeoutMs: body.timeoutMs as number | null } : {}),
    ...(body.prefix !== undefined ? { prefix: body.prefix as string | null } : {}),
    ...(body.descriptionHint !== undefined ? { descriptionHint: body.descriptionHint as string | null } : {}),
    ...(body.allow !== undefined ? { allow: body.allow as string[] | null } : {}),
    ...(body.deny !== undefined ? { deny: body.deny as string[] | null } : {}),
  };
}

/**
 * 面板上游 MCP 管理子路由（遵循 127.0.0.1 + Cache-Control: no-store + POST application/json）：
 * 仅做请求解包与状态码映射，全部校验、落盘、配置锁与增量热加载均经 McpService.upstreams 子门面执行。
 */
export async function handlePanelUpstreamsRoute(
  req: IncomingMessage,
  res: ServerResponse,
  pathname: string,
  ctx: PanelUpstreamsContext,
): Promise<boolean> {
  if (!pathname.startsWith("/api/upstreams")) {
    return false;
  }

  try {
    if (req.method === "GET" && pathname === "/api/upstreams") {
      ctx.sendJson(res, 200, ctx.service.upstreams.list());
      return true;
    }

    if (req.method === "POST" && pathname === "/api/upstreams/create") {
      const body = await ctx.readWriteBody(req, res);
      if (!body) return true;
      const snapshot = await ctx.service.upstreams.upsert(parseMutationInput(body), "create");
      ctx.sendJson(res, 200, snapshot);
      return true;
    }

    if (req.method === "POST" && pathname === "/api/upstreams/update") {
      const body = await ctx.readWriteBody(req, res);
      if (!body) return true;
      const snapshot = await ctx.service.upstreams.upsert(parseMutationInput(body), "update");
      ctx.sendJson(res, 200, snapshot);
      return true;
    }

    if (req.method === "POST" && pathname === "/api/upstreams/delete") {
      const body = await ctx.readWriteBody(req, res);
      if (!body) return true;
      const id = typeof body.id === "string" ? body.id : "";
      const snapshot = await ctx.service.upstreams.remove(id);
      ctx.sendJson(res, 200, snapshot);
      return true;
    }

    if (req.method === "POST" && pathname === "/api/upstreams/toggle") {
      const body = await ctx.readWriteBody(req, res);
      if (!body) return true;
      const id = typeof body.id === "string" ? body.id : "";
      const snapshot = await ctx.service.upstreams.toggle(id, body.enabled as boolean);
      ctx.sendJson(res, 200, snapshot);
      return true;
    }

    if (req.method === "POST" && pathname === "/api/upstreams/refresh") {
      const body = await ctx.readWriteBody(req, res);
      if (!body) return true;
      if (body.id !== undefined && typeof body.id !== "string") {
        ctx.sendJson(res, 400, { error: "id 必须是字符串" });
        return true;
      }
      const id = typeof body.id === "string" && body.id.trim() !== "" ? body.id.trim() : undefined;
      const snapshot = await ctx.service.upstreams.refresh(id);
      ctx.sendJson(res, 200, snapshot);
      return true;
    }

    if (req.method === "POST" && pathname === "/api/upstreams/media-limits") {
      const body = await ctx.readWriteBody(req, res);
      if (!body) return true;
      const snapshot = await ctx.service.upstreams.updateMediaLimits({
        maxImageMb: body.maxImageMb,
        maxTotalMb: body.maxTotalMb,
        ...(body.maxTextKb !== undefined ? { maxTextKb: body.maxTextKb } : {}),
      });
      ctx.sendJson(res, 200, snapshot);
      return true;
    }

    return false;
  } catch (error) {
    if (isUpstreamFacadeError(error)) {
      const safe = sanitizeErrorText(redactText(error.message));
      ctx.sendJson(res, error.statusCode, { error: safe });
      return true;
    }
    const safe = sanitizeErrorText(redactText(errorMessage(error)));
    logError("panel.upstreams_error", { pathname, err: safe });
    ctx.sendJson(res, 500, { error: `操作失败: ${safe}` });
    return true;
  }
}
