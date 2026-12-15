export const PANEL_SCRIPT_STATE = `<script>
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
  var currentTargets = [];
  var currentSessions = [];
  var currentClients = [];
  var activeView = "targets";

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

  function formatRelativeTime(ts) {
    if (!ts) return "未使用";
    var diff = Math.max(0, Math.floor((Date.now() - ts) / 1000));
    if (diff < 60) return diff + " 秒前";
    if (diff < 3600) return Math.floor(diff / 60) + " 分钟前";
    if (diff < 86400) return Math.floor(diff / 3600) + " 小时前";
    return Math.floor(diff / 86400) + " 天前";
  }

  function shortId(id) {
    if (!id) return "";
    return id.length > 18 ? id.slice(0, 10) + "…" + id.slice(-6) : id;
  }

  function switchView(viewName) {
    activeView = viewName;
    var buttons = document.querySelectorAll("[data-nav]");
    for (var i = 0; i < buttons.length; i += 1) {
      buttons[i].classList.toggle("active", buttons[i].dataset.nav === viewName);
    }
    var panels = document.querySelectorAll(".view-panel");
    for (var j = 0; j < panels.length; j += 1) {
      panels[j].hidden = panels[j].dataset.view !== viewName;
    }
    if (viewName === "targets") loadTargets();
    else if (viewName === "sessions") loadSessions();
    else if (viewName === "access") { loadCredentials(); loadOAuthClients(); }
    else if (viewName === "advanced") { loadUpstreams(); refreshLogs(); }
  }

  var navButtons = document.querySelectorAll("[data-nav]");
  for (var ni = 0; ni < navButtons.length; ni += 1) {
    navButtons[ni].addEventListener("click", function () {
      switchView(this.dataset.nav);
    });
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

    var verText = s.version ? (s.buildId ? "v" + s.version + " · " + s.buildId : "v" + s.version) : "";
    var verTitle = s.startedAt ? "启动时间：" + s.startedAt + (s.pid ? " · PID " + s.pid : "") : "";
    var verTag = document.getElementById("app-version");
    if (verTag && verText) {
      verTag.textContent = verText;
      if (verTitle) verTag.title = verTitle;
    }
    var nodeVer = document.getElementById("node-version");
    if (nodeVer && verText) {
      nodeVer.textContent = verText;
      if (verTitle) nodeVer.title = verTitle;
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

    var nodeExec = document.getElementById("node-executor");
    if (nodeExec && s.executor) {
      nodeExec.textContent = s.executor.detail ? s.executor.label + " · " + s.executor.detail : s.executor.label;
    }
    var nodeCounts = document.getElementById("node-counts");
    if (nodeCounts) {
      var tCount = typeof s.targetCount === "number" ? s.targetCount : currentTargets.length;
      nodeCounts.textContent = tCount + " 目标 · " + (s.service ? s.service.sessions : 0) + " 活跃会话";
    }
    var nodeRuntime = document.getElementById("node-runtime");
    if (nodeRuntime) {
      var started = s.startedAt ? clockText(new Date(s.startedAt)) : "-";
      nodeRuntime.textContent = "PID " + (s.pid || "-") + " · 启动于 " + started;
    }
    var nodeRoot = document.getElementById("node-root");
    if (nodeRoot && s.root) nodeRoot.textContent = s.root;

    var pubInput = document.getElementById("public-url-input");
    if (pubInput && document.activeElement !== pubInput && typeof s.publicUrl === "string") {
      pubInput.value = s.publicUrl;
    }

    var navTargets = document.getElementById("nav-targets-count");
    if (navTargets && typeof s.targetCount === "number") navTargets.textContent = String(s.targetCount);
    var navSessions = document.getElementById("nav-sessions-count");
    if (navSessions && s.service) navSessions.textContent = String(s.service.sessions || 0);
    var navClients = document.getElementById("nav-clients-count");
    if (navClients && s.security) navClients.textContent = String(s.security.authorizedClients || 0);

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
    var nodeShell = document.getElementById("node-shell");
    if (nodeShell) nodeShell.textContent = SHELL_LABELS[s.shell] || s.shell;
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
      /* 读不到先保持空值 */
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

  async function del(pathname) {
    var res;
    try {
      res = await fetch(pathname, { method: "DELETE" });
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

  // ---------------------------------------------------------------- Targets
  function openTargetModal(item) {
    var modal = document.getElementById("target-modal");
    var title = document.getElementById("target-modal-title");
    var idInput = document.getElementById("target-id");
    var labelInput = document.getElementById("target-label");
    var pathInput = document.getElementById("target-path");
    if (item) {
      title.textContent = "编辑目标";
      idInput.value = item.id || "";
      idInput.readOnly = true;
      labelInput.value = item.label || "";
      pathInput.value = item.path || "";
    } else {
      title.textContent = "新增目标";
      idInput.value = "";
      idInput.readOnly = false;
      labelInput.value = "";
      pathInput.value = "";
    }
    modal.hidden = false;
    (item ? pathInput : idInput).focus();
  }

  function closeTargetModal() {
    document.getElementById("target-modal").hidden = true;
  }

  function renderTargets(data) {
    var targets = Array.isArray(data.targets) ? data.targets : [];
    currentTargets = targets;
    var policyToggle = document.getElementById("require-target-binding");
    if (policyToggle) policyToggle.checked = Boolean(data.requireTargetBinding);
    var navTargets = document.getElementById("nav-targets-count");
    if (navTargets) navTargets.textContent = String(targets.length);

    var grid = document.getElementById("targets-grid");
    if (!grid) return;
    if (targets.length === 0) {
      grid.innerHTML = "";
      var empty = document.createElement("div");
      empty.className = "empty-state";
      var b = document.createElement("b");
      b.textContent = "还没有登记任何项目目标";
      var p = document.createElement("span");
      p.textContent = "点击右上角「+ 新增目标」为常用仓库分配独立 target_id，方便多会话隔离工作目录。";
      empty.appendChild(b);
      empty.appendChild(p);
      grid.appendChild(empty);
      return;
    }

    var frag = document.createDocumentFragment();
    targets.forEach(function (item) {
      var card = document.createElement("div");
      card.className = "target-card";

      var top = document.createElement("div");
      top.className = "target-top";
      var idWrap = document.createElement("div");
      idWrap.className = "target-id-wrap";
      var idBadge = document.createElement("span");
      idBadge.className = "target-id";
      idBadge.textContent = item.id;
      idBadge.title = item.id;
      idWrap.appendChild(idBadge);

      var nodeBadge = document.createElement("span");
      nodeBadge.className = "badge ok";
      nodeBadge.textContent = item.nodeId === "local" ? "本机" : item.nodeId;
      top.appendChild(idWrap);
      top.appendChild(nodeBadge);
      card.appendChild(top);

      if (item.label) {
        var labelEl = document.createElement("div");
        labelEl.className = "target-label";
        labelEl.textContent = item.label;
        card.appendChild(labelEl);
      }

      var pathEl = document.createElement("div");
      pathEl.className = "target-path";
      pathEl.textContent = item.path;
      card.appendChild(pathEl);

      var foot = document.createElement("div");
      foot.className = "target-foot";

      var copyBtn = document.createElement("button");
      copyBtn.type = "button";
      copyBtn.className = "ghost sm";`;
