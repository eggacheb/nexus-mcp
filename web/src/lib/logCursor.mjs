const DEFAULT_MAX_LOG_LINES = 2000;

export function createLogCursorState(filter = {}) {
  return {
    sidsKey: typeof filter.sidsKey === "string" ? filter.sidsKey : "",
    q: typeof filter.q === "string" ? filter.q : "",
    level: typeof filter.level === "string" ? filter.level : "",
    afterSeq: 0,
    lines: [],
    generation: 1,
  };
}

export function resetLogCursorForFilter(prev, nextFilter = {}) {
  const sidsKey = typeof nextFilter.sidsKey === "string" ? nextFilter.sidsKey : "";
  const q = typeof nextFilter.q === "string" ? nextFilter.q : "";
  const level = typeof nextFilter.level === "string" ? nextFilter.level : "";
  return {
    sidsKey,
    q,
    level,
    afterSeq: 0,
    lines: [],
    generation: (prev?.generation ?? 0) + 1,
  };
}

export function isSameLogFilter(state, filter = {}) {
  const sidsKey = typeof filter.sidsKey === "string" ? filter.sidsKey : "";
  const q = typeof filter.q === "string" ? filter.q : "";
  const level = typeof filter.level === "string" ? filter.level : "";
  return state.sidsKey === sidsKey && state.q === q && state.level === level;
}

export function buildLogsQueryUrl(state, limit = 800) {
  const params = [`limit=${encodeURIComponent(String(limit))}`];
  if (state.sidsKey) {
    params.push(`sids=${encodeURIComponent(state.sidsKey)}`);
  }
  if (state.q) {
    params.push(`q=${encodeURIComponent(state.q)}`);
  }
  if (state.level) {
    params.push(`level=${encodeURIComponent(state.level)}`);
  }
  if (state.afterSeq > 0) {
    params.push(`afterSeq=${encodeURIComponent(String(state.afterSeq))}`);
  }
  return `/api/logs?${params.join("&")}`;
}

export function applyLogCursorResponse(
  state,
  requestGeneration,
  payload,
  maxLines = DEFAULT_MAX_LOG_LINES
) {
  if (requestGeneration !== state.generation) {
    return state;
  }
  const incoming = Array.isArray(payload?.lines) ? payload.lines : [];
  const nextSeq =
    typeof payload?.nextSeq === "number" && Number.isFinite(payload.nextSeq)
      ? Math.max(0, Math.floor(payload.nextSeq))
      : state.afterSeq;
  const cursorReset = Boolean(payload?.cursorReset);

  let nextLines;
  if (cursorReset || state.afterSeq === 0) {
    nextLines = incoming.slice(-maxLines);
  } else if (incoming.length > 0) {
    const merged = state.lines.concat(incoming);
    nextLines = merged.length > maxLines ? merged.slice(-maxLines) : merged;
  } else {
    nextLines = state.lines;
  }

  return {
    ...state,
    afterSeq: nextSeq,
    lines: nextLines,
  };
}
