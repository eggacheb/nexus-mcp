//! SQLite `history.db` 存储与压缩统计、按保留天数立即清理与分类清空接口。

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::{Value, json};

use crate::history_db::ClearCategory;

use super::PanelDeps;
use super::guards::{panel_json, parse_write_json};

pub(super) async fn handle_history_route(
    deps: &Arc<PanelDeps>,
    method: Method,
    pathname: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    if method == Method::GET && pathname == "/api/history/stats" {
        let retention_days = deps.config.read().await.history_retention_days;
        deps.history_db.flush_sync(Duration::from_millis(80));
        let stats = deps.history_db.storage_stats(retention_days);
        return panel_json(StatusCode::OK, &json!({ "stats": stats }));
    }

    if method == Method::POST && pathname == "/api/history/prune" {
        let body_map = match parse_write_json(headers, body, deps.panel_port).await {
            Ok(m) => m,
            Err(r) => return r,
        };
        let cfg_days = deps.config.read().await.history_retention_days;
        let effective_days = match body_map.get("retentionDays") {
            None | Some(Value::Null) => cfg_days,
            Some(v) => match v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&d| d <= 365)
            {
                Some(d) => d,
                None => {
                    return panel_json(
                        StatusCode::BAD_REQUEST,
                        &json!({ "error": "retentionDays 必须是 0-365 的整数" }),
                    );
                }
            },
        };
        let pruned = deps.history_db.sweep_retention_now(effective_days);
        deps.sessions.sync_retention_cutoff(effective_days);
        let stats = deps.history_db.storage_stats(cfg_days);
        deps.logs.info(
            "panel.history_prune",
            &[
                ("days", json!(effective_days)),
                ("deletedLogs", json!(pruned.deleted_logs)),
                ("deletedToolCalls", json!(pruned.deleted_tool_calls)),
                ("deletedJobs", json!(pruned.deleted_jobs)),
                ("deletedSessions", json!(pruned.deleted_sessions)),
            ],
        );
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "pruned": pruned,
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
                &json!({ "error": "category 必须是 logs、tool_calls、jobs、sessions 或 all" }),
            );
        };
        let Some(cat) = ClearCategory::parse_str(cat_raw) else {
            return panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": format!("不支持的 category: {cat_raw}") }),
            );
        };

        let cleared = deps.history_db.clear_category_now(cat);
        match cat {
            ClearCategory::Logs => deps.logs.clear_ring(),
            ClearCategory::ToolCalls => deps.tool_calls.clear_completed(),
            ClearCategory::Sessions => deps.sessions.drop_inactive_from_memory(),
            ClearCategory::All => {
                deps.logs.clear_ring();
                deps.tool_calls.clear_completed();
                deps.sessions.drop_inactive_from_memory();
            }
            ClearCategory::Jobs => {}
        }

        let cfg_days = deps.config.read().await.history_retention_days;
        let stats = deps.history_db.storage_stats(cfg_days);
        deps.logs.info(
            "panel.history_clear",
            &[("category", json!(cat_raw))],
        );
        return panel_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "cleared": cleared,
                "stats": stats,
            }),
        );
    }

    panel_json(
        StatusCode::NOT_FOUND,
        &json!({ "error": format!("没有这个历史存储接口: {pathname}") }),
    )
}
