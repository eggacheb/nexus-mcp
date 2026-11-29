import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import path from "node:path";
import { logDebug, logWarn } from "./log.js";

const DEFAULT_GOOGLE_CIDR_URL = "https://www.gstatic.com/ipranges/goog.json";
const REFRESH_INTERVAL_MS = 24 * 60 * 60 * 1000;
const FETCH_TIMEOUT_MS = 10_000;

/**
 * 内置 Google 官方 CIDR 兜底快照（来源：gstatic.com/ipranges/goog.json 常见主网段，
 * 涵盖美国 108.177.0.0/17 与台湾 192.178.0.0/15 等 Gemini 后端常用出口段）。
 * 仅在首次纯离线且无本地缓存时使用，绝不退回全放行。
 */
const BUILTIN_GOOGLE_CIDRS: readonly string[] = [
  "8.8.4.0/24",
  "8.8.8.0/24",
  "8.34.208.0/20",
  "8.35.192.0/20",
  "23.236.48.0/20",
  "23.251.128.0/19",
  "34.0.0.0/9",
  "34.128.0.0/10",
  "35.184.0.0/13",
  "35.192.0.0/11",
  "35.224.0.0/12",
  "35.240.0.0/13",
  "64.15.112.0/20",
  "64.233.160.0/19",
  "66.102.0.0/20",
  "66.249.64.0/19",
  "70.32.128.0/19",
  "72.14.192.0/18",
  "74.125.0.0/16",
  "104.154.0.0/15",
  "104.196.0.0/14",
  "104.237.160.0/19",
  "107.167.160.0/19",
  "107.178.192.0/18",
  "108.59.80.0/20",
  "108.170.192.0/18",
  "108.177.0.0/17",
  "130.211.0.0/16",
  "136.112.0.0/12",
  "142.250.0.0/15",
  "146.148.0.0/17",
  "162.216.148.0/22",
  "162.222.176.0/21",
  "172.217.0.0/16",
  "172.253.0.0/16",
  "173.194.0.0/16",
  "192.158.28.0/22",
  "192.178.0.0/15",
  "193.186.4.0/24",
  "199.36.154.0/23",
  "199.36.156.0/24",
  "199.192.112.0/22",
  "199.223.232.0/21",
  "207.223.160.0/20",
  "208.65.152.0/22",
  "208.68.108.0/22",
  "208.81.188.0/22",
  "208.117.224.0/19",
  "209.85.128.0/17",
  "216.58.192.0/19",
  "216.239.32.0/19",
  "2001:4860::/32",
  "2404:6800::/32",
  "2600:1900::/28",
  "2607:f8b0::/32",
  "2800:3f0::/32",
  "2a00:1450::/32",
  "2c0f:fb50::/32",
];

interface Ipv4Rule {
  network: number;
  mask: number;
}

interface Ipv6Rule {
  network: bigint;
  mask: bigint;
}

interface ParsedRuleSet {
  v4: Ipv4Rule[];
  v6: Ipv6Rule[];
}

function stripZoneAndBrackets(ip: string): string {
  let clean = ip.trim();
  if (clean.startsWith("[") && clean.endsWith("]")) {
    clean = clean.slice(1, -1);
  }
  const zoneIdx = clean.indexOf("%");
  if (zoneIdx >= 0) clean = clean.slice(0, zoneIdx);
  return clean;
}

function parseIpv4(ip: string): number | null {
  const parts = ip.split(".");
  if (parts.length !== 4) return null;
  let value = 0;
  for (const part of parts) {
    if (!/^\d{1,3}$/.test(part)) return null;
    const num = Number(part);
    if (num < 0 || num > 255) return null;
    value = ((value << 8) | num) >>> 0;
  }
  return value;
}

function parseIpv6(ip: string): bigint | null {
  if (!ip.includes(":")) return null;
  const halves = ip.split("::");
  if (halves.length > 2) return null;

  const parseGroups = (segment: string): number[] | null => {
    if (!segment) return [];
    const tokens = segment.split(":");
    const groups: number[] = [];
    for (let i = 0; i < tokens.length; i += 1) {
      const token = tokens[i] ?? "";
      if (token.includes(".")) {
        // 仅允许末尾嵌入 IPv4（如 ::ffff:192.178.6.10）
        if (i !== tokens.length - 1) return null;
        const v4 = parseIpv4(token);
        if (v4 === null) return null;
        groups.push((v4 >>> 16) & 0xffff, v4 & 0xffff);
      } else {
        if (!/^[0-9a-fA-F]{1,4}$/.test(token)) return null;
        groups.push(parseInt(token, 16));
      }
    }
    return groups;
  };

  const left = parseGroups(halves[0] ?? "");
  const right = halves.length === 2 ? parseGroups(halves[1] ?? "") : [];
  if (!left || !right) return null;

  const total = left.length + right.length;
  if (halves.length === 1 && total !== 8) return null;
  if (halves.length === 2 && total >= 8) return null;

  const missing = halves.length === 2 ? 8 - total : 0;
  const full = [...left, ...new Array<number>(missing).fill(0), ...right];
  if (full.length !== 8) return null;

  let value = 0n;
  for (const group of full) {
    value = (value << 16n) | BigInt(group);
  }
  return value;
}

