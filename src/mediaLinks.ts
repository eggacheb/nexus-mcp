import { randomBytes } from "node:crypto";

/** 临时媒体链默认有效期：180 秒 */
export const MEDIA_LINK_TTL_SECONDS = 180;
export const MEDIA_LINK_TTL_MS = MEDIA_LINK_TTL_SECONDS * 1000;
/** 内存登记表硬容量上限（满时先清过期项，再按最旧淘汰） */
export const MAX_MEDIA_LINKS = 64;
/** 内存型条目默认单张上限与总预算（20 MiB / 128 MiB） */
export const DEFAULT_MAX_BUFFER_ITEM_BYTES = 20 * 1024 * 1024;
export const DEFAULT_MAX_BUFFER_TOTAL_BYTES = 128 * 1024 * 1024;

const MEDIA_PATH_RE = /^\/media\/([A-Za-z0-9_-]+)$/;

export interface FileMediaLinkRecord {
  kind: "file";
  targetPath: string;
  relPath: string;
  mimeType: string;
  expectedBytes: number;
  expiresAt: number;
  root?: string;
  nodeId?: string;
}

export interface BufferMediaLinkRecord {
  kind: "buffer";
  buffer: Buffer;
  mimeType: string;
  expectedBytes: number;
  expiresAt: number;
}

export type MediaLinkRecord = FileMediaLinkRecord | BufferMediaLinkRecord;

export interface IssueMediaLinkInput {
  targetPath: string;
  relPath: string;
  mimeType: string;
  expectedBytes: number;
  root?: string;
  nodeId?: string;
}

export interface IssueBufferMediaLinkInput {
  buffer: Buffer;
  mimeType: string;
}

export interface IssuedMediaLink {
  token: string;
  expiresAt: number;
}

export interface BufferLimits {
  maxBufferItemBytes: number;
  maxBufferTotalBytes: number;
}

export interface MediaLinkStoreOptions {
  now?: () => number;
  ttlMs?: number;
  maxEntries?: number;
  maxBufferEntries?: number;
  maxBufferItemBytes?: number;
  maxBufferTotalBytes?: number;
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

/**
 * 协议层一次性临时媒体链内存登记表：
 * - 256-bit 随机令牌、消费即焚、支持注入时钟
 * - 磁盘型（kind: "file"）与内存型（kind: "buffer"）条目的数量配额彼此隔离
 * - 内存型条目严格受单张上限与总内存字节预算约束，淘汰仅针对 buffer 绝不误删 file
 */
export class MediaLinkStore {
  private readonly now: () => number;
  private readonly ttlMs: number;
  private readonly maxEntries: number;
  private readonly maxBufferEntries: number;
  private maxBufferItemBytes: number;
  private maxBufferTotalBytes: number;
  private readonly fileEntries = new Map<string, FileMediaLinkRecord>();
  private readonly bufferEntries = new Map<string, BufferMediaLinkRecord>();
  private currentBufferBytes = 0;

  constructor(options: MediaLinkStoreOptions = {}) {
    this.now = options.now ?? Date.now;
    this.ttlMs = options.ttlMs ?? MEDIA_LINK_TTL_MS;
    this.maxEntries = options.maxEntries ?? MAX_MEDIA_LINKS;
    this.maxBufferEntries = options.maxBufferEntries ?? MAX_MEDIA_LINKS;
    this.maxBufferItemBytes = options.maxBufferItemBytes ?? DEFAULT_MAX_BUFFER_ITEM_BYTES;
    this.maxBufferTotalBytes = options.maxBufferTotalBytes ?? DEFAULT_MAX_BUFFER_TOTAL_BYTES;
  }

  /** 签发磁盘型临时媒体链（内置 read 工具使用） */
  issue(input: IssueMediaLinkInput): IssuedMediaLink {
    const now = this.now();
    this.pruneFilesIfFull(now);
    const token = randomBytes(32).toString("base64url");
    const expiresAt = now + this.ttlMs;
    this.fileEntries.set(token, {
      kind: "file",
      targetPath: input.targetPath,
      relPath: input.relPath,
      mimeType: input.mimeType,
      expectedBytes: input.expectedBytes,
      ...(input.root !== undefined ? { root: input.root } : {}),
      ...(input.nodeId !== undefined ? { nodeId: input.nodeId } : {}),
      expiresAt,
    });
    return { token, expiresAt };
  }

