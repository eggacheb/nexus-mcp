import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { DEFAULT_UPSTREAM_MEDIA } from "./config.js";
import { MEDIA_LINK_TTL_SECONDS } from "./mediaLinks.js";

const RASTER_MIME_WHITELIST: ReadonlySet<string> = new Set([
  "image/png",
  "image/jpeg",
  "image/webp",
  "image/gif",
]);

const BASE64_STRICT_RE = /^[A-Za-z0-9+/]*={0,2}$/;

export type RasterMimeType = "image/png" | "image/jpeg" | "image/webp" | "image/gif";

export interface UpstreamMediaTransformContext {
  /** 是否存在活跃公网隧道（false 或 --stdio 时原样透传 ImageContent） */
  hasActivePublicTunnel: () => boolean;
  /** 当前允许的单张图片最大字节数 */
  getMaxImageBytes: () => number;
  /** 单次调用上游原始文本最大字节数（省略时默认 64 KiB） */
  getMaxTextBytes?: () => number;
  /** 写入内存型临时媒体链并返回公网一次性 URL；无隧道或超总预算时返回 null */
  issueBufferMediaLink: (input: { buffer: Buffer; mimeType: RasterMimeType }) => {
    url: string;
    expiresAt: number;
  } | null;
}

/** 归一化声明的 MIME：剥离 `;` 后参数并转小写 */
export function normalizeDeclaredMime(raw: unknown): string {
  if (typeof raw !== "string") return "";
  const semi = raw.indexOf(";");
  const base = semi >= 0 ? raw.slice(0, semi) : raw;
  return base.trim().toLowerCase();
}

/** 严格按字节魔数嗅探 PNG / JPEG / WebP / GIF，未知返回 null */
export function sniffRasterImageMime(buf: Buffer): RasterMimeType | null {
  // PNG: 89 50 4E 47 0D 0A 1A 0A
  if (
    buf.byteLength >= 8 &&
    buf[0] === 0x89 &&
    buf[1] === 0x50 &&
    buf[2] === 0x4e &&
    buf[3] === 0x47 &&
    buf[4] === 0x0d &&
    buf[5] === 0x0a &&
    buf[6] === 0x1a &&
    buf[7] === 0x0a
  ) {
    return "image/png";
  }
  // JPEG: FF D8 FF
  if (buf.byteLength >= 3 && buf[0] === 0xff && buf[1] === 0xd8 && buf[2] === 0xff) {
    return "image/jpeg";
  }
  // WebP: RIFF....WEBP
  if (
    buf.byteLength >= 12 &&
    buf[0] === 0x52 &&
    buf[1] === 0x49 &&
    buf[2] === 0x46 &&
    buf[3] === 0x46 &&
    buf[8] === 0x57 &&
    buf[9] === 0x45 &&
    buf[10] === 0x42 &&
    buf[11] === 0x50
  ) {
    return "image/webp";
  }
  // GIF: GIF87a 或 GIF89a
  if (
    buf.byteLength >= 6 &&
    buf[0] === 0x47 &&
    buf[1] === 0x49 &&
    buf[2] === 0x46 &&
    buf[3] === 0x38 &&
    (buf[4] === 0x37 || buf[4] === 0x39) &&
    buf[5] === 0x61
  ) {
    return "image/gif";
  }
  return null;
}

type DecodeImageOutcome =
  | { ok: true; buffer: Buffer; mimeType: RasterMimeType }
  | { ok: false; reason: string };

/**
 * 两阶段 Base64 预检 + 解码 + 魔数校验：
 * 1) 清洗前先做原始字符串硬长度检查，防超长恶意负载在 replace 期 OOM；
 * 2) 仅剥离 ASCII 空白并严格校验 Base64 字符集与 4 的倍数长度（拒绝 data: URI 前缀）；
 * 3) 精确估算解码字节数后解码并二次校验 buf.byteLength <= maxImageBytes；
 * 4) 魔数嗅探 PNG/JPEG/WebP/GIF。
 */
