import type React from "react";
import { useEffect, useMemo, useRef, useState } from "react";
import type { AskHitItem, PendingApprovalItem } from "../../lib/api";
import { IconCheck, IconChevronDown, IconCopy } from "../../components/Icons";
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
 * 去除 reason 中重复前缀的 matchedRule 及多余外层括号，避免主标题与副说明复读同一段文案。
 */
export function splitApprovalReason(
  matchedRule: string,
  reason: string
): SplitApprovalReason {
  const rule = (matchedRule ?? "").trim();
  const rawReason = (reason ?? "").trim();

  if (!rule) {
    return { title: rawReason || "命令待确认", detail: null };
  }
  if (!rawReason || rawReason === rule) {
    return { title: rule, detail: null };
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
  if (!rest || rest === rule) {
    return { title: rule, detail: null };
  }
  return { title: rule, detail: rest };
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
    // 优先匹配后端给出的命中可执行名（反向优先，因为清理/删除常在链路末尾）
    for (let i = segments.length - 1; i >= 0; i -= 1) {
      const seg = segments[i];
      const base = leadingExecBase(seg);
      if (base && hitExecs.has(base)) {
        return { snippet: seg, collapsible: true, segmentCount: segments.length };
      }
    }
    // 次优匹配常见高危动词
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
  const collapsible = trimmed.includes("\n") || trimmed.length > 46;
  return {
    snippet: firstLine,
    collapsible,
    segmentCount: 1,
  };
}

export function ApprovalPromptContent({
  item,
  expanded,
  onExpandedChange,
  codeMaxHeight = 170,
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

  const clause = useMemo(
    () => extractDangerousClause(item.command, item.hits),
    [item.command, item.hits]
  );

  const handleCopyCommand = async (e: React.MouseEvent) => {
    e.stopPropagation();
    if (!item.command) return;
    const ok = await writeClipboardText(item.command);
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
  const nodeName = item.nodeLabel || item.nodeId;
  const shellLabel = item.shellKind || item.toolName;
  const actorLabel = item.isSubagent
    ? item.agentRole || "子代理"
    : nodeName;
  const actorTitle = item.isSubagent
    ? `子代理 ${item.agentRole || ""} (#${item.sid}) · ${shellLabel} · ${nodeName}`
    : `${nodeName} · ${shellLabel} · #${item.sid}`;

  return (
    <div className="appr-card-island">
      {/* Row 1：默认折叠为单行危险片段，点击展开完整命令 */}
      {clause.collapsible ? (
        <button
          type="button"
          className="appr-island-row appr-island-row--btn"
          aria-expanded={expanded}
          onClick={() => onExpandedChange(!expanded)}
        >
          <span className="appr-snippet-wrap" title={clause.snippet}>
            <ShellCode code={clause.snippet} inline className="appr-snippet" />
          </span>
          <span className="appr-expand-hint">
            <span>{expanded ? "收起" : "展开"}</span>
            <IconChevronDown
              size={13}
              className={`appr-expand-chev ${expanded ? "is-open" : ""}`.trim()}
            />
          </span>
        </button>
      ) : (
        <div className="appr-island-row">
          <span className="appr-snippet-wrap" title={item.command}>
            <ShellCode code={clause.snippet} inline className="appr-snippet" />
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

      {/* 折叠展开区：完整命令 + 环境 + 复制 */}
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
                {shellLabel} · {nodeName} · #{item.sid}
              </span>
              <button
                type="button"
                className={`appr-text-copy ${copied ? "is-copied" : ""}`.trim()}
                onClick={(e) => void handleCopyCommand(e)}
              >
                {copied ? "已复制" : "复制"}
              </button>
            </div>
          </div>
        </Collapse>
      ) : null}

      {/* Row 2：单行极净上下文（左目录，右来源/节点） */}
      <div className="appr-island-row appr-island-row--ctx">
        <span className="appr-ctx-path" title={`${cwdDisplay} (${shellLabel})`}>
          {cwdDisplay}
        </span>
        <span
          className={`appr-ctx-actor ${item.isSubagent ? "is-subagent" : ""}`.trim()}
          title={actorTitle}
        >
          {actorLabel}
        </span>
      </div>
    </div>
  );
}