function normalizeIp(rawIp: string): { kind: "v4"; value: number } | { kind: "v6"; value: bigint } | null {
  const clean = stripZoneAndBrackets(rawIp);
  if (!clean) return null;

  // ::ffff:a.b.c.d 映射地址归一到 IPv4
  const mappedMatch = /^::ffff:(\d{1,3}(?:\.\d{1,3}){3})$/i.exec(clean);
  if (mappedMatch?.[1]) {
    const v4 = parseIpv4(mappedMatch[1]);
    return v4 !== null ? { kind: "v4", value: v4 } : null;
  }

  const v4 = parseIpv4(clean);
  if (v4 !== null) return { kind: "v4", value: v4 };

  const v6 = parseIpv6(clean);
  if (v6 !== null) {
    // 也兼容 ::ffff:xxxx:xxxx 十六进制形式的 IPv4 映射地址
    if (v6 >= 0x0000_0000_0000_0000_0000_ffff_0000_0000n && v6 <= 0x0000_0000_0000_0000_0000_ffff_ffff_ffffn) {
      return { kind: "v4", value: Number(v6 & 0xffff_ffffn) >>> 0 };
    }
    return { kind: "v6", value: v6 };
  }
  return null;
}

function parseCidrRule(cidr: string): { kind: "v4"; rule: Ipv4Rule } | { kind: "v6"; rule: Ipv6Rule } | null {
  const slash = cidr.indexOf("/");
  if (slash <= 0) return null;
  const addr = cidr.slice(0, slash).trim();
  const prefixText = cidr.slice(slash + 1).trim();
  if (!/^\d{1,3}$/.test(prefixText)) return null;
  const prefix = Number(prefixText);

  const v4 = parseIpv4(addr);
  if (v4 !== null) {
    if (prefix < 0 || prefix > 32) return null;
    const mask = prefix === 0 ? 0 : (0xffffffff << (32 - prefix)) >>> 0;
    return { kind: "v4", rule: { network: (v4 & mask) >>> 0, mask } };
  }

  const v6 = parseIpv6(addr);
  if (v6 !== null) {
    if (prefix < 0 || prefix > 128) return null;
    const fullMask = (1n << 128n) - 1n;
    const mask = prefix === 0 ? 0n : fullMask ^ ((1n << BigInt(128 - prefix)) - 1n);
    return { kind: "v6", rule: { network: v6 & mask, mask } };
  }
  return null;
}

export function isIpInCidr(ip: string, cidr: string): boolean {
  const parsedIp = normalizeIp(ip);
  const parsedCidr = parseCidrRule(cidr);
  if (!parsedIp || !parsedCidr || parsedIp.kind !== parsedCidr.kind) return false;
  if (parsedIp.kind === "v4" && parsedCidr.kind === "v4") {
    return ((parsedIp.value & parsedCidr.rule.mask) >>> 0) === parsedCidr.rule.network;
  }
  if (parsedIp.kind === "v6" && parsedCidr.kind === "v6") {
    return (parsedIp.value & parsedCidr.rule.mask) === parsedCidr.rule.network;
  }
  return false;
}

function compileCidrList(cidrs: readonly string[]): ParsedRuleSet {
  const v4: Ipv4Rule[] = [];
  const v6: Ipv6Rule[] = [];
  for (const cidr of cidrs) {
    const parsed = parseCidrRule(cidr);
    if (!parsed) continue;
    if (parsed.kind === "v4") v4.push(parsed.rule);
    else v6.push(parsed.rule);
  }
  return { v4, v6 };
}

