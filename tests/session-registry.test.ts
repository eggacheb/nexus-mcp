import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import type { IncomingMessage } from "node:http";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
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

const INIT_BODY = {
  jsonrpc: "2.0",
  id: 1,
  method: "initialize",
  params: {
    protocolVersion: "2025-03-26",
    capabilities: {},
    clientInfo: { name: "unit-test", version: "1.0.0" },
  },
};

const LIST_TOOLS_BODY = {
  jsonrpc: "2.0",
  id: 2,
  method: "tools/list",
  params: {},
};

interface DiskSessionRecord {
  lastSeen: number;
  targetId?: string;
}

const MCP_HEADERS = {
  accept: "application/json, text/event-stream",
  "content-type": "application/json",
};

describe("SessionRegistry 纯内存单测", () => {
  const dirs: string[] = [];
  const registries: SessionRegistry[] = [];

  function makeTempStore(): string {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nexus-session-reg-"));
    dirs.push(dir);
    return path.join(dir, "sessions-store.json");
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

  it("支持 initialize 签发、stop() 默认保留持久化索引、重启透明恢复、恢复态 GET 回 405 与超 7 天 404", async () => {
    let now = 1_700_000_000_000;
    const storePath = makeTempStore();
    const config = makeConfig();

    const reg1 = createRegistry({
      config,
      storePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
      now: () => now,
    });

    // 1) initialize 签发新会话
    const initRes = createMockRes();
    await reg1.handleMcpRequest(createMockReq({ method: "POST", headers: MCP_HEADERS, body: INIT_BODY }), initRes.res);
    expect(initRes.statusCode).toBe(200);
    const sid = String(initRes.headers["mcp-session-id"]);
    expect(sid.length).toBeGreaterThan(10);
    expect(reg1.count()).toBe(1);

    // 在 60 秒节流窗内推进时间并发起活跃 POST：此时尚未触发节流刷盘，磁盘仍是旧时间
    const initTime = now;
    now += 5_000;
    const activePost = createMockRes();
    await reg1.handleMcpRequest(
      createMockReq({
        method: "POST",
        headers: { ...MCP_HEADERS, "mcp-session-id": sid },
        body: LIST_TOOLS_BODY,
      }),
      activePost.res,
    );
    expect(activePost.statusCode).toBe(200);
    const beforeStopSaved = JSON.parse(readFileSync(storePath, "utf8")) as Record<string, DiskSessionRecord>;
    expect(beforeStopSaved[sid]?.lastSeen).toBe(initTime);

    // 2) stop() 必须在释放内存会话前强制刷盘，把节流窗内的最新活跃时间戳写入磁盘
    await reg1.stop();
    expect(reg1.count()).toBe(0);
    const saved = JSON.parse(readFileSync(storePath, "utf8")) as Record<string, DiskSessionRecord>;
    expect(saved[sid]?.lastSeen).toBe(now);

    // 3) 模拟重启后的新实例，2 天后仍可 POST 透明恢复，且 GET 返回 405 Allow: POST, DELETE
    now += 2 * 24 * 60 * 60 * 1000;
    const reg2 = createRegistry({
      config,
      storePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
      now: () => now,
    });
    const resumedPost = createMockRes();
    await reg2.handleMcpRequest(
      createMockReq({
        method: "POST",
        headers: { ...MCP_HEADERS, "mcp-session-id": sid },
        body: LIST_TOOLS_BODY,
      }),
      resumedPost.res,
    );
    expect(resumedPost.statusCode).toBe(200);
    expect(resumedPost.headers["mcp-session-id"]).toBe(sid);
    expect(resumedPost.body).toContain("read");

    const resumedGet = createMockRes();
    await reg2.handleMcpRequest(
      createMockReq({
        method: "GET",
        headers: { accept: "text/event-stream", "mcp-session-id": sid },
      }),
      resumedGet.res,
    );
    expect(resumedGet.statusCode).toBe(405);
    expect(resumedGet.headers["allow"]).toBe("POST, DELETE");

    // 4) 推进超过 7 天后失效，返回 404
    now += 8 * 24 * 60 * 60 * 1000;
    const expiredPost = createMockRes();
    await reg2.handleMcpRequest(
      createMockReq({
        method: "POST",
        headers: { ...MCP_HEADERS, "mcp-session-id": sid },
        body: LIST_TOOLS_BODY,
      }),
      expiredPost.res,
    );
    expect(expiredPost.statusCode).toBe(404);
    await reg2.stop();
  });

  it("30 分钟空闲扫描仅释放内存实例不遗忘持久化索引，之后 POST 可透明恢复", async () => {
    let now = 1_700_000_000_000;
    const storePath = makeTempStore();
    const reg = createRegistry({
      config: makeConfig(),
      storePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
      now: () => now,
    });

    const initRes = createMockRes();
    await reg.handleMcpRequest(createMockReq({ method: "POST", headers: MCP_HEADERS, body: INIT_BODY }), initRes.res);
    const sid = String(initRes.headers["mcp-session-id"]);
    expect(reg.count()).toBe(1);

    // 推进 31 分钟并执行空闲扫描
    now += 31 * 60 * 1000;
    await reg.sweepIdle();
    expect(reg.count()).toBe(0);

    // 仍可通过持久化索引透明恢复
    const resumed = createMockRes();
    await reg.handleMcpRequest(
      createMockReq({
        method: "POST",
        headers: { ...MCP_HEADERS, "mcp-session-id": sid },
        body: LIST_TOOLS_BODY,
      }),
      resumed.res,
    );
    expect(resumed.statusCode).toBe(200);
    expect(resumed.body).toContain("read");
    await reg.stop();
  });

  it("携带旧/失效或仍在持久化索引内的 Mcp-Session-Id 重试 initialize 时忽略旧头并签发新会话", async () => {
    const storePath = makeTempStore();
    const reg1 = createRegistry({
      config: makeConfig(),
      storePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
    });

    // 1) 不存在于索引的失效 sid
    const staleSid = "stale-expired-sid-00000001";
    const initRes = createMockRes();
    await reg1.handleMcpRequest(
      createMockReq({
        method: "POST",
        headers: { ...MCP_HEADERS, "mcp-session-id": staleSid },
        body: INIT_BODY,
      }),
      initRes.res,
    );
    expect(initRes.statusCode).toBe(200);
    const persistedSid = String(initRes.headers["mcp-session-id"]);
    expect(persistedSid).not.toBe(staleSid);
    await reg1.stop();

    // 2) 重启后 persistedSid 仍在持久化索引中，客户端带该旧头重发 initialize 必须签发新会话而非走恢复分支
    const reg2 = createRegistry({
      config: makeConfig(),
      storePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
    });
    const reInitRes = createMockRes();
    await reg2.handleMcpRequest(
      createMockReq({
        method: "POST",
        headers: { ...MCP_HEADERS, "mcp-session-id": persistedSid },
        body: INIT_BODY,
      }),
      reInitRes.res,
    );
    expect(reInitRes.statusCode).toBe(200);
    const brandNewSid = String(reInitRes.headers["mcp-session-id"]);
    expect(brandNewSid).toBeTruthy();
    expect(brandNewSid).not.toBe(persistedSid);
    expect(reg2.count()).toBe(1);
    await reg2.stop();
  });

  it("支持无凭据已知 sid DELETE 兼容，显式 DELETE 与 revokeAll 后再请求返回 404", async () => {
    const storePath = makeTempStore();
    const config = makeConfig();
    const reg = createRegistry({
      config,
      storePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
    });

    // 签发会话 A 与会话 B
    const initA = createMockRes();
    await reg.handleMcpRequest(createMockReq({ method: "POST", headers: MCP_HEADERS, body: INIT_BODY }), initA.res);
    const sidA = String(initA.headers["mcp-session-id"]);

    const initB = createMockRes();
    await reg.handleMcpRequest(createMockReq({ method: "POST", headers: MCP_HEADERS, body: INIT_BODY }), initB.res);
    const sidB = String(initB.headers["mcp-session-id"]);

    // 未知 sid 的无凭据 DELETE 不拦截（返回 false 交给后续 401）
    const unknownDel = createMockRes();
    expect(
      await reg.tryUnauthenticatedDelete(
        createMockReq({ method: "DELETE", headers: { "mcp-session-id": "unknown-sid" } }),
        unknownDel.res,
      ),
    ).toBe(false);

    // 已知 sidA 携带错误 Authorization 头不拦截（返回 false 落入鉴权与防爆破）
    const wrongTokDel = createMockRes();
    expect(
      await reg.tryUnauthenticatedDelete(
        createMockReq({
          method: "DELETE",
          headers: { "mcp-session-id": sidA, authorization: "Bearer wrong-token" },
        }),
        wrongTokDel.res,
      ),
    ).toBe(false);

    // 已知 sidA 的无凭据 DELETE 返回 200 并彻底遗忘
    const knownDel = createMockRes();
    expect(
      await reg.tryUnauthenticatedDelete(
        createMockReq({ method: "DELETE", headers: { "mcp-session-id": sidA } }),
        knownDel.res,
      ),
    ).toBe(true);
    expect(knownDel.statusCode).toBe(200);

    const afterDelA = createMockRes();
    await reg.handleMcpRequest(
      createMockReq({
        method: "POST",
        headers: { ...MCP_HEADERS, "mcp-session-id": sidA },
        body: LIST_TOOLS_BODY,
      }),
      afterDelA.res,
    );
    expect(afterDelA.statusCode).toBe(404);

    // revokeAll 清空全部活跃与持久化会话（此时 sidB 仍在内存中活跃）
    const closed = await reg.revokeAll();
    expect(closed).toBe(1);
    expect(reg.count()).toBe(0);
    expect(JSON.parse(readFileSync(storePath, "utf8"))).toEqual({});

    const afterRevokeB = createMockRes();
    await reg.handleMcpRequest(
      createMockReq({
        method: "POST",
        headers: { ...MCP_HEADERS, "mcp-session-id": sidB },
        body: LIST_TOOLS_BODY,
      }),
      afterRevokeB.res,
    );
    expect(afterRevokeB.statusCode).toBe(404);

    // 仅存在于持久化索引的 sid（重启后）无凭据 DELETE 也返回 true + 200 并从磁盘遗忘
    const initC = createMockRes();
    await reg.handleMcpRequest(createMockReq({ method: "POST", headers: MCP_HEADERS, body: INIT_BODY }), initC.res);
    const sidC = String(initC.headers["mcp-session-id"]);
    await reg.stop();

    const regAfterRestart = createRegistry({
      config,
      storePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
    });
    const persistedDel = createMockRes();
    expect(
      await regAfterRestart.tryUnauthenticatedDelete(
        createMockReq({ method: "DELETE", headers: { "mcp-session-id": sidC } }),
        persistedDel.res,
      ),
    ).toBe(true);
    expect(persistedDel.statusCode).toBe(200);
    expect((JSON.parse(readFileSync(storePath, "utf8")) as Record<string, number>)[sidC]).toBeUndefined();
    await regAfterRestart.stop();
  });

  it("鉴权后的显式 DELETE /mcp 立即遗忘活跃会话与仅持久化会话，后续 POST 返回 404", async () => {
    const storePath = makeTempStore();
    const config = makeConfig();
    const reg1 = createRegistry({
      config,
      storePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
    });

    // 1) 活跃会话经 handleMcpRequest 显式 DELETE
    const initActive = createMockRes();
    await reg1.handleMcpRequest(
      createMockReq({ method: "POST", headers: MCP_HEADERS, body: INIT_BODY }),
      initActive.res,
    );
    const activeSid = String(initActive.headers["mcp-session-id"]);

    const delActive = createMockRes();
    await reg1.handleMcpRequest(
      createMockReq({ method: "DELETE", headers: { "mcp-session-id": activeSid } }),
      delActive.res,
    );
    expect(delActive.statusCode).toBe(200);
    expect(reg1.count()).toBe(0);

    const afterDelActive = createMockRes();
    await reg1.handleMcpRequest(
      createMockReq({
        method: "POST",
        headers: { ...MCP_HEADERS, "mcp-session-id": activeSid },
        body: LIST_TOOLS_BODY,
      }),
      afterDelActive.res,
    );
    expect(afterDelActive.statusCode).toBe(404);

    // 2) 仅持久化会话（重启后未在内存表）经 handleMcpRequest 显式 DELETE
    const initPersisted = createMockRes();
    await reg1.handleMcpRequest(
      createMockReq({ method: "POST", headers: MCP_HEADERS, body: INIT_BODY }),
      initPersisted.res,
    );
    const persistedSid = String(initPersisted.headers["mcp-session-id"]);
    await reg1.stop();

    const reg2 = createRegistry({
      config,
      storePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
    });
    const delPersisted = createMockRes();
    await reg2.handleMcpRequest(
      createMockReq({ method: "DELETE", headers: { "mcp-session-id": persistedSid } }),
      delPersisted.res,
    );
    expect(delPersisted.statusCode).toBe(200);

    const afterDelPersisted = createMockRes();
    await reg2.handleMcpRequest(
      createMockReq({
        method: "POST",
        headers: { ...MCP_HEADERS, "mcp-session-id": persistedSid },
        body: LIST_TOOLS_BODY,
      }),
      afterDelPersisted.res,
    );
    expect(afterDelPersisted.statusCode).toBe(404);
    await reg2.stop();
  });

  it("保留 01b50a7 不变量：500 条淘汰按最近活跃清理，且写盘失败不推进节流时间戳", async () => {
    let now = 1_700_000_000_000;
    const storePath = makeTempStore();
    // 预置 500 条旧记录，时间戳递增
    const seed: Record<string, number> = {};
    for (let i = 0; i < 500; i++) {
      seed[`seed-sid-${String(i).padStart(4, "0")}`] = now - (500 - i) * 1000;
    }
    writeFileSync(storePath, JSON.stringify(seed), "utf8");

    const reg = createRegistry({
      config: makeConfig(),
      storePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
      now: () => now,
    });

    // 新增第 501 条应淘汰最旧的 seed-sid-0000
    const initRes = createMockRes();
    await reg.handleMcpRequest(createMockReq({ method: "POST", headers: MCP_HEADERS, body: INIT_BODY }), initRes.res);
    const saved = JSON.parse(readFileSync(storePath, "utf8")) as Record<string, DiskSessionRecord>;
    expect(Object.keys(saved).length).toBe(500);
    expect(saved["seed-sid-0000"]).toBeUndefined();
    expect(saved["seed-sid-0001"]?.lastSeen).toBeDefined();

    // 验证写盘失败不推进节流时间戳：用指向非目录父路径的 storePath 模拟写失败
    const blockedDir = mkdtempSync(path.join(os.tmpdir(), "nexus-session-fail-"));
    dirs.push(blockedDir);
    const blockingFile = path.join(blockedDir, "not-a-dir");
    writeFileSync(blockingFile, "block", "utf8");
    const badStorePath = path.join(blockingFile, "sessions-store.json");

    const regFail = createRegistry({
      config: makeConfig(),
      storePath: badStorePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
      now: () => now,
    });
    const initFail = createMockRes();
    await regFail.handleMcpRequest(
      createMockReq({ method: "POST", headers: MCP_HEADERS, body: INIT_BODY }),
      initFail.res,
    );
    expect(initFail.statusCode).toBe(200);
    const sidFail = String(initFail.headers["mcp-session-id"]);

    // 写盘失败后移除阻塞文件、在 10 秒内（小于 60s 节流间隔）再次请求，因上次写盘失败未推进 lastPersistedAt，应立即落盘成功
    rmSync(blockingFile, { force: true });
    now += 10_000;
    const nextRes = createMockRes();
    await regFail.handleMcpRequest(
      createMockReq({
        method: "POST",
        headers: { ...MCP_HEADERS, "mcp-session-id": sidFail },
        body: LIST_TOOLS_BODY,
      }),
      nextRes.res,
    );
    expect(nextRes.statusCode).toBe(200);
    const recoveredDisk = JSON.parse(readFileSync(badStorePath, "utf8")) as Record<string, DiskSessionRecord>;
    expect(recoveredDisk[sidFail]?.lastSeen).toBe(now);

    // 正常写盘成功后，< 60s 的请求应命中节流（不改写磁盘时间戳），>= 60s 后才刷盘
    const persistedTs = now;
    now += 30_000;
    const throttledRes = createMockRes();
    await regFail.handleMcpRequest(
      createMockReq({
        method: "POST",
        headers: { ...MCP_HEADERS, "mcp-session-id": sidFail },
        body: LIST_TOOLS_BODY,
      }),
      throttledRes.res,
    );
    expect(throttledRes.statusCode).toBe(200);
    expect(
      (JSON.parse(readFileSync(badStorePath, "utf8")) as Record<string, DiskSessionRecord>)[sidFail]?.lastSeen,
    ).toBe(persistedTs);

    now += 35_000;
    const flushedRes = createMockRes();
    await regFail.handleMcpRequest(
      createMockReq({
        method: "POST",
        headers: { ...MCP_HEADERS, "mcp-session-id": sidFail },
        body: LIST_TOOLS_BODY,
      }),
      flushedRes.res,
    );
    expect(flushedRes.statusCode).toBe(200);
    expect(
      (JSON.parse(readFileSync(badStorePath, "utf8")) as Record<string, DiskSessionRecord>)[sidFail]?.lastSeen,
    ).toBe(now);

    await reg.stop();
    await regFail.stop();
  });

  it("磁盘会话索引为非对象 JSON（如数组）时安全忽略，sweepIdle 清理超 7 天记录，且 start()/stop() 幂等清理定时器", async () => {
    const storePath = makeTempStore();
    let now = 1_700_000_000_000;
    writeFileSync(storePath, JSON.stringify([now]), "utf8");

    const reg = createRegistry({
      config: makeConfig(),
      storePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
      now: () => now,
    });
    try {
      reg.start();
      reg.start();

      // 纯空白 Mcp-Session-Id 应按缺少头处理返回 400 而非误判未知会话 404
      const blankSid = createMockRes();
      await reg.handleMcpRequest(
        createMockReq({
          method: "POST",
          headers: { ...MCP_HEADERS, "mcp-session-id": "   " },
          body: LIST_TOOLS_BODY,
        }),
        blankSid.res,
      );
      expect(blankSid.statusCode).toBe(400);

      // 数组索引 "0" 不应被当作有效持久化会话
      const probe = createMockRes();
      await reg.handleMcpRequest(
        createMockReq({
          method: "POST",
          headers: { ...MCP_HEADERS, "mcp-session-id": "0" },
          body: LIST_TOOLS_BODY,
        }),
        probe.res,
      );
      expect(probe.statusCode).toBe(404);

      // 新建会话后推进超 7 天，sweepIdle 应主动从内存与磁盘清除过期记录
      const initRes = createMockRes();
      await reg.handleMcpRequest(
        createMockReq({ method: "POST", headers: MCP_HEADERS, body: INIT_BODY }),
        initRes.res,
      );
      const expiredSid = String(initRes.headers["mcp-session-id"]);
      now += 7 * 24 * 60 * 60 * 1000 + 1_000;
      await reg.sweepIdle();
      expect((JSON.parse(readFileSync(storePath, "utf8")) as Record<string, DiskSessionRecord>)[expiredSid]).toBeUndefined();
    } finally {
      await reg.stop();
    }
  });

  it("兼容旧格式 sessions-store.json 读取并升级写盘，支持 targetId 持久化与 30 分钟空闲恢复保留绑定", async () => {
    let now = 1_700_000_000_000;
    const storePath = makeTempStore();
    const legacySid = "legacy-sid-00000001";
    const targetDir = mkdtempSync(path.join(os.tmpdir(), "nexus-session-target-"));
    dirs.push(targetDir);

    // 预置旧格式 { [sid]: number }
    writeFileSync(storePath, JSON.stringify({ [legacySid]: now - 10_000 }), "utf8");

    const config = makeConfig({
      targets: {
        projA: { id: "projA", nodeId: "local", path: targetDir, label: "Project A" },
      },
    });

    const reg1 = createRegistry({
      config,
      storePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
      now: () => now,
    });

    // 1) 旧格式会话能被正确读取并出现在 listSessions（10 秒前刚活跃，判为活跃）
    const initialList = reg1.listSessions();
    expect(initialList).toEqual([
      { sessionId: legacySid, active: true, lastSeen: now - 10_000 },
    ]);

    // 2) 新建活跃会话并绑定目标 projA，立即落盘为新格式
    const initRes = createMockRes();
    await reg1.handleMcpRequest(createMockReq({ method: "POST", headers: MCP_HEADERS, body: INIT_BODY }), initRes.res);
    expect(initRes.statusCode).toBe(200);
    const activeSid = String(initRes.headers["mcp-session-id"]);

    expect(reg1.setSessionTarget(activeSid, "projA")).toBe(true);
    expect(reg1.getSessionTarget(activeSid)).toBe("projA");
    expect(reg1.setSessionTarget("non-existent-sid", "projA")).toBe(false);

    const diskAfterBind = JSON.parse(readFileSync(storePath, "utf8")) as Record<string, DiskSessionRecord>;
    expect(diskAfterBind[legacySid]).toEqual({ lastSeen: now - 10_000 });
    expect(diskAfterBind[activeSid]).toEqual({ lastSeen: now, targetId: "projA" });

    // 3) 推进 31 分钟触发空闲回收：内存实例释放，但持久化索引与 targetId 完好保留
    now += 31 * 60 * 1000;
    await reg1.sweepIdle();
    expect(reg1.count()).toBe(0);
    expect(reg1.getSessionTarget(activeSid)).toBe("projA");

    // 4) 通过 handleResumedPost() 调用 target_bind（无参查看状态），应看到仍绑定在 projA
    const resumedStatus = createMockRes();
    await reg1.handleMcpRequest(
      createMockReq({
        method: "POST",
        headers: { ...MCP_HEADERS, "mcp-session-id": activeSid },
        body: {
          jsonrpc: "2.0",
          id: 3,
          method: "tools/call",
          params: { name: "target_bind", arguments: {} },
        },
      }),
      resumedStatus.res,
    );
    expect(resumedStatus.statusCode).toBe(200);
    expect(resumedStatus.body).toContain("projA");
    expect(resumedStatus.body).toContain("Project A");

    // 5) 停机并重启新实例，确认新格式读盘仍保留 targetId；刚活跃在 5 分钟内仍判为活跃
    await reg1.stop();
    const reg2 = createRegistry({
      config,
      storePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
      now: () => now,
    });
    expect(reg2.getSessionTarget(activeSid)).toBe("projA");
    const listedAfterRestart = reg2.listSessions();
    expect(listedAfterRestart.find((s) => s.sessionId === activeSid)).toEqual({
      sessionId: activeSid,
      active: true,
      lastSeen: now,
      targetId: "projA",
    });

    // 清除绑定并验证落盘去除 targetId
    expect(reg2.setSessionTarget(activeSid, null)).toBe(true);
    expect(reg2.getSessionTarget(activeSid)).toBeUndefined();
    const diskAfterClear = JSON.parse(readFileSync(storePath, "utf8")) as Record<string, DiskSessionRecord>;
    expect(diskAfterClear[activeSid]?.targetId).toBeUndefined();

    await reg2.stop();
  });

  it("listSessions / setSessionTarget / terminateSession 完整管理活跃与持久化会话", async () => {
    let now = 1_700_000_000_000;
    const storePath = makeTempStore();
    const config = makeConfig();

    const reg1 = createRegistry({
      config,
      storePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
      now: () => now,
    });

    // 创建会话 1 并停机使其成为仅持久化会话
    const init1 = createMockRes();
    await reg1.handleMcpRequest(createMockReq({ method: "POST", headers: MCP_HEADERS, body: INIT_BODY }), init1.res);
    const sid1 = String(init1.headers["mcp-session-id"]);
    await reg1.stop();

    // 推进 6 分钟使 sid1 超出 5 分钟活跃窗口进入休眠态
    now += 6 * 60_000;
    const reg2 = createRegistry({
      config,
      storePath,
      publicBaseUrl: () => "http://127.0.0.1:8787",
      now: () => now,
    });

    // 创建会话 2（活跃）
    const init2 = createMockRes();
    await reg2.handleMcpRequest(createMockReq({ method: "POST", headers: MCP_HEADERS, body: INIT_BODY }), init2.res);
    const sid2 = String(init2.headers["mcp-session-id"]);
    expect(reg2.setSessionTarget(sid1, "t1")).toBe(true);
    expect(reg2.setSessionTarget(sid2, "t2")).toBe(true);

    // listSessions 按 lastSeen 倒序返回活跃与休眠会话
    const list = reg2.listSessions();
    expect(list.map((s) => ({ id: s.sessionId, active: s.active, targetId: s.targetId }))).toEqual([
      { id: sid2, active: true, targetId: "t2" },
      { id: sid1, active: false, targetId: "t1" },
    ]);

    // pruneInactiveSessions 只清理休眠的 sid1，保留活跃的 sid2
    expect(reg2.pruneInactiveSessions()).toBe(1);
    expect(reg2.listSessions().map((s) => s.sessionId)).toEqual([sid2]);

    // terminateSession 终止活跃会话 sid2
    expect(await reg2.terminateSession(sid2)).toBe(true);
    expect(reg2.count()).toBe(0);
    expect(reg2.listSessions()).toEqual([]);
    expect(JSON.parse(readFileSync(storePath, "utf8"))).toEqual({});

    // 再次终止不存在的会话返回 false
    expect(await reg2.terminateSession(sid1)).toBe(false);
    expect(await reg2.terminateSession("unknown-sid")).toBe(false);

    await reg2.stop();
  });
});
