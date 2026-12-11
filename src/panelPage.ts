import { ICON_DATA_URI_SVG } from "./icon.js";
import { TOOL_SUMMARY } from "./tools.js";
import { VERSION } from "./version.js";

const TOOL_ITEMS = TOOL_SUMMARY.map(
  (tool) => `<li><b>${tool.name}</b><span>${tool.summary}</span></li>`,
).join("\n      ");

export const PANEL_PAGE = `<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<link rel="icon" type="image/svg+xml" href="${ICON_DATA_URI_SVG}" />
<title>nexus-mcp 控制面板</title>
<style>
  :root {
    color-scheme: light;
    --bg: #f5f6f8; --card: #ffffff; --line: #e4e7ec; --text: #1f2328; --muted: #667085;
    --brand: #2563eb; --ok: #16a34a; --warn: #d97706; --bad: #dc2626;
    --mono: ui-monospace, "Cascadia Mono", Consolas, monospace;
  }
  * { box-sizing: border-box; }
  body {
    margin: 0; min-height: 100vh; background: var(--bg); color: var(--text);
    font: 14px/1.6 system-ui, "Segoe UI", "Microsoft YaHei", sans-serif;
    -webkit-font-smoothing: antialiased;
  }
  main {
    max-width: 1440px; margin: 0 auto; padding: 24px 28px 56px;
    display: grid; gap: 16px; grid-template-columns: repeat(2, minmax(0, 1fr));
    align-items: start;
  }
  header { grid-column: 1 / -1; display: flex; align-items: baseline; flex-wrap: wrap; gap: 10px; }
  h1 { margin: 0; font-size: 20px; font-weight: 650; letter-spacing: .2px; }
  .tag { font-size: 12px; color: var(--muted); }
  h2 {
    margin: 0 0 14px; font-size: 12px; font-weight: 600; color: var(--muted);
    letter-spacing: .6px; text-transform: uppercase;
  }
  h2 small { font-weight: 400; text-transform: none; letter-spacing: 0; margin-left: 6px; }
  .card {
    background: var(--card); border: 1px solid var(--line); border-radius: 12px;
    padding: 18px 20px; box-shadow: 0 1px 2px rgba(16,24,40,.04);
  }
  .wide { grid-column: 1 / -1; }
  .bench {
    grid-column: 1 / -1; display: flex; flex-wrap: wrap; align-items: center;
    gap: 18px 26px; background: var(--card); border: 1px solid var(--line);
    border-radius: 12px; padding: 14px 20px; box-shadow: 0 1px 2px rgba(16,24,40,.04);
  }
  .lights { display: flex; flex-wrap: wrap; gap: 8px 28px; flex: 1; min-width: 0; }
  .light { display: flex; align-items: center; gap: 10px; min-width: 150px; }
  .light b { display: block; font-weight: 600; font-size: 13px; }
  .light small { display: block; color: var(--muted); font-size: 12px; }
  .dot { width: 9px; height: 9px; border-radius: 50%; background: #c4c9d2; flex: none; }
  .light[data-state="up"] .dot,
  .light[data-state="running"] .dot { background: var(--ok); box-shadow: 0 0 0 4px rgba(22,163,74,.14); }
  .light[data-state="down"] .dot,
  .light[data-state="stopped"] .dot { background: var(--bad); box-shadow: 0 0 0 4px rgba(220,38,38,.12); }
  .light[data-state="connecting"] .dot,
  .light[data-state="unavailable"] .dot,
  .light[data-state="unconfigured"] .dot { background: var(--warn); box-shadow: 0 0 0 4px rgba(217,119,6,.12); }
  .row { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; }
  .row + .row { margin-top: 8px; }
  label { display: block; margin: 12px 0 6px; font-size: 12px; color: var(--muted); }
  label:first-of-type { margin-top: 0; }
  input, select, textarea {
    flex: 1; min-width: 0; background: #fff; color: var(--text);
    border: 1px solid #d0d5dd; border-radius: 8px; padding: 8px 11px; font: inherit;
    font-family: var(--mono); font-size: 13px;
  }
  textarea { resize: vertical; }
  select { flex: none; }
  input:focus, select:focus, textarea:focus { outline: none; border-color: var(--brand); box-shadow: 0 0 0 3px rgba(37,99,235,.14); }
  input[readonly] { background: #fafbfc; }
  button {
    background: var(--brand); color: #fff; border: 1px solid transparent; border-radius: 8px;
    padding: 8px 14px; font: inherit; cursor: pointer; white-space: nowrap;
  }
  button:hover { filter: brightness(1.05); }
  button:disabled { opacity: .55; cursor: default; }
  button.ghost { background: #fff; color: #344054; border-color: #d0d5dd; }
  button.danger { background: var(--bad); }
  button[data-armed="1"] { background: #b91c1c; border-color: #b91c1c; }
  a { color: var(--brand); }
  a[aria-disabled="true"] { color: var(--muted); pointer-events: none; text-decoration: none; }
  .hint { margin: 8px 0 0; color: var(--muted); font-size: 12px; }
  .alert { margin: 0; padding: 10px 14px; border-radius: 9px; font-size: 13px; grid-column: 1 / -1; }
  .alert[data-kind="error"] { background: #fef2f2; border: 1px solid #fecaca; color: #b91c1c; }
  .alert[data-kind="ok"] { background: #f0fdf4; border: 1px solid #bbf7d0; color: #15803d; }
  pre {
    margin: 0; height: 340px; overflow: auto; background: #fbfcfd; border: 1px solid var(--line);
    border-radius: 8px; padding: 10px 12px; font: 12px/1.65 var(--mono);
    white-space: pre-wrap; word-break: break-word; color: #344054;
  }
  pre .ts { color: #98a2b3; }
  pre .lv-error { color: #b91c1c; }
  pre .lv-warn { color: #b45309; }
  pre .lv-debug { color: #98a2b3; }
  .tools { list-style: none; margin: 0; padding: 0; display: grid; gap: 7px; }
  .tools li { display: flex; gap: 10px; align-items: baseline; font-size: 13px; }
  .tools b { font-family: var(--mono); font-size: 12px; color: var(--brand); min-width: 82px; }
  .tools span { color: var(--muted); }
  .up-tools-head {
    display: flex; align-items: center; justify-content: space-between;
    gap: 8px; flex-wrap: wrap; margin-bottom: 8px;
  }
  .up-tools-head input {
    width: 190px; max-width: 100%; padding: 4px 9px; font-size: 12px;
  }
  .up-tools-list {
    list-style: none; margin: 0; padding: 6px; display: grid; gap: 6px;
    max-height: 260px; overflow-y: auto;
    background: #fbfcfd; border: 1px solid var(--line); border-radius: 8px;
  }
  .up-tools-list li {
    display: flex; flex-direction: column; gap: 3px;
    padding: 7px 9px; border-radius: 6px;
    background: var(--card); border: 1px solid #eef1f5;
  }
  .up-tools-row {
    display: flex; align-items: center; justify-content: space-between; gap: 8px;
  }
  .up-tools-name {
    font-family: var(--mono); font-size: 12px; font-weight: 600;
    color: var(--brand); word-break: break-all; line-height: 1.35;
  }
  .up-tools-src {
    flex: 0 0 auto; font-size: 11px; color: var(--muted);
    background: #f2f4f7; border-radius: 999px; padding: 1px 7px;
    font-family: var(--mono);
  }
  .up-tools-desc {
    font-size: 12px; color: var(--muted); line-height: 1.45;
    display: -webkit-box; -webkit-line-clamp: 2; -webkit-box-orient: vertical;
    overflow: hidden; word-break: break-word;
  }
  .up-tools-empty {
    padding: 14px 8px; text-align: center; font-size: 12px; color: var(--muted);
  }
  .up-list { display: grid; gap: 10px; margin-top: 10px; }
  .up-item {
    border: 1px solid var(--line); border-radius: 10px; padding: 12px 14px; background: #fbfcfd;
    display: flex; flex-wrap: wrap; gap: 10px 16px; align-items: center; justify-content: space-between;
  }
  .up-meta { flex: 1; min-width: 260px; }
  .up-head { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .up-head b { font-family: var(--mono); font-size: 13px; }
  .badge {
    display: inline-block; font-size: 11px; padding: 1px 7px; border-radius: 999px;
    border: 1px solid var(--line); color: var(--muted); background: #fff;
  }
  .badge[data-health="ready"] { color: var(--ok); border-color: #bbf7d0; background: #f0fdf4; }
  .badge[data-health="degraded"] { color: var(--warn); border-color: #fde68a; background: #fffbeb; }
  .badge[data-health="open"] { color: var(--bad); border-color: #fecaca; background: #fef2f2; }
  .up-err { margin: 4px 0 0; font-size: 12px; color: var(--bad); font-family: var(--mono); word-break: break-word; }
  .up-form {
    margin-top: 14px; padding: 16px 18px; border: 1px solid var(--line); border-radius: 10px;
    background: #fafbfc; display: grid; gap: 14px 16px; grid-template-columns: repeat(2, minmax(0, 1fr));
  }
  .up-form[hidden] { display: none; }
  .up-form .full { grid-column: 1 / -1; }
  .up-form label { margin: 0 0 6px; font-weight: 500; }
  .up-form input:not([type="checkbox"]), .up-form select, .up-form textarea { width: 100%; display: block; }
  .up-options {
    display: grid; gap: 10px 18px; grid-template-columns: repeat(2, minmax(0, 1fr)); align-items: center;
    padding: 10px 14px; border: 1px solid var(--line); border-radius: 8px; background: #fff;
  }
  .up-form label.up-check {
    display: flex; align-items: center; gap: 8px; margin: 0;
    font-size: 13px; line-height: 1.45; color: var(--text); font-weight: 500; cursor: pointer;
  }
  .up-check input[type="checkbox"] {
    flex: none; width: 15px; height: 15px; margin: 0; accent-color: var(--brand); cursor: pointer;
  }
  .up-check span { min-width: 0; }
  .up-check small { display: block; margin-top: 2px; font-size: 12px; font-weight: 400; color: var(--muted); }
  .up-media-bar { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; margin-left: auto; }
  .up-media-bar input { flex: 0 0 84px; width: 84px; text-align: right; }
  .up-hdr-row { display: flex; gap: 8px; align-items: center; margin-top: 6px; }
  .up-hdr-row input:first-child { flex: 0 0 240px; }
  .up-hdr-row input:nth-child(2) { flex: 1; }
  .settings-grid { display: grid; gap: 12px 14px; grid-template-columns: repeat(2, minmax(0, 1fr)); }
  .settings-grid .full { grid-column: 1 / -1; }
  .settings-grid label { margin: 0 0 6px; }
  .settings-grid input, .settings-grid select, .settings-grid textarea { width: 100%; }
  [data-block="address"],
  [data-block="tunnel"] {
    align-self: stretch;
    display: flex;
    flex-direction: column;
  }
  [data-block="address"] > .row:last-child { margin-top: auto; padding-top: 8px; }
  #oauth-link { align-self: flex-start; }
  #tunnel-tail { height: 96px; min-height: 96px; flex: 1 1 96px; margin-top: 10px; }
  @media (max-width: 900px) {
    main, .up-form, .up-options, .settings-grid { grid-template-columns: 1fr; }
    main { padding: 20px 16px 40px; }
    .up-media-bar { margin-left: 0; }
    .up-hdr-row { flex-wrap: wrap; }
    .up-hdr-row input:first-child { flex: 1 1 180px; }
  }
</style>
</head>
<body>
<main>
  <header>
    <h1>nexus-mcp</h1>
    <span class="tag" id="app-version">v${VERSION}</span>
    <span class="tag" id="hotswap-tag" hidden></span>
    <span class="tag">本地控制面板 · 停 MCP 服务不影响这块页面</span>
  </header>

  <p class="alert" id="alert" hidden></p>

  <section class="bench" data-block="status">
    <div class="lights">
      <div class="light" id="light-executor" data-state="unavailable">
        <span class="dot"></span><div><b>执行器</b><small>读取中…</small></div>
      </div>
      <div class="light" id="light-service" data-state="down">
        <span class="dot"></span><div><b>MCP 服务</b><small>读取中…</small></div>
      </div>
      <div class="light" id="light-tunnel" data-state="unconfigured">
        <span class="dot"></span><div><b>隧道</b><small>读取中…</small></div>
      </div>
    </div>
    <div class="row" data-block="controls">
      <button id="stop" class="danger">停止服务</button>
      <button id="restart">重启服务</button>
      <button id="start">启动服务</button>
      <button id="reload" class="ghost">重载配置</button>
    </div>
  </section>

  <section class="card" data-block="address">
    <h2>连接信息</h2>
    <label>云端要填的 MCP 地址</label>
    <div class="row">
      <input id="mcp-url" readonly value="读取中…" />
      <button id="copy-all">复制地址+令牌</button>
    </div>
    <label>令牌</label>
    <div class="row">
      <input id="mcp-token" type="password" readonly value="读取中…" />
      <button id="toggle-token" class="ghost">显示</button>
      <button id="copy-token" class="ghost">复制</button>
    </div>
    <p class="hint" id="mcp-hint">—</p>
    <label>OAuth 授权与配对锁</label>
    <a id="oauth-link" aria-disabled="true">OAuth 授权入口</a>
    <p class="hint" id="oauth-hint">—</p>
    <p class="hint" id="pairing-status">配对锁：读取中…</p>
    <div class="row">
      <button id="pairing-open" class="ghost">开放配对 5 分钟</button>
      <button id="pairing-lock" class="ghost">立即锁定</button>
      <button id="oauth-revoke-all" class="danger">吊销全部授权</button>
    </div>
  </section>

  <section class="card" data-block="tunnel">
    <h2>隧道 <small id="tunnel-host">单通道互斥</small></h2>
    <label>公网接入渠道（同一时刻仅启用一种）</label>
    <div class="row">
      <select id="tunnel-mode">
        <option value="none">关闭（仅本机）</option>
        <option value="quick">临时隧道（零账号，重启换域名）</option>
        <option value="tailscale">Tailscale Funnel（免买域名固定地址）</option>
        <option value="named">Cloudflare 命名隧道（自有固定域名）</option>
      </select>
      <button id="tunnel-apply">切换渠道</button>
    </div>
    <div class="row">
      <input id="tunnel-url" readonly value="未配置" />
      <button id="tunnel-probe" class="ghost">检测可达性</button>
    </div>
    <div class="row">
      <button id="tunnel-start">启动隧道</button>
      <button id="tunnel-stop" class="ghost danger">停止隧道</button>
    </div>
    <p class="hint" id="tunnel-ephemeral-note" hidden>临时域名在进程重启后会变更；长期使用建议切换为 Tailscale Funnel 或 Cloudflare 命名隧道。</p>
    <p class="hint" id="tunnel-ts-guide" hidden>
      <a id="tunnel-ts-link" href="https://tailscale.com/download" target="_blank" rel="noopener">前往 Tailscale 后台 / 下载</a>
    </p>
    <p class="hint" id="tunnel-hint">—</p>
    <p class="hint" id="tunnel-probe-result" hidden></p>
    <pre id="tunnel-tail" hidden></pre>
  </section>

  <section class="card wide" data-block="root">
    <h2>根目录 <small>沙箱根路径，改完立即生效并写回 config.json</small></h2>
    <div class="row">
      <input id="root-path" value="" />
      <button id="pick-root" class="ghost">选择…</button>
      <button id="save-root">保存</button>
    </div>
    <p class="hint" id="root-hint" hidden>改完立即生效，同时写回 config.json</p>
  </section>

  <section class="card wide" data-block="upstreams">
    <h2>上游 MCP <small id="upstreams-summary">读取中…</small></h2>
    <div class="row">
      <button id="up-add-btn">新增上游 MCP</button>
      <button id="upstreams-refresh-all" class="ghost">刷新全部上游目录</button>
      <div class="up-media-bar">
        <span class="hint" style="margin: 0;">图片内存链上限（MiB）：单张（1–40）</span>
        <input id="up-media-max-image" type="number" min="1" max="40" step="1" title="允许 1–40 MiB，默认 20" />
        <span class="hint" style="margin: 0;">总计（1–512，≥单张）</span>
        <input id="up-media-max-total" type="number" min="1" max="512" step="1" title="允许 1–512 MiB 且不小于单张上限，默认 128" />
        <button id="up-media-save" class="ghost">保存上限</button>
      </div>
    </div>
    <div id="upstreams-list" class="up-list"></div>
    <div id="upstream-form" class="up-form" hidden>
      <div>
        <label>上游 ID（字母/数字/_/-，1–32 位）</label>
        <input id="up-id" placeholder="如 mcphub" />
      </div>
      <div>
        <label>传输类型</label>
        <select id="up-transport">
          <option value="streamable-http">streamable-http（默认）</option>
          <option value="sse">sse（旧版 SSE）</option>
        </select>
      </div>
      <div class="full">
        <label>上游地址 URL（仅允许 https:// 或本机回环 http://）</label>
        <input id="up-url" placeholder="http://127.0.0.1:3000/mcp/dev" />
        <p class="hint" id="up-url-hint" hidden>编辑态下未改动此框时将保留原地址（含原查询串），避免脱敏展示覆盖原值。</p>
      </div>
      <div>
        <label>工具名前缀 prefix（留空默认用上游 ID）</label>
        <input id="up-prefix" placeholder="如 mcphub（勾下方「不加前缀」时可留空）" />
      </div>
      <div>
        <label>单次调用超时 timeoutMs（毫秒，留空沿用默认）</label>
        <input id="up-timeout" type="number" min="1" step="1" placeholder="留空沿用默认" />
      </div>
      <div class="full">
        <label>运行边界提示（可选）</label>
        <input id="up-hint" maxlength="200" placeholder="如：运行在本机 Windows，文件路径相对宿主机而非沙箱根" />
      </div>
      <div>
        <label>工具白名单 allow（一行一条 * 通配，留空不限制）</label>
        <textarea id="up-allow" rows="3" placeholder="如 fetch-*"></textarea>
      </div>
      <div>
        <label>工具黑名单 deny（一行一条 * 通配，优先于 allow）</label>
        <textarea id="up-deny" rows="3" placeholder="如 *-delete"></textarea>
      </div>
      <div class="full up-options">
        <label class="up-check">
          <input id="up-no-prefix" type="checkbox" />
          <span>不加前缀<small>保留上游原工具名，如 mcphub 已自带前缀时勾选</small></span>
        </label>
        <label class="up-check">
          <input id="up-enabled" type="checkbox" checked />
          <span>立即启用<small>取消勾选仅保存配置，暂不连接</small></span>
        </label>
      </div>
      <div class="full">
        <label>静态请求头 headers（密文只写不回显；编辑态留空保持原值）</label>
        <div id="up-headers-list"></div>
        <div class="row" style="margin-top: 8px;">
          <button id="up-add-header" type="button" class="ghost">添加请求头</button>
        </div>
      </div>
      <div class="full row">
        <button id="up-save" type="button">保存上游</button>
        <button id="up-cancel" type="button" class="ghost">取消</button>
      </div>
    </div>
  </section>

  <section class="card" data-block="settings">
    <h2>快捷设置 <small>保存即生效，同时写回 config.json</small></h2>
    <div class="settings-grid">
      <div>
        <label>shell（bash 与 job_* 用的 shell）</label>
        <select id="set-shell">
          <option value="auto">auto（自动检测）</option>
        </select>
      </div>
      <div>
        <label>日志等级 logLevel（免重启即时生效）</label>
        <select id="set-log-level">
          <option value="debug">debug（排障详情，含 tool.start / ipc.done）</option>
          <option value="info">info（默认，工具摘要与管控事件）</option>
          <option value="warn">warn（仅告警与错误）</option>
          <option value="error">error（仅严重错误）</option>
        </select>
      </div>
      <div>
        <label>单工具输出上限 maxOutputBytes（字节）</label>
        <input id="set-max-output" type="number" min="1" step="1" />
      </div>
      <div>
        <label>单条命令默认超时 defaultTimeoutMs（毫秒）</label>
        <input id="set-timeout" type="number" min="1" step="1" />
      </div>
      <div class="full">
        <label>入口门禁 ingressMode（免重启即时生效）</label>
        <select id="set-ingress-mode">
          <option value="google">google（默认，仅放行 Google 官方来源与本机直连）</option>
          <option value="any">any（兼容 ChatGPT 等其他云端连接器）</option>
        </select>
        <p class="hint" id="ingress-blocked">入口门禁：读取中…</p>
      </div>
      <div class="full">
        <label>隧道公网地址 tunnelUrl（留空清除）</label>
        <input id="set-tunnel-url" placeholder="https://nexus.example.com/" />
      </div>
      <div>
        <label>命令白名单（一行一条，留空关闭）</label>
        <textarea id="set-allow" rows="3" placeholder="git *&#10;npm run *&#10;cargo *"></textarea>
      </div>
      <div>
        <label>命令黑名单（一行一条，命中即拒）</label>
        <textarea id="set-deny" rows="3" placeholder="git push --force*"></textarea>
      </div>
      <div class="full">
        <label>白名单未命中时</label>
        <select id="set-on-unmatched">
          <option value="deny">deny（默认，拒绝）</option>
          <option value="allow">allow（放行）</option>
        </select>
      </div>
    </div>
    <div class="row" style="margin-top: 14px;">
      <button id="save-settings">保存快捷设置</button>
    </div>
    <p class="hint">命令闸门对下一次 bash / job_start 调用立即生效。panelPort、transport、token 不在这里改：
      直接改 config.json 后点「重载配置」。</p>
  </section>

  <section class="card" data-block="tools">
    <h2>可用工具 <small>${TOOL_SUMMARY.length} 个</small></h2>
    <ul class="tools">
      ${TOOL_ITEMS}
    </ul>
    <div id="upstream-tools-box" hidden style="margin-top: 12px; padding-top: 10px; border-top: 1px solid var(--line);">
      <div class="up-tools-head">
        <p class="hint" id="upstream-tools-title" style="margin: 0;">已聚合上游工具</p>
        <input id="upstream-tools-filter" type="search" placeholder="筛工具名 / 上游..." />
      </div>
      <ul class="up-tools-list" id="upstream-tools-list"></ul>
    </div>
  </section>

  <section class="card wide" data-block="logs">
    <h2>最近日志 <small>最近 100 行，令牌已抹掉</small></h2>
    <div class="row">
      <input id="log-filter" placeholder="筛关键字，比如 debug / warn / sid= / read" />
      <button id="log-new" class="ghost" hidden>有新日志</button>
    </div>
    <pre id="logs">读取中…</pre>
  </section>
</main>
<script>
  var logBox = document.getElementById("logs");
  var rootInput = document.getElementById("root-path");
  var alertBox = document.getElementById("alert");
  var newLogButton = document.getElementById("log-new");
  var tokenInput = document.getElementById("mcp-token");
  var lastLines = [];
  var lastLogText = "";
  var filterText = "";
  var lastTunnelOkAt = null;
  var alertTimer = null;
  var refreshing = false;
  var logging = false;
  var currentToken = "";

  function showAlert(message, kind) {
    alertBox.textContent = message;
    alertBox.dataset.kind = kind || "error";
    alertBox.hidden = false;
    if (alertTimer) clearTimeout(alertTimer);
    alertTimer = setTimeout(function () { alertBox.hidden = true; }, 8000);
  }

  function pad(n) { return n < 10 ? "0" + n : String(n); }

  function clockText(date) {
    return pad(date.getHours()) + ":" + pad(date.getMinutes()) + ":" + pad(date.getSeconds());
  }

  function setLight(id, status) {
    var box = document.getElementById(id);
    if (!box || !status) return;
    box.dataset.state = status.state;
    box.querySelector("small").textContent = status.detail
      ? status.label + " · " + status.detail
      : status.label;
  }

  function applyStatus(s) {
    setLight("light-executor", s.executor);
    setLight("light-service", s.service);
    setLight("light-tunnel", s.tunnel);

    var verTag = document.getElementById("app-version");
    if (verTag && s.version) {
      verTag.textContent = s.buildId ? "v" + s.version + " · " + s.buildId : "v" + s.version;
    }
    var hsTag = document.getElementById("hotswap-tag");
    if (hsTag) {
      if (s.lastHotswap && s.lastHotswap.status) {
        hsTag.textContent = "上次热切换: " + s.lastHotswap.status + " (" + (s.lastHotswap.mode || "-") + ")";
        hsTag.hidden = false;
      } else {
        hsTag.hidden = true;
      }
    }

    document.getElementById("mcp-hint").textContent =
      s.service.label + " · 本地 http://127.0.0.1:" + s.service.port + "/mcp · 会话 " +
      s.service.sessions + " 个 · 面板端口 " + s.panelPort;

    var tunnelModeSelect = document.getElementById("tunnel-mode");
    if (tunnelModeSelect && document.activeElement !== tunnelModeSelect && s.tunnel.mode) {
      tunnelModeSelect.value = s.tunnel.mode;
    }
    var ephemeralNote = document.getElementById("tunnel-ephemeral-note");
    if (ephemeralNote) ephemeralNote.hidden = !s.tunnel.ephemeral;
    var tsGuide = document.getElementById("tunnel-ts-guide");
    var tsLink = document.getElementById("tunnel-ts-link");
    if (tsGuide && tsLink) {
      var ts = s.tunnel.tailscale;
      if (s.tunnel.mode === "tailscale" && ts && ts.approvalUrl) {
        tsLink.href = ts.approvalUrl;
        tsLink.textContent = "去 Tailscale 后台点一下启用 Funnel（完成后再点「启动隧道」）";
        tsGuide.hidden = false;
      } else if (s.tunnel.mode === "tailscale" && ts && !ts.installed) {
        tsLink.href = "https://tailscale.com/download";
        tsLink.textContent = "未检测到 Tailscale：点击前往官网下载并登录，再点「启动隧道」";
        tsGuide.hidden = false;
      } else {
        tsGuide.hidden = true;
      }
    }

    var tunnelUrlInput = document.getElementById("tunnel-url");
    if (document.activeElement !== tunnelUrlInput) tunnelUrlInput.value = s.tunnel.url || "未配置";

    var tunnelHost = s.tunnel.mode === "quick" ? "临时隧道" : s.tunnel.mode === "tailscale" ? "Tailscale Funnel" : "cloudflared";
    if (s.tunnel.url) {
      try {
        tunnelHost = tunnelHost + " · " + new URL(s.tunnel.url).host;
      } catch (error) {
        tunnelHost = tunnelHost + " · " + s.tunnel.url;
      }
    }
    document.getElementById("tunnel-host").textContent = tunnelHost;

    if (s.tunnel.state === "up") lastTunnelOkAt = new Date();

    var tunnelParts = [s.tunnel.label];
    if (s.tunnel.detail) tunnelParts.push(s.tunnel.detail);
    var tunnelProc = s.tunnel.process || {};
    if (s.tunnel.mode === "quick" && s.tunnel.quick && s.tunnel.quick.pid) {
      tunnelParts.push("pid " + s.tunnel.quick.pid);
    } else if (tunnelProc.pid) {
      tunnelParts.push("pid " + tunnelProc.pid);
    }
    if (tunnelProc.exitCode !== undefined && tunnelProc.exitCode !== null) {
      tunnelParts.push("退出码 " + tunnelProc.exitCode);
    }
    if (s.tunnel.state !== "up" && lastTunnelOkAt) {
      tunnelParts.push("上次正常 " + clockText(lastTunnelOkAt));
    }
    document.getElementById("tunnel-hint").textContent = tunnelParts.join(" · ");

    var tailBox = document.getElementById("tunnel-tail");
    var tailLines =
      s.tunnel.mode === "quick" && s.tunnel.quick && s.tunnel.quick.tail
        ? s.tunnel.quick.tail
        : s.tunnel.process && s.tunnel.process.tail
          ? s.tunnel.process.tail
          : [];
    tailBox.hidden = tailLines.length === 0;
    tailBox.textContent = tailLines.join("\\n");

    if (document.activeElement !== rootInput) rootInput.value = s.root;

    var ingressBox = document.getElementById("ingress-blocked");
    if (ingressBox && s.security) {
      ingressBox.textContent =
        "入口门禁：" + s.security.ingressMode + " · 已拦截非允许公网请求 " + s.security.ingressBlockedCount + " 次";
    }
    var ingressSelect = document.getElementById("set-ingress-mode");
    if (ingressSelect && document.activeElement !== ingressSelect && s.security && s.security.ingressMode) {
      ingressSelect.value = s.security.ingressMode;
    }
    var pairingBox = document.getElementById("pairing-status");
    if (pairingBox && s.security) {
      var authCount = s.security.authorizedClients || 0;
      if (s.security.locked) {
        pairingBox.textContent = "配对锁：已锁定 · 已授权连接器 " + authCount + " 个（公网禁止新配对）";
      } else if (s.security.openUntil) {
        var leftSec = Math.max(0, Math.ceil((s.security.openUntil - Date.now()) / 1000));
        pairingBox.textContent =
          "配对锁：开放中（剩余 " + leftSec + " 秒）· 已授权连接器 " + authCount + " 个";
      } else {
        pairingBox.textContent = "配对锁：首次待配对（自动开放，首个连接器完成授权后自动上锁）";
      }
    }
  }

  function hasLogSelection() {
    var selection = window.getSelection();
    if (!selection || selection.toString().length === 0) return false;
    var node = selection.anchorNode;
    return !!node && logBox.contains(node);
  }

  function renderLogs(lines) {
    var shown = filterText
      ? lines.filter(function (line) { return line.toLowerCase().indexOf(filterText) >= 0; })
      : lines;
    if (shown.length === 0) {
      logBox.textContent = filterText ? "（没有匹配关键字的日志）" : "（还没有日志）";
      return;
    }
    var fragment = document.createDocumentFragment();
    shown.forEach(function (line) {
      var row = document.createElement("div");
      var match = /^(\\d{4}-\\d{2}-\\d{2}T\\d{2}:\\d{2}:\\d{2}\\.\\d+Z)\\s+([\\s\\S]*)$/.exec(line);
      var stamp = match ? match[1] : "";
      var text = match ? match[2] : line;
      if (stamp) {
        var time = new Date(stamp);
        var span = document.createElement("span");
        span.className = "ts";
        span.textContent = (isNaN(time.getTime()) ? stamp : clockText(time)) + "  ";
        row.appendChild(span);
      }
      var message = document.createElement("span");
      message.textContent = text;
      if (text.indexOf("[ERROR]") === 0) message.className = "lv-error";
      else if (text.indexOf("[WARN]") === 0) message.className = "lv-warn";
      else if (text.indexOf("[DEBUG]") === 0) message.className = "lv-debug";
      else if (text.indexOf("[INFO]") !== 0) {
        if (/error|failed|失败|出错|异常/i.test(text)) message.className = "lv-error";
        else if (/warn|警告|重试/i.test(text)) message.className = "lv-warn";
      }
      row.appendChild(message);
      fragment.appendChild(row);
    });
    // 上翻看旧日志时，重排不该把视口顶回顶部
    var keepScroll = logBox.scrollTop;
    logBox.textContent = "";
    logBox.appendChild(fragment);
    logBox.scrollTop = keepScroll;
  }

  async function refresh() {
    if (refreshing) return;
    refreshing = true;
    try {
      var res = await fetch("/api/status", { cache: "no-store" });
      if (res.ok) applyStatus(await res.json());
    } catch (error) {
      /* 面板自己还在，忽略这一轮 */
    } finally {
      refreshing = false;
    }
  }

  async function refreshLogs() {
    if (logging) return;
    logging = true;
    try {
      var res = await fetch("/api/logs", { cache: "no-store" });
      if (!res.ok) return;
      var body = await res.json();
      var lines = body.lines || [];
      var text = lines.join("\\n");
      var atBottom = logBox.scrollTop + logBox.clientHeight >= logBox.scrollHeight - 24;
      if (text === lastLogText) return;
      if (hasLogSelection()) return;
      lastLines = lines;
      lastLogText = text;
      renderLogs(lines);
      if (atBottom) {
        logBox.scrollTop = logBox.scrollHeight;
        newLogButton.hidden = true;
      } else {
        newLogButton.hidden = false;
      }
    } catch (error) {
      /* 同上 */
    } finally {
      logging = false;
    }
  }

  async function loadCredentials() {
    try {
      var res = await fetch("/api/credentials", { cache: "no-store" });
      if (!res.ok) return;
      var data = await res.json();
      currentToken = data.token || "";
      document.getElementById("mcp-url").value = data.publicUrl || data.url;
      tokenInput.value = currentToken || "（token 为空，仅限本机调试）";
      var link = document.getElementById("oauth-link");
      if (data.oauth && data.oauth.available) {
        link.setAttribute("href", data.oauth.url);
        link.removeAttribute("aria-disabled");
        document.getElementById("oauth-hint").textContent =
          "已启用 · 客户端跳转后要输入上面的令牌才能批准";
      } else {
        link.removeAttribute("href");
        link.setAttribute("aria-disabled", "true");
        document.getElementById("oauth-hint").textContent =
          "未启用（config.json 的 token 为空），云端直接用 Bearer 令牌";
      }
    } catch (error) {
      /* 读不到就保持读取中 */
    }
  }

  var SHELL_LABELS = {
    "auto": "auto（自动检测）",
    "git-bash": "git-bash",
    "pwsh": "pwsh（PowerShell 7）",
    "zsh": "zsh",
    "bash": "bash"
  };

  function fillSettings(s) {
    var shellSelect = document.getElementById("set-shell");
    if (Array.isArray(s.supportedShells) && s.supportedShells.length > 0) {
      shellSelect.innerHTML = "";
      s.supportedShells.forEach(function (item) {
        var opt = document.createElement("option");
        opt.value = item;
        opt.textContent = SHELL_LABELS[item] || item;
        shellSelect.appendChild(opt);
      });
    }
    shellSelect.value = s.shell;
    document.getElementById("set-max-output").value = String(s.maxOutputBytes);
    document.getElementById("set-timeout").value = String(s.defaultTimeoutMs);
    document.getElementById("set-log-level").value = s.logLevel || "info";
    document.getElementById("set-ingress-mode").value = s.ingressMode || "google";
    document.getElementById("set-tunnel-url").value = s.tunnelUrl || "";
    document.getElementById("set-allow").value = (s.commandPolicy.allow || []).join("\\n");
    document.getElementById("set-deny").value = (s.commandPolicy.deny || []).join("\\n");
    document.getElementById("set-on-unmatched").value = s.commandPolicy.onUnmatched;
  }

  async function loadSettings() {
    try {
      var res = await fetch("/api/settings", { cache: "no-store" });
      if (res.ok) fillSettings(await res.json());
    } catch (error) {
      /* 读不到先保持空值，下一轮再取 */
    }
  }

  async function post(pathname, body) {
    var res;
    try {
      res = await fetch(pathname, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body)
      });
    } catch (error) {
      showAlert("请求没发出去：" + error.message);
      return null;
    }
    var data = null;
    try { data = await res.json(); } catch (error) { data = null; }
    if (!res.ok) {
      showAlert((data && data.error) || ("请求失败：HTTP " + res.status));
      return null;
    }
    if (data && data.service) applyStatus(data);
    return data;
  }

  async function copyText(text, button, label) {
    try {
      await navigator.clipboard.writeText(text);
    } catch (error) {
      var helper = document.createElement("textarea");
      helper.value = text;
      document.body.appendChild(helper);
      helper.select();
      document.execCommand("copy");
      document.body.removeChild(helper);
    }
    button.textContent = "已复制";
    setTimeout(function () { button.textContent = label; }, 1200);
  }

  function armConfirm(button, label, run) {
    if (button.dataset.armed === "1") {
      button.dataset.armed = "";
      button.textContent = label;
      run();
      return;
    }
    button.dataset.armed = "1";
    button.textContent = "再点一次确认";
    setTimeout(function () {
      if (button.dataset.armed === "1") {
        button.dataset.armed = "";
        button.textContent = label;
      }
    }, 4000);
  }

  document.getElementById("copy-all").addEventListener("click", function () {
    var url = document.getElementById("mcp-url").value;
    var text = currentToken ? "地址：" + url + "\\n令牌：" + currentToken : "地址：" + url;
    copyText(text, this, "复制地址+令牌");
  });

  document.getElementById("copy-token").addEventListener("click", function () {
    copyText(currentToken, this, "复制");
  });

  document.getElementById("toggle-token").addEventListener("click", function () {
    var hidden = tokenInput.type === "password";
    tokenInput.type = hidden ? "text" : "password";
    this.textContent = hidden ? "隐藏" : "显示";
  });

  document.getElementById("save-root").addEventListener("click", async function () {
    var data = await post("/api/root", { root: rootInput.value });
    if (data) showAlert("根目录已保存，工具立即生效", "ok");
  });

  document.getElementById("pick-root").addEventListener("click", async function () {
    var button = this;
    button.disabled = true;
    button.textContent = "选择中…";
    var data = await post("/api/browse", { path: rootInput.value });
    button.disabled = false;
    button.textContent = "选择…";
    if (data && data.path) {
      rootInput.value = data.path;
      showAlert("路径已选好，点保存才生效", "ok");
    }
  });

  document.getElementById("save-settings").addEventListener("click", async function () {
    var button = this;
    button.disabled = true;
    var lines = function (id) {
      return document.getElementById(id).value.split("\\n")
        .map(function (line) { return line.trim(); })
        .filter(function (line) { return line !== ""; });
    };
    var data = await post("/api/settings", {
      shell: document.getElementById("set-shell").value,
      maxOutputBytes: Number(document.getElementById("set-max-output").value),
      defaultTimeoutMs: Number(document.getElementById("set-timeout").value),
      logLevel: document.getElementById("set-log-level").value,
      ingressMode: document.getElementById("set-ingress-mode").value,
      tunnelUrl: document.getElementById("set-tunnel-url").value.trim(),
      commandPolicy: {
        allow: lines("set-allow"),
        deny: lines("set-deny"),
        onUnmatched: document.getElementById("set-on-unmatched").value
      }
    });
    button.disabled = false;
    if (data) {
      fillSettings(data.settings);
      showAlert("快捷设置已保存，写回 config.json", "ok");
    }
  });

  document.getElementById("stop").addEventListener("click", function () {
    armConfirm(this, "停止服务", function () { post("/api/service", { action: "stop" }).then(function () { loadUpstreams(); }); });
  });

  document.getElementById("restart").addEventListener("click", function () {
    armConfirm(this, "重启服务", function () { post("/api/service", { action: "restart" }).then(function () { loadUpstreams(); }); });
  });

  document.getElementById("start").addEventListener("click", function () {
    post("/api/service", { action: "start" }).then(function () { loadUpstreams(); });
  });

  document.getElementById("reload").addEventListener("click", function () {
    post("/api/service", { action: "reload" }).then(function () { loadUpstreams(); });
  });

  document.getElementById("pairing-open").addEventListener("click", async function () {
    var data = await post("/api/pairing/open", {});
    if (data) showAlert("已开放配对窗口 5 分钟，完成后将自动重新上锁", "ok");
  });

  document.getElementById("pairing-lock").addEventListener("click", async function () {
    var data = await post("/api/pairing/lock", {});
    if (data) showAlert("配对锁已锁定", "ok");
  });

  document.getElementById("oauth-revoke-all").addEventListener("click", function () {
    armConfirm(this, "吊销全部授权", async function () {
      var data = await post("/api/oauth/revoke-all", {});
      if (data) showAlert("已吊销全部 OAuth 授权并清理全部会话，连接器需重新配对", "ok");
    });
  });

  document.getElementById("tunnel-apply").addEventListener("click", async function () {
    var button = this;
    var mode = document.getElementById("tunnel-mode").value;
    button.disabled = true;
    button.textContent = "切换中…";
    var data = await post("/api/tunnel", { action: "mode", mode: mode });
    button.disabled = false;
    button.textContent = "切换渠道";
    if (data) {
      loadCredentials();
      showAlert("隧道渠道已切换为 " + mode, "ok");
    }
  });

  document.getElementById("tunnel-start").addEventListener("click", async function () {
    var data = await post("/api/tunnel", { action: "start" });
    if (data) loadCredentials();
  });

  document.getElementById("tunnel-stop").addEventListener("click", function () {
    armConfirm(this, "停止隧道", async function () {
      var data = await post("/api/tunnel", { action: "stop" });
      if (data) loadCredentials();
    });
  });

  document.getElementById("tunnel-probe").addEventListener("click", async function () {
    var button = this;
    button.disabled = true;
    button.textContent = "检测中…";
    var data = await post("/api/tunnel", { action: "probe" });
    button.disabled = false;
    button.textContent = "检测可达性";
    if (!data || !data.probe) return;
    var probe = data.probe;
    var box = document.getElementById("tunnel-probe-result");
    box.hidden = false;
    if (probe.ok) {
      box.dataset.kind = "ok";
      box.textContent = "公网可达：HTTP " + probe.status + "，" + probe.ms + " 毫秒往返";
    } else {
      box.dataset.kind = "error";
      box.textContent = "公网不通：" + (probe.error || "未知原因") + "（" + probe.ms + " 毫秒）";
    }
  });

  document.getElementById("log-filter").addEventListener("input", function () {
    filterText = this.value.trim().toLowerCase();
    renderLogs(lastLines);
  });

  newLogButton.addEventListener("click", function () {
    logBox.scrollTop = logBox.scrollHeight;
    newLogButton.hidden = true;
  });

  document.addEventListener("visibilitychange", function () {
    if (!document.hidden) {
      refresh();
      refreshLogs();
    }
  });

  var upstreamState = { upstreams: [], upstreamMedia: { maxImageMb: 20, maxTotalMb: 128 }, tools: [], running: false };
  var upstreamEditMode = "create";
  var upstreamDeletedHeaders = {};
  var upstreamOriginalUrl = "";

  var HEALTH_LABELS = {
    ready: "就绪",
    degraded: "降级",
    open: "熔断",
    disconnected: "未连接"
  };

  var cachedUpstreamTools = [];

  function paintUpstreamToolsList() {
    var box = document.getElementById("upstream-tools-box");
    var list = document.getElementById("upstream-tools-list");
    var title = document.getElementById("upstream-tools-title");
    var filterInput = document.getElementById("upstream-tools-filter");
    if (!box || !list || !title) return;
    if (!Array.isArray(cachedUpstreamTools) || cachedUpstreamTools.length === 0) {
      box.hidden = true;
      list.textContent = "";
      return;
    }
    box.hidden = false;
    var kw = filterInput ? filterInput.value.trim().toLowerCase() : "";
    var matched = kw
      ? cachedUpstreamTools.filter(function (tool) {
          var hay = ((tool.name || "") + " " + (tool.upstreamId || "") + " " + (tool.description || "") + " " + (tool.originalName || "")).toLowerCase();
          return hay.indexOf(kw) !== -1;
        })
      : cachedUpstreamTools;

    title.textContent = kw
      ? "已聚合上游工具（匹配 " + matched.length + " / " + cachedUpstreamTools.length + " 个）"
      : "已聚合上游工具（" + cachedUpstreamTools.length + " 个）";

    if (matched.length === 0) {
      var empty = document.createElement("li");
      empty.className = "up-tools-empty";
      empty.textContent = "没有匹配的上游工具";
      list.textContent = "";
      list.appendChild(empty);
      return;
    }

    var frag = document.createDocumentFragment();
    matched.forEach(function (tool) {
      var li = document.createElement("li");
      var row = document.createElement("div");
      row.className = "up-tools-row";
      var nameEl = document.createElement("span");
      nameEl.className = "up-tools-name";
      nameEl.textContent = tool.name;
      var srcEl = document.createElement("span");
      srcEl.className = "up-tools-src";
      srcEl.textContent = tool.upstreamId;
      row.appendChild(nameEl);
      row.appendChild(srcEl);
      li.appendChild(row);

      var descText = tool.description || tool.originalName || "";
      if (descText) {
        var descEl = document.createElement("div");
        descEl.className = "up-tools-desc";
        descEl.textContent = descText;
        descEl.title = descText;
        li.appendChild(descEl);
      }
      frag.appendChild(li);
    });
    list.textContent = "";
    list.appendChild(frag);
  }

  function renderUpstreamTools(tools) {
    cachedUpstreamTools = Array.isArray(tools) ? tools : [];
    paintUpstreamToolsList();
  }

  var upToolsFilterEl = document.getElementById("upstream-tools-filter");
  if (upToolsFilterEl) {
    upToolsFilterEl.addEventListener("input", paintUpstreamToolsList);
  }

  function addHeaderRow(name, isExisting) {
    var container = document.getElementById("up-headers-list");
    var row = document.createElement("div");
    row.className = "up-hdr-row";
    row.dataset.existing = isExisting ? "1" : "0";
    var nameInput = document.createElement("input");
    nameInput.placeholder = "Header 名，如 Authorization";
    nameInput.value = name || "";
    if (isExisting) nameInput.readOnly = true;
    var valInput = document.createElement("input");
    valInput.type = "password";
    valInput.placeholder = isExisting ? "已设置（留空保持不变）" : "如 Bearer <mcphub-key>";
    var rmBtn = document.createElement("button");
    rmBtn.type = "button";
    rmBtn.className = "ghost";
    rmBtn.textContent = "删除";
    rmBtn.addEventListener("click", function () {
      if (isExisting && nameInput.value) {
        upstreamDeletedHeaders[nameInput.value] = true;
      }
      row.remove();
    });
    row.appendChild(nameInput);
    row.appendChild(valInput);
    row.appendChild(rmBtn);
    container.appendChild(row);
  }

  function openUpstreamForm(item) {
    var form = document.getElementById("upstream-form");
    var idInput = document.getElementById("up-id");
    var urlInput = document.getElementById("up-url");
    var urlHint = document.getElementById("up-url-hint");
    var hdrList = document.getElementById("up-headers-list");
    hdrList.textContent = "";
    upstreamDeletedHeaders = {};
    if (item) {
      upstreamEditMode = "update";
      upstreamOriginalUrl = item.url || "";
      idInput.value = item.id;
      idInput.readOnly = true;
      urlInput.value = item.url || "";
      urlInput.dataset.dirty = "0";
      urlHint.hidden = false;
      document.getElementById("up-transport").value = item.transport || "streamable-http";
      document.getElementById("up-enabled").checked = Boolean(item.enabled);
      var isNoPrefix = item.prefix === "";
      document.getElementById("up-no-prefix").checked = isNoPrefix;
      document.getElementById("up-prefix").value = isNoPrefix ? "" : (item.prefix || "");
      document.getElementById("up-prefix").disabled = isNoPrefix;
      document.getElementById("up-timeout").value = item.timeoutMs ? String(item.timeoutMs) : "";
      document.getElementById("up-hint").value = item.descriptionHint || "";
      document.getElementById("up-allow").value = (item.allow || []).join("\\n");
      document.getElementById("up-deny").value = (item.deny || []).join("\\n");
      (item.headers || []).forEach(function (h) { addHeaderRow(h.name, true); });
    } else {
      upstreamEditMode = "create";
      upstreamOriginalUrl = "";
      idInput.value = "";
      idInput.readOnly = false;
      urlInput.value = "";
      urlInput.dataset.dirty = "1";
      urlHint.hidden = true;
      document.getElementById("up-transport").value = "streamable-http";
      document.getElementById("up-enabled").checked = true;
      document.getElementById("up-no-prefix").checked = false;
      document.getElementById("up-prefix").value = "";
      document.getElementById("up-prefix").disabled = false;
      document.getElementById("up-timeout").value = "";
      document.getElementById("up-hint").value = "";
      document.getElementById("up-allow").value = "";
      document.getElementById("up-deny").value = "";
    }
    form.hidden = false;
  }

  function renderUpstreams(data) {
    upstreamState = data;
    var items = Array.isArray(data.upstreams) ? data.upstreams : [];
    var media = data.upstreamMedia || { maxImageMb: 20, maxTotalMb: 128 };
    var maxImgInput = document.getElementById("up-media-max-image");
    var maxTotInput = document.getElementById("up-media-max-total");
    if (maxImgInput && document.activeElement !== maxImgInput) maxImgInput.value = String(media.maxImageMb);
    if (maxTotInput && document.activeElement !== maxTotInput) maxTotInput.value = String(media.maxTotalMb);

    var totalTools = (data.tools || []).length;
    document.getElementById("upstreams-summary").textContent =
      items.length + " 个上游 · 已聚合 " + totalTools + " 个工具" + (data.running ? "" : " · 服务已停止");

    renderUpstreamTools(data.tools || []);

    var listBox = document.getElementById("upstreams-list");
    if (items.length === 0) {
      listBox.textContent = "尚未配置上游 MCP。可点击「新增上游 MCP」接入外部 HTTP MCP 服务。";
      return;
    }
    var frag = document.createDocumentFragment();
    items.forEach(function (item) {
      var card = document.createElement("div");
      card.className = "up-item";

      var meta = document.createElement("div");
      meta.className = "up-meta";

      var head = document.createElement("div");
      head.className = "up-head";
      var nameEl = document.createElement("b");
      nameEl.textContent = item.id;
      var healthEl = document.createElement("span");
      healthEl.className = "badge";
      healthEl.dataset.health = item.health || "disconnected";
      healthEl.textContent = item.enabled ? (HEALTH_LABELS[item.health] || item.health) : "已禁用";
      var countEl = document.createElement("span");
      countEl.className = "tag";
      countEl.textContent = item.transport + " · 工具 " + String(item.toolCount || 0) + " 个";
      head.appendChild(nameEl);
      head.appendChild(healthEl);
      head.appendChild(countEl);
      meta.appendChild(head);

      var sub = document.createElement("p");
      sub.className = "hint";
      var hdrNames = (item.headers || []).map(function (h) { return h.name; }).join(", ");
      var synced = item.lastSyncedAt ? " · 同步于 " + clockText(new Date(item.lastSyncedAt)) : "";
      sub.textContent = item.url + (hdrNames ? " · Headers: " + hdrNames + "（已掩码）" : "") + synced;
      meta.appendChild(sub);

      if (item.descriptionHint) {
        var hintEl = document.createElement("p");
        hintEl.className = "hint";
        hintEl.textContent = "运行边界提示：" + item.descriptionHint;
        meta.appendChild(hintEl);
      }

      if (item.lastError) {
        var errEl = document.createElement("p");
        errEl.className = "up-err";
        errEl.textContent = "最近错误：" + item.lastError;
        meta.appendChild(errEl);
      }

      var actions = document.createElement("div");
      actions.className = "row";

      var editBtn = document.createElement("button");
      editBtn.type = "button";
      editBtn.className = "ghost";
      editBtn.textContent = "编辑";
      editBtn.addEventListener("click", function () { openUpstreamForm(item); });

      var toggleBtn = document.createElement("button");
      toggleBtn.type = "button";
      toggleBtn.className = "ghost";
      toggleBtn.textContent = item.enabled ? "停用" : "启用";
      toggleBtn.addEventListener("click", async function () {
        var res = await post("/api/upstreams/toggle", { id: item.id, enabled: !item.enabled });
        if (res && res.upstreams) {
          renderUpstreams(res);
          showAlert("上游 " + item.id + " 已" + (!item.enabled ? "启用" : "停用"), "ok");
        }
      });

      var refreshBtn = document.createElement("button");
      refreshBtn.type = "button";
      refreshBtn.className = "ghost";
      refreshBtn.textContent = "刷新";
      refreshBtn.addEventListener("click", async function () {
        refreshBtn.disabled = true;
        var res = await post("/api/upstreams/refresh", { id: item.id });
        refreshBtn.disabled = false;
        if (res && res.upstreams) {
          renderUpstreams(res);
          showAlert("已刷新上游 " + item.id + " 工具目录", "ok");
        }
      });

      var delBtn = document.createElement("button");
      delBtn.type = "button";
      delBtn.className = "danger";
      delBtn.textContent = "删除";
      delBtn.addEventListener("click", function () {
        armConfirm(delBtn, "删除", async function () {
          var res = await post("/api/upstreams/delete", { id: item.id });
          if (res && res.upstreams) {
            renderUpstreams(res);
            showAlert("已删除上游 " + item.id, "ok");
          }
        });
      });

      actions.appendChild(editBtn);
      actions.appendChild(toggleBtn);
      actions.appendChild(refreshBtn);
      actions.appendChild(delBtn);

      card.appendChild(meta);
      card.appendChild(actions);
      frag.appendChild(card);
    });
    listBox.textContent = "";
    listBox.appendChild(frag);
  }

  async function loadUpstreams() {
    try {
      var res = await fetch("/api/upstreams", { cache: "no-store" });
      if (res.ok) renderUpstreams(await res.json());
    } catch (error) {
      /* 忽略瞬时失败 */
    }
  }

  document.getElementById("up-add-btn").addEventListener("click", function () {
    openUpstreamForm(null);
  });

  document.getElementById("up-cancel").addEventListener("click", function () {
    document.getElementById("upstream-form").hidden = true;
  });

  document.getElementById("up-url").addEventListener("input", function () {
    this.dataset.dirty = "1";
  });

  document.getElementById("up-no-prefix").addEventListener("change", function () {
    var prefixInput = document.getElementById("up-prefix");
    prefixInput.disabled = this.checked;
    if (this.checked) prefixInput.value = "";
  });

  document.getElementById("up-add-header").addEventListener("click", function () {
    addHeaderRow("", false);
  });

  document.getElementById("up-save").addEventListener("click", async function () {
    var button = this;
    var id = document.getElementById("up-id").value.trim();
    var urlInput = document.getElementById("up-url");
    var payload = {
      id: id,
      transport: document.getElementById("up-transport").value,
      enabled: document.getElementById("up-enabled").checked
    };
    if (upstreamEditMode === "create" || (urlInput.dataset.dirty === "1" && urlInput.value.trim() !== upstreamOriginalUrl)) {
      payload.url = urlInput.value.trim();
    }
    var noPrefix = document.getElementById("up-no-prefix").checked;
    var prefixVal = document.getElementById("up-prefix").value.trim();
    if (noPrefix) payload.prefix = "";
    else if (prefixVal) payload.prefix = prefixVal;
    else if (upstreamEditMode === "update") payload.prefix = null;

    var timeoutRaw = document.getElementById("up-timeout").value.trim();
    if (timeoutRaw) payload.timeoutMs = Number(timeoutRaw);
    else if (upstreamEditMode === "update") payload.timeoutMs = null;

    var hintVal = document.getElementById("up-hint").value.trim();
    if (hintVal) payload.descriptionHint = hintVal;
    else if (upstreamEditMode === "update") payload.descriptionHint = null;

    var splitLines = function (elId) {
      return document.getElementById(elId).value.split("\\n")
        .map(function (s) { return s.trim(); })
        .filter(function (s) { return s !== ""; });
    };
    var allowArr = splitLines("up-allow");
    var denyArr = splitLines("up-deny");
    payload.allow = allowArr.length > 0 ? allowArr : (upstreamEditMode === "update" ? null : undefined);
    payload.deny = denyArr.length > 0 ? denyArr : (upstreamEditMode === "update" ? null : undefined);

    var hdrPatch = {};
    var hasHdrPatch = false;
    Object.keys(upstreamDeletedHeaders).forEach(function (k) {
      hdrPatch[k] = null;
      hasHdrPatch = true;
    });
    var rows = document.getElementById("up-headers-list").querySelectorAll(".up-hdr-row");
    for (var ri = 0; ri < rows.length; ri += 1) {
      var row = rows[ri];
      var inputs = row.querySelectorAll("input");
      var k = inputs[0].value.trim();
      var v = inputs[1].value;
      if (!k) continue;
      if (row.dataset.existing === "1" && v === "") continue;
      if (row.dataset.existing === "0" && v === "") {
        showAlert("新增请求头的值不能为空", "error");
        return;
      }
      Object.keys(hdrPatch).forEach(function (existingKey) {
        if (hdrPatch[existingKey] === null && existingKey.toLowerCase() === k.toLowerCase()) {
          delete hdrPatch[existingKey];
        }
      });
      hdrPatch[k] = v;
      hasHdrPatch = true;
    }
    if (hasHdrPatch) payload.headers = hdrPatch;

    button.disabled = true;
    var endpoint = upstreamEditMode === "create" ? "/api/upstreams/create" : "/api/upstreams/update";
    var res = await post(endpoint, payload);
    button.disabled = false;
    if (res && res.upstreams) {
      document.getElementById("upstream-form").hidden = true;
      renderUpstreams(res);
      showAlert("上游 MCP " + id + " 已保存并生效", "ok");
    }
  });

  document.getElementById("upstreams-refresh-all").addEventListener("click", async function () {
    var button = this;
    button.disabled = true;
    var res = await post("/api/upstreams/refresh", {});
    button.disabled = false;
    if (res && res.upstreams) {
      renderUpstreams(res);
      showAlert("已刷新全部启用上游工具目录", "ok");
    }
  });

  document.getElementById("up-media-save").addEventListener("click", async function () {
    var button = this;
    button.disabled = true;
    var res = await post("/api/upstreams/media-limits", {
      maxImageMb: Number(document.getElementById("up-media-max-image").value),
      maxTotalMb: Number(document.getElementById("up-media-max-total").value)
    });
    button.disabled = false;
    if (res && res.upstreams) {
      renderUpstreams(res);
      showAlert("上游图片内存链上限已保存并立即生效", "ok");
    }
  });

  loadCredentials();
  loadSettings();
  loadUpstreams();
  refresh();
  refreshLogs();
  setInterval(function () {
    if (document.hidden) return;
    refresh();
    loadUpstreams();
    refreshLogs();
  }, 5000);
</script>
</body>
</html>
`;
