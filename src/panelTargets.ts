import { existsSync, statSync } from "node:fs";
import type { IncomingMessage, ServerResponse } from "node:http";
import path from "node:path";
import type { AllowedPathConfig, AppConfig } from "./config.js";
import { normalizePublicUrl, saveConfig } from "./config.js";
import { errorMessage } from "./httpHelpers.js";
import { logError, logInfo, logWarn, redactText, sanitizeErrorText } from "./log.js";
import type { McpService } from "./mcpService.js";
import { isTargetFacadeError } from "./targetsFacade.js";
import type { TargetUpsertInput } from "./targetsFacade.js";
import { parseWebSessionInput } from "./webSessionMeta.js";
import type { WebSessionInput } from "./webSessionMeta.js";

export interface PanelTargetsContext {
  config: AppConfig;
  service: McpService;
  readWriteBody: (
    req: IncomingMessage,
    res: ServerResponse,
  ) => Promise<Record<string, unknown> | undefined>;
  blockUnsafeDelete: (req: IncomingMessage, res: ServerResponse) => boolean;
  sendJson: (res: ServerResponse, status: number, payload: unknown) => void;
}

function decodePathSegment(raw: string): string | null {
  if (!raw || raw.includes("/")) return null;
  try {
    const decoded = decodeURIComponent(raw);
    return decoded.trim() ? decoded : null;
  } catch {
    return null;
  }
}

/**
 * 面板目标 / 会话 / 已授权客户端 / 外部公网入口管理子路由：
 * 遵循本机 127.0.0.1 + Cache-Control: no-store + Origin 防跨站保护。
 */
