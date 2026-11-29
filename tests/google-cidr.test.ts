import { describe, expect, it } from "vitest";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { GoogleCidrMatcher, isIpInCidr } from "../src/googleCidr.js";
import { freePort } from "./support/server.js";

describe("Ticket 02 (缝隙 2): Google 官方 CIDR 匹配与缓存模块", () => {
  it("精确匹配 IPv4、IPv6 与 ::ffff:x.x.x.x 映射地址边界", () => {
    expect(isIpInCidr("108.177.10.20", "108.177.0.0/17")).toBe(true);
    expect(isIpInCidr("108.177.127.255", "108.177.0.0/17")).toBe(true);
    expect(isIpInCidr("108.177.128.0", "108.177.0.0/17")).toBe(false);
    expect(isIpInCidr("::ffff:192.178.6.42", "192.178.0.0/15")).toBe(true);
    expect(isIpInCidr("::ffff:192.180.0.1", "192.178.0.0/15")).toBe(false);

    expect(isIpInCidr("2001:4860:4860::8888", "2001:4860::/32")).toBe(true);
    expect(isIpInCidr("2001:4861::1", "2001:4860::/32")).toBe(false);
    expect(isIpInCidr("not-an-ip", "108.177.0.0/17")).toBe(false);
    expect(isIpInCidr("", "108.177.0.0/17")).toBe(false);
  });

  it("首次纯离线回退内置官方 CIDR 快照，绝不退回全放行", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nexus-cidr-offline-"));
    try {
      const cachePath = path.join(dir, "google-cidr-cache.json");
      const matcher = new GoogleCidrMatcher({
        cachePath,
        sourceUrl: "http://127.0.0.1:1/unreachable.json",
      });
      // 内置快照包含 Google 美国与台湾段
      expect(matcher.matches("108.177.12.34")).toBe(true);
      expect(matcher.matches("192.178.6.10")).toBe(true);
      expect(matcher.matches("::ffff:192.178.6.10")).toBe(true);
      expect(matcher.matches("2001:4860:4860::8888")).toBe(true);
      // 非 Google IP 拒绝
      expect(matcher.matches("203.0.113.9")).toBe(false);
      expect(matcher.matches("1.1.1.1")).toBe(false);

      const refreshed = await matcher.refresh();
      expect(refreshed).toBe(false);
      expect(matcher.matches("108.177.12.34")).toBe(true);
      expect(matcher.matches("203.0.113.9")).toBe(false);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("启动优先读取本地缓存；本地桩服务拉取成功写盘更新，失败或坏数据不覆盖有效缓存", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nexus-cidr-stub-"));
    const port = await freePort();
    let mode: "ok" | "bad_json" | "empty" | "error_500" = "ok";
    const stub = http.createServer((_req, res) => {
      if (mode === "error_500") {
        res.writeHead(500);
        res.end("boom");
        return;
      }
      if (mode === "bad_json") {
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end("{not valid json");
        return;
      }
      if (mode === "empty") {
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(JSON.stringify({ prefixes: [] }));
        return;
      }
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(
        JSON.stringify({
          prefixes: [{ ipv4Prefix: "198.51.100.0/24" }, { ipv6Prefix: "2001:db8:abcd::/48" }],
        }),
      );
    });
    await new Promise<void>((resolve) => stub.listen(port, "127.0.0.1", resolve));

    try {
      const cachePath = path.join(dir, "google-cidr-cache.json");
      // 预置旧缓存
      writeFileSync(
        cachePath,
        JSON.stringify({ prefixes: [{ ipv4Prefix: "203.0.113.0/24" }] }),
        "utf8",
      );

      const matcher = new GoogleCidrMatcher({
        cachePath,
        sourceUrl: `http://127.0.0.1:${port}/goog.json`,
      });
      // 启动即加载本地缓存
      expect(matcher.matches("203.0.113.42")).toBe(true);
      expect(matcher.matches("198.51.100.5")).toBe(false);

      // 桩服务返回 200 合法数据 -> 内存与磁盘缓存均更新
      expect(await matcher.refresh()).toBe(true);
      expect(matcher.matches("198.51.100.5")).toBe(true);
      expect(matcher.matches("2001:db8:abcd::1")).toBe(true);
      expect(matcher.matches("203.0.113.42")).toBe(false);
      expect(existsSync(cachePath)).toBe(true);
      expect(readFileSync(cachePath, "utf8")).toContain("198.51.100.0/24");

      // 桩服务返回 500 / 坏 JSON / 空列表 -> 保留有效缓存不覆盖
      for (const badMode of ["error_500", "bad_json", "empty"] as const) {
        mode = badMode;
        expect(await matcher.refresh()).toBe(false);
        expect(matcher.matches("198.51.100.5")).toBe(true);
        expect(readFileSync(cachePath, "utf8")).toContain("198.51.100.0/24");
      }
    } finally {
      await new Promise<void>((resolve) => stub.close(() => resolve()));
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
