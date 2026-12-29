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
}

export interface ApprovalSourceMeta {
  kindLabel: string;
  actorLabel: string;
  title: string;
  tone: "danger" | "sandbox";
}

const DANGER_VERBS = new Set([
  "rm",
  "rmdir",
  "rd",
  "del",
  "erase",
  "remove-item",
  "ri",
  "unlink",
  "shred",
  "taskkill",
  "kill",
  "killall",
  "pkill",
  "stop-process",
  "format",
  "diskpart",
  "mkfs",
  "bcdedit",
  "dd",
  "chmod",
  "chown",
  "icacls",
  "reg",
  "sc",
  "shutdown",
  "reboot",
]);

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
  const kindLabel = isSandbox ? "跨目录访问" : "高危命令";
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

function splitTopLevelSegments(command: string): string[] {
  const out: string[] = [];
  let buf = "";
  let quote: "'" | '"' | "`" | null = null;
  for (let i = 0; i < command.length; i += 1) {
    const ch = command[i];
    if (quote) {
      buf += ch;
      if (quote !== "'" && ch === "\\" && i + 1 < command.length) {
        buf += command[++i];
        continue;
      }
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === "'" || ch === '"' || ch === "`") {
      quote = ch;
      buf += ch;
      continue;
    }
    if (ch === "\\" && i + 1 < command.length) {
      buf += ch + command[++i];
      continue;
    }
    const two = command.slice(i, i + 2);
    if (two === "&&" || two === "||") {
      const seg = buf.trim();
      if (seg) out.push(seg);
      buf = "";
      i += 1;
      continue;
    }
    if (ch === ";" || ch === "\n" || ch === "|") {
      const seg = buf.trim();
      if (seg) out.push(seg);
      buf = "";
      continue;
    }
    buf += ch;
  }
  const tail = buf.trim();
  if (tail) out.push(tail);
  return out;
}

function leadingExecBase(segment: string): string {
  const parts = segment.trim().split(/\s+/);
  for (const raw of parts) {
    if (!raw || /^[A-Za-z_][A-Za-z0-9_]*=/.test(raw)) continue;
    const base = raw
      .replace(/^['"`]|['"`]$/g, "")
      .replace(/\\/g, "/")
      .split("/")
      .pop()
      ?.replace(/\.(exe|cmd|bat|ps1)$/i, "")
      .toLowerCase();
    if (!base) continue;
    if (
      base === "sudo" ||
      base === "env" ||
      base === "nohup" ||
      base === "command" ||
      base === "xargs"
    ) {
      continue;
    }
    return base;
  }
  return "";
}

/**
 * 从多段管道/链式命令中提取真正命中拦截规则的危险片段，供默认折叠态单行呈现。
 */
export function extractDangerousClause(
  command: string,
  hits?: AskHitItem[]
): DangerousClauseResult {
  const trimmed = (command ?? "").trim();
  if (!trimmed) {
    return { snippet: "(空命令)", collapsible: false, segmentCount: 0 };
  }

  const segments = splitTopLevelSegments(trimmed);
  const hitExecs = new Set(
    (hits ?? [])
      .map((h) =>
        (h.executable || "")
          .replace(/\\/g, "/")
          .split("/")
          .pop()
          ?.replace(/\.(exe|cmd|bat|ps1)$/i, "")
          .toLowerCase()
      )
      .filter((v): v is string => Boolean(v))
  );

  if (segments.length > 1) {
    for (let i = segments.length - 1; i >= 0; i -= 1) {
      const seg = segments[i];
      const base = leadingExecBase(seg);
      if (base && hitExecs.has(base)) {
        return { snippet: seg, collapsible: true, segmentCount: segments.length };
      }
    }
    for (let i = segments.length - 1; i >= 0; i -= 1) {
      const seg = segments[i];
      const base = leadingExecBase(seg);
      if (
        (base && DANGER_VERBS.has(base)) ||
        /\bgit\s+(?:reset|clean|restore|push\b[^\n]*--force)\b/i.test(seg)
      ) {
        return { snippet: seg, collapsible: true, segmentCount: segments.length };
      }
    }
    return {
      snippet: segments[0],
      collapsible: true,
      segmentCount: segments.length,
    };
  }

  const firstLine = trimmed.split(/\r?\n/)[0] ?? trimmed;
  const collapsible = trimmed.includes("\n") || trimmed.length > 56;
  return {
    snippet: firstLine,
    collapsible,
    segmentCount: 1,
  };
}

export interface SessionActionCopy {
  label: string;
  title: string;
}

export function getApprovalSessionActionCopy(
  item: PendingApprovalItem
): SessionActionCopy {
  if (item.kind === "sandbox_access") {
    return {
      label: item.exactScopeOnly ? "30 分钟内允许该路径" : "30 分钟内允许该目录",
      title: item.writeRequired
        ? "在当前节点 30 分钟内允许对该范围执行读写与命令"
        : "在当前节点 30 分钟内允许对该范围执行只读访问",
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

  const clause = useMemo(
    () => extractDangerousClause(item.command, item.hits),
    [item.command, item.hits]
  );

  const sandboxTargetPath = useMemo(
    () => (isSandboxAccess ? formatPath(item.targetPath || item.command) : ""),
    [isSandboxAccess, item.targetPath, item.command]
  );

  const sandboxPathParts = useMemo(
    () => splitPathParts(sandboxTargetPath),
    [sandboxTargetPath]
  );

  const sandboxGrantScope = useMemo(
    () => (isSandboxAccess ? formatPath(item.grantScope || "") : ""),
    [isSandboxAccess, item.grantScope]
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
    const accessModeLabel = item.exactScopeOnly
      ? "精准路径"
      : item.writeRequired
        ? "读写与执行"
        : "仅只读";

    return (
      <div className="appr-card-island">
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
    <div className="appr-card-island">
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
                ? "收起"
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

            {(item.hits?.length ?? 0) > 1 ? (
              <div className="appr-full-hits">
                {(item.hits ?? []).map((h, idx) => (
                  <span key={idx} className="appr-full-hit" title={h.why}>
                    <code>{h.executable}</code>
                    <span>{h.rule}</span>
                  </span>
                ))}
              </div>
            ) : null}

            <div className="appr-full-meta">
              <span className="appr-full-env">
                完整执行链路 · 共 {Math.max(1, clause.segmentCount)} 段 · #{item.sid}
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