export function decodeAndVerifyRasterImage(rawData: unknown, maxImageBytes: number): DecodeImageOutcome {
  if (typeof rawData !== "string" || rawData.length === 0) {
    return { ok: false, reason: "图片数据为空或非字符串" };
  }
  // 阶段 1：原始字符串硬长度上限（允许合理 ASCII 换行/空白开销，防止超大字符串清洗 OOM）
  const maxBase64Chars = Math.ceil((maxImageBytes * 4) / 3);
  const maxRawChars = maxBase64Chars * 2 + 1024;
  if (rawData.length > maxRawChars) {
    return {
      ok: false,
      reason: `图片 Base64 负载超过单张上限（${formatMiB(maxImageBytes)}）`,
    };
  }
  if (/^\s*data:/i.test(rawData)) {
    return { ok: false, reason: "图片数据包含非法 data: URI 前缀，仅接受纯 Base64 内容" };
  }

  // 阶段 2：仅剥离 ASCII 空白，严格校验字符集与 4 倍数长度
  const cleaned = rawData.replace(/[\t\n\r ]+/g, "");
  if (cleaned.length === 0 || cleaned.length % 4 !== 0 || !BASE64_STRICT_RE.test(cleaned)) {
    return { ok: false, reason: "图片 Base64 格式非法" };
  }

  const padding = cleaned.endsWith("==") ? 2 : cleaned.endsWith("=") ? 1 : 0;
  const estimatedBytes = (cleaned.length / 4) * 3 - padding;
  if (estimatedBytes <= 0) {
    return { ok: false, reason: "图片数据解码后为空" };
  }
  if (estimatedBytes > maxImageBytes) {
    return {
      ok: false,
      reason: `图片体积（约 ${formatBytes(estimatedBytes)}）超过单张上限（${formatMiB(maxImageBytes)}）`,
    };
  }

  const buffer = Buffer.from(cleaned, "base64");
  if (buffer.byteLength <= 0 || buffer.byteLength > maxImageBytes) {
    return {
      ok: false,
      reason: `图片体积（${formatBytes(buffer.byteLength)}）超过单张上限（${formatMiB(maxImageBytes)}）`,
    };
  }

  const sniffed = sniffRasterImageMime(buffer);
  if (!sniffed) {
    return { ok: false, reason: "图片字节魔数校验失败（仅支持合法 PNG / JPEG / WebP / GIF）" };
  }

  return { ok: true, buffer, mimeType: sniffed };
}

function formatBytes(bytes: number): string {
  if (bytes >= 1024 * 1024) {
    return `${(bytes / (1024 * 1024)).toFixed(2)} MiB (${bytes} 字节)`;
  }
  if (bytes >= 1024) {
    return `${(bytes / 1024).toFixed(1)} KiB (${bytes} 字节)`;
  }
  return `${bytes} 字节`;
}

function formatMiB(bytes: number): string {
  return `${Math.round(bytes / (1024 * 1024))} MiB`;
}

function sliceUtf8Prefix(text: string, maxBytes: number): string {
  if (maxBytes <= 0 || text.length === 0) return "";
  let used = 0;
  let i = 0;
  while (i < text.length) {
    const cp = text.codePointAt(i)!;
    const step = cp > 0xffff ? 2 : 1;
    const charBytes = cp <= 0x7f ? 1 : cp <= 0x7ff ? 2 : cp <= 0xffff ? 3 : 4;
    if (used + charBytes > maxBytes) break;
    used += charBytes;
    i += step;
  }
  return text.slice(0, i);
}

function sliceUtf8Suffix(text: string, maxBytes: number): string {
  if (maxBytes <= 0 || text.length === 0) return "";
  let used = 0;
  let i = text.length;
  while (i > 0) {
    let step = 1;
    let cp = text.charCodeAt(i - 1);
    if (cp >= 0xdc00 && cp <= 0xdfff && i >= 2) {
      const hi = text.charCodeAt(i - 2);
      if (hi >= 0xd800 && hi <= 0xdbff) {
        cp = ((hi - 0xd800) << 10) + (cp - 0xdc00) + 0x10000;
        step = 2;
      }
    }
    const charBytes = cp <= 0x7f ? 1 : cp <= 0x7ff ? 2 : cp <= 0xffff ? 3 : 4;
    if (used + charBytes > maxBytes) break;
    used += charBytes;
    i -= step;
  }
  return text.slice(i);
}

