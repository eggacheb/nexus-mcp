import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import type { IncomingMessage } from "node:http";
import os from "node:os";
import path from "node:path";
import { afterAll, afterEach, describe, expect, it } from "vitest";
import { closeExecutor } from "../src/executor.js";
import { createMcpService } from "../src/mcpService.js";
import type { IssueMediaLinkInput } from "../src/mediaLinks.js";
import { SessionRegistry } from "../src/sessionRegistry.js";
import {
  createMockReq as createBaseMockReq,
  createMockRes,
  makeTestConfig as makeConfig,
} from "./support/httpMock.js";

function createMockReq(options: {
  method?: string;
  url?: string;
  headers?: Record<string, string>;
  body?: unknown;
}): IncomingMessage {
  return createBaseMockReq({ ...options, defaultHost: "127.0.0.1:8787" });
}

const MCP_HEADERS = {
  accept: "application/json, text/event-stream",
  "content-type": "application/json",
};

const INIT_BODY = {
  jsonrpc: "2.0",
  id: 1,
  method: "initialize",
  params: {
    protocolVersion: "2025-03-26",
    capabilities: {},
    clientInfo: { name: "target-binding-test", version: "1.0.0" },
  },
};

interface RpcToolResult {
  result?: {
    content?: Array<{ type: string; text?: string }>;
    isError?: boolean;
  };
  error?: { code: number; message: string };
}

function parseRpcBody(body: string): RpcToolResult {
  const trimmed = body.trim();
  if (trimmed.startsWith("{")) {
    return JSON.parse(trimmed) as RpcToolResult;
  }
  const dataLines = trimmed
    .split(/\r?\n/)
    .filter((line) => line.startsWith("data:"))
    .map((line) => line.slice(5).trim())
    .filter(Boolean);
  const last = dataLines[dataLines.length - 1];
  if (!last) {
    throw new Error(`无法解析 MCP 响应体: ${body.slice(0, 200)}`);
  }
  return JSON.parse(last) as RpcToolResult;
}

function toolText(rpc: RpcToolResult): string {
  return rpc.result?.content?.[0]?.text ?? "";
}

async function initSession(reg: SessionRegistry): Promise<string> {
  const res = createMockRes();
  await reg.handleMcpRequest(
    createMockReq({ method: "POST", headers: MCP_HEADERS, body: INIT_BODY }),
    res.res,
  );
  expect(res.statusCode).toBe(200);
  const sid = String(res.headers["mcp-session-id"]);
  expect(sid.length).toBeGreaterThan(10);
  return sid;
}

async function callTool(
  reg: SessionRegistry,
  sid: string,
  name: string,
  args: Record<string, unknown>,
  id = 2,
): Promise<RpcToolResult> {
  const res = createMockRes();
  await reg.handleMcpRequest(
    createMockReq({
      method: "POST",
      headers: { ...MCP_HEADERS, "mcp-session-id": sid },
      body: {
        jsonrpc: "2.0",
        id,
        method: "tools/call",
        params: { name, arguments: args },
      },
    }),
    res.res,
  );
  expect(res.statusCode).toBe(200);
  return parseRpcBody(res.body);
}

