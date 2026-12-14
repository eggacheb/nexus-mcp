import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { startServer } from "./support/server.js";
import type { RunningServer } from "./support/server.js";

const TOKEN = "panel-targets-token-7a91c";

interface TargetItem {
  id: string;
  nodeId: string;
  path: string;
  label?: string;
}

interface TargetsResponse {
  targets: TargetItem[];
  defaultRoot: string;
  requireTargetBinding: boolean;
}

interface SessionSummary {
  sessionId: string;
  active: boolean;
  lastSeen: number;
  targetId?: string;
}

interface AuthorizedClientItem {
  clientId: string;
  clientName?: string;
  redirectUris: string[];
  createdAt: number;
  lastUsedAt: number | null;
  hasActiveToken: boolean;
}

async function postJson(
  server: RunningServer,
  pathname: string,
  body: unknown,
  headers: Record<string, string> = {},
): Promise<Response> {
  return fetch(`${server.panelUrl}${pathname}`, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...headers },
    body: JSON.stringify(body),
  });
}

async function connectClient(
  url: URL,
): Promise<{ client: Client; transport: StreamableHTTPClientTransport }> {
  const transport = new StreamableHTTPClientTransport(url, {
    requestInit: { headers: { Authorization: `Bearer ${TOKEN}` } },
  });
  const client = new Client({ name: "vitest-panel-targets", version: "0.1.0" });
  await client.connect(transport);
  return { client, transport };
}

