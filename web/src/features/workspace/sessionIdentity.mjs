/**
 * 仅人工或显式 target_bind 写入的非空 webTitle 才视为显式身份；
 * Channel A 自动标题（webTitleAuto === true）不算显式身份。
 */
export function hasExplicitWebTitle(s) {
  return !s?.webTitleAuto && Boolean(s?.webTitle?.trim());
}

export function isExplicitSubagentItem(s) {
  if (s?.isSubagent === false) return false;
  if (s?.isSubagent === true) return true;
  if (hasExplicitWebTitle(s) || s?.webChatId?.trim()) return false;
  return Boolean(s?.parentSessionId?.trim() || s?.agentRole?.trim());
}

export function hasSessionIdentity(s, customTitle, isPinned) {
  return (
    !isExplicitSubagentItem(s) &&
    Boolean(
      s?.webUrl?.trim() ||
        s?.webChatId?.trim() ||
        hasExplicitWebTitle(s) ||
        customTitle?.trim() ||
        isPinned
    )
  );
}

/**
 * 识别尚未发起任何真实工具调用、且不具备任何身份元数据/工作目标/置顶/归档状态的传输握手空连接（如 initialize + tools/list 探测）。
 */
export function isEmptyTransportProbe(s) {
  if (!s || isExplicitSubagentItem(s) || s.status === "archived" || Boolean(s.pinned)) {
    return false;
  }
  if (
    s.webUrl?.trim() ||
    s.webChatId?.trim() ||
    s.webTitle?.trim() ||
    (typeof s.targetId === "string" ? s.targetId.trim() : s.targetId)
  ) {
    return false;
  }
  const exactCalls = Math.max(s.toolCallCount ?? 0, s.exactToolCallCount ?? 0);
  return exactCalls === 0 && (s.runningCalls ?? 0) === 0;
}

export function pickClusterMetaSources(nonExplicitMainSessions) {
  const reversedMain = [...nonExplicitMainSessions].reverse();
  const linkSource = reversedMain.find((c) => Boolean(c.webUrl?.trim() || c.webChatId?.trim()));
  const titleSource =
    reversedMain.find(hasExplicitWebTitle) ?? reversedMain.find((c) => Boolean(c.webTitle?.trim()));
  const webProvider =
    linkSource?.webProvider ??
    titleSource?.webProvider ??
    reversedMain.find((c) => Boolean(c.webProvider))?.webProvider;
  return { linkSource, titleSource, webProvider };
}
