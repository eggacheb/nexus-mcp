import React, { useMemo } from "react";
import { VirtualList } from "../../components/ui";
import { eventDisplay, parseLogKvSegments } from "../workspace/logParser";
import type { StructuredLogRow } from "../workspace/workspaceTypes";

export interface SessionLogsPanelProps {
  rows: StructuredLogRow[];
  viewportRef: React.RefObject<HTMLDivElement | null>;
  onScroll: React.UIEventHandler<HTMLDivElement>;
  onWheel: React.WheelEventHandler<HTMLDivElement>;
}

const SessionLogRow = React.memo(function SessionLogRow({ row }: { row: StructuredLogRow }) {
  const evt = eventDisplay(row.event);
  const lvlLower = row.level.toLowerCase();
  const segments = useMemo(() => parseLogKvSegments(row.rest), [row.rest]);

  return (
    <div className={`ws-log-line lvl-${lvlLower}`}>
      <span className="ws-log-time" title={row.fullTimestamp}>
        {row.shortTime}
      </span>
      <span>
        <span className={`ws-log-lvl is-${lvlLower}`}>{row.level}</span>
      </span>
      <span className={`ws-log-evt ${evt.cls}`} title={row.event}>
        {evt.text}
      </span>
      <span className="ws-log-msg">
        {segments.map((seg, i) =>
          seg.key ? (
            <span key={i} className="ws-kv">
              <span className="ws-kv__k">{seg.key}=</span>
              <span className={seg.valCls}>{seg.text}</span>
            </span>
          ) : (
            <React.Fragment key={i}>{seg.text}</React.Fragment>
          )
        )}
      </span>
    </div>
  );
});

const getLogRowKey = (row: StructuredLogRow) => row.key;
const renderLogRow = (row: StructuredLogRow) => <SessionLogRow row={row} />;

export const SessionLogsPanel = React.memo(function SessionLogsPanel({
  rows,
  viewportRef,
  onScroll,
  onWheel,
}: SessionLogsPanelProps) {
  if (rows.length === 0) {
    return <div className="ws-term-empty">暂无匹配的服务日志记录</div>;
  }

  return (
    <VirtualList
      fillHeight
      className="ws-log-stream"
      items={rows}
      getKey={getLogRowKey}
      renderItem={renderLogRow}
      estimateHeight={28}
      overscan={10}
      viewportRef={viewportRef}
      onScroll={onScroll}
      onWheel={onWheel}
    />
  );
});
