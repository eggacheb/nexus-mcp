import React, { useMemo } from "react";
import { AnsiText, hasAnsi } from "./AnsiText";

const MAX_HIGHLIGHT_LINES = 400;
const MAX_HIGHLIGHT_CHARS = 36_000;

const REDACT_RE = /(\[REDACTED[^\]]*\]|<REDACTED>|\[已脱敏[^\]]*\]|\*{3,}REDACTED\*{3,}|\*{4,})/gi;

function renderWithRedaction(text: string, keyPrefix: string): React.ReactNode {
  if (!text) return text;
  REDACT_RE.lastIndex = 0;
  if (!REDACT_RE.test(text)) return text;
  REDACT_RE.lastIndex = 0;
  const out: React.ReactNode[] = [];
  let last = 0;
  let m: RegExpExecArray | null;
  let idx = 0;
  while ((m = REDACT_RE.exec(text)) !== null) {
    if (m.index > last) out.push(text.slice(last, m.index));
    out.push(
      <span key={`${keyPrefix}-r-${idx++}`} className="tp-redacted">
        {m[0]}
      </span>
    );
    last = m.index + m[0].length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}

/* ============================================================================
 * 1. JSON Syntax Highlighter (with Redacted Token Emphasis)
 * ============================================================================ */

const JSON_TOKEN_RE =
  /("(?:\\.|[^"\\])*")(\s*:)?|\b(true|false|null)\b|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|[{}\[\],:]/g;

function prettyJsonText(raw?: string | null): { text: string; isJson: boolean } {
  const trimmed = (raw ?? "").trim();
  if (!trimmed) return { text: "{}", isJson: true };
  try {
    const parsed: unknown = JSON.parse(trimmed);
    return { text: JSON.stringify(parsed, null, 2), isJson: true };
  } catch {
    return { text: trimmed, isJson: trimmed.startsWith("{") || trimmed.startsWith("[") };
  }
}

export const JsonHighlightView = React.memo(function JsonHighlightView({
  raw,
  maxHeight = 280,
}: {
  raw?: string | null;
  maxHeight?: number;
}) {
  const { text, isJson } = useMemo(() => prettyJsonText(raw), [raw]);

  const nodes = useMemo(() => {
    if (!isJson || text.length > MAX_HIGHLIGHT_CHARS) {
      return renderWithRedaction(text, "raw");
    }
    const out: React.ReactNode[] = [];
    let last = 0;
    let idx = 0;
    JSON_TOKEN_RE.lastIndex = 0;
    let m: RegExpExecArray | null;
    while ((m = JSON_TOKEN_RE.exec(text)) !== null) {
      if (m.index > last) out.push(text.slice(last, m.index));
      const [full, strTok, colonPart, kwTok] = m;
      if (strTok !== undefined) {
        if (colonPart) {
          out.push(
            <span key={idx++} className="tp-j-key">
              {strTok}
            </span>
          );
          out.push(
            <span key={idx++} className="tp-j-punct">
              {colonPart}
            </span>
          );
        } else {
          out.push(
            <span key={idx++} className="tp-j-str">
              {renderWithRedaction(strTok, `js-${idx}`)}
            </span>
          );
        }
      } else if (kwTok !== undefined) {
        out.push(
          <span key={idx++} className={kwTok === "null" ? "tp-j-null" : "tp-j-bool"}>
            {kwTok}
          </span>
        );
      } else if (full.length === 1 && "{}[],:".includes(full)) {
        out.push(
          <span key={idx++} className="tp-j-punct">
            {full}
          </span>
        );
      } else {
        out.push(
          <span key={idx++} className="tp-j-num">
            {full}
          </span>
        );
      }
      last = m.index + full.length;
    }
    if (last < text.length) out.push(text.slice(last));
    return out;
  }, [text, isJson]);

  return (
    <pre className="tp-pre tp-json" style={{ maxHeight }}>
      {nodes}
    </pre>
  );
});

/* ============================================================================
 * 2. Lightweight Multi-Language Line Syntax Highlighter
 * ============================================================================ */

