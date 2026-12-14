import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  loadConfig,
  normalizePublicUrl,
  normalizeTargets,
  saveConfig,
  validateTargetId,
  type AppConfig,
} from "../src/config.js";
import { createTargetsFacade, isTargetFacadeError } from "../src/targetsFacade.js";

const tempDirs: string[] = [];
const originalEnvConfig = process.env.NEXUS_MCP_CONFIG;

function makeTempDir(prefix = "nexus-targets-"): string {
  const dir = mkdtempSync(path.join(os.tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

function makeTempConfig(obj: Record<string, unknown>): { dir: string; file: string } {
  const dir = makeTempDir("nexus-targets-cfg-");
  const file = path.join(dir, "config.json");
  writeFileSync(file, JSON.stringify({ root: dir, ...obj }, null, 2), "utf8");
  process.env.NEXUS_MCP_CONFIG = file;
  return { dir, file };
}

afterEach(() => {
  if (originalEnvConfig === undefined) {
    delete process.env.NEXUS_MCP_CONFIG;
  } else {
    process.env.NEXUS_MCP_CONFIG = originalEnvConfig;
  }
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("TargetConfig / publicUrl / requireTargetBinding 配置校验与持久化", () => {
  it("validateTargetId 接受合法 ID 并拒绝非法 ID", () => {
    expect(() => validateTargetId("a")).not.toThrow();
    expect(() => validateTargetId("proj-1_v2.0")).not.toThrow();
    expect(() => validateTargetId("A".repeat(64))).not.toThrow();

    expect(() => validateTargetId("")).toThrow();
    expect(() => validateTargetId("-bad")).toThrow();
    expect(() => validateTargetId(".hidden")).toThrow();
    expect(() => validateTargetId("_under")).toThrow();
    expect(() => validateTargetId("has space")).toThrow();
    expect(() => validateTargetId("a/b")).toThrow();
    expect(() => validateTargetId("A".repeat(65))).toThrow();
  });

  it("normalizePublicUrl 去掉末尾斜杠、校验 http/https，并允许省略或空串", () => {
    expect(normalizePublicUrl(undefined)).toBeUndefined();
    expect(normalizePublicUrl("")).toBeUndefined();
    expect(normalizePublicUrl("   ")).toBeUndefined();
    expect(normalizePublicUrl("https://mcp.example.com/")).toBe("https://mcp.example.com");
    expect(normalizePublicUrl("https://mcp.example.com/nexus///")).toBe("https://mcp.example.com/nexus");
    expect(normalizePublicUrl("http://127.0.0.1:8787/")).toBe("http://127.0.0.1:8787");

    expect(() => normalizePublicUrl(123)).toThrow(/publicUrl/);
    expect(() => normalizePublicUrl("ftp://example.com")).toThrow(/http|https/);
    expect(() => normalizePublicUrl("not-a-url")).toThrow(/URL/);
    expect(() => normalizePublicUrl("https://mcp.example.com/a b")).toThrow(/空白/);
  });

  it("normalizeTargets 默认补齐 nodeId='local'、解析本地路径并保留远端路径原样", () => {
    const localDir = makeTempDir("nexus-local-target-");
    const result = normalizeTargets({
      app1: { path: localDir, label: "  My App  " },
      remote1: { id: "remote1", nodeId: "vps-sg", path: "/srv/workspace/demo" },
    });
    expect(result).toEqual({
      app1: {
        id: "app1",
        nodeId: "local",
        path: path.resolve(localDir),
        label: "My App",
      },
      remote1: {
        id: "remote1",
        nodeId: "vps-sg",
        path: "/srv/workspace/demo",
      },
    });
    expect(normalizeTargets({})).toBeUndefined();
    expect(normalizeTargets(undefined)).toBeUndefined();
  });

  it("loadConfig 与 saveConfig 向后兼容旧配置并正确读写 targets / requireTargetBinding / publicUrl", () => {
    // 旧配置不含新字段
    makeTempConfig({});
    const legacy = loadConfig();
    expect(legacy.targets).toBeUndefined();
    expect(legacy.requireTargetBinding).toBeUndefined();
    expect(legacy.publicUrl).toBeUndefined();

    // 含新字段的读写与清理
    const projDir = makeTempDir("nexus-proj-");
    const { file } = makeTempConfig({
      targets: {
        web: { path: projDir, label: "Web Frontend" },
      },
      requireTargetBinding: true,
      publicUrl: "https://nexus.example.com/",
      unknownKeep: "preserve-me",
    });

    const loaded = loadConfig();
    expect(loaded.targets).toEqual({
      web: { id: "web", nodeId: "local", path: path.resolve(projDir), label: "Web Frontend" },
    });
    expect(loaded.requireTargetBinding).toBe(true);
    expect(loaded.publicUrl).toBe("https://nexus.example.com");

    // 删除新字段后 saveConfig 彻底清理旧键且保留未知字段
    delete loaded.targets;
    delete loaded.requireTargetBinding;
    delete loaded.publicUrl;
    saveConfig(loaded);

    const saved = JSON.parse(readFileSync(file, "utf8")) as Record<string, unknown>;
    expect(saved.targets).toBeUndefined();
    expect(saved.requireTargetBinding).toBeUndefined();
    expect(saved.publicUrl).toBeUndefined();
    expect(saved.unknownKeep).toBe("preserve-me");
  });

  it("loadConfig 拒绝非法的 targets / requireTargetBinding / publicUrl", () => {
    makeTempConfig({ requireTargetBinding: "yes" });
    expect(() => loadConfig()).toThrow(/requireTargetBinding/);

    makeTempConfig({ publicUrl: "ws://example.com" });
    expect(() => loadConfig()).toThrow(/publicUrl/);

    makeTempConfig({ targets: [] });
    expect(() => loadConfig()).toThrow(/targets/);

    makeTempConfig({ targets: { "-bad": { path: "/tmp" } } });
    expect(() => loadConfig()).toThrow(/targetId/);

    makeTempConfig({ targets: { ok: { id: "mismatch", path: "/tmp" } } });
    expect(() => loadConfig()).toThrow(/id/);

    makeTempConfig({ targets: { ok: { path: "   " } } });
    expect(() => loadConfig()).toThrow(/path/);
  });
});

describe("TargetsFacade CRUD、校验与热更新", () => {
  function setupFacade(validateLocalDir?: (dirPath: string) => string | void | Promise<string | void>) {
    const { file } = makeTempConfig({});
    const config: AppConfig = loadConfig();
    const saveSpy = vi.fn((next: AppConfig) => saveConfig(next));
    const validateSpy = vi.fn(
      validateLocalDir ??
        ((dirPath: string) => {
          return path.resolve(dirPath);
        }),
    );
    const facade = createTargetsFacade({
      getConfig: () => config,
      withConfigLock: async (fn) => fn(),
      saveConfig: saveSpy,
      validateLocalDir: validateSpy,
    });
    return { config, file, facade, saveSpy, validateSpy };
  }

  it("支持 list / get / upsert（新建与更新）/ remove 并原地热更新配置", async () => {
    const dirA = makeTempDir("nexus-target-a-");
    const dirB = makeTempDir("nexus-target-b-");
    const { config, file, facade, saveSpy, validateSpy } = setupFacade();

    expect(facade.list()).toEqual([]);
    expect(facade.get("proj-a")).toBeUndefined();

    // 新建 local target
    const created = await facade.upsert({ id: "proj-a", path: dirA, label: "Project A" });
    expect(created).toEqual({
      id: "proj-a",
      nodeId: "local",
      path: path.resolve(dirA),
      label: "Project A",
    });
    expect(validateSpy).toHaveBeenCalledTimes(1);
    expect(saveSpy).toHaveBeenCalledTimes(1);
    expect(config.targets?.["proj-a"]).toEqual(created);
    expect(facade.list()).toEqual([created]);
    expect(facade.get("proj-a")).toEqual(created);

    // 更新已有 target（清除 label 并改路径）
    const updated = await facade.upsert({ id: "proj-a", path: dirB, label: null });
    expect(updated).toEqual({
      id: "proj-a",
      nodeId: "local",
      path: path.resolve(dirB),
    });
    expect(facade.get("proj-a")).toEqual(updated);

    // 远端 nodeId 不触发 validateLocalDir
    const remote = await facade.upsert({
      id: "vps-api",
      nodeId: "node-tokyo",
      path: "/opt/api",
      label: "Tokyo API",
    });
    expect(remote).toEqual({
      id: "vps-api",
      nodeId: "node-tokyo",
      path: "/opt/api",
      label: "Tokyo API",
    });
    expect(validateSpy).toHaveBeenCalledTimes(2);
    expect(facade.list()).toHaveLength(2);

    // 删除存在的与不存在的 target
    expect(await facade.remove("not-exist")).toBe(false);
    expect(await facade.remove("proj-a")).toBe(true);
    expect(facade.get("proj-a")).toBeUndefined();
    expect(facade.list()).toEqual([remote]);

    // 全部删除后 config.targets 从内存与磁盘都清理干净
    expect(await facade.remove("vps-api")).toBe(true);
    expect(config.targets).toBeUndefined();
    const persisted = JSON.parse(readFileSync(file, "utf8")) as Record<string, unknown>;
    expect(persisted.targets).toBeUndefined();
  });

  it("非法 ID 或本地目录校验失败时抛出 400 TargetFacadeError 且不污染配置", async () => {
    const missingDir = path.join(makeTempDir("nexus-missing-"), "does-not-exist");
    const { config, facade, saveSpy } = setupFacade((dirPath) => {
      if (dirPath === path.resolve(missingDir)) {
        throw new Error("目录不存在");
      }
      return path.resolve(dirPath);
    });

    await expect(facade.upsert({ id: "../evil", path: makeTempDir() })).rejects.toMatchObject({
      statusCode: 400,
    });

    try {
      await facade.upsert({ id: "bad-dir", path: missingDir });
      expect.unreachable("should throw");
    } catch (err) {
      expect(isTargetFacadeError(err)).toBe(true);
      expect((err as { statusCode: number }).statusCode).toBe(400);
      expect((err as Error).message).toContain("目录不存在");
    }

    expect(config.targets).toBeUndefined();
    expect(saveSpy).not.toHaveBeenCalled();

    // 有效子目录正常通过
    const validSub = path.join(makeTempDir("nexus-valid-"), "sub");
    mkdirSync(validSub, { recursive: true });
    const ok = await facade.upsert({ id: "ok-sub", path: validSub });
    expect(ok.path).toBe(path.resolve(validSub));
  });
});
