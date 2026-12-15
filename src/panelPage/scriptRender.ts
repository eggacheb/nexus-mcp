export const PANEL_SCRIPT_RENDER = `      copyBtn.textContent = "复制绑定指令";
      copyBtn.addEventListener("click", function () {
        copyText("绑定目标 " + item.id, copyBtn, "复制绑定指令");
      });

      var rightActions = document.createElement("div");
      rightActions.className = "row";

      var editBtn = document.createElement("button");
      editBtn.type = "button";
      editBtn.className = "ghost sm";
      editBtn.textContent = "编辑";
      editBtn.addEventListener("click", function () { openTargetModal(item); });

      var delBtn = document.createElement("button");
      delBtn.type = "button";
      delBtn.className = "ghost danger sm";
      delBtn.textContent = "删除";
      delBtn.addEventListener("click", function () {
        armConfirm(delBtn, "删除", async function () {
          var res = await del("/api/targets/" + encodeURIComponent(item.id));
          if (res && res.targets) {
            renderTargets(res);
            renderSessions(currentSessions);
            showAlert("已删除目标 " + item.id, "ok");
          }
        });
      });

      rightActions.appendChild(editBtn);
      rightActions.appendChild(delBtn);
      foot.appendChild(copyBtn);
      foot.appendChild(rightActions);
      card.appendChild(foot);
      frag.appendChild(card);
    });
    grid.textContent = "";
    grid.appendChild(frag);
  }

  function renderAllowedPaths(list) {
    var items = Array.isArray(list) ? list : [];
    var container = document.getElementById("allowed-paths-list");
    if (!container) return;
    if (items.length === 0) {
      container.textContent = "";
      var empty = document.createElement("div");
      empty.className = "empty-state";
      var b = document.createElement("b");
      b.textContent = "暂无外部授权目录";
      var span = document.createElement("span");
      span.textContent = "添加后 AI 无需绑定即可直接读取外部参考项目。";
      empty.appendChild(b);
      empty.appendChild(span);
      container.appendChild(empty);
      return;
    }
    var frag = document.createDocumentFragment();
    items.forEach(function (entry) {
      var row = document.createElement("div");
      row.className = "list-item";
      var meta = document.createElement("div");
      meta.className = "list-meta";
      var head = document.createElement("div");
      head.className = "list-head";
      var pathEl = document.createElement("b");
      pathEl.textContent = entry.path;
      var modeBadge = document.createElement("span");
      modeBadge.className = entry.readonly ? "badge" : "badge ok";
      modeBadge.textContent = entry.readonly ? "只读" : "可读写";
      head.appendChild(pathEl);
      head.appendChild(modeBadge);
      meta.appendChild(head);

      var actions = document.createElement("div");
      actions.className = "inline-actions";
      var rmBtn = document.createElement("button");
      rmBtn.type = "button";
      rmBtn.className = "ghost danger sm";
      rmBtn.textContent = "移除";
      rmBtn.addEventListener("click", async function () {
        var res = await post("/api/allowed-paths/remove", { path: entry.path });
        if (res && res.allowedPaths) {
          renderAllowedPaths(res.allowedPaths);
          showAlert("已移除外部授权目录", "ok");
        }
      });
      actions.appendChild(rmBtn);
      row.appendChild(meta);
      row.appendChild(actions);
      frag.appendChild(row);
    });
    container.textContent = "";
    container.appendChild(frag);
  }

  async function loadTargets() {
    try {
      var res = await fetch("/api/targets", { cache: "no-store" });
      if (res.ok) {
        var data = await res.json();
        renderTargets(data);
        renderAllowedPaths(data.allowedPaths || []);
        if (currentSessions.length > 0) renderSessions(currentSessions);
      }
    } catch (error) {
      /* 忽略瞬时失败 */
    }
  }

  document.getElementById("allowed-path-pick").addEventListener("click", async function () {
    var btn = this;
    var input = document.getElementById("allowed-path-input");
    btn.disabled = true;
    btn.textContent = "选择中…";
    var data = await post("/api/browse", { path: input.value || rootInput.value });
    btn.disabled = false;
    btn.textContent = "选择…";
    if (data && data.path) input.value = data.path;
  });

  document.getElementById("allowed-path-add").addEventListener("click", async function () {
    var input = document.getElementById("allowed-path-input");
    var ro = document.getElementById("allowed-path-readonly");
    var p = (input.value || "").trim();
    if (!p) { showAlert("请先填写或选择目录路径", "err"); return; }
    var res = await post("/api/allowed-paths", { path: p, readonly: Boolean(ro && ro.checked) });
    if (res && res.allowedPaths) {
      input.value = "";
      renderAllowedPaths(res.allowedPaths);
      showAlert("已添加外部授权目录，AI 可直接读取", "ok");
    }
  });

  document.getElementById("target-add-btn").addEventListener("click", function () {
    openTargetModal(null);
  });
  document.getElementById("target-modal-close").addEventListener("click", closeTargetModal);
  document.getElementById("target-cancel").addEventListener("click", closeTargetModal);
  document.getElementById("target-modal").addEventListener("click", function (ev) {
    if (ev.target === this) closeTargetModal();
  });

  document.getElementById("target-pick").addEventListener("click", async function () {
    var button = this;
    var pathInput = document.getElementById("target-path");
    button.disabled = true;
    button.textContent = "选择中…";
    var data = await post("/api/browse", { path: pathInput.value || rootInput.value });
    button.disabled = false;
    button.textContent = "选择…";
    if (data && data.path) pathInput.value = data.path;
  });

  document.getElementById("target-save").addEventListener("click", async function () {
    var button = this;
    var id = document.getElementById("target-id").value.trim();
    var label = document.getElementById("target-label").value.trim();
    var targetPath = document.getElementById("target-path").value.trim();
    button.disabled = true;
    var res = await post("/api/targets", {
      id: id,
      path: targetPath,
      label: label ? label : null
    });
    button.disabled = false;
    if (res && res.targets) {
      closeTargetModal();
      renderTargets(res);
      renderSessions(currentSessions);
      showAlert("目标 " + id + " 已保存", "ok");
    }
  });

  document.getElementById("require-target-binding").addEventListener("change", async function () {
    var box = this;
    var nextVal = box.checked;
    var res = await post("/api/targets/policy", { requireTargetBinding: nextVal });
    if (res) {
      box.checked = Boolean(res.requireTargetBinding);
      showAlert(nextVal ? "已开启：未绑定目标时将拦截工具调用" : "已关闭：未绑定目标时允许回退默认目录", "ok");
    } else {
      box.checked = !nextVal;
    }
  });

  // ---------------------------------------------------------------- Nodes Modal
  function closeNodeModal() {
    document.getElementById("node-modal").hidden = true;
  }
  document.getElementById("add-node-btn").addEventListener("click", function () {
    document.getElementById("node-modal").hidden = false;
  });
  document.getElementById("node-modal-close").addEventListener("click", closeNodeModal);
  document.getElementById("node-modal-ok").addEventListener("click", closeNodeModal);
  document.getElementById("node-modal").addEventListener("click", function (ev) {
    if (ev.target === this) closeNodeModal();
  });

  document.addEventListener("keydown", function (ev) {
    if (ev.key === "Escape") {
      closeTargetModal();
      closeNodeModal();
    }
  });

  // ---------------------------------------------------------------- Sessions
  var showAllSessions = false;

  function renderSessions(sessions) {
    currentSessions = Array.isArray(sessions) ? sessions : [];
    var activeSessions = currentSessions.filter(function (s) { return Boolean(s.active); });
    var visibleSessions = showAllSessions ? currentSessions : (activeSessions.length > 0 ? activeSessions : currentSessions);

    var summary = document.getElementById("sessions-summary");
    if (summary) {
      summary.textContent = "活跃 " + activeSessions.length + " / 共 " + currentSessions.length + " 个会话";
    }
    var navSessions = document.getElementById("nav-sessions-count");
    if (navSessions) navSessions.textContent = String(activeSessions.length);

    var toggleBtn = document.getElementById("sessions-filter-toggle");
    if (toggleBtn) {
      toggleBtn.textContent = showAllSessions ? "仅看活跃 (" + activeSessions.length + ")" : "显示全部 (" + currentSessions.length + ")";
    }
    var pruneBtn = document.getElementById("sessions-prune");
    if (pruneBtn) {
      var inactiveCount = currentSessions.length - activeSessions.length;
      pruneBtn.disabled = inactiveCount <= 0;
      pruneBtn.textContent = inactiveCount > 0 ? "清理休眠 (" + inactiveCount + ")" : "清理休眠";
    }

    var container = document.getElementById("sessions-list");
    if (!container) return;
    if (visibleSessions.length === 0) {
      container.textContent = "";
      var empty = document.createElement("div");
      empty.className = "empty-state";
      var b = document.createElement("b");
      b.textContent = "当前没有活跃的 AI 会话";
      var span = document.createElement("span");
      span.textContent = "当云端 AI（如 Gemini / ChatGPT）连入 MCP 后，会实时显示在这里。";
      empty.appendChild(b);
      empty.appendChild(span);
      container.appendChild(empty);
      return;
    }

    var frag = document.createDocumentFragment();
    visibleSessions.forEach(function (sess) {
      var item = document.createElement("div");
      item.className = "list-item";

      var meta = document.createElement("div");
      meta.className = "list-meta";
      var head = document.createElement("div");
      head.className = "list-head";

      var idEl = document.createElement("b");
      idEl.textContent = shortId(sess.sessionId);
      idEl.title = sess.sessionId;

      var stateEl = document.createElement("span");
      stateEl.className = sess.active ? "badge ok" : "badge";
      stateEl.textContent = sess.active ? "活跃" : "已休眠";

      head.appendChild(idEl);
      head.appendChild(stateEl);
      meta.appendChild(head);

      var sub = document.createElement("p");
      sub.className = "list-sub";
      sub.textContent = "最近活跃：" + formatRelativeTime(sess.lastSeen) + " · 绑定目标：" + (sess.targetId || "默认根目录");
      meta.appendChild(sub);

      var actions = document.createElement("div");
      actions.className = "row";

      var sel = document.createElement("select");
      sel.title = "切换该会话绑定的目标";
      var defOpt = document.createElement("option");
      defOpt.value = "";
      defOpt.textContent = "默认根目录";
      sel.appendChild(defOpt);
      currentTargets.forEach(function (t) {
        var opt = document.createElement("option");
        opt.value = t.id;
        opt.textContent = t.label ? t.id + " (" + t.label + ")" : t.id;
        sel.appendChild(opt);
      });
      if (sess.targetId && !currentTargets.some(function (t) { return t.id === sess.targetId; })) {
        var missingOpt = document.createElement("option");
        missingOpt.value = sess.targetId;
        missingOpt.textContent = sess.targetId + " (已移除)";
        sel.appendChild(missingOpt);
      }
      sel.value = sess.targetId || "";
      sel.addEventListener("change", async function () {
        var nextTarget = sel.value ? sel.value : null;
        var res = await post("/api/sessions/" + encodeURIComponent(sess.sessionId) + "/target", { targetId: nextTarget });
        if (res && res.sessions) {
          renderSessions(res.sessions);
          showAlert("会话 " + shortId(sess.sessionId) + " 已绑定到 " + (nextTarget || "默认根目录"), "ok");
        } else {
          sel.value = sess.targetId || "";
        }
      });

      var killBtn = document.createElement("button");
      killBtn.type = "button";
      killBtn.className = "ghost danger sm";
      killBtn.textContent = "断开";
      killBtn.addEventListener("click", function () {
        armConfirm(killBtn, "断开", async function () {
          var res = await del("/api/sessions/" + encodeURIComponent(sess.sessionId));
          if (res && res.sessions) {
            renderSessions(res.sessions);
            showAlert("已断开会话 " + shortId(sess.sessionId), "ok");
          }
        });
      });

      actions.appendChild(sel);
      actions.appendChild(killBtn);
      item.appendChild(meta);
      item.appendChild(actions);
      frag.appendChild(item);
    });
    container.textContent = "";
    container.appendChild(frag);
  }

  async function loadSessions() {
    try {
      var res = await fetch("/api/sessions", { cache: "no-store" });
      if (res.ok) {
        var data = await res.json();
        renderSessions(data.sessions || []);
      }
    } catch (error) {
      /* 忽略瞬时失败 */
    }
  }

  document.getElementById("sessions-refresh").addEventListener("click", loadSessions);
  document.getElementById("sessions-filter-toggle").addEventListener("click", function () {
    showAllSessions = !showAllSessions;
    renderSessions(currentSessions);
  });
  document.getElementById("sessions-prune").addEventListener("click", function () {
    var btn = this;
    armConfirm(btn, btn.textContent || "清理休眠", async function () {
      var res = await post("/api/sessions/prune", {});
      if (res && res.sessions) {
        renderSessions(res.sessions);
        showAlert("已清理 " + (res.pruned || 0) + " 个休眠会话", "ok");
      }
    });
  });

  // ---------------------------------------------------------------- OAuth Clients & Public URL
  function renderOAuthClients(clients) {
    currentClients = Array.isArray(clients) ? clients : [];
    var summary = document.getElementById("oauth-clients-summary");
    if (summary) summary.textContent = "共 " + currentClients.length + " 个已登记客户端";

    var container = document.getElementById("oauth-clients-list");
    if (!container) return;
    if (currentClients.length === 0) {
      container.textContent = "";
      var empty = document.createElement("div");
      empty.className = "empty-state";
      var b = document.createElement("b");
      b.textContent = "尚未配对任何 OAuth 客户端";
      var span = document.createElement("span");
      span.textContent = "完成云端 AI 连接器授权后，会在此列出每个客户端并支持单条吊销。";
      empty.appendChild(b);
      empty.appendChild(span);
      container.appendChild(empty);
      return;
    }

    var frag = document.createDocumentFragment();
    currentClients.forEach(function (client) {
      var item = document.createElement("div");
      item.className = "list-item";

      var meta = document.createElement("div");
      meta.className = "list-meta";
      var head = document.createElement("div");
      head.className = "list-head";

      var nameEl = document.createElement("b");
      nameEl.textContent = client.clientName || shortId(client.clientId);
      nameEl.title = client.clientId;

      var statusEl = document.createElement("span");
      statusEl.className = client.hasActiveToken ? "badge ok" : "badge";
      statusEl.textContent = client.hasActiveToken ? "活跃令牌" : "无活跃令牌";

      head.appendChild(nameEl);
      head.appendChild(statusEl);
      meta.appendChild(head);

      var sub = document.createElement("p");
      sub.className = "list-sub";
      var uriText = Array.isArray(client.redirectUris) && client.redirectUris.length > 0
        ? client.redirectUris[0]
        : "—";
      sub.textContent =
        "ID: " + shortId(client.clientId) +
        " · 最近使用：" + formatRelativeTime(client.lastUsedAt) +
        " · 回调：" + uriText;
      meta.appendChild(sub);

      var revokeBtn = document.createElement("button");
      revokeBtn.type = "button";
      revokeBtn.className = "ghost danger sm";
      revokeBtn.textContent = "吊销";
      revokeBtn.addEventListener("click", function () {
        armConfirm(revokeBtn, "吊销", async function () {
          var res = await del("/api/oauth/clients/" + encodeURIComponent(client.clientId));
          if (res && res.clients) {
            renderOAuthClients(res.clients);
            refresh();
            showAlert("已吊销客户端 " + (client.clientName || shortId(client.clientId)), "ok");
          }
        });
      });

      item.appendChild(meta);
      item.appendChild(revokeBtn);
      frag.appendChild(item);
    });
    container.textContent = "";
    container.appendChild(frag);
  }

  async function loadOAuthClients() {
    try {
      var res = await fetch("/api/oauth/clients", { cache: "no-store" });
      if (res.ok) {
        var data = await res.json();
        renderOAuthClients(data.clients || []);
      }
    } catch (error) {
      /* 忽略瞬时失败 */
    }
  }

  document.getElementById("oauth-clients-refresh").addEventListener("click", loadOAuthClients);

  document.getElementById("save-public-url").addEventListener("click", async function () {
    var val = document.getElementById("public-url-input").value.trim();
    var res = await post("/api/public-url", { publicUrl: val });
    if (res) {
      document.getElementById("public-url-input").value = res.publicUrl || "";
      loadCredentials();
      refresh();
      showAlert(res.publicUrl ? "外部公网地址已保存并生效" : "已清空外部公网地址", "ok");
    }
  });

  document.getElementById("clear-public-url").addEventListener("click", async function () {
    var res = await post("/api/public-url", { publicUrl: "" });
    if (res) {
      document.getElementById("public-url-input").value = "";
      loadCredentials();
      refresh();
      showAlert("已清空外部公网地址，回退内置隧道", "ok");
    }
  });

  document.getElementById("copy-public-mcp").addEventListener("click", function () {
    var pub = document.getElementById("public-url-input").value.trim();
    var url = pub
      ? (pub.slice(-4) === "/mcp" ? pub : pub.replace(/\\/+$/, "") + "/mcp")
      : document.getElementById("mcp-url").value;
    copyText(url, this, "复制 MCP 地址");
  });

  document.getElementById("ingress-apply").addEventListener("click", async function () {
    var mode = document.getElementById("set-ingress-mode").value;
    var data = await post("/api/settings", { ingressMode: mode });
    if (data) {
      fillSettings(data.settings);
      showAlert("入口门禁已切换为 " + mode, "ok");
    }
  });

  // ---------------------------------------------------------------- Existing Controls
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
      showAlert("快捷设置已保存，写回 config.json", "ok");`;