/** UTF-8 与 UTF-16 代理对安全的头尾截断（约 65% 头部 + 35% 尾部） */
export function truncateUpstreamText(
  text: string,
  maxBytes: number,
): { text: string; truncated: boolean } {
  const totalBytes = Buffer.byteLength(text, "utf8");
  if (totalBytes <= maxBytes) {
    return { text, truncated: false };
  }
  const notice =
    `\n\n...[上游输出过长已截断：原长 ${formatBytes(totalBytes)}，` +
    `已保留头尾预览；如需完整内容请缩小查询范围或分页获取]...\n\n`;
  const noticeBytes = Buffer.byteLength(notice, "utf8");
  const budget = Math.max(0, maxBytes - noticeBytes);
  if (budget === 0) {
    return { text: sliceUtf8Prefix(notice.trim(), maxBytes), truncated: true };
  }
  const headBudget = Math.floor(budget * 0.65);
  const tailBudget = budget - headBudget;
  const head = sliceUtf8Prefix(text, headBudget);
  const tail = sliceUtf8Suffix(text, tailBudget);
  return { text: `${head}${notice}${tail}`, truncated: true };
}

/**
 * 在图片转临时媒体链之前对上游原始 TextContent 实施总字节上限保护：
 * - 单条或单次调用合计超限时，按水桶分配预算对超限条目执行 65%/35% 头尾截断；
 * - 绝不触碰后续由本代理生成的临时媒体链或降级说明块。
 */
function truncateRawTextContent(
  content: CallToolResult["content"],
  maxTextBytes: number,
): { content: CallToolResult["content"]; truncated: boolean } {
  if (maxTextBytes <= 0) {
    return { content, truncated: false };
  }
  const textEntries: Array<{ index: number; text: string; bytes: number }> = [];
  let totalBytes = 0;
  for (let i = 0; i < content.length; i += 1) {
    const item = content[i];
    if (item && item.type === "text" && typeof item.text === "string") {
      const bytes = Buffer.byteLength(item.text, "utf8");
      textEntries.push({ index: i, text: item.text, bytes });
      totalBytes += bytes;
    }
  }
  if (textEntries.length === 0 || totalBytes <= maxTextBytes) {
    return { content, truncated: false };
  }

  const budgets = new Map<number, number>();
  if (textEntries.length === 1) {
    budgets.set(textEntries[0]!.index, maxTextBytes);
  } else {
    const fairShare = Math.floor(maxTextBytes / textEntries.length);
    let remainingBudget = maxTextBytes;
    const oversized: Array<{ index: number; text: string; bytes: number }> = [];
    for (const entry of textEntries) {
      if (entry.bytes <= fairShare) {
        budgets.set(entry.index, entry.bytes);
        remainingBudget -= entry.bytes;
      } else {
        oversized.push(entry);
      }
    }
    const oversizedTotal = oversized.reduce((acc, e) => acc + e.bytes, 0);
    let allocated = 0;
    for (let i = 0; i < oversized.length; i += 1) {
      const entry = oversized[i]!;
      const share =
        i === oversized.length - 1
          ? Math.max(0, remainingBudget - allocated)
          : Math.floor((remainingBudget * entry.bytes) / oversizedTotal);
      budgets.set(entry.index, share);
      allocated += share;
    }
  }

  let truncated = false;
  const nextContent = content.map((item, idx) => {
    const budget = budgets.get(idx);
    if (budget === undefined || !item || item.type !== "text" || typeof item.text !== "string") {
      return item;
    }
    const res = truncateUpstreamText(item.text, budget);
    if (!res.truncated) return item;
    truncated = true;
    return { ...item, text: res.text };
  });

  return { content: truncated ? nextContent : content, truncated };
}

/**
 * 合并相邻的 TextContent 为单块（用双换行拼接），兼容仅保留最后一条 TextContent 的远程客户端（如 Gemini 网页端）。
 * 非 text 项（如透传的 image/svg+xml、audio、resource）保持原位与顺序不变。
 */
