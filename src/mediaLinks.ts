import { randomBytes } from "node:crypto";

/** 临时媒体链默认有效期：180 秒 */
export const MEDIA_LINK_TTL_SECONDS = 180;
export const MEDIA_LINK_TTL_MS = MEDIA_LINK_TTL_SECONDS * 1000;
/** 内存登记表硬容量上限（满时先清过期项，再按最旧淘汰） */
export const MAX_MEDIA_LINKS = 64;

const MEDIA_PATH_RE = /^\/media\/([A-Za-z0-9_-]+)$/;

export interface MediaLinkRecord {
  targetPath: string;
  relPath: string;
  mimeType: string;
  expectedBytes: number;
  expiresAt: number;
}

export interface IssueMediaLinkInput {
  targetPath: string;
  relPath: string;
  mimeType: string;
  expectedBytes: number;
}

export interface IssuedMediaLink {
  token: string;
  expiresAt: number;
}

export interface MediaLinkStoreOptions {
  now?: () => number;
  ttlMs?: number;
  maxEntries?: number;
}

/** 校验并提取合法单段 `/media/<token>` 路径中的令牌；非法路径（如 `/media/` 或 `/media/a/b`）返回 null */
export function parseMediaLinkToken(pathname: string): string | null {
  const match = MEDIA_PATH_RE.exec(pathname);
  return match ? match[1]! : null;
}

/** 判断路径是否为合法单段 `/media/<token>`（供 ingressGuard 与 mcpService 共享） */
export function isMediaLinkPath(pathname: string): boolean {
  return MEDIA_PATH_RE.test(pathname);
}

/** 协议层一次性临时媒体链内存登记表：256-bit 随机令牌、消费即焚、支持注入时钟 */
export class MediaLinkStore {
  private readonly now: () => number;
  private readonly ttlMs: number;
  private readonly maxEntries: number;
  private readonly entries = new Map<string, MediaLinkRecord>();

  constructor(options: MediaLinkStoreOptions = {}) {
    this.now = options.now ?? Date.now;
    this.ttlMs = options.ttlMs ?? MEDIA_LINK_TTL_MS;
    this.maxEntries = options.maxEntries ?? MAX_MEDIA_LINKS;
  }

  issue(input: IssueMediaLinkInput): IssuedMediaLink {
    const now = this.now();
    this.pruneIfFull(now);
    const token = randomBytes(32).toString("base64url");
    const expiresAt = now + this.ttlMs;
    this.entries.set(token, { ...input, expiresAt });
    return { token, expiresAt };
  }

  /** 原子校验并立即移除令牌；过期、未知或已消费均返回 null */
  consume(token: string): MediaLinkRecord | null {
    const record = this.entries.get(token);
    if (!record) return null;
    this.entries.delete(token);
    if (this.now() >= record.expiresAt) {
      return null;
    }
    return record;
  }

  clear(): void {
    this.entries.clear();
  }

  size(): number {
    return this.entries.size;
  }

  private pruneIfFull(now: number): void {
    if (this.entries.size < this.maxEntries) return;
    for (const [token, record] of this.entries) {
      if (now >= record.expiresAt) {
        this.entries.delete(token);
      }
    }
    while (this.entries.size >= this.maxEntries) {
      const oldest = this.entries.keys().next().value;
      if (oldest === undefined) break;
      this.entries.delete(oldest);
    }
  }
}
