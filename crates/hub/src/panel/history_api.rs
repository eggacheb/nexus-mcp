//! SQLite `history.db` 存储与磁盘日志统计、全自动生命周期即时巡检清理（`prune`）、分类清空（`clear`）与历史归档会话查询路由。

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};

use crate::config::MAX_HISTORY_RETENTION_DAYS;
use crate::history_db::{ClearCategory, HistoryStats};
use crate::log_maintenance::{LogSweepReport, clear_disk_logs_in_dir, measure_log_dir_stats};

use super::PanelDeps;
use super::guards::{panel_json, parse_write_json};
use super::history_queries_api::handle_history_sessions;

async fn compute_enriched_stats(deps: &PanelDeps) -> HistoryStats {
    let (history_days, log_days, idle_hours) = {
        let cfg = deps.config.read().await;
        (
            cfg.effective_history_retention_days(),
            cfg.effective_log_retention_days(),
            cfg.effective_auto_archive_idle_hours(),
        )
    };
    let db = Arc::clone(&deps.history_db);
    let log_dir = deps.log_dir.clone();
    tokio::task::spawn_blocking(move || {
        db.flush_sync(Duration::from_millis(80));
        let mut stats = db.storage_stats(history_days);
        stats.log_retention_days = log_days;
        stats.auto_archive_idle_hours = idle_hours;
        stats.disk_logs = measure_log_dir_stats(&log_dir);
        stats
    })
    .await
    .unwrap_or_else(|_| HistoryStats {
        retention_days: history_days,
        log_retention_days: log_days,
        auto_archive_idle_hours: idle_hours,
        ..HistoryStats::default()
    })
}

pub(super) async fn handle_history_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    if method == Method::GET && pathname == "/api/history/sessions" {
        return handle_history_sessions(deps, query).await;
    }

    if method == Method::GET && pathname == "/api/history/stats" {
        let stats = compute_enriched_stats(deps).await;
        return panel_json(
            StatusCode::OK,
            &json!({
                "stats": stats,
                "logRetentionDays": stats.log_retention_days,
                "autoArchiveIdleHours": stats.auto_archive_idle_hours,
                "diskLogs": stats.disk_logs,
            }),
        );
    }

    if method == Method::POST && pathname == "/api/history/prune" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let override_days = match body_map.get("retentionDays") {
            None | Some(Value::Null) => None,
            Some(v) => match v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&d| d <= MAX_HISTORY_RETENTION_DAYS)
            {
                Some(d) => Some(d),
                None => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": "retentionDays 必须是 0-3650 的整数" }),
                    );
                }
            },
        };

        let outcome = deps
            .service_ctrl
            .run_lifecycle_sweep_now(override_days)
            .await;
        let stats = compute_enriched_stats(deps).await;

        deps.logs.info(
            "panel.history_prune",
            &[
                ("autoArchived", json!(outcome.auto_archived_sessions)),
                ("deletedLogs", json!(outcome.sqlite.deleted_logs)),
                ("deletedToolCalls", json!(outcome.sqlite.deleted_tool_calls)),
                ("deletedJobs", json!(outcome.sqlite.deleted_jobs)),
                ("deletedSessions", json!(outcome.sqlite.deleted_sessions)),
                ("truncatedLogFiles", json!(outcome.disk.truncated_log_files)),
                ("reclaimedDiskBytes", json!(outcome.disk.reclaimed_bytes)),
            ],
        );
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "pruned": {
                    "deletedSessions": outcome.sqlite.deleted_sessions,
                    "deletedToolCalls": outcome.sqlite.deleted_tool_calls,
                    "deletedJobs": outcome.sqlite.deleted_jobs,
                    "deletedLogs": outcome.sqlite.deleted_logs,
                    "autoArchivedSessions": outcome.auto_archived_sessions,
                    "deletedLogFiles": outcome.disk.deleted_log_files,
                    "truncatedLogFiles": outcome.disk.truncated_log_files,
                    "deletedSpillFiles": outcome.disk.deleted_spill_files,
                    "reclaimedDiskBytes": outcome.disk.reclaimed_bytes,
                },
                "autoArchivedIds": outcome.auto_archived_ids,
                "disk": outcome.disk,
                "stats": stats,
            }),
        );
    }

    if method == Method::POST && pathname == "/api/history/clear" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let Some(cat_raw) = body_map.get("category").and_then(Value::as_str) else {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "category 必须是 logs、disk_logs、tool_calls、jobs、sessions、archived_sessions 或 all" }),
            );
        };
        let Some(cat) = ClearCategory::parse_str(cat_raw) else {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": format!("不支持的 category: {cat_raw}") }),
            );
        };

        let local_enabled = deps.router.is_local_enabled() && !deps.is_tenant();
        let mut active_ids = deps.sessions.live_session_ids();
        if local_enabled {
            active_ids.extend(nexus_executor::running_job_session_ids());
        }

        let db = Arc::clone(&deps.history_db);
        let logs = Arc::clone(&deps.logs);
        let tool_calls = Arc::clone(&deps.tool_calls);
        let sessions = Arc::clone(&deps.sessions);
        let router = Arc::clone(&deps.router);
        let log_dir = deps.log_dir.clone();

        let (cleared, disk_report) = tokio::task::spawn_blocking(move || {
            let cleared = db.clear_category_now(cat, &active_ids);
            let mut disk_report = LogSweepReport::default();

            match cat {
                ClearCategory::Logs => logs.clear_ring(),
                ClearCategory::DiskLogs => {
                    disk_report = clear_disk_logs_in_dir(&log_dir);
                    if local_enabled {
                        let (del_spills, spill_bytes) = router
                            .output_store()
                            .sweep_expired_spill_files(Duration::ZERO);
                        disk_report.deleted_spill_files += del_spills;
                        disk_report.reclaimed_bytes += spill_bytes;
                    }
                }
                ClearCategory::ToolCalls => tool_calls.clear_completed(),
                ClearCategory::Sessions => sessions.drop_inactive_from_memory(),
                ClearCategory::ArchivedSessions => {}
                ClearCategory::Jobs => {}
                ClearCategory::All => {
                    logs.clear_ring();
                    tool_calls.clear_completed();
                    sessions.drop_inactive_from_memory();
                    disk_report = clear_disk_logs_in_dir(&log_dir);
                    if local_enabled {
                        let (del_spills, spill_bytes) = router
                            .output_store()
                            .sweep_expired_spill_files(Duration::ZERO);
                        disk_report.deleted_spill_files += del_spills;
                        disk_report.reclaimed_bytes += spill_bytes;
                    }
                }
            }
            (cleared, disk_report)
        })
        .await
        .unwrap_or_default();

        let stats = compute_enriched_stats(deps).await;
        deps.logs
            .info("panel.history_clear", &[("category", json!(cat_raw))]);
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "cleared": cleared,
                "disk": disk_report,
                "stats": stats,
            }),
        );
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个历史存储接口: {pathname}") }),
    )
}