export async function handlePanelTargetsRoute(
  req: IncomingMessage,
  res: ServerResponse,
  url: URL,
  ctx: PanelTargetsContext,
): Promise<boolean> {
  const pathname = url.pathname;
  const method = req.method ?? "GET";

  const isHandledPrefix =
    pathname === "/api/targets" ||
    pathname.startsWith("/api/targets/") ||
    pathname === "/api/allowed-paths" ||
    pathname.startsWith("/api/allowed-paths/") ||
    pathname === "/api/sessions" ||
    pathname.startsWith("/api/sessions/") ||
    pathname === "/api/oauth/clients" ||
    pathname.startsWith("/api/oauth/clients/") ||
    pathname === "/api/public-url";

  if (!isHandledPrefix) {
    return false;
  }

  try {
    // ---------------------------------------------------------------- Targets
    if (method === "GET" && pathname === "/api/targets") {
      ctx.sendJson(res, 200, {
        targets: ctx.service.targets.list(),
        allowedPaths: ctx.config.allowedPaths ?? [],
        defaultRoot: ctx.config.root,
        requireTargetBinding: Boolean(ctx.config.requireTargetBinding),
      });
      return true;
    }

    // ---------------------------------------------------------------- Allowed Paths (临时外部授权目录)
    if (method === "GET" && pathname === "/api/allowed-paths") {
      ctx.sendJson(res, 200, { allowedPaths: ctx.config.allowedPaths ?? [] });
      return true;
    }

    if (method === "POST" && pathname === "/api/allowed-paths") {
      const body = await ctx.readWriteBody(req, res);
      if (!body) return true;
      const rawPath = typeof body.path === "string" ? body.path.trim() : "";
      if (!rawPath) {
        ctx.sendJson(res, 400, { error: "授权目录 path 不能为空" });
        return true;
      }
      const resolved = path.resolve(rawPath);
      if (!existsSync(resolved) || !statSync(resolved).isDirectory()) {
        ctx.sendJson(res, 400, { error: `目录不存在或不是文件夹: ${resolved}` });
        return true;
      }
      const readonly = body.readonly === undefined ? true : Boolean(body.readonly);
      const label = typeof body.label === "string" && body.label.trim() ? body.label.trim() : undefined;
      await ctx.service.withConfigLock(async () => {
        const keyOf = (p: string) => (process.platform === "win32" ? p.toLowerCase() : p);
        const targetKey = keyOf(resolved);
        const nextList: AllowedPathConfig[] = (ctx.config.allowedPaths ?? []).filter(
          (item) => keyOf(item.path) !== targetKey,
        );
        nextList.push({ path: resolved, readonly, ...(label ? { label } : {}) });
        ctx.config.allowedPaths = nextList;
        saveConfig(ctx.config);
      });
      logInfo("panel.allowed_path_add", { readonly });
      ctx.sendJson(res, 200, {
        ok: true,
        allowedPaths: ctx.config.allowedPaths ?? [],
      });
      return true;
    }

    if (method === "POST" && pathname === "/api/allowed-paths/remove") {
      const body = await ctx.readWriteBody(req, res);
      if (!body) return true;
      const rawPath = typeof body.path === "string" ? body.path.trim() : "";
      if (!rawPath) {
        ctx.sendJson(res, 400, { error: "请提供要移除的目录 path" });
        return true;
      }
      const resolved = path.resolve(rawPath);
      const keyOf = (p: string) => (process.platform === "win32" ? p.toLowerCase() : p);
      const targetKey = keyOf(resolved);
      let removed = false;
      await ctx.service.withConfigLock(async () => {
        const prev = ctx.config.allowedPaths ?? [];
        const nextList = prev.filter((item) => keyOf(item.path) !== targetKey);
        removed = nextList.length !== prev.length;
        if (nextList.length > 0) {
          ctx.config.allowedPaths = nextList;
        } else {
          delete ctx.config.allowedPaths;
        }
        saveConfig(ctx.config);
      });
      if (!removed) {
        ctx.sendJson(res, 404, { error: `未找到授权目录: ${resolved}` });
        return true;
      }
      logInfo("panel.allowed_path_remove", {});
      ctx.sendJson(res, 200, {
        ok: true,
        allowedPaths: ctx.config.allowedPaths ?? [],
      });
      return true;
    }

    if (method === "POST" && pathname === "/api/targets") {
      const body = await ctx.readWriteBody(req, res);
      if (!body) return true;

      if (body.nodeId !== undefined && body.nodeId !== null && typeof body.nodeId !== "string") {
        ctx.sendJson(res, 400, { error: "nodeId 必须是字符串" });
        return true;
      }
      if (body.label !== undefined && body.label !== null && typeof body.label !== "string") {
        ctx.sendJson(res, 400, { error: "label 必须是字符串或 null" });
        return true;
      }

      const input: TargetUpsertInput = {
        id: typeof body.id === "string" ? body.id : "",
        path: typeof body.path === "string" ? body.path : "",
        ...(typeof body.nodeId === "string" ? { nodeId: body.nodeId } : {}),
        ...(body.label === null
          ? { label: null }
          : typeof body.label === "string"
            ? { label: body.label.trim() === "" ? null : body.label }
            : {}),
      };

      const target = await ctx.service.targets.upsert(input);
      ctx.sendJson(res, 200, {
        target,
        targets: ctx.service.targets.list(),
        defaultRoot: ctx.config.root,
        requireTargetBinding: Boolean(ctx.config.requireTargetBinding),
      });
      return true;
    }

    if (method === "POST" && pathname === "/api/targets/policy") {
      const body = await ctx.readWriteBody(req, res);
      if (!body) return true;
      if (typeof body.requireTargetBinding !== "boolean") {
        ctx.sendJson(res, 400, { error: "requireTargetBinding 必须是布尔值" });
        return true;
      }
      const requireTargetBinding = body.requireTargetBinding;
      await ctx.service.withConfigLock(async () => {
        ctx.config.requireTargetBinding = requireTargetBinding;
        saveConfig(ctx.config);
      });
      logInfo("panel.targets_policy", { requireTargetBinding });
      ctx.sendJson(res, 200, {
        ok: true,
        requireTargetBinding: Boolean(ctx.config.requireTargetBinding),
        defaultRoot: ctx.config.root,
        targets: ctx.service.targets.list(),
      });
      return true;
    }

    if (method === "DELETE" && pathname.startsWith("/api/targets/")) {
      if (ctx.blockUnsafeDelete(req, res)) return true;
      const id = decodePathSegment(pathname.slice("/api/targets/".length));
      if (!id) {
        ctx.sendJson(res, 400, { error: "无效的目标 ID" });
        return true;
      }
      const removed = await ctx.service.targets.remove(id);
      if (!removed) {
        ctx.sendJson(res, 404, { error: `目标不存在: ${id}` });
        return true;
      }
      ctx.sendJson(res, 200, {
        ok: true,
        removed: true,
        id,
        targets: ctx.service.targets.list(),
        defaultRoot: ctx.config.root,
        requireTargetBinding: Boolean(ctx.config.requireTargetBinding),
      });
      return true;
    }

    // ---------------------------------------------------------------- Sessions
    if (method === "GET" && pathname === "/api/sessions") {
      ctx.sendJson(res, 200, { sessions: ctx.service.listSessions() });
      return true;
    }

    if (method === "POST" && pathname === "/api/sessions/prune") {
      if (ctx.blockUnsafeDelete(req, res)) return true;
      const pruned = ctx.service.pruneInactiveSessions();
      ctx.sendJson(res, 200, {
        ok: true,
        pruned,
        sessions: ctx.service.listSessions(),
      });
      return true;
    }

    if (method === "POST" && pathname.startsWith("/api/sessions/") && pathname.endsWith("/target")) {
      const rawId = pathname.slice("/api/sessions/".length, -"/target".length);
      const sessionId = decodePathSegment(rawId);
      if (!sessionId) {
        ctx.sendJson(res, 400, { error: "无效的会话 ID" });
        return true;
      }
      const body = await ctx.readWriteBody(req, res);
      if (!body) return true;
      if (body.targetId !== null && body.targetId !== undefined && typeof body.targetId !== "string") {
        ctx.sendJson(res, 400, { error: "targetId 必须是字符串或 null" });
        return true;
      }
      const targetId =
        typeof body.targetId === "string" && body.targetId.trim() !== "" ? body.targetId.trim() : null;
      if (targetId !== null && !ctx.service.targets.get(targetId)) {
        ctx.sendJson(res, 404, { error: `目标不存在: ${targetId}` });
        return true;
      }
      const updated = ctx.service.setSessionTarget(sessionId, targetId);
      if (!updated) {
        ctx.sendJson(res, 404, { error: `会话不存在: ${sessionId}` });
        return true;
      }
      logInfo("panel.session_target", {
        sid: sessionId.slice(0, 8),
        targetId: targetId ?? "default",
      });
      ctx.sendJson(res, 200, {
        ok: true,
        sessionId,
        targetId,
        sessions: ctx.service.listSessions(),
      });
      return true;
    }

    if (method === "POST" && pathname.startsWith("/api/sessions/") && pathname.endsWith("/meta")) {
      const rawId = pathname.slice("/api/sessions/".length, -"/meta".length);
      const sessionId = decodePathSegment(rawId);
      if (!sessionId) {
        ctx.sendJson(res, 400, { error: "无效的会话 ID" });
        return true;
      }
      const body = await ctx.readWriteBody(req, res);
      if (!body) return true;

      for (const field of ["webUrl", "webChatId", "webProvider", "webTitle"] as const) {
        const value = body[field];
        if (value !== undefined && value !== null && typeof value !== "string") {
          ctx.sendJson(res, 400, { error: `${field} 必须是字符串或 null` });
          return true;
        }
      }
      if (body.clear !== undefined && typeof body.clear !== "boolean") {
        ctx.sendJson(res, 400, { error: "clear 必须是布尔值" });
        return true;
      }

      if (body.clear === true) {
        const cleared = ctx.service.setSessionMeta(sessionId, null);
        if (!cleared) {
          ctx.sendJson(res, 404, { error: `会话不存在: ${sessionId}` });
          return true;
        }
        const meta = ctx.service.getSessionMeta(sessionId) ?? {};
        logInfo("panel.session_meta", { sid: sessionId.slice(0, 8), action: "clear" });
        ctx.sendJson(res, 200, {
          ok: true,
          sessionId,
          meta,
          sessions: ctx.service.listSessions(),
        });
        return true;
      }

      const patch: WebSessionInput = {
        ...(body.webUrl !== undefined ? { webUrl: body.webUrl as string | null } : {}),
        ...(body.webChatId !== undefined ? { webChatId: body.webChatId as string | null } : {}),
        ...(body.webProvider !== undefined ? { webProvider: body.webProvider as string | null } : {}),
        ...(body.webTitle !== undefined ? { webTitle: body.webTitle as string | null } : {}),
      };

      let updated: boolean;
      try {
        parseWebSessionInput(patch);
        updated = ctx.service.setSessionMeta(sessionId, patch);
      } catch (error) {
        ctx.sendJson(res, 400, {
          error: sanitizeErrorText(redactText(errorMessage(error), ctx.config.token)),
        });
        return true;
      }

      if (!updated) {
        ctx.sendJson(res, 404, { error: `会话不存在: ${sessionId}` });
        return true;
      }
      const meta = ctx.service.getSessionMeta(sessionId) ?? {};
      logInfo("panel.session_meta", {
        sid: sessionId.slice(0, 8),
        provider: meta.webProvider ?? "none",
      });
      ctx.sendJson(res, 200, {
        ok: true,
        sessionId,
        meta,
        sessions: ctx.service.listSessions(),
      });
      return true;
    }

    if (method === "DELETE" && pathname.startsWith("/api/sessions/")) {
      if (ctx.blockUnsafeDelete(req, res)) return true;
      const sessionId = decodePathSegment(pathname.slice("/api/sessions/".length));
      if (!sessionId) {
        ctx.sendJson(res, 400, { error: "无效的会话 ID" });
        return true;
      }
      const terminated = await ctx.service.terminateSession(sessionId);
      if (!terminated) {
        ctx.sendJson(res, 404, { error: `会话不存在: ${sessionId}` });
        return true;
      }
      logInfo("panel.session_terminated", { sid: sessionId.slice(0, 8) });
      ctx.sendJson(res, 200, {
        ok: true,
        sessionId,
        terminated: true,
        sessions: ctx.service.listSessions(),
      });
      return true;
    }

    // ---------------------------------------------------------------- OAuth Clients
    if (method === "GET" && pathname === "/api/oauth/clients") {
      ctx.sendJson(res, 200, { clients: ctx.service.listAuthorizedClients() });
      return true;
    }

    if (method === "DELETE" && pathname.startsWith("/api/oauth/clients/")) {
      if (ctx.blockUnsafeDelete(req, res)) return true;
      const clientId = decodePathSegment(pathname.slice("/api/oauth/clients/".length));
      if (!clientId) {
        ctx.sendJson(res, 400, { error: "无效的客户端 ID" });
        return true;
      }
      const revoked = ctx.service.revokeAuthorizedClient(clientId);
      if (!revoked) {
        ctx.sendJson(res, 404, { error: `客户端不存在: ${clientId}` });
        return true;
      }
      logWarn("panel.oauth_client_revoked", { client_id: clientId });
      ctx.sendJson(res, 200, {
        ok: true,
        clientId,
        revoked: true,
        clients: ctx.service.listAuthorizedClients(),
      });
      return true;
    }

    // ---------------------------------------------------------------- Public URL
    if (method === "POST" && pathname === "/api/public-url") {
      const body = await ctx.readWriteBody(req, res);
      if (!body) return true;
      if (body.publicUrl !== undefined && body.publicUrl !== null && typeof body.publicUrl !== "string") {
        ctx.sendJson(res, 400, { error: "publicUrl 必须是字符串" });
        return true;
      }
      let normalized: string | undefined;
      try {
        normalized = normalizePublicUrl(body.publicUrl ?? "", "publicUrl");
      } catch (error) {
        ctx.sendJson(res, 400, { error: sanitizeErrorText(redactText(errorMessage(error), ctx.config.token)) });
        return true;
      }
      await ctx.service.withConfigLock(async () => {
        if (normalized) {
          ctx.config.publicUrl = normalized;
        } else {
          delete ctx.config.publicUrl;
        }
        saveConfig(ctx.config);
      });
      logInfo("panel.public_url", { configured: Boolean(normalized) });
      ctx.sendJson(res, 200, {
        ok: true,
        publicUrl: ctx.config.publicUrl ?? "",
      });
      return true;
    }

    return false;
  } catch (error) {
    if (isTargetFacadeError(error)) {
      const safe = sanitizeErrorText(redactText(error.message, ctx.config.token));
      ctx.sendJson(res, error.statusCode, { error: safe });
      return true;
    }
    const safe = sanitizeErrorText(redactText(errorMessage(error), ctx.config.token));
    logError("panel.targets_error", { pathname, err: safe });
    ctx.sendJson(res, 500, { error: `操作失败: ${safe}` });
    return true;
  }
}