type CodeLang = "py" | "js" | "rust" | "go" | "json" | "css" | "sh" | "toml" | "md" | "plain";

function detectLangFromPath(path: string): CodeLang {
  const lower = path.trim().toLowerCase();
  const ext = lower.includes(".") ? lower.slice(lower.lastIndexOf(".") + 1) : "";
  if (ext === "py" || ext === "pyw" || ext === "pyi") return "py";
  if (["ts", "tsx", "js", "jsx", "mjs", "cjs", "vue", "svelte"].includes(ext)) return "js";
  if (ext === "rs") return "rust";
  if (ext === "go") return "go";
  if (ext === "json" || ext === "jsonc" || ext === "json5") return "json";
  if (ext === "css" || ext === "scss" || ext === "less") return "css";
  if (["sh", "bash", "zsh", "ps1", "bat", "cmd"].includes(ext)) return "sh";
  if (["toml", "yaml", "yml", "ini", "env", "conf"].includes(ext)) return "toml";
  if (ext === "md" || ext === "mdx") return "md";
  return "plain";
}

const LANG_KEYWORDS: Record<Exclude<CodeLang, "plain" | "json" | "md">, Set<string>> = {
  py: new Set([
    "def", "class", "import", "from", "as", "return", "yield", "async", "await",
    "if", "elif", "else", "for", "while", "in", "not", "and", "or", "is",
    "try", "except", "finally", "raise", "with", "pass", "break", "continue",
    "lambda", "True", "False", "None", "self", "cls",
  ]),
  js: new Set([
    "import", "export", "from", "default", "const", "let", "var", "function",
    "return", "async", "await", "if", "else", "for", "while", "switch", "case",
    "break", "continue", "try", "catch", "finally", "throw", "new", "class",
    "extends", "implements", "interface", "type", "enum", "readonly", "public",
    "private", "protected", "true", "false", "null", "undefined", "void", "typeof",
  ]),
  rust: new Set([
    "use", "mod", "pub", "fn", "let", "mut", "const", "static", "struct", "enum",
    "impl", "trait", "type", "where", "for", "in", "if", "else", "match", "loop",
    "while", "return", "break", "continue", "async", "await", "move", "ref",
    "unsafe", "extern", "crate", "self", "Self", "super", "true", "false", "Some", "None", "Ok", "Err",
  ]),
  go: new Set([
    "package", "import", "func", "var", "const", "type", "struct", "interface",
    "return", "if", "else", "for", "range", "switch", "case", "default", "go",
    "defer", "select", "chan", "map", "true", "false", "nil", "error",
  ]),
  css: new Set(["import", "media", "keyframes", "supports", "important", "from", "to"]),
  sh: new Set([
    "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while",
    "case", "esac", "function", "export", "local", "return", "exit", "set", "echo",
  ]),
  toml: new Set(["true", "false", "null", "yes", "no"]),
};