describe("多目标会话绑定与路由（target_bind / target_id / requireTargetBinding）", () => {
  const dirs: string[] = [];
  const registries: SessionRegistry[] = [];

  function makeTempDir(prefix: string): string {
    const dir = mkdtempSync(path.join(os.tmpdir(), prefix));
    dirs.push(dir);
    return dir;
  }

  function createRegistry(options: ConstructorParameters<typeof SessionRegistry>[0]): SessionRegistry {
    const reg = new SessionRegistry(options);
    registries.push(reg);
    return reg;
  }

  afterEach(async () => {
    while (registries.length > 0) {
      await registries.pop()!.stop();
    }
    while (dirs.length > 0) {
      const dir = dirs.pop()!;
      rmSync(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
    }
  });

  afterAll(async () => {
    await closeExecutor();
  });

  it("target_bind 支持查看状态与目标列表、切换绑定、拒绝未知目标与清除绑定", async () => {
    const rootDir = makeTempDir("nexus-tb-root-");
    const dirA = makeTempDir("nexus-tb-a-");
    const dirB = makeTempDir("nexus-tb-b-");
    const storePath = path.join(makeTempDir("nexus-tb-store-"), "sessions-store.json");

    const config = makeConfig({
      root: rootDir,
      targets: {
        projA: { id: "projA", nodeId: "local", path: dirA, label: "前端项目" },
        projB: { id: "projB", nodeId: "local", path: dirB, label: "后端项目" },
      },
    });

    const reg = createRegistry({
      config,
      storePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
    });

    const sid = await initSession(reg);

    // 1) 省略参数：查看未绑定状态与全部可用目标
    const status0 = await callTool(reg, sid, "target_bind", {});
    expect(status0.result?.isError).toBeFalsy();
    const text0 = toolText(status0);
    expect(text0).toContain("未绑定");
    expect(text0).toContain("projA");
    expect(text0).toContain("projB");
    expect(text0).toContain("前端项目");

    // 2) 绑定到 projA
    const bindA = await callTool(reg, sid, "target_bind", { target_id: "projA" });
    expect(bindA.result?.isError).toBeFalsy();
    const textA = toolText(bindA);
    expect(textA).toContain("projA");
    expect(textA).toContain(dirA);
    expect(textA).toContain("Shell：");
    expect(reg.getSessionTarget(sid)).toBe("projA");

    // 3) 绑定不存在的目标：fail-closed 并列出可用目标，且保留原绑定
    const bindMissing = await callTool(reg, sid, "target_bind", { target_id: "ghost" });
    expect(bindMissing.result?.isError).toBe(true);
    const missingText = toolText(bindMissing);
    expect(missingText).toContain("ghost");
    expect(missingText).toContain("projA");
    expect(missingText).toContain("projB");
    expect(reg.getSessionTarget(sid)).toBe("projA");

    // 4) 同时传 target_id 与 clear: true 报错
    const conflict = await callTool(reg, sid, "target_bind", { target_id: "projB", clear: true });
    expect(conflict.result?.isError).toBe(true);

    // 5) clear: true 清除绑定
    const cleared = await callTool(reg, sid, "target_bind", { clear: true });
    expect(cleared.result?.isError).toBeFalsy();
    expect(toolText(cleared)).toContain("已清除");
    expect(reg.getSessionTarget(sid)).toBeUndefined();
  });

  it("多会话并发绑定不同目标互不串味，显式 target_id 仅单次覆盖不改会话绑定", async () => {
    const rootDir = makeTempDir("nexus-tb-root-");
    const dirA = makeTempDir("nexus-tb-a-");
    const dirB = makeTempDir("nexus-tb-b-");
    const storePath = path.join(makeTempDir("nexus-tb-store-"), "sessions-store.json");

    writeFileSync(path.join(rootDir, "marker.txt"), "FROM_DEFAULT_ROOT\n", "utf8");
    writeFileSync(path.join(dirA, "marker.txt"), "FROM_TARGET_A\n", "utf8");
    writeFileSync(path.join(dirB, "marker.txt"), "FROM_TARGET_B\n", "utf8");
    // 1x1 PNG 供媒体链多根透传校验
    const tinyPng = Buffer.from(
      "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aK1cAAAAASUVORK5CYII=",
      "base64",
    );
    writeFileSync(path.join(dirA, "pixel.png"), tinyPng);

    const issuedMediaInputs: IssueMediaLinkInput[] = [];
    const config = makeConfig({
      root: rootDir,
      targets: {
        projA: { id: "projA", nodeId: "local", path: dirA },
        projB: { id: "projB", nodeId: "local", path: dirB },
      },
    });

    const reg = createRegistry({
      config,
      storePath,
      publicBaseUrl: () => "https://example.test",
      issueMediaLink: (input) => {
        issuedMediaInputs.push(input);
        return { url: "https://example.test/media/fake-token", expiresAt: Date.now() + 180_000 };
      },
    });

    const sidA = await initSession(reg);
    const sidB = await initSession(reg);

    await callTool(reg, sidA, "target_bind", { target_id: "projA" });
    await callTool(reg, sidB, "target_bind", { target_id: "projB" });

    // 并发读取同名相对路径 marker.txt，必须各自命中独立根目录
    const [resA, resB] = await Promise.all([
      callTool(reg, sidA, "read", { path: "marker.txt" }, 10),
      callTool(reg, sidB, "read", { path: "marker.txt" }, 11),
    ]);
    expect(resA.result?.isError).toBeFalsy();
    expect(resB.result?.isError).toBeFalsy();
    expect(toolText(resA)).toContain("FROM_TARGET_A");
    expect(toolText(resB)).toContain("FROM_TARGET_B");

    // 显式 target_id 单次覆盖会话 A 的绑定去读 projB
    const overrideRes = await callTool(reg, sidA, "read", { path: "marker.txt", target_id: "projB" }, 12);
    expect(overrideRes.result?.isError).toBeFalsy();
    expect(toolText(overrideRes)).toContain("FROM_TARGET_B");
    // 会话 A 原绑定不变
    expect(reg.getSessionTarget(sidA)).toBe("projA");

    // 读取目标目录内的位图时，issueMediaLink 必须收到目标 root 与 nodeId
    const mediaRes = await callTool(reg, sidA, "read", { path: "pixel.png" }, 13);
    expect(mediaRes.result?.isError).toBeFalsy();
    expect(issuedMediaInputs.length).toBe(1);
    expect(issuedMediaInputs[0]?.root).toBe(dirA);
    expect(issuedMediaInputs[0]?.nodeId).toBe("local");
  });

  it("目标不存在 fail-closed，远端节点提示 Phase 2 支持，requireTargetBinding 强制拦截未绑定会话", async () => {
    const rootDir = makeTempDir("nexus-tb-root-");
    const dirA = makeTempDir("nexus-tb-a-");
    const storePath = path.join(makeTempDir("nexus-tb-store-"), "sessions-store.json");

    writeFileSync(path.join(rootDir, "marker.txt"), "DEFAULT_ROOT_SECRET\n", "utf8");
    writeFileSync(path.join(dirA, "marker.txt"), "TARGET_A_OK\n", "utf8");

    const config = makeConfig({
      root: rootDir,
      requireTargetBinding: true,
      targets: {
        projA: { id: "projA", nodeId: "local", path: dirA },
        remoteBox: { id: "remoteBox", nodeId: "edge-1", path: "/srv/app" },
      },
    });

    const reg = createRegistry({
      config,
      storePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
    });

    const sid = await initSession(reg);

    // 1) requireTargetBinding=true 且未绑定、未传 target_id：报错提示先调用 target_bind，不泄露 root 内容
    const unboundRead = await callTool(reg, sid, "read", { path: "marker.txt" });
    expect(unboundRead.result?.isError).toBe(true);
    expect(toolText(unboundRead)).toContain("target_bind");
    expect(toolText(unboundRead)).not.toContain("DEFAULT_ROOT_SECRET");

    // 2) 显式传不存在的 target_id：fail-closed 并列出可用目标，绝不静默回退到 config.root
    const unknownRead = await callTool(reg, sid, "read", { path: "marker.txt", target_id: "missing-proj" });
    expect(unknownRead.result?.isError).toBe(true);
    expect(toolText(unknownRead)).toContain("missing-proj");
    expect(toolText(unknownRead)).toContain("projA");
    expect(toolText(unknownRead)).not.toContain("DEFAULT_ROOT_SECRET");

    // 3) 显式传远端节点目标：明确提示 Phase 2 支持
    const remoteRead = await callTool(reg, sid, "read", { path: "marker.txt", target_id: "remoteBox" });
    expect(remoteRead.result?.isError).toBe(true);
    expect(toolText(remoteRead)).toContain("Phase 2");

    // 4) 显式传合法本地目标可正常读取
    const explicitOk = await callTool(reg, sid, "read", { path: "marker.txt", target_id: "projA" });
    expect(explicitOk.result?.isError).toBeFalsy();
    expect(toolText(explicitOk)).toContain("TARGET_A_OK");

    // 5) 绑定后省略 target_id 也可正常读取；移除该目标后会话访问 fail-closed
    await callTool(reg, sid, "target_bind", { target_id: "projA" });
    const boundOk = await callTool(reg, sid, "read", { path: "marker.txt" });
    expect(boundOk.result?.isError).toBeFalsy();
    expect(toolText(boundOk)).toContain("TARGET_A_OK");

    delete config.targets?.projA;
    const staleBoundRead = await callTool(reg, sid, "read", { path: "marker.txt" });
    expect(staleBoundRead.result?.isError).toBe(true);
    expect(toolText(staleBoundRead)).toContain("projA");
    expect(toolText(staleBoundRead)).not.toContain("DEFAULT_ROOT_SECRET");
  });
});

describe("McpService 契约与 publicUrl 优先级", () => {
  const dirs: string[] = [];
  const originalConfigEnv = process.env.NEXUS_MCP_CONFIG;

  afterEach(() => {
    if (originalConfigEnv === undefined) {
      delete process.env.NEXUS_MCP_CONFIG;
    } else {
      process.env.NEXUS_MCP_CONFIG = originalConfigEnv;
    }
    while (dirs.length > 0) {
      const dir = dirs.pop()!;
      rmSync(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
    }
  });

  it("publicBaseUrl 优先级为 config.publicUrl > activePublicUrlProvider > config.tunnelUrl > loopback，且修改 targets/publicUrl/requireTargetBinding 不触发服务重启", async () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "nexus-svc-public-url-"));
    const targetDir = mkdtempSync(path.join(os.tmpdir(), "nexus-svc-target-"));
    dirs.push(tmpDir, targetDir);
    process.env.NEXUS_MCP_CONFIG = path.join(tmpDir, "config.json");

    const config = makeConfig({
      root: tmpDir,
      port: 18787,
      panelPort: 18788,
      tunnelUrl: "https://tunnel.example.com/",
      publicUrl: "https://vps.example.com/",
    });

    const service = createMcpService(config);
    let providerUrl: string | undefined = "https://quick.trycloudflare.com/";
    service.setActivePublicUrlProvider(() => providerUrl);

    // 1) config.publicUrl 最高优先（自动去末尾斜杠）
    expect(service.oauthInfo().url).toBe("https://vps.example.com/oauth/authorize");

    // 2) 清空 publicUrl 后回落到 activePublicUrlProvider
    const reload1 = await service.reloadRuntimeConfig({ ...config, publicUrl: undefined });
    expect(reload1.restartedService).toBe(false);
    expect(service.oauthInfo().url).toBe("https://quick.trycloudflare.com/oauth/authorize");

    // 3) provider 返回 undefined 时回落到 config.tunnelUrl
    providerUrl = undefined;
    expect(service.oauthInfo().url).toBe("https://tunnel.example.com/oauth/authorize");

    // 4) tunnelUrl 也清空时回落到本机回环地址
    const reload2 = await service.reloadRuntimeConfig({
      ...config,
      publicUrl: undefined,
      tunnelUrl: undefined,
      requireTargetBinding: true,
    });
    expect(reload2.restartedService).toBe(false);
    expect(service.oauthInfo().url).toBe("http://127.0.0.1:18787/oauth/authorize");

    // 5) 验证新增 McpService 导出契约方法可用
    const created = await service.targets.upsert({
      id: "demo",
      path: targetDir,
      label: "Demo Target",
    });
    expect(created).toEqual({
      id: "demo",
      nodeId: "local",
      path: path.resolve(targetDir),
      label: "Demo Target",
    });
    expect(service.targets.list().map((t) => t.id)).toEqual(["demo"]);
    expect(service.listSessions()).toEqual([]);
    expect(service.setSessionTarget("missing-sid", "demo")).toBe(false);
    expect(await service.terminateSession("missing-sid")).toBe(false);
    expect(service.listAuthorizedClients()).toEqual([]);
    expect(service.revokeAuthorizedClient("missing-client")).toBe(false);
  });
});

