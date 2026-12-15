export const PANEL_STYLES = `<style>
  :root {
    color-scheme: light;
    --bg: #f4f6f9;
    --sidebar: #ffffff;
    --card: #ffffff;
    --surface: #f8fafc;
    --surface-hover: #f1f5f9;
    --input-bg: #ffffff;
    --input-readonly: #f8fafc;
    --line: #e4e7ec;
    --line-strong: #d0d5dd;
    --text: #101828;
    --text-secondary: #344054;
    --muted: #667085;
    --brand: #2563eb;
    --brand-soft: rgba(37, 99, 235, 0.1);
    --brand-border: rgba(37, 99, 235, 0.25);
    --ok: #16a34a;
    --ok-soft: #f0fdf4;
    --ok-border: #bbf7d0;
    --warn: #d97706;
    --warn-soft: #fffbeb;
    --warn-border: #fde68a;
    --bad: #dc2626;
    --bad-soft: #fef2f2;
    --bad-border: #fecaca;
    --shadow: 0 1px 3px rgba(16, 24, 40, 0.05), 0 1px 2px rgba(16, 24, 40, 0.03);
    --shadow-lg: 0 18px 40px rgba(16, 24, 40, 0.16);
    --mono: ui-monospace, "Cascadia Mono", Consolas, monospace;
  }
  @media (prefers-color-scheme:dark) {
    :root {
      --bg: #0c111d;
      --sidebar: #111827;
      --card: #161f30;
      --surface: #1b2538;
      --surface-hover: #222f46;
      --input-bg: #0f172a;
      --input-readonly: #131c2e;
      --line: #25324a;
      --line-strong: #334566;
      --text: #f2f4f7;
      --text-secondary: #d0d5dd;
      --muted: #98a2b3;
      --brand: #3b82f6;
      --brand-soft: rgba(59, 130, 246, 0.16);
      --brand-border: rgba(59, 130, 246, 0.36);
      --ok: #22c55e;
      --ok-soft: rgba(34, 197, 94, 0.12);
      --ok-border: rgba(34, 197, 94, 0.32);
      --warn: #f59e0b;
      --warn-soft: rgba(245, 158, 11, 0.12);
      --warn-border: rgba(245, 158, 11, 0.32);
      --bad: #ef4444;
      --bad-soft: rgba(239, 68, 68, 0.14);
      --bad-border: rgba(239, 68, 68, 0.35);
      --shadow: 0 1px 3px rgba(0, 0, 0, 0.35);
      --shadow-lg: 0 20px 50px rgba(0, 0, 0, 0.55);
    }
  }
  * { box-sizing: border-box; }
  body {
    margin: 0;
    min-height: 100vh;
    background: var(--bg);
    color: var(--text);
    font: 14px/1.6 system-ui, -apple-system, "Segoe UI", "Microsoft YaHei", sans-serif;
    -webkit-font-smoothing: antialiased;
  }
  .app-shell {
    display: flex;
    min-height: 100vh;
    max-width: 1440px;
    margin: 0 auto;
  }
  .sidebar {
    width: 236px;
    flex: none;
    background: var(--sidebar);
    border-right: 1px solid var(--line);
    padding: 20px 14px;
    display: flex;
    flex-direction: column;
    gap: 18px;
    position: sticky;
    top: 0;
    height: 100vh;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 4px 8px;
  }
  .brand img { width: 28px; height: 28px; border-radius: 7px; flex: none; }
  .brand-meta { min-width: 0; }
  h1 { margin: 0; font-size: 16px; font-weight: 700; letter-spacing: .2px; line-height: 1.25; }
  .brand-sub { display: flex; flex-wrap: wrap; gap: 6px; margin-top: 2px; }
  .tag { font-size: 11px; color: var(--muted); }
  .nav-list {
    display: flex;
    flex-direction: column;
    gap: 4px;
    flex: 1;
  }
  .nav-item {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    width: 100%;
    padding: 9px 12px;
    border: 1px solid transparent;
    border-radius: 10px;
    background: transparent;
    color: var(--text-secondary);
    font: inherit;
    font-size: 13.5px;
    font-weight: 500;
    cursor: pointer;
    text-align: left;
    transition: background .14s ease, color .14s ease, border-color .14s ease;
  }
  .nav-item:hover { background: var(--surface-hover); filter: none; }
  .nav-item.active {
    background: var(--brand-soft);
    color: var(--brand);
    border-color: var(--brand-border);
    font-weight: 600;
  }
  .nav-left { display: flex; align-items: center; gap: 9px; min-width: 0; }
  .nav-ico { width: 16px; text-align: center; font-size: 14px; opacity: .9; }
  .nav-pill {
    font-size: 11px;
    font-family: var(--mono);
    padding: 1px 7px;
    border-radius: 999px;
    background: var(--surface);
    color: var(--muted);
    border: 1px solid var(--line);
  }
  .nav-item.active .nav-pill {
    background: var(--brand);
    color: #fff;
    border-color: transparent;
  }
  .sidebar-foot {
    padding: 10px 8px 0;
    border-top: 1px solid var(--line);
    font-size: 11.5px;
    color: var(--muted);
    line-height: 1.5;
  }
  .workspace {
    flex: 1;
    min-width: 0;
    padding: 20px 26px 56px;
    display: flex;
    flex-direction: column;
    gap: 16px;
  }
  .bench {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 14px 22px;
    background: var(--card);
    border: 1px solid var(--line);
    border-radius: 12px;
    padding: 13px 18px;
    box-shadow: var(--shadow);
  }
  .lights { display: flex; flex-wrap: wrap; gap: 8px 24px; flex: 1; min-width: 0; }
  .light { display: flex; align-items: center; gap: 10px; min-width: 145px; }
  .light b { display: block; font-weight: 600; font-size: 13px; }
  .light small { display: block; color: var(--muted); font-size: 12px; }
  .dot { width: 9px; height: 9px; border-radius: 50%; background: #98a2b3; flex: none; }
  .dot.online,
  .light[data-state="up"] .dot,
  .light[data-state="running"] .dot { background: var(--ok); box-shadow: 0 0 0 4px rgba(22, 163, 74, .16); }
  .light[data-state="down"] .dot,
  .light[data-state="stopped"] .dot { background: var(--bad); box-shadow: 0 0 0 4px rgba(220, 38, 38, .15); }
  .light[data-state="connecting"] .dot,
  .light[data-state="unavailable"] .dot,
  .light[data-state="unconfigured"] .dot { background: var(--warn); box-shadow: 0 0 0 4px rgba(217, 119, 6, .14); }
  .alert { margin: 0; padding: 10px 14px; border-radius: 10px; font-size: 13px; }
  .alert[data-kind="error"] { background: var(--bad-soft); border: 1px solid var(--bad-border); color: var(--bad); }
  .alert[data-kind="ok"] { background: var(--ok-soft); border: 1px solid var(--ok-border); color: var(--ok); }
  .view-panel[hidden] { display: none; }
  .view-stack { display: flex; flex-direction: column; gap: 16px; }
  .view-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 14px;
    flex-wrap: wrap;
  }
  .view-title { margin: 0; font-size: 19px; font-weight: 700; letter-spacing: -.1px; }
  .view-sub { margin: 3px 0 0; font-size: 13px; color: var(--muted); }
  .grid-2 {
    display: grid;
    gap: 16px;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    align-items: start;
  }
  .wide { grid-column: 1 / -1; }
  .card {
    background: var(--card);
    border: 1px solid var(--line);
    border-radius: 12px;
    padding: 18px 20px;
    box-shadow: var(--shadow);
  }
  h2 {
    margin: 0 0 14px;
    font-size: 12px;
    font-weight: 650;
    color: var(--muted);
    letter-spacing: .55px;
    text-transform: uppercase;
  }
  h2 small { font-weight: 400; text-transform: none; letter-spacing: 0; margin-left: 6px; }
  .row { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; }
  .row + .row { margin-top: 8px; }
  label { display: block; margin: 12px 0 6px; font-size: 12px; color: var(--muted); }
  label:first-of-type { margin-top: 0; }
  input, select, textarea {
    flex: 1;
    min-width: 0;
    background: var(--input-bg);
    color: var(--text);
    border: 1px solid var(--line-strong);
    border-radius: 8px;
    padding: 8px 11px;
    font: inherit;
    font-family: var(--mono);
    font-size: 13px;
  }
  textarea { resize: vertical; }
  select { flex: none; }
  input:focus, select:focus, textarea:focus {
    outline: none;
    border-color: var(--brand);
    box-shadow: 0 0 0 3px var(--brand-soft);
  }
  input[readonly] { background: var(--input-readonly); }
  button {
    background: var(--brand);
    color: #fff;
    border: 1px solid transparent;
    border-radius: 8px;
    padding: 8px 14px;
    font: inherit;
    font-size: 13px;
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }
  button:hover { filter: brightness(1.06); }
  button:disabled { opacity: .55; cursor: default; }
  button.ghost { background: var(--card); color: var(--text-secondary); border-color: var(--line-strong); }
  button.ghost:hover { background: var(--surface-hover); filter: none; }
  button.danger { background: var(--bad); color: #fff; border-color: transparent; }
  button.ghost.danger { background: var(--bad-soft); color: var(--bad); border-color: var(--bad-border); }
  button.sm { padding: 5px 10px; font-size: 12px; border-radius: 7px; }
  button[data-armed="1"] { background: #b91c1c; color: #fff; border-color: #b91c1c; }
  a { color: var(--brand); }
  a[aria-disabled="true"] { color: var(--muted); pointer-events: none; text-decoration: none; }
  .hint { margin: 8px 0 0; color: var(--muted); font-size: 12px; }
  .badge {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-size: 11px;
    font-weight: 500;
    padding: 2px 8px;
    border-radius: 999px;
    border: 1px solid var(--line);
    color: var(--muted);
    background: var(--surface);
  }
  .badge[data-health="ready"], .badge.ok { color: var(--ok); border-color: var(--ok-border); background: var(--ok-soft); }
  .badge[data-health="degraded"], .badge.warn { color: var(--warn); border-color: var(--warn-border); background: var(--warn-soft); }
  .badge[data-health="open"], .badge.bad { color: var(--bad); border-color: var(--bad-border); background: var(--bad-soft); }
  .badge.brand { color: var(--brand); border-color: var(--brand-border); background: var(--brand-soft); }

  /* Targets view */
  .policy-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    flex-wrap: wrap;
    background: var(--card);
    border: 1px solid var(--line);
    border-radius: 12px;
    padding: 12px 16px;
    box-shadow: var(--shadow);
  }
  .switch-label {
    display: flex;
    align-items: center;
    gap: 10px;
    margin: 0;
    font-size: 13.5px;
    color: var(--text);
    cursor: pointer;
    user-select: none;
  }
  .switch-label input[type="checkbox"] {
    flex: none;
    width: 16px;
    height: 16px;
    margin: 0;
    accent-color: var(--brand);
    cursor: pointer;
  }
  .switch-sub { font-size: 12px; color: var(--muted); }
  .targets-grid {
    display: grid;
    gap: 14px;
    grid-template-columns: repeat(auto-fill, minmax(310px, 1fr));
  }
  .target-card {
    background: var(--card);
    border: 1px solid var(--line);
    border-radius: 12px;
    padding: 16px 18px;
    box-shadow: var(--shadow);
    display: flex;
    flex-direction: column;
    gap: 10px;
    transition: border-color .15s ease, box-shadow .15s ease;
  }
  .target-card:hover { border-color: var(--brand-border); }
  .target-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .target-id-wrap { display: flex; align-items: center; gap: 7px; min-width: 0; }
  .target-id {
    font-family: var(--mono);
    font-size: 14px;
    font-weight: 700;
    color: var(--brand);
    background: var(--brand-soft);
    border: 1px solid var(--brand-border);
    padding: 2px 9px;
    border-radius: 7px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .target-label { font-size: 14px; font-weight: 600; color: var(--text); }
  .target-path {
    font-family: var(--mono);
    font-size: 12px;
    color: var(--muted);
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 8px;
    padding: 7px 10px;
    word-break: break-all;
  }
  .target-foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    margin-top: auto;
    padding-top: 4px;
  }
  .empty-state {
    grid-column: 1 / -1;
    text-align: center;
    padding: 34px 20px;
    background: var(--card);
    border: 1px dashed var(--line-strong);
    border-radius: 12px;
    color: var(--muted);
  }
  .empty-state b { display: block; color: var(--text); font-size: 14px; margin-bottom: 4px; }

  /* Nodes view */
  .node-card {
    display: grid;
    gap: 14px;
    grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
  }
  .stat-tile {
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 10px;
    padding: 12px 14px;
  }
  .stat-tile small { display: block; color: var(--muted); font-size: 11.5px; margin-bottom: 4px; }
  .stat-tile b { display: block; font-size: 13.5px; font-family: var(--mono); word-break: break-all; }

  /* Sessions & Clients lists */
  .list-stack { display: grid; gap: 10px; }
  .list-item {
    border: 1px solid var(--line);
    border-radius: 10px;
    padding: 12px 14px;
    background: var(--surface);
    display: flex;
    flex-wrap: wrap;
    gap: 10px 14px;
    align-items: center;
    justify-content: space-between;
  }
  .list-meta { flex: 1; min-width: 220px; }
  .list-head { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .list-head b { font-family: var(--mono); font-size: 13px; }
  .list-sub { margin: 4px 0 0; font-size: 12px; color: var(--muted); word-break: break-all; }

  /* Logs, tools, upstreams, settings */
  pre {
    margin: 0;
    height: 340px;
    overflow: auto;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 8px;
    padding: 10px 12px;
    font: 12px/1.65 var(--mono);
    white-space: pre-wrap;
    word-break: break-word;
    color: var(--text-secondary);
  }
  pre .ts { color: var(--muted); }
  pre .lv-error { color: var(--bad); }
  pre .lv-warn { color: var(--warn); }
  pre .lv-debug { color: var(--muted); }
  .tools { list-style: none; margin: 0; padding: 0; display: grid; gap: 7px; }
  .tools li { display: flex; gap: 10px; align-items: baseline; font-size: 13px; }
  .tools b { font-family: var(--mono); font-size: 12px; color: var(--brand); min-width: 82px; }
  .tools span { color: var(--muted); }
  .up-tools-head {
    display: flex; align-items: center; justify-content: space-between;
    gap: 8px; flex-wrap: wrap; margin-bottom: 8px;
  }
  .up-tools-head input { width: 190px; max-width: 100%; padding: 4px 9px; font-size: 12px; }
  .up-tools-list {
    list-style: none; margin: 0; padding: 6px; display: grid; gap: 6px;
    max-height: 260px; overflow-y: auto;
    background: var(--surface); border: 1px solid var(--line); border-radius: 8px;
  }
  .up-tools-list li {
    display: flex; flex-direction: column; gap: 3px;
    padding: 7px 9px; border-radius: 6px;
    background: var(--card); border: 1px solid var(--line);
  }
  .up-tools-row { display: flex; align-items: center; justify-content: space-between; gap: 8px; }
  .up-tools-name {
    font-family: var(--mono); font-size: 12px; font-weight: 600;
    color: var(--brand); word-break: break-all; line-height: 1.35;
  }
  .up-tools-src {
    flex: 0 0 auto; font-size: 11px; color: var(--muted);
    background: var(--surface); border-radius: 999px; padding: 1px 7px;
    font-family: var(--mono);
  }
  .up-tools-desc {
    font-size: 12px; color: var(--muted); line-height: 1.45;
    display: -webkit-box; -webkit-line-clamp: 2; -webkit-box-orient: vertical;
    overflow: hidden; word-break: break-word;
  }
  .up-tools-empty { padding: 14px 8px; text-align: center; font-size: 12px; color: var(--muted); }
  .up-list { display: grid; gap: 10px; margin-top: 10px; }
  .up-item {
    border: 1px solid var(--line); border-radius: 10px; padding: 12px 14px; background: var(--surface);
    display: flex; flex-wrap: wrap; gap: 10px 16px; align-items: center; justify-content: space-between;
  }
  .up-meta { flex: 1; min-width: 260px; }
  .up-head { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .up-head b { font-family: var(--mono); font-size: 13px; }
  .up-err { margin: 4px 0 0; font-size: 12px; color: var(--bad); font-family: var(--mono); word-break: break-word; }
  .up-form {
    margin-top: 14px; padding: 16px 18px; border: 1px solid var(--line); border-radius: 10px;
    background: var(--surface); display: grid; gap: 14px 16px; grid-template-columns: repeat(2, minmax(0, 1fr));
  }
  .up-form[hidden] { display: none; }
  .up-form .full { grid-column: 1 / -1; }
  .up-form label { margin: 0 0 6px; font-weight: 500; }
  .up-form input:not([type="checkbox"]), .up-form select, .up-form textarea { width: 100%; display: block; }
  .up-options {
    display: grid; gap: 10px 18px; grid-template-columns: repeat(2, minmax(0, 1fr)); align-items: center;
    padding: 10px 14px; border: 1px solid var(--line); border-radius: 8px; background: var(--card);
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

  /* Modal dialog */
  .modal-backdrop {
    position: fixed;
    inset: 0;
    background: rgba(15, 23, 42, 0.52);
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 16px;
    z-index: 100;
  }
  .modal-backdrop[hidden] { display: none; }
  .modal-card {
    width: 100%;
    max-width: 520px;
    background: var(--card);
    border: 1px solid var(--line);
    border-radius: 14px;
    padding: 20px 22px;
    box-shadow: var(--shadow-lg);
  }
  .modal-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    margin-bottom: 14px;
  }
  .modal-head h3 { margin: 0; font-size: 16px; font-weight: 700; }
  .modal-foot {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
    margin-top: 18px;
  }
  .preview-steps {
    margin: 12px 0 0;
    padding-left: 18px;
    color: var(--text-secondary);
    font-size: 13px;
    display: grid;
    gap: 8px;
  }
  .code-box {
    margin-top: 12px;
    padding: 10px 12px;
    border-radius: 8px;
    border: 1px solid var(--line);
    background: var(--surface);
    font-family: var(--mono);
    font-size: 12px;
    color: var(--brand);
    word-break: break-all;
  }

  @media (max-width: 900px) {
    .app-shell { flex-direction: column; }
    .sidebar {
      width: 100%;
      height: auto;
      position: static;
      border-right: none;
      border-bottom: 1px solid var(--line);
      padding: 12px 14px;
      gap: 10px;
    }
    .nav-list { flex-direction: row; overflow-x: auto; padding-bottom: 2px; }
    .nav-item { width: auto; flex: none; padding: 7px 11px; }
    .sidebar-foot { display: none; }
    .workspace { padding: 14px 14px 40px; }
    .grid-2, .up-form, .up-options, .settings-grid { grid-template-columns: 1fr; }
    .up-media-bar { margin-left: 0; }
    .up-hdr-row { flex-wrap: wrap; }
    .up-hdr-row input:first-child { flex: 1 1 180px; }
  }
</style>
</head>`;
