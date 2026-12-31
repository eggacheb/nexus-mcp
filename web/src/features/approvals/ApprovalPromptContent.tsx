import type React from "react";
import { useEffect, useMemo, useRef, useState } from "react";
import type { AskHitItem, PendingApprovalItem } from "../../lib/api";
import {
  IconCheck,
  IconChevronDown,
  IconCopy,
} from "../../components/Icons";
import { ShellCode } from "../../components/ShellCode";
import { Collapse } from "../../components/ui";
import { formatPath, writeClipboardText } from "../workspace/workspaceUtils";

export interface SplitApprovalReason {
  title: string;
  detail: string | null;
}

export interface DangerousClauseResult {
  snippet: string;
  collapsible: boolean;
  segmentCount: number;
  forceExpand: boolean;
  hitSegments: string[];
  multiHitCount: number;
}

export type SandboxAccessLevel = "read" | "write" | "exec";

export interface ApprovalSourceMeta {
  kindLabel: string;
  actorLabel: string;
  title: string;
  tone: "danger" | "sandbox";
}

const SHELL_FLOW_KEYWORDS = new Set([
  "if",
  "then",
  "elif",
  "else",
  "fi",
  "for",
  "while",
  "until",
  "do",
  "done",
  "case",
  "esac",
  "select",
  "function",
  "coproc",
]);

export function isSensitiveApproval(item: PendingApprovalItem): boolean {
  return Boolean(item.isSensitive);
}

export function isDirectoryQuickAllowEligible(item: PendingApprovalItem): boolean {
  return item.kind === "sandbox_access" && !item.isSensitive && !item.exactScopeOnly;
}

export function resolveSandboxAccessLevel(
  item: PendingApprovalItem
): SandboxAccessLevel {
  const explicitExec = item.execRequired;
  const explicitWrite = item.writeRequired;
  if (explicitExec === true) {
    return "exec";
  }
  // 向后兼容旧后端（未返回 execRequired 时，命令执行类工具仍按命令执行展示）
  if (
    explicitExec === undefined &&
    (item.toolName === "bash" || item.toolName === "job_start")
  ) {
    return "exec";
  }
  if (explicitWrite === true) {
    return "write";
  }
  return "read";
}

function resolveSandboxFields(item: PendingApprovalItem) {
  return {
    targetPath: item.targetPath ?? "",
    grantScope: item.grantScope ?? "",
    exactScopeOnly: Boolean(item.exactScopeOnly),
    accessLevel: resolveSandboxAccessLevel(item),
  };
}

/**
 * 清洗标题中的重复英文命令括号并剥离干净的单行副说明（无末尾句号，不复读主标题）。
 */
export function splitApprovalReason(
  matchedRule: string,
  reason: string
): SplitApprovalReason {
  const rule = (matchedRule ?? "").trim();
  const rawReason = (reason ?? "").trim();

  const cleanTitle = (raw: string): string => {
    const stripped = raw
      .replace(/\s*[（(][A-Za-z0-9_./|:<>&\-~\s]{2,48}[)）]\s*$/, "")
      .trim();
    return stripped || raw;
  };

  if (!rule) {
    return { title: rawReason || "命令待确认", detail: null };
  }

  const displayTitle = cleanTitle(rule);
  if (!rawReason || rawReason === rule) {
    return { title: displayTitle, detail: null };
  }

  let rest = rawReason;
  if (rest.startsWith(rule)) {
    rest = rest.slice(rule.length).trim();
    rest = rest.replace(/^[:：\-—·\s]+/, "").trim();
  }

  if (
    (rest.startsWith("(") && rest.endsWith(")")) ||
    (rest.startsWith("（") && rest.endsWith("）"))
  ) {
    const inner = rest.slice(1, -1).trim();
    const open = rest[0];
    const close = rest[rest.length - 1];
    let depth = 0;
    let balanced = true;
    for (let i = 0; i < inner.length; i += 1) {
      if (inner[i] === open) depth += 1;
      else if (inner[i] === close) {
        depth -= 1;
        if (depth < 0) {
          balanced = false;
          break;
        }
      }
    }
    if (balanced && depth === 0 && inner) {
      rest = inner;
    }
  }

  rest = rest.replace(/[。.]$/, "").trim();
  if (!rest || rest === rule || rest === displayTitle) {
    return { title: displayTitle, detail: null };
  }
  return { title: displayTitle, detail: rest };
}

