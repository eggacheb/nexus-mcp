/**
 * 统一公网隧道状态灯、文案与启停动作判定，供 DashboardPage 与 AccessPage 共用，
 * 语义与 crates/tray/src/status_mapper.rs 及 src-tauri/src/tray.rs 保持一致。
 */

/**
 * @param {string | undefined | null} mode
 * @returns {"none" | "relay" | "external" | "quick" | "tailscale" | "named"}
 */
export function normalizeTunnelMode(mode) {
  if (
    mode === "relay" ||
    mode === "external" ||
    mode === "quick" ||
    mode === "tailscale" ||
    mode === "named"
  ) {
    return mode;
  }
  return "none";
}

/**
 * @param {...unknown} values
 * @returns {string}
 */
function firstNonEmptyString(...values) {
  for (const val of values) {
    if (typeof val === "string") {
      const trimmed = val.trim();
      if (trimmed) return trimmed;
    }
  }
  return "";
}

/**
 * @param {any} status
 * @returns {{
 *   mode: "none" | "relay" | "external" | "quick" | "tailscale" | "named",
 *   state: string,
 *   publicUrl: string,
 *   tailscaleApprovalUrl: string,
 *   tone: "success" | "warning" | "error" | "neutral",
 *   label: string,
 *   shortLabel: string,
 *   running: boolean,
 *   canToggle: boolean,
 *   nextAction: "start" | "stop",
 *   toggleLabel: "启动隧道" | "停止隧道",
 * }}
 */
export function deriveTunnelView(status) {
  const tunnel = status?.tunnel;
  const mode = normalizeTunnelMode(tunnel?.mode);
  const rawState = typeof tunnel?.state === "string" ? tunnel.state : "";
  const autoRestarting = Boolean(tunnel?.process?.autoRestarting);
  const processExplicitlyStopped =
    mode !== "none" &&
    tunnel?.process?.running === false &&
    !autoRestarting &&
    (rawState === "up" || rawState === "connecting");
  const state = processExplicitlyStopped ? "down" : rawState;
  const publicUrl =
    mode === "relay"
      ? firstNonEmptyString(tunnel?.publicUrl, tunnel?.url, status?.relay?.spaceUrl)
      : firstNonEmptyString(status?.publicUrl, tunnel?.publicUrl, tunnel?.url);
  const rawLabel = processExplicitlyStopped
    ? ""
    : typeof tunnel?.label === "string"
      ? tunnel.label.trim()
      : "";

  const ready = state === "up";
  const connecting = state === "connecting";
  const unavailable = state === "unavailable";
  const unconfigured = state === "unconfigured";
  const down = state === "down";

  const rawApprovalUrl =
    typeof tunnel?.tailscale?.approvalUrl === "string"
      ? tunnel.tailscale.approvalUrl.trim()
      : "";
  const tailscaleApprovalUrl =
    mode === "tailscale" &&
    rawApprovalUrl.startsWith("https://login.tailscale.com/")
      ? rawApprovalUrl
      : "";
  const tailscalePendingApproval = Boolean(tailscaleApprovalUrl);

  /** @type {"success" | "warning" | "error" | "neutral"} */
  let tone = "neutral";
  if (mode !== "none") {
    if (ready) tone = "success";
    else if (connecting || unavailable || unconfigured) tone = "warning";
    else if (down) tone = "error";
  }

  const fallbackLabel =
    mode === "none"
      ? publicUrl
        ? "外部入口"
        : "未启用"
      : mode === "relay"
        ? ready
          ? "已连接"
          : connecting
            ? "连接中"
            : unconfigured
              ? "待登录"
              : "已断开"
      : mode === "external"
        ? ready
          ? "外部反代"
          : "待填入口"
        : ready
          ? "已连通"
          : connecting
            ? "连接中"
            : unavailable
              ? "不可用"
              : down
                ? "离线"
                : "未启用";

  const label = rawLabel || fallbackLabel;
  const shortLabel =
    rawLabel && rawLabel.length <= 14
      ? rawLabel
      : mode === "relay"
        ? ready
          ? "已连接"
          : connecting
            ? "连接中"
            : unconfigured
              ? "待登录"
              : "已断开"
      : mode === "external"
        ? ready
          ? "外部反代"
          : "待填入口"
        : ready
          ? "已连通"
          : connecting
            ? "连接中"
            : unavailable
              ? "不可用"
              : down
                ? "已停止"
                : "待就绪";

  let running;
  if (tailscalePendingApproval) {
    running = false;
  } else if (mode === "external") {
    running = ready;
  } else if (autoRestarting) {
    running = true;
  } else if (typeof tunnel?.process?.running === "boolean") {
    running = tunnel.process.running;
  } else {
    running = ready || connecting;
  }

  const canToggle =
    mode !== "none" && mode !== "relay" && mode !== "external" && !unconfigured;
  /** @type {"start" | "stop"} */
  const nextAction = running ? "stop" : "start";
  /** @type {"启动隧道" | "停止隧道"} */
  const toggleLabel = running ? "停止隧道" : "启动隧道";

  return {
    mode,
    state,
    publicUrl,
    tailscaleApprovalUrl,
    tone,
    label,
    shortLabel,
    running,
    canToggle,
    nextAction,
    toggleLabel,
  };
}
