// ==UserScript==
// @name         Gemini 额度进度条
// @name:en      Gemini Usage Bar
// @namespace    https://github.com/local/gemini-usage-bar
// @version      1.8.5
// @description  Gemini 额度监控卡片，支持悬停丝滑展开、位置自适应方向、实时倒计时、Chat 模式前置判定自动同步 High（保留手动按钮）、确认卡自动放行与会话自动注入 @Nexus MCP（支持自定义名称）
// @description:en  Material 3 usage monitor for Gemini with smooth hover expansion, live countdown, mode-aware auto High thinking-level sync, consent auto-approve, and customizable @Nexus MCP auto-mention injection
// @author       local
// @match        https://gemini.google.com/*
// @run-at       document-start
// @grant        none
// @noframes
// ==/UserScript==

(function () {
  "use strict";

  // -------------------------------------------------------------------------
  // 核心常量与基础工具（core）
  // -------------------------------------------------------------------------

  // 在 Node 下 require 本文件时只导出纯函数（供单元测试使用），不碰 DOM。
  var IS_NODE =
    typeof window === "undefined" &&
    typeof module !== "undefined" &&
    !!module.exports;

  var RPCID = "jSf9Qc";
  var PREF_RPCID = "L5adhe";
  var HISTORY_RPCID = "hNvQHb";
  var DEFAULT_TARGET_LEVEL = 2;
  var FORBIDDEN_TARGET_LEVEL = 3;
  var DEFAULT_ALLOWED_MODES = [3, 8];
  var DAILY_MODEL_MODE = 1;
  var PROTO_MAX_FIELD = 0x1fffffff;
  var PROTO_MAX_FIELDS = 1024;
  var PROTO_MAX_DEPTH = 16;
  var PROTO_MAX_TOTAL_FIELDS = 4096;
  var PROCESS_SESSION_MARKER = "/v1/processSession";
  var BATCHEXECUTE_MARKER = "/batchexecute";
  var STREAM_GENERATE_MARKER = "StreamGenerate";
  var PLAY_LOG_MARKER = "play.google.com/log";
  var END_PACKET_B64 = "IgIIAQ==";
  var WINDOW_LABELS = { 1: "当前用量", 2: "每周限额" };
  var SUBSCRIPTION_TIER_LABELS = {
    1: "FREE",
    2: "PRO",
    3: "ULTRA",
    4: "PLUS",
    5: "ULTRA_NEON",
  };
  var WINDOW_DURATION_MS = {
    1: 5 * 3600 * 1000,
    2: 7 * 24 * 3600 * 1000,
  };
  var TURN_BURN_RESET_JITTER_MS = 60000;
  var WARN_AT = 0.7;
  var DANGER_AT = 0.9;
  var REFRESH_MS = 5 * 60 * 1000;
  var VISIBILITY_COOLDOWN_MS = 60 * 1000;
  var FETCH_TIMEOUT_MS = 10 * 1000;
  var TICK_MS = 15 * 1000;
  var PEEK_LEAVE_DELAY_MS = 220;
  var FULL_W = 272;
  var ANIM_MS = 320;
  var STORAGE_KEY = "gemini-usage-bar:v1";
  var SESSIONS_STORAGE_KEY = "gemini-usage-bar:sessions:v1";
  var SESSION_LRU_LIMIT = 50;
  var SESSION_TURN_WARN_AT = 20;
  var SESSION_TURN_DANGER_AT = 30;
  var CONTEXT_SOFT_CEILING = 500000;
  var CONTEXT_WARN_TOKENS = 256000;
  var CONTEXT_DANGER_TOKENS = 400000;
  var CONTEXT_IMAGE_WARN_COUNT = 24;
  var IMAGE_MEDIA_TOKENS = 258;
  var PDF_BYTES_PER_PAGE = 50 * 1024;
  var PDF_MAX_PAGES = 500;
  var TEXT_ATTACH_MAX_TOKENS = 400000;
  var SESSION_TURN_STALE_MS = 30 * 60 * 1000;
  var SESSION_DOM_RETRY_DELAYS = [300, 1000, 3000];
  var DEFAULT_NEXUS_MENTION = "@Nexus MCP";
  var MENTION_SCOPE_SESSION = "session";
  var MENTION_SCOPE_EVERY = "every";
  var MENTION_INJECT_REPLAY_DELAY_MS = 60;
  var MENTION_REPLAY_GUARD_TTL_MS = 1500;
  var MENTION_DRAFT_RECENT_WINDOW_MS = 2500;
  var MENTION_INJECTED_SESSIONS_LIMIT = 200;
  var PASSIVE_STREAM_MAX_BYTES = 2 * 1024 * 1024;
  var PRE_TURN_STREAM_BIND_WINDOW_MS = 15 * 1000;
  var PRE_TURN_STREAM_MAX_PENDING = 8;

  var UNICODE_WORD_CHAR_RE = (function () {
    try {
      return new RegExp("[\\p{L}\\p{N}_-]", "u");
    } catch (e) {
      return /[A-Za-z0-9_\-\u00c0-\u024f\u0400-\u04ff\u3040-\u30ff\u3400-\u4dbf\u4e00-\u9fff\uac00-\ud7af\uf900-\ufaff]/;
    }
  })();

  function isMentionAllowedChatRoute(pathname) {
    if (typeof pathname !== "string" || !pathname) return false;
    var clean = pathname.split(/[?#]/)[0];
    var stripped = clean.replace(/^\/u\/\d+(?=\/|$)/, "");
    if (!stripped) return false;
    if (stripped === "/app" || stripped.indexOf("/app/") === 0) return true;
    if (stripped === "/gem" || stripped.indexOf("/gem/") === 0) return true;
    return false;
  }

  function normalizeMentionName(raw) {
    var trimmed = typeof raw === "string" ? raw.trim() : "";
    if (!trimmed) return DEFAULT_NEXUS_MENTION;
    var stripped = trimmed.replace(/^@+/, "").trim();
    if (!stripped) return DEFAULT_NEXUS_MENTION;
    var safe = stripped.replace(/[\r\n\t\u0000-\u001f\u007f]+/g, " ").trim();
    if (!safe) return DEFAULT_NEXUS_MENTION;
    if (safe.length > 64) safe = safe.slice(0, 64).trim();
    return safe ? "@" + safe : DEFAULT_NEXUS_MENTION;
  }

  function normalizeMentionScope(raw) {
    return raw === MENTION_SCOPE_EVERY ? MENTION_SCOPE_EVERY : MENTION_SCOPE_SESSION;
  }

  function stripInvisibleChars(str) {
    if (typeof str !== "string" || !str) return "";
    return str.replace(/[\u200b-\u200f\u202a-\u202e\u2060\ufeff\ufffc]/g, "");
  }

  function normalizeMentionCompareText(str) {
    return stripInvisibleChars(str)
      .replace(/\u00a0/g, " ")
      .replace(/\uff20/g, "@")
      .replace(/\s+/g, " ")
      .trim()
      .toLowerCase();
  }

  function isMentionBoundaryChar(ch) {
    if (!ch) return true;
    return !UNICODE_WORD_CHAR_RE.test(ch);
  }

  function hasMentionPrefix(text, mention) {
    if (typeof text !== "string") return false;
    var normMention = normalizeMentionName(mention);
    var normText = normalizeMentionCompareText(text);
    if (!normText) return false;
    var lowerMention = normalizeMentionCompareText(normMention);
    if (!lowerMention) return false;
    if (normText.indexOf(lowerMention) !== 0) return false;
    if (normText.length === lowerMention.length) return true;
    return isMentionBoundaryChar(normText.charAt(lowerMention.length));
  }

  function hasMentionInText(text, mention) {
    if (typeof text !== "string") return false;
    var normMention = normalizeMentionName(mention);
    var normText = normalizeMentionCompareText(text);
    if (!normText) return false;
    var lowerMention = normalizeMentionCompareText(normMention);
    if (!lowerMention) return false;
    var from = 0;
    while (from <= normText.length - lowerMention.length) {
      var idx = normText.indexOf(lowerMention, from);
      if (idx === -1) return false;
      var prevCh = idx > 0 ? normText.charAt(idx - 1) : "";
      var nextCh =
        idx + lowerMention.length < normText.length
          ? normText.charAt(idx + lowerMention.length)
          : "";
      var prevOk = !prevCh || !/[A-Za-z0-9._-]/.test(prevCh);
      if (prevOk && isMentionBoundaryChar(nextCh)) {
        return true;
      }
      from = idx + 1;
    }
    return false;
  }

  function injectMentionIntoPrompt(text, mention) {
    if (typeof text !== "string") return { text: "", changed: false };
    var leadTrimmed = stripInvisibleChars(text).replace(/^[\s\u00a0]+/, "");
    if (!leadTrimmed) return { text: text, changed: false };
    var normMention = normalizeMentionName(mention);
    if (hasMentionInText(text, normMention)) {
      return { text: text, changed: false };
    }
    return {
      text: normMention + " " + leadTrimmed,
      changed: true,
    };
  }

  function isFiniteNum(v) {
    return typeof v === "number" && isFinite(v);
  }

  function clamp01(n) {
    if (!isFiniteNum(n)) return 0;
    return n < 0 ? 0 : n > 1 ? 1 : n;
  }

  function formatCredits(n) {
    if (!isFiniteNum(n)) return "";
    return Math.round(n)
      .toString()
      .replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  }

  function formatPercent(used) {
    return Math.round(clamp01(used) * 100) + "%";
  }

  function formatExactPercent(used) {
    return (clamp01(used) * 100).toFixed(2) + "%";
  }

  function formatCountdown(ms) {
    if (!(ms > 0)) return "待刷新";
    var sec = Math.floor(ms / 1000);
    if (sec < 60) return sec + " 秒";
    var min = Math.floor(sec / 60);
    if (min < 60) return min + " 分";
    var hour = Math.floor(min / 60);
    if (hour < 24) return hour + " 小时 " + (min % 60) + " 分";
    var day = Math.floor(hour / 24);
    return day + " 天 " + (hour % 24) + " 小时";
  }

  function pad2(n) {
    return (n < 10 ? "0" : "") + n;
  }

  function formatResetTime(d) {
    if (!(d instanceof Date) || isNaN(d.getTime())) return "";
    return (
      pad2(d.getMonth() + 1) +
      "-" +
      pad2(d.getDate()) +
      " " +
      pad2(d.getHours()) +
      ":" +
      pad2(d.getMinutes())
    );
  }

  function authuserFromPath(path, search) {
    var m = /^\/u\/(\d+)/.exec(typeof path === "string" ? path : "");
    if (m) return m[1];
    if (typeof search === "string" && search) {
      var sm = /[?&]authuser=(\d+)/.exec(search);
      if (sm) return sm[1];
    }
    return "0";
  }

  function extractSessionIdFromPath(pathname) {
    if (typeof pathname !== "string" || !pathname) return null;
    var clean = pathname.split(/[?#]/)[0];
    var stripped = clean.replace(/^\/u\/\d+(?=\/|$)/, "");
    var appMatch = /^\/app\/([^/]+)/.exec(stripped);
    if (appMatch && appMatch[1]) return appMatch[1];
    var gemMatch = /^\/gem\/([^/]+)\/([^/]+)/.exec(stripped);
    if (gemMatch && gemMatch[1] && gemMatch[2]) {
      return "gem:" + gemMatch[1] + "/" + gemMatch[2];
    }
    return null;
  }

  function formatSessionDuration(ms) {
    if (!isFiniteNum(ms)) return "—";
    var sec = Math.max(0, Math.round(ms / 1000));
    if (sec < 60) return sec + "s";
    var min = Math.floor(sec / 60);
    if (min < 60) return min + "m";
    var hour = Math.floor(min / 60);
    var remMin = min % 60;
    return remMin > 0 ? hour + "h" + remMin + "m" : hour + "h";
  }

  // -------------------------------------------------------------------------
  // 纯逻辑（100% 保持单元测试接口兼容）
  // -------------------------------------------------------------------------

  function scanJsonEnd(s, start) {
    var depth = 0;
    var inStr = false;
    var esc = false;
    for (var i = start; i < s.length; i++) {
      var c = s.charAt(i);
      if (inStr) {
        if (esc) esc = false;
        else if (c === "\\") esc = true;
        else if (c === '"') inStr = false;
        continue;
      }
      if (c === '"') inStr = true;
      else if (c === "[" || c === "{") depth++;
      else if (c === "]" || c === "}") {
        depth--;
        if (depth === 0) return i + 1;
      }
    }
    return -1;
  }

  function forEachWrbFrame(text, onFrame) {
    if (typeof text !== "string" || !text) return;
    var s = text.indexOf(")]}'") === 0 ? text.slice(4) : text;
    var i = 0;
    while (i < s.length) {
      var c = s.charAt(i);
      if (c === "\n" || c === "\r" || c === " " || c === "\t") {
        i++;
        continue;
      }
      if (c >= "0" && c <= "9") {
        while (i < s.length && s.charAt(i) >= "0" && s.charAt(i) <= "9") i++;
        continue;
      }
      if (c !== "[" && c !== "{") break;
      var end = scanJsonEnd(s, i);
      if (end < 0) break;
      var chunk = null;
      try {
        chunk = JSON.parse(s.slice(i, end));
      } catch (e) {
        break;
      }
      i = end;
      if (!Array.isArray(chunk)) continue;
      for (var k = 0; k < chunk.length; k++) {
        var item = chunk[k];
        if (Array.isArray(item) && item[0] === "wrb.fr" && typeof item[2] === "string") {
          onFrame(item[1], item[2]);
        }
      }
    }
  }

  function parseBatchexecuteResponse(text) {
    var payload = null;
    forEachWrbFrame(text, function (rpcId, rawInner) {
      if (rpcId !== RPCID) return;
      var inner = null;
      try {
        inner = JSON.parse(rawInner);
      } catch (e2) {
        inner = null;
      }
      if (inner !== null && !(Array.isArray(inner) && inner.length === 0)) {
        payload = inner;
      }
    });
    return payload;
  }

  function parseResetTimestamp(ts) {
    if (!Array.isArray(ts) || !isFiniteNum(ts[0])) return null;
    var nanos = isFiniteNum(ts[1]) ? ts[1] : 0;
    return Math.round(ts[0] * 1000 + nanos / 1e6);
  }

  function parseUsage(payload) {
    if (!Array.isArray(payload) || payload.length < 2) return null;
    var list = payload[1];
    if (!Array.isArray(list) || !list.length) return null;
    var subscriptionTier =
      isFiniteNum(payload[0]) && SUBSCRIPTION_TIER_LABELS[payload[0]]
        ? SUBSCRIPTION_TIER_LABELS[payload[0]]
        : null;
    var useOverageAiCredits = payload[2] === true;
    var entries = [];
    for (var i = 0; i < list.length; i++) {
      var row = list[i];
      if (!Array.isArray(row) || row.length < 3) continue;
      var type = row[2];
      if (!isFiniteNum(type)) continue;

      var rawRemaining = row[0];
      var rawUsed = row[1];
      var rawTotal = row.length > 6 ? row[6] : null;
      var creditsValid =
        isFiniteNum(rawRemaining) &&
        isFiniteNum(rawTotal) &&
        rawTotal > 0 &&
        rawRemaining >= 0 &&
        rawRemaining <= rawTotal;
      var remainingCredits = creditsValid ? rawRemaining : null;
      var totalCredits = creditsValid ? rawTotal : null;
      var used;
      if (creditsValid) {
        used = clamp01((rawTotal - rawRemaining) / rawTotal);
      } else if (isFiniteNum(rawUsed)) {
        used = clamp01(rawUsed);
      } else {
        // 局部降级：单池缺比例时置 null（UI 显示「未知」），不整包丢弃也不静默兜底为 0%
        used = null;
      }

      var resetAtMs = null;
      var win = row[3];
      if (Array.isArray(win) && Array.isArray(win[0])) {
        resetAtMs = parseResetTimestamp(win[0]);
      }
      var auxMeta = row[5];
      if (resetAtMs === null && Array.isArray(auxMeta) && Array.isArray(auxMeta[0])) {
        resetAtMs = parseResetTimestamp(auxMeta[0]);
      }
      var subType =
        Array.isArray(auxMeta) && isFiniteNum(auxMeta[1]) ? auxMeta[1] : null;
      var isGxu = type === 1 || type === 2;

      entries.push({
        type: type,
        label: WINDOW_LABELS[type] || "配额 #" + type,
        used: used,
        resetAtMs: resetAtMs,
        remainingCredits: remainingCredits,
        totalCredits: totalCredits,
        isGxu: isGxu,
        subType: subType,
      });
    }
    if (!entries.length) return null;
    entries.sort(function (a, b) {
      return a.type - b.type;
    });
    return {
      entries: entries,
      subscriptionTier: subscriptionTier,
      useOverageAiCredits: useOverageAiCredits,
    };
  }

  function usageLevel(used) {
    if (!isFiniteNum(used)) return "unknown";
    if (used >= DANGER_AT) return "danger";
    if (used >= WARN_AT) return "warn";
    return "ok";
  }

  function computeBurnRateForecast(entry, recentBurns, elapsedRatio, now) {
    if (
      !entry ||
      !entry.isGxu ||
      !isFiniteNum(entry.remainingCredits) ||
      !isFiniteNum(entry.totalCredits) ||
      !(entry.totalCredits > 0) ||
      !Array.isArray(recentBurns) ||
      !recentBurns.length
    ) {
      return null;
    }
    var valid = [];
    for (var i = 0; i < recentBurns.length; i++) {
      if (isFiniteNum(recentBurns[i]) && recentBurns[i] > 0) {
        valid.push(recentBurns[i]);
      }
    }
    if (!valid.length) return null;
    var tail = valid.slice(-3);
    var effectiveTurnBurn;
    if (tail.length >= 3) {
      var sorted = tail.slice().sort(function (a, b) {
        return a - b;
      });
      effectiveTurnBurn = sorted[1];
    } else {
      var sum = 0;
      for (var j = 0; j < tail.length; j++) sum += tail[j];
      effectiveTurnBurn = sum / tail.length;
    }
    if (!(effectiveTurnBurn > 0)) return null;

    var targetRemainingAt90 = entry.totalCredits * (1 - DANGER_AT);
    var headroomTo90 = Math.max(0, entry.remainingCredits - targetRemainingAt90);
    var estimatedTurnsTo90 = Math.floor(headroomTo90 / effectiveTurnBurn);
    var resetRemainingMs = isFiniteNum(entry.resetAtMs)
      ? Math.max(0, entry.resetAtMs - now)
      : null;
    var alreadyAt90 = isFiniteNum(entry.used) && entry.used >= DANGER_AT;
    var willHit90BeforeReset = false;
    if (alreadyAt90) {
      willHit90BeforeReset = true;
    } else if (
      isFiniteNum(entry.used) &&
      isFiniteNum(elapsedRatio) &&
      elapsedRatio > 0 &&
      resetRemainingMs !== null &&
      resetRemainingMs > 0
    ) {
      if (entry.used / elapsedRatio >= DANGER_AT) {
        willHit90BeforeReset = true;
      }
    }
    return {
      effectiveTurnBurn: effectiveTurnBurn,
      sampleCount: tail.length,
      estimatedTurnsTo90: estimatedTurnsTo90,
      willHit90BeforeReset: willHit90BeforeReset,
      resetRemainingMs: resetRemainingMs,
    };
  }

  function computeUsageDiagnostics(prevState, usage, nowMs) {
    var now = nowMs === undefined ? Date.now() : nowMs;
    var prevPools =
      prevState && prevState.pools && typeof prevState.pools === "object"
        ? prevState.pools
        : {};
    var pools = {};
    var auxPools = [];
    var entries = usage && Array.isArray(usage.entries) ? usage.entries : [];
    var fiveHour = null;
    var weekly = null;

    for (var i = 0; i < entries.length; i++) {
      var entry = entries[i];
      if (!entry) continue;
      if (entry.type === 1) fiveHour = entry;
      else if (entry.type === 2) weekly = entry;

      var prev = prevPools[entry.type] || null;
      var currRem = isFiniteNum(entry.remainingCredits)
        ? entry.remainingCredits
        : null;
      var currTot = isFiniteNum(entry.totalCredits) ? entry.totalCredits : null;
      var currReset = isFiniteNum(entry.resetAtMs) ? entry.resetAtMs : null;

      var prevRecentBurns =
        prev && Array.isArray(prev.recentBurns) ? prev.recentBurns.slice(-3) : [];
      var recentBurns = prevRecentBurns;
      var lastTurnBurn = null;
      if (prev && currRem !== null && isFiniteNum(prev.remainingCredits)) {
        var crossedWindow =
          isFiniteNum(prev.resetAtMs) &&
          currReset !== null &&
          Math.abs(currReset - prev.resetAtMs) > TURN_BURN_RESET_JITTER_MS;
        if (crossedWindow || currRem > prev.remainingCredits) {
          lastTurnBurn = null;
          recentBurns = [];
        } else if (currRem < prev.remainingCredits) {
          lastTurnBurn = prev.remainingCredits - currRem;
          recentBurns = prevRecentBurns.concat([lastTurnBurn]).slice(-3);
        } else if (isFiniteNum(prev.lastTurnBurn) && prev.lastTurnBurn > 0) {
          lastTurnBurn = prev.lastTurnBurn;
        }
      }

      var elapsedRatio = null;
      var durMs = entry.isGxu ? WINDOW_DURATION_MS[entry.type] : 0;
      if (durMs > 0 && currReset !== null) {
        elapsedRatio = clamp01(1 - (currReset - now) / durMs);
      }

      var hasDeduction =
        (isFiniteNum(entry.used) && entry.used > 0) ||
        (currRem !== null && currTot !== null && currRem < currTot);
      var isZeroUsage = !hasDeduction;
      var burnRateForecast = computeBurnRateForecast(
        entry,
        recentBurns,
        elapsedRatio,
        now
      );

      var poolDiag = {
        type: entry.type,
        label: entry.label,
        isGxu: !!entry.isGxu,
        remainingCredits: currRem,
        totalCredits: currTot,
        used: entry.used,
        resetAtMs: currReset,
        subType: entry.subType != null ? entry.subType : null,
        lastTurnBurn: lastTurnBurn,
        recentBurns: recentBurns,
        burnRateForecast: burnRateForecast,
        elapsedRatio: elapsedRatio,
        isZeroUsage: isZeroUsage,
        hasDeduction: hasDeduction,
      };
      pools[entry.type] = poolDiag;
      if (!entry.isGxu) {
        auxPools.push(poolDiag);
      }
    }

    var equivalentFiveHourWindows = null;
    if (
      weekly &&
      fiveHour &&
      isFiniteNum(weekly.remainingCredits) &&
      isFiniteNum(fiveHour.totalCredits) &&
      fiveHour.totalCredits > 0
    ) {
      equivalentFiveHourWindows =
        weekly.remainingCredits / fiveHour.totalCredits;
    }

    var anyDeduction = false;
    for (var a = 0; a < auxPools.length; a++) {
      if (auxPools[a].hasDeduction) {
        anyDeduction = true;
        break;
      }
    }

    var primaryForecast =
      (pools[1] && pools[1].burnRateForecast) ||
      (pools[2] && pools[2].burnRateForecast) ||
      null;

    return {
      pools: pools,
      equivalentFiveHourWindows: equivalentFiveHourWindows,
      burnRateForecast: primaryForecast,
      auxPools: auxPools,
      auxSummary: {
        count: auxPools.length,
        anyDeduction: anyDeduction,
        allZero: auxPools.length > 0 ? !anyDeduction : true,
      },
    };
  }

  function buildRequestUrl(o) {
    var au = String(o.authuser);
    var rpcid = o.rpcid || RPCID;
    var sourcePath = o.sourcePath || "/u/" + au + "/usage";
    return (
      "/u/" +
      au +
      "/_/BardChatUi/data/batchexecute?rpcids=" +
      rpcid +
      "&source-path=" +
      encodeURIComponent(sourcePath) +
      "&bl=" +
      encodeURIComponent(o.bl || "") +
      "&f.sid=" +
      encodeURIComponent(o.fSid || "") +
      "&hl=" +
      (o.hl || "en") +
      "&_reqid=" +
      o.reqid +
      "&rt=c"
    );
  }

  function buildRequestBody(o) {
    var fReq = JSON.stringify([[[o.rpcid, o.args, null, "generic"]]]);
    return (
      "f.req=" +
      encodeURIComponent(fReq) +
      "&at=" +
      encodeURIComponent(o.at) +
      "&"
    );
  }

  // -------------------------------------------------------------------------
  // High Thinking Lock：零依赖 Base64 / Protobuf 与出站请求改写内核
  // -------------------------------------------------------------------------

  var B64_STD =
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  var B64_URL =
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
  var B64_DECODE = (function () {
    var map = new Int16Array(128);
    for (var i = 0; i < 128; i++) map[i] = -1;
    for (var j = 0; j < 64; j++) {
      map[B64_STD.charCodeAt(j)] = j;
      map[B64_URL.charCodeAt(j)] = j;
    }
    return map;
  })();

  function decodeBase64(str) {
    if (typeof str !== "string" || !str) return null;
    var s = str.replace(/\s+/g, "");
    if (!s) return null;
    var pad = 0;
    if (s.charAt(s.length - 1) === "=") {
      pad++;
      if (s.length >= 2 && s.charAt(s.length - 2) === "=") pad++;
    }
    var bodyLen = s.length - pad;
    if (pad > 0 && s.length % 4 !== 0) return null;
    if (bodyLen % 4 === 1) return null;
    var outLen = Math.floor((bodyLen * 3) / 4);
    var out = new Uint8Array(outLen);
    var outIdx = 0;
    var acc = 0;
    var bits = 0;
    for (var i = 0; i < bodyLen; i++) {
      var code = s.charCodeAt(i);
      if (code >= 128) return null;
      var v = B64_DECODE[code];
      if (v < 0) return null;
      acc = (acc << 6) | v;
      bits += 6;
      if (bits >= 8) {
        bits -= 8;
        out[outIdx++] = (acc >>> bits) & 0xff;
      }
    }
    return out;
  }

  function encodeBase64(bytes, urlSafe, noPad) {
    var alpha = urlSafe ? B64_URL : B64_STD;
    var out = "";
    var len = bytes.length;
    for (var i = 0; i < len; i += 3) {
      var b0 = bytes[i];
      var b1 = i + 1 < len ? bytes[i + 1] : 0;
      var b2 = i + 2 < len ? bytes[i + 2] : 0;
      var triple = (b0 << 16) | (b1 << 8) | b2;
      out += alpha.charAt((triple >>> 18) & 63);
      out += alpha.charAt((triple >>> 12) & 63);
      out += i + 1 < len ? alpha.charAt((triple >>> 6) & 63) : noPad ? "" : "=";
      out += i + 2 < len ? alpha.charAt(triple & 63) : noPad ? "" : "=";
    }
    return out;
  }

  var MAX_SAFE_BIGINT = BigInt(Number.MAX_SAFE_INTEGER);

  function isForbiddenTargetLevel(level) {
    return level === FORBIDDEN_TARGET_LEVEL || (typeof level === "bigint" && level === BigInt(FORBIDDEN_TARGET_LEVEL));
  }

  function resolveAllowedModes(opts) {
    if (opts && Array.isArray(opts.allowedModes)) {
      var custom = [];
      for (var i = 0; i < opts.allowedModes.length; i++) {
        var m = opts.allowedModes[i];
        if (typeof m === "number" && isFinite(m) && custom.indexOf(m) === -1) {
          custom.push(m);
        }
      }
      return custom;
    }
    var modes = DEFAULT_ALLOWED_MODES.slice();
    if (opts && opts.includeDailyMode === true && modes.indexOf(DAILY_MODEL_MODE) === -1) {
      modes.push(DAILY_MODEL_MODE);
    }
    return modes;
  }

  function isAllowedMode(mode, allowedModes) {
    if (!Array.isArray(allowedModes)) return mode === 3 || mode === 8;
    for (var i = 0; i < allowedModes.length; i++) {
      if (allowedModes[i] === mode) return true;
    }
    return false;
  }

  function readVarint(bytes, offset) {
    var val = BigInt(0);
    var shift = BigInt(0);
    var pos = offset;
    for (var count = 0; count < 10; count++) {
      if (pos >= bytes.length) return null;
      var b = bytes[pos++];
      if (count === 9 && b > 1) return null;
      val |= BigInt(b & 0x7f) << shift;
      if ((b & 0x80) === 0) {
        var outVal = val <= MAX_SAFE_BIGINT ? Number(val) : val;
        return { value: outVal, rawBigInt: val, nextOffset: pos };
      }
      shift += BigInt(7);
    }
    return null;
  }

  function encodeVarint(n) {
    var v;
    if (typeof n === "bigint") {
      v = n;
    } else if (typeof n === "number" && Number.isSafeInteger(n) && n >= 0) {
      v = BigInt(n);
    } else {
      throw new Error("invalid varint");
    }
    if (v < BigInt(0)) throw new Error("negative varint");
    var out = [];
    var step = BigInt(128);
    var mask = BigInt(0x7f);
    var seven = BigInt(7);
    while (v >= step) {
      out.push(Number(v & mask) | 0x80);
      v >>= seven;
    }
    out.push(Number(v & mask));
    return new Uint8Array(out);
  }

  function concatUint8(chunks) {
    var total = 0;
    for (var i = 0; i < chunks.length; i++) total += chunks[i].length;
    var out = new Uint8Array(total);
    var pos = 0;
    for (var j = 0; j < chunks.length; j++) {
      out.set(chunks[j], pos);
      pos += chunks[j].length;
    }
    return out;
  }

  function parseProtoFields(bytes, budget) {
    var fields = [];
    var pos = 0;
    var maxFieldBig = BigInt(PROTO_MAX_FIELD);
    var oneBig = BigInt(1);
    var threeBig = BigInt(3);
    var sevenBig = BigInt(7);
    var zeroBig = BigInt(0);
    var b = budget || { totalFields: 0, exceeded: false };

    while (pos < bytes.length) {
      if (fields.length >= PROTO_MAX_FIELDS) {
        b.exceeded = true;
        return null;
      }
      b.totalFields += 1;
      if (b.totalFields > PROTO_MAX_TOTAL_FIELDS) {
        b.exceeded = true;
        return null;
      }
      var start = pos;
      var tagRes = readVarint(bytes, pos);
      if (!tagRes) return null;
      pos = tagRes.nextOffset;
      var tagBig = tagRes.rawBigInt;
      var wireType = Number(tagBig & sevenBig);
      var fieldNumBig = tagBig >> threeBig;
      if (fieldNumBig < oneBig || fieldNumBig > maxFieldBig) {
        b.exceeded = true;
        return null;
      }
      var fieldNum = Number(fieldNumBig);

      if (wireType === 0) {
        var valStart = pos;
        var valRes = readVarint(bytes, pos);
        if (!valRes) return null;
        pos = valRes.nextOffset;
        fields.push({
          fieldNum: fieldNum,
          wireType: 0,
          start: start,
          end: pos,
          valueStart: valStart,
          valueEnd: pos,
          value: valRes.value,
        });
      } else if (wireType === 1) {
        if (pos + 8 > bytes.length) return null;
        pos += 8;
        fields.push({ fieldNum: fieldNum, wireType: 1, start: start, end: pos });
      } else if (wireType === 2) {
        var lenRes = readVarint(bytes, pos);
        if (!lenRes) return null;
        pos = lenRes.nextOffset;
        var lenBig = lenRes.rawBigInt;
        var remaining = bytes.length - pos;
        if (lenBig < zeroBig || lenBig > BigInt(remaining)) return null;
        var lenNum = Number(lenBig);
        var dataStart = pos;
        var dataEnd = pos + lenNum;
        pos = dataEnd;
        fields.push({
          fieldNum: fieldNum,
          wireType: 2,
          start: start,
          end: pos,
          dataStart: dataStart,
          dataEnd: dataEnd,
        });
      } else if (wireType === 5) {
        if (pos + 4 > bytes.length) return null;
        pos += 4;
        fields.push({ fieldNum: fieldNum, wireType: 5, start: start, end: pos });
      } else {
        return null;
      }
    }
    return fields;
  }

  function rewriteProtoVarintAtPath(bytes, rule, pathOffset, budget) {
    if (!rule || isForbiddenTargetLevel(rule.targetValue)) {
      return { bytes: bytes, changed: false, matched: false, skippedMode: false };
    }
    var depth = pathOffset || 0;
    var b = budget || { totalFields: 0, exceeded: false };
    if (depth > PROTO_MAX_DEPTH) {
      b.exceeded = true;
      return null;
    }
    var fields = parseProtoFields(bytes, b);
    if (!fields) return null;

    if (depth >= rule.path.length) {
      var hasGuard = false;
      var guardMatches = false;
      var matchedMode = null;
      var targetHit = false;
      var hasCompanionField = false;
      var guardValues = Array.isArray(rule.guardValues)
        ? rule.guardValues
        : rule.guardValue != null
        ? [rule.guardValue]
        : null;
      var i;
      for (i = 0; i < fields.length; i++) {
        var f = fields[i];
        if (f.wireType === 0 && f.fieldNum === rule.guardField) {
          hasGuard = true;
          if (guardValues && isAllowedMode(f.value, guardValues)) {
            guardMatches = true;
            matchedMode = f.value;
          }
        }
        if (f.wireType === 0 && f.fieldNum === rule.targetField) {
          targetHit = true;
        }
        if (
          rule.companionField != null &&
          f.wireType === 0 &&
          f.fieldNum === rule.companionField
        ) {
          hasCompanionField = true;
        }
      }
      if (!targetHit) {
        return { bytes: bytes, changed: false, matched: false, skippedMode: false };
      }
      if (rule.requireGuard && !guardMatches) {
        return {
          bytes: bytes,
          changed: false,
          matched: false,
          skippedMode: hasGuard,
        };
      }
      if (!rule.requireGuard && hasGuard && !guardMatches) {
        return {
          bytes: bytes,
          changed: false,
          matched: false,
          skippedMode: true,
        };
      }

      var chunks = [];
      var cursor = 0;
      var changed = false;
      var newValBytes = encodeVarint(rule.targetValue);
      // 伴随字段 1.8.5.1.97 仅在原消息已含字段 97 时随 targetLevel >= 2 改写，绝不盲目注入新字段
      var allowCompanion =
        rule.companionField != null &&
        rule.companionValue != null &&
        hasCompanionField;
      var newCompBytes = allowCompanion ? encodeVarint(rule.companionValue) : null;
      for (i = 0; i < fields.length; i++) {
        var tf = fields[i];
        if (
          tf.wireType === 0 &&
          tf.fieldNum === rule.targetField &&
          tf.value !== rule.targetValue
        ) {
          chunks.push(bytes.subarray(cursor, tf.valueStart));
          chunks.push(newValBytes);
          cursor = tf.valueEnd;
          changed = true;
        } else if (
          allowCompanion &&
          tf.wireType === 0 &&
          tf.fieldNum === rule.companionField &&
          tf.value !== rule.companionValue
        ) {
          chunks.push(bytes.subarray(cursor, tf.valueStart));
          chunks.push(newCompBytes);
          cursor = tf.valueEnd;
          changed = true;
        }
      }
      if (!changed) {
        return {
          bytes: bytes,
          changed: false,
          matched: true,
          matchedMode: matchedMode,
          skippedMode: false,
        };
      }
      chunks.push(bytes.subarray(cursor));
      return {
        bytes: concatUint8(chunks),
        changed: true,
        matched: true,
        matchedMode: matchedMode,
        skippedMode: false,
      };
    }

    var wantField = rule.path[depth];
    var outChunks = [];
    var outCursor = 0;
    var anyChanged = false;
    var anyMatched = false;
    var anySkippedMode = false;
    var foundMode = null;
    for (var k = 0; k < fields.length; k++) {
      var mf = fields[k];
      if (mf.wireType === 2 && mf.fieldNum === wantField) {
        var sub = bytes.subarray(mf.dataStart, mf.dataEnd);
        var subRes = rewriteProtoVarintAtPath(sub, rule, depth + 1, b);
        if (!subRes || b.exceeded) return null;
        if (subRes && subRes.skippedMode) {
          anySkippedMode = true;
        }
        if (subRes && subRes.matched) {
          anyMatched = true;
          if (subRes.matchedMode != null) foundMode = subRes.matchedMode;
        }
        if (subRes && subRes.changed) {
          outChunks.push(bytes.subarray(outCursor, mf.start));
          outChunks.push(encodeVarint((BigInt(wantField) << BigInt(3)) | BigInt(2)));
          outChunks.push(encodeVarint(subRes.bytes.length));
          outChunks.push(subRes.bytes);
          outCursor = mf.end;
          anyChanged = true;
        }
      }
    }
    if (!anyChanged) {
      return {
        bytes: bytes,
        changed: false,
        matched: anyMatched,
        matchedMode: foundMode,
        skippedMode: anySkippedMode,
      };
    }
    outChunks.push(bytes.subarray(outCursor));
    return {
      bytes: concatUint8(outChunks),
      changed: true,
      matched: true,
      matchedMode: foundMode,
      skippedMode: false,
    };
  }

  function rewriteProtoBase64(b64, rule) {
    if (!rule || isForbiddenTargetLevel(rule.targetValue)) return null;
    var bytes = decodeBase64(b64);
    if (!bytes) return null;
    var budget = { totalFields: 0, exceeded: false };
    var res = rewriteProtoVarintAtPath(bytes, rule, 0, budget);
    if (!res || budget.exceeded) return null;
    if (!res.changed) {
      return {
        value: b64,
        changed: false,
        matched: !!res.matched,
        matchedMode: res.matchedMode != null ? res.matchedMode : null,
        skippedMode: !!res.skippedMode,
      };
    }
    var urlSafe = b64.indexOf("-") !== -1 || b64.indexOf("_") !== -1;
    var noPad = urlSafe && b64.indexOf("=") === -1;
    return {
      value: encodeBase64(res.bytes, urlSafe, noPad),
      changed: true,
      matched: true,
      matchedMode: res.matchedMode != null ? res.matchedMode : null,
      skippedMode: false,
    };
  }

  function rewriteProcessSessionUrl(url, targetLevel, allowedModes) {
    if (isForbiddenTargetLevel(targetLevel)) {
      return { url: url, changed: false, matched: false, matchedMode: null, skippedMode: false };
    }
    var qIdx = url.indexOf("?");
    if (qIdx < 0) return { url: url, changed: false, matched: false, matchedMode: null, skippedMode: false };
    var hashIdx = url.indexOf("#", qIdx);
    var query = hashIdx >= 0 ? url.slice(qIdx + 1, hashIdx) : url.slice(qIdx + 1);
    var suffix = hashIdx >= 0 ? url.slice(hashIdx) : "";
    var parts = query.split("&");
    var changed = false;
    var matched = false;
    var skippedMode = false;
    var matchedMode = null;

    for (var i = 0; i < parts.length; i++) {
      var eq = parts[i].indexOf("=");
      if (eq < 0) continue;
      var rawKey = parts[i].slice(0, eq);
      var keyLower = rawKey.toLowerCase();
      if (keyLower !== "%24httpheaders" && keyLower !== "$httpheaders") continue;

      var rawVal = parts[i].slice(eq + 1);
      var decoded;
      try {
        decoded = decodeURIComponent(rawVal);
      } catch (e) {
        return { url: url, changed: false, matched: false, matchedMode: null, skippedMode: false };
      }

      var lineRe = /(^|\r?\n)(x-goog-ext-525001261-bin\s*:\s*)([^\r\n]+)/i;
      var m = lineRe.exec(decoded);
      if (!m) continue;

      var origB64 = m[3].trim();
      var protoRes = rewriteProtoBase64(origB64, {
        path: [],
        guardField: 15,
        guardValues: allowedModes || DEFAULT_ALLOWED_MODES,
        requireGuard: false,
        targetField: 16,
        targetValue: targetLevel,
      });
      if (protoRes && protoRes.skippedMode) {
        skippedMode = true;
      }
      if (protoRes && protoRes.matched) {
        matched = true;
        if (protoRes.matchedMode != null) matchedMode = protoRes.matchedMode;
      }
      if (protoRes && protoRes.changed) {
        var newDecoded =
          decoded.slice(0, m.index) +
          m[1] +
          m[2] +
          protoRes.value +
          decoded.slice(m.index + m[0].length);
        parts[i] = rawKey + "=" + encodeURIComponent(newDecoded);
        changed = true;
      }
    }

    if (!changed) {
      return {
        url: url,
        changed: false,
        matched: matched,
        matchedMode: matchedMode,
        skippedMode: skippedMode,
      };
    }
    return {
      url: url.slice(0, qIdx + 1) + parts.join("&") + suffix,
      changed: true,
      matched: matched,
      matchedMode: matchedMode,
      skippedMode: false,
    };
  }

  function rewriteProcessSessionBody(body, enabled, targetLevel, allowedModes) {
    if (typeof body !== "string" || !body) {
      return {
        body: body,
        changed: false,
        triggerUsageRefresh: false,
        turnEvent: null,
        matched: false,
        matchedMode: null,
        skippedMode: false,
        hasNonEndData: false,
      };
    }
    var parts = body.split("&");
    var changed = false;
    var triggerUsageRefresh = false;
    var hasStart = false;
    var hasEnd = false;
    var matched = false;
    var skippedMode = false;
    var matchedMode = null;
    var forbidden = isForbiddenTargetLevel(targetLevel);

    for (var i = 0; i < parts.length; i++) {
      var eq = parts[i].indexOf("=");
      if (eq < 0) continue;
      var key = parts[i].slice(0, eq);
      if (!/^req\d+___data__$/.test(key)) continue;

      var rawVal = parts[i].slice(eq + 1);
      var decoded;
      try {
        decoded = decodeURIComponent(rawVal);
      } catch (e) {
        continue;
      }

      if (decoded === END_PACKET_B64) {
        triggerUsageRefresh = true;
        hasEnd = true;
        continue;
      }

      hasStart = true;
      if (!enabled || forbidden) continue;

      var protoRes = rewriteProtoBase64(decoded, {
        path: [1, 8, 5, 1],
        guardField: 80,
        guardValues: allowedModes || DEFAULT_ALLOWED_MODES,
        requireGuard: true,
        targetField: 81,
        targetValue: targetLevel,
        companionField: targetLevel >= 2 ? 97 : null,
        companionValue: targetLevel >= 2 ? 1 : null,
      });
      if (protoRes && protoRes.skippedMode) {
        skippedMode = true;
      }
      if (protoRes && protoRes.matched) {
        matched = true;
        if (protoRes.matchedMode != null) matchedMode = protoRes.matchedMode;
      }
      if (protoRes && protoRes.changed) {
        parts[i] = key + "=" + encodeURIComponent(protoRes.value);
        changed = true;
      }
    }

    return {
      body: changed ? parts.join("&") : body,
      changed: changed,
      triggerUsageRefresh: triggerUsageRefresh,
      turnEvent: hasEnd ? "end" : hasStart ? "start" : null,
      matched: matched,
      matchedMode: matchedMode,
      skippedMode: skippedMode,
      hasNonEndData: hasStart,
    };
  }

  var JSPB_HEADER_NAME = "x-goog-ext-525001261-jspb";

  function inspectAndRewriteJspbHeaderValue(val, targetLevel, allowedModes) {
    if (isForbiddenTargetLevel(targetLevel)) {
      return { value: null, status: "none", matchedMode: null };
    }
    if (typeof val !== "string" || !val) {
      return { value: null, status: "missed", matchedMode: null };
    }
    var arr;
    try {
      arr = JSON.parse(val);
    } catch (e) {
      return { value: null, status: "missed", matchedMode: null };
    }
    if (!Array.isArray(arr) || arr.length <= 15) {
      return { value: null, status: "missed", matchedMode: null };
    }
    var mode = arr[14];
    if (!isAllowedMode(mode, allowedModes || DEFAULT_ALLOWED_MODES)) {
      return { value: null, status: "none", matchedMode: null };
    }
    if (arr[15] === targetLevel) {
      return { value: null, status: "matched", matchedMode: mode };
    }
    var next = arr.slice();
    next[15] = targetLevel;
    return { value: JSON.stringify(next), status: "matched", matchedMode: mode };
  }

  function rewriteBatchexecuteHeaders(headers, targetLevel, allowedModes) {
    if (isForbiddenTargetLevel(targetLevel) || !headers || typeof headers !== "object") {
      return { headers: headers, changed: false, matchStatus: "none", matchedMode: null };
    }
    var matchStatus = "none";
    var matchedMode = null;
    if (Array.isArray(headers)) {
      var arrChanged = false;
      var arrCopy = headers.slice();
      for (var a = 0; a < arrCopy.length; a++) {
        var pair = arrCopy[a];
        if (
          Array.isArray(pair) &&
          typeof pair[0] === "string" &&
          pair[0].toLowerCase() === JSPB_HEADER_NAME
        ) {
          var resA = inspectAndRewriteJspbHeaderValue(String(pair[1]), targetLevel, allowedModes);
          if (resA.status === "matched") {
            matchStatus = "matched";
            if (resA.matchedMode != null) matchedMode = resA.matchedMode;
          } else if (resA.status === "missed" && matchStatus === "none") {
            matchStatus = "missed";
          }
          if (resA.value !== null) {
            arrCopy[a] = [pair[0], resA.value];
            arrChanged = true;
          }
        }
      }
      return {
        headers: arrChanged ? arrCopy : headers,
        changed: arrChanged,
        matchStatus: matchStatus,
        matchedMode: matchedMode,
      };
    }
    var keys = Object.keys(headers);
    var changed = false;
    var copy = null;
    for (var i = 0; i < keys.length; i++) {
      var k = keys[i];
      if (k.toLowerCase() === JSPB_HEADER_NAME) {
        var resK = inspectAndRewriteJspbHeaderValue(String(headers[k]), targetLevel, allowedModes);
        if (resK.status === "matched") {
          matchStatus = "matched";
          if (resK.matchedMode != null) matchedMode = resK.matchedMode;
        } else if (resK.status === "missed" && matchStatus === "none") {
          matchStatus = "missed";
        }
        if (resK.value !== null) {
          if (!copy) copy = Object.assign({}, headers);
          copy[k] = resK.value;
          changed = true;
        }
      }
    }
    return {
      headers: changed ? copy : headers,
      changed: changed,
      matchStatus: matchStatus,
      matchedMode: matchedMode,
    };
  }

  function rewriteBatchexecuteBody(body, targetLevel) {
    if (isForbiddenTargetLevel(targetLevel) || typeof body !== "string" || !body) {
      return { body: body, changed: false, l5MatchStatus: "none" };
    }
    var parts = body.split("&");
    var changed = false;
    var sawL5adhe = false;
    var matchedL5adhe = false;

    for (var i = 0; i < parts.length; i++) {
      var eq = parts[i].indexOf("=");
      if (eq < 0) continue;
      if (parts[i].slice(0, eq) !== "f.req") continue;

      var rawVal = parts[i].slice(eq + 1);
      var outer = null;
      try {
        outer = JSON.parse(decodeURIComponent(rawVal));
      } catch (e1) {
        try {
          outer = JSON.parse(decodeURIComponent(rawVal.replace(/\+/g, " ")));
        } catch (e2) {
          continue;
        }
      }
      if (!Array.isArray(outer)) continue;

      var fReqChanged = false;
      for (var g = 0; g < outer.length; g++) {
        var group = outer[g];
        if (!Array.isArray(group)) continue;
        for (var j = 0; j < group.length; j++) {
          var item = group[j];
          if (
            !Array.isArray(item) ||
            item[0] !== PREF_RPCID ||
            typeof item[1] !== "string"
          ) {
            continue;
          }
          sawL5adhe = true;
          var inner;
          try {
            inner = JSON.parse(item[1]);
          } catch (e3) {
            continue;
          }
          if (
            !Array.isArray(inner) ||
            inner.length < 3 ||
            !Array.isArray(inner[0]) ||
            !Array.isArray(inner[2]) ||
            inner[0].length < 265 ||
            inner[2].indexOf(265) === -1
          ) {
            continue;
          }
          matchedL5adhe = true;
          if (inner[0][264] !== targetLevel) {
            inner[0][264] = targetLevel;
            item[1] = JSON.stringify(inner);
            fReqChanged = true;
          }
        }
      }

      if (fReqChanged) {
        parts[i] = "f.req=" + encodeURIComponent(JSON.stringify(outer));
        changed = true;
      }
    }

    return {
      body: changed ? parts.join("&") : body,
      changed: changed,
      l5MatchStatus: sawL5adhe ? (matchedL5adhe ? "matched" : "missed") : "none",
    };
  }

  function rewritePlayLogBody(body, targetLevel) {
    if (
      isForbiddenTargetLevel(targetLevel) ||
      typeof body !== "string" ||
      targetLevel < 2 ||
      body.indexOf("requested_thinking_level") === -1 ||
      body.indexOf("THINKING_LEVEL_STANDARD") === -1
    ) {
      return { body: body, changed: false };
    }
    var next = body.replace(
      /THINKING_LEVEL_STANDARD/g,
      "THINKING_LEVEL_EXTENDED"
    );
    return { body: next, changed: next !== body };
  }

  function rewriteOutboundRequest(req, opts) {
    var url = req && typeof req.url === "string" ? req.url : req ? req.url : "";
    var headers = req ? req.headers : undefined;
    var body = req ? req.body : undefined;
    var result = {
      url: url,
      headers: headers,
      body: body,
      changed: false,
      triggerUsageRefresh: false,
      turnEvent: null,
      highLockMatch: "none",
      matchedMode: null,
      linkMatches: {
        processSession: "none",
        batchexecute: "none",
        L5adhe: "none",
      },
    };

    if (typeof url !== "string" || !url) return result;

    var o = opts || {};
    var enabled = o.enabled !== undefined ? !!o.enabled : true;
    var skipUrl = o.skipUrl === true;
    var rawTarget = o.targetLevel;
    var forbidden = isForbiddenTargetLevel(rawTarget);
    var targetLevel = forbidden
      ? FORBIDDEN_TARGET_LEVEL
      : typeof rawTarget === "number" && isFinite(rawTarget)
      ? rawTarget
      : DEFAULT_TARGET_LEVEL;
    var allowedModes = resolveAllowedModes(o);

    try {
      if (url.indexOf(PROCESS_SESSION_MARKER) !== -1) {
        var urlMatched = false;
        var urlSkippedMode = false;
        if (enabled && !skipUrl && !forbidden) {
          var urlRes = rewriteProcessSessionUrl(url, targetLevel, allowedModes);
          if (urlRes.matched) {
            urlMatched = true;
            if (urlRes.matchedMode != null) result.matchedMode = urlRes.matchedMode;
          }
          if (urlRes.skippedMode) {
            urlSkippedMode = true;
          }
          if (urlRes.changed) {
            result.url = urlRes.url;
            result.changed = true;
          }
        }
        var bodyMatched = false;
        var bodySkippedMode = false;
        var hasNonEndData = false;
        if (typeof body === "string" && body) {
          var bodyRes = rewriteProcessSessionBody(body, enabled, targetLevel, allowedModes);
          if (bodyRes.triggerUsageRefresh) {
            result.triggerUsageRefresh = true;
          }
          if (bodyRes.turnEvent) {
            result.turnEvent = bodyRes.turnEvent;
          }
          if (bodyRes.matched) {
            bodyMatched = true;
            if (bodyRes.matchedMode != null) result.matchedMode = bodyRes.matchedMode;
          }
          if (bodyRes.skippedMode) {
            bodySkippedMode = true;
          }
          if (bodyRes.hasNonEndData) {
            hasNonEndData = true;
          }
          if (bodyRes.changed) {
            result.body = bodyRes.body;
            result.changed = true;
          }
        }
        if (enabled && !forbidden) {
          if (urlMatched || bodyMatched) {
            result.highLockMatch = "matched";
            result.linkMatches.processSession = "matched";
          } else if (hasNonEndData && !bodySkippedMode && !urlSkippedMode) {
            result.highLockMatch = "missed";
            result.linkMatches.processSession = "missed";
          }
        }
      } else if (enabled && !forbidden && url.indexOf(BATCHEXECUTE_MARKER) !== -1) {
        if (headers && typeof headers === "object") {
          var hdrRes = rewriteBatchexecuteHeaders(headers, targetLevel, allowedModes);
          result.linkMatches.batchexecute = hdrRes.matchStatus;
          if (hdrRes.matchedMode != null) result.matchedMode = hdrRes.matchedMode;
          if (hdrRes.changed) {
            result.headers = hdrRes.headers;
            result.changed = true;
          }
        }
        if (typeof body === "string" && body) {
          var prefRes = rewriteBatchexecuteBody(body, targetLevel);
          result.linkMatches.L5adhe = prefRes.l5MatchStatus;
          if (prefRes.changed) {
            result.body = prefRes.body;
            result.changed = true;
          }
        }
      } else if (enabled && !forbidden && url.indexOf(PLAY_LOG_MARKER) !== -1) {
        if (typeof body === "string" && body) {
          var logRes = rewritePlayLogBody(body, targetLevel);
          if (logRes.changed) {
            result.body = logRes.body;
            result.changed = true;
          }
        }
      }
    } catch (e) {
      return {
        url: url,
        headers: headers,
        body: body,
        changed: false,
        triggerUsageRefresh: result.triggerUsageRefresh,
        turnEvent: result.turnEvent,
        highLockMatch: "none",
        matchedMode: null,
        linkMatches: {
          processSession: "none",
          batchexecute: "none",
          L5adhe: "none",
        },
      };
    }

    return result;
  }

  // -------------------------------------------------------------------------
  // Consent Auto-Approve：Consent Card 识别、区域隔离与冷却退避纯决策引擎
  // -------------------------------------------------------------------------

  var CONSENT_NODE_BUDGET = 16000;
  var CONSENT_MAX_CONTAINER_LEVELS = 8;
  var CONSENT_MAX_CONTAINER_BUTTONS = 8;
  var CONSENT_SHORT_COOLDOWN_MS = 1500;
  var CONSENT_STREAK_WINDOW_MS = 6000;
  var CONSENT_LONG_BACKOFF_MS = 60000;
  var CONSENT_PRUNE_AGE_MS = 65000;
  var CONSENT_SUMMARY_BREAKER_THRESHOLD = 3;

  var CONSENT_PRUNED_TAGS = {
    SCRIPT: 1,
    STYLE: 1,
    SVG: 1,
    NOSCRIPT: 1,
    CODE: 1,
    PRE: 1,
    NAV: 1,
    ASIDE: 1,
    HEADER: 1,
    TEXTAREA: 1,
    INPUT: 1,
  };

  var CONSENT_EXCLUDED_ROLES = {
    checkbox: 1,
    radio: 1,
    switch: 1,
    menuitemcheckbox: 1,
    menuitemradio: 1,
    menu: 1,
    menubar: 1,
    menuitem: 1,
    textbox: 1,
    searchbox: 1,
    combobox: 1,
    listbox: 1,
    option: 1,
    slider: 1,
    spinbutton: 1,
    tab: 1,
    tablist: 1,
    tree: 1,
    treeitem: 1,
    gridcell: 1,
    link: 1,
  };

  var CONSENT_ALWAYS_LABELS = ["始终允许", "always allow", "allow always"];
  var CONSENT_ONCE_LABELS = ["允许一次", "仅允许一次", "允许", "allow once", "allow"];
  var CONSENT_CANCEL_LABELS = ["取消", "拒绝", "不允许", "跳过", "cancel", "deny", "don't allow", "skip"];
  var CONSENT_SUFFIX_RE = /^\s*(?:[,，].*|\([^)]*\)|（[^）]*）)$/;

  var consentContainerIds = typeof WeakMap !== "undefined" ? new WeakMap() : null;
  var nextConsentContainerId = 0;

  function consentTagOf(node) {
    try {
      return node && node.tagName ? String(node.tagName).toUpperCase() : "";
    } catch (e) {
      return "";
    }
  }

  function consentGetAttr(node, name) {
    try {
      if (node && typeof node.getAttribute === "function") {
        var v = node.getAttribute(name);
        return v == null ? null : String(v);
      }
    } catch (e) {
      /* ignore */
    }
    return null;
  }

  function consentHasAttr(node, name) {
    try {
      if (node && typeof node.hasAttribute === "function") {
        return !!node.hasAttribute(name);
      }
    } catch (e) {
      /* ignore */
    }
    return consentGetAttr(node, name) !== null;
  }

  function consentLowerAttr(node, name) {
    var v = consentGetAttr(node, name);
    return v ? v.trim().toLowerCase() : "";
  }

  function consentIsShadowRoot(node) {
    if (!node) return false;
    try {
      if (node.nodeType === 11 && node.host) return true;
      if (node.host) {
        var tag = consentTagOf(node);
        if (!tag || tag === "SHADOW-ROOT") return true;
      }
    } catch (e) {
      /* ignore */
    }
    return false;
  }

  function consentParentOf(node) {
    if (!node) return null;
    try {
      return node.parentNode || node.host || null;
    } catch (e) {
      return null;
    }
  }

  function isConsentNodeHiddenFast(node) {
    if (!node || consentIsShadowRoot(node)) return false;
    try {
      if (node.hidden === true || consentHasAttr(node, "hidden")) return true;
      if (consentLowerAttr(node, "aria-hidden") === "true") return true;
      if (node.inert === true || consentHasAttr(node, "inert")) return true;
      if (node.style) {
        if (node.style.display === "none" || node.style.visibility === "hidden") {
          return true;
        }
      }
    } catch (e) {
      return true;
    }
    return false;
  }

  function isConsentNodeHiddenComputed(node) {
    if (isConsentNodeHiddenFast(node)) return true;
    if (!node || consentIsShadowRoot(node)) return false;
    if (typeof getComputedStyle === "function" && consentTagOf(node)) {
      try {
        var cs = getComputedStyle(node);
        if (cs && (cs.display === "none" || cs.visibility === "hidden")) {
          return true;
        }
      } catch (e) {
        /* ignore */
      }
    }
    return false;
  }

  function isConsentSubtreePruned(node, ignoreRoot) {
    if (!node) return true;
    if (ignoreRoot && node === ignoreRoot) return true;
    if (consentIsShadowRoot(node)) return false;
    try {
      var tag = consentTagOf(node);
      if (tag && CONSENT_PRUNED_TAGS[tag]) return true;
      var role = consentLowerAttr(node, "role");
      if (role === "navigation") return true;
      var ce = consentLowerAttr(node, "contenteditable");
      if (
        ce === "true" ||
        ce === "plaintext-only" ||
        (ce === "" && consentHasAttr(node, "contenteditable"))
      ) {
        return true;
      }
      return isConsentNodeHiddenFast(node);
    } catch (e) {
      return true;
    }
  }

  function isConsentNodeDisabled(node) {
    if (!node) return true;
    try {
      if (
        node.disabled === true ||
        consentHasAttr(node, "disabled") ||
        consentLowerAttr(node, "aria-disabled") === "true"
      ) {
        return true;
      }
      if (isConsentNodeHiddenComputed(node)) return true;
      var cur = consentParentOf(node);
      var steps = 0;
      while (cur && steps < 16) {
        if (!consentIsShadowRoot(cur)) {
          var tag = consentTagOf(cur);
          if (tag === "BODY" || tag === "HTML") break;
          if (
            tag === "FIELDSET" &&
            (cur.disabled === true || consentHasAttr(cur, "disabled"))
          ) {
            return true;
          }
          if (isConsentNodeHiddenComputed(cur)) return true;
          steps++;
        }
        cur = consentParentOf(cur);
      }
    } catch (e) {
      return true;
    }
    return false;
  }

  function isClickableConsentButton(node) {
    if (!node || consentIsShadowRoot(node)) return false;
    try {
      var role = consentLowerAttr(node, "role");
      if (role && CONSENT_EXCLUDED_ROLES[role]) return false;
      var tag = consentTagOf(node);
      return tag === "BUTTON" || role === "button";
    } catch (e) {
      return false;
    }
  }

  function collectCleanConsentText(node, depth) {
    if (!node || depth > 20) return "";
    try {
      if (node.nodeType === 3) {
        return node.nodeValue || node.textContent || "";
      }
      if (!consentIsShadowRoot(node)) {
        var tag = consentTagOf(node);
        if (
          tag === "SVG" ||
          tag === "MAT-ICON" ||
          tag === "SCRIPT" ||
          tag === "STYLE" ||
          tag === "NOSCRIPT"
        ) {
          return "";
        }
        if (depth > 0 && isConsentNodeHiddenFast(node)) return "";
      }
      var parts = [];
      var list =
        node.childNodes && node.childNodes.length > 0
          ? node.childNodes
          : node.children && node.children.length > 0
          ? node.children
          : null;
      if (list) {
        for (var i = 0; i < list.length; i++) {
          var chunk = collectCleanConsentText(list[i], depth + 1);
          if (chunk) parts.push(chunk);
        }
        if (node.shadowRoot) {
          var sChunk = collectCleanConsentText(node.shadowRoot, depth + 1);
          if (sChunk) parts.push(sChunk);
        }
        return parts.join(" ");
      }
      if (node.shadowRoot) {
        return collectCleanConsentText(node.shadowRoot, depth + 1);
      }
      return typeof node.textContent === "string" ? node.textContent : "";
    } catch (e) {
      return "";
    }
  }

  function extractConsentButtonTexts(node) {
    var out = [];
    try {
      var aria = consentGetAttr(node, "aria-label");
      if (aria) out.push(aria);
      var titleAttr = consentGetAttr(node, "title") || (typeof node.title === "string" ? node.title : "");
      if (titleAttr) out.push(titleAttr);
      var clean = collectCleanConsentText(node, 0);
      if (clean) out.push(clean);
      var fallback = typeof node.textContent === "string" ? node.textContent : "";
      if (fallback && fallback !== clean) out.push(fallback);
    } catch (e) {
      /* ignore */
    }
    return out;
  }

  function normalizeConsentText(raw) {
    if (typeof raw !== "string" || !raw) return "";
    return raw
      .replace(/[\u2018\u2019]/g, "'")
      .replace(/\s+/g, " ")
      .trim()
      .toLowerCase();
  }

  function hasResolvedHistoryMarker(texts) {
    for (var i = 0; i < texts.length; i++) {
      if (normalizeConsentText(texts[i]).indexOf(" · ") !== -1) return true;
    }
    return false;
  }

  function matchesConsentPhraseList(raw, phrases) {
    var norm = normalizeConsentText(raw);
    if (!norm || norm.length > 80 || norm.indexOf(" · ") !== -1) return false;
    for (var i = 0; i < phrases.length; i++) {
      var p = phrases[i];
      if (norm === p) return true;
      if (norm.indexOf(p) === 0) {
        var rest = norm.slice(p.length);
        if (CONSENT_SUFFIX_RE.test(rest)) return true;
      }
    }
    return false;
  }

  function matchConsentAllowMode(node) {
    var texts = extractConsentButtonTexts(node);
    if (hasResolvedHistoryMarker(texts)) return null;
    var i;
    for (i = 0; i < texts.length; i++) {
      if (matchesConsentPhraseList(texts[i], CONSENT_ALWAYS_LABELS)) return "always";
    }
    for (i = 0; i < texts.length; i++) {
      if (matchesConsentPhraseList(texts[i], CONSENT_ONCE_LABELS)) return "once";
    }
    return null;
  }

  function isConsentCancelButton(node) {
    if (!isClickableConsentButton(node) || isConsentNodeDisabled(node)) return false;
    var texts = extractConsentButtonTexts(node);
    if (hasResolvedHistoryMarker(texts)) return false;
    for (var i = 0; i < texts.length; i++) {
      if (matchesConsentPhraseList(texts[i], CONSENT_CANCEL_LABELS)) return true;
    }
    return false;
  }

  function promoteOuterAllowButton(el) {
    if (!el || consentTagOf(el) === "BUTTON") return el;
    var target = el;
    var cur = consentParentOf(el);
    var levels = 0;
    while (cur && levels < 3) {
      if (!consentIsShadowRoot(cur)) {
        levels++;
        if (
          consentTagOf(cur) === "BUTTON" &&
          isClickableConsentButton(cur) &&
          !isConsentNodeDisabled(cur)
        ) {
          target = cur;
        }
      }
      cur = consentParentOf(cur);
    }
    return target;
  }

  function inspectConsentContainer(container, ignoreRoot) {
    var buttonCount = 0;
    var hasCancel = false;
    var allowEntries = [];
    var seenButtons = typeof Set !== "undefined" ? new Set() : null;
    var seenAllow = typeof Set !== "undefined" ? new Set() : null;
    var visited = 0;

    function walk(node) {
      if (!node || visited >= 400 || buttonCount > CONSENT_MAX_CONTAINER_BUTTONS) return;
      visited++;
      if (node !== container && isConsentSubtreePruned(node, ignoreRoot)) return;

      if (
        node !== container &&
        isClickableConsentButton(node) &&
        !isConsentNodeDisabled(node)
      ) {
        var canonical = promoteOuterAllowButton(node);
        if (!seenButtons || !seenButtons.has(canonical)) {
          if (seenButtons) seenButtons.add(canonical);
          buttonCount++;
          if (buttonCount > CONSENT_MAX_CONTAINER_BUTTONS) return;
        }
        if (isConsentCancelButton(node)) {
          hasCancel = true;
          return;
        }
        var mode = matchConsentAllowMode(node);
        if (mode) {
          if (!seenAllow || !seenAllow.has(canonical)) {
            if (seenAllow) seenAllow.add(canonical);
            allowEntries.push({ button: canonical, mode: mode });
          }
          return;
        }
      }

      try {
        if (node.shadowRoot) {
          var sChildren = node.shadowRoot.children;
          if (sChildren) {
            for (var s = sChildren.length - 1; s >= 0; s--) {
              walk(sChildren[s]);
              if (buttonCount > CONSENT_MAX_CONTAINER_BUTTONS) return;
            }
          }
        }
        var kids = node.children;
        if (kids) {
          for (var i = kids.length - 1; i >= 0; i--) {
            walk(kids[i]);
            if (buttonCount > CONSENT_MAX_CONTAINER_BUTTONS) return;
          }
        }
      } catch (e) {
        /* ignore */
      }
    }

    walk(container);
    if (!hasCancel || buttonCount > CONSENT_MAX_CONTAINER_BUTTONS || !allowEntries.length) {
      return null;
    }
    return { container: container, allowEntries: allowEntries };
  }

  function findConsentCardContainer(allowBtn, root, ignoreRoot) {
    var cur = consentParentOf(allowBtn);
    var levels = 0;
    while (cur && levels < CONSENT_MAX_CONTAINER_LEVELS) {
      if (ignoreRoot && cur === ignoreRoot) return null;
      if (consentIsShadowRoot(cur)) {
        cur = consentParentOf(cur);
        continue;
      }
      var tag = consentTagOf(cur);
      var role = consentLowerAttr(cur, "role");
      if (
        tag === "BODY" ||
        tag === "HTML" ||
        tag === "MAIN" ||
        role === "main" ||
        role === "feed"
      ) {
        return null;
      }
      levels++;
      var inspected = inspectConsentContainer(cur, ignoreRoot);
      if (inspected) return inspected;
      if (tag === "FORM" || cur === root) return null;
      cur = consentParentOf(cur);
    }
    return null;
  }

  function getConsentContainerId(container) {
    if (!consentContainerIds || !container || typeof container !== "object") return 0;
    var id = consentContainerIds.get(container);
    if (!id) {
      id = ++nextConsentContainerId;
      consentContainerIds.set(container, id);
    }
    return id;
  }

  function summarizeConsentCard(container) {
    var raw = collectCleanConsentText(container, 0);
    return normalizeConsentText(raw).slice(0, 120);
  }

  function buildConsentDedupeKey(container) {
    var id = getConsentContainerId(container);
    var summary = summarizeConsentCard(container);
    return "c" + id + "|" + summary;
  }

  function extractConsentSummaryKey(dedupeKey) {
    if (typeof dedupeKey !== "string" || !dedupeKey) return "";
    var sep = dedupeKey.indexOf("|");
    if (sep < 0) return "";
    var summary = dedupeKey.slice(sep + 1);
    return summary ? "sum|" + summary : "";
  }

  function isConsentInCooldown(recentClicks, dedupeKey, now) {
    if (!recentClicks || typeof recentClicks.get !== "function" || !dedupeKey) {
      return false;
    }
    var entry = recentClicks.get(dedupeKey);
    if (entry && typeof entry.lastAt === "number") {
      var dt = now - entry.lastAt;
      var cooldown =
        entry.streak >= 2 ? CONSENT_LONG_BACKOFF_MS : CONSENT_SHORT_COOLDOWN_MS;
      if (dt >= 0 && dt < cooldown) return true;
    }
    var sumKey = extractConsentSummaryKey(dedupeKey);
    if (sumKey) {
      var sumEntry = recentClicks.get(sumKey);
      if (
        sumEntry &&
        typeof sumEntry.lastAt === "number" &&
        sumEntry.streak >= CONSENT_SUMMARY_BREAKER_THRESHOLD
      ) {
        var sumDt = now - sumEntry.lastAt;
        if (sumDt >= 0 && sumDt < CONSENT_LONG_BACKOFF_MS) return true;
      }
    }
    return false;
  }

  function recordConsentClick(recentClicks, dedupeKey, now) {
    if (!recentClicks || typeof recentClicks.set !== "function" || !dedupeKey) {
      return;
    }
    var ts = typeof now === "number" && isFinite(now) ? now : Date.now();
    if (typeof recentClicks.forEach === "function" && typeof recentClicks.delete === "function") {
      var staleKeys = [];
      recentClicks.forEach(function (val, key) {
        if (!val || typeof val.lastAt !== "number" || ts - val.lastAt > CONSENT_PRUNE_AGE_MS) {
          staleKeys.push(key);
        }
      });
      for (var i = 0; i < staleKeys.length; i++) {
        recentClicks.delete(staleKeys[i]);
      }
    }

    var prev = typeof recentClicks.get === "function" ? recentClicks.get(dedupeKey) : null;
    var nextStreak =
      prev &&
      typeof prev.lastAt === "number" &&
      ts - prev.lastAt >= 0 &&
      ts - prev.lastAt <= CONSENT_STREAK_WINDOW_MS
        ? prev.streak + 1
        : 1;
    recentClicks.set(dedupeKey, { lastAt: ts, streak: nextStreak });

    var sumKey = extractConsentSummaryKey(dedupeKey);
    if (sumKey) {
      var prevSum = typeof recentClicks.get === "function" ? recentClicks.get(sumKey) : null;
      var nextSum;
      if (prevSum && typeof prevSum.lastAt === "number" && ts - prevSum.lastAt >= 0) {
        var firstAt = typeof prevSum.firstAt === "number" ? prevSum.firstAt : prevSum.lastAt;
        if (ts - firstAt <= CONSENT_STREAK_WINDOW_MS) {
          nextSum = { lastAt: ts, streak: prevSum.streak + 1, firstAt: firstAt };
        } else if (ts - prevSum.lastAt <= CONSENT_STREAK_WINDOW_MS) {
          nextSum = { lastAt: ts, streak: 2, firstAt: prevSum.lastAt };
        } else {
          nextSum = { lastAt: ts, streak: 1, firstAt: ts };
        }
      } else {
        nextSum = { lastAt: ts, streak: 1, firstAt: ts };
      }
      recentClicks.set(sumKey, nextSum);
    }
  }

  function choosePreferredAllowEntry(allowEntries) {
    var fallback = null;
    for (var i = 0; i < allowEntries.length; i++) {
      if (allowEntries[i].mode === "always") return allowEntries[i];
      if (!fallback) fallback = allowEntries[i];
    }
    return fallback;
  }

  function findConsentApprovalTarget(root, opts) {
    if (!root || !opts || opts.enabled !== true) return null;
    var now = typeof opts.now === "number" && isFinite(opts.now) ? opts.now : Date.now();
    var recentClicks = opts.recentClicks || null;
    var ignoreRoot = opts.ignoreRoot || null;
    var visited = 0;
    var checkedContainers = typeof Set !== "undefined" ? new Set() : null;
    var result = null;

    function scan(node) {
      if (!node || result || visited >= CONSENT_NODE_BUDGET) return;
      visited++;
      if (isConsentSubtreePruned(node, ignoreRoot)) return;

      try {
        if (isClickableConsentButton(node) && !isConsentNodeDisabled(node)) {
          var mode = matchConsentAllowMode(node);
          if (mode) {
            var promoted = promoteOuterAllowButton(node);
            var matchedCard = findConsentCardContainer(promoted, root, ignoreRoot);
            if (matchedCard && (!checkedContainers || !checkedContainers.has(matchedCard.container))) {
              if (checkedContainers) checkedContainers.add(matchedCard.container);
              var dedupeKey = buildConsentDedupeKey(matchedCard.container);
              if (!isConsentInCooldown(recentClicks, dedupeKey, now)) {
                var chosen = choosePreferredAllowEntry(matchedCard.allowEntries);
                if (chosen) {
                  result = {
                    button: chosen.button,
                    mode: chosen.mode,
                    dedupeKey: dedupeKey,
                  };
                }
              }
            }
          }
          // 命中可点击放行按钮后停止递归其子节点
          if (mode) return;
        }
      } catch (e) {
        return;
      }

      try {
        var kids = node.children;
        if (kids && kids.length) {
          for (var i = kids.length - 1; i >= 0; i--) {
            scan(kids[i]);
            if (result || visited >= CONSENT_NODE_BUDGET) return;
          }
        }
        if (node.shadowRoot) {
          var sKids = node.shadowRoot.children;
          if (sKids && sKids.length) {
            for (var s = sKids.length - 1; s >= 0; s--) {
              scan(sKids[s]);
              if (result || visited >= CONSENT_NODE_BUDGET) return;
            }
          }
        }
      } catch (e2) {
        /* ignore */
      }
    }

    scan(root);
    return result;
  }

  // -------------------------------------------------------------------------
  // 上下文用量估算与 hNvQHb / 流式响应纯解析（零额外请求、fail-open）
  // -------------------------------------------------------------------------

  var IMAGE_EXT_RE = /\.(png|jpe?g|webp|gif|bmp|heic|heif|svg|avif)$/i;
  var PDF_EXT_RE = /\.pdf$/i;
  var AUDIO_EXT_RE = /\.(mp3|wav|m4a|aac|ogg|opus|flac|weba|amr|wma|aiff?)$/i;
  var TEXT_EXT_RE =
    /\.(txt|md|markdown|js|mjs|cjs|ts|tsx|jsx|py|go|rs|java|kt|c|cc|cpp|h|hpp|cs|rb|php|sh|bash|zsh|ps1|bat|json|jsonc|jsonl|ya?ml|toml|ini|cfg|conf|xml|html?|css|scss|less|sql|csv|tsv|log|tex|vue|svelte|diff|patch)$/i;

  function isCjkCodePoint(code) {
    return (
      (code >= 0x4e00 && code <= 0x9fff) ||
      (code >= 0x3400 && code <= 0x4dbf) ||
      (code >= 0x3000 && code <= 0x303f) ||
      (code >= 0x3040 && code <= 0x30ff) ||
      (code >= 0xac00 && code <= 0xd7af) ||
      (code >= 0xff00 && code <= 0xffef)
    );
  }

  function estimateTextTokens(text) {
    if (typeof text !== "string" || !text) return 0;
    var cjk = 0;
    var other = 0;
    for (var i = 0; i < text.length; i++) {
      if (isCjkCodePoint(text.charCodeAt(i))) cjk++;
      else other++;
    }
    return Math.round(cjk * 1.2 + other / 3.5);
  }

  function classifyAttachmentKind(meta) {
    if (!meta || typeof meta !== "object") return "other";
    var mime = typeof meta.type === "string" ? meta.type.toLowerCase().trim() : "";
    var name = typeof meta.name === "string" ? meta.name.trim() : "";
    if (mime.indexOf("image/") === 0 || IMAGE_EXT_RE.test(name)) return "image";
    if (mime === "application/pdf" || PDF_EXT_RE.test(name)) return "pdf";
    if (mime.indexOf("audio/") === 0 || AUDIO_EXT_RE.test(name)) return "audio";
    if (
      mime.indexOf("text/") === 0 ||
      mime === "application/json" ||
      mime === "application/xml" ||
      mime === "application/javascript" ||
      mime === "application/x-javascript" ||
      TEXT_EXT_RE.test(name)
    ) {
      return "text";
    }
    return "other";
  }

  function estimateAttachmentTokens(meta) {
    if (!meta || typeof meta !== "object") return 0;
    var kind = classifyAttachmentKind(meta);
    var size = isFiniteNum(meta.size) && meta.size > 0 ? meta.size : 0;
    if (kind === "image") return IMAGE_MEDIA_TOKENS;
    if (kind === "pdf") {
      var pages = size > 0 ? Math.max(1, Math.round(size / PDF_BYTES_PER_PAGE)) : 1;
      if (pages > PDF_MAX_PAGES) pages = PDF_MAX_PAGES;
      return pages * IMAGE_MEDIA_TOKENS;
    }
    if (kind === "text") {
      if (!(size > 0)) return 0;
      var est = Math.round(size / 3.5);
      return est > TEXT_ATTACH_MAX_TOKENS ? TEXT_ATTACH_MAX_TOKENS : est;
    }
    return 0;
  }

  function formatTokenCount(n) {
    var v = isFiniteNum(n) && n > 0 ? Math.round(n) : 0;
    if (v < 1000) return String(v);
    if (v < 10000) {
      var k1 = (v / 1000).toFixed(1);
      return k1.slice(-2) === ".0" ? k1.slice(0, -2) + "k" : k1 + "k";
    }
    return Math.round(v / 1000) + "k";
  }

  function evaluateContextStatus(input) {
    var totalTokens =
      input && isFiniteNum(input.totalTokens) && input.totalTokens > 0
        ? Math.round(input.totalTokens)
        : 0;
    var turns =
      input && isFiniteNum(input.turns) && input.turns > 0
        ? Math.floor(input.turns)
        : 0;
    var imageCount =
      input && isFiniteNum(input.imageCount) && input.imageCount > 0
        ? Math.floor(input.imageCount)
        : 0;
    var unknownAttachCount =
      input && isFiniteNum(input.unknownAttachCount) && input.unknownAttachCount > 0
        ? Math.floor(input.unknownAttachCount)
        : 0;
    var hasAudioAttachment = !!(input && input.hasAudioAttachment);
    var imageWarn = imageCount >= CONTEXT_IMAGE_WARN_COUNT;

    var level = "ok";
    if (
      totalTokens >= CONTEXT_DANGER_TOKENS ||
      turns >= SESSION_TURN_DANGER_AT
    ) {
      level = "danger";
    } else if (
      totalTokens >= CONTEXT_WARN_TOKENS ||
      turns >= SESSION_TURN_WARN_AT ||
      imageWarn
    ) {
      level = "warn";
    }
    return {
      totalTokens: totalTokens,
      turns: turns,
      ceiling: CONTEXT_SOFT_CEILING,
      ratio: clamp01(totalTokens / CONTEXT_SOFT_CEILING),
      level: level,
      formattedTokens: formatTokenCount(totalTokens),
      formattedCeiling: formatTokenCount(CONTEXT_SOFT_CEILING),
      imageCount: imageCount,
      imageWarn: imageWarn,
      unknownAttachCount: unknownAttachCount,
      hasAudioAttachment: hasAudioAttachment,
    };
  }

  function parseBatchexecuteRpcInner(text, targetRpcId) {
    var payload = null;
    forEachWrbFrame(text, function (rpcId, rawInner) {
      if (rpcId !== targetRpcId) return;
      try {
        var inner = JSON.parse(rawInner);
        if (inner !== null) payload = inner;
      } catch (e2) {
        /* ignore malformed inner */
      }
    });
    return payload;
  }

  function collectStringsFromNode(node, out) {
    if (typeof node === "string") {
      if (node) out.push(node);
      return;
    }
    if (Array.isArray(node)) {
      for (var i = 0; i < node.length; i++) {
        collectStringsFromNode(node[i], out);
      }
    }
  }

  function parseHnvQHbResponse(text) {
    var inner = parseBatchexecuteRpcInner(text, HISTORY_RPCID);
    if (!Array.isArray(inner) || !Array.isArray(inner[0])) return null;
    var turns = inner[0];
    if (!turns.length) return null;

    var sessionId = null;
    var textTokens = 0;
    var thoughtTokens = 0;
    var historyMediaTokens = 0;
    var unknownHistoryAttachCount = 0;
    var imageCount = 0;
    var hasAudioAttachment = false;
    var turnEntries = [];

    for (var i = 0; i < turns.length; i++) {
      var t = turns[i];
      if (!Array.isArray(t)) continue;
      if (!sessionId && Array.isArray(t[0]) && typeof t[0][0] === "string") {
        sessionId = t[0][0].indexOf("c_") === 0 ? t[0][0].slice(2) : t[0][0];
      }
      var turnId =
        Array.isArray(t[0]) && typeof t[0][1] === "string" && t[0][1]
          ? t[0][1]
          : Array.isArray(t[1]) && typeof t[1][1] === "string" && t[1][1]
          ? t[1][1]
          : "idx_" + i;

      var tText = 0;
      var tThought = 0;
      var tMedia = 0;
      var tUnknownAttach = 0;
      var tImageCount = 0;
      var tHasAudio = false;

      // 用户输入文本与附件元数据 (t[2][0])
      var uBlock = Array.isArray(t[2]) && Array.isArray(t[2][0]) ? t[2][0] : null;
      if (uBlock) {
        if (typeof uBlock[0] === "string") {
          tText += estimateTextTokens(uBlock[0]);
        }
        var attachList = Array.isArray(uBlock[4]) ? uBlock[4] : [];
        for (var a = 0; a < attachList.length; a++) {
          var aWrap = attachList[a];
          var aMeta = Array.isArray(aWrap) && Array.isArray(aWrap[0]) ? aWrap[0] : aWrap;
          if (!Array.isArray(aMeta)) continue;
          var aName = typeof aMeta[2] === "string" ? aMeta[2] : "";
          var aMime = typeof aMeta[11] === "string" ? aMeta[11] : "";
          if (!aName && !aMime) continue;
          var kind = classifyAttachmentKind({ name: aName, type: aMime });
          if (kind === "image") {
            tMedia += IMAGE_MEDIA_TOKENS;
            tImageCount += 1;
          } else if (kind === "pdf") {
            tMedia += IMAGE_MEDIA_TOKENS;
          } else if (kind === "audio") {
            tHasAudio = true;
            tUnknownAttach += 1;
          } else {
            tUnknownAttach += 1;
          }
        }
      }

      // 模型正文与可见思考摘要 (t[3][0][0])
      var resp0 =
        Array.isArray(t[3]) &&
        Array.isArray(t[3][0]) &&
        Array.isArray(t[3][0][0])
          ? t[3][0][0]
          : null;
      if (resp0) {
        if (Array.isArray(resp0[1])) {
          var replyParts = [];
          collectStringsFromNode(resp0[1], replyParts);
          for (var r = 0; r < replyParts.length; r++) {
            tText += estimateTextTokens(replyParts[r]);
          }
        }
        if (Array.isArray(resp0[37])) {
          var thoughtParts = [];
          collectStringsFromNode(resp0[37], thoughtParts);
          for (var th = 0; th < thoughtParts.length; th++) {
            tThought += estimateTextTokens(thoughtParts[th]);
          }
        }
      }

      textTokens += tText;
      thoughtTokens += tThought;
      historyMediaTokens += tMedia;
      unknownHistoryAttachCount += tUnknownAttach;
      imageCount += tImageCount;
      if (tHasAudio) hasAudioAttachment = true;
      turnEntries.push({
        turnId: turnId,
        textTokens: tText,
        thoughtTokens: tThought,
        historyMediaTokens: tMedia,
        unknownHistoryAttachCount: tUnknownAttach,
        imageCount: tImageCount,
        hasAudioAttachment: tHasAudio,
      });
    }

    return {
      sessionId: sessionId,
      turnsCount: turnEntries.length,
      textTokens: textTokens,
      thoughtTokens: thoughtTokens,
      historyMediaTokens: historyMediaTokens,
      unknownHistoryAttachCount: unknownHistoryAttachCount,
      imageCount: imageCount,
      hasAudioAttachment: hasAudioAttachment,
      turnEntries: turnEntries,
    };
  }

  function extractStreamContextDelta(url, text) {
    if (typeof url !== "string" || typeof text !== "string" || !text) return null;
    if (url.indexOf(STREAM_GENERATE_MARKER) === -1) return null;
    var lastReply = "";
    var lastThought = "";
    var sessionId = null;
    forEachWrbFrame(text, function (_rpcId, rawInner) {
      try {
        var inner = JSON.parse(rawInner);
        if (
          !sessionId &&
          Array.isArray(inner) &&
          Array.isArray(inner[1]) &&
          typeof inner[1][0] === "string" &&
          inner[1][0]
        ) {
          sessionId =
            inner[1][0].indexOf("c_") === 0 ? inner[1][0].slice(2) : inner[1][0];
        }
        var cand =
          Array.isArray(inner) &&
          Array.isArray(inner[4]) &&
          Array.isArray(inner[4][0])
            ? inner[4][0]
            : null;
        if (cand) {
          if (Array.isArray(cand[1]) && typeof cand[1][0] === "string") {
            if (cand[1][0].length >= lastReply.length) lastReply = cand[1][0];
          }
          if (Array.isArray(cand[37]) && typeof cand[37][0] === "string") {
            if (cand[37][0].length >= lastThought.length) lastThought = cand[37][0];
          }
        }
      } catch (e2) {
        /* ignore */
      }
    });
    if (!lastReply && !lastThought) return null;
    return {
      sessionId: sessionId,
      textTokens: estimateTextTokens(lastReply),
      thoughtTokens: estimateTextTokens(lastThought),
      hasThought: !!lastThought,
      hasText: !!lastReply,
      replyText: lastReply,
      thoughtText: lastThought,
    };
  }

  // -------------------------------------------------------------------------
  // 三态语义 Stall Watchdog、Soft Error / Async Placeholder 识别与计费风险边界
  // -------------------------------------------------------------------------

  var WATCHDOG_AWAITING_FIRST_FRAME_MS = 60 * 1000;
  var WATCHDOG_AWAITING_FIRST_TEXT_MS = 180 * 1000;
  var WATCHDOG_FIRST_TEXT_MAX_WAIT_MS = 300 * 1000;
  var WATCHDOG_STREAMING_BACKOFF_MS = [60 * 1000, 120 * 1000, 240 * 1000];
  var WATCHDOG_MAX_PROBES_PER_TURN = 3;

  var SOFT_ERROR_MAX_LEN = 1024;
  var SOFT_ERROR_PHRASES = [
    "I seem to be encountering an error. Can I try something else for you?",
    "I'm having a hard time fulfilling your request. Can I help you with something else instead?",
    "I encountered an error doing what you asked. Could you try again?",
  ];

  var ASYNC_PLACEHOLDER_RE =
    /^\s*I'm on it\.\s*Responses with Deep Think can take some time, so check back in a bit\.\s*https?:\/\/googleusercontent\.com\/agentic_processing_chip\/\d+\s*$/i;

  function detectSoftError(replyText, opts) {
    if (typeof replyText !== "string" || !replyText) return false;
    if (replyText.length > SOFT_ERROR_MAX_LEN) return false;
    var o = opts && typeof opts === "object" ? opts : null;
    if (o && o.hasToolCall === true) return false;
    var folded = replyText.replace(/\s+/g, " ").trim();
    if (!folded) return false;
    var matched = false;
    for (var i = 0; i < SOFT_ERROR_PHRASES.length; i++) {
      if (folded === SOFT_ERROR_PHRASES[i]) {
        matched = true;
        break;
      }
    }
    if (!matched) return false;
    if (o && typeof o.userPrompt === "string" && o.userPrompt) {
      var promptFolded = o.userPrompt.replace(/\s+/g, " ");
      if (promptFolded.indexOf(folded) !== -1) {
        return false;
      }
    }
    return true;
  }

  function isAsyncPlaceholderFrame(text) {
    if (typeof text !== "string" || !text) return false;
    return ASYNC_PLACEHOLDER_RE.test(text);
  }

  function classifyEmptyResponseDiagnostic(info) {
    var d = info || {};
    var frames = isFiniteNum(d.frames) ? d.frames : 0;
    var contentFrames = isFiniteNum(d.contentFrames) ? d.contentFrames : 0;
    var endedBy = typeof d.endedBy === "string" ? d.endedBy : "";

    // 确定性优先级：E > A > A2 > C > D > B
    if (d.softError === true || d.explicitRefusal === true) return "E";
    if (frames === 0 && contentFrames === 0) return "A";
    if (frames > 0 && contentFrames === 0 && endedBy === "idle_before_text") {
      return "A2";
    }
    if (d.malformedFrame === true) return "C";
    if (frames > 0 && contentFrames === 0 && d.hasUncoveredExtensionFrame === true) {
      return "D";
    }
    if (contentFrames > 0 && d.hasExtractedText !== true) return "B";
    return null;
  }

  function computeBillingRiskTag(info) {
    var d = info || {};
    var frames = isFiniteNum(d.frames) ? d.frames : 0;
    if (
      frames === 0 ||
      d.httpStatus === 401 ||
      d.httpStatus === 403 ||
      d.preFlightRefusal === true
    ) {
      return "ZERO_COST";
    }
    return "MAYBE_BILLED";
  }

  function resolveTurnCompletionState(info) {
    var d = info || {};
    if (
      d.transportError === true ||
      d.softError === true ||
      d.endedBy === "transport_error"
    ) {
      return "error";
    }
    if (
      d.asyncPlaceholder === true ||
      d.endedBy === "idle_before_text" ||
      d.endedBy === "idle_streaming" ||
      d.watchdogExhausted === true
    ) {
      return "interrupted_unknown";
    }
    if (d.suspectedDowngrade === true) {
      return "suspected_downgrade";
    }
    return "completed";
  }

  // -------------------------------------------------------------------------
  // 运行时看门狗编排（仅在途激活，空闲零请求）
  // -------------------------------------------------------------------------

  function stopStallWatchdog() {
    if (state.watchdogTimer) {
      clearTimeout(state.watchdogTimer);
      state.watchdogTimer = null;
    }
  }

  function updateStallBannerUi(text, canManualReload) {
    if (!state.stallBanner) return;
    if (!text) {
      state.stallBanner.style.display = "none";
      state.stallBanner.textContent = "";
      state.stallBanner.classList.remove("clickable");
      state.stallBannerClickable = false;
      return;
    }
    state.stallBanner.style.display = "block";
    state.stallBanner.textContent = text;
    state.stallBannerClickable = !!canManualReload;
    state.stallBanner.classList.toggle("clickable", !!canManualReload);
  }

  function isComposerInputEmpty() {
    if (typeof document === "undefined" || !document) return true;
    if (typeof document.querySelectorAll !== "function") return true;
    try {
      var editors = document.querySelectorAll(
        'textarea, [contenteditable="true"], .ql-editor'
      );
      if (!editors || !editors.length) return true;
      for (var i = 0; i < editors.length; i++) {
        var node = editors[i];
        if (!node) continue;
        var val =
          typeof node.value === "string"
            ? node.value
            : typeof node.textContent === "string"
            ? node.textContent
            : "";
        if (val.trim().length > 0) return false;
      }
    } catch (e) {
      return false;
    }
    return true;
  }

  function canAutoReloadSafely(flags) {
    if (!state.autoReloadOnStall) return false;
    if (!flags || flags.hasBaselineTurnIds !== true) return false;
    if (flags.softError || flags.asyncPlaceholder) return false;
    if (state.isComposing || state.dragging) return false;
    if (!isComposerInputEmpty()) return false;
    return true;
  }

  function tryAutoReloadSafely(wd) {
    if (!wd || !wd.hasBaselineTurnIds) return false;
    if (
      !canAutoReloadSafely({
        hasBaselineTurnIds: !!wd.hasBaselineTurnIds,
        softError: !!wd.softError,
        asyncPlaceholder: !!wd.asyncPlaceholder,
      })
    ) {
      return false;
    }
    try {
      if (typeof location !== "undefined" && typeof location.reload === "function") {
        location.reload();
        return true;
      }
    } catch (eReload) {
      /* fail-open: 受限页面忽略 reload 异常 */
    }
    return false;
  }

  function scheduleWatchdogTimer(gen, delayMs) {
    stopStallWatchdog();
    if (!state.turnInFlight || gen !== state.turnGeneration || isTurnGenerationSettled(gen)) {
      return;
    }
    var ms = Math.max(1000, Math.round(delayMs));
    state.watchdogTimer = setTimeout(function () {
      state.watchdogTimer = null;
      runWatchdogProbe(gen);
    }, ms);
  }

  function normalizeSnippetText(str) {
    if (typeof str !== "string") return "";
    return str.replace(/\s+/g, " ").trim().slice(0, 160);
  }

  function captureLastModelReplySnippet() {
    if (typeof document === "undefined" || !document) return "";
    try {
      var nodes = document.querySelectorAll(
        "model-response, response-container, .model-response-text, message-content"
      );
      for (var i = nodes.length - 1; i >= 0; i--) {
        var n = nodes[i];
        if (!n || (state.wrap && state.wrap.contains(n))) continue;
        var norm = normalizeSnippetText(n.textContent || "");
        if (norm.length >= 12) return norm;
      }
    } catch (e) {
      /* ignore */
    }
    return "";
  }

  function isGeminiGeneratingInDom() {
    if (typeof document === "undefined" || !document) return false;
    try {
      var stopBtn = document.querySelector(
        'button[aria-label*="停止"], button[aria-label*="Stop" i], button.stop-button, mat-icon[fonticon="stop"]'
      );
      if (stopBtn && (!state.wrap || !state.wrap.contains(stopBtn))) {
        var rect =
          typeof stopBtn.getBoundingClientRect === "function"
            ? stopBtn.getBoundingClientRect()
            : null;
        if (rect && rect.width > 0 && rect.height > 0) return true;
      }
    } catch (e) {
      /* ignore */
    }
    return false;
  }

  function isStaleHistoryProbeResult(wd, latest) {
    if (!latest || !latest.found) return true;
    if (wd && wd.baselineTurnIds && latest.turnId && wd.baselineTurnIds[latest.turnId]) {
      return true;
    }
    if (wd && wd.baselineLastReplySnippet) {
      var probedNorm = normalizeSnippetText(latest.replyText);
      if (
        probedNorm &&
        (probedNorm === wd.baselineLastReplySnippet ||
          probedNorm.indexOf(wd.baselineLastReplySnippet) === 0 ||
          wd.baselineLastReplySnippet.indexOf(probedNorm) === 0)
      ) {
        return true;
      }
    }
    // 已有会话若开局未采集到任何历史基线，无法区分 hNvQHb 返回的是上一轮还是本轮新回复，严禁误判完成并自动刷新
    if (wd && wd.sessionId && !wd.hasBaselineTurnIds && !wd.baselineLastReplySnippet) {
      return true;
    }
    return false;
  }

  function startStallWatchdogForTurn(gen) {
    stopStallWatchdog();
    updateStallBannerUi("", false);
    var now = Date.now();
    var sid = state.turnSessionId || state.currentSessionId || null;
    var existingMap = sid && state.historyTurnMap ? state.historyTurnMap[sid] : null;
    var baselineTurnIds = {};
    var baselineTurnCount = 0;
    if (existingMap) {
      var existKeys = Object.keys(existingMap);
      for (var k = 0; k < existKeys.length; k++) {
        baselineTurnIds[existKeys[k]] = true;
        baselineTurnCount += 1;
      }
    }
    state.watchdogState = {
      generation: gen,
      sessionId: sid,
      phase: "awaiting_first_frame",
      probesUsed: 0,
      firstTextDeadline: now + WATCHDOG_FIRST_TEXT_MAX_WAIT_MS,
      lastChunkAt: 0,
      baselineTurnIds: baselineTurnIds,
      hasBaselineTurnIds: baselineTurnCount > 0,
      baselineLastReplySnippet: captureLastModelReplySnippet(),
      frames: 0,
      contentFrames: 0,
      hasExtractedText: false,
      softError: false,
      asyncPlaceholder: false,
      explicitRefusal: false,
      malformedFrame: false,
      hasUncoveredExtensionFrame: false,
      lastDiagCode: null,
      lastBillingRisk: null,
      lastCompletionState: null,
    };
    scheduleWatchdogTimer(gen, WATCHDOG_AWAITING_FIRST_FRAME_MS);
  }

  function notifyWatchdogStreamProgress(delta, originGen) {
    var wd = state.watchdogState;
    if (!wd || !state.turnInFlight) return;
    if (originGen != null && originGen !== state.turnGeneration) return;
    if (wd.generation !== state.turnGeneration || isTurnGenerationSettled(wd.generation)) {
      return;
    }
    wd.frames += 1;
    wd.lastChunkAt = Date.now();
    if (delta && (delta.hasText || delta.hasThought)) {
      wd.contentFrames += 1;
    }
    if (delta && delta.hasText) {
      wd.hasExtractedText = true;
      wd.phase = "streaming_text";
      if (delta.replyText) {
        if (detectSoftError(delta.replyText)) wd.softError = true;
        if (isAsyncPlaceholderFrame(delta.replyText)) wd.asyncPlaceholder = true;
      }
      var idx = Math.min(wd.probesUsed, WATCHDOG_STREAMING_BACKOFF_MS.length - 1);
      scheduleWatchdogTimer(wd.generation, WATCHDOG_STREAMING_BACKOFF_MS[idx]);
    } else if (wd.phase !== "streaming_text") {
      // 收到流式分片/思考帧/工具调用心跳：按静默超时 180s 重新喂狗，避免长 MCP 工具链被硬上限误杀
      wd.phase = "awaiting_first_text";
      scheduleWatchdogTimer(wd.generation, WATCHDOG_AWAITING_FIRST_TEXT_MS);
    }
  }

  function extractLatestReplyFromHnvQHb(text) {
    var inner = parseBatchexecuteRpcInner(text, HISTORY_RPCID);
    if (!Array.isArray(inner) || !Array.isArray(inner[0]) || !inner[0].length) {
      return { found: false, turnId: null, replyText: "" };
    }
    var latestTurn = inner[0][0];
    var turnId =
      Array.isArray(latestTurn) &&
      Array.isArray(latestTurn[0]) &&
      typeof latestTurn[0][1] === "string" &&
      latestTurn[0][1]
        ? latestTurn[0][1]
        : Array.isArray(latestTurn) &&
          Array.isArray(latestTurn[1]) &&
          typeof latestTurn[1][1] === "string" &&
          latestTurn[1][1]
        ? latestTurn[1][1]
        : null;
    var resp0 =
      Array.isArray(latestTurn) &&
      Array.isArray(latestTurn[3]) &&
      Array.isArray(latestTurn[3][0]) &&
      Array.isArray(latestTurn[3][0][0])
        ? latestTurn[3][0][0]
        : null;
    if (!resp0 || !Array.isArray(resp0[1])) {
      return { found: false, turnId: turnId, replyText: "" };
    }
    var parts = [];
    collectStringsFromNode(resp0[1], parts);
    var combined = parts.join("\n").trim();
    return { found: combined.length > 0, turnId: turnId, replyText: combined };
  }

  function fetchReadOnlyHistoryProbe() {
    var tokens = readTokens();
    if (!tokens || typeof fetch !== "function") {
      return Promise.resolve({ ok: false, status: 0, text: "" });
    }
    var sid = state.turnSessionId || state.currentSessionId || "";
    var au = authuserFromPath(
      typeof location !== "undefined" ? location.pathname : "",
      typeof location !== "undefined" ? location.search : ""
    );
    var url = buildRequestUrl({
      authuser: au,
      rpcid: HISTORY_RPCID,
      sourcePath: sid ? "/u/" + au + "/app/" + sid : "/u/" + au + "/app",
      fSid: tokens.fSid,
      bl: tokens.bl,
      hl: "en",
      reqid: Math.floor(Math.random() * 900000 + 100000),
    });
    var args = JSON.stringify([sid ? "c_" + sid : "", 1, null, 1, [0], [4], null, 1]);
    var body = buildRequestBody({ at: tokens.at, rpcid: HISTORY_RPCID, args: args });
    return fetch(url, {
      method: "POST",
      headers: {
        "Content-Type": "application/x-www-form-urlencoded;charset=UTF-8",
      },
      body: body,
      credentials: "include",
    })
      .then(function (r) {
        return r.text().then(function (t) {
          return { ok: r.status === 200, status: r.status, text: t };
        });
      })
      .catch(function () {
        return { ok: false, status: 0, text: "" };
      });
  }

  function finalizeWatchdogOutcome(wd, opts) {
    var o = opts || {};
    var endedBy = o.endedBy || "watchdog_settled";
    var isSoft = !!(o.softError || wd.softError);
    var isAsyncPh = !!(o.asyncPlaceholder || wd.asyncPlaceholder);
    var hasExtracted =
      o.hasExtractedText !== undefined ? !!o.hasExtractedText : !!wd.hasExtractedText;
    var diagCode = classifyEmptyResponseDiagnostic({
      frames: wd.frames,
      contentFrames: wd.contentFrames,
      endedBy: endedBy,
      softError: isSoft,
      explicitRefusal: !!(o.explicitRefusal || wd.explicitRefusal),
      malformedFrame: !!(o.malformedFrame || wd.malformedFrame),
      hasUncoveredExtensionFrame: !!(
        o.hasUncoveredExtensionFrame || wd.hasUncoveredExtensionFrame
      ),
      hasExtractedText: hasExtracted,
    });
    var billingRisk = computeBillingRiskTag({
      frames: wd.frames,
      httpStatus: o.httpStatus,
      preFlightRefusal: !!o.preFlightRefusal,
    });
    var completionState = resolveTurnCompletionState({
      softError: isSoft,
      asyncPlaceholder: isAsyncPh,
      endedBy: endedBy,
      watchdogExhausted: !!o.watchdogExhausted,
      suspectedDowngrade: !!state.protocolDrift,
    });
    wd.lastDiagCode = diagCode;
    wd.lastBillingRisk = billingRisk;
    wd.lastCompletionState = completionState;
    state.lastWatchdogOutcome = {
      generation: wd.generation,
      diagCode: diagCode,
      billingRisk: billingRisk,
      completionState: completionState,
      endedBy: endedBy,
      probesUsed: wd.probesUsed,
      at: Date.now(),
    };
    if (typeof recordDiagnosticEvent === "function") {
      recordDiagnosticEvent("watchdog_outcome", {
        diagCode: diagCode,
        billingRisk: billingRisk,
        completionState: completionState,
        endedBy: endedBy,
        probesUsed: wd.probesUsed,
      });
    }
    if (o.settleTurn) {
      stopStallWatchdog();
      var settledRes =
        typeof settleSessionTurn === "function"
          ? settleSessionTurn(Date.now())
          : null;
      if (!settledRes) {
        var frozenTiming = freezeActiveTurnTiming(nowPerf());
        var diffGen = frozenTiming ? frozenTiming.generation : wd.generation;
        if (
          typeof recordTurnDiffEntry === "function" &&
          state.lastDiffRecordedGen !== diffGen
        ) {
          state.lastDiffRecordedGen = diffGen;
          var activeStats =
            typeof getActiveSessionStats === "function"
              ? getActiveSessionStats()
              : null;
          var effCtx =
            activeStats && typeof computeSessionEffectiveTokens === "function"
              ? computeSessionEffectiveTokens(activeStats)
              : { totalTokens: 0, imageCount: 0, unknownAttachCount: 0 };
          var pool1 =
            state.diagState && state.diagState.pools ? state.diagState.pools[1] : null;
          recordTurnDiffEntry({
            seq: diffGen,
            ts: Date.now(),
            expectedMode: state.turnExpectedMode != null ? state.turnExpectedMode : null,
            expectedLevel: state.turnLevel || null,
            actualCompletionState: completionState,
            diagCode: diagCode,
            billingRisk: billingRisk,
            stages: frozenTiming ? frozenTiming.stages : null,
            turnBurn: pool1 && isFiniteNum(pool1.lastTurnBurn) ? pool1.lastTurnBurn : null,
            totalTokens: effCtx.totalTokens,
            imageCount: effCtx.imageCount,
            unknownAttachCount: effCtx.unknownAttachCount,
            isAnomaly: completionState !== "completed",
          });
        }
        state.watchdogState = null;
        state.turnInFlight = false;
        state.turnStartAt = 0;
        state.turnSessionId = null;
        if (typeof syncConsentFallbackCadence === "function") {
          syncConsentFallbackCadence();
        }
      }
    }
  }

  function runWatchdogProbe(expectedGen) {
    var wd = state.watchdogState;
    if (
      !wd ||
      !state.turnInFlight ||
      expectedGen !== state.turnGeneration ||
      wd.generation !== expectedGen ||
      isTurnGenerationSettled(expectedGen)
    ) {
      return;
    }

    if (wd.lastChunkAt && Date.now() - wd.lastChunkAt < WATCHDOG_AWAITING_FIRST_FRAME_MS) {
      scheduleWatchdogTimer(expectedGen, WATCHDOG_AWAITING_FIRST_FRAME_MS);
      return;
    }

    if (wd.phase === "awaiting_first_text") {
      // 慢推理超时独立计数，严禁污染 Protocol Drift Alert
      state.idleCutBeforeTextCount = (state.idleCutBeforeTextCount || 0) + 1;
    }

    if (wd.probesUsed >= WATCHDOG_MAX_PROBES_PER_TURN) {
      var endedByMax =
        wd.phase === "awaiting_first_text" ? "idle_before_text" : "idle_streaming";
      finalizeWatchdogOutcome(wd, {
        endedBy: endedByMax,
        watchdogExhausted: true,
        settleTurn: true,
      });
      updateStallBannerUi("响应长时间无进展（探活已达上限），可点此刷新检查", true);
      return;
    }

    wd.probesUsed += 1;
    var probeIdx = wd.probesUsed;

    fetchReadOnlyHistoryProbe().then(function (res) {
      if (
        expectedGen !== state.turnGeneration ||
        !state.turnInFlight ||
        isTurnGenerationSettled(expectedGen)
      ) {
        return;
      }

      if (res && res.ok && res.text) {
        var latest = extractLatestReplyFromHnvQHb(res.text);
        if (latest.found && !isStaleHistoryProbeResult(wd, latest)) {
          var isSoft = detectSoftError(latest.replyText);
          var isAsyncPh = isAsyncPlaceholderFrame(latest.replyText);

          if (isSoft) {
            wd.softError = true;
            finalizeWatchdogOutcome(wd, {
              endedBy: "watchdog_settled",
              softError: true,
              hasExtractedText: false,
              settleTurn: true,
            });
            updateStallBannerUi("检测到服务端 Soft Error，已停止自动刷新与重发", false);
            return;
          }

          if (isAsyncPh) {
            wd.asyncPlaceholder = true;
            finalizeWatchdogOutcome(wd, {
              endedBy: "watchdog_settled",
              asyncPlaceholder: true,
              hasExtractedText: true,
              settleTurn: true,
            });
            updateStallBannerUi("后台 Deep Think 处理中，请稍后手动查看", false);
            return;
          }

          finalizeWatchdogOutcome(wd, {
            endedBy: "watchdog_settled",
            hasExtractedText: true,
            settleTurn: true,
          });
          updateStallBannerUi("后台已跑完，点此刷新", true);
          if (wd.hasBaselineTurnIds && !isGeminiGeneratingInDom()) {
            tryAutoReloadSafely(wd);
          }
          return;
        }
      }

      // 检查页面是否存在挂起待批 Consent Card（只读提示，不自动刷新以免冲掉待点确认卡）
      var pendingConsent =
        typeof document !== "undefined" && document.body
          ? findConsentApprovalTarget(document.body, {
              enabled: true,
              now: Date.now(),
              recentClicks: null,
              ignoreRoot: state.wrap,
            })
          : null;
      if (pendingConsent && pendingConsent.button) {
        finalizeWatchdogOutcome(wd, {
          endedBy: "watchdog_settled",
          hasExtractedText: false,
          settleTurn: false,
        });
        updateStallBannerUi("存在待批确认卡，请确认或点此刷新", true);
        return;
      }

      // 首探/二探未终结 -> 沿用 120s -> 240s 指数退避，共享单轮 3 次上限
      if (probeIdx < WATCHDOG_MAX_PROBES_PER_TURN) {
        var nextDelay =
          WATCHDOG_STREAMING_BACKOFF_MS[
            Math.min(probeIdx, WATCHDOG_STREAMING_BACKOFF_MS.length - 1)
          ];
        scheduleWatchdogTimer(expectedGen, nextDelay);
      } else {
        var endedByTail =
          wd.phase === "awaiting_first_text" ? "idle_before_text" : "idle_streaming";
        finalizeWatchdogOutcome(wd, {
          endedBy: endedByTail,
          watchdogExhausted: true,
          httpStatus: res ? res.status : 0,
          settleTurn: true,
        });
        updateStallBannerUi("响应长时间无进展（探活已达上限），可点此刷新检查", true);
      }
    });
  }

  // -------------------------------------------------------------------------
  // 诊断环形缓冲、脱敏管线、30s 现场冻结、Diagnostic Snapshot 与独立 Shadow DOM 抽屉
  // -------------------------------------------------------------------------

  var DIAG_RING_CAPACITY = 200;
  var DIAG_FREEZE_WINDOW_MS = 30 * 1000;
  var TURN_DIFF_LIMIT = 20;
  var SCRIPT_VERSION = "1.8.5";

  function createDiagRingBuffer(capacity) {
    var cap = isFiniteNum(capacity) && capacity > 0 ? Math.floor(capacity) : DIAG_RING_CAPACITY;
    return {
      capacity: cap,
      items: new Array(cap),
      cursor: 0,
      count: 0,
      seq: 0,
      dropped: 0,
    };
  }

  function sanitizeDiagUrlPath(rawUrl) {
    if (typeof rawUrl !== "string" || !rawUrl) return null;
    var noQuery = rawUrl.split("?")[0].split("#")[0];
    // 剥离路径中的会话 ID (/app/<id>、/gem/<g>/<c>)，仅保留路由模板
    var safePath = noQuery
      .replace(/(\/app\/)[^/]+/g, "$1<redacted>")
      .replace(/(\/gem\/)[^/]+\/[^/]+/g, "$1<redacted>/<redacted>");
    return sanitizeDiagString(safePath);
  }

  function sanitizeDiagString(str) {
    if (typeof str !== "string") return "";
    var s = str;
    // 1. 剥离 URL query 参数（含 f.sid / bl / $httpHeaders / at 等）
    s = s.replace(/\?[^#\s"']*/g, "");
    // 2. 剥离 OAuth / Bearer / Cookie / XSRF / Email 等凭据与标识
    s = s.replace(/ya29\.[A-Za-z0-9._-]+/g, "<redacted_token>");
    s = s.replace(/Bearer\s+[A-Za-z0-9._~+/=-]+/gi, "Bearer <redacted>");
    s = s.replace(/(?:SAPISID|SIDCC|__Secure-[A-Za-z0-9_-]+)=[^;\s&"']+/gi, "<redacted_cookie>");
    s = s.replace(/\b(?:at|SNlM0e|f\.sid|bl)["']?\s*[:=]\s*["']?[^;\s&"',}]+["']?/gi, "<redacted_param>");
    s = s.replace(/(^|[\s;&?])(?:\$|%24)httpHeaders=[^;\s&"']+/gi, "$1<redacted_param>");
    s = s.replace(/[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/g, "<redacted_email>");
    if (s.length > 160) s = s.slice(0, 160);
    return s;
  }

  function projectSafeEvent(raw) {
    if (!raw || typeof raw !== "object") return null;
    var out = {
      seq: isFiniteNum(raw.seq) ? Math.floor(raw.seq) : 0,
      ts: isFiniteNum(raw.ts) ? Math.floor(raw.ts) : 0,
      type: typeof raw.type === "string" ? sanitizeDiagString(raw.type) : "event",
    };
    if (typeof raw.link === "string" && raw.link) {
      out.link = sanitizeDiagString(raw.link);
    }
    if (typeof raw.status === "string" && raw.status) {
      out.status = sanitizeDiagString(raw.status);
    }
    if (typeof raw.diagCode === "string" && raw.diagCode) {
      out.diagCode = sanitizeDiagString(raw.diagCode);
    }
    if (typeof raw.billingRisk === "string" && raw.billingRisk) {
      out.billingRisk = sanitizeDiagString(raw.billingRisk);
    }
    if (typeof raw.completionState === "string" && raw.completionState) {
      out.completionState = sanitizeDiagString(raw.completionState);
    }
    if (typeof raw.endedBy === "string" && raw.endedBy) {
      out.endedBy = sanitizeDiagString(raw.endedBy);
    }
    if (isFiniteNum(raw.probesUsed)) {
      out.probesUsed = Math.floor(raw.probesUsed);
    }
    if (typeof raw.errorName === "string" && raw.errorName) {
      out.errorName = sanitizeDiagString(raw.errorName);
    }
    if (isFiniteNum(raw.httpStatus)) {
      out.httpStatus = Math.floor(raw.httpStatus);
    }
    if (typeof raw.url === "string" && raw.url) {
      out.urlPath = sanitizeDiagUrlPath(raw.url);
    } else if (typeof raw.urlPath === "string" && raw.urlPath) {
      out.urlPath = sanitizeDiagUrlPath(raw.urlPath);
    }
    // 严格白名单：绝不透传 message / stack / prompt / replyText / thoughtText / toolArgs / sessionId / note
    return out;
  }

  function readRingEventsOrdered(ring) {
    if (!ring || !Array.isArray(ring.items)) return [];
    var cap = isFiniteNum(ring.capacity) && ring.capacity > 0 ? Math.floor(ring.capacity) : ring.items.length;
    var count = isFiniteNum(ring.count) && ring.count > 0 ? Math.min(Math.floor(ring.count), cap) : 0;
    var cursor = isFiniteNum(ring.cursor) && ring.cursor >= 0 ? Math.floor(ring.cursor) % cap : 0;
    var start = (cursor - count + cap) % cap;
    var out = [];
    for (var i = 0; i < count; i++) {
      var ev = projectSafeEvent(ring.items[(start + i) % cap]);
      if (ev) out.push(ev);
    }
    return out;
  }

  function freezeDiagnosticWindow(reason, nowMs) {
    // 保留首份异常冻结现场，避免连续漂移/报错冲刷案发前 30s 上下文
    if (state.frozenDiagScene) return;
    var now = isFiniteNum(nowMs) ? nowMs : Date.now();
    var allEvents = readRingEventsOrdered(state.diagRing);
    var cutoff = now - DIAG_FREEZE_WINDOW_MS;
    var winEvents = [];
    for (var i = 0; i < allEvents.length; i++) {
      if (allEvents[i].ts >= cutoff && allEvents[i].ts <= now) {
        winEvents.push(allEvents[i]);
      }
    }
    state.frozenDiagScene = {
      reason: sanitizeDiagString(String(reason || "anomaly")),
      frozenAt: now,
      windowMs: DIAG_FREEZE_WINDOW_MS,
      events: winEvents,
    };
  }

  function unfreezeDiagnosticWindow() {
    state.frozenDiagScene = null;
    if (state.drawerOpen) {
      renderDiagnosticDrawer();
    }
  }

  function recordDiagnosticEvent(type, meta, nowMs) {
    if (!state.diagRing) state.diagRing = createDiagRingBuffer(DIAG_RING_CAPACITY);
    var ring = state.diagRing;
    var now = isFiniteNum(nowMs) ? nowMs : Date.now();
    ring.seq += 1;
    var raw = Object.assign({ seq: ring.seq, ts: now, type: type }, meta || {});
    var safe = projectSafeEvent(raw);
    if (!safe) return null;

    ring.items[ring.cursor] = safe;
    ring.cursor = (ring.cursor + 1) % ring.capacity;
    if (ring.count < ring.capacity) {
      ring.count += 1;
    } else {
      ring.dropped += 1;
    }

    var shouldFreeze =
      type === "protocol_drift" ||
      type === "soft_error" ||
      type === "transport_error" ||
      (type === "watchdog_outcome" &&
        safe.completionState &&
        safe.completionState !== "completed");
    if (shouldFreeze) {
      freezeDiagnosticWindow(type, now);
    }
    if (state.drawerOpen) {
      renderDiagnosticDrawer();
    }
    return safe;
  }

  function projectSafeStages(stages) {
    if (!stages || typeof stages !== "object") return null;
    return {
      toFirstThoughtMs: isFiniteNum(stages.toFirstThoughtMs) ? Math.round(stages.toFirstThoughtMs) : null,
      toFirstTextMs: isFiniteNum(stages.toFirstTextMs) ? Math.round(stages.toFirstTextMs) : null,
      generationMs: isFiniteNum(stages.generationMs) ? Math.round(stages.generationMs) : null,
      tailMs: isFiniteNum(stages.tailMs) ? Math.round(stages.tailMs) : null,
      totalMs: isFiniteNum(stages.totalMs) ? Math.round(stages.totalMs) : null,
    };
  }

  function projectSafeTurnDiff(raw) {
    if (!raw || typeof raw !== "object") return null;
    return {
      seq: isFiniteNum(raw.seq) ? Math.floor(raw.seq) : 0,
      ts: isFiniteNum(raw.ts) ? Math.floor(raw.ts) : 0,
      expectedMode: isFiniteNum(raw.expectedMode) ? Math.floor(raw.expectedMode) : null,
      expectedLevel:
        isFiniteNum(raw.expectedLevel) || raw.expectedLevel === "native"
          ? raw.expectedLevel
          : null,
      actualCompletionState:
        typeof raw.actualCompletionState === "string"
          ? sanitizeDiagString(raw.actualCompletionState)
          : "completed",
      diagCode: typeof raw.diagCode === "string" ? sanitizeDiagString(raw.diagCode) : null,
      billingRisk:
        typeof raw.billingRisk === "string" ? sanitizeDiagString(raw.billingRisk) : null,
      stages: projectSafeStages(raw.stages),
      turnBurn: isFiniteNum(raw.turnBurn) ? Math.round(raw.turnBurn) : null,
      totalTokens: isFiniteNum(raw.totalTokens) ? Math.round(raw.totalTokens) : 0,
      imageCount: isFiniteNum(raw.imageCount) ? Math.floor(raw.imageCount) : 0,
      unknownAttachCount: isFiniteNum(raw.unknownAttachCount)
        ? Math.floor(raw.unknownAttachCount)
        : 0,
      isAnomaly: raw.isAnomaly === true,
    };
  }

  function recordTurnDiffEntry(entry) {
    if (!Array.isArray(state.turnDiffHistory)) state.turnDiffHistory = [];
    var safe = projectSafeTurnDiff(entry);
    if (!safe) return;
    state.turnDiffHistory.push(safe);
    if (state.turnDiffHistory.length > TURN_DIFF_LIMIT) {
      state.turnDiffHistory = state.turnDiffHistory.slice(-TURN_DIFF_LIMIT);
    }
    if (state.drawerOpen) {
      renderDiagnosticDrawer();
    }
  }

  function projectSafeLinkHealth(lh) {
    var names = ["processSession", "batchexecute", "L5adhe"];
    var out = {};
    for (var i = 0; i < names.length; i++) {
      var name = names[i];
      var src = lh && lh[name] ? lh[name] : null;
      out[name] = {
        status: src && typeof src.status === "string" ? sanitizeDiagString(src.status) : "idle",
        consecutiveMisses:
          src && isFiniteNum(src.consecutiveMisses) ? Math.floor(src.consecutiveMisses) : 0,
        lastHitAt: src && isFiniteNum(src.lastHitAt) ? Math.floor(src.lastHitAt) : 0,
        lastMissAt: src && isFiniteNum(src.lastMissAt) ? Math.floor(src.lastMissAt) : 0,
      };
    }
    return out;
  }

  function buildDiagnosticSnapshot(sourceState) {
    var s = sourceState && typeof sourceState === "object" ? sourceState : {};
    var allowedModes = DEFAULT_ALLOWED_MODES.slice();
    if (s.lockDailyMode === true && allowedModes.indexOf(DAILY_MODEL_MODE) === -1) {
      allowedModes.push(DAILY_MODEL_MODE);
    }

    var pools = [];
    var entries = s.lastOk && Array.isArray(s.lastOk.entries) ? s.lastOk.entries : [];
    for (var i = 0; i < entries.length; i++) {
      var e = entries[i];
      if (!e || !isFiniteNum(e.type)) continue;
      pools.push({
        type: e.type,
        label: typeof e.label === "string" ? sanitizeDiagString(e.label) : "配额 #" + e.type,
        isGxu: !!e.isGxu,
        used: isFiniteNum(e.used) ? e.used : null,
        remainingCredits: isFiniteNum(e.remainingCredits) ? e.remainingCredits : null,
        totalCredits: isFiniteNum(e.totalCredits) ? e.totalCredits : null,
        resetAtMs: isFiniteNum(e.resetAtMs) ? e.resetAtMs : null,
      });
    }

    var bf =
      s.diagState && s.diagState.burnRateForecast
        ? {
            effectiveTurnBurn: isFiniteNum(s.diagState.burnRateForecast.effectiveTurnBurn)
              ? s.diagState.burnRateForecast.effectiveTurnBurn
              : null,
            sampleCount: isFiniteNum(s.diagState.burnRateForecast.sampleCount)
              ? Math.floor(s.diagState.burnRateForecast.sampleCount)
              : 0,
            estimatedTurnsTo90: isFiniteNum(s.diagState.burnRateForecast.estimatedTurnsTo90)
              ? Math.floor(s.diagState.burnRateForecast.estimatedTurnsTo90)
              : null,
            willHit90BeforeReset: s.diagState.burnRateForecast.willHit90BeforeReset === true,
            resetRemainingMs: isFiniteNum(s.diagState.burnRateForecast.resetRemainingMs)
              ? Math.floor(s.diagState.burnRateForecast.resetRemainingMs)
              : null,
          }
        : null;

    var rawDiffs = Array.isArray(s.turnDiffHistory) ? s.turnDiffHistory.slice(-TURN_DIFF_LIMIT) : [];
    var turnDiffs = [];
    for (var d = 0; d < rawDiffs.length; d++) {
      var safeDiff = projectSafeTurnDiff(rawDiffs[d]);
      if (safeDiff) turnDiffs.push(safeDiff);
    }

    var ca = s.consentAudit && typeof s.consentAudit === "object" ? s.consentAudit : {};
    var consentAudit = {
      alwaysCount: isFiniteNum(ca.alwaysCount) ? Math.floor(ca.alwaysCount) : 0,
      onceCount: isFiniteNum(ca.onceCount) ? Math.floor(ca.onceCount) : 0,
      cooldownSkipped: isFiniteNum(ca.cooldownSkipped) ? Math.floor(ca.cooldownSkipped) : 0,
      circuitBreakerCount: isFiniteNum(ca.circuitBreakerCount)
        ? Math.floor(ca.circuitBreakerCount)
        : 0,
      lastApprovedAt: isFiniteNum(ca.lastApprovedAt) ? Math.floor(ca.lastApprovedAt) : 0,
    };

    var ringEvents = readRingEventsOrdered(s.diagRing);
    var ringSummary = {
      capacity:
        s.diagRing && isFiniteNum(s.diagRing.capacity)
          ? Math.floor(s.diagRing.capacity)
          : DIAG_RING_CAPACITY,
      count: ringEvents.length,
      seq: s.diagRing && isFiniteNum(s.diagRing.seq) ? Math.floor(s.diagRing.seq) : 0,
      dropped: s.diagRing && isFiniteNum(s.diagRing.dropped) ? Math.floor(s.diagRing.dropped) : 0,
      events: ringEvents,
    };

    var frozenScene = null;
    if (s.frozenDiagScene && typeof s.frozenDiagScene === "object") {
      var fEvents = [];
      var rawFEvents = Array.isArray(s.frozenDiagScene.events) ? s.frozenDiagScene.events : [];
      for (var fe = 0; fe < rawFEvents.length; fe++) {
        var safeFe = projectSafeEvent(rawFEvents[fe]);
        if (safeFe) fEvents.push(safeFe);
      }
      frozenScene = {
        reason:
          typeof s.frozenDiagScene.reason === "string"
            ? sanitizeDiagString(s.frozenDiagScene.reason)
            : "anomaly",
        frozenAt: isFiniteNum(s.frozenDiagScene.frozenAt)
          ? Math.floor(s.frozenDiagScene.frozenAt)
          : 0,
        windowMs: DIAG_FREEZE_WINDOW_MS,
        events: fEvents,
      };
    }

    var ctxSource =
      s.sessionCache && s.currentSessionId && s.sessionCache[s.currentSessionId]
        ? s.sessionCache[s.currentSessionId]
        : s.sessionDraft && typeof s.sessionDraft === "object"
        ? s.sessionDraft
        : null;
    var ctxComputed =
      ctxSource && typeof computeSessionEffectiveTokens === "function"
        ? computeSessionEffectiveTokens(ctxSource)
        : { totalTokens: 0, imageCount: 0, unknownAttachCount: 0 };
    var contextSummary = {
      totalTokens: isFiniteNum(ctxComputed.totalTokens)
        ? Math.round(ctxComputed.totalTokens)
        : 0,
      imageCount: isFiniteNum(ctxComputed.imageCount)
        ? Math.floor(ctxComputed.imageCount)
        : 0,
      unknownAttachCount: isFiniteNum(ctxComputed.unknownAttachCount)
        ? Math.floor(ctxComputed.unknownAttachCount)
        : 0,
      audioDetected: !!(
        ctxComputed.hasAudioAttachment ||
        (ctxSource && ctxSource.hasAudioAttachment)
      ),
    };

    return {
      schemaVersion: "phase2-v1",
      scriptVersion: SCRIPT_VERSION,
      exportedAt: Date.now(),
      highLock: {
        enabled: s.lockHigh !== false,
        allowedModes: allowedModes,
        protocolDrift: s.protocolDrift === true,
        idleCutBeforeTextCount: isFiniteNum(s.idleCutBeforeTextCount)
          ? Math.floor(s.idleCutBeforeTextCount)
          : 0,
        linkHealth: projectSafeLinkHealth(s.linkHealth),
      },
      protocolFingerprint: {
        processSessionPath: [1, 8, 5, 1],
        tunnelHeaderFields: [15, 16],
        jspbSlots: [14, 15],
        prefRpc: PREF_RPCID,
      },
      quota: {
        subscriptionTier:
          s.lastOk && typeof s.lastOk.subscriptionTier === "string"
            ? sanitizeDiagString(s.lastOk.subscriptionTier)
            : null,
        useOverageAiCredits: !!(s.lastOk && s.lastOk.useOverageAiCredits),
        pools: pools,
        burnRateForecast: bf,
      },
      context: contextSummary,
      timing: {
        activeStages:
          s.activeTurnTiming && s.activeTurnTiming.stages
            ? projectSafeStages(s.activeTurnTiming.stages)
            : null,
        lastStages:
          s.lastTurnTiming && s.lastTurnTiming.stages
            ? projectSafeStages(s.lastTurnTiming.stages)
            : null,
      },
      turnDiffs: turnDiffs,
      consentAudit: consentAudit,
      ringBuffer: ringSummary,
      frozenScene: frozenScene,
    };
  }

  // -------------------------------------------------------------------------
  // 渐进披露式独立 Shadow DOM 诊断抽屉（严格零禁止 DOM 属性）
  // -------------------------------------------------------------------------

  var DRAWER_CSS =
    ":host{all:initial;position:fixed;right:18px;bottom:18px;z-index:2147483647;" +
    "font-family:system-ui,-apple-system,sans-serif;font-size:12px;color:#1f1f1f}" +
    ".drawer{width:380px;max-width:calc(100vw - 36px);max-height:72vh;overflow-y:auto;background:#ffffff;" +
    "border:1px solid #dadce0;border-radius:14px;box-shadow:0 8px 28px rgba(0,0,0,.18);" +
    "padding:12px;display:flex;flex-direction:column;gap:10px}" +
    ".drawer-head{display:flex;align-items:center;justify-content:space-between;gap:8px}" +
    ".drawer-title{font-size:13px;font-weight:600}" +
    ".drawer-actions{display:flex;gap:6px}" +
    ".drawer-btn{border:1px solid #dadce0;background:#f8f9fa;border-radius:8px;padding:4px 8px;font-size:11px;cursor:pointer}" +
    ".drawer-sec{border:1px solid #e8eaed;border-radius:10px;padding:8px;display:flex;flex-direction:column;gap:4px}" +
    ".drawer-sec-title{font-size:11px;font-weight:600;color:#5f6368}" +
    ".drawer-row{font-size:11px;line-height:1.4;display:flex;justify-content:space-between;gap:8px}" +
    ".drawer-row.anomaly{color:#c5221f;background:rgba(197,34,31,.08);padding:2px 4px;border-radius:6px}";

  function clearNodeChildren(node) {
    if (!node) return;
    if (typeof node.replaceChildren === "function") {
      node.replaceChildren();
      return;
    }
    while (node.firstChild) {
      node.removeChild(node.firstChild);
    }
  }

  function makeDrawerEl(tag, cls, text) {
    var n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text != null) n.textContent = String(text);
    return n;
  }

  function ensureDiagnosticDrawerMounted() {
    if (state.drawerHost && document.body && document.body.contains(state.drawerHost)) {
      return;
    }
    if (!document.body) return;
    var host = makeDrawerEl("div", "gemini-diag-drawer-host");
    if (typeof host.attachShadow !== "function") return;
    var root = host.attachShadow({ mode: "open" });
    var style = document.createElement("style");
    style.textContent = DRAWER_CSS;
    root.appendChild(style);

    var panel = makeDrawerEl("div", "drawer");
    var head = makeDrawerEl("div", "drawer-head");
    var title = makeDrawerEl("span", "drawer-title", "工程驾驶舱诊断抽屉");
    var actions = makeDrawerEl("div", "drawer-actions");

    var copyBtn = makeDrawerEl("button", "drawer-btn", "复制快照");
    copyBtn.setAttribute("type", "button");
    copyBtn.setAttribute("data-gub-action", "copy-snapshot");
    copyBtn.addEventListener("click", function (e) {
      e.stopPropagation();
      exportDiagnosticSnapshotCopy();
    });

    var dlBtn = makeDrawerEl("button", "drawer-btn", "导出 JSON");
    dlBtn.setAttribute("type", "button");
    dlBtn.setAttribute("data-gub-action", "download-snapshot");
    dlBtn.addEventListener("click", function (e) {
      e.stopPropagation();
      exportDiagnosticSnapshotDownload();
    });

    var closeBtn = makeDrawerEl("button", "drawer-btn", "收起");
    closeBtn.setAttribute("type", "button");
    closeBtn.setAttribute("data-gub-action", "close-drawer");
    closeBtn.addEventListener("click", function (e) {
      e.stopPropagation();
      toggleDiagnosticDrawer(false);
    });

    actions.appendChild(copyBtn);
    actions.appendChild(dlBtn);
    actions.appendChild(closeBtn);
    head.appendChild(title);
    head.appendChild(actions);

    var content = makeDrawerEl("div", "drawer-content");
    panel.appendChild(head);
    panel.appendChild(content);
    root.appendChild(panel);
    document.body.appendChild(host);

    state.drawerHost = host;
    state.drawerContent = content;
  }

  function renderDiagnosticDrawer() {
    if (!state.drawerOpen || !state.drawerContent) return;
    var snap = buildDiagnosticSnapshot(state);
    clearNodeChildren(state.drawerContent);

    // 1. 三链路健康矩阵与模式白名单
    var sec1 = makeDrawerEl("div", "drawer-sec");
    sec1.appendChild(
      makeDrawerEl(
        "div",
        "drawer-sec-title",
        "三链路健康矩阵 · 白名单模式 [" + snap.highLock.allowedModes.join(", ") + "]"
      )
    );
    var links = ["processSession", "batchexecute", "L5adhe"];
    for (var i = 0; i < links.length; i++) {
      var ln = links[i];
      var le = snap.highLock.linkHealth[ln];
      var isErr = le.consecutiveMisses >= 2;
      var row = makeDrawerEl("div", isErr ? "drawer-row anomaly" : "drawer-row");
      row.appendChild(makeDrawerEl("span", null, ln));
      row.appendChild(
        makeDrawerEl(
          "span",
          null,
          le.status + " (连失 " + le.consecutiveMisses + ")"
        )
      );
      sec1.appendChild(row);
    }
    state.drawerContent.appendChild(sec1);

    // 2. 4 阶段计时 + Burn-Rate Forecast
    var sec2 = makeDrawerEl("div", "drawer-sec");
    sec2.appendChild(makeDrawerEl("div", "drawer-sec-title", "4 阶段计时 & Burn-Rate Forecast"));
    var stg = snap.timing.activeStages || snap.timing.lastStages;
    sec2.appendChild(
      makeDrawerEl(
        "div",
        "drawer-row",
        stg
          ? "首思考 " +
              (stg.toFirstThoughtMs != null ? stg.toFirstThoughtMs + "ms" : "—") +
              " · 首正文 " +
              (stg.toFirstTextMs != null ? stg.toFirstTextMs + "ms" : "—") +
              " · 生成 " +
              (stg.generationMs != null ? stg.generationMs + "ms" : "—") +
              " · 总计 " +
              stg.totalMs +
              "ms"
          : "暂无轮次计时样本"
      )
    );
    var bf = snap.quota.burnRateForecast;
    sec2.appendChild(
      makeDrawerEl(
        "div",
        "drawer-row",
        bf
          ? "燃尽预测：约剩 " +
              bf.estimatedTurnsTo90 +
              " 轮达 90%" +
              (bf.willHit90BeforeReset ? "（早于重置）" : "")
          : "燃尽预测：暂无有效扣点样本"
      )
    );
    state.drawerContent.appendChild(sec2);

    // 3. 预期 vs 实得 近 20 轮差分流水
    var sec3 = makeDrawerEl("div", "drawer-sec");
    sec3.appendChild(makeDrawerEl("div", "drawer-sec-title", "预期 vs 实得（近 20 轮差分流水）"));
    if (!snap.turnDiffs.length) {
      sec3.appendChild(makeDrawerEl("div", "drawer-row", "暂无已结算轮次"));
    } else {
      for (var d = snap.turnDiffs.length - 1; d >= 0; d--) {
        var td = snap.turnDiffs[d];
        var dRow = makeDrawerEl("div", td.isAnomaly ? "drawer-row anomaly" : "drawer-row");
        var totalMsTxt =
          td.stages && td.stages.totalMs != null ? td.stages.totalMs + "ms" : "—";
        var burnTxt = td.turnBurn != null ? String(td.turnBurn) : "—";
        var ctxTxt =
          td.totalTokens +
          "t/" +
          td.imageCount +
          "img" +
          (td.unknownAttachCount > 0 ? "/?" + td.unknownAttachCount : "");
        dRow.appendChild(
          makeDrawerEl(
            "span",
            null,
            "预期 M" +
              (td.expectedMode != null ? td.expectedMode : "?") +
              "/L" +
              (td.expectedLevel != null ? td.expectedLevel : "?") +
              " · " +
              totalMsTxt +
              " · 燃 " +
              burnTxt
          )
        );
        dRow.appendChild(
          makeDrawerEl(
            "span",
            null,
            "实得 " +
              td.actualCompletionState +
              (td.diagCode ? " [" + td.diagCode + "]" : "") +
              (td.billingRisk ? " · " + td.billingRisk : "") +
              " · " +
              ctxTxt
          )
        );
        sec3.appendChild(dRow);
      }
    }
    state.drawerContent.appendChild(sec3);

    // 4. 确认卡零参数审计计数 & 30s 冻结现场
    var sec4 = makeDrawerEl("div", "drawer-sec");
    sec4.appendChild(makeDrawerEl("div", "drawer-sec-title", "确认卡零参数审计 & 30s 冻结现场"));
    var ca = snap.consentAudit;
    var lastAtTxt =
      ca.lastApprovedAt > 0
        ? new Date(ca.lastApprovedAt).toISOString().slice(11, 19)
        : "暂无";
    sec4.appendChild(
      makeDrawerEl(
        "div",
        "drawer-row",
        "确认卡放行：持久 " +
          ca.alwaysCount +
          " · 单次 " +
          ca.onceCount +
          " · 冷却跳过 " +
          ca.cooldownSkipped +
          " · 熔断 " +
          ca.circuitBreakerCount +
          " · 最近 " +
          lastAtTxt
      )
    );
    var freezeRow = makeDrawerEl(
      "div",
      snap.frozenScene ? "drawer-row anomaly" : "drawer-row"
    );
    freezeRow.appendChild(
      makeDrawerEl(
        "span",
        null,
        snap.frozenScene
          ? "已冻结前 30s 现场（原因：" +
              snap.frozenScene.reason +
              "，事件 " +
              snap.frozenScene.events.length +
              " 条）"
          : "环形缓冲：" + snap.ringBuffer.count + "/" + snap.ringBuffer.capacity + " 条（无冻结异常）"
      )
    );
    if (snap.frozenScene) {
      var unfreezeBtn = makeDrawerEl("button", "drawer-btn", "解除冻结");
      unfreezeBtn.setAttribute("type", "button");
      unfreezeBtn.setAttribute("data-gub-action", "unfreeze-scene");
      unfreezeBtn.addEventListener("click", function (e) {
        e.stopPropagation();
        unfreezeDiagnosticWindow();
      });
      freezeRow.appendChild(unfreezeBtn);
    }
    sec4.appendChild(freezeRow);
    state.drawerContent.appendChild(sec4);
  }

  function toggleDiagnosticDrawer(forceOpen) {
    var next = forceOpen !== undefined ? !!forceOpen : !state.drawerOpen;
    state.drawerOpen = next;
    if (next) {
      ensureDiagnosticDrawerMounted();
      if (state.drawerHost) state.drawerHost.style.display = "block";
      renderDiagnosticDrawer();
    } else if (state.drawerHost) {
      state.drawerHost.style.display = "none";
    }
  }

  function exportDiagnosticSnapshotCopy() {
    var json = JSON.stringify(buildDiagnosticSnapshot(state), null, 2);
    try {
      if (
        typeof navigator !== "undefined" &&
        navigator.clipboard &&
        typeof navigator.clipboard.writeText === "function"
      ) {
        var res = navigator.clipboard.writeText(json);
        if (res && typeof res.then === "function") {
          res.then(
            function () {
              flashFootHint("已复制脱敏诊断快照");
            },
            function () {
              flashFootHint("复制失败，请改点「导出 JSON」");
            }
          );
        } else {
          flashFootHint("已复制脱敏诊断快照");
        }
      } else {
        flashFootHint("当前环境不支持剪贴板，请点「导出 JSON」");
      }
    } catch (e) {
      flashFootHint("复制失败，请改点「导出 JSON」");
    }
    return json;
  }

  function exportDiagnosticSnapshotDownload() {
    var json = JSON.stringify(buildDiagnosticSnapshot(state), null, 2);
    try {
      if (
        typeof Blob !== "undefined" &&
        typeof URL !== "undefined" &&
        typeof URL.createObjectURL === "function" &&
        typeof document !== "undefined"
      ) {
        var blob = new Blob([json], { type: "application/json" });
        var objUrl = URL.createObjectURL(blob);
        var a = document.createElement("a");
        a.href = objUrl;
        a.download = "gemini-diagnostic-snapshot-" + Date.now() + ".json";
        if (typeof a.click === "function") a.click();
        if (typeof URL.revokeObjectURL === "function") {
          setTimeout(function () {
            URL.revokeObjectURL(objUrl);
          }, 1000);
        }
      }
      flashFootHint("已导出脱敏诊断快照");
    } catch (e) {
      /* fail-open */
    }
    return json;
  }

  // -------------------------------------------------------------------------
  // 额度运行时与配置持久化（usage-runtime）
  // -------------------------------------------------------------------------

  function loadPrefs() {
    try {
      var parsed = JSON.parse(localStorage.getItem(STORAGE_KEY) || "{}");
      return parsed && typeof parsed === "object" && !Array.isArray(parsed)
        ? parsed
        : {};
    } catch (e) {
      return {};
    }
  }

  function logHighLock(msg) {
    try {
      if (typeof console !== "undefined" && typeof console.info === "function") {
        console.info("[HighLock] " + msg);
      }
    } catch (e) {
      /* ignore */
    }
  }

  function logConsentAutoApprove(msg) {
    try {
      if (typeof console !== "undefined" && typeof console.info === "function") {
        console.info("[ConsentAutoApprove] " + msg);
      }
    } catch (e) {
      /* ignore */
    }
  }

  function savePrefs(patch) {
    try {
      localStorage.setItem(
        STORAGE_KEY,
        JSON.stringify(Object.assign(loadPrefs(), patch))
      );
    } catch (e) {
      /* 隐私模式下忽略 */
    }
  }

  function savePosition(pos) {
    try {
      var prefs = loadPrefs();
      delete prefs.left;
      delete prefs.top;
      delete prefs.bottom;
      prefs.right = Math.round(window.innerWidth - pos.right);
      prefs.vAnchor = state.vAnchor;
      prefs.anchorY = Math.round(pos.y);
      if (state.vAnchor === "bottom") {
        prefs.bottom = Math.round(window.innerHeight - pos.y);
      }
      localStorage.setItem(STORAGE_KEY, JSON.stringify(prefs));
    } catch (e) {
      /* 隐私模式下忽略 */
    }
  }

  function readTokens() {
    var g = window.WIZ_global_data;
    if (!g || typeof g.SNlM0e !== "string" || !g.SNlM0e) return null;
    return {
      at: g.SNlM0e,
      fSid: typeof g.FdrFJe === "string" ? g.FdrFJe : "",
      bl: typeof g.cfb2h === "string" ? g.cfb2h : "",
    };
  }

  function fetchUsage(force) {
    if (!force && state.usageInFlightPromise) {
      return state.usageInFlightPromise;
    }
    if (force && state.usageInFlightPromise) {
      if (state.usageInFlightTimeout) {
        clearTimeout(state.usageInFlightTimeout);
        state.usageInFlightTimeout = null;
      }
      if (state.usageInFlightCtrl) {
        try {
          state.usageInFlightCtrl.abort();
        } catch (eAbort) {
          /* ignore */
        }
        state.usageInFlightCtrl = null;
      }
      state.usageInFlightPromise = null;
    }

    var seq = ++state.usageReqSeq;
    var tokens = readTokens();
    if (!tokens) {
      return Promise.resolve({
        seq: seq,
        error: "未找到登录会话，请确认已登录 Gemini",
      });
    }
    var url = buildRequestUrl({
      authuser: authuserFromPath(location.pathname, location.search),
      fSid: tokens.fSid,
      bl: tokens.bl,
      hl: "en",
      reqid: Math.floor(Math.random() * 900000 + 100000),
    });
    var body = buildRequestBody({ at: tokens.at, rpcid: RPCID, args: "[]" });

    var ctrl =
      typeof AbortController !== "undefined" ? new AbortController() : null;
    var timedOut = false;
    var timeoutId = ctrl
      ? setTimeout(function () {
          timedOut = true;
          ctrl.abort();
        }, FETCH_TIMEOUT_MS)
      : null;

    var p;
    p = fetch(url, {
      method: "POST",
      headers: {
        "Content-Type": "application/x-www-form-urlencoded;charset=UTF-8",
      },
      body: body,
      credentials: "include",
      signal: ctrl ? ctrl.signal : undefined,
    })
      .then(function (r) {
        return r.text().then(function (t) {
          return { status: r.status, text: t };
        });
      })
      .then(function (res) {
        if (timeoutId) clearTimeout(timeoutId);
        if (state.usageInFlightPromise === p) {
          state.usageInFlightPromise = null;
          state.usageInFlightCtrl = null;
          state.usageInFlightTimeout = null;
        }
        if (res.status !== 200) return { seq: seq, error: "接口返回 HTTP " + res.status };
        var payload = parseBatchexecuteResponse(res.text);
        if (payload === null) {
          return { seq: seq, error: "接口结构已变化（可能被 Google 改版）" };
        }
        var usage = parseUsage(payload);
        if (!usage) return { seq: seq, error: "接口结构已变化（可能被 Google 改版）" };
        if (!usage.entries.length) return { seq: seq, error: "接口未返回预算池数据" };
        return { seq: seq, usage: usage };
      })
      .catch(function (e) {
        if (timeoutId) clearTimeout(timeoutId);
        if (state.usageInFlightPromise === p) {
          state.usageInFlightPromise = null;
          state.usageInFlightCtrl = null;
          state.usageInFlightTimeout = null;
        }
        var isAbort = e && e.name === "AbortError";
        if (isAbort && !timedOut) {
          return { seq: seq, aborted: true };
        }
        return {
          seq: seq,
          error: isAbort
            ? "请求超时（" + FETCH_TIMEOUT_MS / 1000 + "s）"
            : "请求失败：" + (e && e.message ? e.message : e),
        };
      });

    state.usageInFlightPromise = p;
    state.usageInFlightCtrl = ctrl;
    state.usageInFlightTimeout = timeoutId;
    return p;
  }

  function syncHighPreference() {
    try {
      var tokens = readTokens();
      if (!tokens) return Promise.resolve(false);
      state.prefSynced = true;
      var au = authuserFromPath(location.pathname, location.search);
      var url = buildRequestUrl({
        authuser: au,
        rpcid: PREF_RPCID,
        sourcePath: "/u/" + au + "/app",
        fSid: tokens.fSid,
        bl: tokens.bl,
        hl: "en",
        reqid: Math.floor(Math.random() * 900000 + 100000),
      });
      var sparse = new Array(265);
      for (var i = 0; i < 264; i++) sparse[i] = null;
      sparse[264] = DEFAULT_TARGET_LEVEL;
      var body = buildRequestBody({
        at: tokens.at,
        rpcid: PREF_RPCID,
        args: JSON.stringify([sparse, null, [265]]),
      });
      logHighLock(
        "syncHighPreference -> L5adhe [265]=" +
          DEFAULT_TARGET_LEVEL +
          " (source-path=/u/" +
          au +
          "/app)"
      );
      return fetch(url, {
        method: "POST",
        headers: {
          "Content-Type": "application/x-www-form-urlencoded;charset=UTF-8",
        },
        body: body,
        credentials: "include",
      }).then(
        function (r) {
          logHighLock("syncHighPreference done (HTTP " + (r ? r.status : "?") + ")");
          return true;
        },
        function () {
          logHighLock("syncHighPreference failed (ignored)");
          return false;
        }
      );
    } catch (e) {
      return Promise.resolve(false);
    }
  }

  function scheduleRefresh(delayMs) {
    if (!state.wrap) return;
    if (state.debounceTimer) clearTimeout(state.debounceTimer);
    state.debounceTimer = setTimeout(function () {
      state.debounceTimer = null;
      if (!state.wrap) return;
      render(true);
    }, delayMs || 2500);
  }

  function maybeSyncPrefOnce() {
    if (state.lockHigh && !state.prefSynced && readTokens()) {
      state.prefSynced = true;
      syncHighPreference();
    }
  }

  // -------------------------------------------------------------------------
  // 会话生命周期、独立存储 (LRU 50)、SPA 路由同步与轮次状态机（session）
  // -------------------------------------------------------------------------

  function promoteDraftToSession(targetSid, epoch) {
    if (!targetSid) return false;
    var useEpoch = epoch != null ? epoch : state.draftEpoch;
    var epKeys = Object.keys(state.draftPromotedMap);
    if (epKeys.length >= 20 && !(useEpoch in state.draftPromotedMap)) {
      delete state.draftPromotedMap[epKeys[0]];
    }
    state.draftPromotedMap[useEpoch] = targetSid;
    if (state.draftMentionInjectedEpoch === useEpoch) {
      markSessionMentionInjectedById(targetSid);
    }
    if (useEpoch !== state.draftEpoch) return false;

    var draft = state.sessionDraft;
    var hasDraftContent =
      draft.turns > 0 ||
      (draft.mediaTokens || 0) > 0 ||
      (draft.textTokens || 0) > 0 ||
      (draft.thoughtTokens || 0) > 0 ||
      (draft.domFloorTokens || 0) > 0 ||
      (draft.imageCount || 0) > 0 ||
      (draft.unknownAttachCount || 0) > 0 ||
      !!draft.hasAudioAttachment;
    var promotedInFlight = false;
    if (hasDraftContent) {
      var snap = Object.assign({}, draft);
      writeSessionRecord(
        targetSid,
        function (cur, now) {
          var base = cur || createEmptySessionStats();
          base.turns = (base.turns || 0) + (snap.turns || 0);
          if (snap.lastDurationMs != null) base.lastDurationMs = snap.lastDurationMs;
          base.totalDurationMs = (base.totalDurationMs || 0) + (snap.totalDurationMs || 0);
          base.textTokens = (base.textTokens || 0) + (snap.textTokens || 0);
          base.thoughtTokens = (base.thoughtTokens || 0) + (snap.thoughtTokens || 0);
          base.mediaTokens = (base.mediaTokens || 0) + (snap.mediaTokens || 0);
          base.historyMediaTokens = Math.max(
            base.historyMediaTokens || 0,
            snap.historyMediaTokens || 0
          );
          base.domFloorTokens = Math.max(
            base.domFloorTokens || 0,
            snap.domFloorTokens || 0
          );
          base.unknownHistoryAttachCount = Math.max(
            base.unknownHistoryAttachCount || 0,
            snap.unknownHistoryAttachCount || 0
          );
          base.imageCount = (base.imageCount || 0) + (snap.imageCount || 0);
          base.historyImageCount = Math.max(
            base.historyImageCount || 0,
            snap.historyImageCount || 0
          );
          base.unknownAttachCount =
            (base.unknownAttachCount || 0) + (snap.unknownAttachCount || 0);
          if (snap.hasAudioAttachment) base.hasAudioAttachment = true;
          base.updatedAt = now;
          return base;
        },
        Date.now()
      );
    }
    if (state.turnInFlight && state.turnSessionId === null) {
      state.turnSessionId = targetSid;
      promotedInFlight = true;
    }
    state.sessionDraft = createEmptySessionStats();
    return promotedInFlight;
  }

  function applyContextRecordPatch(sessionId, updater) {
    var now = Date.now();
    if (sessionId) {
      writeSessionRecord(
        sessionId,
        function (cur, ts) {
          var base = cur || createEmptySessionStats();
          var next = updater(base, ts);
          if (!next) return base;
          next.updatedAt = ts;
          return next;
        },
        now
      );
      if (sessionId === state.currentSessionId) {
        renderSessionBar();
      }
    } else {
      var nextDraft = updater(Object.assign({}, state.sessionDraft), now);
      if (nextDraft) {
        nextDraft.updatedAt = now;
        state.sessionDraft = nextDraft;
        renderSessionBar();
      }
    }
  }

  function mergeHistoryTurns(sessionId, hist) {
    var map = state.historyTurnMap[sessionId];
    if (map) {
      // 刷新键序以维持真 LRU 淘汰
      delete state.historyTurnMap[sessionId];
      state.historyTurnMap[sessionId] = map;
    } else {
      var existingSids = Object.keys(state.historyTurnMap);
      if (existingSids.length >= SESSION_LRU_LIMIT) {
        delete state.historyTurnMap[existingSids[0]];
      }
      map = {};
      state.historyTurnMap[sessionId] = map;
    }
    var entries = Array.isArray(hist.turnEntries) ? hist.turnEntries : [];
    for (var i = 0; i < entries.length; i++) {
      var e = entries[i];
      if (!e || !e.turnId) continue;
      map[e.turnId] = e;
    }
    var ids = Object.keys(map);
    var totalText = 0;
    var totalThought = 0;
    var totalMedia = 0;
    var totalUnknownAttach = 0;
    var totalImages = 0;
    var anyAudio = !!hist.hasAudioAttachment;
    for (var j = 0; j < ids.length; j++) {
      var item = map[ids[j]];
      totalText += item.textTokens || 0;
      totalThought += item.thoughtTokens || 0;
      totalMedia += item.historyMediaTokens || 0;
      totalUnknownAttach += item.unknownHistoryAttachCount || 0;
      totalImages += item.imageCount || 0;
      if (item.hasAudioAttachment) anyAudio = true;
    }
    return {
      turnsCount: Math.max(ids.length, hist.turnsCount || 0),
      textTokens: Math.max(totalText, hist.textTokens || 0),
      thoughtTokens: Math.max(totalThought, hist.thoughtTokens || 0),
      historyMediaTokens: Math.max(totalMedia, hist.historyMediaTokens || 0),
      unknownHistoryAttachCount: Math.max(
        totalUnknownAttach,
        hist.unknownHistoryAttachCount || 0
      ),
      historyImageCount: Math.max(totalImages, hist.imageCount || 0),
      hasAudioAttachment: anyAudio,
    };
  }

  function createEmptySessionStats() {
    return {
      turns: 0,
      lastDurationMs: null,
      totalDurationMs: 0,
      textTokens: 0,
      thoughtTokens: 0,
      mediaTokens: 0,
      historyMediaTokens: 0,
      domFloorTokens: 0,
      unknownHistoryAttachCount: 0,
      imageCount: 0,
      historyImageCount: 0,
      unknownAttachCount: 0,
      hasAudioAttachment: false,
      updatedAt: 0,
    };
  }

  function normalizeNonNegInt(v) {
    return isFiniteNum(v) && v > 0 ? Math.round(v) : 0;
  }

  function normalizeSessionEntry(raw) {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
    var turns = isFiniteNum(raw.turns) && raw.turns >= 0 ? Math.floor(raw.turns) : 0;
    var lastDur =
      isFiniteNum(raw.lastDurationMs) && raw.lastDurationMs >= 0
        ? Math.round(raw.lastDurationMs)
        : null;
    var totalDur =
      isFiniteNum(raw.totalDurationMs) && raw.totalDurationMs >= 0
        ? Math.round(raw.totalDurationMs)
        : 0;
    var updatedAt = isFiniteNum(raw.updatedAt) && raw.updatedAt >= 0 ? raw.updatedAt : 0;
    return {
      turns: turns,
      lastDurationMs: lastDur,
      totalDurationMs: totalDur,
      textTokens: normalizeNonNegInt(raw.textTokens),
      thoughtTokens: normalizeNonNegInt(raw.thoughtTokens),
      mediaTokens: normalizeNonNegInt(raw.mediaTokens),
      historyMediaTokens: normalizeNonNegInt(raw.historyMediaTokens),
      domFloorTokens: normalizeNonNegInt(raw.domFloorTokens),
      unknownHistoryAttachCount: normalizeNonNegInt(raw.unknownHistoryAttachCount),
      imageCount: normalizeNonNegInt(raw.imageCount),
      historyImageCount: normalizeNonNegInt(raw.historyImageCount),
      unknownAttachCount: normalizeNonNegInt(raw.unknownAttachCount),
      hasAudioAttachment: raw.hasAudioAttachment === true,
      updatedAt: updatedAt,
    };
  }

  function readSessionStore() {
    var out = {};
    try {
      var raw = localStorage.getItem(SESSIONS_STORAGE_KEY);
      if (!raw) return out;
      var parsed = JSON.parse(raw);
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
        return out;
      }
      var keys = Object.keys(parsed);
      for (var i = 0; i < keys.length; i++) {
        var k = keys[i];
        var norm = normalizeSessionEntry(parsed[k]);
        if (norm) out[k] = norm;
      }
    } catch (e) {
      return {};
    }
    return out;
  }

  function pruneSessionStoreLru(store, limit) {
    var keys = Object.keys(store);
    if (keys.length <= limit) return store;
    keys.sort(function (a, b) {
      var ua = store[a] && isFiniteNum(store[a].updatedAt) ? store[a].updatedAt : 0;
      var ub = store[b] && isFiniteNum(store[b].updatedAt) ? store[b].updatedAt : 0;
      return ub - ua;
    });
    var trimmed = {};
    for (var i = 0; i < limit; i++) {
      trimmed[keys[i]] = store[keys[i]];
    }
    return trimmed;
  }

  function getSessionRecord(sessionId) {
    if (!sessionId) return null;
    var disk = readSessionStore();
    if (disk[sessionId]) {
      state.sessionCache[sessionId] = disk[sessionId];
      return disk[sessionId];
    }
    return state.sessionCache[sessionId] || null;
  }

  function writeSessionRecord(sessionId, updater, nowMs) {
    if (!sessionId) return null;
    var now = isFiniteNum(nowMs) ? nowMs : Date.now();
    var disk = readSessionStore();
    var base = disk[sessionId] || state.sessionCache[sessionId] || null;
    var next = updater(base ? Object.assign({}, base) : null, now);
    if (!next) return base;
    var norm = normalizeSessionEntry(next);
    if (!norm) return base;
    norm.updatedAt = now;
    disk[sessionId] = norm;
    var pruned = pruneSessionStoreLru(disk, SESSION_LRU_LIMIT);
    try {
      localStorage.setItem(SESSIONS_STORAGE_KEY, JSON.stringify(pruned));
      state.sessionCache = pruned;
    } catch (e) {
      /* 存储配额溢出或隐私模式：静默降级至内存态 state.sessionCache */
      state.sessionCache[sessionId] = norm;
      state.sessionCache = pruneSessionStoreLru(
        state.sessionCache,
        SESSION_LRU_LIMIT
      );
    }
    return norm;
  }

  function getActiveSessionStats() {
    if (state.currentSessionId) {
      return getSessionRecord(state.currentSessionId) || createEmptySessionStats();
    }
    return state.sessionDraft;
  }

  function computeSessionEffectiveTokens(stats) {
    var s = stats || createEmptySessionStats();
    var textTokens = normalizeNonNegInt(s.textTokens);
    var thoughtTokens = normalizeNonNegInt(s.thoughtTokens);
    var mediaTokens = Math.max(
      normalizeNonNegInt(s.mediaTokens),
      normalizeNonNegInt(s.historyMediaTokens)
    );
    var domFloorTokens = normalizeNonNegInt(s.domFloorTokens);
    var passiveText = textTokens + thoughtTokens;
    var totalTokens = Math.max(passiveText, domFloorTokens) + mediaTokens;
    var visibleTextTokens =
      passiveText >= domFloorTokens
        ? textTokens
        : Math.max(0, domFloorTokens - thoughtTokens);
    var imageCount = Math.max(
      normalizeNonNegInt(s.imageCount),
      normalizeNonNegInt(s.historyImageCount)
    );
    var unknownHistoryAttachCount = normalizeNonNegInt(s.unknownHistoryAttachCount);
    var unknownLocalAttachCount = normalizeNonNegInt(s.unknownAttachCount);
    return {
      totalTokens: totalTokens,
      visibleTextTokens: visibleTextTokens,
      thoughtTokens: thoughtTokens,
      mediaTokens: mediaTokens,
      imageCount: imageCount,
      unknownHistoryAttachCount: unknownHistoryAttachCount,
      unknownAttachCount: Math.max(unknownHistoryAttachCount, unknownLocalAttachCount),
      hasAudioAttachment: s.hasAudioAttachment === true,
    };
  }

  function cancelSessionDomSampling() {
    if (state.sessionDomTimers && state.sessionDomTimers.length) {
      for (var i = 0; i < state.sessionDomTimers.length; i++) {
        clearTimeout(state.sessionDomTimers[i]);
      }
      state.sessionDomTimers = [];
    }
    state.sessionDomSessionId = null;
  }

  function countRenderedUserTurns() {
    if (
      typeof document === "undefined" ||
      document.readyState === "loading" ||
      !document.body
    ) {
      return 0;
    }
    if (typeof document.querySelectorAll !== "function") return 0;
    var selectors = [
      "user-query",
      '[data-message-author-role="user"]',
      ".user-query-container",
    ];
    for (var i = 0; i < selectors.length; i++) {
      try {
        var list = document.querySelectorAll(selectors[i]);
        if (list && list.length > 0) return list.length;
      } catch (e) {
        /* ignore */
      }
    }
    return 0;
  }

  function scanRenderedContextTokens() {
    if (
      typeof document === "undefined" ||
      document.readyState === "loading" ||
      !document.body ||
      typeof document.querySelectorAll !== "function"
    ) {
      return 0;
    }
    var selectorGroups = [
      ["user-query", "model-response"],
      ['[data-message-author-role="user"]', '[data-message-author-role="model"]'],
      [".user-query-container", ".model-response-text"],
    ];
    for (var g = 0; g < selectorGroups.length; g++) {
      var total = 0;
      var matched = 0;
      for (var s = 0; s < selectorGroups[g].length; s++) {
        try {
          var nodes = document.querySelectorAll(selectorGroups[g][s]);
          if (nodes && nodes.length) {
            matched += nodes.length;
            for (var n = 0; n < nodes.length; n++) {
              var txt = nodes[n] && typeof nodes[n].textContent === "string"
                ? nodes[n].textContent
                : "";
              if (txt) total += estimateTextTokens(txt);
            }
          }
        } catch (e) {
          /* ignore */
        }
      }
      if (matched > 0) return total;
    }
    return 0;
  }

  function recordUploadedFiles(fileList) {
    if (!fileList || !fileList.length) return;
    var delta = 0;
    var imageDelta = 0;
    var unknownDelta = 0;
    var hasAudio = false;
    for (var i = 0; i < fileList.length; i++) {
      var f = fileList[i];
      if (!f) continue;
      var meta = { name: f.name, type: f.type, size: f.size };
      var kind = classifyAttachmentKind(meta);
      var est = estimateAttachmentTokens(meta);
      delta += est;
      if (kind === "image") {
        imageDelta += 1;
      } else if (kind === "audio") {
        hasAudio = true;
        unknownDelta += 1;
      } else if (kind === "other" || (kind === "text" && !(est > 0))) {
        unknownDelta += 1;
      }
    }
    if (!(delta > 0) && !(imageDelta > 0) && !(unknownDelta > 0) && !hasAudio) return;
    syncSessionFromLocation();
    applyContextRecordPatch(state.currentSessionId, function (base) {
      base.mediaTokens = (base.mediaTokens || 0) + delta;
      if (imageDelta > 0) base.imageCount = (base.imageCount || 0) + imageDelta;
      if (unknownDelta > 0) {
        base.unknownAttachCount = (base.unknownAttachCount || 0) + unknownDelta;
      }
      if (hasAudio) base.hasAudioAttachment = true;
      return base;
    });
  }

  function installUploadMetadataListeners() {
    if (state.uploadListenersInstalled || typeof document === "undefined" || !document) {
      return;
    }
    state.uploadListenersInstalled = true;
    try {
      document.addEventListener(
        "change",
        function (ev) {
          try {
            var t = ev && ev.target;
            if (
              t &&
              String(t.tagName || "").toUpperCase() === "INPUT" &&
              String(t.type || "").toLowerCase() === "file" &&
              t.files &&
              t.files.length
            ) {
              recordUploadedFiles(t.files);
            }
          } catch (e) {
            /* fail-open */
          }
        },
        true
      );
      document.addEventListener(
        "drop",
        function (ev) {
          try {
            var dt = ev && ev.dataTransfer;
            if (dt && dt.files && dt.files.length) {
              recordUploadedFiles(dt.files);
            }
          } catch (e) {
            /* fail-open */
          }
        },
        true
      );
      document.addEventListener(
        "paste",
        function (ev) {
          try {
            var cd = ev && ev.clipboardData;
            if (cd && cd.files && cd.files.length) {
              recordUploadedFiles(cd.files);
            }
          } catch (e) {
            /* fail-open */
          }
        },
        true
      );
    } catch (e) {
      /* fail-open */
    }
  }

  function needsSessionDomSampling(sessionId) {
    if (!sessionId) return false;
    var rec = getSessionRecord(sessionId);
    if (!rec) return true;
    return computeSessionEffectiveTokens(rec).totalTokens === 0;
  }

  function scheduleSessionDomSampling(sessionId) {
    cancelSessionDomSampling();
    if (
      !sessionId ||
      typeof document === "undefined" ||
      document.readyState === "loading" ||
      !document.body
    ) {
      return;
    }
    if (!needsSessionDomSampling(sessionId)) return;
    state.sessionDomSessionId = sessionId;
    for (var i = 0; i < SESSION_DOM_RETRY_DELAYS.length; i++) {
      (function (delayMs) {
        var tid = setTimeout(function () {
          if (
            state.currentSessionId !== sessionId ||
            state.sessionDomSessionId !== sessionId ||
            (state.turnInFlight && state.turnSessionId === sessionId)
          ) {
            return;
          }
          var domTurns = countRenderedUserTurns();
          var domTokens = scanRenderedContextTokens();
          if (!(domTurns > 0) && !(domTokens > 0)) return;
          var existing = getSessionRecord(sessionId);
          var storedTurns = existing ? existing.turns : 0;
          var storedDomTokens = existing ? existing.domFloorTokens || 0 : 0;
          var nextTurns = Math.max(storedTurns, domTurns);
          var nextDomTokens = Math.max(storedDomTokens, domTokens);
          if (!existing || nextTurns > storedTurns || nextDomTokens > storedDomTokens) {
            writeSessionRecord(
              sessionId,
              function (cur, now) {
                var base = cur || createEmptySessionStats();
                base.turns = Math.max(base.turns, domTurns);
                base.domFloorTokens = Math.max(base.domFloorTokens || 0, domTokens);
                base.updatedAt = now;
                return base;
              },
              Date.now()
            );
            renderSessionBar();
          }
        }, delayMs);
        state.sessionDomTimers.push(tid);
      })(SESSION_DOM_RETRY_DELAYS[i]);
    }
  }

  function syncSessionFromLocation() {
    var nextId = extractSessionIdFromPath(
      typeof location !== "undefined" ? location.pathname : ""
    );
    var prevId = state.currentSessionId;
    if (nextId === prevId) return;

    cancelSessionDomSampling();
    state.currentSessionId = nextId;
    var mergedDraftInFlight = false;

    if (prevId === null && nextId !== null) {
      var curEpoch = state.draftEpoch;
      var hasDraftTurns = state.sessionDraft.turns > 0;
      var hasDraftTurnInFlight =
        state.turnInFlight && state.turnSessionId === null;
      var existingTarget = getSessionRecord(nextId);

      if (state.draftPromotedMap[curEpoch] === nextId) {
        // 已被早到的 StreamGenerate 提前晋升归并：保留在途轮次，豁免递增 turnGeneration
        mergedDraftInFlight =
          !!(state.turnInFlight && state.turnSessionId === nextId);
      } else if ((hasDraftTurns || hasDraftTurnInFlight) && !existingTarget) {
        mergedDraftInFlight = promoteDraftToSession(nextId, curEpoch);
      } else if (hasDraftTurnInFlight) {
        // 切入已有记录的旧会话：隔离旧草稿活跃计时，绝不串台
        freezeActiveTurnTiming(nowPerf());
        state.turnInFlight = false;
        state.turnStartAt = 0;
        state.turnSessionId = null;
        state.turnHighMatched = false;
        state.turnHadTraffic = false;
        syncConsentFallbackCadence();
      }
      // 离开 /app 结束当前草稿代际并清空草稿（未发送的废弃附件不污染目标会话）
      state.draftEpoch += 1;
      state.sessionDraft = createEmptySessionStats();
      // 仅在非首轮晋升豁免场景递增 turnGeneration
      if (!mergedDraftInFlight) {
        stopStallWatchdog();
        state.turnGeneration += 1;
        prunePendingPreTurnStreams(Date.now(), nextId);
      }
    } else if (nextId === null) {
      // 切回 /app 新建对话：停看门狗并递增草稿代际与 turnGeneration（保留 turnInFlight/未 settled 以兼容 Context 12 跨会话归属）
      stopStallWatchdog();
      state.draftEpoch += 1;
      state.turnGeneration += 1;
      state.sessionDraft = createEmptySessionStats();
      prunePendingPreTurnStreams(Date.now(), null);
    } else {
      // 普通会话切换：停看门狗并递增 turnGeneration（保留 turnInFlight/未 settled 以兼容 Context 12/13 跨会话归属与结算）
      stopStallWatchdog();
      state.turnGeneration += 1;
      prunePendingPreTurnStreams(Date.now(), nextId);
    }

    if (nextId !== null && !mergedDraftInFlight && needsSessionDomSampling(nextId)) {
      scheduleSessionDomSampling(nextId);
    }
    renderSessionBar();
  }

  function installHistoryHooks() {
    if (typeof history !== "undefined" && history) {
      function wrapHistoryMethod(target, name) {
        try {
          if (!target) return false;
          var orig = target[name];
          if (typeof orig !== "function" || orig.__gubHooked) return false;
          var wrapped = function () {
            var ret = orig.apply(this, arguments);
            try {
              syncSessionFromLocation();
            } catch (e) {
              /* fail-open */
            }
            return ret;
          };
          wrapped.__gubHooked = true;
          target[name] = wrapped;
          return true;
        } catch (e) {
          /* 只读或受限 history 方法静默降级 */
          return false;
        }
      }
      var proto = typeof History !== "undefined" && History && History.prototype ? History.prototype : null;
      if (!wrapHistoryMethod(proto, "pushState")) {
        wrapHistoryMethod(history, "pushState");
      }
      if (!wrapHistoryMethod(proto, "replaceState")) {
        wrapHistoryMethod(history, "replaceState");
      }
    }
    try {
      if (
        typeof window !== "undefined" &&
        window.navigation &&
        typeof window.navigation.addEventListener === "function" &&
        !window.navigation.__gubNavHooked
      ) {
        window.navigation.__gubNavHooked = true;
        window.navigation.addEventListener("navigatesuccess", function () {
          try {
            syncSessionFromLocation();
            scheduleChatUiSync(400);
          } catch (e) {
            /* fail-open */
          }
        });
      }
    } catch (e) {
      /* ignore */
    }
  }

  function nowPerf() {
    if (
      typeof performance !== "undefined" &&
      performance &&
      typeof performance.now === "function"
    ) {
      return performance.now();
    }
    return Date.now();
  }

  function markTurnGenerationSettled(gen) {
    if (!isFiniteNum(gen)) return;
    if (!state.settledGenerations) state.settledGenerations = {};
    var keys = Object.keys(state.settledGenerations);
    if (keys.length >= 30 && !(gen in state.settledGenerations)) {
      delete state.settledGenerations[keys[0]];
    }
    state.settledGenerations[gen] = true;
  }

  function isTurnGenerationSettled(gen) {
    return !!(
      isFiniteNum(gen) &&
      state.settledGenerations &&
      state.settledGenerations[gen] === true
    );
  }

  function computeTurnStages(t) {
    if (!t || !isFiniteNum(t.reqStartAt)) return null;
    var endRef = isFiniteNum(t.endAt)
      ? t.endAt
      : isFiniteNum(t.lastFrameAt)
      ? t.lastFrameAt
      : t.reqStartAt;
    var toFirstThoughtMs = isFiniteNum(t.firstThoughtAt)
      ? Math.max(0, Math.round(t.firstThoughtAt - t.reqStartAt))
      : null;
    var toFirstTextMs = isFiniteNum(t.firstTextAt)
      ? Math.max(0, Math.round(t.firstTextAt - t.reqStartAt))
      : null;
    var generationMs =
      isFiniteNum(t.firstTextAt) && isFiniteNum(t.lastFrameAt)
        ? Math.max(0, Math.round(t.lastFrameAt - t.firstTextAt))
        : null;
    var tailMs =
      isFiniteNum(t.lastFrameAt) && isFiniteNum(t.endAt)
        ? Math.max(0, Math.round(t.endAt - t.lastFrameAt))
        : null;
    var totalMs = Math.max(0, Math.round(endRef - t.reqStartAt));
    return {
      toFirstThoughtMs: toFirstThoughtMs,
      toFirstTextMs: toFirstTextMs,
      generationMs: generationMs,
      tailMs: tailMs,
      totalMs: totalMs,
    };
  }

  function freezeActiveTurnTiming(endPerf) {
    stopStallWatchdog();
    var t = state.activeTurnTiming;
    if (!t || t.settled) return t;
    t.settled = true;
    t.endAt = isFiniteNum(endPerf) ? endPerf : nowPerf();
    t.stages = computeTurnStages(t);
    markTurnGenerationSettled(t.generation);
    state.lastTurnTiming = t;
    return t;
  }

  function recordStreamTurnTiming(delta, originGen) {
    notifyWatchdogStreamProgress(delta, originGen);
    var t = state.activeTurnTiming;
    if (!t || t.settled) return false;
    if (isFiniteNum(originGen) && originGen !== t.generation) return false;
    if (t.generation !== state.turnGeneration) return false;
    var pNow = nowPerf();
    if (delta && delta.hasThought && t.firstThoughtAt === null) {
      t.firstThoughtAt = pNow;
    }
    if (delta && delta.hasText && t.firstTextAt === null) {
      t.firstTextAt = pNow;
    }
    t.lastFrameAt = pNow;
    t.stages = computeTurnStages(t);
    return true;
  }

  function prunePendingPreTurnStreams(nowMs, keepSessionId) {
    if (!Array.isArray(state.pendingPreTurnStreams) || !state.pendingPreTurnStreams.length) {
      return;
    }
    var now = isFiniteNum(nowMs) ? nowMs : Date.now();
    var kept = [];
    for (var i = 0; i < state.pendingPreTurnStreams.length; i++) {
      var item = state.pendingPreTurnStreams[i];
      if (!item || item.gen !== null) continue;
      if (now - item.startedAt > PRE_TURN_STREAM_BIND_WINDOW_MS) continue;
      if (
        keepSessionId !== undefined &&
        item.originSid !== null &&
        item.originSid !== keepSessionId
      ) {
        continue;
      }
      kept.push(item);
    }
    if (kept.length > PRE_TURN_STREAM_MAX_PENDING) {
      kept = kept.slice(kept.length - PRE_TURN_STREAM_MAX_PENDING);
    }
    state.pendingPreTurnStreams = kept;
  }

  function registerStreamTurnContext(originSid, originEpoch) {
    var now = Date.now();
    var preTurn = !state.turnInFlight || isTurnGenerationSettled(state.turnGeneration);
    var ctx = {
      originSid: originSid,
      originEpoch: originEpoch,
      startedAt: now,
      preTurn: preTurn,
      gen: preTurn ? null : state.turnGeneration,
      lastProgressDelta: null,
    };
    if (preTurn) {
      prunePendingPreTurnStreams(now);
      state.pendingPreTurnStreams.push(ctx);
    }
    return ctx;
  }

  function recordPreTurnStreamProgress(streamCtx, delta) {
    if (!streamCtx || !streamCtx.preTurn || streamCtx.gen !== null || !delta) {
      return;
    }
    var prev = streamCtx.lastProgressDelta;
    streamCtx.lastProgressDelta = {
      hasChunk: true,
      hasThought: !!(delta.hasThought || (prev && prev.hasThought)),
      hasText: !!(delta.hasText || (prev && prev.hasText)),
      replyText: delta.replyText || (prev && prev.replyText) || "",
    };
  }

  function bindPendingPreTurnStreams(gen, sessionId) {
    var bound = [];
    if (!Array.isArray(state.pendingPreTurnStreams) || !state.pendingPreTurnStreams.length) {
      return bound;
    }
    var now = Date.now();
    var remaining = [];
    for (var i = 0; i < state.pendingPreTurnStreams.length; i++) {
      var ctx = state.pendingPreTurnStreams[i];
      if (!ctx || ctx.gen !== null) continue;
      if (now - ctx.startedAt > PRE_TURN_STREAM_BIND_WINDOW_MS) continue;
      var sameSession =
        ctx.originSid === sessionId ||
        ctx.originSid === null ||
        sessionId === null ||
        (ctx.originEpoch != null && state.draftPromotedMap[ctx.originEpoch] === sessionId);
      if (sameSession) {
        ctx.gen = gen;
        bound.push(ctx);
      } else {
        remaining.push(ctx);
      }
    }
    state.pendingPreTurnStreams = remaining;
    return bound;
  }

  function resolveStreamOriginGen(streamCtx) {
    if (!streamCtx) return null;
    if (streamCtx.gen !== null) return streamCtx.gen;
    if (
      streamCtx.preTurn &&
      state.turnInFlight &&
      !isTurnGenerationSettled(state.turnGeneration) &&
      Date.now() - streamCtx.startedAt <= PRE_TURN_STREAM_BIND_WINDOW_MS
    ) {
      var activeSid = state.turnSessionId || state.currentSessionId;
      var sameSession =
        streamCtx.originSid === activeSid ||
        streamCtx.originSid === null ||
        activeSid === null ||
        (streamCtx.originEpoch != null &&
          state.draftPromotedMap[streamCtx.originEpoch] === activeSid);
      if (sameSession) {
        streamCtx.gen = state.turnGeneration;
      }
    }
    return streamCtx.gen;
  }

  function beginSessionTurn(now, sessionId, level) {
    // 同会话连发或上一轮未正常结算时，先强制将旧轮置 settled = true 再递增 turnGeneration
    if (state.activeTurnTiming && !state.activeTurnTiming.settled) {
      freezeActiveTurnTiming(nowPerf());
    }
    stopStallWatchdog();
    state.turnGeneration += 1;
    state.turnInFlight = true;
    state.turnStartAt = now;
    state.turnSessionId = sessionId;
    state.turnLevel = level;
    state.turnExpectedMode = null;
    state.turnHighMatched = false;
    state.turnHadTraffic = false;
    state.activeTurnTiming = {
      generation: state.turnGeneration,
      reqStartAt: nowPerf(),
      firstThoughtAt: null,
      firstTextAt: null,
      lastFrameAt: null,
      endAt: null,
      settled: false,
      stages: null,
    };
    var boundStreams = bindPendingPreTurnStreams(state.turnGeneration, sessionId);
    startStallWatchdogForTurn(state.turnGeneration);
    for (var bi = 0; bi < boundStreams.length; bi++) {
      if (boundStreams[bi] && boundStreams[bi].lastProgressDelta) {
        recordStreamTurnTiming(boundStreams[bi].lastProgressDelta, state.turnGeneration);
        boundStreams[bi].lastProgressDelta = null;
      }
    }
    syncConsentFallbackCadence();
  }

  function createLinkHealthEntry() {
    return {
      status: "idle",
      consecutiveMisses: 0,
      lastHitAt: 0,
      lastMissAt: 0,
    };
  }

  function createLinkHealthMatrix() {
    return {
      processSession: createLinkHealthEntry(),
      batchexecute: createLinkHealthEntry(),
      L5adhe: createLinkHealthEntry(),
    };
  }

  function resetLinkHealthMatrix() {
    state.linkHealth = createLinkHealthMatrix();
    state.consecutiveMisses = 0;
    state.protocolDrift = false;
    state.turnHighMatched = false;
    state.turnHadTraffic = false;
  }

  function getDriftedLinks() {
    if (!state.lockHigh || !state.linkHealth) return [];
    var names = ["processSession", "batchexecute", "L5adhe"];
    var out = [];
    for (var i = 0; i < names.length; i++) {
      var entry = state.linkHealth[names[i]];
      if (entry && entry.consecutiveMisses >= 2) {
        out.push(names[i]);
      }
    }
    return out;
  }

  function recordLinkHealth(linkName, matchStatus, now) {
    if (!state.lockHigh || !state.linkHealth || !state.linkHealth[linkName]) return;
    if (matchStatus !== "matched" && matchStatus !== "missed") return;
    var ts = typeof now === "number" && isFinite(now) ? now : Date.now();
    var entry = state.linkHealth[linkName];
    if (matchStatus === "matched") {
      var wasMissed = entry.consecutiveMisses > 0 || state.protocolDrift;
      entry.status = "ok";
      entry.consecutiveMisses = 0;
      entry.lastHitAt = ts;
      if (linkName === "processSession") {
        state.consecutiveMisses = 0;
      }
      if (wasMissed) {
        syncLockUi();
      }
    } else if (matchStatus === "missed") {
      entry.status = "missed";
      entry.consecutiveMisses += 1;
      entry.lastMissAt = ts;
      if (linkName === "processSession") {
        state.consecutiveMisses = entry.consecutiveMisses;
      }
      if (entry.consecutiveMisses >= 2 && typeof recordDiagnosticEvent === "function") {
        recordDiagnosticEvent("protocol_drift", { link: linkName, status: "missed" }, ts);
      }
      syncLockUi();
    }
  }

  function recordLinkHealthFromResult(res, now) {
    if (!state.lockHigh || !res || !res.linkMatches) return;
    var lm = res.linkMatches;
    if (lm.batchexecute && lm.batchexecute !== "none") {
      recordLinkHealth("batchexecute", lm.batchexecute, now);
    }
    if (lm.L5adhe && lm.L5adhe !== "none") {
      recordLinkHealth("L5adhe", lm.L5adhe, now);
    }
  }

  function settleTurnDrift() {
    if (!state.turnInFlight) return;
    var shouldCountMiss =
      !!state.lockHigh && state.turnHadTraffic && !state.turnHighMatched;
    state.turnHadTraffic = false;
    state.turnHighMatched = false;
    if (shouldCountMiss) {
      recordLinkHealth("processSession", "missed", Date.now());
    }
  }

  function recordTurnHighLockMatch(res) {
    if (!state.lockHigh || !res || !res.highLockMatch) return;
    if (res && res.matchedMode != null) {
      state.turnExpectedMode = res.matchedMode;
    }
    if (res.highLockMatch === "matched") {
      state.turnHadTraffic = true;
      state.turnHighMatched = true;
      recordLinkHealth("processSession", "matched", Date.now());
    } else if (res.highLockMatch === "missed") {
      state.turnHadTraffic = true;
    }
  }

  function settleSessionTurn(now) {
    if (!state.turnInFlight) return null;
    var durationMs = Math.max(0, now - state.turnStartAt);
    var targetSid = state.turnSessionId;
    var level = state.turnLevel;

    var frozenTiming = freezeActiveTurnTiming(nowPerf());
    stopStallWatchdog();
    state.watchdogState = null;
    state.turnInFlight = false;
    state.turnStartAt = 0;
    state.turnSessionId = null;
    syncConsentFallbackCadence();

    var sameRenderedSession =
      targetSid === state.currentSessionId ||
      (state.currentSessionId === null &&
        !!targetSid &&
        state.draftPromotedMap[state.draftEpoch] === targetSid);
    var domTokens = sameRenderedSession ? scanRenderedContextTokens() : 0;
    if (targetSid) {
      writeSessionRecord(
        targetSid,
        function (cur, ts) {
          var base = cur || createEmptySessionStats();
          base.turns += 1;
          base.lastDurationMs = durationMs;
          base.totalDurationMs += durationMs;
          if (domTokens > 0) {
            base.domFloorTokens = Math.max(base.domFloorTokens || 0, domTokens);
          }
          base.updatedAt = ts;
          return base;
        },
        now
      );
    } else {
      state.sessionDraft.turns += 1;
      state.sessionDraft.lastDurationMs = durationMs;
      state.sessionDraft.totalDurationMs += durationMs;
      if (domTokens > 0) {
        state.sessionDraft.domFloorTokens = Math.max(
          state.sessionDraft.domFloorTokens || 0,
          domTokens
        );
      }
      state.sessionDraft.updatedAt = now;
    }

    if (targetSid === state.currentSessionId) {
      renderSessionBar();
    }

    var diffGen = frozenTiming ? frozenTiming.generation : state.turnGeneration;
    if (
      typeof recordTurnDiffEntry === "function" &&
      state.lastDiffRecordedGen !== diffGen
    ) {
      state.lastDiffRecordedGen = diffGen;
      var activeStats = getActiveSessionStats();
      var effCtx = computeSessionEffectiveTokens(activeStats);
      var wdOut = state.lastWatchdogOutcome;
      var sameWd = wdOut && frozenTiming && wdOut.generation === frozenTiming.generation;
      var compState = sameWd
        ? wdOut.completionState
        : state.protocolDrift
        ? "suspected_downgrade"
        : "completed";
      var pool1 =
        state.diagState && state.diagState.pools ? state.diagState.pools[1] : null;
      recordTurnDiffEntry({
        seq: diffGen,
        ts: now,
        expectedMode: state.turnExpectedMode != null ? state.turnExpectedMode : null,
        expectedLevel: level,
        actualCompletionState: compState,
        diagCode: sameWd ? wdOut.diagCode : null,
        billingRisk: sameWd ? wdOut.billingRisk : null,
        stages: frozenTiming ? frozenTiming.stages : null,
        turnBurn: pool1 && isFiniteNum(pool1.lastTurnBurn) ? pool1.lastTurnBurn : null,
        totalTokens: effCtx.totalTokens,
        imageCount: effCtx.imageCount,
        unknownAttachCount: effCtx.unknownAttachCount,
        isAnomaly: compState !== "completed",
      });
    }

    return {
      durationMs: durationMs,
      sessionId: targetSid,
      level: level,
      timing: frozenTiming,
    };
  }

  function handleProcessSessionLifecycle(phase, origUrl, res, opts) {
    if (
      typeof origUrl !== "string" ||
      origUrl.indexOf(PROCESS_SESSION_MARKER) === -1
    ) {
      return null;
    }
    syncSessionFromLocation();
    var now = Date.now();
    var level = opts && opts.enabled ? opts.targetLevel : "native";
    var isInitUrl =
      phase === "url" && origUrl.toLowerCase().indexOf("httpheaders") !== -1;

    if (isInitUrl) {
      if (state.turnInFlight) {
        settleTurnDrift();
      }
      beginSessionTurn(now, state.currentSessionId, level);
    }

    if (res && res.turnEvent === "start") {
      if (!state.turnInFlight) {
        beginSessionTurn(now, state.currentSessionId, level);
      } else if (now - state.turnStartAt > SESSION_TURN_STALE_MS) {
        settleTurnDrift();
        beginSessionTurn(now, state.currentSessionId, level);
      }
    }

    recordTurnHighLockMatch(res);

    if (res && res.turnEvent === "end") {
      if (state.turnInFlight) {
        settleTurnDrift();
      }
      return settleSessionTurn(now);
    }

    return null;
  }

  // -------------------------------------------------------------------------
  // 网络拦截层：document-start fetch / XMLHttpRequest / sendBeacon 代理与旁路（network）
  // -------------------------------------------------------------------------

  function currentRewriteOpts() {
    return {
      enabled: !!state.lockHigh,
      targetLevel: DEFAULT_TARGET_LEVEL,
      includeDailyMode: !!state.lockDailyMode,
    };
  }

  function extractHeadersForRewrite(hdrs) {
    if (!hdrs) return { kind: "none", data: undefined };
    if (typeof Headers !== "undefined" && hdrs instanceof Headers) {
      var pairs = [];
      hdrs.forEach(function (val, key) {
        pairs.push([key, val]);
      });
      return { kind: "headers", data: pairs };
    }
    if (Array.isArray(hdrs)) {
      return { kind: "array", data: hdrs };
    }
    if (typeof hdrs === "object") {
      return { kind: "object", data: hdrs };
    }
    return { kind: "none", data: undefined };
  }

  function restoreRewrittenHeaders(kind, rewritten) {
    if (kind === "headers" && typeof Headers !== "undefined") {
      var h = new Headers();
      for (var i = 0; i < rewritten.length; i++) {
        h.append(rewritten[i][0], rewritten[i][1]);
      }
      return h;
    }
    return rewritten;
  }

  function isTargetPostUrl(url) {
    return (
      typeof url === "string" &&
      (url.indexOf(PROCESS_SESSION_MARKER) !== -1 ||
        url.indexOf(BATCHEXECUTE_MARKER) !== -1 ||
        url.indexOf(PLAY_LOG_MARKER) !== -1)
    );
  }

  function isPassiveContextTapUrl(url) {
    return (
      typeof url === "string" &&
      ((url.indexOf(BATCHEXECUTE_MARKER) !== -1 &&
        url.indexOf(HISTORY_RPCID) !== -1) ||
        url.indexOf(STREAM_GENERATE_MARKER) !== -1)
    );
  }

  function observePassiveResponse(url, text, originSid, originEpoch, originGen) {
    if (typeof url !== "string" || typeof text !== "string" || !text) return;
    try {
      if (url.indexOf(HISTORY_RPCID) !== -1) {
        var hist = parseHnvQHbResponse(text);
        if (!hist) return;
        var targetSid = hist.sessionId || originSid || state.currentSessionId;
        if (!targetSid) return;
        var agg = mergeHistoryTurns(targetSid, hist);
        applyContextRecordPatch(targetSid, function (base) {
          base.turns = Math.max(base.turns || 0, agg.turnsCount);
          base.textTokens = Math.max(base.textTokens || 0, agg.textTokens);
          base.thoughtTokens = Math.max(base.thoughtTokens || 0, agg.thoughtTokens);
          base.historyMediaTokens = Math.max(
            base.historyMediaTokens || 0,
            agg.historyMediaTokens
          );
          base.unknownHistoryAttachCount = Math.max(
            base.unknownHistoryAttachCount || 0,
            agg.unknownHistoryAttachCount
          );
          base.historyImageCount = Math.max(
            base.historyImageCount || 0,
            agg.historyImageCount || 0
          );
          if (agg.hasAudioAttachment) base.hasAudioAttachment = true;
          return base;
        });
        return;
      }
      if (url.indexOf(STREAM_GENERATE_MARKER) !== -1) {
        if (originGen != null && isTurnGenerationSettled(originGen)) {
          // 本轮已终态 settled 冻结：直接丢弃迟到流帧
          return;
        }
        var delta = extractStreamContextDelta(url, text);
        if (!delta) return;
        // 仅当前代际（或未显式传代际）流帧允许推进 4 阶段计时；显式 null 表示未绑定/过期 pre-turn 流，不得污染活跃轮次
        if (originGen === undefined || originGen === state.turnGeneration) {
          recordStreamTurnTiming(delta, originGen);
        }
        var isSameDraftEpoch =
          originEpoch == null || originEpoch === state.draftEpoch;
        if (originSid === null && delta.sessionId && isSameDraftEpoch) {
          promoteDraftToSession(delta.sessionId, originEpoch);
        }
        var streamSid = null;
        if (delta.sessionId) {
          streamSid = delta.sessionId;
        } else if (originSid !== null) {
          streamSid = originSid;
        } else if (originEpoch != null && state.draftPromotedMap[originEpoch]) {
          streamSid = state.draftPromotedMap[originEpoch];
        } else if (!isSameDraftEpoch) {
          // 过期草稿代际且未命中晋升映射：直接丢弃，防止污染新草稿
          return;
        }
        applyContextRecordPatch(streamSid, function (base) {
          base.textTokens = (base.textTokens || 0) + (delta.textTokens || 0);
          base.thoughtTokens = (base.thoughtTokens || 0) + (delta.thoughtTokens || 0);
          return base;
        });
      }
    } catch (e) {
      /* fail-open */
    }
  }

  function attachPassiveContextTap(url, promise) {
    if (!promise || typeof promise.then !== "function") return promise;
    if (!isPassiveContextTapUrl(url)) return promise;
    syncSessionFromLocation();
    var originSid = state.currentSessionId;
    var originEpoch = state.draftEpoch;
    var isStreamTap = url.indexOf(STREAM_GENERATE_MARKER) !== -1;
    var streamCtx = isStreamTap
      ? registerStreamTurnContext(originSid, originEpoch)
      : null;
    var staticOriginGen = state.turnGeneration;
    try {
      promise
        .then(function (resp) {
          if (!resp || typeof resp.clone !== "function") return;
          var cloned = resp.clone();
          if (
            isStreamTap &&
            cloned.body &&
            typeof cloned.body.getReader === "function" &&
            typeof TextDecoder !== "undefined"
          ) {
            var reader = cloned.body.getReader();
            var decoder = new TextDecoder("utf-8");
            var chunks = [];
            var bufferedBytes = 0;
            var bufferCapped = false;
            var lastParseAt = 0;
            var pump = function () {
              return reader
                .read()
                .then(function (res) {
                  if (res && res.done) {
                    var tail = decoder.decode();
                    if (!bufferCapped && tail && bufferedBytes + tail.length <= PASSIVE_STREAM_MAX_BYTES) {
                      chunks.push(tail);
                    }
                    var joined = chunks.join("");
                    chunks.length = 0;
                    if (joined) {
                      observePassiveResponse(
                        url,
                        joined,
                        originSid,
                        originEpoch,
                        resolveStreamOriginGen(streamCtx)
                      );
                    }
                    return;
                  }
                  if (res && res.value && res.value.byteLength > 0) {
                    var byteLen = res.value.byteLength;
                    var piece = decoder.decode(res.value, { stream: true });
                    if (!bufferCapped) {
                      if (bufferedBytes + byteLen <= PASSIVE_STREAM_MAX_BYTES) {
                        if (piece) chunks.push(piece);
                        bufferedBytes += byteLen;
                      } else {
                        bufferCapped = true;
                      }
                    }
                    var activeGen = resolveStreamOriginGen(streamCtx);
                    var nowMs = Date.now();
                    if (piece && nowMs - lastParseAt >= 400) {
                      lastParseAt = nowMs;
                      var parsed = extractStreamContextDelta(url, piece);
                      var progressDelta = parsed
                        ? {
                            hasChunk: true,
                            hasThought: parsed.hasThought,
                            hasText: parsed.hasText,
                            replyText: parsed.replyText,
                          }
                        : { hasChunk: true, hasThought: false, hasText: false };
                      if (activeGen === null) {
                        recordPreTurnStreamProgress(streamCtx, progressDelta);
                      } else {
                        recordStreamTurnTiming(progressDelta, activeGen);
                      }
                    } else {
                      var heartbeatDelta = {
                        hasChunk: true,
                        hasThought: false,
                        hasText: false,
                      };
                      if (activeGen === null) {
                        recordPreTurnStreamProgress(streamCtx, heartbeatDelta);
                      } else {
                        notifyWatchdogStreamProgress(heartbeatDelta, activeGen);
                      }
                    }
                  }
                  return pump();
                })
                .catch(function () {
                  chunks.length = 0;
                });
            };
            pump();
            return;
          }
          cloned
            .text()
            .then(function (txt) {
              observePassiveResponse(
                url,
                txt,
                originSid,
                originEpoch,
                isStreamTap ? resolveStreamOriginGen(streamCtx) : staticOriginGen
              );
            })
            .catch(function () {});
        })
        .catch(function () {});
    } catch (e) {
      /* fail-open */
    }
    return promise;
  }

  function logRewriteOutcome(channel, phase, origUrl, origHeaders, origBody, res, opts) {
    var settled = handleProcessSessionLifecycle(phase, origUrl, res, opts);
    recordLinkHealthFromResult(res, Date.now());
    if (res.triggerUsageRefresh) {
      var durText = settled
        ? " | duration=" + (settled.durationMs / 1000).toFixed(2) + "s"
        : "";
      logHighLock(
        "turn done | level=" +
          (settled && settled.level != null
            ? settled.level
            : state.turnLevel != null
            ? state.turnLevel
            : opts.enabled
            ? opts.targetLevel
            : "native") +
          durText
      );
    }
    if (res.changed) {
      var parts = [];
      if (res.url !== origUrl) parts.push("processSession $httpHeaders");
      if (res.headers !== origHeaders) parts.push("batchexecute jspb header");
      if (res.body !== origBody) {
        parts.push(
          origUrl.indexOf(PROCESS_SESSION_MARKER) !== -1
            ? "processSession req___data__ (1.8.5.1.81)"
            : origUrl.indexOf(PLAY_LOG_MARKER) !== -1
            ? "play.google.com/log telemetry"
            : "L5adhe [265]"
        );
      }
      logHighLock(
        channel +
          " rewrote " +
          parts.join(" + ") +
          " -> level " +
          opts.targetLevel
      );
      return;
    }
    if (
      phase === "url" &&
      origUrl.indexOf(PROCESS_SESSION_MARKER) !== -1 &&
      origUrl.toLowerCase().indexOf("httpheaders") !== -1
    ) {
      logHighLock(
        channel +
          " processSession $httpHeaders " +
          (opts.enabled
            ? "already level " + opts.targetLevel + " (pass-through)"
            : "skipped (lockHigh=false)")
      );
    }
  }

  function isBinaryBuffer(val) {
    return (
      (typeof ArrayBuffer !== "undefined" &&
        (val instanceof ArrayBuffer || ArrayBuffer.isView(val))) ||
      false
    );
  }

  function isBlobObj(val) {
    return (
      typeof Blob !== "undefined" &&
      val instanceof Blob &&
      typeof val.text === "function"
    );
  }

  function toUint8View(data) {
    return data instanceof ArrayBuffer
      ? new Uint8Array(data)
      : new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
  }

  function isGzipBytes(u8) {
    return !!(u8 && u8.length >= 2 && u8[0] === 0x1f && u8[1] === 0x8b);
  }

  function canStreamGzip() {
    return (
      typeof DecompressionStream !== "undefined" &&
      typeof CompressionStream !== "undefined" &&
      typeof Response !== "undefined" &&
      typeof Blob !== "undefined"
    );
  }

  function rewriteGzipPlayLogAsync(url, data, opts) {
    if (!canStreamGzip() || url.indexOf(PLAY_LOG_MARKER) === -1 || !opts.enabled) {
      return Promise.resolve({ data: data, changed: false });
    }
    var isAb = data instanceof ArrayBuffer;
    var u8 = toUint8View(data);
    return Promise.resolve()
      .then(function () {
        return new Response(
          new Blob([u8]).stream().pipeThrough(new DecompressionStream("gzip"))
        ).text();
      })
      .then(function (text) {
        var res = rewriteOutboundRequest({ url: url, body: text }, opts);
        if (!res.changed) return { data: data, changed: false };
        return new Response(
          new Blob([res.body]).stream().pipeThrough(new CompressionStream("gzip"))
        )
          .arrayBuffer()
          .then(function (buf) {
            return {
              data: isAb ? buf : new Uint8Array(buf),
              changed: true,
              res: res,
              origText: text,
            };
          });
      })
      .catch(function () {
        return { data: data, changed: false };
      });
  }

  function rewriteBinaryPlayLogSync(url, data, opts) {
    if (
      typeof TextDecoder === "undefined" ||
      typeof TextEncoder === "undefined" ||
      url.indexOf(PLAY_LOG_MARKER) === -1 ||
      !opts.enabled
    ) {
      return { data: data, changed: false };
    }
    try {
      var view = toUint8View(data);
      if (isGzipBytes(view)) return { data: data, changed: false, isGzip: true };
      var text = new TextDecoder("utf-8").decode(view);
      var res = rewriteOutboundRequest({ url: url, body: text }, opts);
      if (!res.changed) return { data: data, changed: false };
      var encoded = new TextEncoder().encode(res.body);
      return {
        data: data instanceof ArrayBuffer ? encoded.buffer : encoded,
        changed: true,
        res: res,
        origText: text,
      };
    } catch (e) {
      return { data: data, changed: false };
    }
  }

  function rewriteBlobPlayLogAsync(url, blob, opts) {
    return Promise.resolve()
      .then(function () {
        if (typeof blob.arrayBuffer === "function") return blob.arrayBuffer();
        return null;
      })
      .then(function (ab) {
        if (ab) {
          var u8 = new Uint8Array(ab);
          if (isGzipBytes(u8)) {
            return rewriteGzipPlayLogAsync(url, u8, opts).then(function (gzRes) {
              if (!gzRes.changed) return { data: blob, changed: false };
              return {
                data: new Blob([gzRes.data], { type: blob.type || "application/binary" }),
                changed: true,
                res: gzRes.res,
                origText: gzRes.origText,
              };
            });
          }
        }
        return blob.text().then(function (text) {
          var res = rewriteOutboundRequest({ url: url, body: text }, opts);
          if (!res.changed) return { data: blob, changed: false };
          return {
            data: new Blob([res.body], {
              type: blob.type || "text/plain;charset=UTF-8",
            }),
            changed: true,
            res: res,
            origText: text,
          };
        });
      })
      .catch(function () {
        return { data: blob, changed: false };
      });
  }

  function installNetworkHooks() {
    if (state.networkHooksInstalled) return;
    state.networkHooksInstalled = true;
    try {
      if (typeof XMLHttpRequest !== "undefined" && XMLHttpRequest.prototype) {
        var origOpen = XMLHttpRequest.prototype.open;
        var origSetHeader = XMLHttpRequest.prototype.setRequestHeader;
        var origSend = XMLHttpRequest.prototype.send;

        XMLHttpRequest.prototype.open = function (method, url) {
          var args = Array.prototype.slice.call(arguments);
          var urlStr = typeof url === "string" ? url : url != null ? String(url) : "";
          try {
            var opts = currentRewriteOpts();
            var res = rewriteOutboundRequest({ url: urlStr }, opts);
            this._gubUrl = res.url;
            if (res.changed) args[1] = res.url;
            logRewriteOutcome("XHR", "url", urlStr, undefined, undefined, res, opts);
          } catch (e) {
            this._gubUrl = urlStr;
          }
          return origOpen.apply(this, args);
        };

        XMLHttpRequest.prototype.setRequestHeader = function (name, value) {
          var nextVal = value;
          try {
            if (this._gubUrl && typeof name === "string") {
              var hdr = {};
              hdr[name] = value;
              var opts = currentRewriteOpts();
              var hdrOpts = Object.assign({}, opts, { skipUrl: true });
              var res = rewriteOutboundRequest(
                { url: this._gubUrl, headers: hdr },
                hdrOpts
              );
              if (res.changed && res.headers && name in res.headers) {
                nextVal = res.headers[name];
                logRewriteOutcome("XHR", "header", this._gubUrl, hdr, undefined, res, hdrOpts);
              } else if (res.linkMatches && res.linkMatches.batchexecute !== "none") {
                recordLinkHealthFromResult(res, Date.now());
              }
            }
          } catch (e) {
            nextVal = value;
          }
          return origSetHeader.call(this, name, nextVal);
        };

        XMLHttpRequest.prototype.send = function (body) {
          var xhrSelf = this;
          var nextBody = body;
          try {
            if (this._gubUrl) {
              var opts = currentRewriteOpts();
              if (typeof body === "string") {
                var bodyOpts = Object.assign({}, opts, { skipUrl: true });
                var res = rewriteOutboundRequest(
                  { url: this._gubUrl, body: body },
                  bodyOpts
                );
                logRewriteOutcome("XHR", "body", this._gubUrl, undefined, body, res, bodyOpts);
                if (res.changed) {
                  nextBody = res.body;
                }
              } else if (
                opts.enabled &&
                this._gubUrl.indexOf(PLAY_LOG_MARKER) !== -1
              ) {
                if (isBinaryBuffer(body)) {
                  var binRes = rewriteBinaryPlayLogSync(this._gubUrl, body, opts);
                  if (binRes.isGzip) {
                    var gzLogUrl = this._gubUrl;
                    rewriteGzipPlayLogAsync(gzLogUrl, body, opts).then(function (gzRes) {
                      if (gzRes.changed) {
                        logRewriteOutcome("XHR(gzip)", "body", gzLogUrl, undefined, gzRes.origText, gzRes.res, opts);
                      }
                      origSend.call(xhrSelf, gzRes.data);
                    });
                    return;
                  }
                  if (binRes.changed) {
                    nextBody = binRes.data;
                    logRewriteOutcome("XHR", "body", this._gubUrl, undefined, binRes.origText, binRes.res, opts);
                  }
                } else if (isBlobObj(body)) {
                  var logUrl = this._gubUrl;
                  rewriteBlobPlayLogAsync(logUrl, body, opts).then(function (blobRes) {
                    if (blobRes.changed) {
                      logRewriteOutcome("XHR(Blob)", "body", logUrl, undefined, blobRes.origText, blobRes.res, opts);
                    }
                    origSend.call(xhrSelf, blobRes.data);
                  });
                  return;
                }
              }
            }
          } catch (e) {
            nextBody = body;
          }
          try {
            if (
              this._gubUrl &&
              isPassiveContextTapUrl(this._gubUrl) &&
              typeof this.addEventListener === "function"
            ) {
              syncSessionFromLocation();
              var tapUrl = this._gubUrl;
              var xhrOriginSid = state.currentSessionId;
              var xhrOriginEpoch = state.draftEpoch;
              var isXhrStreamTap = tapUrl.indexOf(STREAM_GENERATE_MARKER) !== -1;
              var xhrStreamCtx = isXhrStreamTap
                ? registerStreamTurnContext(xhrOriginSid, xhrOriginEpoch)
                : null;
              var xhrStaticGen = state.turnGeneration;
              var xhrLastProgressLen = 0;
              var xhrLastParseAt = 0;
              if (isXhrStreamTap) {
                this.addEventListener("progress", function () {
                  try {
                    if (xhrSelf.responseType && xhrSelf.responseType !== "text") return;
                    var curText = xhrSelf.responseText || "";
                    if (curText.length <= xhrLastProgressLen) return;
                    var piece = curText.slice(xhrLastProgressLen);
                    xhrLastProgressLen = curText.length;
                    var activeXhrGen = resolveStreamOriginGen(xhrStreamCtx);
                    var nowMs = Date.now();
                    if (nowMs - xhrLastParseAt >= 400) {
                      xhrLastParseAt = nowMs;
                      var parsed = extractStreamContextDelta(tapUrl, piece);
                      var xhrProgressDelta = parsed
                        ? {
                            hasChunk: true,
                            hasThought: parsed.hasThought,
                            hasText: parsed.hasText,
                            replyText: parsed.replyText,
                          }
                        : { hasChunk: true, hasThought: false, hasText: false };
                      if (activeXhrGen === null) {
                        recordPreTurnStreamProgress(xhrStreamCtx, xhrProgressDelta);
                      } else {
                        recordStreamTurnTiming(xhrProgressDelta, activeXhrGen);
                      }
                    } else {
                      var xhrHeartbeatDelta = {
                        hasChunk: true,
                        hasThought: false,
                        hasText: false,
                      };
                      if (activeXhrGen === null) {
                        recordPreTurnStreamProgress(xhrStreamCtx, xhrHeartbeatDelta);
                      } else {
                        notifyWatchdogStreamProgress(xhrHeartbeatDelta, activeXhrGen);
                      }
                    }
                  } catch (eProg) {
                    /* fail-open */
                  }
                });
              }
              this.addEventListener(
                "load",
                function () {
                  try {
                    if (!xhrSelf.responseType || xhrSelf.responseType === "text") {
                      observePassiveResponse(
                        tapUrl,
                        xhrSelf.responseText,
                        xhrOriginSid,
                        xhrOriginEpoch,
                        isXhrStreamTap
                          ? resolveStreamOriginGen(xhrStreamCtx)
                          : xhrStaticGen
                      );
                    }
                  } catch (eTap) {
                    /* fail-open */
                  }
                },
                { once: true }
              );
            }
          } catch (eBind) {
            /* fail-open */
          }
          return origSend.call(this, nextBody);
        };
      }

      if (typeof window.fetch === "function") {
        var origFetch = window.fetch;
        window.fetch = function (input, init) {
          var self = this;
          var origArgs = arguments;
          var isReqObj =
            input &&
            typeof input === "object" &&
            typeof input.url === "string" &&
            typeof input.clone === "function";

          if (isReqObj) {
            var reqUrl = input.url;
            var method = (
              (init && init.method) ||
              input.method ||
              "GET"
            ).toUpperCase();
            var hasInitBody = !!(init && init.body !== undefined);

            if (
              isTargetPostUrl(reqUrl) &&
              method !== "GET" &&
              method !== "HEAD" &&
              !hasInitBody
            ) {
              var reqOpts = currentRewriteOpts();
              if (
                reqOpts.enabled &&
                reqUrl.indexOf(PLAY_LOG_MARKER) !== -1 &&
                canStreamGzip()
              ) {
                return Promise.resolve()
                  .then(function () {
                    return input.clone().arrayBuffer();
                  })
                  .then(function (ab) {
                    var u8 = new Uint8Array(ab);
                    if (isGzipBytes(u8)) {
                      return rewriteGzipPlayLogAsync(reqUrl, u8, reqOpts).then(
                        function (gzRes) {
                          if (!gzRes.changed) {
                            return origFetch.apply(self, origArgs);
                          }
                          logRewriteOutcome(
                            "fetch(Request/gzip)",
                            "body",
                            reqUrl,
                            undefined,
                            gzRes.origText,
                            gzRes.res,
                            reqOpts
                          );
                          var nextReqGz = new Request(reqUrl, {
                            method: method,
                            headers:
                              init && init.headers !== undefined
                                ? init.headers
                                : input.headers,
                            body: gzRes.data,
                            mode: input.mode,
                            credentials: input.credentials,
                            cache: input.cache,
                            redirect: input.redirect,
                            referrer: input.referrer,
                            referrerPolicy: input.referrerPolicy,
                            integrity: input.integrity,
                            keepalive: input.keepalive,
                            signal: (init && init.signal) || input.signal,
                          });
                          return origFetch.call(self, nextReqGz);
                        }
                      );
                    }
                    var plainText =
                      typeof TextDecoder !== "undefined"
                        ? new TextDecoder("utf-8").decode(u8)
                        : "";
                    var plainRes = rewriteOutboundRequest(
                      { url: reqUrl, body: plainText },
                      reqOpts
                    );
                    if (!plainRes.changed) return origFetch.apply(self, origArgs);
                    logRewriteOutcome(
                      "fetch(Request)",
                      "body",
                      reqUrl,
                      undefined,
                      plainText,
                      plainRes,
                      reqOpts
                    );
                    var nextReqPlain = new Request(reqUrl, {
                      method: method,
                      headers:
                        init && init.headers !== undefined
                          ? init.headers
                          : input.headers,
                      body: plainRes.body,
                      mode: input.mode,
                      credentials: input.credentials,
                      cache: input.cache,
                      redirect: input.redirect,
                      referrer: input.referrer,
                      referrerPolicy: input.referrerPolicy,
                      integrity: input.integrity,
                      keepalive: input.keepalive,
                      signal: (init && init.signal) || input.signal,
                    });
                    return origFetch.call(self, nextReqPlain);
                  })
                  .catch(function () {
                    return origFetch.apply(self, origArgs);
                  });
              }
              return Promise.resolve()
                .then(function () {
                  return input.clone().text();
                })
                .then(
                  function (bodyText) {
                    try {
                      var srcHeaders =
                        init && init.headers !== undefined
                          ? init.headers
                          : input.headers;
                      var extracted = extractHeadersForRewrite(srcHeaders);
                      var res = rewriteOutboundRequest(
                        {
                          url: reqUrl,
                          headers: extracted.data,
                          body: bodyText,
                        },
                        reqOpts
                      );
                      logRewriteOutcome(
                        "fetch(Request)",
                        "url",
                        reqUrl,
                        extracted.data,
                        bodyText,
                        res,
                        reqOpts
                      );
                      if (res.changed) {
                        var rebuiltHeaders = restoreRewrittenHeaders(
                          extracted.kind,
                          res.headers
                        );
                        var reqInit = {
                          method: method,
                          headers: rebuiltHeaders,
                          body: res.body,
                          mode: input.mode,
                          credentials: input.credentials,
                          cache: input.cache,
                          redirect: input.redirect,
                          referrer: input.referrer,
                          referrerPolicy: input.referrerPolicy,
                          integrity: input.integrity,
                          keepalive: input.keepalive,
                          signal: (init && init.signal) || input.signal,
                        };
                        var nextReq = new Request(res.url, reqInit);
                        return attachPassiveContextTap(
                          res.url,
                          origFetch.call(self, nextReq)
                        );
                      }
                    } catch (e) {
                      /* fail-open */
                    }
                    return attachPassiveContextTap(
                      reqUrl,
                      origFetch.apply(self, origArgs)
                    );
                  },
                  function () {
                    return attachPassiveContextTap(
                      reqUrl,
                      origFetch.apply(self, origArgs)
                    );
                  }
                );
            }

            try {
              var srcHdrs =
                init && init.headers !== undefined ? init.headers : input.headers;
              var extReq = extractHeadersForRewrite(srcHdrs);
              var syncOpts = currentRewriteOpts();
              var syncRes = rewriteOutboundRequest(
                {
                  url: reqUrl,
                  headers: extReq.data,
                  body: hasInitBody ? init.body : undefined,
                },
                syncOpts
              );
              logRewriteOutcome(
                "fetch(Request)",
                "url",
                reqUrl,
                extReq.data,
                hasInitBody ? init.body : undefined,
                syncRes,
                syncOpts
              );
              if (syncRes.changed) {
                var nextInit = Object.assign({}, init || {});
                nextInit.headers = restoreRewrittenHeaders(
                  extReq.kind,
                  syncRes.headers
                );
                if (hasInitBody) nextInit.body = syncRes.body;
                var updatedReq =
                  syncRes.url !== reqUrl
                    ? new Request(syncRes.url, input)
                    : input;
                return attachPassiveContextTap(
                  syncRes.url,
                  origFetch.call(self, updatedReq, nextInit)
                );
              }
            } catch (e) {
              /* fail-open */
            }
            return attachPassiveContextTap(
              reqUrl,
              origFetch.apply(self, origArgs)
            );
          }

          var urlStr =
            typeof input === "string" ? input : input != null ? String(input) : "";
          try {
            var extInit = extractHeadersForRewrite(init && init.headers);
            var fetchOpts = currentRewriteOpts();
            if (
              fetchOpts.enabled &&
              init &&
              urlStr.indexOf(PLAY_LOG_MARKER) !== -1
            ) {
              if (isBinaryBuffer(init.body)) {
                var fBin = rewriteBinaryPlayLogSync(urlStr, init.body, fetchOpts);
                if (fBin.isGzip) {
                  return rewriteGzipPlayLogAsync(urlStr, init.body, fetchOpts).then(
                    function (fGz) {
                      if (fGz.changed) {
                        logRewriteOutcome("fetch(gzip)", "body", urlStr, undefined, fGz.origText, fGz.res, fetchOpts);
                        var gzInit = Object.assign({}, init, { body: fGz.data });
                        return origFetch.call(self, urlStr, gzInit);
                      }
                      return origFetch.apply(self, origArgs);
                    }
                  );
                }
                if (fBin.changed) {
                  logRewriteOutcome("fetch", "body", urlStr, undefined, fBin.origText, fBin.res, fetchOpts);
                  var binInit = Object.assign({}, init, { body: fBin.data });
                  return origFetch.call(self, urlStr, binInit);
                }
              } else if (isBlobObj(init.body)) {
                return rewriteBlobPlayLogAsync(urlStr, init.body, fetchOpts).then(
                  function (fBlob) {
                    if (fBlob.changed) {
                      logRewriteOutcome("fetch(Blob)", "body", urlStr, undefined, fBlob.origText, fBlob.res, fetchOpts);
                      var blobInit = Object.assign({}, init, { body: fBlob.data });
                      return origFetch.call(self, urlStr, blobInit);
                    }
                    return origFetch.apply(self, origArgs);
                  }
                );
              }
            }
            var res2 = rewriteOutboundRequest(
              {
                url: urlStr,
                headers: extInit.data,
                body: init ? init.body : undefined,
              },
              fetchOpts
            );
            logRewriteOutcome(
              "fetch",
              "url",
              urlStr,
              extInit.data,
              init ? init.body : undefined,
              res2,
              fetchOpts
            );
            if (res2.changed) {
              var clonedInit = init ? Object.assign({}, init) : undefined;
              if (clonedInit && extInit.kind !== "none") {
                clonedInit.headers = restoreRewrittenHeaders(
                  extInit.kind,
                  res2.headers
                );
              }
              if (clonedInit && init.body !== undefined) {
                clonedInit.body = res2.body;
              }
              return attachPassiveContextTap(
                res2.url,
                clonedInit !== undefined
                  ? origFetch.call(self, res2.url, clonedInit)
                  : origFetch.call(self, res2.url)
              );
            }
          } catch (e) {
            /* fail-open */
          }
          return attachPassiveContextTap(
            urlStr,
            origFetch.apply(self, origArgs)
          );
        };
      }

      if (
        typeof navigator !== "undefined" &&
        typeof navigator.sendBeacon === "function"
      ) {
        var origSendBeacon = navigator.sendBeacon;
        navigator.sendBeacon = function (url, data) {
          var navSelf = this;
          var nextData = data;
          try {
            var urlStr =
              typeof url === "string" ? url : url != null ? String(url) : "";
            if (urlStr.indexOf(PLAY_LOG_MARKER) !== -1) {
              var opts = currentRewriteOpts();
              if (opts.enabled) {
                if (typeof data === "string") {
                  var res = rewriteOutboundRequest(
                    { url: urlStr, body: data },
                    opts
                  );
                  if (res.changed) {
                    nextData = res.body;
                    logRewriteOutcome("sendBeacon", "body", urlStr, undefined, data, res, opts);
                  }
                } else if (isBinaryBuffer(data)) {
                  var bRes = rewriteBinaryPlayLogSync(urlStr, data, opts);
                  if (bRes.isGzip) {
                    rewriteGzipPlayLogAsync(urlStr, data, opts).then(function (bgz) {
                      if (bgz.changed) {
                        logRewriteOutcome("sendBeacon(gzip)", "body", urlStr, undefined, bgz.origText, bgz.res, opts);
                      }
                      origSendBeacon.call(navSelf, url, bgz.data);
                    });
                    return true;
                  }
                  if (bRes.changed) {
                    nextData = bRes.data;
                    logRewriteOutcome("sendBeacon", "body", urlStr, undefined, bRes.origText, bRes.res, opts);
                  }
                } else if (isBlobObj(data)) {
                  rewriteBlobPlayLogAsync(urlStr, data, opts).then(function (blRes) {
                    if (blRes.changed) {
                      logRewriteOutcome("sendBeacon(Blob)", "body", urlStr, undefined, blRes.origText, blRes.res, opts);
                    }
                    origSendBeacon.call(navSelf, url, blRes.data);
                  });
                  return true;
                }
              }
            }
          } catch (e) {
            nextData = data;
          }
          return origSendBeacon.call(this, url, nextData);
        };
      }

      logHighLock(
        "hooks installed at document-start (lockHigh=" +
          state.lockHigh +
          ", targetLevel=" +
          DEFAULT_TARGET_LEVEL +
          ")"
      );
    } catch (e) {
      /* 忽略环境限制 */
    }
  }

  // ---------------------------------------------------------------------
  // 视觉样式与 SVG 构建器（Trusted Types 安全）
  // ---------------------------------------------------------------------

  var SVG_NS = "http://www.w3.org/2000/svg";
  var PATH_EXPAND = "M7.41 8.59 12 13.17l4.59-4.58L18 10l-6 6-6-6z"; // 向下箭头
  var PATH_COLLAPSE = "M7.41 15.41 12 10.83l4.59 4.58L18 14l-6-6-6 6z"; // 向上箭头
  var PATH_REFRESH =
    "M17.65 6.35A7.958 7.958 0 0 0 12 4c-4.42 0-7.99 3.58-7.99 8s3.57 8 7.99 8c3.73 0 6.84-2.55 7.73-6h-2.08A5.99 5.99 0 0 1 12 18c-3.31 0-6-2.69-6-6s2.69-6 6-6c1.66 0 3.14.69 4.22 1.78L13 11h7V4l-2.35 2.35z";
  var PATH_SPARKLE =
    "M12 2C12 7.5 16.5 12 22 12C16.5 12 12 16.5 12 22C12 16.5 7.5 12 2 12C7.5 12 12 7.5 12 2Z";
  var PATH_TUNE =
    "M3 17v2h6v-2H3zM3 5v2h10V5H3zm10 16v-2h8v-2h-8v-2h-2v6h2zM7 9v2H3v2h4v2h2V9H7zm14 4v-2H11v2h10zm-6-4h2V7h4V5h-4V3h-2v6z";
  var PATH_DIAG =
    "M3 13h2v-2H3v2zm0 4h2v-2H3v2zm0-8h2V7H3v2zm4 4h14v-2H7v2zm0 4h14v-2H7v2zM7 7v2h14V7H7z";

  function createSvgIcon(d, size, cls) {
    var svg = document.createElementNS(SVG_NS, "svg");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("width", String(size || 15));
    svg.setAttribute("height", String(size || 15));
    svg.setAttribute("fill", "currentColor");
    if (cls) svg.setAttribute("class", cls);
    var path = document.createElementNS(SVG_NS, "path");
    path.setAttribute("d", d);
    svg.appendChild(path);
    return { svg: svg, path: path };
  }

  var CSS =
    ":host{all:initial}" +
    "*{box-sizing:border-box}" +
    "@keyframes gub-spin{to{transform:rotate(360deg)}}" +
    "@keyframes gub-pulse{0%,100%{opacity:.45}50%{opacity:.9}}" +
    /* 尺寸与位置必须共用缓动，才能在展开时保持选定的边缘不动。 */
    ".wrap{" +
    "position:fixed;z-index:2147483646;overflow:hidden;user-select:none;" +
    "display:flex;flex-direction:column;align-items:flex-end;" +
    "--gub-w:" + FULL_W + "px;--gub-gap:6px;" +
    "--gub-dur:" + ANIM_MS + "ms;--gub-ease:cubic-bezier(.2,0,0,1);" +
    "font-size:12px;line-height:1.4;" +
    "font-family:var(--gub-font,'Google Sans Flex','Google Sans','Helvetica Neue',Arial,sans-serif);" +
    "color:var(--gem-sys-color--on-surface,#1f1f1f);" +
    "--gub-bg:var(--gem-sys-color--surface-container,#f0f4f9);" +
    "--gub-card:var(--gem-sys-color--surface-container-lowest,#ffffff);" +
    "--gub-sub:var(--gem-sys-color--on-surface-variant,#444746);" +
    "--gub-border:var(--gem-sys-color--outline-variant,#c4c7c5);" +
    "--gub-track:var(--gem-sys-color--surface-variant,#dde3ea);" +
    "--gub-ok:#188038;" +
    "--gub-warn:#e37400;" +
    "--gub-danger:#d93025;" +
    "background:color-mix(in srgb,var(--gub-bg) 86%,transparent);" +
    "backdrop-filter:blur(18px) saturate(160%);-webkit-backdrop-filter:blur(18px) saturate(160%);" +
    "border:1px solid color-mix(in srgb,var(--gub-border) 60%,transparent);" +
    "border-radius:18px;" +
    "box-shadow:0 8px 28px -4px rgba(0,0,0,.12),0 2px 6px -1px rgba(0,0,0,.06);" +
    "opacity:.72;transform:translateZ(0);" +
    "transition:width var(--gub-dur) var(--gub-ease),height var(--gub-dur) var(--gub-ease)," +
    "left var(--gub-dur) var(--gub-ease),top var(--gub-dur) var(--gub-ease)," +
    "opacity .22s ease,transform .22s ease,box-shadow .22s ease," +
    "border-radius var(--gub-dur) var(--gub-ease)" +
    "}" +
    // 测量与起点钉位那一帧必须完全没有过渡，否则会把量出来的中间态播成动画
    ".wrap.no-anim,.wrap.measure,.wrap.measure *{transition:none!important}" +
    ".wrap.dragging{transition:none!important}" +
    ".wrap:hover,.wrap:focus-within,.wrap.dragging{" +
    "opacity:1;" +
    "box-shadow:0 12px 32px -4px rgba(0,0,0,.18),0 4px 10px -2px rgba(0,0,0,.08);" +
    "border-color:color-mix(in srgb,var(--gub-border) 90%,transparent)" +
    "}" +
    ".wrap.dragging{cursor:grabbing}" +
    /* 同步测量态，不参与过渡或绘制。 */
    ".wrap.m-full{width:" + FULL_W + "px!important;height:auto!important}" +
    ".wrap.m-min{width:auto!important;height:auto!important}" +
    ".wrap.m-min .body{position:absolute;left:0;top:0;visibility:hidden}" +
    "@media (prefers-reduced-motion:reduce){.wrap,.wrap *{transition:none!important}" +
    ".spinning,.skeleton{animation:none}}" +
    /* 顶部栏：标题与概览胶囊通过 max-width + opacity 交叉过渡，不再 display 硬切 */
    ".head{display:flex;align-items:center;gap:var(--gub-gap);padding:9px 10px 7px;cursor:grab;" +
    "align-self:stretch;min-width:0;" +
    "transition:padding var(--gub-dur) var(--gub-ease),gap var(--gub-dur) var(--gub-ease)}" +
    ".head:active{cursor:grabbing}" +
    ".brand{display:inline-flex;align-items:center;justify-content:center;width:16px;height:16px;flex-shrink:0;" +
    "color:#4285f4;filter:drop-shadow(0 0 4px rgba(66,133,244,.25))}" +
    ".title{display:inline-flex;align-items:center;gap:4px;flex:1 1 auto;min-width:0;max-width:210px;font-weight:600;font-size:12.5px;letter-spacing:.1px;" +
    "white-space:nowrap;overflow:hidden;" +
    "transition:max-width var(--gub-dur) var(--gub-ease),opacity .18s ease," +
    "margin var(--gub-dur) var(--gub-ease)}" +
    ".title-text{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}" +
    ".tier-badge{display:inline-flex;align-items:center;justify-content:center;flex-shrink:0;" +
    "padding:1px 5px;border-radius:999px;font-size:9px;font-weight:700;letter-spacing:.4px;line-height:1.2;" +
    "color:#1a73e8;background:color-mix(in srgb,#4285f4 15%,var(--gub-card));" +
    "border:1px solid color-mix(in srgb,#4285f4 40%,transparent)}" +
    ".tier-badge:empty{display:none}" +
    ".overage-badge{display:inline-flex;align-items:center;justify-content:center;flex-shrink:0;" +
    "padding:1px 4px;border-radius:999px;font-size:9px;font-weight:600;line-height:1.2;" +
    "color:var(--gub-ok);background:color-mix(in srgb,var(--gub-ok) 12%,var(--gub-card));" +
    "border:1px solid color-mix(in srgb,var(--gub-ok) 35%,transparent)}" +
    ".overage-badge:empty{display:none}" +
    ".actions{display:flex;align-items:center;gap:2px;flex-shrink:0}" +
    "button{all:unset;cursor:pointer;width:22px;height:22px;display:inline-flex;align-items:center;justify-content:center;" +
    "border-radius:8px;color:var(--gub-sub);transition:background .15s ease,color .15s ease,transform .1s ease}" +
    "button:hover{color:var(--gem-sys-color--on-surface,#1f1f1f);" +
    "background:color-mix(in srgb,var(--gem-sys-color--on-surface,#1f1f1f) 9%,transparent)}" +
    "button:active{transform:scale(.92)}" +
    "button.peek-pin{color:#1a73e8;background:color-mix(in srgb,#4285f4 14%,transparent)}" +
    "button.peek-pin:hover{color:#1a73e8;background:color-mix(in srgb,#4285f4 22%,transparent)}" +
    "button.spinning svg{animation:gub-spin .75s linear infinite}" +
    "button.spinning{pointer-events:none;opacity:.65}" +
    "button[disabled]{opacity:.4;pointer-events:none}" +
    /* 灵动胶囊折叠态 (.wrap.min) */
    ".summary{display:inline-flex;align-items:center;gap:6px;flex:0 0 auto;" +
    "font-size:11.5px;font-weight:600;font-variant-numeric:tabular-nums;" +
    "white-space:nowrap;overflow:hidden;" +
    "max-width:0;opacity:0;margin-left:calc(var(--gub-gap) * -1);" +
    "transition:max-width var(--gub-dur) var(--gub-ease),opacity .18s ease," +
    "margin var(--gub-dur) var(--gub-ease)}" +
    ".wrap.min{--gub-gap:7px;border-radius:999px}" +
    ".wrap.min .head{padding:5px 8px 5px 10px}" +
    ".wrap.min .title{max-width:0;opacity:0;margin-left:calc(var(--gub-gap) * -1)}" +
    ".wrap.min .tier-badge,.wrap.min .overage-badge{display:none}" +
    ".wrap.min .summary{max-width:240px;opacity:1;margin-left:0}" +
    ".high-badge{display:none;align-items:center;justify-content:center;flex-shrink:0;" +
    "min-width:18px;height:18px;padding:0 5px;border-radius:999px;" +
    "font-size:10px;font-weight:700;letter-spacing:.2px;line-height:1;" +
    "color:#4285f4;background:color-mix(in srgb,#4285f4 16%,var(--gub-card));" +
    "border:1px solid color-mix(in srgb,#4285f4 45%,transparent)}" +
    ".wrap.min .high-badge.on{display:inline-flex}" +
    ".high-badge.on.drift{display:inline-flex;" +
    "color:var(--gub-warn);background:color-mix(in srgb,var(--gub-warn) 16%,var(--gub-card));" +
    "border-color:color-mix(in srgb,var(--gub-warn) 55%,transparent)}" +
    ".approve-badge{display:none;align-items:center;justify-content:center;flex-shrink:0;" +
    "min-width:18px;height:18px;padding:0 5px;border-radius:999px;" +
    "font-size:10px;font-weight:700;letter-spacing:.2px;line-height:1;" +
    "color:var(--gub-warn);background:color-mix(in srgb,var(--gub-warn) 16%,var(--gub-card));" +
    "border:1px solid color-mix(in srgb,var(--gub-warn) 55%,transparent)}" +
    ".wrap.min .approve-badge.on{display:inline-flex}" +
    ".mention-badge{display:none;align-items:center;justify-content:center;flex-shrink:0;" +
    "min-width:18px;height:18px;padding:0 5px;border-radius:999px;" +
    "font-size:10px;font-weight:700;letter-spacing:.2px;line-height:1;" +
    "color:var(--gub-ok);background:color-mix(in srgb,var(--gub-ok) 15%,var(--gub-card));" +
    "border:1px solid color-mix(in srgb,var(--gub-ok) 48%,transparent)}" +
    ".wrap.min .mention-badge.on{display:inline-flex}" +
    ".ctx-badge{display:none;align-items:center;justify-content:center;flex-shrink:0;" +
    "height:18px;padding:0 6px;border-radius:999px;" +
    "font-size:10px;font-weight:700;font-variant-numeric:tabular-nums;line-height:1}" +
    ".wrap.min .ctx-badge.warn{display:inline-flex;color:var(--gub-warn);" +
    "background:color-mix(in srgb,var(--gub-warn) 15%,var(--gub-card));" +
    "border:1px solid color-mix(in srgb,var(--gub-warn) 50%,transparent)}" +
    ".wrap.min .ctx-badge.danger{display:inline-flex;color:var(--gub-danger);" +
    "background:color-mix(in srgb,var(--gub-danger) 15%,var(--gub-card));" +
    "border:1px solid color-mix(in srgb,var(--gub-danger) 55%,transparent)}" +
    ".pill-item{display:inline-flex;align-items:center;gap:4px;padding:2px 7px;border-radius:999px;" +
    "background:color-mix(in srgb,var(--gub-card) 75%,transparent);" +
    "border:1px solid color-mix(in srgb,var(--gub-border) 35%,transparent)}" +
    ".pill-dot{width:6px;height:6px;border-radius:50%;flex-shrink:0}" +
    ".pill-item.ok .pill-dot{background:var(--gub-ok);box-shadow:0 0 5px color-mix(in srgb,var(--gub-ok) 55%,transparent)}" +
    ".pill-item.warn .pill-dot{background:var(--gub-warn);box-shadow:0 0 5px color-mix(in srgb,var(--gub-warn) 60%,transparent)}" +
    ".pill-item.danger .pill-dot{background:var(--gub-danger);box-shadow:0 0 6px color-mix(in srgb,var(--gub-danger) 70%,transparent)}" +
    ".pill-item.warn{color:var(--gub-warn)}" +
    ".pill-item.danger{color:var(--gub-danger)}" +
    /* 主体区：宽度固定为整卡宽度并右对齐，动画期间只被裁切、不重排 */
    ".body{padding:0 9px 9px;display:flex;flex-direction:column;gap:6px;" +
    "flex:0 0 auto;align-self:flex-end;width:calc(var(--gub-w) - 2px);" +
    "transition:opacity .2s ease .06s}" +
    ".wrap.min .body{opacity:0;transition:opacity .14s ease}" +
    ".rows{display:flex;flex-direction:column;gap:6px}" +
    ".row{" +
    "padding:8px 10px;border-radius:12px;" +
    "background:color-mix(in srgb,var(--gub-card) 68%,transparent);" +
    "border:1px solid color-mix(in srgb,var(--gub-border) 32%,transparent);" +
    "transition:border-color .2s ease,background .2s ease" +
    "}" +
    ".row:hover{background:color-mix(in srgb,var(--gub-card) 92%,transparent);" +
    "border-color:color-mix(in srgb,var(--gub-border) 55%,transparent)}" +
    ".row.warn{border-color:color-mix(in srgb,var(--gub-warn) 38%,transparent)}" +
    ".row.danger{border-color:color-mix(in srgb,var(--gub-danger) 45%,transparent);" +
    "background:color-mix(in srgb,var(--gub-danger) 5%,var(--gub-card))}" +
    /* 卡片第一行：标题 + 百分比 */
    ".top{display:flex;justify-content:space-between;align-items:baseline;gap:6px}" +
    ".name{font-size:11.5px;font-weight:500;color:var(--gub-sub)}" +
    ".pct{font-variant-numeric:tabular-nums;display:inline-flex;align-items:baseline;gap:1px}" +
    ".pct-int{font-size:13.5px;font-weight:700;letter-spacing:-.2px}" +
    ".pct-dec{font-size:10.5px;font-weight:600;opacity:.68}" +
    ".pct-unit{font-size:10px;font-weight:500;color:var(--gub-sub);margin-left:2px}" +
    ".row.warn .pct-int,.row.warn .pct-dec{color:var(--gub-warn)}" +
    ".row.danger .pct-int,.row.danger .pct-dec{color:var(--gub-danger)}" +
    /* 卡片第二行：圆角进度条与窗口时间进度参考刻度 */
    ".bar{position:relative;height:6px;border-radius:999px;background:color-mix(in srgb,var(--gub-track) 80%,transparent);" +
    "overflow:hidden;margin:6px 0 5px;box-shadow:inset 0 1px 2px rgba(0,0,0,.06)}" +
    ".fill{height:100%;width:0%;border-radius:999px;" +
    "transition:width .55s cubic-bezier(.22,1,.36,1),background .3s ease}" +
    ".time-tick{display:none;position:absolute;top:0;bottom:0;width:2px;margin-left:-1px;z-index:2;pointer-events:none;" +
    "background:color-mix(in srgb,var(--gem-sys-color--on-surface,#1f1f1f) 55%,transparent)}" +
    ".ok .fill{background:linear-gradient(90deg,#188038,#34a853)}" +
    ".warn .fill{background:linear-gradient(90deg,#e37400,#fbbc04)}" +
    ".danger .fill{background:linear-gradient(90deg,#c5221f,#ea4335)}" +
    /* GXU 算力点数与单轮耗点常驻小字 */
    ".credits-row{display:flex;justify-content:space-between;align-items:center;gap:6px;margin-bottom:4px;" +
    "font-size:10px;color:var(--gub-sub);font-variant-numeric:tabular-nums;white-space:nowrap}" +
    ".credits-val{overflow:hidden;text-overflow:ellipsis}" +
    ".credits-val:empty{display:none}" +
    ".turn-burn{flex-shrink:0;padding:0 5px;border-radius:4px;font-size:9.5px;font-weight:600;" +
    "color:var(--gub-warn);background:color-mix(in srgb,var(--gub-warn) 12%,transparent)}" +
    ".turn-burn:empty{display:none}" +
    /* 卡片第三行：重置时刻 + 倒计时胶囊 */
    ".meta{display:flex;justify-content:space-between;align-items:center;gap:4px;" +
    "font-size:10.5px;color:var(--gub-sub);font-variant-numeric:tabular-nums}" +
    ".cd-pill{padding:1px 6px;border-radius:999px;font-size:10px;font-weight:500;" +
    "background:color-mix(in srgb,var(--gem-sys-color--on-surface,#1f1f1f) 6%,transparent)}" +
    ".equiv-win{margin-top:3px;font-size:10px;color:var(--gub-sub);font-variant-numeric:tabular-nums;opacity:.88}" +
    ".equiv-win:empty{display:none}" +
    /* 非 GXU 配额池单行紧凑小条 */
    ".aux-strip{display:flex;flex-direction:column;gap:4px}" +
    ".aux-strip:empty{display:none}" +
    ".aux-item{display:flex;align-items:center;justify-content:space-between;gap:6px;" +
    "padding:4px 9px;border-radius:9px;font-size:10.5px;font-variant-numeric:tabular-nums;white-space:nowrap;" +
    "border:1px solid color-mix(in srgb,var(--gub-border) 28%,transparent);" +
    "background:color-mix(in srgb,var(--gub-card) 52%,transparent);transition:border-color .2s ease,background .2s ease}" +
    ".aux-item.idle{color:var(--gub-sub);opacity:.72}" +
    ".aux-item.active{color:var(--gem-sys-color--on-surface,#1f1f1f);opacity:1;" +
    "border-color:color-mix(in srgb,var(--gub-warn) 48%,transparent);" +
    "background:color-mix(in srgb,var(--gub-warn) 8%,var(--gub-card))}" +
    ".aux-label{font-weight:500;overflow:hidden;text-overflow:ellipsis}" +
    ".aux-right{display:inline-flex;align-items:center;gap:6px;flex-shrink:0}" +
    ".aux-count{font-weight:600}" +
    ".aux-item.active .aux-count{color:var(--gub-warn)}" +
    ".aux-cd{padding:0 5px;border-radius:999px;font-size:9.5px;color:var(--gub-sub);" +
    "background:color-mix(in srgb,var(--gem-sys-color--on-surface,#1f1f1f) 6%,transparent)}" +
    /* 当前会话紧凑状态栏（两行：轮数耗时 + 上下文估算进度条） */
    ".session-bar{display:flex;flex-direction:column;gap:4px;" +
    "padding:5px 9px;border-radius:9px;font-size:10.5px;color:var(--gub-sub);" +
    "font-variant-numeric:tabular-nums;" +
    "background:color-mix(in srgb,var(--gub-card) 58%,transparent);" +
    "border:1px solid color-mix(in srgb,var(--gub-border) 30%,transparent);" +
    "transition:border-color .2s ease,background .2s ease,color .2s ease}" +
    ".session-top{white-space:nowrap;overflow:hidden;text-overflow:ellipsis}" +
    ".session-ctx{display:flex;align-items:center;gap:6px;min-width:0}" +
    ".ctx-track{flex:1 1 auto;height:4px;border-radius:999px;overflow:hidden;background:var(--gub-track)}" +
    ".ctx-fill{height:100%;width:0%;border-radius:999px;background:var(--gub-ok);" +
    "transition:width .25s ease,background .2s ease}" +
    ".ctx-label{flex:0 0 auto;font-size:10px;color:var(--gub-sub);white-space:nowrap}" +
    ".audio-warn{font-size:10px;color:var(--gub-warn);line-height:1.3}" +
    ".stall-banner{display:none;padding:6px 8px;border-radius:8px;font-size:10.5px;line-height:1.35;" +
    "color:var(--gub-warn);background:color-mix(in srgb,var(--gub-warn) 12%,var(--gub-card));" +
    "border:1px solid color-mix(in srgb,var(--gub-warn) 45%,transparent)}" +
    ".stall-banner.clickable{cursor:pointer}" +
    ".session-bar.warn{color:var(--gub-warn);font-weight:600;" +
    "border-color:color-mix(in srgb,var(--gub-warn) 52%,transparent);" +
    "background:color-mix(in srgb,var(--gub-warn) 9%,var(--gub-card))}" +
    ".session-bar.warn .ctx-fill{background:var(--gub-warn)}" +
    ".session-bar.warn .ctx-label{color:var(--gub-warn)}" +
    ".session-bar.danger{color:var(--gub-danger);font-weight:600;" +
    "border-color:color-mix(in srgb,var(--gub-danger) 55%,transparent);" +
    "background:color-mix(in srgb,var(--gub-danger) 10%,var(--gub-card))}" +
    ".session-bar.danger .ctx-fill{background:var(--gub-danger)}" +
    ".session-bar.danger .ctx-label{color:var(--gub-danger)}" +
    /* 骨架屏与错误栏 */
    ".skeleton{padding:10px;border-radius:12px;text-align:center;font-size:11px;color:var(--gub-sub);" +
    "background:color-mix(in srgb,var(--gub-card) 50%,transparent);animation:gub-pulse 1.5s ease-in-out infinite}" +
    ".err{padding:6px 8px;border-radius:8px;font-size:11px;line-height:1.35;word-break:break-word;" +
    "color:var(--gub-danger);background:color-mix(in srgb,var(--gub-danger) 10%,transparent);" +
    "border:1px solid color-mix(in srgb,var(--gub-danger) 25%,transparent)}" +
    ".err:empty{display:none}" +
    /* 底部状态栏 */
    ".lock-row{display:flex;align-items:center;justify-content:space-between;gap:8px;" +
    "padding:6px 10px;border-radius:11px;" +
    "background:color-mix(in srgb,var(--gub-card) 68%,transparent);" +
    "border:1px solid color-mix(in srgb,var(--gub-border) 32%,transparent)}" +
    ".lock-label{font-size:11.5px;font-weight:500;color:var(--gem-sys-color--on-surface,#1f1f1f)}" +
    ".lock-switch{position:relative;width:32px;height:18px;border-radius:999px;flex-shrink:0;" +
    "background:var(--gub-track);border:1px solid color-mix(in srgb,var(--gub-border) 55%,transparent);" +
    "transition:background .18s ease,border-color .18s ease}" +
    ".lock-switch:hover{background:color-mix(in srgb,var(--gub-track) 82%,var(--gem-sys-color--on-surface,#1f1f1f))}" +
    ".lock-switch.on{background:#4285f4;border-color:#4285f4}" +
    ".lock-switch.on:hover{background:#3367d6;border-color:#3367d6}" +
    ".lock-thumb{position:absolute;top:2px;left:2px;width:12px;height:12px;border-radius:50%;" +
    "background:#ffffff;box-shadow:0 1px 2px rgba(0,0,0,.22);transition:transform .18s cubic-bezier(.2,0,0,1)}" +
    ".lock-switch.on .lock-thumb{transform:translateX(14px)}" +
    ".auto-approve-row{flex-direction:column;align-items:stretch;gap:3px}" +
    ".auto-approve-row.on{border-color:color-mix(in srgb,var(--gub-warn) 55%,transparent);" +
    "background:color-mix(in srgb,var(--gub-warn) 8%,var(--gub-card))}" +
    ".auto-approve-top{display:flex;align-items:center;justify-content:space-between;gap:8px}" +
    ".approve-title-wrap{display:inline-flex;align-items:center;gap:5px;min-width:0}" +
    ".approve-count{font-size:10px;font-weight:600;padding:0 5px;border-radius:999px;" +
    "font-variant-numeric:tabular-nums;color:var(--gub-warn);" +
    "background:color-mix(in srgb,var(--gub-warn) 14%,transparent)}" +
    ".approve-count:empty{display:none}" +
    ".lock-switch.warn-switch.on{background:var(--gub-warn);border-color:var(--gub-warn)}" +
    ".lock-switch.warn-switch.on:hover{background:#c56200;border-color:#c56200}" +
    ".approve-hint{font-size:10px;line-height:1.3;color:var(--gub-sub)}" +
    ".auto-approve-row.on .approve-hint{color:var(--gub-warn);font-weight:500}" +
    ".mention-row{flex-direction:column;align-items:stretch;gap:5px}" +
    ".mention-row.on{border-color:color-mix(in srgb,var(--gub-ok) 42%,transparent);" +
    "background:color-mix(in srgb,var(--gub-ok) 5%,var(--gub-card))}" +
    ".mention-top{display:flex;align-items:center;justify-content:space-between;gap:6px}" +
    ".mention-title-wrap{display:inline-flex;align-items:center;gap:5px;min-width:0}" +
    ".mention-scope-btn{width:auto;height:18px;padding:0 6px;border-radius:999px;font-size:9.5px;font-weight:600;" +
    "color:var(--gub-ok);background:color-mix(in srgb,var(--gub-ok) 12%,var(--gub-card));" +
    "border:1px solid color-mix(in srgb,var(--gub-ok) 35%,transparent);white-space:nowrap}" +
    ".mention-scope-btn:hover{background:color-mix(in srgb,var(--gub-ok) 20%,var(--gub-card));color:var(--gub-ok)}" +
    ".mention-input-wrap{display:flex;align-items:center;gap:4px}" +
    ".mention-input{flex:1 1 auto;min-width:0;height:24px;padding:0 8px;border-radius:7px;font-size:11px;" +
    "font-family:inherit;color:var(--gem-sys-color--on-surface,#1f1f1f);" +
    "background:var(--gub-card);border:1px solid color-mix(in srgb,var(--gub-border) 65%,transparent);" +
    "outline:none;user-select:text;-webkit-user-select:text}" +
    ".mention-input:focus{border-color:#4285f4;box-shadow:0 0 0 2px color-mix(in srgb,#4285f4 18%,transparent)}" +
    ".mention-reset-btn{width:auto;height:24px;padding:0 7px;border-radius:7px;font-size:10px;font-weight:500;" +
    "color:var(--gub-sub);border:1px solid color-mix(in srgb,var(--gub-border) 50%,transparent);white-space:nowrap}" +
    ".mention-hint{font-size:10px;line-height:1.3;color:var(--gub-sub)}" +
    ".mention-row.on .mention-hint{color:var(--gub-ok)}" +
    ".foot{padding:2px 2px 0;font-size:10px;color:var(--gub-sub);" +
    "display:flex;justify-content:space-between;align-items:center;gap:6px;opacity:.85}" +
    ".foot-left{display:inline-flex;align-items:center;gap:5px}" +
    ".status-dot{width:5px;height:5px;border-radius:50%;background:var(--gub-ok)}" +
    ".status-dot.err-dot{background:var(--gub-danger)}";

  function el(tag, cls, text) {
    var n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text != null) n.textContent = text;
    return n;
  }

  function pageFontStack() {
    var pageFont = "";
    try {
      pageFont = getComputedStyle(document.body).fontFamily || "";
    } catch (e) {
      pageFont = "";
    }
    if (!pageFont || pageFont === "none") pageFont = "";
    return (
      "'Google Sans Flex','Google Sans'," +
      (pageFont ? pageFont + "," : "") +
      "'Helvetica Neue',Arial,sans-serif"
    );
  }

  // ---------------------------------------------------------------------
  // 几何：显式 px 宽高 + 钉住右边缘与一条水平边
  // ---------------------------------------------------------------------

  // 把目标尺寸换算成 left/top。右边缘与钉住的那条水平边在动画中保持不变，
  // 于是展开/收起是单向的：钉顶边就向下长，钉底边就向上长。
  function paintSize(w, h, pos) {
    var box = state.panel;
    if (!box) return;
    var left = pos.right - w;
    var top = state.vAnchor === "top" ? pos.y : pos.y - h;
    box.style.left = Math.round(left) + "px";
    box.style.top = Math.round(top) + "px";
    box.style.right = "auto";
    box.style.bottom = "auto";
    box.style.width = Math.round(w) + "px";
    box.style.height = Math.round(h) + "px";
  }

  function clampPos(pos, w, h) {
    var min = 6;
    var maxRight = Math.max(min + w, window.innerWidth - min);
    var right = Math.min(Math.max(pos.right, min + w), maxRight);
    var y;
    if (state.vAnchor === "top") {
      y = Math.min(Math.max(pos.y, min), Math.max(min, window.innerHeight - h - min));
    } else {
      y = Math.min(Math.max(pos.y, min + h), Math.max(min + h, window.innerHeight - min));
    }
    return { right: right, y: y };
  }

  // 只在恢复或拖动落位时选边，动画过程中不改变展开方向。
  function pickVAnchor(topEdge, bottomEdge) {
    var need = state.fullH > 0 ? state.fullH : 240;
    var below = window.innerHeight - topEdge - 6;
    var above = bottomEdge - 6;
    var preferTop = (topEdge + bottomEdge) / 2 <= window.innerHeight / 2;
    if (preferTop && (below >= need || above < need)) return "top";
    if (!preferTop && (above >= need || below < need)) return "bottom";
    return preferTop ? "bottom" : "top";
  }

  // 在独立副本上量尺寸，避免打断正文和标题正在进行的过渡。
  function measureSizes() {
    var box = state.panel;
    if (!box || !box.parentNode) return;
    var probe = box.cloneNode(true);
    probe.className = "wrap measure m-full";
    probe.setAttribute("aria-hidden", "true");
    probe.style.visibility = "hidden";
    probe.style.pointerEvents = "none";
    probe.style.left = "-10000px";
    probe.style.top = "0";
    box.parentNode.appendChild(probe);
    state.fullH = probe.offsetHeight;
    probe.classList.remove("m-full");
    probe.classList.add("m-min", "min");
    state.minW = probe.offsetWidth;
    state.minH = probe.offsetHeight;
    probe.remove();
    state.sizesReady = true;
    state.sizesDirty = false;
  }

  // 把外框落到当前状态应有的尺寸。animate=true 时先把起点钉回“当前视觉尺寸”，
  // 再放开过渡播到目标尺寸；起点与终点各自独立夹取，因此打断/反向都不会跳。
  function applyCurrent(animate) {
    var box = state.panel;
    if (!box || state.dragging) return;
    var r = box.getBoundingClientRect();
    var fromW = r.width;
    var fromH = r.height;
    var measurable = state.wrap && document.body.contains(state.wrap);
    if (measurable && (!state.sizesReady || state.sizesDirty)) measureSizes();

    var w = state.expanded ? FULL_W : state.minW;
    var h = state.expanded ? state.fullH : state.minH;
    if (!(w > 0) || !(h > 0)) return;

    var restored = null;
    var migrated = false;
    if (state.pendingPos) {
      var saved = state.pendingPos;
      var refH = saved.fullHeight ? state.fullH : state.minH;
      var top = saved.edge === "top" ? saved.y : saved.y - refH;
      var bottom = top + refH;
      state.vAnchor = pickVAnchor(top, bottom);
      restored = {
        right: saved.right,
        y: state.vAnchor === "top" ? top : bottom,
      };
      // 旧位置要用真实内容高度迁移，不能把骨架屏高度当成整卡高度。
      if (state.rowsWrap.children.length || state.errBox.textContent) {
        state.pendingPos = null;
        migrated = true;
      }
    }

    var startPos = {
      right: r.right,
      y: state.vAnchor === "top" ? r.top : r.bottom,
    };
    var endPos = clampPos(restored || startPos, w, h);
    if (migrated) savePosition(endPos);
    var settled =
      Math.round(w) === Math.round(fromW) &&
      Math.round(h) === Math.round(fromH) &&
      Math.round(endPos.right) === Math.round(startPos.right) &&
      Math.round(endPos.y) === Math.round(startPos.y);

    box.classList.add("no-anim");
    if (animate && !settled && fromW > 0 && fromH > 0) {
      paintSize(fromW, fromH, startPos);
      void box.offsetHeight;
      box.classList.remove("no-anim");
      paintSize(w, h, endPos);
      return;
    }
    paintSize(w, h, endPos);
    void box.offsetHeight;
    box.classList.remove("no-anim");
  }

  function syncToggleButtonUi() {
    if (!state.btnToggle) return;
    var isPeeking = !!state.collapsed && !!state.expanded && !!state.peeking;
    if (state.iconTogglePath) {
      state.iconTogglePath.setAttribute(
        "d",
        state.collapsed ? PATH_EXPAND : PATH_COLLAPSE
      );
    }
    state.btnToggle.classList.toggle("peek-pin", isPeeking);
    state.btnToggle.title = state.collapsed
      ? isPeeking
        ? "固定展开详情面板（当前仅悬停预览）"
        : "展开详情面板"
      : "收起为迷你胶囊";
  }

  // 展开/收起时，类切换与尺寸过渡同时发生。
  function applyExpanded(expanded, opts) {
    opts = opts || {};
    var box = state.panel;
    if (!box) return;
    if (state.peekLeaveTimer) {
      clearTimeout(state.peekLeaveTimer);
      state.peekLeaveTimer = null;
    }
    if (opts.persist) {
      state.collapsed = !expanded;
    }
    if (state.expanded === !!expanded && box.classList.contains("min") === !expanded) {
      syncToggleButtonUi();
      if (opts.persist) savePrefs({ collapsed: !expanded });
      return;
    }
    state.expanded = !!expanded;
    box.classList.toggle("min", !state.expanded);
    state.sizesDirty = true; // 标题/概览互换后宽度不同，重新量
    applyCurrent(true);

    syncToggleButtonUi();
    if (opts.persist) savePrefs({ collapsed: !state.expanded });
  }

  // 用户主动点击展开/收起（或双击顶栏）一律基于持久化折叠态翻转，
  // 避免悬停临时预览（peeking）提前将 state.expanded 置 true 导致无法切回常驻展开。
  function toggleCollapsed() {
    var nextExpanded = !!state.collapsed;
    state.peeking = false;
    state.collapsed = !nextExpanded;
    state.collapseCooldownUntil = nextExpanded ? 0 : Date.now() + ANIM_MS + 80;
    applyExpanded(nextExpanded, { persist: true });
    if (nextExpanded) {
      flashFootHint("已固定展开详情面板");
    }
  }

  function schedulePeekCollapse() {
    if (!state.peeking || state.dragging) return;
    if (state.peekLeaveTimer) clearTimeout(state.peekLeaveTimer);
    state.peekLeaveTimer = setTimeout(function () {
      state.peekLeaveTimer = null;
      if (!state.peeking || state.dragging) return;
      state.peeking = false;
      applyExpanded(false, { persist: false });
    }, PEEK_LEAVE_DELAY_MS);
  }

  // 悬停展开不改写手动选择的折叠状态。
  function bindHoverPeek(box) {
    box.addEventListener("pointerenter", function () {
      if (state.peekLeaveTimer) {
        clearTimeout(state.peekLeaveTimer);
        state.peekLeaveTimer = null;
      }
      if (!state.collapsed || state.expanded || state.dragging) return;
      if (state.collapseCooldownUntil && Date.now() < state.collapseCooldownUntil) {
        return;
      }
      state.peeking = true;
      applyExpanded(true, { persist: false });
    });
    box.addEventListener("pointerleave", function (e) {
      if (e.pointerType === "mouse" && e.buttons) return;
      schedulePeekCollapse();
    });
  }

  function syncLockUi() {
    var on = !!state.lockHigh;
    var driftedLinks = on ? getDriftedLinks() : [];
    var drift = driftedLinks.length > 0;
    var driftChanged = drift !== state.protocolDrift;
    state.protocolDrift = drift;

    if (state.highBadge) {
      state.highBadge.classList.toggle("on", on);
      state.highBadge.classList.toggle("drift", drift);
      state.highBadge.textContent = drift ? "H?" : "H";
      if (drift) {
        var maxMiss = 0;
        for (var i = 0; i < driftedLinks.length; i++) {
          var e = state.linkHealth && state.linkHealth[driftedLinks[i]];
          if (e && e.consecutiveMisses > maxMiss) maxMiss = e.consecutiveMisses;
        }
        state.highBadge.title =
          "高思考锁定协议可能发生变更（异常链路：" +
          driftedLinks.join(", ") +
          "）：连续 " +
          maxMiss +
          " 轮未命中改写路径，已自动放行原始请求";
      } else {
        state.highBadge.title = state.lockDailyMode
          ? "高思考锁定已开启 (High · 含日常模型)"
          : "高思考锁定已开启 (High · Neon/Carbon)";
      }
    }
    if (state.lockSwitch) {
      state.lockSwitch.classList.toggle("on", on);
      state.lockSwitch.setAttribute("aria-checked", on ? "true" : "false");
    }
    if (state.lockDailySwitch) {
      var dailyOn = !!state.lockDailyMode;
      state.lockDailySwitch.classList.toggle("on", dailyOn);
      state.lockDailySwitch.setAttribute("aria-checked", dailyOn ? "true" : "false");
    }
    if (state.autoReloadSwitch) {
      var reloadOn = !!state.autoReloadOnStall;
      state.autoReloadSwitch.classList.toggle("on", reloadOn);
      state.autoReloadSwitch.setAttribute("aria-checked", reloadOn ? "true" : "false");
    }
    if (state.btnUiSync) {
      state.btnUiSync.disabled = !on;
      state.btnUiSync.title = on
        ? "手动把界面思考等级同步为 High"
        : "锁定 High 已关闭，同步按钮不可用";
    }
    if (driftChanged && state.panel) {
      state.sizesDirty = true;
      applyCurrent(true);
    }
  }

  function buildPanel() {
    var host = el("div", "gemini-usage-bar-host");
    var root = host.attachShadow({ mode: "open" });

    var style = document.createElement("style");
    style.textContent = CSS;
    root.appendChild(style);

    var box = el("div", "wrap");
    box.classList.add("no-anim");
    box.style.setProperty("--gub-font", pageFontStack());

    // 顶部栏
    var head = el("div", "head");
    head.title =
      "拖动可调整位置 · 双击折叠/展开 · 折叠后鼠标悬停即自动展开";

    var brand = el("span", "brand");
    brand.appendChild(createSvgIcon(PATH_SPARKLE, 14).svg);

    var title = el("span", "title");
    var titleText = el("span", "title-text", "Gemini 额度");
    var tierBadge = el("span", "tier-badge");
    var overageBadge = el("span", "overage-badge");
    title.appendChild(titleText);
    title.appendChild(tierBadge);
    title.appendChild(overageBadge);
    var highBadge = el("span", "high-badge", "H");
    highBadge.title = "高思考锁定已开启 (High)";
    var approveBadge = el("span", "approve-badge", "A");
    approveBadge.title = "确认卡自动放行已开启（含内置工具）";
    var mentionBadge = el("span", "mention-badge", "M");
    mentionBadge.title = "自动注入连接器前缀已开启";
    var summary = el("span", "summary");
    var ctxBadge = el("span", "ctx-badge");

    var actions = el("div", "actions");
    var btnDrawer = el("button");
    btnDrawer.setAttribute("type", "button");
    btnDrawer.setAttribute("data-gub-action", "toggle-drawer");
    btnDrawer.setAttribute("aria-label", "展开或收起诊断抽屉");
    btnDrawer.title = "展开/收起诊断抽屉";
    btnDrawer.appendChild(createSvgIcon(PATH_DIAG, 14).svg);

    var btnUiSync = el("button");
    btnUiSync.title = "手动把界面思考等级同步为 High";
    btnUiSync.setAttribute("aria-label", "同步界面思考等级为 High");
    btnUiSync.appendChild(createSvgIcon(PATH_TUNE, 14).svg);

    var btnRefresh = el("button");
    btnRefresh.title = "立即刷新";
    btnRefresh.appendChild(createSvgIcon(PATH_REFRESH, 14).svg);

    var btnToggle = el("button");
    var toggleIcon = createSvgIcon(PATH_COLLAPSE, 16);
    btnToggle.appendChild(toggleIcon.svg);

    actions.appendChild(btnDrawer);
    actions.appendChild(btnUiSync);
    actions.appendChild(btnRefresh);
    actions.appendChild(btnToggle);

    head.appendChild(brand);
    head.appendChild(title);
    head.appendChild(highBadge);
    head.appendChild(approveBadge);
    head.appendChild(mentionBadge);
    head.appendChild(summary);
    head.appendChild(ctxBadge);
    head.appendChild(actions);

    // 内容区
    var body = el("div", "body");
    var errBox = el("div", "err");
    var skeleton = el("div", "skeleton", "正在同步额度数据…");
    var rowsWrap = el("div", "rows");
    var auxStrip = el("div", "aux-strip");
    var sessionBar = el("div", "session-bar");
    var sessionTopEl = el("div", "session-top");
    var sessionCtx = el("div", "session-ctx");
    var ctxTrack = el("div", "ctx-track");
    var ctxFillEl = el("div", "ctx-fill");
    var ctxLabelEl = el("span", "ctx-label");
    ctxTrack.appendChild(ctxFillEl);
    sessionCtx.appendChild(ctxTrack);
    sessionCtx.appendChild(ctxLabelEl);
    var audioWarnEl = el("div", "audio-warn");
    audioWarnEl.style.display = "none";
    var stallBanner = el("div", "stall-banner");
    stallBanner.style.display = "none";
    sessionBar.appendChild(sessionTopEl);
    sessionBar.appendChild(sessionCtx);
    sessionBar.appendChild(audioWarnEl);
    sessionBar.appendChild(stallBanner);

    var lockRow = el("div", "lock-row");
    var lockLabel = el("span", "lock-label", "锁定 High");
    lockLabel.title = "开启后强制 Neon/Carbon 维持 High 思考等级";
    var lockSwitch = el("button", "lock-switch");
    lockSwitch.setAttribute("type", "button");
    lockSwitch.setAttribute("role", "switch");
    lockSwitch.setAttribute("data-gub-switch", "lock-high");
    lockSwitch.title = "切换高思考锁定";
    lockSwitch.appendChild(el("span", "lock-thumb"));
    lockRow.appendChild(lockLabel);
    lockRow.appendChild(lockSwitch);

    var lockDailyRow = el("div", "lock-row");
    var lockDailyLabel = el("span", "lock-label", "覆盖日常模型");
    lockDailyLabel.title = "可选追加覆盖 mode=1（Hydrogen/Helium）日常模型";
    var lockDailySwitch = el("button", "lock-switch");
    lockDailySwitch.setAttribute("type", "button");
    lockDailySwitch.setAttribute("role", "switch");
    lockDailySwitch.setAttribute("data-gub-switch", "lock-daily-mode");
    lockDailySwitch.setAttribute("aria-label", "切换是否覆盖日常模型");
    lockDailySwitch.title = "切换是否覆盖日常模型 (mode=1)";
    lockDailySwitch.appendChild(el("span", "lock-thumb"));
    lockDailyRow.appendChild(lockDailyLabel);
    lockDailyRow.appendChild(lockDailySwitch);

    var approveRow = el("div", "lock-row auto-approve-row");
    var approveTop = el("div", "auto-approve-top");
    var approveTitleWrap = el("span", "approve-title-wrap");
    var approveLabel = el("span", "lock-label", "自动放行");
    approveLabel.title = "开启后自动点击全部工具确认卡（含内置工具，优先始终允许）";
    var approveCountEl = el("span", "approve-count");
    approveTitleWrap.appendChild(approveLabel);
    approveTitleWrap.appendChild(approveCountEl);
    var approveSwitch = el("button", "lock-switch warn-switch");
    approveSwitch.setAttribute("type", "button");
    approveSwitch.setAttribute("role", "switch");
    approveSwitch.setAttribute("data-gub-switch", "auto-approve");
    approveSwitch.setAttribute("aria-label", "切换确认卡自动放行");
    approveSwitch.title = "切换确认卡自动放行";
    approveSwitch.appendChild(el("span", "lock-thumb"));
    approveTop.appendChild(approveTitleWrap);
    approveTop.appendChild(approveSwitch);
    var approveHint = el("div", "approve-hint");
    approveRow.appendChild(approveTop);
    approveRow.appendChild(approveHint);

    var mentionRow = el("div", "lock-row mention-row");
    var mentionTop = el("div", "mention-top");
    var mentionTitleWrap = el("span", "mention-title-wrap");
    var mentionLabel = el("span", "lock-label", "自动注入 MCP");
    mentionLabel.title = "发送消息时自动前置自定义连接器名称（如 @Nexus MCP）";
    var mentionScopeBtn = el("button", "mention-scope-btn", "每会话首条");
    mentionScopeBtn.setAttribute("type", "button");
    mentionScopeBtn.title = "点击切换注入频率：每会话首条 / 每条消息";
    mentionTitleWrap.appendChild(mentionLabel);
    mentionTitleWrap.appendChild(mentionScopeBtn);
    var mentionSwitch = el("button", "lock-switch");
    mentionSwitch.setAttribute("type", "button");
    mentionSwitch.setAttribute("role", "switch");
    mentionSwitch.setAttribute("data-gub-switch", "auto-inject-mention");
    mentionSwitch.setAttribute("aria-label", "切换自动注入 MCP 前缀");
    mentionSwitch.title = "切换自动注入 MCP 连接器名称";
    mentionSwitch.appendChild(el("span", "lock-thumb"));
    mentionTop.appendChild(mentionTitleWrap);
    mentionTop.appendChild(mentionSwitch);

    var mentionInputWrap = el("div", "mention-input-wrap");
    var mentionInput = document.createElement("input");
    mentionInput.type = "text";
    mentionInput.className = "mention-input";
    mentionInput.maxLength = 66;
    mentionInput.placeholder = "连接器名称，默认 " + DEFAULT_NEXUS_MENTION;
    mentionInput.setAttribute("aria-label", "自定义 MCP 连接器名称");
    var mentionResetBtn = el("button", "mention-reset-btn", "默认");
    mentionResetBtn.setAttribute("type", "button");
    mentionResetBtn.title = "恢复默认名称 " + DEFAULT_NEXUS_MENTION;
    mentionInputWrap.appendChild(mentionInput);
    mentionInputWrap.appendChild(mentionResetBtn);
    var mentionHint = el("div", "mention-hint");
    mentionRow.appendChild(mentionTop);
    mentionRow.appendChild(mentionInputWrap);
    mentionRow.appendChild(mentionHint);

    var autoReloadRow = el("div", "lock-row");
    var autoReloadLabel = el("span", "lock-label", "空输入框自动刷新");
    autoReloadLabel.title = "仅在断流探活确认落库且输入框为空时自动刷新（默认关闭）";
    var autoReloadSwitch = el("button", "lock-switch");
    autoReloadSwitch.setAttribute("type", "button");
    autoReloadSwitch.setAttribute("role", "switch");
    autoReloadSwitch.setAttribute("data-gub-switch", "auto-reload-on-stall");
    autoReloadSwitch.setAttribute("aria-label", "切换输入框为空时自动刷新");
    autoReloadSwitch.title = "切换输入框为空时自动刷新";
    autoReloadSwitch.appendChild(el("span", "lock-thumb"));
    autoReloadRow.appendChild(autoReloadLabel);
    autoReloadRow.appendChild(autoReloadSwitch);

    var foot = el("div", "foot");
    var footLeft = el("span", "foot-left");
    var footDot = el("span", "status-dot");
    var footTime = el("span", null, "准备就绪");
    footLeft.appendChild(footDot);
    footLeft.appendChild(footTime);
    var footHint = el("span", null, "自动同步");
    foot.appendChild(footLeft);
    foot.appendChild(footHint);

    body.appendChild(errBox);
    body.appendChild(skeleton);
    body.appendChild(rowsWrap);
    body.appendChild(auxStrip);
    body.appendChild(sessionBar);
    body.appendChild(lockRow);
    body.appendChild(lockDailyRow);
    body.appendChild(approveRow);
    body.appendChild(mentionRow);
    body.appendChild(autoReloadRow);
    body.appendChild(foot);

    box.appendChild(head);
    box.appendChild(body);
    root.appendChild(box);

    var prefs = loadPrefs();
    var right = typeof prefs.right === "number" ? prefs.right : 18;
    var anchorY = window.innerHeight - 96;
    state.vAnchor = "bottom";
    state.pendingPos = null;
    state.collapsed = !!prefs.collapsed;
    state.expanded = !state.collapsed;
    state.peeking = false;
    state.collapseCooldownUntil = 0;
    if (
      (prefs.vAnchor === "top" || prefs.vAnchor === "bottom") &&
      typeof prefs.anchorY === "number"
    ) {
      state.vAnchor = prefs.vAnchor;
      anchorY = state.vAnchor === "bottom" && typeof prefs.bottom === "number"
        ? window.innerHeight - prefs.bottom
        : prefs.anchorY;
    } else if (typeof prefs.bottom === "number") {
      anchorY = window.innerHeight - prefs.bottom;
      state.pendingPos = {
        right: window.innerWidth - right,
        edge: "bottom",
        y: anchorY,
        fullHeight: state.expanded,
      };
    } else if (typeof prefs.left === "number" && typeof prefs.top === "number") {
      right = window.innerWidth - (prefs.left + FULL_W);
      state.vAnchor = "top";
      anchorY = prefs.top;
      state.pendingPos = {
        right: prefs.left + FULL_W,
        edge: "top",
        y: prefs.top,
        fullHeight: true,
      };
    }
    if (!state.expanded) box.classList.add("min");

    state.wrap = host;
    state.panel = box;
    state.head = head;
    state.tierBadge = tierBadge;
    state.overageBadge = overageBadge;
    state.highBadge = highBadge;
    state.approveBadge = approveBadge;
    state.mentionBadge = mentionBadge;
    state.ctxBadge = ctxBadge;
    state.summary = summary;
    state.btnRefresh = btnRefresh;
    state.btnUiSync = btnUiSync;
    state.btnToggle = btnToggle;
    state.iconTogglePath = toggleIcon.path;
    state.body = body;
    state.errBox = errBox;
    state.skeleton = skeleton;
    state.rowsWrap = rowsWrap;
    state.auxStrip = auxStrip;
    state.sessionBar = sessionBar;
    state.sessionTopEl = sessionTopEl;
    state.ctxFillEl = ctxFillEl;
    state.ctxLabelEl = ctxLabelEl;
    state.audioWarnEl = audioWarnEl;
    state.stallBanner = stallBanner;
    state.lockSwitch = lockSwitch;
    state.lockDailySwitch = lockDailySwitch;
    state.autoReloadSwitch = autoReloadSwitch;
    state.approveRow = approveRow;
    state.approveSwitch = approveSwitch;
    state.approveCountEl = approveCountEl;
    state.approveHint = approveHint;
    state.mentionRow = mentionRow;
    state.mentionSwitch = mentionSwitch;
    state.mentionScopeBtn = mentionScopeBtn;
    state.mentionInputWrap = mentionInputWrap;
    state.mentionInput = mentionInput;
    state.mentionHint = mentionHint;
    state.footDot = footDot;
    state.footTime = footTime;
    state.footHint = footHint;

    syncLockUi();
    syncAutoApproveUi();
    syncMentionUi();
    renderSessionBar();

    // 首次挂载后会在同一帧测量并限制到视口内。
    paintSize(FULL_W, 120, {
      right: window.innerWidth - right,
      y: anchorY,
    });

    syncToggleButtonUi();

    lockSwitch.addEventListener("click", function (e) {
      e.stopPropagation();
      var next = !state.lockHigh;
      state.lockHigh = next;
      if (!next) {
        resetLinkHealthMatrix();
      }
      savePrefs({ lockHigh: next });
      syncLockUi();
      state.sizesDirty = true;
      applyCurrent(true);
      logHighLock(
        "toggle lockHigh -> " +
          next +
          (next
            ? " (resumed rewriting; syncing L5adhe)"
            : " (stopped rewriting; no L5adhe reset sent)")
      );
      if (next) {
        state.uiSyncLatchedSig = "";
        syncHighPreference();
        startUiSyncWatch();
        scheduleChatUiSync(150);
      } else {
        stopUiSyncWatch();
      }
    });

    lockDailySwitch.addEventListener("click", function (e) {
      e.stopPropagation();
      var next = !state.lockDailyMode;
      state.lockDailyMode = next;
      savePrefs({ lockDailyMode: next });
      syncLockUi();
      logHighLock("toggle lockDailyMode -> " + next);
    });

    autoReloadSwitch.addEventListener("click", function (e) {
      e.stopPropagation();
      var next = !state.autoReloadOnStall;
      state.autoReloadOnStall = next;
      savePrefs({ autoReloadOnStall: next });
      syncLockUi();
    });

    stallBanner.addEventListener("click", function (e) {
      e.stopPropagation();
      if (state.stallBannerClickable && typeof location !== "undefined" && typeof location.reload === "function") {
        location.reload();
      }
    });

    approveSwitch.addEventListener("click", function (e) {
      e.stopPropagation();
      var next = !state.autoApprove;
      state.autoApprove = next;
      savePrefs({ autoApprove: next });
      syncAutoApproveUi();
      state.sizesDirty = true;
      applyCurrent(true);
      logConsentAutoApprove(
        "toggle autoApprove -> " +
          next +
          (next ? " (started observer + initial scan)" : " (stopped observer + timers)")
      );
      if (next) {
        startConsentAutoApprove();
      } else {
        stopConsentAutoApprove();
      }
    });

    mentionSwitch.addEventListener("click", function (e) {
      e.stopPropagation();
      var next = !state.autoInjectMention;
      state.autoInjectMention = next;
      savePrefs({ autoInjectMention: next });
      syncMentionUi();
      state.sizesDirty = true;
      applyCurrent(true);
    });

    mentionScopeBtn.addEventListener("click", function (e) {
      e.stopPropagation();
      var next =
        state.mentionScope === MENTION_SCOPE_EVERY
          ? MENTION_SCOPE_SESSION
          : MENTION_SCOPE_EVERY;
      state.mentionScope = next;
      savePrefs({ mentionScope: next });
      syncMentionUi();
      state.sizesDirty = true;
      applyCurrent(true);
    });

    function commitMentionNameInput(rawVal, writeBackInput) {
      var normalized = normalizeMentionName(rawVal);
      state.mentionName = normalized;
      savePrefs({ mentionName: normalized });
      if (writeBackInput && state.mentionInput) {
        state.mentionInput.value = normalized;
      }
      syncMentionUi();
    }

    mentionInput.addEventListener("mousedown", function (e) {
      e.stopPropagation();
    });
    mentionInput.addEventListener("click", function (e) {
      e.stopPropagation();
    });
    mentionInput.addEventListener("keydown", function (e) {
      e.stopPropagation();
      if (e.key === "Enter") {
        e.preventDefault();
        commitMentionNameInput(mentionInput.value, true);
        mentionInput.blur();
      }
    });
    mentionInput.addEventListener("keyup", function (e) {
      e.stopPropagation();
    });
    mentionInput.addEventListener("input", function (e) {
      e.stopPropagation();
      var normalized = normalizeMentionName(mentionInput.value);
      state.mentionName = normalized;
      savePrefs({ mentionName: normalized });
      syncMentionUi(true);
    });
    mentionInput.addEventListener("blur", function () {
      commitMentionNameInput(mentionInput.value, true);
    });

    mentionResetBtn.addEventListener("click", function (e) {
      e.stopPropagation();
      commitMentionNameInput(DEFAULT_NEXUS_MENTION, true);
      flashFootHint("已恢复默认 " + DEFAULT_NEXUS_MENTION);
    });

    btnDrawer.addEventListener("click", function (e) {
      e.stopPropagation();
      toggleDiagnosticDrawer();
    });
    btnUiSync.addEventListener("click", function (e) {
      e.stopPropagation();
      runChatUiSync();
    });
    btnRefresh.addEventListener("click", function (e) {
      e.stopPropagation();
      render(true);
    });
    btnToggle.addEventListener("click", function (e) {
      e.stopPropagation();
      toggleCollapsed();
    });
    head.addEventListener("dblclick", function (e) {
      if (e.target && e.target.closest && e.target.closest("button")) return;
      toggleCollapsed();
    });

    makeDraggable(box, head);
    bindHoverPeek(box);
    return host;
  }

  function clampIntoViewport() {
    var box = state.panel;
    if (!box) return;
    var r = box.getBoundingClientRect();
    if (!r.width && !r.height) return;
    var cur = {
      right: r.right,
      y: state.vAnchor === "top" ? r.top : r.bottom,
    };
    var pos = clampPos(cur, r.width, r.height);
    if (
      Math.round(pos.right) === Math.round(cur.right) &&
      Math.round(pos.y) === Math.round(cur.y)
    ) {
      return;
    }
    box.classList.add("no-anim");
    paintSize(r.width, r.height, pos);
    void box.offsetHeight;
    box.classList.remove("no-anim");
  }

  function makeDraggable(box, handle) {
    var start = null;
    handle.addEventListener("pointerdown", function (e) {
      if (e.button !== 0 || start) return;
      if (e.target && e.target.closest && e.target.closest("button")) return;
      var r = box.getBoundingClientRect();
      start = {
        pointerId: e.pointerId,
        x: e.clientX,
        y: e.clientY,
        left: r.left,
        top: r.top,
        moved: false,
      };
      state.dragging = true;
      if (state.peekLeaveTimer) {
        clearTimeout(state.peekLeaveTimer);
        state.peekLeaveTimer = null;
      }
      // 拖动开始时冻结当前视觉尺寸，避免尚未完成的展开动画改变落点。
      box.classList.add("dragging");
      paintSize(r.width, r.height, {
        right: r.right,
        y: state.vAnchor === "top" ? r.top : r.bottom,
      });
      void box.offsetHeight;
      try {
        handle.setPointerCapture(e.pointerId);
      } catch (err) {
        /* 指针已失效时仍允许正常结束本次交互。 */
      }
      e.preventDefault();
    });
    handle.addEventListener("pointermove", function (e) {
      if (!start || e.pointerId !== start.pointerId) return;
      var dx = e.clientX - start.x;
      var dy = e.clientY - start.y;
      if (!start.moved && Math.abs(dx) + Math.abs(dy) < 3) return;
      start.moved = true;
      var w = box.offsetWidth;
      var h = box.offsetHeight;
      var left = Math.max(6, Math.min(start.left + dx, window.innerWidth - w - 6));
      var top = Math.max(6, Math.min(start.top + dy, window.innerHeight - h - 6));
      box.style.left = Math.round(left) + "px";
      box.style.top = Math.round(top) + "px";
      box.style.right = "auto";
      box.style.bottom = "auto";
    });
    var finish = function (e) {
      if (!start || e.pointerId !== start.pointerId) return;
      var wasMoved = start.moved;
      var r = box.getBoundingClientRect();
      start = null;
      state.dragging = false;
      box.classList.remove("dragging");
      if (wasMoved) {
        state.pendingPos = null;
        state.vAnchor = pickVAnchor(r.top, r.bottom);
        savePosition({
          right: r.right,
          y: state.vAnchor === "top" ? r.top : r.bottom,
        });
      }
      applyCurrent(true);
      if (!box.matches(":hover")) schedulePeekCollapse();
    };
    handle.addEventListener("pointerup", finish);
    handle.addEventListener("pointercancel", finish);
    handle.addEventListener("lostpointercapture", finish);
  }

  function createRowElements(type) {
    var root = el("div", "row ok");
    var top = el("div", "top");
    var name = el("span", "name");

    var pctWrap = el("span", "pct");
    var pctInt = el("span", "pct-int");
    var pctDec = el("span", "pct-dec");
    var pctUnit = el("span", "pct-unit", "%");
    pctWrap.appendChild(pctInt);
    pctWrap.appendChild(pctDec);
    pctWrap.appendChild(pctUnit);

    top.appendChild(name);
    top.appendChild(pctWrap);

    var bar = el("div", "bar");
    var fill = el("div", "fill");
    var timeTick = el("div", "time-tick");
    bar.appendChild(fill);
    bar.appendChild(timeTick);

    var creditsRow = el("div", "credits-row");
    var creditsVal = el("span", "credits-val");
    var turnBurn = el("span", "turn-burn");
    creditsRow.appendChild(creditsVal);
    creditsRow.appendChild(turnBurn);

    var meta = el("div", "meta");
    var resetClock = el("span", null);
    var resetCd = el("span", "cd-pill");
    meta.appendChild(resetClock);
    meta.appendChild(resetCd);

    var equivWin = el("div", "equiv-win");

    root.appendChild(top);
    root.appendChild(bar);
    root.appendChild(creditsRow);
    root.appendChild(meta);
    root.appendChild(equivWin);

    var refs = {
      type: type,
      root: root,
      name: name,
      pctWrap: pctWrap,
      pctInt: pctInt,
      pctDec: pctDec,
      pctUnit: pctUnit,
      fill: fill,
      timeTick: timeTick,
      creditsRow: creditsRow,
      creditsVal: creditsVal,
      turnBurn: turnBurn,
      resetClock: resetClock,
      resetCd: resetCd,
      equivWin: equivWin,
      resetAtMs: null,
    };
    state.rowMap[type] = refs;
    state.rowsWrap.appendChild(root);
    return refs;
  }

  function updateRowTimeTick(refs, nowMs) {
    if (!refs || !refs.timeTick) return;
    var durMs = WINDOW_DURATION_MS[refs.type] || 0;
    if (durMs > 0 && isFiniteNum(refs.resetAtMs)) {
      var ratio = clamp01(1 - (refs.resetAtMs - nowMs) / durMs);
      refs.timeTick.style.display = "block";
      refs.timeTick.style.left = (ratio * 100).toFixed(2) + "%";
      refs.timeTick.title = "窗口时间进度：" + Math.round(ratio * 100) + "%";
    } else {
      refs.timeTick.style.display = "none";
      refs.timeTick.title = "";
    }
  }

  function updateRowResetText(refs, nowMs) {
    if (refs.resetAtMs == null) {
      refs.resetClock.textContent = "重置时间未知";
      refs.resetCd.textContent = "—";
      return false;
    }
    var diff = refs.resetAtMs - nowMs;
    var d = new Date(refs.resetAtMs);
    refs.resetClock.textContent = formatResetTime(d) + " 重置";
    refs.resetCd.textContent = formatCountdown(diff);
    return diff <= 0;
  }

  function updateAuxResetText(auxRefs, nowMs) {
    if (!auxRefs || !auxRefs.cdEl) return false;
    if (auxRefs.resetAtMs == null) {
      auxRefs.cdEl.textContent = "—";
      return false;
    }
    var diff = auxRefs.resetAtMs - nowMs;
    auxRefs.cdEl.textContent = formatCountdown(diff);
    return diff <= 0;
  }

  function createAuxItemElements(type) {
    var root = el("div", "aux-item idle");
    var labelEl = el("span", "aux-label");
    var right = el("span", "aux-right");
    var countEl = el("span", "aux-count");
    var cdEl = el("span", "aux-cd");
    right.appendChild(countEl);
    right.appendChild(cdEl);
    root.appendChild(labelEl);
    root.appendChild(right);

    var refs = {
      type: type,
      root: root,
      labelEl: labelEl,
      countEl: countEl,
      cdEl: cdEl,
      resetAtMs: null,
    };
    state.auxMap[type] = refs;
    if (state.auxStrip) state.auxStrip.appendChild(root);
    return refs;
  }

  function updateSummaryPill(entries) {
    if (!state.summary) return;
    state.summary.textContent = "";
    entries.forEach(function (entry) {
      if (!entry.isGxu) return;
      var known = isFiniteNum(entry.used);
      var item = el("span", "pill-item " + usageLevel(entry.used));
      item.title = entry.label + "：" + (known ? formatExactPercent(entry.used) : "未知");
      item.appendChild(el("span", "pill-dot"));
      item.appendChild(el("span", null, known ? formatPercent(entry.used) : "未知"));
      state.summary.appendChild(item);
    });
  }

  function renderBody(usage) {
    if (state.skeleton) state.skeleton.style.display = "none";
    state.errBox.textContent = "";
    state.footDot.className = "status-dot";
    var nowMs = Date.now();
    var diag = computeUsageDiagnostics(state.diagState, usage, nowMs);
    state.diagState = diag;

    if (state.tierBadge) {
      state.tierBadge.textContent = usage.subscriptionTier || "";
      state.tierBadge.title = usage.subscriptionTier
        ? "当前订阅档位：" + usage.subscriptionTier
        : "";
    }
    if (state.overageBadge) {
      state.overageBadge.textContent = usage.useOverageAiCredits ? "+超额" : "";
      state.overageBadge.title = usage.useOverageAiCredits
        ? "已启用超额 AI 点数"
        : "";
    }

    var usageParts = [];
    var seenGxuTypes = {};
    var seenAuxTypes = {};

    usage.entries.forEach(function (entry) {
      var poolDiag = diag.pools[entry.type] || null;
      var usedKnown = isFiniteNum(entry.used);
      var prev = state.prevUsedMap[entry.type];
      var exactDiffStr = "";
      if (usedKnown && typeof prev === "number") {
        var diffPct = (entry.used - prev) * 100;
        if (Math.abs(diffPct) >= 0.005) {
          exactDiffStr =
            " (" + (diffPct > 0 ? "+" : "") + diffPct.toFixed(2) + "%)";
        }
      }
      if (usedKnown) {
        state.prevUsedMap[entry.type] = entry.used;
      }
      usageParts.push(
        entry.label + "=" + (usedKnown ? formatExactPercent(entry.used) : "未知") + exactDiffStr
      );

      if (entry.isGxu) {
        seenGxuTypes[entry.type] = true;
        var refs = state.rowMap[entry.type] || createRowElements(entry.type);
        var level = usageLevel(entry.used);
        refs.root.className = "row " + level;
        refs.name.textContent = entry.label;

        if (usedKnown) {
          // 拆分整数部分与小数点后一位，兼顾易读性与精度感
          var pctVal = clamp01(entry.used) * 100;
          var fixed1 = pctVal.toFixed(1);
          var parts = fixed1.split(".");
          refs.pctInt.textContent = parts[0];
          refs.pctDec.textContent = parts[1] === "0" ? "" : "." + parts[1];
          if (refs.pctUnit) refs.pctUnit.textContent = "%";
          refs.pctWrap.title = "精确用量：" + formatExactPercent(entry.used);
          refs.fill.style.width = pctVal.toFixed(2) + "%";
        } else {
          refs.pctInt.textContent = "未知";
          refs.pctDec.textContent = "";
          if (refs.pctUnit) refs.pctUnit.textContent = "";
          refs.pctWrap.title = "精确用量：未知";
          refs.fill.style.width = "0%";
        }
        refs.resetAtMs = entry.resetAtMs;
        updateRowTimeTick(refs, nowMs);

        var hasCredits =
          isFiniteNum(entry.remainingCredits) && isFiniteNum(entry.totalCredits);
        refs.creditsVal.textContent = hasCredits
          ? formatCredits(entry.remainingCredits) +
            " / " +
            formatCredits(entry.totalCredits) +
            " GXU"
          : "";
        var burn =
          poolDiag && isFiniteNum(poolDiag.lastTurnBurn) && poolDiag.lastTurnBurn > 0
            ? poolDiag.lastTurnBurn
            : null;
        refs.turnBurn.textContent = burn !== null ? "本轮 -" + formatCredits(burn) : "";
        refs.turnBurn.title =
          burn !== null ? "单轮耗点：" + formatCredits(burn) + " GXU 算力点数" : "";
        refs.creditsRow.style.display =
          refs.creditsVal.textContent || refs.turnBurn.textContent ? "" : "none";

        updateRowResetText(refs, nowMs);

        if (
          entry.type === 2 &&
          isFiniteNum(diag.equivalentFiveHourWindows)
        ) {
          refs.equivWin.textContent =
            "约合 " + diag.equivalentFiveHourWindows.toFixed(1) + " 个 5h 窗口";
        } else if (
          entry.type === 1 &&
          poolDiag &&
          poolDiag.burnRateForecast
        ) {
          var bf = poolDiag.burnRateForecast;
          refs.equivWin.textContent =
            "约剩 " +
            bf.estimatedTurnsTo90 +
            " 轮达 90%" +
            (bf.willHit90BeforeReset ? " · 预计早于重置" : "");
        } else {
          refs.equivWin.textContent = "";
        }
      } else {
        seenAuxTypes[entry.type] = true;
        var auxRefs = state.auxMap[entry.type] || createAuxItemElements(entry.type);
        var active = !!(poolDiag && poolDiag.hasDeduction);
        auxRefs.root.className = "aux-item " + (active ? "active" : "idle");
        auxRefs.labelEl.textContent = entry.label;
        var auxHasCredits =
          isFiniteNum(entry.remainingCredits) && isFiniteNum(entry.totalCredits);
        auxRefs.countEl.textContent = auxHasCredits
          ? formatCredits(entry.remainingCredits) +
            "/" +
            formatCredits(entry.totalCredits)
          : usedKnown
          ? formatPercent(entry.used)
          : "未知";
        auxRefs.resetAtMs = entry.resetAtMs;
        updateAuxResetText(auxRefs, nowMs);
        auxRefs.root.title =
          entry.label +
          "：" +
          (auxHasCredits
            ? "剩余 " +
              formatCredits(entry.remainingCredits) +
              "/" +
              formatCredits(entry.totalCredits)
            : usedKnown
            ? formatExactPercent(entry.used)
            : "未知") +
          (entry.resetAtMs != null
            ? " · " + formatResetTime(new Date(entry.resetAtMs)) + " 重置"
            : "");
      }
    });

    Object.keys(state.rowMap).forEach(function (type) {
      if (!seenGxuTypes[type]) {
        if (state.rowMap[type] && state.rowMap[type].root) {
          state.rowMap[type].root.remove();
        }
        delete state.rowMap[type];
      }
    });
    Object.keys(state.auxMap).forEach(function (type) {
      if (!seenAuxTypes[type]) {
        if (state.auxMap[type] && state.auxMap[type].root) {
          state.auxMap[type].root.remove();
        }
        delete state.auxMap[type];
      }
    });

    if (usageParts.length) {
      logHighLock("usage | " + usageParts.join(" | "));
    }

    updateSummaryPill(usage.entries);
    state.footTime.textContent = "更新于 " + formatResetTime(new Date(nowMs));
    state.footHint.textContent = "自动同步";
    state.sizesDirty = true; // 行数与胶囊文案都可能变了
    applyCurrent(true);
  }

  function renderError(msg) {
    if (state.skeleton) state.skeleton.style.display = "none";
    state.errBox.textContent = msg;
    state.footDot.className = "status-dot err-dot";
    state.footTime.textContent = "更新于 " + formatResetTime(new Date());
    state.footHint.textContent = "点刷新重试";
    state.sizesDirty = true;
    applyCurrent(true);
  }

  function setBusy(busy) {
    state.busy = busy;
    if (state.btnRefresh) {
      state.btnRefresh.classList.toggle("spinning", !!busy);
    }
  }

  function render(force) {
    if (!state.wrap) return;
    if (!force && state.usageInFlightPromise) {
      return state.usageInFlightPromise;
    }
    if (
      !force &&
      state.lastFetchAt &&
      Date.now() - state.lastFetchAt < 3000
    ) {
      return;
    }
    setBusy(true);
    if (!state.lastOk && state.skeleton) {
      state.skeleton.style.display = "block";
      state.sizesDirty = true;
      applyCurrent(false);
    }
    return fetchUsage(!!force).then(function (res) {
      if (!res || res.aborted) {
        if (!state.usageInFlightPromise) setBusy(false);
        return;
      }
      if (isFiniteNum(res.seq) && res.seq <= state.usageLatestAppliedSeq) {
        return;
      }
      if (!isFiniteNum(res.seq) || res.seq === state.usageReqSeq) {
        setBusy(false);
      }
      if (isFiniteNum(res.seq)) {
        state.usageLatestAppliedSeq = res.seq;
      }
      state.lastFetchAt = Date.now();
      if (res.usage) {
        state.lastOk = res.usage;
        renderBody(res.usage);
      } else {
        renderError(res.error || "未知错误");
      }
    });
  }

  function tickCountdowns() {
    try {
      syncSessionFromLocation();
    } catch (e) {
      /* ignore */
    }
    if (document.visibilityState !== "visible" || !state.lastOk) return;
    var nowMs = Date.now();
    var anyExpired = false;
    Object.keys(state.rowMap).forEach(function (type) {
      var refs = state.rowMap[type];
      if (refs && refs.resetAtMs != null) {
        var wasFuture = refs.resetAtMs > state.lastFetchAt;
        var expiredNow = updateRowResetText(refs, nowMs);
        updateRowTimeTick(refs, nowMs);
        if (wasFuture && expiredNow) anyExpired = true;
      }
    });
    Object.keys(state.auxMap).forEach(function (type) {
      var auxRefs = state.auxMap[type];
      if (auxRefs && auxRefs.resetAtMs != null) {
        var auxWasFuture = auxRefs.resetAtMs > state.lastFetchAt;
        var auxExpiredNow = updateAuxResetText(auxRefs, nowMs);
        if (auxWasFuture && auxExpiredNow) anyExpired = true;
      }
    });
    if (anyExpired) {
      scheduleRefresh(1500);
    }
  }

  function renderSessionBar() {
    if (!state.sessionBar) return;
    var stats = getActiveSessionStats();
    var turns = stats && isFiniteNum(stats.turns) ? stats.turns : 0;
    var lastText = formatSessionDuration(stats ? stats.lastDurationMs : null);
    var totalText = formatSessionDuration(stats ? stats.totalDurationMs : 0);
    var eff = computeSessionEffectiveTokens(stats);
    var ctx = evaluateContextStatus({
      totalTokens: eff.totalTokens,
      turns: turns,
      imageCount: eff.imageCount,
      unknownAttachCount: eff.unknownAttachCount,
      hasAudioAttachment: eff.hasAudioAttachment,
    });

    var topLine =
      "本会话 " + turns + " 轮 · 上轮 " + lastText + " · 累计 " + totalText;
    if (state.sessionTopEl) {
      state.sessionTopEl.textContent = topLine;
    } else {
      state.sessionBar.textContent = topLine;
    }
    if (state.ctxLabelEl) {
      var labelParts = [
        "上下文 ≈" + ctx.formattedTokens + " / " + ctx.formattedCeiling + " (估)",
      ];
      if (ctx.imageWarn) {
        labelParts.push(ctx.imageCount + "图");
      }
      if (ctx.unknownAttachCount > 0) {
        labelParts.push("+" + ctx.unknownAttachCount + " unknown");
      }
      state.ctxLabelEl.textContent = labelParts.join(" · ");
    }
    if (state.audioWarnEl) {
      if (ctx.hasAudioAttachment) {
        state.audioWarnEl.style.display = "block";
        state.audioWarnEl.textContent = "检测到音频附件，服务端可能触发静默降级";
      } else {
        state.audioWarnEl.style.display = "none";
        state.audioWarnEl.textContent = "";
      }
    }
    if (state.ctxFillEl) {
      state.ctxFillEl.style.width = (ctx.ratio * 100).toFixed(1) + "%";
    }

    state.sessionBar.classList.toggle("warn", ctx.level === "warn");
    state.sessionBar.classList.toggle("danger", ctx.level === "danger");

    var breakdown =
      "可见文本 ≈" +
      formatTokenCount(eff.visibleTextTokens) +
      " · 思考摘要 ≈" +
      formatTokenCount(eff.thoughtTokens) +
      " · 附件 ≈" +
      formatTokenCount(eff.mediaTokens);
    if (eff.unknownHistoryAttachCount > 0) {
      breakdown +=
        "（另有 " + eff.unknownHistoryAttachCount + " 个历史附件未含体积（含音频/未知类型））";
    }
    var warnTokLabel = formatTokenCount(CONTEXT_WARN_TOKENS);
    var dangerTokLabel = formatTokenCount(CONTEXT_DANGER_TOKENS);
    var ceilTokLabel = formatTokenCount(CONTEXT_SOFT_CEILING);
    var statusTip =
      ctx.level === "danger"
        ? "已达红灯切窗线（≥" +
          dangerTokLabel +
          " 或 ≥" +
          SESSION_TURN_DANGER_AT +
          " 轮），强烈建议新开窗口或 @handoff。"
        : ctx.level === "warn"
        ? "已达黄灯提醒线（≥" +
          warnTokLabel +
          " 或 ≥" +
          SESSION_TURN_WARN_AT +
          " 轮），建议留意质量并准备新开窗口。"
        : "距离 " +
          ceilTokLabel +
          " 实测压缩线尚有余量（黄灯 " +
          warnTokLabel +
          "/" +
          SESSION_TURN_WARN_AT +
          " 轮，红灯 " +
          dangerTokLabel +
          "/" +
          SESSION_TURN_DANGER_AT +
          " 轮）。";
    state.sessionBar.title =
      statusTip +
      "\n" +
      breakdown +
      "\n注：前端估算值，不含隐藏思考链与 MCP 原始返回。";

    if (state.ctxBadge) {
      var prevWarn = state.ctxBadge.classList.contains("warn");
      var prevDanger = state.ctxBadge.classList.contains("danger");
      var prevText = state.ctxBadge.textContent;
      var nextWarn = ctx.level === "warn";
      var nextDanger = ctx.level === "danger";
      var nextText =
        nextWarn || nextDanger
          ? eff.totalTokens > 0
            ? "≈" + ctx.formattedTokens
            : turns + "轮"
          : "";
      state.ctxBadge.classList.toggle("warn", nextWarn);
      state.ctxBadge.classList.toggle("danger", nextDanger);
      state.ctxBadge.textContent = nextText;
      state.ctxBadge.title = state.sessionBar.title;
      if (
        prevWarn !== nextWarn ||
        prevDanger !== nextDanger ||
        prevText !== nextText
      ) {
        state.sizesDirty = true;
        if (state.wrap) applyCurrent(true);
      }
    }
  }

  // -------------------------------------------------------------------------
  // Chat 界面 UI 选高：支持点击按钮手动触发及 Chat 模式下的自动同步
  // （对齐 Angular 内存状态与原生角标，零 GM_* / Trusted Types 安全）
  // -------------------------------------------------------------------------

  var UI_SYNC_STYLE_ID = "gub-ui-sync-style";
  var UI_SYNC_CSS =
    'html[data-gub-ui-sync] [data-test-id="gem-mode-menu"],' +
    'html[data-gub-ui-sync] [data-test-id="gem-mode-menu"] [role="menu"],' +
    'html[data-gub-ui-sync] gem-popover:has([data-test-id="gem-mode-menu"]),' +
    'html[data-gub-ui-sync] [popover]:has([data-test-id="gem-mode-menu"]){' +
    "opacity:0!important;pointer-events:none!important;transition:none!important;animation:none!important}";

  function ensureUiSyncStyle() {
    if (!document.head || typeof document.getElementById !== "function") return;
    if (document.getElementById(UI_SYNC_STYLE_ID)) return;
    var s = document.createElement("style");
    s.id = UI_SYNC_STYLE_ID;
    s.textContent = UI_SYNC_CSS;
    document.head.appendChild(s);
  }

  function uiShown(elNode) {
    if (!elNode || !elNode.isConnected) return false;
    if (typeof elNode.getClientRects === "function" && !elNode.getClientRects().length) {
      return false;
    }
    try {
      if (getComputedStyle(elNode).visibility === "hidden") return false;
    } catch (e) {
      /* ignore */
    }
    return elNode.getAttribute("data-visible") !== "false";
  }

  function uiEnabled(elNode) {
    return (
      !!elNode &&
      !elNode.disabled &&
      elNode.getAttribute("aria-disabled") !== "true"
    );
  }

  function uiText(elNode) {
    return ((elNode && elNode.textContent) || "").replace(/\s+/g, " ").trim();
  }

  function uiQueryAll(selector, root) {
    var base = root || document;
    if (!base || typeof base.querySelectorAll !== "function") return [];
    return Array.prototype.slice.call(base.querySelectorAll(selector));
  }

  function findModePicker() {
    var list = uiQueryAll(
      'button[data-test-id="bard-mode-menu-button"],button[aria-label*="模式选择器"],button[aria-label*="mode picker" i],button[aria-label*="model picker" i]'
    );
    for (var i = 0; i < list.length; i++) {
      if (uiShown(list[i])) return list[i];
    }
    return null;
  }

  function findRootMenu() {
    var list = uiQueryAll('[data-test-id="gem-mode-menu"]');
    for (var i = 0; i < list.length; i++) {
      if (uiShown(list[i])) return list[i];
    }
    return null;
  }

  function findThinkTrigger() {
    var menu = findRootMenu();
    if (!menu) return null;
    if (typeof menu.querySelector === "function") {
      var direct = menu.querySelector(
        '[value="thinking_level"], [data-test-id*="thinking_level"], [data-test-id*="thinking-level"]'
      );
      if (direct) return direct;
    }
    var items = uiQueryAll('[aria-controls], [aria-haspopup], [role="menuitem"]', menu);
    for (var i = 0; i < items.length; i++) {
      var e = items[i];
      if (!uiShown(e)) continue;
      var meta =
        uiText(e) +
        " " +
        (e.getAttribute("aria-label") || "") +
        " " +
        (e.getAttribute("value") || "") +
        " " +
        (e.getAttribute("data-test-id") || "");
      if (/(思考等级|思考深度|推理等级|thinking[_\s-]*(level|effort|budget)|reasoning[_\s-]*effort)/i.test(meta)) {
        return e;
      }
    }
    return null;
  }

  function findThinkingOptions(trigger) {
    if (!trigger) return [];
    var ctrlId = trigger.getAttribute("aria-controls") || "";
    var linked =
      ctrlId && typeof document.getElementById === "function"
        ? document.getElementById(ctrlId)
        : null;
    var scope = linked && uiShown(linked) ? linked : trigger;
    var radios = uiQueryAll('[role="menuitemradio"]', scope).filter(function (e) {
      return uiShown(e) && e !== trigger;
    });
    if (radios.length) return radios;
    return uiQueryAll('[role="option"]', scope).filter(function (e) {
      return uiShown(e) && e !== trigger;
    });
  }

  var UI_SYNC_MODE = {
    CHAT: "chat",
    CHAT_BADGE: "chat-badge",
    TASK: "task",
    UNKNOWN: "unknown",
  };

  function pickerMatchesLevel(picker, badgeRe, ariaRe) {
    if (!picker) return false;
    var badges = uiQueryAll(".picker-secondary-text", picker);
    for (var i = 0; i < badges.length; i++) {
      if (badgeRe.test(uiText(badges[i]))) return true;
    }
    var aria = picker.getAttribute("aria-label") || "";
    return ariaRe.test(aria);
  }

  function isPickerAlreadyHigh(picker) {
    return pickerMatchesLevel(
      picker,
      /^(高|high|extended)$/i,
      /(?:^|[\s(（:：\-–—])(高|high|extended)(?=[”"」)）.,;!?\]\s]|$)/i
    );
  }

  function hasNonHighThinkingBadge(picker) {
    return pickerMatchesLevel(
      picker,
      /^(极低|低|中|标准|minimal|low|medium|standard)$/i,
      /(?:^|[\s(（:：\-–—])(极低|低|中|标准|minimal|low|medium|standard)(?=[”"」)）.,;!?\]\s]|$)/i
    );
  }

  function hasOpenUiDialog() {
    var dialogs = uiQueryAll('[role="dialog"]');
    for (var d = 0; d < dialogs.length; d++) {
      if (uiShown(dialogs[d])) return true;
    }
    return false;
  }

  // 免点击前置判定当前是否处于可调思考等级的 Chat 模式：
  // 1) 优先读取输入框底部「对话 / 任务」分段按钮的 aria-pressed（剔除 <mat-icon> 字形文本，兼容中英文文本与 aria-label）
  // 2) 无分段按钮（历史会话页）时仅在 picker 已显式带非 High 思考角标时放行，其余一律 fail-closed
  function detectChatUiSyncMode(picker) {
    var segs = uiQueryAll("button.gem-segmented-button-action");
    var seenModeToggle = false;
    var chatPressed = false;
    var taskPressed = false;
    var taskRe = /^(?:switch to\s+)?(任务|tasks?)$/i;
    var chatRe = /^(?:switch to\s+)?(对话|聊天|chat)$/i;
    for (var i = 0; i < segs.length; i++) {
      var btn = segs[i];
      if (!uiShown(btn)) continue;
      var textLabel = collectCleanConsentText(btn, 0) || uiText(btn);
      var ariaLabel = (btn.getAttribute("aria-label") || "").replace(/\s+/g, " ").trim();
      var pressed = btn.getAttribute("aria-pressed") === "true";
      if (taskRe.test(textLabel) || taskRe.test(ariaLabel)) {
        seenModeToggle = true;
        if (pressed) taskPressed = true;
      } else if (chatRe.test(textLabel) || chatRe.test(ariaLabel)) {
        seenModeToggle = true;
        if (pressed) chatPressed = true;
      }
    }
    if (taskPressed) return UI_SYNC_MODE.TASK;
    if (chatPressed) return UI_SYNC_MODE.CHAT;
    if (seenModeToggle) return UI_SYNC_MODE.UNKNOWN;
    if (hasNonHighThinkingBadge(picker)) return UI_SYNC_MODE.CHAT_BADGE;
    return UI_SYNC_MODE.UNKNOWN;
  }

  function isHighOption(elNode) {
    var primary =
      typeof elNode.querySelector === "function"
        ? elNode.querySelector(".label")
        : null;
    var name = primary
      ? uiText(primary)
      : uiText(elNode).replace(/^(已选中|Selected|check)\s*/i, "").trim();
    if (/^(极高|最高|max|xhigh)$/i.test(name)) return false;
    if (/^(高|high|extended)$/i.test(name)) return true;
    var attr = (
      (elNode.getAttribute("value") || "") +
      " " +
      (elNode.getAttribute("data-test-id") || "")
    ).toLowerCase();
    return /\b(high|extended)\b/.test(attr) && !/\b(xhigh|max)\b/.test(attr);
  }

  function uiSleep(ms) {
    return new Promise(function (resolve) {
      setTimeout(resolve, ms);
    });
  }

  function uiWaitUntil(checkFn, timeoutMs) {
    var deadline = Date.now() + (timeoutMs || 2000);
    return new Promise(function (resolve) {
      function step() {
        var v = null;
        try {
          v = checkFn();
        } catch (e) {
          v = null;
        }
        if (v) return resolve(v);
        if (Date.now() >= deadline) return resolve(null);
        setTimeout(step, 30);
      }
      step();
    });
  }

  function setUiSyncBusy(busy) {
    state.uiSyncBusy = !!busy;
    if (state.btnUiSync) {
      state.btnUiSync.classList.toggle("spinning", !!busy);
    }
  }

  function flashFootHint(text) {
    if (!state.footHint) return;
    state.footHint.textContent = text;
    if (state.footHintTimer) clearTimeout(state.footHintTimer);
    state.footHintTimer = setTimeout(function () {
      state.footHintTimer = null;
      if (state.footHint) state.footHint.textContent = "自动同步";
    }, 2500);
  }

  // 手动按钮或经前置 Chat 模式判定通过后的自动同步共用核心逻辑
  function runChatUiSync(opts) {
    var isAuto = !!(opts && opts.auto);
    function manualHint(msg, logMsg) {
      if (isAuto) return;
      if (logMsg) logHighLock(logMsg);
      if (msg) flashFootHint(msg);
    }
    if (state.uiSyncBusy) return;
    if (!state.lockHigh) {
      manualHint("锁定已关闭");
      return;
    }
    if (typeof document.querySelectorAll !== "function") return;
    var picker = findModePicker();
    if (!picker) {
      manualHint("未找到模型选择器", "manual UI sync skipped (mode picker not found)");
      return;
    }
    if (isPickerAlreadyHigh(picker)) {
      manualHint("界面已是 High", "manual UI sync skipped (already High)");
      return;
    }
    if (findRootMenu()) {
      manualHint("请先关闭已打开的菜单");
      return;
    }
    if (hasOpenUiDialog()) {
      manualHint("请先关闭当前对话框");
      return;
    }

    var clickedHigh = false;
    var confirmed = false;
    setUiSyncBusy(true);
    ensureUiSyncStyle();
    var prevFocus = document.activeElement;
    if (document.documentElement) {
      document.documentElement.setAttribute("data-gub-ui-sync", "");
    }

    Promise.resolve()
      .then(function () {
        if (!state.lockHigh) return null;
        picker.click();
        return uiWaitUntil(findRootMenu, 1800);
      })
      .then(function (menu) {
        if (!menu || !state.lockHigh) return null;
        return uiWaitUntil(findThinkTrigger, 1200);
      })
      .then(function (trigger) {
        if (!trigger || !state.lockHigh) return null;
        var optsList = findThinkingOptions(trigger);
        if (optsList.length) return optsList;
        trigger.click();
        return uiWaitUntil(function () {
          var list = findThinkingOptions(trigger);
          return list.length ? list : null;
        }, 1200);
      })
      .then(function (optsList) {
        if (!optsList || !optsList.length || !state.lockHigh) return;
        var target = null;
        for (var i = 0; i < optsList.length; i++) {
          if (isHighOption(optsList[i])) {
            target = optsList[i];
            break;
          }
        }
        if (!target || !uiEnabled(target)) return;
        var checked =
          target.getAttribute("aria-checked") === "true" ||
          target.getAttribute("aria-selected") === "true";
        if (!checked && state.lockHigh) {
          clickedHigh = true;
          target.click();
          logHighLock(isAuto ? "UI auto-selected High (Chat picker synced)" : "UI synced to High (manual)");
          return uiWaitUntil(function () {
            return !findRootMenu() || isPickerAlreadyHigh(picker) ? true : null;
          }, 1200).then(function (ok) {
            confirmed = !!ok;
          });
        }
      })
      .catch(function () {
        /* 静默降级，网络层仍兜底 */
      })
      .then(function () {
        try {
          var menu = findRootMenu();
          if (menu && typeof KeyboardEvent !== "undefined") {
            menu.dispatchEvent(
              new KeyboardEvent("keydown", {
                key: "Escape",
                code: "Escape",
                keyCode: 27,
                which: 27,
                bubbles: true,
                composed: true,
              })
            );
          }
        } catch (e) {
          /* ignore */
        }
        return uiSleep(40).then(function () {
          try {
            if (findRootMenu() && picker.isConnected) picker.click();
          } catch (e) {
            /* ignore */
          }
        });
      })
      .then(function () {
        try {
          var curActive = document.activeElement;
          if (curActive === picker && typeof picker.blur === "function") {
            try {
              picker.blur();
            } catch (e) {
              /* ignore */
            }
          }
          var safeToRestoreFocus =
            !curActive ||
            curActive === picker ||
            curActive === document.body ||
            curActive === document.documentElement;
          if (
            safeToRestoreFocus &&
            prevFocus &&
            prevFocus.isConnected &&
            prevFocus !== picker &&
            prevFocus !== document.body &&
            prevFocus !== document.documentElement &&
            typeof prevFocus.focus === "function"
          ) {
            try {
              prevFocus.focus({ preventScroll: true });
            } catch (e) {
              /* ignore */
            }
          }
        } finally {
          try {
            if (document.documentElement) {
              document.documentElement.removeAttribute("data-gub-ui-sync");
            }
          } catch (e) {
            /* ignore */
          }
          setUiSyncBusy(false);
        }
        if (confirmed) {
          flashFootHint("界面已切到 High");
        } else if (clickedHigh) {
          manualHint("已点选 High，请确认角标");
        } else {
          manualHint("同步未完成，可重试", "manual UI sync finished without selecting High");
        }
      })
      .catch(function () {
        try {
          if (document.documentElement) {
            document.documentElement.removeAttribute("data-gub-ui-sync");
          }
        } catch (e) {
          /* ignore */
        }
        setUiSyncBusy(false);
      });
  }

  function maybeAutoSyncChatUiHigh() {
    try {
      if (!state.lockHigh || state.uiSyncBusy || state.dragging) return;
      if (document.visibilityState && document.visibilityState !== "visible") return;
      if (typeof document.querySelectorAll !== "function") return;
      var picker = findModePicker();
      if (!picker) return;
      var curPath = (typeof location !== "undefined" && location.pathname) || "";
      if (picker !== state.uiLastPicker || curPath !== state.uiLastPath) {
        state.uiLastPicker = picker;
        state.uiLastPath = curPath;
        state.uiSyncLatchedSig = "";
      }
      var mode = detectChatUiSyncMode(picker);
      if (mode === UI_SYNC_MODE.TASK) {
        // 切入任务模式时清除上次 Chat 锁存，确保后续从 Task 切回 Chat（复用同一 picker）能重新同步
        state.uiSyncLatchedSig = "";
        return;
      }
      if (mode !== UI_SYNC_MODE.CHAT && mode !== UI_SYNC_MODE.CHAT_BADGE) {
        return;
      }
      var sig =
        curPath +
        "|" +
        mode +
        "|" +
        (picker.getAttribute("aria-label") || "") +
        "|" +
        uiText(picker);
      if (isPickerAlreadyHigh(picker)) {
        state.uiSyncLatchedSig = sig;
        return;
      }
      if (state.uiSyncLatchedSig === sig) return;
      if (findRootMenu() || hasOpenUiDialog()) return;
      state.uiSyncLatchedSig = sig;
      runChatUiSync({ auto: true });
    } catch (e) {
      /* 容错隔离：自动 UI 同步异常不得影响定时器与其他模块 */
    }
  }

  function scheduleChatUiSync(delayMs) {
    if (!state.lockHigh) return;
    if (state.uiSyncTimer) clearTimeout(state.uiSyncTimer);
    state.uiSyncTimer = setTimeout(function () {
      state.uiSyncTimer = null;
      maybeAutoSyncChatUiHigh();
    }, delayMs || 400);
  }

  function stopUiSyncWatch() {
    if (state.uiSyncTimer) {
      clearTimeout(state.uiSyncTimer);
      state.uiSyncTimer = null;
    }
    if (state.uiWatchTimer) {
      clearInterval(state.uiWatchTimer);
      state.uiWatchTimer = null;
    }
  }

  function startUiSyncWatch() {
    if (!state.lockHigh) return;
    state.uiLastPath = (typeof location !== "undefined" && location.pathname) || "";
    if (!state.uiWatchTimer) {
      state.uiWatchTimer = setInterval(maybeAutoSyncChatUiHigh, 2000);
    }
  }

  function mount() {
    if (!document.body) return;
    if (!state.wrap) {
      try {
        var staleHosts = document.querySelectorAll(".gemini-usage-bar-host");
        for (var i = 0; i < staleHosts.length; i++) {
          if (staleHosts[i] && staleHosts[i].parentNode) {
            staleHosts[i].parentNode.removeChild(staleHosts[i]);
          }
        }
      } catch (e) {
        /* ignore */
      }
      state.wrap = buildPanel();
      state.wrap.setAttribute("data-gub-version", SCRIPT_VERSION);
      document.body.appendChild(state.wrap);
      state.sizesDirty = true;
      applyCurrent(false);
      return;
    }
    if (!document.body.contains(state.wrap)) {
      document.body.appendChild(state.wrap);
      state.sizesDirty = true;
      applyCurrent(false);
    }
  }

  // -------------------------------------------------------------------------
  // Consent Auto-Approve 运行时：独立 DOM 监听、非重置合并节流与兜底定时器
  // -------------------------------------------------------------------------

  var CONSENT_THROTTLE_MS = 120;
  var CONSENT_FALLBACK_ACTIVE_MS = 2500;
  var CONSENT_FALLBACK_IDLE_MS = 10000;

  function desiredConsentFallbackMs() {
    return state.turnInFlight
      ? CONSENT_FALLBACK_ACTIVE_MS
      : CONSENT_FALLBACK_IDLE_MS;
  }

  function syncConsentFallbackCadence() {
    if (!state.autoApprove || !document.body) return;
    var wantMs = desiredConsentFallbackMs();
    if (
      state.consentFallbackTimer &&
      state.consentFallbackIntervalMs === wantMs
    ) {
      return;
    }
    if (state.consentFallbackTimer) {
      clearInterval(state.consentFallbackTimer);
      state.consentFallbackTimer = null;
    }
    state.consentFallbackIntervalMs = wantMs;
    state.consentFallbackTimer = setInterval(runConsentScan, wantMs);
  }

  function syncAutoApproveUi() {
    var on = !!state.autoApprove;
    if (state.approveBadge) state.approveBadge.classList.toggle("on", on);
    if (state.approveRow) state.approveRow.classList.toggle("on", on);
    if (state.approveSwitch) {
      state.approveSwitch.classList.toggle("on", on);
      state.approveSwitch.setAttribute("aria-checked", on ? "true" : "false");
    }
    if (state.approveCountEl) {
      state.approveCountEl.textContent =
        state.autoApproveCount > 0 ? "×" + state.autoApproveCount : "";
    }
    if (state.approveHint) {
      state.approveHint.textContent = on
        ? "警示：将自动放行全部工具卡（含内置）"
        : "默认关闭 · 自动确认工具卡";
    }
  }

  function isIgnoredConsentMutation(rec) {
    if (!rec) return true;
    var target = rec.target;
    if (rec.type === "attributes" && target && target === document.documentElement) return true;
    if (state.wrap && target) {
      if (target === state.wrap) return true;
      try {
        if (typeof state.wrap.contains === "function" && state.wrap.contains(target)) {
          return true;
        }
      } catch (e) {
        /* ignore */
      }
    }
    if (rec.type === "childList" && target === document.body && state.wrap) {
      var added = rec.addedNodes || [];
      var removed = rec.removedNodes || [];
      if (added.length || removed.length) {
        var onlyWrap = true;
        var i;
        for (i = 0; i < added.length; i++) {
          if (added[i] !== state.wrap) {
            onlyWrap = false;
            break;
          }
        }
        if (onlyWrap) {
          for (i = 0; i < removed.length; i++) {
            if (removed[i] !== state.wrap) {
              onlyWrap = false;
              break;
            }
          }
        }
        if (onlyWrap) return true;
      }
    }
    return false;
  }

  function runConsentScan() {
    if (!state.autoApprove || !document.body) return;
    if (state.uiSyncBusy || state.dragging) return;
    try {
      var now = Date.now();
      var target = findConsentApprovalTarget(document.body, {
        enabled: true,
        now: now,
        recentClicks: state.consentRecentClicks,
        ignoreRoot: state.wrap,
      });
      if (!target || !target.button) {
        if (state.consentRecentClicks && state.consentRecentClicks.size > 0 && state.consentAudit) {
          var hasCooling = false;
          var hasCircuit = false;
          state.consentRecentClicks.forEach(function (rec) {
            if (!rec) return;
            if (rec.streak >= 3) hasCircuit = true;
            else if (now - rec.lastAt < 1500) hasCooling = true;
          });
          if (hasCircuit) state.consentAudit.circuitBreakerCount += 1;
          else if (hasCooling) state.consentAudit.cooldownSkipped += 1;
        }
        return;
      }

      // 先记冷却再触发点击，确保即便点击抛错也不会陷入死循环
      var dedupeKey = String(target.dedupeKey || "");
      recordConsentClick(state.consentRecentClicks, dedupeKey, now);

      var clickedOk = false;
      try {
        if (typeof target.button.click === "function") {
          target.button.click();
          clickedOk = true;
        } else if (typeof target.button.dispatchEvent === "function") {
          var ev =
            typeof MouseEvent === "function"
              ? new MouseEvent("click", {
                  bubbles: true,
                  composed: true,
                  cancelable: true,
                })
              : { type: "click", bubbles: true, composed: true, cancelable: true };
          target.button.dispatchEvent(ev);
          clickedOk = true;
        }
      } catch (e2) {
        logConsentAutoApprove(
          "click failed (mode=" +
            target.mode +
            "): " +
            (e2 && e2.message ? e2.message : e2)
        );
        return;
      }

      if (clickedOk) {
        state.autoApproveCount++;
        if (state.consentAudit) {
          if (target.mode === "always") state.consentAudit.alwaysCount += 1;
          else state.consentAudit.onceCount += 1;
          state.consentAudit.lastApprovedAt = now;
        }
        syncAutoApproveUi();
        logConsentAutoApprove(
          "approved #" +
            state.autoApproveCount +
            " (mode=" +
            target.mode +
            ", key=" +
            dedupeKey.slice(0, 64) +
            ")"
        );
        if (!state.uiSyncBusy) {
          flashFootHint(
            target.mode === "always"
              ? "已始终允许 #" + state.autoApproveCount
              : "已放行确认卡 #" + state.autoApproveCount
          );
        }
      }
    } catch (e) {
      logConsentAutoApprove("scan error: " + (e && e.message ? e.message : e));
    }
  }

  function scheduleConsentScan() {
    if (!state.autoApprove || state.consentScanTimer) return;
    state.consentScanTimer = setTimeout(function () {
      state.consentScanTimer = null;
      runConsentScan();
    }, CONSENT_THROTTLE_MS);
  }

  function stopConsentAutoApprove() {
    if (state.consentObserver) {
      try {
        state.consentObserver.disconnect();
      } catch (e) {
        /* ignore */
      }
      state.consentObserver = null;
    }
    if (state.consentScanTimer) {
      clearTimeout(state.consentScanTimer);
      state.consentScanTimer = null;
    }
    if (state.consentFallbackTimer) {
      clearInterval(state.consentFallbackTimer);
      state.consentFallbackTimer = null;
      state.consentFallbackIntervalMs = 0;
    }
  }

  function startConsentAutoApprove() {
    if (!state.autoApprove || !document.body) return;
    if (!state.consentObserver && typeof MutationObserver !== "undefined") {
      try {
        state.consentObserver = new MutationObserver(function (records) {
          if (!state.autoApprove) return;
          if (!records || !records.length) return;
          for (var i = 0; i < records.length; i++) {
            if (!isIgnoredConsentMutation(records[i])) {
              scheduleConsentScan();
              return;
            }
          }
        });
        state.consentObserver.observe(document.body, {
          childList: true,
          subtree: true,
          attributes: true,
          attributeFilter: ["disabled", "aria-disabled", "hidden", "aria-hidden", "inert"],
        });
      } catch (e) {
        state.consentObserver = null;
        logConsentAutoApprove("observer init error: " + (e && e.message ? e.message : e));
      }
    }
    syncConsentFallbackCadence();
    runConsentScan();
  }

  function initConsentAutoApprove() {
    syncAutoApproveUi();
    if (state.autoApprove) {
      startConsentAutoApprove();
    }
  }

  // -------------------------------------------------------------------------
  // 会话自动注入 @Nexus MCP（支持自定义连接器名称与每会话/每条切换）
  // -------------------------------------------------------------------------

  function logMentionInject(msg) {
    try {
      if (typeof console !== "undefined" && typeof console.info === "function") {
        console.info("[NexusMention] " + msg);
      }
    } catch (e) {
      /* ignore */
    }
  }

  function syncMentionUi(skipInputValue) {
    var on = !!state.autoInjectMention;
    var name = normalizeMentionName(state.mentionName);
    var scope = normalizeMentionScope(state.mentionScope);
    var scopeLabel = scope === MENTION_SCOPE_EVERY ? "每条消息" : "每会话首条";

    if (state.mentionBadge) {
      state.mentionBadge.classList.toggle("on", on);
      state.mentionBadge.title = on
        ? "自动注入已开启：" + name + "（" + scopeLabel + "）"
        : "自动注入已关闭";
    }
    if (state.mentionRow) {
      state.mentionRow.classList.toggle("on", on);
    }
    if (state.mentionSwitch) {
      state.mentionSwitch.classList.toggle("on", on);
      state.mentionSwitch.setAttribute("aria-checked", on ? "true" : "false");
    }
    if (state.mentionScopeBtn) {
      state.mentionScopeBtn.textContent = scopeLabel;
      state.mentionScopeBtn.style.display = on ? "" : "none";
    }
    if (state.mentionInputWrap) {
      state.mentionInputWrap.style.display = on ? "flex" : "none";
    }
    if (state.mentionInput && !skipInputValue && document.activeElement !== state.mentionInput) {
      state.mentionInput.value = name;
    }
    if (state.mentionHint) {
      state.mentionHint.textContent = on
        ? (scope === MENTION_SCOPE_EVERY ? "每条发送自动前置 " : "每个会话首条自动前置 ") + name
        : "已关闭 · 可随时开启并自定义连接器名称";
    }
  }

  function isElementVisibleForMention(elNode) {
    if (!elNode || elNode.nodeType !== 1) return false;
    if (state.wrap && state.wrap.contains(elNode)) return false;
    try {
      var st = window.getComputedStyle(elNode);
      if (!st || st.display === "none" || st.visibility === "hidden" || st.opacity === "0") {
        return false;
      }
      var rect = elNode.getBoundingClientRect();
      return rect.width > 0 && rect.height > 0;
    } catch (e) {
      return false;
    }
  }

  var COMPOSER_CONTAINER_SELECTOR =
    "input-area-v2, .input-area-container, .input-area, rich-textarea";
  var COMPOSER_EXCLUDED_ANCESTOR_SELECTOR =
    '[role="dialog"], .cdk-overlay-container, user-query, [data-test-id="user-query"]';

  function isExcludedMentionArea(node) {
    if (!node || node.nodeType !== 1 || typeof node.closest !== "function") {
      return false;
    }
    return !!node.closest(COMPOSER_EXCLUDED_ANCESTOR_SELECTOR);
  }

  function findComposerContainerFor(node) {
    if (!node || node.nodeType !== 1 || typeof node.closest !== "function") {
      return null;
    }
    if (isExcludedMentionArea(node)) return null;
    var host = node.closest("input-area-v2, .input-area-container, .input-area");
    if (host && !isExcludedMentionArea(host)) return host;
    var field = node.closest(".text-input-field");
    if (
      field &&
      !isExcludedMentionArea(field) &&
      typeof field.querySelector === "function" &&
      field.querySelector("rich-textarea")
    ) {
      return field;
    }
    var rich = node.closest("rich-textarea");
    if (rich && !isExcludedMentionArea(rich)) {
      if (rich.parentElement && !isExcludedMentionArea(rich.parentElement)) {
        return rich.parentElement;
      }
      return rich;
    }
    return null;
  }

  function isComposerEditorNode(node) {
    if (!node || node.nodeType !== 1) return false;
    if (state.wrap && state.wrap.contains(node)) return false;
    if (isExcludedMentionArea(node)) return false;
    if (
      typeof node.closest !== "function" ||
      !node.closest(COMPOSER_CONTAINER_SELECTOR)
    ) {
      return false;
    }
    var tag = node.tagName ? node.tagName.toUpperCase() : "";
    if (tag === "TEXTAREA") return true;
    var ceAttr = node.getAttribute ? node.getAttribute("contenteditable") : null;
    var isEditable =
      node.isContentEditable === true ||
      ceAttr === "true" ||
      ceAttr === "" ||
      ceAttr === "plaintext-only";
    if (isEditable) {
      if (node.classList && node.classList.contains("ql-editor")) return true;
      if (node.getAttribute && node.getAttribute("role") === "textbox") return true;
      if (node.closest("rich-textarea")) return true;
    }
    return false;
  }

  function findComposerEditorInRoot(root) {
    if (!root || typeof root.querySelectorAll !== "function") return null;
    var selectors = [
      'rich-textarea .ql-editor[contenteditable="true"]',
      "rich-textarea .ql-editor",
      'input-area-v2 .ql-editor[contenteditable="true"]',
      '.input-area-container .ql-editor[contenteditable="true"]',
      '.input-area .ql-editor[contenteditable="true"]',
      'rich-textarea [role="textbox"]',
      'input-area-v2 [role="textbox"][contenteditable="true"]',
      '.input-area-container [role="textbox"][contenteditable="true"]',
      '.input-area [role="textbox"][contenteditable="true"]',
      "input-area-v2 textarea",
      ".input-area-container textarea",
      ".input-area textarea",
      "rich-textarea textarea",
    ];
    for (var s = 0; s < selectors.length; s++) {
      var nodes = root.querySelectorAll(selectors[s]);
      for (var i = 0; i < nodes.length; i++) {
        if (isComposerEditorNode(nodes[i]) && isElementVisibleForMention(nodes[i])) {
          return nodes[i];
        }
      }
    }
    return null;
  }

  function findActiveComposerEditor(preferredTarget, clickedSendBtn) {
    if (preferredTarget && preferredTarget.nodeType === 1) {
      var direct = preferredTarget;
      if (isComposerEditorNode(direct) && isElementVisibleForMention(direct)) return direct;
      if (typeof direct.closest === "function") {
        var closestEd = direct.closest(
          'rich-textarea .ql-editor, .ql-editor[contenteditable="true"], [role="textbox"][contenteditable="true"], textarea'
        );
        if (closestEd && isComposerEditorNode(closestEd) && isElementVisibleForMention(closestEd)) {
          return closestEd;
        }
      }
    }
    if (clickedSendBtn && typeof clickedSendBtn.closest === "function") {
      var inputHost = findComposerContainerFor(clickedSendBtn);
      var scopedEd = findComposerEditorInRoot(inputHost);
      if (scopedEd) return scopedEd;
    }
    if (document.activeElement && isComposerEditorNode(document.activeElement)) {
      if (isElementVisibleForMention(document.activeElement)) return document.activeElement;
    }
    return findComposerEditorInRoot(document);
  }

  function getComposerText(editor) {
    if (!editor) return "";
    if (typeof editor.value === "string") return editor.value;
    if (typeof editor.innerText === "string") return editor.innerText;
    return typeof editor.textContent === "string" ? editor.textContent : "";
  }

  function isAutocompletePopupVisible(editor) {
    try {
      if (editor && editor.nodeType === 1 && typeof editor.getAttribute === "function") {
        if (editor.getAttribute("aria-expanded") === "true") return true;
        var activeDesc = editor.getAttribute("aria-activedescendant");
        if (activeDesc && document.getElementById(activeDesc)) return true;
      }
      var popups = document.querySelectorAll(
        '.cdk-overlay-container .mat-mdc-autocomplete-panel, .cdk-overlay-container .cdk-overlay-pane [role="listbox"], .mat-mdc-autocomplete-panel'
      );
      for (var i = 0; i < popups.length; i++) {
        var panel = popups[i];
        if (!isElementVisibleForMention(panel)) continue;
        var opts = panel.querySelectorAll('[role="option"], mat-option, .mat-mdc-option');
        for (var j = 0; j < opts.length; j++) {
          if (isElementVisibleForMention(opts[j])) return true;
        }
      }
    } catch (e) {
      /* ignore */
    }
    return false;
  }

  function isSendButtonNode(btn) {
    if (!btn || btn.nodeType !== 1) return false;
    if (state.wrap && state.wrap.contains(btn)) return false;
    if (isExcludedMentionArea(btn)) return false;
    if (!findComposerContainerFor(btn)) return false;
    if (btn.disabled || btn.getAttribute("aria-disabled") === "true") return false;
    var label = (
      (btn.getAttribute("aria-label") || "") +
      " " +
      (btn.getAttribute("mattooltip") || "") +
      " " +
      (btn.getAttribute("data-test-id") || "") +
      " " +
      (btn.className && typeof btn.className === "string" ? btn.className : "")
    ).toLowerCase();
    if (
      label.indexOf("stop") !== -1 ||
      label.indexOf("停止") !== -1 ||
      label.indexOf("microphone") !== -1 ||
      label.indexOf("麦克风") !== -1
    ) {
      return false;
    }
    if (
      label.indexOf("send-button") !== -1 ||
      label.indexOf("send message") !== -1 ||
      label.indexOf("发送") !== -1 ||
      label.indexOf("傳送") !== -1 ||
      /^send(\s|$)/.test((btn.getAttribute("aria-label") || "").trim().toLowerCase())
    ) {
      return true;
    }
    try {
      if (
        btn.querySelector &&
        btn.querySelector(
          'mat-icon[fonticon="send"], mat-icon[data-mat-icon-name="send"], .send-button-icon'
        )
      ) {
        return true;
      }
    } catch (e) {
      /* ignore */
    }
    return false;
  }

  function findClosestSendButtonFromEvent(ev) {
    if (!ev) return null;
    try {
      var target = ev.target;
      if (target && target.nodeType === 1 && typeof target.closest === "function") {
        var directBtn = target.closest("button");
        if (directBtn && isSendButtonNode(directBtn)) return directBtn;
      }
      if (typeof ev.composedPath === "function") {
        var path = ev.composedPath();
        for (var i = 0; i < path.length; i++) {
          var node = path[i];
          if (
            node &&
            node.nodeType === 1 &&
            node.tagName &&
            node.tagName.toUpperCase() === "BUTTON" &&
            isSendButtonNode(node)
          ) {
            return node;
          }
        }
      }
    } catch (e) {
      /* ignore */
    }
    return null;
  }

  function findVisibleSendButton(editor) {
    var host = findComposerContainerFor(editor);
    if (!host || typeof host.querySelectorAll !== "function") return null;
    var selectors = [
      "button.send-button",
      'button[data-test-id="send-button"]',
      'button[aria-label*="发送"]',
      'button[aria-label*="傳送"]',
      'button[aria-label*="Send"]',
      'button[aria-label*="send"]',
    ];
    for (var s = 0; s < selectors.length; s++) {
      var list = host.querySelectorAll(selectors[s]);
      for (var i = 0; i < list.length; i++) {
        if (isSendButtonNode(list[i]) && isElementVisibleForMention(list[i])) {
          return list[i];
        }
      }
    }
    return null;
  }

  function countUserQueriesInDom() {
    try {
      var queries = document.querySelectorAll(
        'user-query, [data-test-id="user-query"], .query-text'
      );
      var count = 0;
      for (var i = 0; i < queries.length; i++) {
        if (queries[i] && isElementVisibleForMention(queries[i])) count += 1;
      }
      return count;
    } catch (e) {
      return 0;
    }
  }

  function extractCleanChipText(el) {
    if (!el || el.nodeType !== 1) return "";
    var parts = [];
    var walk = function (node) {
      if (!node) return;
      if (node.nodeType === 3) {
        if (node.nodeValue) parts.push(node.nodeValue);
        return;
      }
      if (node.nodeType !== 1) return;
      var tag = node.tagName ? node.tagName.toUpperCase() : "";
      if (tag === "SVG" || tag === "MAT-ICON" || tag === "STYLE" || tag === "SCRIPT") {
        return;
      }
      if (typeof node.getAttribute === "function" && node.getAttribute("aria-hidden") === "true") {
        return;
      }
      var cls = node.className && typeof node.className === "string" ? node.className : "";
      if (/(?:^|\s)(?:google-symbols|material-icons|material-symbols|mat-icon|ql-ui)/i.test(cls)) {
        return;
      }
      var children = node.childNodes;
      for (var i = 0; i < children.length; i++) {
        walk(children[i]);
      }
    };
    walk(el);
    return normalizeMentionCompareText(parts.join(" "));
  }

  function chipLabelMatchesBareMention(rawLabel, bareLower) {
    if (!rawLabel || !bareLower) return false;
    var norm = normalizeMentionCompareText(rawLabel).replace(/^@+\s*/, "");
    if (!norm) return false;
    if (norm === bareLower) return true;
    if (norm.length > bareLower.length + 24) return false;
    if (norm.indexOf(bareLower) === 0) {
      return isMentionBoundaryChar(norm.charAt(bareLower.length));
    }
    return false;
  }

  function isExplicitMentionChipElement(el) {
    if (!el || el.nodeType !== 1 || typeof el.getAttribute !== "function") return false;
    if (
      el.hasAttribute("data-mention") ||
      el.hasAttribute("data-mention-id") ||
      el.hasAttribute("data-extension-id") ||
      el.hasAttribute("data-tool-id") ||
      el.hasAttribute("data-tool-name") ||
      el.getAttribute("data-denotation-char") === "@"
    ) {
      return true;
    }
    var tag = el.tagName ? el.tagName.toLowerCase() : "";
    if (
      tag.indexOf("mention") !== -1 ||
      tag.indexOf("extension-chip") !== -1 ||
      tag.indexOf("tool-chip") !== -1
    ) {
      return true;
    }
    var cls = el.className && typeof el.className === "string" ? el.className.toLowerCase() : "";
    if (
      cls.indexOf("mention") !== -1 ||
      cls.indexOf("extension-chip") !== -1 ||
      cls.indexOf("tool-chip") !== -1 ||
      cls.indexOf("mcp-chip") !== -1
    ) {
      return true;
    }
    return false;
  }

  function isChipLikeElement(el, root) {
    if (!el || el.nodeType !== 1 || el === root) return false;
    var tag = el.tagName ? el.tagName.toUpperCase() : "";
    if (tag === "P" || tag === "BR" || tag === "SVG" || tag === "PATH" || tag === "STYLE") {
      return false;
    }
    if (isExplicitMentionChipElement(el)) return true;
    if (typeof el.getAttribute === "function" && el.getAttribute("contenteditable") === "false") {
      return true;
    }
    if (
      typeof el.querySelector === "function" &&
      el.querySelector("p, pre, ul, ol, table, blockquote")
    ) {
      return false;
    }
    if (tag === "BUTTON" || tag === "MAT-CHIP" || tag.indexOf("-") !== -1) {
      return true;
    }
    var cls = el.className && typeof el.className === "string" ? el.className.toLowerCase() : "";
    if (/(?:chip|extension|tool|embed|blot|badge|pill|connector|at-tag|at-mention)/.test(cls)) {
      return true;
    }
    if (
      tag !== "DIV" &&
      typeof el.querySelector === "function" &&
      el.querySelector("svg, img, mat-icon, .google-symbols, .material-icons")
    ) {
      return true;
    }
    return false;
  }

  function inspectMentionChips(root, mention) {
    var out = { targetCount: 0, otherExplicitCount: 0 };
    if (!root || root.nodeType !== 1 || typeof root.querySelectorAll !== "function") {
      return out;
    }
    var normMention = normalizeMentionName(mention);
    var bareLower = normalizeMentionCompareText(normMention).replace(/^@+/, "").trim();
    if (!bareLower) return out;

    try {
      var nodes = root.querySelectorAll("*");
      for (var i = 0; i < nodes.length; i++) {
        var el = nodes[i];
        if (!el || el === root) continue;
        var tag = el.tagName ? el.tagName.toUpperCase() : "";
        if (tag === "P" || tag === "BR" || tag === "SVG" || tag === "PATH" || tag === "STYLE") {
          continue;
        }
        var explicit = isExplicitMentionChipElement(el);
        var chipLike = explicit || isChipLikeElement(el, root);
        var cleanText = extractCleanChipText(el);

        if (chipLike) {
          if (chipLabelMatchesBareMention(cleanText, bareLower)) {
            out.targetCount += 1;
            continue;
          }
          var attrs = [
            "aria-label",
            "title",
            "alt",
            "data-value",
            "data-label",
            "data-name",
            "data-mention",
          ];
          var attrMatched = false;
          for (var a = 0; a < attrs.length; a++) {
            var av = el.getAttribute(attrs[a]);
            if (av && chipLabelMatchesBareMention(av, bareLower)) {
              attrMatched = true;
              break;
            }
          }
          if (attrMatched) {
            out.targetCount += 1;
            continue;
          }
          if (explicit && cleanText) {
            out.otherExplicitCount += 1;
            continue;
          }
        } else if (
          cleanText &&
          (cleanText === bareLower || cleanText === "@" + bareLower) &&
          el.parentElement &&
          el.parentElement !== root
        ) {
          // 兜底：无显式 class/contenteditable 的内联胶囊包装元素（仅精确匹配连接器名，不误伤普通段落）
          out.targetCount += 1;
        }
      }
    } catch (e) {
      /* ignore */
    }
    return out;
  }

  function inspectComposerMentionState(editor, mention) {
    if (!editor) {
      return { hasTargetMention: false, hasOtherExplicitChip: false, targetChipCount: 0 };
    }
    var chips = inspectMentionChips(editor, mention);
    var rawText = getComposerText(editor);
    var hasTextTarget = hasMentionInText(rawText, mention);
    if (!hasTextTarget) {
      var rawContent = typeof editor.textContent === "string" ? editor.textContent : "";
      if (rawContent && rawContent !== rawText && hasMentionInText(rawContent, mention)) {
        hasTextTarget = true;
      }
    }
    var hasTargetMention = hasTextTarget || chips.targetCount > 0;
    return {
      hasTargetMention: hasTargetMention,
      hasOtherExplicitChip: !hasTargetMention && chips.otherExplicitCount > 0,
      targetChipCount: chips.targetCount,
    };
  }

  function hasMentionInComposer(editor, mention) {
    return inspectComposerMentionState(editor, mention).hasTargetMention;
  }

  function sessionAlreadyHasMentionInDom(mention) {
    try {
      var queries = document.querySelectorAll(
        'user-query, [data-test-id="user-query"], .query-text'
      );
      for (var i = 0; i < queries.length; i++) {
        var q = queries[i];
        if (!q) continue;
        var txt = q.textContent ? q.textContent : "";
        if (hasMentionInText(txt, mention)) return true;
        if (inspectMentionChips(q, mention).targetCount > 0) return true;
      }
    } catch (e) {
      /* ignore */
    }
    return false;
  }

  function markSessionMentionInjectedById(sid) {
    if (!sid) return;
    if (state.mentionInjectedSessions[sid]) {
      delete state.mentionInjectedSessions[sid];
    }
    state.mentionInjectedSessions[sid] = true;
    var keys = Object.keys(state.mentionInjectedSessions);
    if (keys.length > MENTION_INJECTED_SESSIONS_LIMIT) {
      var excess = keys.length - MENTION_INJECTED_SESSIONS_LIMIT;
      for (var i = 0; i < excess; i++) {
        delete state.mentionInjectedSessions[keys[i]];
      }
    }
  }

  function shouldInjectMentionForCurrentSession() {
    if (!state.autoInjectMention) return false;
    var curPath = typeof location !== "undefined" ? location.pathname : "";
    if (!isMentionAllowedChatRoute(curPath)) return false;

    var scope = normalizeMentionScope(state.mentionScope);
    if (scope === MENTION_SCOPE_EVERY) return true;

    syncSessionFromLocation();
    var sid = state.currentSessionId;
    var mention = normalizeMentionName(state.mentionName);
    if (!sid) {
      if (countUserQueriesInDom() === 0) {
        if (
          state.lastDraftMentionInjectedAt &&
          Date.now() - state.lastDraftMentionInjectedAt < MENTION_DRAFT_RECENT_WINDOW_MS
        ) {
          return false;
        }
        return true;
      }
      if (state.draftMentionInjectedEpoch === state.draftEpoch) return false;
      return !sessionAlreadyHasMentionInDom(mention);
    }
    if (state.mentionInjectedSessions[sid]) return false;
    if (sessionAlreadyHasMentionInDom(mention)) {
      markSessionMentionInjectedById(sid);
      return false;
    }
    return true;
  }

  function markCurrentSessionMentionInjected() {
    syncSessionFromLocation();
    var sid = state.currentSessionId;
    if (sid) {
      markSessionMentionInjectedById(sid);
    } else {
      state.draftMentionInjectedEpoch = state.draftEpoch;
      state.lastDraftMentionInjectedAt = Date.now();
    }
  }

  function moveCaretToEnd(editor) {
    try {
      if (typeof editor.setSelectionRange === "function" && typeof editor.value === "string") {
        var len = editor.value.length;
        editor.setSelectionRange(len, len);
        return;
      }
      var sel = window.getSelection();
      if (!sel) return;
      var range = document.createRange();
      range.selectNodeContents(editor);
      range.collapse(false);
      sel.removeAllRanges();
      sel.addRange(range);
    } catch (e) {
      /* ignore */
    }
  }

  function insertPrefixIntoComposer(editor, mention) {
    var preMentionState = inspectComposerMentionState(editor, mention);
    if (preMentionState.hasTargetMention || preMentionState.hasOtherExplicitChip) {
      return false;
    }
    var current = getComposerText(editor);
    var res = injectMentionIntoPrompt(current, mention);
    if (!res.changed) return false;
    var prefix = normalizeMentionName(mention) + " ";

    try {
      editor.focus();
      if (editor.tagName && editor.tagName.toUpperCase() === "TEXTAREA") {
        var setter = Object.getOwnPropertyDescriptor(
          window.HTMLTextAreaElement.prototype,
          "value"
        );
        if (setter && typeof setter.set === "function") {
          setter.set.call(editor, res.text);
        } else {
          editor.value = res.text;
        }
        editor.dispatchEvent(new Event("input", { bubbles: true }));
        moveCaretToEnd(editor);
        return true;
      }

      var blocks = editor.querySelectorAll("p, div");
      var firstBlock = null;
      for (var b = 0; b < blocks.length; b++) {
        if ((blocks[b].textContent || "").trim()) {
          firstBlock = blocks[b];
          break;
        }
      }
      var anchorNode = firstBlock || editor.querySelector("p, div") || editor;

      var sel = window.getSelection();
      if (sel) {
        var startRange = document.createRange();
        if (anchorNode.firstChild && anchorNode.firstChild.nodeType === 3) {
          startRange.setStart(anchorNode.firstChild, 0);
        } else {
          startRange.setStart(anchorNode, 0);
        }
        startRange.collapse(true);
        sel.removeAllRanges();
        sel.addRange(startRange);
      }

      var beforeRawContent = typeof editor.textContent === "string" ? editor.textContent : "";
      var beforeChipCount = preMentionState.targetChipCount;

      var execOk = false;
      try {
        if (typeof document.execCommand === "function") {
          execOk = document.execCommand("insertText", false, prefix);
        }
      } catch (eExec) {
        execOk = false;
      }

      var afterState = inspectComposerMentionState(editor, mention);
      var afterHasMention = afterState.hasTargetMention;
      var afterChanged =
        getComposerText(editor) !== current ||
        (typeof editor.textContent === "string" ? editor.textContent : "") !== beforeRawContent ||
        afterState.targetChipCount > beforeChipCount;

      if (!afterHasMention && !(execOk && afterChanged)) {
        var targetBlock = firstBlock || editor.querySelector("p") || editor;
        targetBlock.insertBefore(document.createTextNode(prefix), targetBlock.firstChild);
        try {
          editor.dispatchEvent(
            new InputEvent("input", {
              bubbles: true,
              cancelable: false,
              inputType: "insertText",
              data: prefix,
            })
          );
        } catch (eEvt) {
          editor.dispatchEvent(new Event("input", { bubbles: true }));
        }
      }
      moveCaretToEnd(editor);
      return hasMentionInComposer(editor, mention) || (execOk && afterChanged);
    } catch (e) {
      logMentionInject("insert prefix failed: " + (e && e.message ? e.message : e));
      return false;
    }
  }

  function tryInterceptAndInjectMention(ev, triggerKind, clickedSendBtn) {
    if (Date.now() < state.mentionReplayingUntil) return;
    if (!shouldInjectMentionForCurrentSession()) return;

    var editor = findActiveComposerEditor(
      triggerKind === "keydown" ? ev.target : null,
      clickedSendBtn
    );
    if (!editor) return;
    var rawText = getComposerText(editor);
    var mention = normalizeMentionName(state.mentionName);
    if (!rawText || !rawText.trim()) return;
    var mentionState = inspectComposerMentionState(editor, mention);
    if (mentionState.hasTargetMention) {
      markCurrentSessionMentionInjected();
      return;
    }
    if (mentionState.hasOtherExplicitChip) {
      // 当前消息已显式带有其他扩展 chip：仅跳过本条消息，不标记本会话已注入目标连接器
      return;
    }

    ev.preventDefault();
    if (typeof ev.stopImmediatePropagation === "function") {
      ev.stopImmediatePropagation();
    } else if (typeof ev.stopPropagation === "function") {
      ev.stopPropagation();
    }

    state.mentionReplayingUntil = Date.now() + MENTION_REPLAY_GUARD_TTL_MS;
    var inserted = insertPrefixIntoComposer(editor, mention);
    if (inserted) {
      markCurrentSessionMentionInjected();
      logMentionInject("injected " + mention + " via " + triggerKind);
      flashFootHint("已注入 " + mention);
    }

    var runReplay = function () {
      try {
        var sendBtn =
          clickedSendBtn &&
          document.contains(clickedSendBtn) &&
          isSendButtonNode(clickedSendBtn)
            ? clickedSendBtn
            : findVisibleSendButton(editor);
        if (sendBtn) {
          sendBtn.click();
        } else {
          editor.dispatchEvent(
            new KeyboardEvent("keydown", {
              key: "Enter",
              code: "Enter",
              keyCode: 13,
              which: 13,
              bubbles: true,
              cancelable: true,
            })
          );
        }
      } finally {
        setTimeout(function () {
          state.mentionReplayingUntil = 0;
        }, 80);
      }
    };
    if (
      typeof requestAnimationFrame === "function" &&
      document.visibilityState === "visible"
    ) {
      requestAnimationFrame(function () {
        setTimeout(runReplay, MENTION_INJECT_REPLAY_DELAY_MS);
      });
    } else {
      setTimeout(runReplay, MENTION_INJECT_REPLAY_DELAY_MS);
    }
  }

  function installMentionAutoInjector() {
    if (state.mentionListenersInstalled) return;
    state.mentionListenersInstalled = true;

    state.mentionKeydownHandler = function (ev) {
      try {
        if (!ev || ev.key !== "Enter") return;
        if (ev.shiftKey || ev.ctrlKey || ev.metaKey || ev.altKey) return;
        // 以原生键盘事件的 isComposing / keyCode=229 为权威信号，避免 Windows 中文输入法
        // 在切标签或失焦时漏发 compositionend 导致 state.isComposing 永久卡死
        if (ev.isComposing || ev.keyCode === 229) return;
        if (state.isComposing) state.isComposing = false;
        var target = ev.target;
        if (!target || target.nodeType !== 1) return;
        var editor = findActiveComposerEditor(target, null);
        if (!editor) return;
        if (isAutocompletePopupVisible(editor)) return;
        tryInterceptAndInjectMention(ev, "keydown", null);
      } catch (e) {
        /* fail-open */
      }
    };

    state.mentionClickHandler = function (ev) {
      try {
        var btn = findClosestSendButtonFromEvent(ev);
        if (!btn) return;
        tryInterceptAndInjectMention(ev, "click", btn);
      } catch (e) {
        /* fail-open */
      }
    };

    window.addEventListener("keydown", state.mentionKeydownHandler, true);
    window.addEventListener("click", state.mentionClickHandler, true);
  }

  function stopMentionAutoInjector() {
    if (!state.mentionListenersInstalled) return;
    state.mentionListenersInstalled = false;
    if (state.mentionKeydownHandler) {
      window.removeEventListener("keydown", state.mentionKeydownHandler, true);
      state.mentionKeydownHandler = null;
    }
    if (state.mentionClickHandler) {
      window.removeEventListener("click", state.mentionClickHandler, true);
      state.mentionClickHandler = null;
    }
  }

  // -------------------------------------------------------------------------
  // 入口装配、IS_NODE 导出与浏览器启动编排（main）
  // -------------------------------------------------------------------------

  var api = {
    RPCID: RPCID,
    WINDOW_LABELS: WINDOW_LABELS,
    parseBatchexecuteResponse: parseBatchexecuteResponse,
    parseUsage: parseUsage,
    computeUsageDiagnostics: computeUsageDiagnostics,
    usageLevel: usageLevel,
    formatPercent: formatPercent,
    formatExactPercent: formatExactPercent,
    formatCountdown: formatCountdown,
    formatResetTime: formatResetTime,
    authuserFromPath: authuserFromPath,
    buildRequestUrl: buildRequestUrl,
    buildRequestBody: buildRequestBody,
    rewriteOutboundRequest: rewriteOutboundRequest,
    findConsentApprovalTarget: findConsentApprovalTarget,
    recordConsentClick: recordConsentClick,
    estimateTextTokens: estimateTextTokens,
    estimateAttachmentTokens: estimateAttachmentTokens,
    formatTokenCount: formatTokenCount,
    evaluateContextStatus: evaluateContextStatus,
    parseHnvQHbResponse: parseHnvQHbResponse,
    extractStreamContextDelta: extractStreamContextDelta,
    detectSoftError: detectSoftError,
    isAsyncPlaceholderFrame: isAsyncPlaceholderFrame,
    buildDiagnosticSnapshot: buildDiagnosticSnapshot,
    DEFAULT_NEXUS_MENTION: DEFAULT_NEXUS_MENTION,
    normalizeMentionName: normalizeMentionName,
    normalizeMentionScope: normalizeMentionScope,
    isMentionBoundaryChar: isMentionBoundaryChar,
    isMentionAllowedChatRoute: isMentionAllowedChatRoute,
    hasMentionPrefix: hasMentionPrefix,
    hasMentionInText: hasMentionInText,
    injectMentionIntoPrompt: injectMentionIntoPrompt,
  };

  if (IS_NODE) {
    module.exports = api;
    return;
  }

  // -------------------------------------------------------------------------
  // 浏览器运行时
  // -------------------------------------------------------------------------

  var state = {
    wrap: null,
    panel: null,
    head: null,
    tierBadge: null,
    overageBadge: null,
    highBadge: null,
    approveBadge: null,
    mentionBadge: null,
    ctxBadge: null,
    summary: null,
    btnRefresh: null,
    btnUiSync: null,
    btnToggle: null,
    iconTogglePath: null,
    body: null,
    errBox: null,
    skeleton: null,
    rowsWrap: null,
    auxStrip: null,
    sessionBar: null,
    sessionTopEl: null,
    ctxFillEl: null,
    ctxLabelEl: null,
    audioWarnEl: null,
    stallBanner: null,
    stallBannerClickable: false,
    autoReloadSwitch: null,
    autoReloadOnStall: false,
    isComposing: false,
    watchdogTimer: null,
    watchdogState: null,
    lastWatchdogOutcome: null,
    idleCutBeforeTextCount: 0,
    consentFallbackIntervalMs: 0,
    consentAudit: {
      alwaysCount: 0,
      onceCount: 0,
      cooldownSkipped: 0,
      circuitBreakerCount: 0,
      lastApprovedAt: 0,
    },
    diagRing: createDiagRingBuffer(DIAG_RING_CAPACITY),
    frozenDiagScene: null,
    turnDiffHistory: [],
    lastDiffRecordedGen: null,
    turnExpectedMode: null,
    drawerOpen: false,
    drawerHost: null,
    drawerContent: null,
    uploadListenersInstalled: false,
    networkHooksInstalled: false,
    historyTurnMap: {},
    draftEpoch: 1,
    draftPromotedMap: {},
    lockSwitch: null,
    lockDailySwitch: null,
    approveRow: null,
    approveSwitch: null,
    approveCountEl: null,
    approveHint: null,
    mentionRow: null,
    mentionSwitch: null,
    mentionScopeBtn: null,
    mentionInputWrap: null,
    mentionInput: null,
    mentionHint: null,
    autoInjectMention: true,
    mentionName: DEFAULT_NEXUS_MENTION,
    mentionScope: MENTION_SCOPE_SESSION,
    mentionInjectedSessions: {},
    draftMentionInjectedEpoch: 0,
    lastDraftMentionInjectedAt: 0,
    mentionReplayingUntil: 0,
    mentionListenersInstalled: false,
    mentionKeydownHandler: null,
    mentionClickHandler: null,
    rowMap: {},
    auxMap: {},
    diagState: null,
    footDot: null,
    footTime: null,
    footHint: null,
    lastOk: null,
    prevUsedMap: {},
    lastFetchAt: 0,
    usageInFlightPromise: null,
    usageInFlightCtrl: null,
    usageInFlightTimeout: null,
    usageReqSeq: 0,
    usageLatestAppliedSeq: 0,
    refreshTimer: null,
    tickTimer: null,
    debounceTimer: null,
    busy: false,
    peeking: false,
    dragging: false,
    peekLeaveTimer: null,
    collapseCooldownUntil: 0,
    collapsed: false,
    expanded: true,
    vAnchor: "bottom",
    minW: 0,
    minH: 0,
    fullH: 0,
    sizesReady: false,
    sizesDirty: true,
    pendingPos: null,
    lockHigh: true,
    lockDailyMode: false,
    autoApprove: false,
    autoApproveCount: 0,
    consentObserver: null,
    consentScanTimer: null,
    consentFallbackTimer: null,
    consentRecentClicks: typeof Map !== "undefined" ? new Map() : null,
    prefSynced: false,
    uiSyncBusy: false,
    uiSyncLatchedSig: "",
    uiLastPicker: null,
    uiLastPath: "",
    uiSyncTimer: null,
    uiWatchTimer: null,
    footHintTimer: null,
    turnStartAt: 0,
    turnInFlight: false,
    turnSessionId: null,
    turnLevel: null,
    turnGeneration: 0,
    settledGenerations: {},
    pendingPreTurnStreams: [],
    activeTurnTiming: null,
    lastTurnTiming: null,
    turnHighMatched: false,
    turnHadTraffic: false,
    consecutiveMisses: 0,
    protocolDrift: false,
    linkHealth: createLinkHealthMatrix(),
    currentSessionId: null,
    sessionDraft: createEmptySessionStats(),
    sessionCache: {},
    sessionDomTimers: [],
    sessionDomSessionId: null,
  };

  state.currentSessionId = extractSessionIdFromPath(
    typeof location !== "undefined" ? location.pathname : ""
  );

  var initialPrefs = loadPrefs();
  state.lockHigh = initialPrefs.lockHigh !== false;
  state.lockDailyMode = initialPrefs.lockDailyMode === true;
  state.autoApprove = initialPrefs.autoApprove === true;
  state.autoReloadOnStall = initialPrefs.autoReloadOnStall === true;
  state.autoInjectMention = initialPrefs.autoInjectMention !== false;
  state.mentionName = normalizeMentionName(initialPrefs.mentionName);
  state.mentionScope = normalizeMentionScope(initialPrefs.mentionScope);

  function start() {
    mount();
    installUploadMetadataListeners();
    syncSessionFromLocation();
    renderSessionBar();
    if (state.currentSessionId && needsSessionDomSampling(state.currentSessionId)) {
      scheduleSessionDomSampling(state.currentSessionId);
    }
    maybeSyncPrefOnce();
    scheduleChatUiSync(500);
    render(true);

    if (state.refreshTimer) clearInterval(state.refreshTimer);
    state.refreshTimer = setInterval(function () {
      if (document.visibilityState === "visible") render(false);
    }, REFRESH_MS);

    if (state.tickTimer) clearInterval(state.tickTimer);
    state.tickTimer = setInterval(tickCountdowns, TICK_MS);

    document.addEventListener("visibilitychange", function () {
      if (document.visibilityState === "visible") {
        state.isComposing = false;
        state.mentionReplayingUntil = 0;
        try {
          syncSessionFromLocation();
          installMentionAutoInjector();
        } catch (e) {
          /* ignore */
        }
        tickCountdowns();
        scheduleChatUiSync(300);
        if (
          !state.lastFetchAt ||
          Date.now() - state.lastFetchAt >= VISIBILITY_COOLDOWN_MS
        ) {
          render(false);
        }
      } else {
        state.isComposing = false;
      }
    });

    var mo = null;
    var boot = null;
    function ensureKeepAliveObserver() {
      if (mo || typeof MutationObserver === "undefined" || !document.body) {
        return;
      }
      try {
        mo = new MutationObserver(function () {
          if (state.wrap && !document.body.contains(state.wrap)) {
            mount();
          }
        });
        mo.observe(document.body, { childList: true });
      } catch (eMoInit) {
        mo = null;
      }
    }

    window.addEventListener("pageshow", function (ev) {
      state.isComposing = false;
      state.mentionReplayingUntil = 0;
      try {
        syncSessionFromLocation();
        installMentionAutoInjector();
        if (ev && ev.persisted) {
          mount();
          ensureKeepAliveObserver();
          if (!state.refreshTimer) {
            state.refreshTimer = setInterval(function () {
              if (document.visibilityState === "visible") render(false);
            }, REFRESH_MS);
          }
          if (!state.tickTimer) {
            state.tickTimer = setInterval(tickCountdowns, TICK_MS);
          }
          if (state.lockHigh && typeof startUiSyncWatch === "function") {
            startUiSyncWatch();
          }
          if (state.autoApprove && typeof startConsentAutoApprove === "function") {
            startConsentAutoApprove();
          }
        }
      } catch (e) {
        /* ignore */
      }
    });

    window.addEventListener("focus", function () {
      state.isComposing = false;
      try {
        syncSessionFromLocation();
        installMentionAutoInjector();
      } catch (e) {
        /* ignore */
      }
    });

    window.addEventListener("blur", function () {
      state.isComposing = false;
    });

    window.addEventListener("storage", function (ev) {
      if (!ev || ev.key !== STORAGE_KEY) return;
      try {
        var nextPrefs = loadPrefs();
        state.autoInjectMention = nextPrefs.autoInjectMention !== false;
        state.mentionName = normalizeMentionName(nextPrefs.mentionName);
        state.mentionScope = normalizeMentionScope(nextPrefs.mentionScope);
        syncMentionUi();
      } catch (e) {
        /* ignore */
      }
    });

    window.addEventListener("resize", clampIntoViewport);
    function cleanupLifecycle() {
      stopStallWatchdog();
      if (state.refreshTimer) {
        clearInterval(state.refreshTimer);
        state.refreshTimer = null;
      }
      if (state.tickTimer) {
        clearInterval(state.tickTimer);
        state.tickTimer = null;
      }
      if (boot) {
        clearInterval(boot);
        boot = null;
      }
      if (mo) {
        try {
          mo.disconnect();
        } catch (eMo) {
          /* ignore */
        }
        mo = null;
      }
      if (typeof stopUiSyncWatch === "function") {
        stopUiSyncWatch();
      }
      if (typeof stopConsentAutoApprove === "function") {
        stopConsentAutoApprove();
      }
      if (typeof stopMentionAutoInjector === "function") {
        stopMentionAutoInjector();
      }
      if (typeof cancelSessionDomSampling === "function") {
        cancelSessionDomSampling();
      }
      if (
        state.usageInFlightCtrl &&
        typeof state.usageInFlightCtrl.abort === "function"
      ) {
        try {
          state.usageInFlightCtrl.abort();
        } catch (eAbort) {
          /* ignore */
        }
        state.usageInFlightCtrl = null;
      }
    }
    window.addEventListener("pagehide", cleanupLifecycle);
    document.addEventListener("compositionstart", function () {
      state.isComposing = true;
    });
    document.addEventListener("compositionend", function () {
      state.isComposing = false;
    });
    document.addEventListener("compositioncancel", function () {
      state.isComposing = false;
    });
    document.addEventListener("focusout", function () {
      state.isComposing = false;
    });
    window.addEventListener("popstate", function () {
      try {
        syncSessionFromLocation();
        scheduleChatUiSync(400);
      } catch (e) {
        /* ignore */
      }
    });
    if (document.body) {
      document.body.addEventListener("click", function (ev) {
        try {
          var t = ev && ev.target;
          var seg =
            t && typeof t.closest === "function"
              ? t.closest("button.gem-segmented-button-action")
              : null;
          if (seg) scheduleChatUiSync(250);
        } catch (e) {
          /* ignore */
        }
      });
    }
    if (state.lockHigh) {
      startUiSyncWatch();
    }

    ensureKeepAliveObserver();

    var tries = 0;
    boot = setInterval(function () {
      tries++;
      if (readTokens() || tries > 20) {
        clearInterval(boot);
        boot = null;
        maybeSyncPrefOnce();
        scheduleChatUiSync(300);
        if (!state.lastOk) render(true);
      }
    }, 1500);

    try {
      initConsentAutoApprove();
    } catch (e) {
      /* 容错隔离：确认卡自动放行初始化异常不得影响额度监控与面板保活 */
    }
    try {
      syncMentionUi();
      installMentionAutoInjector();
    } catch (e) {
      /* 容错隔离：MCP 自动注入初始化异常不得影响主功能 */
    }
  }

  installNetworkHooks();
  installHistoryHooks();

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", start);
  } else {
    start();
  }
})();
