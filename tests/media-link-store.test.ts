import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { DEFAULT_UPSTREAM_MEDIA, loadConfig, resolveUpstreamMedia, saveConfig } from "../src/config.js";
import { MEDIA_LINK_TTL_MS, MediaLinkStore } from "../src/mediaLinks.js";

const tempDirs: string[] = [];
const originalEnvConfig = process.env.NEXUS_MCP_CONFIG;

function makeTempConfig(obj: Record<string, unknown>): string {
  const dir = mkdtempSync(path.join(os.tmpdir(), "nexus-upmedia-cfg-"));
  tempDirs.push(dir);
  const file = path.join(dir, "config.json");
  writeFileSync(file, JSON.stringify({ root: dir, ...obj }, null, 2), "utf8");
  process.env.NEXUS_MCP_CONFIG = file;
  return file;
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

describe("upstreamMedia 配置校验与持久化", () => {
  it("默认值为 20 MiB / 128 MiB，支持自定义合法范围并可在 saveConfig 省略时彻底删除旧键", () => {
    const file = makeTempConfig({});
    const cfgDefault = loadConfig();
    expect(cfgDefault.upstreamMedia).toBeUndefined();
    expect(resolveUpstreamMedia(cfgDefault.upstreamMedia)).toEqual(DEFAULT_UPSTREAM_MEDIA);

    makeTempConfig({ upstreamMedia: { maxImageMb: 10, maxTotalMb: 64 } });
    const cfgCustom = loadConfig();
    expect(cfgCustom.upstreamMedia).toEqual({ maxImageMb: 10, maxTotalMb: 64 });

    // 省略 maxTotalMb 时默认补齐 128；省略 maxImageMb 时默认补齐 20
    makeTempConfig({ upstreamMedia: { maxImageMb: 15 } });
    expect(loadConfig().upstreamMedia).toEqual({ maxImageMb: 15, maxTotalMb: 128 });

    // saveConfig 持久化与删除旧键
    const file2 = makeTempConfig({ upstreamMedia: { maxImageMb: 8, maxTotalMb: 32 }, extraKey: "keep" });
    const loaded = loadConfig();
    delete loaded.upstreamMedia;
    saveConfig(loaded);
    const saved = JSON.parse(readFileSync(file2, "utf8")) as Record<string, unknown>;
    expect(saved.upstreamMedia).toBeUndefined();
    expect(saved.extraKey).toBe("keep");
    expect(file).toBeTruthy();
  });

  it("拒绝非法类型、越界值与 maxTotalMb < maxImageMb", () => {
    const invalidCases: Array<Record<string, unknown>> = [
      { upstreamMedia: "bad" },
      { upstreamMedia: [] },
      { upstreamMedia: { maxImageMb: 0, maxTotalMb: 64 } },
      { upstreamMedia: { maxImageMb: 41, maxTotalMb: 64 } },
      { upstreamMedia: { maxImageMb: 1.5, maxTotalMb: 64 } },
      { upstreamMedia: { maxImageMb: 10, maxTotalMb: 0 } },
      { upstreamMedia: { maxImageMb: 10, maxTotalMb: 513 } },
      { upstreamMedia: { maxImageMb: 30, maxTotalMb: 20 } },
      { upstreamMedia: { maxImageMb: 30, maxTotalMb: 29 } },
    ];
    for (const c of invalidCases) {
      makeTempConfig(c);
      expect(() => loadConfig()).toThrow(/upstreamMedia|maxImageMb|maxTotalMb/);
    }
  });
});

describe("MediaLinkStore 内存型条目、隔离配额、字节预算与热缩容（可注入时钟）", () => {
  it("file 与 buffer 配额完全隔离，180s TTL 过期与 consume 精确扣减 currentBufferBytes", () => {
    let now = 1_000_000;
    const store = new MediaLinkStore({
      now: () => now,
      maxEntries: 2,
      maxBufferEntries: 2,
      maxBufferItemBytes: 100,
      maxBufferTotalBytes: 250,
    });

    const f1 = store.issue({ targetPath: "/a.png", relPath: "a.png", mimeType: "image/png", expectedBytes: 50 });
    const f2 = store.issue({ targetPath: "/b.png", relPath: "b.png", mimeType: "image/png", expectedBytes: 50 });

    // 连续签发 3 个 buffer 条目超出 maxBufferEntries=2，只淘汰最旧 buffer，绝不驱逐 file 条目
    const b1 = store.issueBuffer({ buffer: Buffer.alloc(40, 1), mimeType: "image/png" });
    const b2 = store.issueBuffer({ buffer: Buffer.alloc(50, 2), mimeType: "image/jpeg" });
    const b3 = store.issueBuffer({ buffer: Buffer.alloc(60, 3), mimeType: "image/webp" });
    expect(b1).not.toBeNull();
    expect(b2).not.toBeNull();
    expect(b3).not.toBeNull();

    expect(store.fileSize()).toBe(2);
    expect(store.bufferSize()).toBe(2);
    expect(store.bufferBytes()).toBe(110); // b2(50) + b3(60)，b1(40) 已被淘汰
    expect(store.consume(b1!.token)).toBeNull();

    // consume 正常消费并精确扣减字节
    const rec2 = store.consume(b2!.token);
    expect(rec2?.kind).toBe("buffer");
    expect(store.bufferBytes()).toBe(60);

    // 180 秒后 b3 过期，consume 返回 null 且字节归零
    now += MEDIA_LINK_TTL_MS;
    expect(store.consume(b3!.token)).toBeNull();
    expect(store.bufferBytes()).toBe(0);
    expect(store.bufferSize()).toBe(0);

    // file 条目过期后同样返回 null，未过期前未被 buffer 挤占
    expect(store.consume(f1.token)).toBeNull();
    expect(store.consume(f2.token)).toBeNull();
  });

  it("单张超限拒收、总字节预算先清过期再按最旧淘汰、热缩容立即生效且不误删 file 条目", () => {
    let now = 2_000_000;
    const store = new MediaLinkStore({
      now: () => now,
      maxEntries: 8,
      maxBufferEntries: 8,
      maxBufferItemBytes: 100,
      maxBufferTotalBytes: 200,
    });

    const f1 = store.issue({ targetPath: "/keep.png", relPath: "keep.png", mimeType: "image/png", expectedBytes: 10 });

    // 超过单张上限 100 直接返回 null
    expect(store.issueBuffer({ buffer: Buffer.alloc(101), mimeType: "image/png" })).toBeNull();
    expect(store.bufferBytes()).toBe(0);

    const b1 = store.issueBuffer({ buffer: Buffer.alloc(80), mimeType: "image/png" })!;
    now += 1000;
    const b2 = store.issueBuffer({ buffer: Buffer.alloc(80), mimeType: "image/png" })!;
    now += 1000;
    // 此时总字节 160；再写 80 会超过 200，淘汰最旧 b1
    const b3 = store.issueBuffer({ buffer: Buffer.alloc(80), mimeType: "image/png" })!;
    expect(store.consume(b1.token)).toBeNull();
    expect(store.bufferBytes()).toBe(160);
    expect(store.fileSize()).toBe(1);

    // 动态缩容总预算至 100：立即淘汰 b2，仅留 b3(80)，且 f1 完好
    store.updateBufferLimits({ maxBufferItemBytes: 80, maxBufferTotalBytes: 100 });
    expect(store.bufferBytes()).toBe(80);
    expect(store.bufferSize()).toBe(1);
    expect(store.consume(b2.token)).toBeNull();
    const rec3 = store.consume(b3.token);
    expect(rec3?.kind).toBe("buffer");
    expect(store.bufferBytes()).toBe(0);

    const fileRec = store.consume(f1.token);
    expect(fileRec?.kind).toBe("file");

    // clear() 同步归零
    store.issueBuffer({ buffer: Buffer.alloc(50), mimeType: "image/gif" });
    expect(store.bufferBytes()).toBe(50);
    store.clear();
    expect(store.bufferBytes()).toBe(0);
    expect(store.size()).toBe(0);
  });

  it("磁盘型媒体链保留可选的 root 与 nodeId 字段并向后兼容省略场景", () => {
    const store = new MediaLinkStore({ now: () => 3_000_000 });

    const withTarget = store.issue({
      targetPath: "/projects/alpha/chart.png",
      relPath: "chart.png",
      mimeType: "image/png",
      expectedBytes: 128,
      root: "/projects/alpha",
      nodeId: "node-west",
    });
    const recWithTarget = store.consume(withTarget.token);
    expect(recWithTarget).toEqual({
      kind: "file",
      targetPath: "/projects/alpha/chart.png",
      relPath: "chart.png",
      mimeType: "image/png",
      expectedBytes: 128,
      root: "/projects/alpha",
      nodeId: "node-west",
      expiresAt: 3_000_000 + MEDIA_LINK_TTL_MS,
    });

    const legacy = store.issue({
      targetPath: "/legacy/pic.png",
      relPath: "pic.png",
      mimeType: "image/png",
      expectedBytes: 64,
    });
    const recLegacy = store.consume(legacy.token);
    expect(recLegacy?.kind).toBe("file");
    if (recLegacy?.kind === "file") {
      expect(recLegacy.root).toBeUndefined();
      expect(recLegacy.nodeId).toBeUndefined();
    }
  });
});