const CODE_TOKEN_RE =
  /(#\[[^\]]*\]|@[A-Za-z_]\w*)|("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`)|\b(0x[0-9a-fA-F_]+|\d+(?:\.\d+)?)\b|\b([A-Za-z_]\w*)\b/g;

function highlightCodeLine(line: string, lang: CodeLang, lineIdx: number): React.ReactNode {
  if (!line) return "\u00a0";
  if (lang === "plain") return renderWithRedaction(line, `p-${lineIdx}`);
  if (lang === "md") {
    if (/^\s*#{1,6}\s/.test(line)) {
      return <span className="tp-tok-kw">{line}</span>;
    }
    if (/^\s*```/.test(line)) {
      return <span className="tp-tok-comment">{line}</span>;
    }
    return renderWithRedaction(line, `md-${lineIdx}`);
  }

  // Split trailing line comment cleanly outside quotes
  const hashComment = lang === "py" || lang === "sh" || lang === "toml";
  const slashComment = lang === "js" || lang === "rust" || lang === "go" || lang === "css";
  let codePart = line;
  let commentPart = "";

  if (hashComment || slashComment) {
    let quote: string | null = null;
    for (let i = 0; i < line.length; i++) {
      const ch = line[i];
      if (quote) {
        if (ch === "\\" && i + 1 < line.length) {
          i++;
          continue;
        }
        if (ch === quote) quote = null;
        continue;
      }
      if (ch === '"' || ch === "'" || ch === "`") {
        quote = ch;
        continue;
      }
      if (hashComment && ch === "#" && !(lang === "rust" && line[i + 1] === "[")) {
        codePart = line.slice(0, i);
        commentPart = line.slice(i);
        break;
      }
      if (slashComment && ch === "/" && line[i + 1] === "/") {
        codePart = line.slice(0, i);
        commentPart = line.slice(i);
        break;
      }
    }
  }

  if (lang === "json") {
    return (
      <>
        {renderJsonInline(codePart, lineIdx)}
        {commentPart && <span className="tp-tok-comment">{commentPart}</span>}
      </>
    );
  }

  const kwSet = LANG_KEYWORDS[lang];
  const out: React.ReactNode[] = [];
  let last = 0;
  let k = 0;
  CODE_TOKEN_RE.lastIndex = 0;
  let m: RegExpExecArray | null;
  while ((m = CODE_TOKEN_RE.exec(codePart)) !== null) {
    if (m.index > last) out.push(codePart.slice(last, m.index));
    const [full, attrTok, strTok, numTok, identTok] = m;
    if (attrTok) {
      out.push(
        <span key={k++} className="tp-tok-attr">
          {attrTok}
        </span>
      );
    } else if (strTok) {
      out.push(
        <span key={k++} className="tp-tok-str">
          {renderWithRedaction(strTok, `cs-${lineIdx}-${k}`)}
        </span>
      );
    } else if (numTok) {
      out.push(
        <span key={k++} className="tp-tok-num">
          {numTok}
        </span>
      );
    } else if (identTok && kwSet.has(identTok)) {
      out.push(
        <span key={k++} className="tp-tok-kw">
          {identTok}
        </span>
      );
    } else {
      out.push(full);
    }
    last = m.index + full.length;
  }
  if (last < codePart.length) out.push(codePart.slice(last));
  if (commentPart) {
    out.push(
      <span key="cmt" className="tp-tok-comment">
        {commentPart}
      </span>
    );
  }
  return out;
}

function renderJsonInline(line: string, lineIdx: number): React.ReactNode {
  const out: React.ReactNode[] = [];
  let last = 0;
  let k = 0;
  JSON_TOKEN_RE.lastIndex = 0;
  let m: RegExpExecArray | null;
  while ((m = JSON_TOKEN_RE.exec(line)) !== null) {
    if (m.index > last) out.push(line.slice(last, m.index));
    const [full, strTok, colonPart, kwTok] = m;
    if (strTok !== undefined) {
      if (colonPart) {
        out.push(
          <span key={k++} className="tp-j-key">
            {strTok}
          </span>
        );
        out.push(
          <span key={k++} className="tp-j-punct">
            {colonPart}
          </span>
        );
      } else {
        out.push(
          <span key={k++} className="tp-j-str">
            {renderWithRedaction(strTok, `jl-${lineIdx}-${k}`)}
          </span>
        );
      }
    } else if (kwTok !== undefined) {
      out.push(
        <span key={k++} className={kwTok === "null" ? "tp-j-null" : "tp-j-bool"}>
          {kwTok}
        </span>
      );
    } else if (full.length === 1 && "{}[],:".includes(full)) {
      out.push(
        <span key={k++} className="tp-j-punct">
          {full}
        </span>
      );
    } else {
      out.push(
        <span key={k++} className="tp-j-num">
          {full}
        </span>
      );
    }
    last = m.index + full.length;
  }
  if (last < line.length) out.push(line.slice(last));
  return out;
}

/* ============================================================================
 * 3. Structured Tool Result Parser & Renderer
 * ============================================================================ */

function splitPathParts(path: string): { dir: string; base: string } {
  const norm = path.replace(/\\/g, "/");
  const idx = norm.lastIndexOf("/");
  if (idx < 0) return { dir: "", base: norm };
  return { dir: norm.slice(0, idx + 1), base: norm.slice(idx + 1) };
}

