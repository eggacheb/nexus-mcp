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