export function getApprovalSourceMeta(
  item: PendingApprovalItem
): ApprovalSourceMeta {
  const nodeName = item.nodeLabel || item.nodeId || "本机主控";
  const shellLabel = item.shellKind || item.toolName;
  const isSandbox = item.kind === "sandbox_access";
  const sandboxLevel = isSandbox ? resolveSandboxAccessLevel(item) : null;
  const kindLabel = isSandbox
    ? sandboxLevel === "exec"
      ? "跨目录命令执行"
      : sandboxLevel === "write"
        ? "跨目录写入"
        : "跨目录只读"
    : "高危命令";
  const actorLabel = item.isSubagent
    ? `${nodeName} / ${item.agentRole || "子代理"}`
    : nodeName;
  const title = item.isSubagent
    ? `子代理 ${item.agentRole || ""} (#${item.sid}) · ${shellLabel} · ${nodeName}`
    : `${nodeName} · ${shellLabel} · #${item.sid}`;
  return {
    kindLabel,
    actorLabel,
    title,
    tone: isSandbox ? "sandbox" : "danger",
  };
}

function splitPathParts(fullPath: string): { dir: string; base: string } {
  const clean = fullPath.replace(/\/+$/, "");
  const slashIdx = clean.lastIndexOf("/");
  if (slashIdx <= 0) {
    return { dir: "", base: fullPath };
  }
  return {
    dir: fullPath.slice(0, slashIdx + 1),
    base: fullPath.slice(slashIdx + 1),
  };
}

function normalizeClauseKey(text: string): string {
  return text.trim().replace(/\s+/g, " ");
}

