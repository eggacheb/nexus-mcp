/** 报错文本统一字节上限（4 KB），与 Rust 执行层 `string::MAX_ERROR_BYTES` 对齐 */
export const MAX_ERROR_BYTES = 4_096;

/**
 * UTF-8 字符边界安全的中间截断：超出 `maxBytes` 时保留首尾并插入中文省略标记
 * `... 已省略 N 字节 ...`，保证结果 UTF-8 字节数严格 `<= maxBytes` 且绝不切碎多字节字符或代理对。
 * 供协议层自身产生的入参/校验错使用（执行层错误已在 Rust 侧截断，协议层直接透传）。
 */
export function truncateMiddleUtf8(text: string, maxBytes: number = MAX_ERROR_BYTES): string {
  const totalBytes = Buffer.byteLength(text, "utf8");
  if (totalBytes <= maxBytes) return text;

  const chars = Array.from(text);
  const maxMarkerBytes = Buffer.byteLength(`\n... 已省略 ${totalBytes} 字节 ...\n`, "utf8");
  if (maxBytes < maxMarkerBytes) {
    let used = 0;
    let end = 0;
    while (end < chars.length) {
      const b = Buffer.byteLength(chars[end]!, "utf8");
      if (used + b > maxBytes) break;
      used += b;
      end += 1;
    }
    return chars.slice(0, end).join("");
  }

  const contentBudget = maxBytes - maxMarkerBytes;
  const leftBudget = Math.floor(contentBudget / 2);
  const rightBudget = contentBudget - leftBudget;

  let prefixChars = 0;
  let prefixBytes = 0;
  while (prefixChars < chars.length) {
    const b = Buffer.byteLength(chars[prefixChars]!, "utf8");
    if (prefixBytes + b > leftBudget) break;
    prefixBytes += b;
    prefixChars += 1;
  }

  let suffixStart = chars.length;
  let suffixBytes = 0;
  while (suffixStart > prefixChars) {
    const b = Buffer.byteLength(chars[suffixStart - 1]!, "utf8");
    if (suffixBytes + b > rightBudget) break;
    suffixBytes += b;
    suffixStart -= 1;
  }

  const omittedBytes = totalBytes - prefixBytes - suffixBytes;
  if (omittedBytes <= 0) return text;
  const marker = `\n... 已省略 ${omittedBytes} 字节 ...\n`;
  return `${chars.slice(0, prefixChars).join("")}${marker}${chars.slice(suffixStart).join("")}`;
}

const MAX_VALIDATION_ISSUES = 5;
const VALIDATION_ERROR_RE = /Input validation error:\s*Invalid arguments for tool\s+([^\s:]+):\s*([\s\S]*)/i;

interface ZodLikeIssue {
  code?: unknown;
  path?: unknown;
  message?: unknown;
  keys?: unknown;
}

function parseValidationItems(detail: string): string[] {
  const trimmed = detail.trim();
  if (!trimmed) return [];
  if (trimmed.startsWith("[")) {
    try {
      const parsed = JSON.parse(trimmed) as unknown;
      if (Array.isArray(parsed)) {
        const items: string[] = [];
        for (const raw of parsed) {
          if (typeof raw !== "object" || raw === null) continue;
          const issue = raw as ZodLikeIssue;
          if (issue.code === "unrecognized_keys" && Array.isArray(issue.keys)) {
            const keys = issue.keys.filter((k): k is string => typeof k === "string");
            if (keys.length > 0) {
              items.push(`Unrecognized key(s): ${keys.join(", ")}`);
              continue;
            }
          }
          const pathParts = Array.isArray(issue.path)
            ? issue.path.filter((p): p is string | number => typeof p === "string" || typeof p === "number")
            : [];
          const msg = typeof issue.message === "string" ? issue.message.trim() : "";
          if (msg) {
            items.push(pathParts.length > 0 ? `${pathParts.join(".")}: ${msg}` : msg);
          }
        }
        if (items.length > 0) return items;
      }
    } catch {
      // 非 JSON 数组时退回按行拆分
    }
  }
  return trimmed
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
}

/** 抹去 Zod 错误文案中可能出现的具体字段值字面量（如 received 'secret'），保留键名与期望类型 */
function redactValidationValue(line: string): string {
  return line.replace(/received\s+["'][^"']*["']/gi, "received invalid value");
}

/**
 * 收口 `@modelcontextprotocol/sdk` 在 `McpServer.validateToolInput` 产出的 Zod 参数校验错误：
 * 最多列出 5 条紧凑字段问题（回显未知键名、绝不回显字段值）、末尾附「请修正参数后重试」，
 * 并统一套用 4 KB UTF-8 中间截断保护；非参数校验错误原样透传避免重复截断。
 */
export function formatToolValidationError(rawMessage: string): string {
  const match = VALIDATION_ERROR_RE.exec(rawMessage);
  if (!match) {
    return rawMessage;
  }
  const toolName = match[1]!;
  const detail = match[2] ?? "";
  const items = parseValidationItems(detail).map(redactValidationValue);
  const effective = items.length > 0 ? items : ["参数格式不符合工具要求"];
  const shown = effective.slice(0, MAX_VALIDATION_ISSUES);
  const omitted = effective.length - shown.length;

  const lines: string[] = [`参数校验失败（${toolName}）：`];
  for (const item of shown) {
    lines.push(`- ${item}`);
  }
  if (omitted > 0) {
    lines.push(`（另有 ${omitted} 项参数错误已省略）`);
  }
  lines.push("请修正参数后重试。");
  return truncateMiddleUtf8(lines.join("\n"), MAX_ERROR_BYTES);
}