describe("临时外部授权目录（allowedPaths）", () => {
  const dirs: string[] = [];

  afterEach(() => {
    while (dirs.length > 0) {
      const dir = dirs.pop()!;
      rmSync(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
    }
  });

  it("只读外部目录允许 read/glob/grep，拒绝 write/edit/bash；可读写允许 write；兄弟目录前缀不被误放行", async () => {
    const baseDir = mkdtempSync(path.join(os.tmpdir(), "nexus-ap-base-"));
    const extParent = mkdtempSync(path.join(os.tmpdir(), "nexus-ap-ext-"));
    const roDir = path.join(extParent, "study");
    const siblingDir = path.join(extParent, "study2");
    const rwDir = path.join(extParent, "writable");
    dirs.push(baseDir, extParent);

    const { mkdirSync } = await import("node:fs");
    mkdirSync(roDir, { recursive: true });
    mkdirSync(siblingDir, { recursive: true });
    mkdirSync(rwDir, { recursive: true });
    writeFileSync(path.join(roDir, "theme.css"), ".btn { color: #1677ff; }\n", "utf8");
    writeFileSync(path.join(siblingDir, "secret.txt"), "SIBLING_SECRET", "utf8");

    const config = makeConfig({
      root: baseDir,
      allowedPaths: [
        { path: roDir, readonly: true },
        { path: rwDir, readonly: false },
      ],
    });
    const reg = new SessionRegistry({
      config,
      storePath: path.join(baseDir, ".sessions.json"),
      publicBaseUrl: () => "http://127.0.0.1:8787",
    });

    try {
      const sid = await initSession(reg);

      // 1) 只读外部目录：read / glob / grep 均放行
      const readRes = await callTool(reg, sid, "read", { path: path.join(roDir, "theme.css") });
      expect(readRes.result?.isError).not.toBe(true);
      expect(toolText(readRes)).toContain("#1677ff");

      const globRes = await callTool(reg, sid, "glob", { pattern: "*.css", path: roDir });
      expect(globRes.result?.isError).not.toBe(true);
      expect(toolText(globRes)).toContain("theme.css");

      const grepRes = await callTool(reg, sid, "grep", { pattern: "1677ff", path: roDir });
      expect(grepRes.result?.isError).not.toBe(true);
      expect(toolText(grepRes)).toContain("theme.css");

      // 2) 只读外部目录：write / edit / bash 均拒绝
      const writeBlocked = await callTool(reg, sid, "write", {
        path: path.join(roDir, "new.txt"),
        content: "nope",
      });
      expect(writeBlocked.result?.isError).toBe(true);
      expect(toolText(writeBlocked)).toContain("只读");

      const editBlocked = await callTool(reg, sid, "edit", {
        path: path.join(roDir, "theme.css"),
        old_string: "#1677ff",
        new_string: "#000000",
      });
      expect(editBlocked.result?.isError).toBe(true);
      expect(toolText(editBlocked)).toContain("只读");

      const bashBlocked = await callTool(reg, sid, "bash", {
        command: "echo hi",
        cwd: roDir,
      });
      expect(bashBlocked.result?.isError).toBe(true);
      expect(toolText(bashBlocked)).toContain("只读");

      // 3) 兄弟目录前缀 study2 不被 study 误放行
      const siblingBlocked = await callTool(reg, sid, "read", {
        path: path.join(siblingDir, "secret.txt"),
      });
      expect(siblingBlocked.result?.isError).toBe(true);
      expect(toolText(siblingBlocked)).not.toContain("SIBLING_SECRET");

      // 4) 可读写外部目录允许 write + read
      const rwFile = path.join(rwDir, "ok.txt");
      const writeOk = await callTool(reg, sid, "write", { path: rwFile, content: "ALLOWED_RW" });
      expect(writeOk.result?.isError).not.toBe(true);
      const readRw = await callTool(reg, sid, "read", { path: rwFile });
      expect(readRw.result?.isError).not.toBe(true);
      expect(toolText(readRw)).toContain("ALLOWED_RW");
    } finally {
      await reg.stop();
    }
  });
});