function analyzeTopLevelShell(command: string): {
  segments: string[];
  hasComplexConstruct: boolean;
} {
  const segments: string[] = [];
  let buf = "";
  let quote: "'" | '"' | null = null;
  let parenDepth = 0;
  let braceDepth = 0;
  let hasComplexConstruct = false;
  let token = "";
  let tokenStartIdx = -1;

  const isFlowBoundaryBefore = (idx: number): boolean => {
    if (idx <= 0) return true;
    return /[\s;|&(){}]/.test(command[idx - 1]);
  };

  const isFlowBoundaryAfter = (idx: number): boolean => {
    if (idx >= command.length) return true;
    return /[\s;|&(){}]/.test(command[idx]);
  };

  const flushToken = (endIdx: number) => {
    if (!token) return;
    if (
      SHELL_FLOW_KEYWORDS.has(token.toLowerCase()) &&
      isFlowBoundaryBefore(tokenStartIdx) &&
      isFlowBoundaryAfter(endIdx)
    ) {
      hasComplexConstruct = true;
    }
    token = "";
    tokenStartIdx = -1;
  };

  for (let i = 0; i < command.length; i += 1) {
    const ch = command[i];
    const next = i + 1 < command.length ? command[i + 1] : "";

    if (quote === "'") {
      buf += ch;
      if (ch === "'") quote = null;
      continue;
    }

    if (quote === '"') {
      buf += ch;
      if (ch === "\\" && i + 1 < command.length) {
        buf += command[++i];
        continue;
      }
      if ((ch === "$" && next === "(") || ch === "`") {
        hasComplexConstruct = true;
      }
      if (ch === '"') quote = null;
      continue;
    }

    if (ch === "\\" && i + 1 < command.length) {
      flushToken(i);
      buf += ch + command[++i];
      continue;
    }

    if (ch === "'" || ch === '"') {
      flushToken(i);
      quote = ch;
      buf += ch;
      continue;
    }

    if (ch === "`") {
      flushToken(i);
      hasComplexConstruct = true;
      buf += ch;
      continue;
    }

    if ((ch === "$" || ch === "@" || ch === "<" || ch === ">") && next === "(") {
      flushToken(i);
      hasComplexConstruct = true;
      parenDepth += 1;
      buf += ch + next;
      i += 1;
      continue;
    }

    if (ch === "<" && next === "<") {
      flushToken(i);
      hasComplexConstruct = true;
      buf += ch + next;
      i += 1;
      continue;
    }

    if (ch === "(") {
      flushToken(i);
      hasComplexConstruct = true;
      parenDepth += 1;
      buf += ch;
      continue;
    }
    if (ch === ")") {
      flushToken(i);
      hasComplexConstruct = true;
      parenDepth = Math.max(0, parenDepth - 1);
      buf += ch;
      continue;
    }

    if (ch === "{") {
      const prev = i > 0 ? command[i - 1] : "";
      if (prev !== "$") {
        const atWordStart = !prev || /[\s;|&(\n]/.test(prev);
        if (atWordStart) {
          hasComplexConstruct = true;
        }
      }
      flushToken(i);
      braceDepth += 1;
      buf += ch;
      continue;
    }
    if (ch === "}") {
      flushToken(i);
      if (braceDepth === 0) {
        hasComplexConstruct = true;
      } else {
        braceDepth -= 1;
      }
      buf += ch;
      continue;
    }

    if (parenDepth === 0 && braceDepth === 0) {
      const prev = i > 0 ? command[i - 1] : "";
      const two = command.slice(i, i + 2);
      if (two === "&&" || two === "||") {
        flushToken(i);
        const seg = buf.trim();
        if (seg) segments.push(seg);
        buf = "";
        i += 1;
        continue;
      }
      if (
        ch === ";" ||
        ch === "\n" ||
        ch === "|" ||
        (ch === "&" && prev !== ">" && prev !== "<" && prev !== "&" && next !== ">" && next !== "&")
      ) {
        flushToken(i);
        const seg = buf.trim();
        if (seg) segments.push(seg);
        buf = "";
        continue;
      }
    } else if (ch === ";" || ch === "\n" || ch === "|" || ch === "&") {
      hasComplexConstruct = true;
    }

    if (/[A-Za-z0-9_-]/.test(ch)) {
      if (!token) tokenStartIdx = i;
      token += ch;
    } else {
      flushToken(i);
    }
    buf += ch;
  }

  flushToken(command.length);
  if (quote !== null || parenDepth > 0 || braceDepth > 0) {
    hasComplexConstruct = true;
  }
  const tail = buf.trim();
  if (tail) segments.push(tail);
  return { segments, hasComplexConstruct };
}

/**
 * 优先采用后端精确返回的 `hits[].segment` 展示命中高危片段；
 * 当存在多个高危命中段、复合嵌套结构（子 Shell / 命令替换 / 流程控制）或无法精确对应单一顶层分段时，
 * 返回 `forceExpand: true`，由外层默认展开完整命令以彻底消除折叠态欺骗。
 */
export function extractDangerousClause(
  command: string,
  hits?: AskHitItem[]
): DangerousClauseResult {
  const trimmed = (command ?? "").trim();
  if (!trimmed) {
    return {
      snippet: "(空命令)",
      collapsible: false,
      segmentCount: 0,
      forceExpand: false,
      hitSegments: [],
      multiHitCount: 0,
    };
  }

  const { segments, hasComplexConstruct } = analyzeTopLevelShell(trimmed);
  const segmentCount = Math.max(1, segments.length);
  const isMultiLine = trimmed.includes("\n");
  const hasMultipleSegments = segments.length > 1;
  const firstLine = trimmed.split(/\r?\n/)[0] ?? trimmed;

  const hitSegments: string[] = [];
  const seenHits = new Set<string>();
  for (const hit of hits ?? []) {
    const seg = (hit.segment ?? "").trim();
    if (!seg) continue;
    const key = normalizeClauseKey(seg);
    if (!seenHits.has(key)) {
      seenHits.add(key);
      hitSegments.push(seg);
    }
  }
  const multiHitCount = hitSegments.length;

  // 多条不同高危命中段：强制默认展开完整命令并清晰提示高危数量
  if (hitSegments.length > 1) {
    const firstHitLine = hitSegments[0].split(/\r?\n/)[0] ?? hitSegments[0];
    return {
      snippet: firstHitLine,
      collapsible: true,
      segmentCount,
      forceExpand: true,
      hitSegments,
      multiHitCount,
    };
  }

  // 单条后端精确命中段
  if (hitSegments.length === 1) {
    const onlyHit = hitSegments[0];
    const onlyHitLine = onlyHit.split(/\r?\n/)[0] ?? onlyHit;
    const onlyHitMultiLine = onlyHit.includes("\n");
    const normHit = normalizeClauseKey(onlyHit);
    const matchedTopSegment = !hasComplexConstruct
      ? segments.find((seg) => normalizeClauseKey(seg) === normHit)
      : undefined;

    if (hasComplexConstruct || onlyHitMultiLine) {
      return {
        snippet: onlyHitLine,
        collapsible: true,
        segmentCount,
        forceExpand: true,
        hitSegments,
        multiHitCount,
      };
    }

    if (matchedTopSegment) {
      if (hasMultipleSegments) {
        return {
          snippet: matchedTopSegment,
          collapsible: true,
          segmentCount,
          forceExpand: false,
          hitSegments,
          multiHitCount,
        };
      }
      return {
        snippet: firstLine,
        collapsible: isMultiLine || trimmed.length > 56,
        segmentCount: 1,
        forceExpand: false,
        hitSegments,
        multiHitCount,
      };
    }

    // 命中段未能精确对应顶层分段（例如嵌套在子命令或复合链内部），默认展开完整命令
    const differsFromWhole = normalizeClauseKey(trimmed) !== normHit;
    const collapsible =
      hasMultipleSegments || isMultiLine || trimmed.length > 56 || differsFromWhole;
    return {
      snippet: onlyHitLine,
      collapsible,
      segmentCount,
      forceExpand: collapsible,
      hitSegments,
      multiHitCount,
    };
  }

  // 未返回命中段时：绝不猜测性折叠复合/复杂命令，直接默认展开完整命令
  if (hasMultipleSegments || hasComplexConstruct || isMultiLine) {
    return {
      snippet: firstLine,
      collapsible: true,
      segmentCount,
      forceExpand: true,
      hitSegments: [],
      multiHitCount: 0,
    };
  }

  return {
    snippet: firstLine,
    collapsible: trimmed.length > 56,
    segmentCount: 1,
    forceExpand: false,
    hitSegments: [],
    multiHitCount: 0,
  };
}

export function shouldAutoExpandApproval(
  item: PendingApprovalItem | null
): boolean {
  if (!item || item.kind === "sandbox_access") return false;
  return extractDangerousClause(item.command, item.hits).forceExpand;
}

export interface SessionActionCopy {
  label: string;
  title: string;
}

export function getApprovalSessionActionCopy(
  item: PendingApprovalItem
): SessionActionCopy {
  if (item.kind === "sandbox_access") {
    const { exactScopeOnly, accessLevel } = resolveSandboxFields(item);
    const scopeUnit = exactScopeOnly ? "该路径" : "该目录";
    if (accessLevel === "exec") {
      return {
        label: `30 分钟内允许${scopeUnit}执行`,
        title: "在当前节点 30 分钟内允许在该范围执行命令（与文件写入授权相互独立）",
      };
    }
    if (accessLevel === "write") {
      return {
        label: `30 分钟内允许${scopeUnit}写入`,
        title: "在当前节点 30 分钟内允许在该范围读写文件（与命令执行授权相互独立）",
      };
    }
    return {
      label: `30 分钟内允许${scopeUnit}只读`,
      title: "在当前节点 30 分钟内允许在该范围执行只读访问",
    };
  }
  return {
    label: "30 分钟内允许同类",
    title: "在当前节点与当前工作区 30 分钟内自动放行同类规则",
  };
}

export function ApprovalPromptContent({
  item,
  expanded,
  onExpandedChange,
  codeMaxHeight = 220,
}: {
  item: PendingApprovalItem;
  expanded: boolean;
  onExpandedChange: (next: boolean) => void;
  codeMaxHeight?: number;
}) {
  const [copied, setCopied] = useState(false);
  const copyTimerRef = useRef<number | null>(null);

  useEffect(() => {
    setCopied(false);
    return () => {
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
        copyTimerRef.current = null;
      }
    };
  }, [item.id]);

  const isSandboxAccess = item.kind === "sandbox_access";
  const isSensitive = isSensitiveApproval(item);
  const sensitiveText =
    item.sensitiveReason?.trim() ||
    "该路径包含密钥、凭据或系统敏感配置，请仔细核对后再决定是否放行";

  const clause = useMemo(
    () => extractDangerousClause(item.command, item.hits),
    [item.command, item.hits]
  );

  const sandboxFields = useMemo(
    () => (isSandboxAccess ? resolveSandboxFields(item) : null),
    [isSandboxAccess, item]
  );

  const sandboxTargetPath = useMemo(
    () =>
      isSandboxAccess
        ? formatPath(sandboxFields?.targetPath || item.command)
        : "",
    [isSandboxAccess, sandboxFields?.targetPath, item.command]
  );

  const sandboxPathParts = useMemo(
    () => splitPathParts(sandboxTargetPath),
    [sandboxTargetPath]
  );

  const sandboxGrantScope = useMemo(
    () => (isSandboxAccess ? formatPath(sandboxFields?.grantScope || "") : ""),
    [isSandboxAccess, sandboxFields?.grantScope]
  );

  const handleCopyCommand = async (e: React.MouseEvent) => {
    e.stopPropagation();
    const textToCopy = isSandboxAccess ? sandboxTargetPath : item.command;
    if (!textToCopy) return;
    const ok = await writeClipboardText(textToCopy);
    if (!ok) return;
    setCopied(true);
    if (copyTimerRef.current !== null) {
      window.clearTimeout(copyTimerRef.current);
    }
    copyTimerRef.current = window.setTimeout(() => {
      setCopied(false);
      copyTimerRef.current = null;
    }, 1500);
  };

  const formattedCwd = formatPath(item.cwd);
  const cwdDisplay = item.targetLabel
    ? `${item.targetLabel} · ${formattedCwd}`
    : formattedCwd;
  const shellLabel = item.shellKind || item.toolName;
  const nodeName = item.nodeLabel || item.nodeId || "本机主控";
  const actorDisplay = item.isSubagent
    ? `${item.agentRole || "子代理"} · ${nodeName}`
    : nodeName;

  if (isSandboxAccess) {
    const pathCollapsible = sandboxTargetPath.length > 56;
    const scopeDisplay = sandboxGrantScope || formattedCwd;
    const level = sandboxFields?.accessLevel ?? "read";
    const levelLabel =
      level === "exec"
        ? "跨目录命令执行"
        : level === "write"
          ? "跨目录写入"
          : "跨目录只读";
    const accessModeLabel = sandboxFields?.exactScopeOnly
      ? `精准路径 · ${levelLabel}`
      : levelLabel;

    return (
      <div className={`appr-card-island ${isSensitive ? "is-sensitive" : ""}`.trim()}>
        {isSensitive ? (
          <div className="appr-sensitive-top">
            <span className="appr-sensitive-badge">敏感路径 · 请谨慎选择</span>
          </div>
        ) : null}
        {pathCollapsible ? (
          <button
            type="button"
            className="appr-subject appr-subject--btn"
            aria-expanded={expanded}
            onClick={() => onExpandedChange(!expanded)}
          >
            <span className="appr-path-row-main" title={sandboxTargetPath}>
              <span className="appr-tool-verb">{item.toolName}</span>
              <span className="appr-path-text">
                {sandboxPathParts.dir && (
                  <span className="appr-path-dir">{sandboxPathParts.dir}</span>
                )}
                <span className="appr-path-base">{sandboxPathParts.base}</span>
              </span>
            </span>
            <span className="appr-expand-pill">
              <span>{expanded ? "收起" : "完整路径"}</span>
              <IconChevronDown
                size={12}
                className={`appr-expand-chev ${expanded ? "is-open" : ""}`.trim()}
              />
            </span>
          </button>
        ) : (
          <div className="appr-subject">
            <span className="appr-path-row-main" title={sandboxTargetPath}>
              <span className="appr-tool-verb">{item.toolName}</span>
              <span className="appr-path-text">
                {sandboxPathParts.dir && (
                  <span className="appr-path-dir">{sandboxPathParts.dir}</span>
                )}
                <span className="appr-path-base">{sandboxPathParts.base}</span>
              </span>
            </span>
            <button
              type="button"
              className={`appr-inline-copy ${copied ? "is-copied" : ""}`.trim()}
              aria-label="复制路径"
              title={copied ? "已复制" : "复制路径"}
              onClick={(e) => void handleCopyCommand(e)}
            >
              {copied ? <IconCheck size={13} /> : <IconCopy size={13} />}
            </button>
          </div>
        )}

        {pathCollapsible ? (
          <Collapse open={expanded} unmountOnExit={false}>
            <div className="appr-full-drawer">
              <div className="appr-full-path">{sandboxTargetPath}</div>
              <div className="appr-full-meta">
                <span className="appr-full-env">
                  当前工作区 {cwdDisplay} · #{item.sid}
                </span>
                <button
                  type="button"
                  className={`appr-text-copy ${copied ? "is-copied" : ""}`.trim()}
                  onClick={(e) => void handleCopyCommand(e)}
                >
                  {copied ? "已复制" : "复制路径"}
                </button>
              </div>
            </div>
          </Collapse>
        ) : null}

        {isSensitive ? (
          <div className="appr-sensitive-banner" role="alert">
            {sensitiveText}
          </div>
        ) : null}

        <div className="appr-meta-grid">
          <div className="appr-meta-col appr-meta-col--grow">
            <span className="appr-meta-col__k">授权范围</span>
            <span className="appr-meta-col__v" title={scopeDisplay}>
              {scopeDisplay}
            </span>
          </div>
          <div className="appr-meta-col">
            <span className="appr-meta-col__k">发起方</span>
            <span className="appr-meta-col__v" title={`${actorDisplay} (#${item.sid})`}>
              {actorDisplay}
            </span>
          </div>
          <div className="appr-meta-col">
            <span className="appr-meta-col__k">权限级别</span>
            <span className="appr-meta-col__v" title={`当前工作区 ${cwdDisplay}`}>
              {accessModeLabel}
            </span>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className={`appr-card-island ${isSensitive ? "is-sensitive" : ""}`.trim()}>
      {isSensitive ? (
        <div className="appr-sensitive-top">
          <span className="appr-sensitive-badge">敏感路径 · 请谨慎选择</span>
        </div>
      ) : null}
      {clause.collapsible ? (
        <button
          type="button"
          className="appr-subject appr-subject--btn"
          aria-expanded={expanded}
          onClick={() => onExpandedChange(!expanded)}
        >
          <span className="appr-cmd-main" title={clause.snippet}>
            <span className="appr-cmd-prompt" aria-hidden="true">$</span>
            <span className="appr-snippet-wrap">
              <ShellCode code={clause.snippet} inline className="appr-snippet" />
            </span>
          </span>
          <span className="appr-expand-pill">
            <span>
              {expanded
                ? clause.multiHitCount > 1
                  ? `收起 · ${clause.multiHitCount} 处高危`
                  : "收起"
                : clause.multiHitCount > 1
                  ? `含 ${clause.multiHitCount} 处高危${clause.segmentCount > 1 ? ` · ${clause.segmentCount} 段` : ""}`
                  : clause.segmentCount > 1
                    ? `完整命令 · ${clause.segmentCount} 段`
                    : "完整命令"}
            </span>
            <IconChevronDown
              size={12}
              className={`appr-expand-chev ${expanded ? "is-open" : ""}`.trim()}
            />
          </span>
        </button>
      ) : (
        <div className="appr-subject">
          <span className="appr-cmd-main" title={item.command}>
            <span className="appr-cmd-prompt" aria-hidden="true">$</span>
            <span className="appr-snippet-wrap">
              <ShellCode code={clause.snippet} inline className="appr-snippet" />
            </span>
          </span>
          <button
            type="button"
            className={`appr-inline-copy ${copied ? "is-copied" : ""}`.trim()}
            aria-label="复制命令"
            title={copied ? "已复制" : "复制命令"}
            onClick={(e) => void handleCopyCommand(e)}
          >
            {copied ? <IconCheck size={13} /> : <IconCopy size={13} />}
          </button>
        </div>
      )}

      {clause.collapsible ? (
        <Collapse open={expanded} unmountOnExit={false}>
          <div className="appr-full-drawer">
            <div className="appr-full-code">
              <ShellCode code={item.command} frameless maxHeight={codeMaxHeight} />
            </div>

            {(item.hits?.length ?? 0) > 1 ||
            (clause.forceExpand && (item.hits?.length ?? 0) > 0) ? (
              <div className="appr-full-hits">
                {(item.hits ?? []).map((h, idx) => (
                  <span key={idx} className="appr-full-hit" title={h.why}>
                    <code>{h.segment?.trim() || h.executable}</code>
                    <span>{h.rule}</span>
                  </span>
                ))}
              </div>
            ) : null}

            <div className="appr-full-meta">
              <span className="appr-full-env">
                完整执行链路 · 共 {Math.max(1, clause.segmentCount)} 段
                {clause.multiHitCount > 1 ? ` · ${clause.multiHitCount} 处高危` : ""} · #{item.sid}
              </span>
              <button
                type="button"
                className={`appr-text-copy ${copied ? "is-copied" : ""}`.trim()}
                onClick={(e) => void handleCopyCommand(e)}
              >
                {copied ? "已复制" : "复制命令"}
              </button>
            </div>
          </div>
        </Collapse>
      ) : null}

      {isSensitive ? (
        <div className="appr-sensitive-banner" role="alert">
          {sensitiveText}
        </div>
      ) : null}

      <div className="appr-meta-grid">
        <div className="appr-meta-col appr-meta-col--grow">
          <span className="appr-meta-col__k">工作目录</span>
          <span className="appr-meta-col__v" title={cwdDisplay}>
            {cwdDisplay}
          </span>
        </div>
        <div className="appr-meta-col">
          <span className="appr-meta-col__k">发起方</span>
          <span className="appr-meta-col__v" title={`${actorDisplay} (#${item.sid})`}>
            {actorDisplay}
          </span>
        </div>
        <div className="appr-meta-col">
          <span className="appr-meta-col__k">执行环境</span>
          <span className="appr-meta-col__v" title={`#${item.sid}`}>
            {shellLabel}
          </span>
        </div>
      </div>
    </div>
  );
}
