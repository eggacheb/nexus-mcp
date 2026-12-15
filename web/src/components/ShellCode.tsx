import React, { useMemo, useState } from "react";
import { IconCheck, IconCopy } from "./Icons";

type ShellTokenKind =
  | "ws"
  | "cmd"
  | "cmd-danger"
  | "kw"
  | "subcmd"
  | "subcmd-danger"
  | "flag"
  | "str"
  | "op"
  | "redir"
  | "env"
  | "path"
  | "num"
  | "comment"
  | "redacted"
  | "plain";

interface ShellToken {
  kind: ShellTokenKind;
  text: string;
}

const SHELL_KEYWORDS = new Set([
  "if",
  "then",
  "else",
  "elif",
  "fi",
  "for",
  "in",
  "do",
  "done",
  "while",
  "until",
  "case",
  "esac",
  "function",
  "export",
  "local",
  "readonly",
  "unset",
  "set",
  "cd",
  "pwd",
  "echo",
  "printf",
  "return",
  "exit",
  "true",
  "false",
  "time",
  "exec",
]);

const DANGER_CMDS = new Set([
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
]);

const WRAPPER_PREFIXES = new Set([
  "sudo",
  "env",
  "nohup",
  "nice",
  "command",
  "builtin",
  "xargs",
]);

const SUBCMD_HOSTS = new Set([
  "git",
  "cargo",
  "npm",
  "pnpm",
  "yarn",
  "bun",
  "docker",
  "kubectl",
  "systemctl",
  "rustup",
]);

const GIT_DANGER_SUBCMDS = new Set(["reset", "clean", "restore"]);

function stripExecBase(word: string): string {
  const norm = word.replace(/\\/g, "/");
  const base = norm.includes("/") ? (norm.split("/").pop() ?? norm) : norm;
  return base.replace(/\.(exe|cmd|bat|ps1)$/i, "").toLowerCase();
}

export function tokenizeShellCommand(input: string, singleLine = false): ShellToken[] {
  const src = singleLine ? input.replace(/\s*\r?\n\s*/g, " ↵ ") : input;
  if (!src) return [];

  const tokens: ShellToken[] = [];
  const len = src.length;
  let i = 0;
  let expectCommand = true;
  let pendingSubcmdHost: string | null = null;

  while (i < len) {
    const ch = src[i];

    // 1. Whitespace & newlines
    if (ch === " " || ch === "\t" || ch === "\r" || ch === "\n") {
      const start = i;
      let sawNewline = false;
      while (
        i < len &&
        (src[i] === " " || src[i] === "\t" || src[i] === "\r" || src[i] === "\n")
      ) {
        if (src[i] === "\n") {
          const prevNonCr = start > 0 ? src[start - 1] : "";
          if (prevNonCr !== "\\") sawNewline = true;
        }
        i++;
      }
      tokens.push({ kind: "ws", text: src.slice(start, i) });
      if (sawNewline) {
        expectCommand = true;
        pendingSubcmdHost = null;
      }
      continue;
    }

    // 2. Line continuation backslash
    if (ch === "\\" && (src[i + 1] === "\n" || (src[i + 1] === "\r" && src[i + 2] === "\n"))) {
      const step = src[i + 1] === "\r" ? 3 : 2;
      tokens.push({ kind: "op", text: src.slice(i, i + step) });
      i += step;
      continue;
    }

    // 3. Inline single-line newline glyph
    if (singleLine && ch === "↵") {
      tokens.push({ kind: "op", text: "↵" });
      i += 1;
      expectCommand = true;
      pendingSubcmdHost = null;
      continue;
    }

    // 4. Comments (# at start of command or after whitespace)
    if (ch === "#" && (i === 0 || /\s/.test(src[i - 1]))) {
      const start = i;
      while (i < len && src[i] !== "\n") i++;
      tokens.push({ kind: "comment", text: src.slice(start, i) });
      continue;
    }

    // 5. Redirections (2>&1, &>, >>, <<, >, <)
    const redirMatch = /^(?:\d*>&\d+|&>>|&>|\d*>>|\d*<<-?|\d*>|\d*<)/.exec(src.slice(i));
    if (redirMatch) {
      tokens.push({ kind: "redir", text: redirMatch[0] });
      i += redirMatch[0].length;
      continue;
    }

    // 6. Control operators (&&, ||, |, ;, &, (, ))
    const opMatch = /^(?:&&|\|\||[|;&()])/.exec(src.slice(i));
    if (opMatch) {
      tokens.push({ kind: "op", text: opMatch[0] });
      i += opMatch[0].length;
      expectCommand = true;
      pendingSubcmdHost = null;
      continue;
    }

    // 7. Quoted strings ('...', "...", `...`)
    if (ch === "'" || ch === '"' || ch === "`") {
      const quote = ch;
      const start = i;
      i++;
      while (i < len) {
        if (quote !== "'" && src[i] === "\\" && i + 1 < len) {
          i += 2;
          continue;
        }
        if (src[i] === quote) {
          i++;
          break;
        }
        i++;
      }
      const word = src.slice(start, i);
      tokens.push({
        kind: word.includes("***") || word.includes("REDACTED") ? "redacted" : "str",
        text: word,
      });
      if (expectCommand) expectCommand = false;
      continue;
    }

    // 8. Word token
    const start = i;
    while (
      i < len &&
      !/[\s|;&()<>'"`]/.test(src[i]) &&
      !(singleLine && src[i] === "↵")
    ) {
      if (src[i] === "\\" && i + 1 < len) {
        i += 2;
      } else {
        i++;
      }
    }
    const word = src.slice(start, i);
    if (!word) {
      tokens.push({ kind: "plain", text: src[i++] });
      continue;
    }

    if (word.includes("***") || /\[?REDACTED\]?/i.test(word)) {
      tokens.push({ kind: "redacted", text: word });
      continue;
    }

    // Environment assignment at command start: FOO=bar
    if (expectCommand && /^[A-Za-z_][A-Za-z0-9_]*=/.test(word)) {
      tokens.push({ kind: "env", text: word });
      continue;
    }

    // Environment variable reference: $VAR, ${VAR}, $env:PATH, %VAR%
    if (/^\$(?:\{[^}]+\}|[A-Za-z0-9_:]+)$/.test(word) || /^%[A-Za-z0-9_]+%$/.test(word)) {
      tokens.push({ kind: "env", text: word });
      if (expectCommand) expectCommand = false;
      continue;
    }

    if (expectCommand) {
      const base = stripExecBase(word);
      if (WRAPPER_PREFIXES.has(base)) {
        tokens.push({ kind: "kw", text: word });
        // keep expectCommand = true so the wrapped binary gets highlighted too!
        continue;
      }
      expectCommand = false;
      if (DANGER_CMDS.has(base)) {
        tokens.push({ kind: "cmd-danger", text: word });
        pendingSubcmdHost = null;
      } else if (SHELL_KEYWORDS.has(base)) {
        tokens.push({ kind: "kw", text: word });
        pendingSubcmdHost = null;
      } else {
        tokens.push({ kind: "cmd", text: word });
        pendingSubcmdHost = SUBCMD_HOSTS.has(base) ? base : null;
      }
      continue;
    }

    // Subcommand right after git/cargo/npm/pnpm/docker
    if (pendingSubcmdHost && !word.startsWith("-")) {
      const host = pendingSubcmdHost;
      pendingSubcmdHost = null;
      const low = word.toLowerCase();
      if (host === "git" && GIT_DANGER_SUBCMDS.has(low)) {
        tokens.push({ kind: "subcmd-danger", text: word });
      } else {
        tokens.push({ kind: "subcmd", text: word });
      }
      continue;
    }

    // Flags (--flag, -rf, /c on Windows cmd)
    if (
      /^--?[A-Za-z0-9][\w-]*(=.*)?$/.test(word) ||
      /^\/[cCkKqQsS]$/.test(word)
    ) {
      tokens.push({ kind: "flag", text: word });
      continue;
    }

    // Key=Value argument
    if (/^[A-Za-z_][A-Za-z0-9_.-]*=.+/.test(word)) {
      tokens.push({ kind: "env", text: word });
      continue;
    }

    // Pure numeric argument
    if (/^\d+(?:ms|s|m|h)?$/.test(word)) {
      tokens.push({ kind: "num", text: word });
      continue;
    }

    // File or directory path
    if (
      word.includes("/") ||
      word.includes("\\") ||
      /^[A-Za-z]:/.test(word) ||
      /\.(rs|ts|tsx|js|mjs|json|toml|md|css|html|sh|ps1|db|sql|log)$/i.test(word)
    ) {
      tokens.push({ kind: "path", text: word });
      continue;
    }

    tokens.push({ kind: "plain", text: word });
  }

  return tokens;
}