function extractCidrsFromGoogJson(raw: unknown): string[] | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const prefixes = (raw as { prefixes?: unknown }).prefixes;
  if (!Array.isArray(prefixes) || prefixes.length === 0) return null;
  const cidrs: string[] = [];
  for (const entry of prefixes) {
    if (!entry || typeof entry !== "object") continue;
    const item = entry as { ipv4Prefix?: unknown; ipv6Prefix?: unknown };
    if (typeof item.ipv4Prefix === "string" && parseCidrRule(item.ipv4Prefix)) {
      cidrs.push(item.ipv4Prefix.trim());
    } else if (typeof item.ipv6Prefix === "string" && parseCidrRule(item.ipv6Prefix)) {
      cidrs.push(item.ipv6Prefix.trim());
    }
  }
  return cidrs.length > 0 ? cidrs : null;
}

export interface GoogleCidrMatcherOptions {
  cachePath: string;
  /** 覆写抓取地址（测试桩）；传 "off" 或 "none" 跳过远端刷新 */
  sourceUrl?: string;
}

export class GoogleCidrMatcher {
  private rules: ParsedRuleSet;
  private readonly cachePath: string;
  private readonly sourceUrl: string;
  private timer: NodeJS.Timeout | undefined;

  constructor(options: GoogleCidrMatcherOptions) {
    this.cachePath = options.cachePath;
    this.sourceUrl = options.sourceUrl ?? DEFAULT_GOOGLE_CIDR_URL;
    this.rules = this.loadInitialRules();
  }

  private loadInitialRules(): ParsedRuleSet {
    if (existsSync(this.cachePath)) {
      try {
        const parsed = JSON.parse(readFileSync(this.cachePath, "utf8")) as unknown;
        const cidrs = extractCidrsFromGoogJson(parsed);
        if (cidrs) {
          const compiled = compileCidrList(cidrs);
          if (compiled.v4.length + compiled.v6.length > 0) {
            return compiled;
          }
        }
      } catch (err) {
        logWarn("cidr.cache_load_error", { err: (err as Error).message });
      }
    }
    return compileCidrList(BUILTIN_GOOGLE_CIDRS);
  }

  ruleCount(): number {
    return this.rules.v4.length + this.rules.v6.length;
  }

  matches(ip: string | undefined): boolean {
    if (!ip) return false;
    const parsed = normalizeIp(ip);
    if (!parsed) return false;
    if (parsed.kind === "v4") {
      for (const rule of this.rules.v4) {
        if (((parsed.value & rule.mask) >>> 0) === rule.network) return true;
      }
      return false;
    }
    for (const rule of this.rules.v6) {
      if ((parsed.value & rule.mask) === rule.network) return true;
    }
    return false;
  }

  private isRemoteDisabled(): boolean {
    return !this.sourceUrl || this.sourceUrl === "off" || this.sourceUrl === "none";
  }

  /** 经系统代理（NODE_USE_ENV_PROXY=1）静默刷新 Google 官方 CIDR；失败或坏数据保留当前有效规则与缓存 */
  async refresh(): Promise<boolean> {
    if (this.isRemoteDisabled()) {
      return false;
    }
    try {
      const res = await fetch(this.sourceUrl, {
        signal: AbortSignal.timeout(FETCH_TIMEOUT_MS),
        redirect: "manual",
      });
      if (!res.ok) {
        await res.body?.cancel();
        logDebug("cidr.refresh_skip", { status: res.status });
        return false;
      }
      const text = await res.text();
      const parsed = JSON.parse(text) as unknown;
      const cidrs = extractCidrsFromGoogJson(parsed);
      if (!cidrs) {
        logDebug("cidr.refresh_invalid");
        return false;
      }
      const compiled = compileCidrList(cidrs);
      if (compiled.v4.length + compiled.v6.length === 0) {
        logDebug("cidr.refresh_empty");
        return false;
      }
      this.rules = compiled;
      try {
        mkdirSync(path.dirname(this.cachePath), { recursive: true });
        const tmp = `${this.cachePath}.${process.pid}.tmp`;
        writeFileSync(tmp, text, "utf8");
        renameSync(tmp, this.cachePath);
      } catch (err) {
        logWarn("cidr.cache_save_error", { err: (err as Error).message });
      }
      logDebug("cidr.refreshed", { count: this.ruleCount() });
      return true;
    } catch (err) {
      logDebug("cidr.refresh_failed", { err: (err as Error).message });
      return false;
    }
  }

  startBackgroundRefresh(): void {
    if (this.isRemoteDisabled()) {
      return;
    }
    void this.refresh();
    if (!this.timer) {
      this.timer = setInterval(() => {
        void this.refresh();
      }, REFRESH_INTERVAL_MS);
      this.timer.unref();
    }
  }

  stop(): void {
    if (this.timer) {
      clearInterval(this.timer);
      this.timer = undefined;
    }
  }
}