describe("面板工作台 API（目标 / 会话 / 客户端 / 公网入口）", () => {
  let server: RunningServer;

  beforeAll(async () => {
    server = await startServer({ token: TOKEN });
  }, 30_000);

  afterAll(async () => {
    await server?.stop();
  });

  it("GET / 渲染新工作台 SPA（含 Vgo 侧栏与核心页面模块）", async () => {
    const res = await fetch(server.panelUrl);
    expect(res.status).toBe(200);
    const html = await res.text();

    expect(html).toContain('<div id="root"></div>');
    expect(html).toContain('<script type="module"');
    expect(html).toContain("vgo-rail");
    expect(html).toContain("app-page-header");
    for (const label of ["项目会话", "仪表盘", "设备节点", "入口与安全", "系统设置"]) {
      expect(html).toContain(label);
    }
    for (const endpoint of ["/api/targets", "/api/sessions", "/api/public-url", "/api/oauth/clients"]) {
      expect(html).toContain(endpoint);
    }
  });

  it("目标 CRUD（GET/POST/DELETE /api/targets）与策略切换（POST /api/targets/policy）", async () => {
    const targetDir = mkdtempSync(path.join(os.tmpdir(), "nexus-target-api-"));
    try {
      const initialRes = await fetch(`${server.panelUrl}/api/targets`);
      expect(initialRes.status).toBe(200);
      const initial = (await initialRes.json()) as TargetsResponse;
      expect(initial.targets).toEqual([]);
      expect(initial.requireTargetBinding).toBe(false);
      expect(initial.defaultRoot).toBeTruthy();

      // 非法 ID / 不存在目录返回 400
      const badId = await postJson(server, "/api/targets", { id: "../evil", path: targetDir });
      expect(badId.status).toBe(400);
      const badDir = await postJson(server, "/api/targets", {
        id: "missing-dir",
        path: path.join(os.tmpdir(), "nexus-missing-target-dir-999"),
      });
      expect(badDir.status).toBe(400);

      // 新增目标
      const createdRes = await postJson(server, "/api/targets", {
        id: "demo-app",
        path: targetDir,
        label: "示例项目",
      });
      expect(createdRes.status).toBe(200);
      const created = (await createdRes.json()) as { target: TargetItem } & TargetsResponse;
      expect(created.target.id).toBe("demo-app");
      expect(created.target.label).toBe("示例项目");
      expect(path.resolve(created.target.path)).toBe(path.resolve(targetDir));
      expect(created.targets.length).toBe(1);

      // /api/status 附带 targetCount 且保留原字段
      const status = (await (await fetch(`${server.panelUrl}/api/status`)).json()) as {
        targetCount: number;
        publicUrl: string;
        service: { state: string };
      };
      expect(status.service.state).toBe("running");
      expect(status.targetCount).toBe(1);
      expect(status.publicUrl).toBe("");

      // 更新目标标签
      const updatedRes = await postJson(server, "/api/targets", {
        id: "demo-app",
        path: targetDir,
        label: "更新后的名称",
      });
      expect(updatedRes.status).toBe(200);
      const updated = (await updatedRes.json()) as { target: TargetItem };
      expect(updated.target.label).toBe("更新后的名称");

      // 策略开关：非法值 400，合法布尔值热更新落盘
      const badPolicy = await postJson(server, "/api/targets/policy", {
        requireTargetBinding: "yes",
      });
      expect(badPolicy.status).toBe(400);

      const policyOn = await postJson(server, "/api/targets/policy", {
        requireTargetBinding: true,
      });
      expect(policyOn.status).toBe(200);
      const policyBody = (await policyOn.json()) as { requireTargetBinding: boolean };
      expect(policyBody.requireTargetBinding).toBe(true);

      const diskOn = JSON.parse(readFileSync(server.configPath, "utf8")) as {
        requireTargetBinding?: boolean;
        targets?: Record<string, TargetItem>;
      };
      expect(diskOn.requireTargetBinding).toBe(true);
      expect(diskOn.targets?.["demo-app"]?.label).toBe("更新后的名称");

      // 跨站 DELETE 被 403 拒绝
      const crossDelete = await fetch(`${server.panelUrl}/api/targets/demo-app`, {
        method: "DELETE",
        headers: { Origin: "https://evil.example" },
      });
      expect(crossDelete.status).toBe(403);

      // 正常删除目标，再次删除返回 404
      const deletedRes = await fetch(`${server.panelUrl}/api/targets/demo-app`, {
        method: "DELETE",
      });
      expect(deletedRes.status).toBe(200);
      const deletedAgain = await fetch(`${server.panelUrl}/api/targets/demo-app`, {
        method: "DELETE",
      });
      expect(deletedAgain.status).toBe(404);
    } finally {
      await postJson(server, "/api/targets/policy", { requireTargetBinding: false });
      rmSync(targetDir, { recursive: true, force: true });
    }
  });

  it("POST /api/public-url 校验合法/非法公网地址（HTTPS / SSH 反向隧道）并支持清空", async () => {
    try {
      // HTTPS 域名自动规范化去掉末尾斜杠
      const setHttps = await postJson(server, "/api/public-url", {
        publicUrl: "https://vps.example.com///",
      });
      expect(setHttps.status).toBe(200);
      const httpsBody = (await setHttps.json()) as { ok: boolean; publicUrl: string };
      expect(httpsBody.publicUrl).toBe("https://vps.example.com");

      const creds = (await (await fetch(`${server.panelUrl}/api/credentials`)).json()) as {
        publicUrl: string;
      };
      expect(creds.publicUrl).toBe("https://vps.example.com/mcp");

      const status = (await (await fetch(`${server.panelUrl}/api/status`)).json()) as {
        publicUrl: string;
      };
      expect(status.publicUrl).toBe("https://vps.example.com");

      // SSH 反向隧道 / 本机反代 HTTP 地址
      const setSsh = await postJson(server, "/api/public-url", {
        publicUrl: "http://127.0.0.1:18787/",
      });
      expect(setSsh.status).toBe(200);
      expect(((await setSsh.json()) as { publicUrl: string }).publicUrl).toBe(
        "http://127.0.0.1:18787",
      );

      // 非法地址全部 400
      for (const bad of [
        { publicUrl: "ftp://invalid.example" },
        { publicUrl: "https://user:pass@vps.example.com" },
        { publicUrl: "not-a-valid-url" },
        { publicUrl: "https://has space.example" },
        { publicUrl: 12345 },
      ]) {
        const res = await postJson(server, "/api/public-url", bad);
        expect(res.status).toBe(400);
      }

      // 传空串清空并从 config.json 移除
      const cleared = await postJson(server, "/api/public-url", { publicUrl: "" });
      expect(cleared.status).toBe(200);
      expect(((await cleared.json()) as { publicUrl: string }).publicUrl).toBe("");

      const disk = JSON.parse(readFileSync(server.configPath, "utf8")) as Record<string, unknown>;
      expect(disk.publicUrl).toBeUndefined();
    } finally {
      await postJson(server, "/api/public-url", { publicUrl: "" });
    }
  });

  it("会话查询（GET /api/sessions）、目标切换（POST /api/sessions/:id/target）与主动断开（DELETE /api/sessions/:id）", async () => {
    const targetDir = mkdtempSync(path.join(os.tmpdir(), "nexus-sess-target-"));
    const { client, transport } = await connectClient(server.mcpUrl);
    const sid = transport.sessionId as string;
    expect(sid).toBeTruthy();

    try {
      await postJson(server, "/api/targets", { id: "sess-repo", path: targetDir });

      const listRes = await fetch(`${server.panelUrl}/api/sessions`);
      expect(listRes.status).toBe(200);
      const listBody = (await listRes.json()) as { sessions: SessionSummary[] };
      const found = listBody.sessions.find((s) => s.sessionId === sid);
      expect(found).toBeDefined();
      expect(found?.active).toBe(true);

      // 绑定到不存在的目标返回 404
      const missingTarget = await postJson(
        server,
        `/api/sessions/${encodeURIComponent(sid)}/target`,
        { targetId: "does-not-exist" },
      );
      expect(missingTarget.status).toBe(404);

      // 绑定到已登记目标
      const bindRes = await postJson(
        server,
        `/api/sessions/${encodeURIComponent(sid)}/target`,
        { targetId: "sess-repo" },
      );
      expect(bindRes.status).toBe(200);
      const bindBody = (await bindRes.json()) as {
        targetId: string | null;
        sessions: SessionSummary[];
      };
      expect(bindBody.targetId).toBe("sess-repo");
      expect(bindBody.sessions.find((s) => s.sessionId === sid)?.targetId).toBe("sess-repo");

      // 解绑回默认根目录
      const unbindRes = await postJson(
        server,
        `/api/sessions/${encodeURIComponent(sid)}/target`,
        { targetId: null },
      );
      expect(unbindRes.status).toBe(200);
      expect(((await unbindRes.json()) as { targetId: string | null }).targetId).toBeNull();

      // 主动终止会话
      const termRes = await fetch(`${server.panelUrl}/api/sessions/${encodeURIComponent(sid)}`, {
        method: "DELETE",
      });
      expect(termRes.status).toBe(200);

      // 再次终止返回 404
      const termAgain = await fetch(`${server.panelUrl}/api/sessions/${encodeURIComponent(sid)}`, {
        method: "DELETE",
      });
      expect(termAgain.status).toBe(404);
    } finally {
      await client.close().catch(() => undefined);
      await fetch(`${server.panelUrl}/api/targets/sess-repo`, { method: "DELETE" });
      rmSync(targetDir, { recursive: true, force: true });
    }
  }, 30_000);

  it("已授权客户端列表（GET /api/oauth/clients）与单条吊销（DELETE /api/oauth/clients/:clientId）", async () => {
    const regRes = await fetch(`http://127.0.0.1:${server.port}/oauth/register`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        client_name: "Gemini Workbench Test",
        redirect_uris: ["https://gemini.google.com/oauth/callback"],
        token_endpoint_auth_method: "client_secret_basic",
      }),
    });
    expect(regRes.status).toBe(201);
    const reg = (await regRes.json()) as { client_id: string; client_secret?: string };
    expect(reg.client_id).toBeTruthy();

    const listRes = await fetch(`${server.panelUrl}/api/oauth/clients`);
    expect(listRes.status).toBe(200);
    const listText = await listRes.text();
    if (reg.client_secret) {
      expect(listText).not.toContain(reg.client_secret);
    }
    const listBody = JSON.parse(listText) as { clients: AuthorizedClientItem[] };
    const matched = listBody.clients.find((c) => c.clientId === reg.client_id);
    expect(matched).toBeDefined();
    expect(matched?.clientName).toBe("Gemini Workbench Test");
    expect(matched?.redirectUris).toEqual(["https://gemini.google.com/oauth/callback"]);

    const revokeRes = await fetch(
      `${server.panelUrl}/api/oauth/clients/${encodeURIComponent(reg.client_id)}`,
      { method: "DELETE" },
    );
    expect(revokeRes.status).toBe(200);
    const revokeBody = (await revokeRes.json()) as {
      revoked: boolean;
      clients: AuthorizedClientItem[];
    };
    expect(revokeBody.revoked).toBe(true);
    expect(revokeBody.clients.find((c) => c.clientId === reg.client_id)).toBeUndefined();

    // 吊销不存在的客户端返回 404
    const revokeMissing = await fetch(
      `${server.panelUrl}/api/oauth/clients/${encodeURIComponent(reg.client_id)}`,
      { method: "DELETE" },
    );
    expect(revokeMissing.status).toBe(404);
  });

  it("临时外部授权目录（GET / POST /api/allowed-paths 与 remove）", async () => {
    const extDir = mkdtempSync(path.join(os.tmpdir(), "nexus-panel-ap-"));
    try {
      // 添加默认只读外部目录
      const addRes = await postJson(server, "/api/allowed-paths", { path: extDir });
      expect(addRes.status).toBe(200);
      const addBody = (await addRes.json()) as {
        allowedPaths: Array<{ path: string; readonly: boolean }>;
      };
      expect(addBody.allowedPaths.some((p) => p.path === path.resolve(extDir) && p.readonly)).toBe(
        true,
      );

      // GET /api/allowed-paths 与 GET /api/targets 都能看到
      const listRes = await fetch(`${server.panelUrl}/api/allowed-paths`);
      expect(listRes.status).toBe(200);
      const listBody = (await listRes.json()) as {
        allowedPaths: Array<{ path: string; readonly: boolean }>;
      };
      expect(listBody.allowedPaths.some((p) => p.path === path.resolve(extDir))).toBe(true);

      // 切换为可读写（去重覆盖）
      const updRes = await postJson(server, "/api/allowed-paths", {
        path: extDir,
        readonly: false,
      });
      expect(updRes.status).toBe(200);
      const updBody = (await updRes.json()) as {
        allowedPaths: Array<{ path: string; readonly: boolean }>;
      };
      const matched = updBody.allowedPaths.filter((p) => p.path === path.resolve(extDir));
      expect(matched).toHaveLength(1);
      expect(matched[0]?.readonly).toBe(false);

      // 移除授权
      const remRes = await postJson(server, "/api/allowed-paths/remove", { path: extDir });
      expect(remRes.status).toBe(200);
      const remBody = (await remRes.json()) as {
        allowedPaths: Array<{ path: string; readonly: boolean }>;
      };
      expect(remBody.allowedPaths.some((p) => p.path === path.resolve(extDir))).toBe(false);
    } finally {
      rmSync(extDir, { recursive: true, force: true });
    }
  });
});