export interface ShellCodeProps {
  code: string;
  inline?: boolean;
  frameless?: boolean;
  label?: React.ReactNode;
  meta?: React.ReactNode;
  copyable?: boolean;
  maxHeight?: number;
  className?: string;
  onCopy?: (code: string) => void;
}

export function ShellCode({
  code,
  inline = false,
  frameless = false,
  label,
  meta,
  copyable = false,
  maxHeight = 260,
  className = "",
  onCopy,
}: ShellCodeProps) {
  const [copied, setCopied] = useState(false);
  const tokens = useMemo(() => tokenizeShellCommand(code, inline), [code, inline]);

  const handleCopy = async (e: React.MouseEvent) => {
    e.stopPropagation();
    if (!code) return;
    if (onCopy) {
      onCopy(code);
    } else {
      try {
        await navigator.clipboard.writeText(code);
      } catch {
        // ignore clipboard error
      }
    }
    setCopied(true);
    window.setTimeout(() => setCopied(false), 1500);
  };

  const renderedTokens =
    tokens.length === 0 ? (
      <span className="sh-tok sh-comment">(空命令)</span>
    ) : (
      tokens.map((t, idx) =>
        t.kind === "ws" ? (
          t.text
        ) : (
          <span key={idx} className={`sh-tok sh-${t.kind}`}>
            {t.text}
          </span>
        )
      )
    );

  if (inline) {
    return (
      <code className={`sh-inline ${className}`.trim()} title={code}>
        {renderedTokens}
      </code>
    );
  }

  const showHead = Boolean(label || meta || copyable);

  return (
    <div className={`sh-card ${frameless ? "is-frameless" : ""} ${className}`.trim()}>
      {showHead && (
        <div className="sh-card__head">
          <div className="sh-card__meta">
            {label && <span className="sh-card__label">{label}</span>}
            {meta}
          </div>
          {copyable && code && (
            <button
              type="button"
              className={`ws-tool-pane__copy ${copied ? "is-copied" : ""}`.trim()}
              onClick={(e) => void handleCopy(e)}
            >
              {copied ? <IconCheck size={12} /> : <IconCopy size={12} />}
              <span>{copied ? "已复制" : "复制命令"}</span>
            </button>
          )}
        </div>
      )}
      <pre className="sh-card__pre" style={{ maxHeight }}>
        <code>{renderedTokens}</code>
      </pre>
    </div>
  );
}
