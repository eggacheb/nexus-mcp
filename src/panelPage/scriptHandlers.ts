export const PANEL_SCRIPT_HANDLERS = `    }
  });

  document.getElementById("stop").addEventListener("click", function () {
    armConfirm(this, "停止服务", function () { post("/api/service", { action: "stop" }).then(function () { loadUpstreams(); loadSessions(); }); });
  });

  document.getElementById("restart").addEventListener("click", function () {
    armConfirm(this, "重启服务", function () { post("/api/service", { action: "restart" }).then(function () { loadUpstreams(); loadSessions(); }); });
  });

  document.getElementById("start").addEventListener("click", function () {
    post("/api/service", { action: "start" }).then(function () { loadUpstreams(); loadSessions(); });
  });

  document.getElementById("reload").addEventListener("click", function () {
    post("/api/service", { action: "reload" }).then(function () { loadUpstreams(); loadTargets(); loadCredentials(); });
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
      if (data) {
        loadOAuthClients();
        loadSessions();
        showAlert("已吊销全部 OAuth 授权并清理全部会话，连接器需重新配对", "ok");
      }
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
      loadTargets();
      loadSessions();
      loadOAuthClients();
      refreshLogs();
    }
  });

  // ---------------------------------------------------------------- Upstreams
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
  loadTargets();
  loadSessions();
  loadOAuthClients();
  refresh();
  refreshLogs();
  setInterval(function () {
    if (document.hidden) return;
    refresh();
    loadTargets();
    loadSessions();
    loadOAuthClients();
    loadUpstreams();
    refreshLogs();
  }, 5000);
</script>`;