function formatReadMetaSegment(raw: string): { text: string; tone?: "accent" | "muted" } {
  const s = raw.trim();
  // "第 1-40 行，共 72 行" -> "1–40 / 72 行"
  const rangeM = /^第\s*(\d+)-(\d+)\s*(行|项)，共\s*(\d+)\s*(行|项)(.*)$/.exec(s);
  if (rangeM) {
    return { text: `${rangeM[1]}–${rangeM[2]} / ${rangeM[4]} ${rangeM[3]}` };
  }
  // "用 offset=41 继续" -> "后续 offset=41"
  const offM = /^用\s*(offset=\d+)\s*继续$/.exec(s);
  if (offM) {
    return { text: `续读 ${offM[1]}`, tone: "accent" };
  }
  return { text: s, tone: "muted" };
}

const READ_HEADER_RE = /^\[(文件|目录|媒体)\s+([^|\]]+?)\s*\|\s*([^\]]+)\](?:\r?\n([\s\S]*))?$/;
const NUMBERED_LINE_RE = /^\s*(\d+)\t(.*)$/;
const EDIT_WRITE_HEADER_RE =
  /^(已编辑|已新建|已覆盖)\s+([^\s（(]+)(?:（([^）]+)）)?(?:\r?\n([\s\S]*))?$/;

interface ParsedBashResult {
  status?: string;
  exitCode?: string;
  elapsed?: string;
  jobId?: string;
  promoted?: boolean;
  timedOut?: string;
  note?: string;
  body: string;
}

function parseBashResult(text: string): ParsedBashResult | null {
  if (!text.startsWith("status: ")) return null;
  const sepIdx = text.indexOf("\n\n");
  const headText = sepIdx >= 0 ? text.slice(0, sepIdx) : text;
  const body = sepIdx >= 0 ? text.slice(sepIdx + 2) : "";
  const headLines = headText.split(/\r?\n/);
  const parsed: ParsedBashResult = { body };
  let validCount = 0;

  for (const line of headLines) {
    const colon = line.indexOf(":");
    if (colon <= 0) return null;
    const k = line.slice(0, colon).trim();
    const v = line.slice(colon + 1).trim();
    if (k === "status") {
      parsed.status = v;
      validCount++;
    } else if (k === "exit_code") {
      parsed.exitCode = v;
      validCount++;
    } else if (k === "elapsed") {
      parsed.elapsed = v;
      validCount++;
    } else if (k === "job_id") {
      parsed.jobId = v;
      validCount++;
    } else if (k === "promoted_to_job") {
      parsed.promoted = v === "true";
      validCount++;
    } else if (k === "timed_out") {
      parsed.timedOut = v;
      validCount++;
    } else if (k === "note" || k === "truncated" || k === "spill_capped") {
      parsed.note = parsed.note ? `${parsed.note} · ${v}` : v;
      validCount++;
    } else if (k === "terminated_reason" || k === "total_bytes") {
      validCount++;
    }
  }
  return validCount >= 1 ? parsed : null;
}

function renderNumberedCodeBlock(
  body: string,
  pathHint: string,
  maxHeight: number
): React.ReactNode {
  const rawLines = body.split(/\r?\n/);
  const lang = detectLangFromPath(pathHint);
  const canHighlight = rawLines.length <= MAX_HIGHLIGHT_LINES && body.length <= MAX_HIGHLIGHT_CHARS;
  const parsedLines = rawLines.map((line) => {
    const m = NUMBERED_LINE_RE.exec(line);
    return m ? { num: m[1], code: m[2] } : { num: null, code: line };
  });
  const hasLineNums = parsedLines.some((l) => l.num !== null);

  if (!hasLineNums) {
    return (
      <pre className="tp-pre" style={{ maxHeight }}>
        {hasAnsi(body) ? <AnsiText text={body} /> : renderWithRedaction(body, "fb")}
      </pre>
    );
  }

  return (
    <div className="tp-code-viewport" style={{ maxHeight }}>
      {parsedLines.map((entry, idx) => (
        <div key={idx} className="tp-code-row">
          <span className="tp-code-ln">{entry.num ?? ""}</span>
          <span className="tp-code-src">
            {canHighlight ? highlightCodeLine(entry.code, lang, idx) : entry.code || "\u00a0"}
          </span>
        </div>
      ))}
    </div>
  );
}

function renderGrepResult(text: string, maxHeight: number): React.ReactNode | null {
  const lines = text.split(/\r?\n/);
  const hasMatchLine = lines.some((l) => /^\s{2}\d+[:-]/.test(l));
  if (!hasMatchLine) return null;

  let summaryLine = "";
  let contentLines = lines;
  const lastNonEmpty = lines[lines.length - 1]?.trim() ?? "";
  if (lastNonEmpty.startsWith("共 ") || lastNonEmpty.startsWith("已显示") || lastNonEmpty.startsWith("已达 ")) {
    summaryLine = lastNonEmpty.replace(/[。.]$/, "");
    contentLines = lines.slice(0, -1);
    while (contentLines.length > 0 && !contentLines[contentLines.length - 1].trim()) {
      contentLines = contentLines.slice(0, -1);
    }
  }

  return (
    <div className="tp-structured">
      {summaryLine && (
        <div className="tp-meta-bar">
          <span className="tp-meta-kind">搜索</span>
          <span className="tp-meta-chip">{summaryLine}</span>
        </div>
      )}
      <div className="tp-code-viewport" style={{ maxHeight }}>
        {contentLines.map((line, idx) => {
          const hit = /^\s{2}(\d+)([:-])(.*)$/.exec(line);
          if (hit) {
            const isCtx = hit[2] === "-";
            return (
              <div key={idx} className={`tp-code-row ${isCtx ? "is-ctx" : "is-hit"}`}>
                <span className="tp-code-ln">{hit[1]}</span>
                <span className="tp-code-src">{renderWithRedaction(hit[3], `gp-${idx}`)}</span>
              </div>
            );
          }
          if (!line.trim()) {
            return <div key={idx} className="tp-grep-gap" />;
          }
          const { dir, base } = splitPathParts(line.trim());
          return (
            <div key={idx} className="tp-grep-file">
              {dir && <span className="tp-path-dir">{dir}</span>}
              <span className="tp-path-base">{base}</span>
            </div>
          );
        })}
      </div>
    </div>
  );
}

export const ToolResultView = React.memo(function ToolResultView({
  tool,
  text,
  isError = false,
  isRunning = false,
  maxHeight = 320,
}: {
  tool: string;
  text?: string | null;
  isError?: boolean;
  isRunning?: boolean;
  maxHeight?: number;
}) {
  const rendered = useMemo(() => {
    if (isRunning) {
      return <div className="tp-empty">命令正在执行中…</div>;
    }
    const raw = text ?? "";
    if (!raw) {
      return <div className="tp-empty">无文本输出</div>;
    }

    if (isError) {
      return (
        <pre className="tp-pre is-err" style={{ maxHeight }}>
          {hasAnsi(raw) ? <AnsiText text={raw} /> : renderWithRedaction(raw, "err")}
        </pre>
      );
    }

    // 1. [文件 / 目录 / 媒体 path | meta]
    const readM = READ_HEADER_RE.exec(raw);
    if (readM) {
      const [, kind, pathRaw, metaRaw, body = ""] = readM;
      const { dir, base } = splitPathParts(pathRaw.trim());
      const metaChips = metaRaw
        .split(/[；|]/)
        .map((seg) => seg.trim())
        .filter(Boolean)
        .map(formatReadMetaSegment);

      return (
        <div className="tp-structured">
          <div className="tp-meta-bar">
            <div className="tp-meta-bar__left">
              <span className="tp-meta-kind">{kind}</span>
              <span className="tp-meta-path" title={pathRaw.trim()}>
                {dir && <span className="tp-path-dir">{dir}</span>}
                <span className="tp-path-base">{base}</span>
              </span>
            </div>
            <div className="tp-meta-bar__right">
              {metaChips.map((chip, idx) => (
                <span
                  key={idx}
                  className={`tp-meta-chip ${chip.tone === "accent" ? "is-accent" : ""}`.trim()}
                >
                  {chip.text}
                </span>
              ))}
            </div>
          </div>

          {kind === "目录" && body ? (
            <div className="tp-dir-list" style={{ maxHeight }}>
              {body.split(/\r?\n/).map((entry, idx) => {
                const isDir = entry.endsWith("/");
                return (
                  <div
                    key={idx}
                    className={`tp-dir-item ${isDir ? "is-dir" : ""}`.trim()}
                  >
                    {entry}
                  </div>
                );
              })}
            </div>
          ) : body ? (
            renderNumberedCodeBlock(body, pathRaw.trim(), maxHeight)
          ) : null}
        </div>
      );
    }

    // 2. 已编辑 / 已新建 / 已覆盖
    const ewM = EDIT_WRITE_HEADER_RE.exec(raw);
    if (ewM) {
      const [, verb, pathRaw, detail = "", body = ""] = ewM;
      const { dir, base } = splitPathParts(pathRaw.trim());
      const chips = detail
        .split(/[，,]/)
        .map((s) => s.trim())
        .filter(Boolean);

      return (
        <div className="tp-structured">
          <div className="tp-meta-bar">
            <div className="tp-meta-bar__left">
              <span className="tp-meta-kind is-ok">{verb}</span>
              <span className="tp-meta-path" title={pathRaw.trim()}>
                {dir && <span className="tp-path-dir">{dir}</span>}
                <span className="tp-path-base">{base}</span>
              </span>
            </div>
            {chips.length > 0 && (
              <div className="tp-meta-bar__right">
                {chips.map((c, i) => (
                  <span key={i} className="tp-meta-chip">
                    {c}
                  </span>
                ))}
              </div>
            )}
          </div>
          {body ? renderNumberedCodeBlock(body, pathRaw.trim(), maxHeight) : null}
        </div>
      );
    }

    // 3. bash / job_output status header
    const bashParsed = parseBashResult(raw);
    if (bashParsed) {
      const exitNum =
        bashParsed.exitCode !== undefined ? Number(bashParsed.exitCode) : null;
      const isBadExit =
        (exitNum !== null && !Number.isNaN(exitNum) && exitNum !== 0) ||
        Boolean(bashParsed.timedOut);

      return (
        <div className="tp-structured">
          <div className="tp-meta-bar">
            <div className="tp-meta-bar__left">
              <span
                className={`tp-meta-kind ${
                  bashParsed.status === "running"
                    ? "is-accent"
                    : isBadExit
                      ? "is-err"
                      : "is-ok"
                }`.trim()}
              >
                {bashParsed.timedOut
                  ? "超时"
                  : bashParsed.status === "running"
                    ? "运行中"
                    : bashParsed.exitCode !== undefined
                      ? `exit ${bashParsed.exitCode}`
                      : bashParsed.status || "已结束"}
              </span>
              {bashParsed.jobId && (
                <span className="tp-meta-chip tp-mono">{bashParsed.jobId}</span>
              )}
              {bashParsed.promoted && (
                <span className="tp-meta-chip is-accent">已转后台</span>
              )}
            </div>
            {bashParsed.elapsed && (
              <div className="tp-meta-bar__right">
                <span className="tp-meta-chip tp-mono">{bashParsed.elapsed}</span>
              </div>
            )}
          </div>
          {bashParsed.note && <div className="tp-meta-note">{bashParsed.note}</div>}
          {bashParsed.body && bashParsed.body.trim() !== "（无输出）" ? (
            <pre className="tp-pre" style={{ maxHeight }}>
              {hasAnsi(bashParsed.body) ? (
                <AnsiText text={bashParsed.body} />
              ) : (
                renderWithRedaction(bashParsed.body, "bo")
              )}
            </pre>
          ) : (
            <div className="tp-empty">无输出</div>
          )}
        </div>
      );
    }

    // 4. grep results
    if (tool === "grep") {
      const grepNode = renderGrepResult(raw, maxHeight);
      if (grepNode) return grepNode;
    }

    // 5. Pure JSON response (e.g. upstream MCP tools)
    const trimmed = raw.trim();
    if (
      (trimmed.startsWith("{") && trimmed.endsWith("}")) ||
      (trimmed.startsWith("[") && trimmed.endsWith("]"))
    ) {
      try {
        JSON.parse(trimmed);
        return <JsonHighlightView raw={trimmed} maxHeight={maxHeight} />;
      } catch {
        // not valid JSON
      }
    }

    // 6. Default ANSI / plain text with redaction emphasis
    return (
      <pre className="tp-pre" style={{ maxHeight }}>
        {hasAnsi(raw) ? <AnsiText text={raw} /> : renderWithRedaction(raw, "def")}
      </pre>
    );
  }, [tool, text, isError, isRunning, maxHeight]);

  return <>{rendered}</>;
});

function renderInlinePath(rawPath: string, keyPrefix: string): React.ReactNode {
  const clean = rawPath.trim();
  const slashIdx = clean.lastIndexOf("/");
  if (slashIdx >= 0 && slashIdx < clean.length - 1) {
    return (
      <span key={keyPrefix} className="ws-arg-path">
        <span className="ws-arg-dir">{clean.slice(0, slashIdx + 1)}</span>
        <span className="ws-arg-file">{clean.slice(slashIdx + 1)}</span>
      </span>
    );
  }
  return (
    <span key={keyPrefix} className="ws-arg-file">
      {clean}
    </span>
  );
}

const INLINE_KV_RE = /^([a-zA-Z_][a-zA-Z0-9_]*)=([\s\S]+)$/;
const INLINE_GREP_RE = /^(\/[^/]+\/)(?:\s+in\s+(.+))?$/;

/**
 * Lightweight inline semantic highlighter for non-shell tool call summaries
 * (paths, grep regexes, key=value pairs, and file transfer arrows).
 */
export const InlineToolSummary = React.memo(function InlineToolSummary({
  summary,
}: {
  summary: string;
}) {
  const text = (summary ?? "").trim();
  if (!text) return null;

  // 1. grep: /pattern/ in path
  const grepMatch = INLINE_GREP_RE.exec(text);
  if (grepMatch) {
    return (
      <>
        <span className="ws-arg-re">{grepMatch[1]}</span>
        {grepMatch[2] && (
          <>
            <span className="ws-arg-sep"> in </span>
            {renderInlinePath(grepMatch[2], "grep-p")}
          </>
        )}
      </>
    );
  }

  // 2. file_transfer: src → dst
  if (text.includes(" → ")) {
    const [src, dst] = text.split(" → ", 2);
    return (
      <>
        {renderInlinePath(src, "ft-src")}
        <span className="ws-arg-arrow"> → </span>
        {renderInlinePath(dst, "ft-dst")}
      </>
    );
  }

  // 3. key=value tokens (e.g. target_id=prj_r4v3vtm9 job_id=job-391)
  if (/^[a-zA-Z_][a-zA-Z0-9_]*=/.test(text)) {
    const parts = text.split(/\s+/);
    const hasAllKv = parts.every((p) => INLINE_KV_RE.test(p));
    if (hasAllKv) {
      return (
        <>
          {parts.map((part, idx) => {
            const m = INLINE_KV_RE.exec(part)!;
            return (
              <span key={idx} className="ws-arg-kv">
                {idx > 0 ? " " : ""}
                <span className="ws-arg-k">{m[1]}=</span>
                <span className="ws-arg-v">{m[2]}</span>
              </span>
            );
          })}
        </>
      );
    }
  }

  // 4. File / directory path or filename with extension (e.g. script/min/bench-archive.py, README.md)
  if (
    !text.includes(" ") &&
    (text.includes("/") || /\.[a-zA-Z0-9]{1,8}$/.test(text))
  ) {
    return <>{renderInlinePath(text, "path")}</>;
  }

  return <span className="ws-arg-plain">{text}</span>;
});
