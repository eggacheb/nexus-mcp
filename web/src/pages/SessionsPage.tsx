import { useCallback, useEffect, useMemo, useState } from "react";
import { apiDelete, apiGet, apiPost, formatRelativeTime, sessionLastSeenMs } from "../lib/api";
import type { SessionItem, TargetItem, TargetsResponse } from "../lib/api";
import { formatPath } from "../lib/path";
import { IconRefresh, IconSessions, IconTrash } from "../components/Icons";
import {
  Badge,
  BrandBadge,
  Button,
  Card,
  CardHead,
  EmptyState,
  Segmented,
  Select,
  StatusIndicator,
  useToast,
} from "../components/ui";

type FilterMode = "all" | "active";

export function SessionsPage({ onCountChange }: { onCountChange?: (active: number) => void }) {
  const toast = useToast();
  const [sessions, setSessions] = useState<SessionItem[]>([]);
  const [targets, setTargets] = useState<TargetItem[]>([]);
  const [filter, setFilter] = useState<FilterMode>("all");

  const load = useCallback(async () => {
    try {
      const [sRes, tRes] = await Promise.all([
        apiGet<{ sessions: SessionItem[] }>("/api/sessions"),
        apiGet<TargetsResponse>("/api/targets"),
      ]);
      const list = sRes.sessions ?? [];
      setSessions(list);
      setTargets((tRes.targets ?? []).map((t) => ({ ...t, path: formatPath(t.path) })));
      onCountChange?.(list.filter((s) => s.active).length);
    } catch (err) {
      toast((err as Error).message, "error");
    }
  }, [onCountChange, toast]);

  useEffect(() => { void load(); }, [load]);

  const handleBind = async (sid: string, targetId: string | null) => {
    try {
      const res = await apiPost<{ sessions: SessionItem[] }>(
        `/api/sessions/${encodeURIComponent(sid)}/target`,
        { targetId },
      );
      setSessions(res.sessions ?? []);
      toast(targetId ? `已绑定到 ${targetId}` : "已切回默认根目录", "success");
    } catch (err) {
      toast((err as Error).message, "error");
    }
  };

  const handleTerminate = async (sid: string) => {
    try {
      const res = await apiDelete<{ sessions: SessionItem[] }>(`/api/sessions/${encodeURIComponent(sid)}`);
      setSessions(res.sessions ?? []);
      onCountChange?.((res.sessions ?? []).filter((s) => s.active).length);
      toast("已断开会话", "success");
    } catch (err) {
      toast((err as Error).message, "error");
    }
  };

  const handlePrune = async () => {
    try {
      const res = await apiPost<{ pruned: number; sessions: SessionItem[] }>("/api/sessions/prune");
      setSessions(res.sessions ?? []);
      onCountChange?.((res.sessions ?? []).filter((s) => s.active).length);
      toast(`已清理 ${res.pruned ?? 0} 个休眠会话`, "success");
    } catch (err) {
      toast((err as Error).message, "error");
    }
  };

  const targetOptions = useMemo(
    () => [
      { value: "", label: "默认根目录" },
      ...targets.map((t) => ({
        value: t.id,
        label: t.label ? `${t.label} (${t.id})` : t.id,
        hint: formatPath(t.path),
      })),
    ],
    [targets],
  );

  const visible = filter === "active" ? sessions.filter((s) => s.active) : sessions;
  const activeCount = sessions.filter((s) => s.active).length;

  return (
    <div className="vgo-container win-view-in">
      <Card>
        <CardHead
          icon={<IconSessions size={18} />}
          accent="var(--rail-violet)"
          title="AI 会话"
          badge={<Badge tone="brand">{activeCount} 活跃 / {sessions.length} 总计</Badge>}
          trailing={
            <>
              <Segmented
                size="sm"
                value={filter}
                options={[
                  { value: "all", label: "全部" },
                  { value: "active", label: "仅活跃" },
                ]}
                onChange={setFilter}
              />
              <Button size="sm" variant="tonal" onClick={handlePrune}>清理休眠</Button>
              <Button size="sm" onClick={load}><IconRefresh size={14} />刷新</Button>
            </>
          }
        />

        {visible.length === 0 ? (
          <EmptyState
            icon={<IconSessions size={22} />}
            title={filter === "active" ? "当前无活跃会话" : "暂无会话连接"}
          />
        ) : (
          <div className="vgo-list">
            {visible.map((s) => (
              <div key={s.sessionId} className="vgo-list-row">
                <div className="nx-stack" style={{ gap: 4 }}>
                  <div className="nx-row">
                    <StatusIndicator tone={s.active ? "success" : "neutral"} label={s.active ? "活跃" : "休眠"} />
                    <span className="nx-mono nx-strong">
                      {s.sessionId.length > 18 ? `${s.sessionId.slice(0, 8)}…${s.sessionId.slice(-6)}` : s.sessionId}
                    </span>
                    <BrandBadge name={s.clientName} />
                  </div>
                  <div className="nx-muted">最近活跃 {formatRelativeTime(sessionLastSeenMs(s))}</div>
                </div>
                <div className="nx-row">
                  <Select
                    size="sm"
                    minWidth={200}
                    value={s.targetId ?? ""}
                    options={targetOptions}
                    onChange={(next) => void handleBind(s.sessionId, next || null)}
                  />
                  <Button size="sm" variant="danger" onClick={() => handleTerminate(s.sessionId)}>
                    <IconTrash size={14} />
                    断开
                  </Button>
                </div>
              </div>
            ))}
          </div>
        )}
      </Card>
    </div>
  );
}