  /** 签发内存型临时媒体链（上游 ImageContent 使用）；超单张上限或超总预算上限时返回 null */
  issueBuffer(input: IssueBufferMediaLinkInput): IssuedMediaLink | null {
    const bytes = input.buffer.byteLength;
    if (bytes <= 0 || bytes > this.maxBufferItemBytes || bytes > this.maxBufferTotalBytes) {
      return null;
    }
    const now = this.now();
    this.pruneExpiredBuffers(now);
    while (
      this.bufferEntries.size >= this.maxBufferEntries ||
      this.currentBufferBytes + bytes > this.maxBufferTotalBytes
    ) {
      const oldest = this.bufferEntries.keys().next().value;
      if (oldest === undefined) break;
      this.deleteBufferEntry(oldest);
    }
    if (this.currentBufferBytes + bytes > this.maxBufferTotalBytes) {
      return null;
    }

    const token = randomBytes(32).toString("base64url");
    const expiresAt = now + this.ttlMs;
    this.bufferEntries.set(token, {
      kind: "buffer",
      buffer: input.buffer,
      mimeType: input.mimeType,
      expectedBytes: bytes,
      expiresAt,
    });
    this.currentBufferBytes += bytes;
    return { token, expiresAt };
  }

  /** 热更新内存型条目的单张与总预算上限，调小总预算时立即淘汰超出部分（不触碰 file 条目） */
  updateBufferLimits(limits: BufferLimits): void {
    this.maxBufferItemBytes = limits.maxBufferItemBytes;
    this.maxBufferTotalBytes = limits.maxBufferTotalBytes;
    const now = this.now();
    this.pruneExpiredBuffers(now);
    while (this.currentBufferBytes > this.maxBufferTotalBytes) {
      const oldest = this.bufferEntries.keys().next().value;
      if (oldest === undefined) break;
      this.deleteBufferEntry(oldest);
    }
  }

  /** 原子校验并立即移除令牌；过期、未知或已消费均返回 null */
  consume(token: string): MediaLinkRecord | null {
    const fileRecord = this.fileEntries.get(token);
    if (fileRecord) {
      this.fileEntries.delete(token);
      if (this.now() >= fileRecord.expiresAt) {
        return null;
      }
      return fileRecord;
    }

    const bufRecord = this.bufferEntries.get(token);
    if (bufRecord) {
      this.deleteBufferEntry(token);
      if (this.now() >= bufRecord.expiresAt) {
        return null;
      }
      return bufRecord;
    }
    return null;
  }

  clear(): void {
    this.fileEntries.clear();
    this.bufferEntries.clear();
    this.currentBufferBytes = 0;
  }

  size(): number {
    return this.fileEntries.size + this.bufferEntries.size;
  }

  fileSize(): number {
    return this.fileEntries.size;
  }

  bufferSize(): number {
    return this.bufferEntries.size;
  }

  bufferBytes(): number {
    return this.currentBufferBytes;
  }

  private deleteBufferEntry(token: string): void {
    const existing = this.bufferEntries.get(token);
    if (!existing) return;
    this.bufferEntries.delete(token);
    this.currentBufferBytes = Math.max(0, this.currentBufferBytes - existing.expectedBytes);
  }

  private pruneExpiredBuffers(now: number): void {
    for (const [token, record] of this.bufferEntries) {
      if (now >= record.expiresAt) {
        this.deleteBufferEntry(token);
      }
    }
  }

  private pruneFilesIfFull(now: number): void {
    if (this.fileEntries.size < this.maxEntries) return;
    for (const [token, record] of this.fileEntries) {
      if (now >= record.expiresAt) {
        this.fileEntries.delete(token);
      }
    }
    while (this.fileEntries.size >= this.maxEntries) {
      const oldest = this.fileEntries.keys().next().value;
      if (oldest === undefined) break;
      this.fileEntries.delete(oldest);
    }
  }
}