function mergeAdjacentTextContent(
  content: CallToolResult["content"],
): { content: CallToolResult["content"]; merged: boolean } {
  if (content.length <= 1) {
    return { content, merged: false };
  }
  let merged = false;
  const out: CallToolResult["content"] = [];
  for (const item of content) {
    const prev = out[out.length - 1];
    if (
      item &&
      item.type === "text" &&
      typeof item.text === "string" &&
      prev &&
      prev.type === "text" &&
      typeof prev.text === "string"
    ) {
      merged = true;
      const joined =
        prev.text.length === 0
          ? item.text
          : item.text.length === 0
            ? prev.text
            : `${prev.text}\n\n${item.text}`;
      out[out.length - 1] = { type: "text" as const, text: joined };
    } else {
      out.push(item);
    }
  }
  return { content: merged ? out : content, merged };
}

/**
 * 转换上游工具返回结果：
 * 1) 全模式（含无公网隧道与 --stdio）先对上游原始 TextContent 执行 UTF-8 安全的头尾截断保护，绝不截断后续生成的临时媒体链块；
 * 2) 活跃公网隧道下将合法光栅 ImageContent 转为内存型临时媒体链 TextContent，并合并相邻 TextContent；
 * 3) 无活跃公网隧道或 --stdio 时原样透传 ImageContent；
 * 4) 保持 structuredContent 原样透传。
 */
export function transformUpstreamToolResult(
  result: CallToolResult,
  ctx: UpstreamMediaTransformContext,
): CallToolResult {
  if (!Array.isArray(result.content) || result.content.length === 0) {
    return result;
  }

  const maxTextBytes = ctx.getMaxTextBytes
    ? ctx.getMaxTextBytes()
    : DEFAULT_UPSTREAM_MEDIA.maxTextKb * 1024;
  const { content: textGuardedContent, truncated: textTruncated } = truncateRawTextContent(
    result.content,
    maxTextBytes,
  );

  if (!ctx.hasActivePublicTunnel()) {
    if (!textTruncated) {
      return result;
    }
    return {
      ...result,
      content: textGuardedContent,
    };
  }

  const maxImageBytes = ctx.getMaxImageBytes();
  let changed = textTruncated;

  const nextContent = textGuardedContent.map((item) => {
    if (!item || item.type !== "image") {
      return item;
    }
    const declaredMime = normalizeDeclaredMime((item as { mimeType?: unknown }).mimeType);
    if (!RASTER_MIME_WHITELIST.has(declaredMime)) {
      // 非白名单 MIME（如 image/svg+xml）直接原样透传不建链
      return item;
    }

    changed = true;
    const decoded = decodeAndVerifyRasterImage((item as { data?: unknown }).data, maxImageBytes);
    if (!decoded.ok) {
      return {
        type: "text" as const,
        text: `[上游图片未转为临时媒体链] ${decoded.reason}。`,
      };
    }

    const issued = ctx.issueBufferMediaLink({
      buffer: decoded.buffer,
      mimeType: decoded.mimeType,
    });
    if (!issued) {
      return {
        type: "text" as const,
        text: `[上游图片未转为临时媒体链] 内存型临时媒体链容量不足或当前无活跃公网隧道（类型：${decoded.mimeType}，大小：${formatBytes(decoded.buffer.byteLength)}）。`,
      };
    }

    return {
      type: "text" as const,
      text:
        `[上游图片临时媒体链 | 类型: ${decoded.mimeType} | 大小: ${formatBytes(decoded.buffer.byteLength)}]\n` +
        `一次性下载链接（${MEDIA_LINK_TTL_SECONDS} 秒内有效，下载一次后立即失效）：\n` +
        `${issued.url}\n` +
        `提示：下载查看后请及时清理本地临时副本。`,
    };
  });

  const { content: mergedContent, merged } = mergeAdjacentTextContent(nextContent);
  if (!changed && !merged) {
    return result;
  }

  return {
    ...result,
    content: mergedContent,
  };
}
