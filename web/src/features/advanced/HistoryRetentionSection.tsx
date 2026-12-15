import { useCallback, useEffect, useState } from "react";
import {
  clearHistoryCategory,
  fetchHistoryStats,
  formatByteSize,
  formatRelativeTime,
  pruneHistory,
  type HistoryClearCategory,
  type HistoryStatsData,
} from "../../lib/api";
import { IconDatabase, IconRefresh, IconTrash } from "../../components/Icons";
import {
  Button,
  Card,
  CardHead,
  ConfirmDialog,
  Segmented,
  SettingRow,
  useToast,
} from "../../components/ui";

const RETENTION_PRESETS: { value: string; label: string }[] = [
  { value: "3", label: "3 天" },
  { value: "7", label: "7 天（默认）" },
  { value: "14", label: "14 天" },
  { value: "30", label: "30 天" },
  { value: "0", label: "手动清理" },
];

const CLEAR_LABELS: Record<HistoryClearCategory, string> = {
  logs: "全部运行日志",
  tool_calls: "已完成的历史工具调用",
  jobs: "已结束的历史后台任务",
  sessions: "已结束的历史会话与子代理",
  all: "全部持久化历史数据（保留活跃连接）",
};

export function HistoryRetentionSection({
  retentionDays,
  onChangeRetentionDays,
  onAfterHistoryMutate,
}: {
  retentionDays: number;
  onChangeRetentionDays: (days: number) => void;
  onAfterHistoryMutate?: () => void;
}) {
  const toast = useToast();
  const [stats, setStats] = useState<HistoryStatsData | null>(null);
  const [loadingStats, setLoadingStats] = useState(false);
  const [pruning, setPruning] = useState(false);
  const [pendingClear, setPendingClear] = useState<HistoryClearCategory | null>(null);

  const loadStats = useCallback(async () => {
    setLoadingStats(true);
    try {
      const res = await fetchHistoryStats();
      setStats(res.stats);
    } catch {
      // ignore if endpoint not yet hot-swapped
    } finally {
      setLoadingStats(false);
    }
  }, []);

  useEffect(() => {
    void loadStats();
  }, [loadStats]);

  const handlePruneNow = async () => {
    const effDays = retentionDays > 0 ? retentionDays : 7;
    setPruning(true);
    try {
      const res = await pruneHistory(effDays);
      setStats(res.stats);
      const total =
        res.pruned.deletedLogs +
        res.pruned.deletedToolCalls +
        res.pruned.deletedJobs +
        res.pruned.deletedSessions;
      toast(
        total > 0
          ? `已清理 ${effDays} 天前的过期记录共 ${total} 条，并完成空间回收`
          : `没有超过 ${effDays} 天的过期历史记录`,
        "success"
      );
      onAfterHistoryMutate?.();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setPruning(false);
    }
  };

  const handleConfirmClear = async () => {
    if (!pendingClear) return;
    const cat = pendingClear;
    setPendingClear(null);
    setPruning(true);
    try {
      const res = await clearHistoryCategory(cat);
      setStats(res.stats);
      toast(`已清空${CLEAR_LABELS[cat]}`, "success");
      onAfterHistoryMutate?.();
    } catch (err) {
      toast((err as Error).message, "error");
    } finally {
      setPruning(false);
    }
  };

  const compressionPct =
    stats && stats.uncompressedPayloadBytes > 0
      ? Math.max(
          0,
          Math.round((stats.savedBytes / stats.uncompressedPayloadBytes) * 100)
        )
      : 0;

  const presetVal = ["0", "3", "7", "14", "30"].includes(String(retentionDays))
    ? String(retentionDays)
    : "7";

  return (
    <Card>
      <CardHead
        title="历史存储与自动清理 (纯 JSON 配置 + SQLite 按需压缩)"
        meta="config.json / oauth-store.json 保持纯 JSON；会话、子代理、工具调用、后台任务与日志统一写入 history.db"
        trailing={
          <div className="nx-row" style={{ gap: 6 }}>
            <Button
              size="xs"
              variant="tonal"
              disabled={pruning}
              onClick={() => void handlePruneNow()}
            >
              <IconDatabase size={13} />
              {pruning
                ? "清理中…"
                : `立即清理 ${retentionDays > 0 ? retentionDays : 7} 天前数据`}
            </Button>
            <Button
              size="xs"
              variant="ghost"
              disabled={loadingStats}
              onClick={() => void loadStats()}
            >
              <IconRefresh size={13} className={loadingStats ? "is-spinning" : ""} />
              刷新统计
            </Button>
          </div>
        }
      />

      <div className="st-setting-list">
        <SettingRow
          title="历史记录自动清理周期"
          desc="启动及每 6 小时自动回收超期历史记录并触发 SQLite INCREMENTAL 空间整理（默认 7 天）"
        >
          <Segmented
            size="sm"
            value={presetVal}
            options={RETENTION_PRESETS}
            onChange={(val) => onChangeRetentionDays(Number(val))}
          />
        </SettingRow>

        {stats && (
          <div className="hist-stats-grid">
            <div className="hist-stat-box">
              <span className="hist-stat-box__k">SQLite 磁盘占用 (WAL)</span>
              <span className="hist-stat-box__v">
                {formatByteSize(stats.totalBytes)}
              </span>
              <span className="hist-stat-box__sub">
                主库 {formatByteSize(stats.dbBytes)} · WAL {formatByteSize(stats.walBytes)}
              </span>
            </div>

            <div className="hist-stat-box">
              <span className="hist-stat-box__k">Zlib 按需压缩节省</span>
              <span className="hist-stat-box__v">
                {formatByteSize(stats.savedBytes)}
                {compressionPct > 0 ? ` (${compressionPct}%)` : ""}
              </span>
              <span className="hist-stat-box__sub">
                原始净荷 {formatByteSize(stats.uncompressedPayloadBytes)} · ≥1 KiB 自动压缩
              </span>
            </div>

            <div className="hist-stat-box">
              <span className="hist-stat-box__k">会话与工具调用</span>
              <span className="hist-stat-box__v">
                {stats.sessionsCount} 会话 · {stats.toolCallsCount} 调用
              </span>
              <span className="hist-stat-box__sub">
                重启与热更新后完整保留子代理与调用轨迹
              </span>
            </div>

            <div className="hist-stat-box">
              <span className="hist-stat-box__k">后台进程与运行日志</span>
              <span className="hist-stat-box__v">
                {stats.jobsCount} 任务 · {stats.logsCount} 日志
              </span>
              <span className="hist-stat-box__sub">
                {stats.oldestTsMs
                  ? `最早记录于 ${formatRelativeTime(stats.oldestTsMs)}`
                  : "当前暂无历史记录"}
              </span>
            </div>
          </div>
        )}

        <SettingRow
          title="按分类手动清空历史"
          desc="立即删除对应分类的已结束记录并回收 SQLite 页空间（不影响当前活跃连接与运行中任务）"
        >
          <div className="nx-row" style={{ gap: 6, flexWrap: "wrap" }}>
            <Button size="xs" onClick={() => setPendingClear("logs")}>
              清日志
            </Button>
            <Button size="xs" onClick={() => setPendingClear("tool_calls")}>
              清工具历史
            </Button>
            <Button size="xs" onClick={() => setPendingClear("jobs")}>
              清后台任务历史
            </Button>
            <Button size="xs" onClick={() => setPendingClear("sessions")}>
              清历史会话
            </Button>
            <Button
              size="xs"
              variant="ghost"
              className="vgo-btn--hover-danger"
              onClick={() => setPendingClear("all")}
            >
              <IconTrash size={13} />
              清空全部历史
            </Button>
          </div>
        </SettingRow>
      </div>

      <ConfirmDialog
        open={pendingClear !== null}
        title="确认清空历史记录"
        message={
          pendingClear
            ? `确认立即清空「${CLEAR_LABELS[pendingClear]}」并回收磁盘空间？此操作不可撤销。`
            : ""
        }
        confirmLabel="确认清空"
        danger
        onConfirm={() => void handleConfirmClear()}
        onCancel={() => setPendingClear(null)}
      />
    </Card>
  );
}
