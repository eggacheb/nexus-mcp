export interface LogFilterSpec {
  sidsKey?: string;
  q?: string;
  level?: string;
}

export interface LogCursorState {
  sidsKey: string;
  q: string;
  level: string;
  afterSeq: number;
  lines: string[];
  generation: number;
}

export interface LogsApiPayload {
  lines?: string[];
  nextSeq?: number;
  cursorReset?: boolean;
}

export function createLogCursorState(filter?: LogFilterSpec): LogCursorState;
export function resetLogCursorForFilter(
  prev: LogCursorState,
  nextFilter?: LogFilterSpec
): LogCursorState;
export function isSameLogFilter(
  state: LogCursorState,
  filter?: LogFilterSpec
): boolean;
export function buildLogsQueryUrl(state: LogCursorState, limit?: number): string;
export function applyLogCursorResponse(
  state: LogCursorState,
  requestGeneration: number,
  payload: LogsApiPayload,
  maxLines?: number
): LogCursorState;
