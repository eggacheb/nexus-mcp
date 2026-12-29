//! 历史归档中心查询接口：`GET /api/history/sessions`（簇闭合 + 实时态合并 + 脱敏防盲注）与升级版 `GET /api/tool-calls`（按会话直取 / 全局游标分页 + 3 级归属）。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use axum::response::Response;
use serde_json::{Map, Value, json};

use crate::history_db::{
    GlobalToolCallsQuery, HistorySessionCounts, HistorySessionItem, HistorySessionQuery,
    HistorySessionStateFilter, category_matches_tool, is_subagent_meta,
};
use crate::log_store::redact_with_secrets;
use crate::sessions::SessionSummary;
use crate::tool_calls::{
    DEFAULT_TOOL_CALL_LIMIT, MAX_TOOL_CALL_QUERY_LIMIT, ToolCallRecord, ToolCallSource,
    ToolCallStatus,
};

use super::guards::{get_query_param, panel_json, parse_query_params};
use super::{PanelDeps, collect_effective_secrets};

const ADJACENT_CLUSTER_WINDOW_MS: u64 = 30 * 60 * 1_000;

fn is_truthy_flag(raw: Option<&str>) -> bool {
    matches!(raw.map(str::trim), Some("1" | "true" | "TRUE" | "yes" | "on"))
}

fn collect_csv_param(params: &[(String, String)], keys: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in params {
        if keys.contains(&k.as_str()) {
            for part in v.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                if !out.iter().any(|x| x == part) {
                    out.push(part.to_string());
                }
            }
        }
    }
    out
}

fn parse_capped_limit(
    params: &[(String, String)],
    default_val: usize,
    max_cap: usize,
) -> Result<usize, Response> {
    match get_query_param(params, "limit").map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(default_val),
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) if n >= 1 => Ok(n.min(max_cap)),
            _ => Err(panel_json(
                StatusCode::BAD_REQUEST,
                &json!({ "error": format!("limit 必须是正整数，收到：{raw}") }),
            )),
        },
    }
}

struct EnrichedHistorySession {
    session_id: String,
    bucket: HistorySessionStateFilter,
    created_at: u64,
    last_seen: u64,
    pinned: bool,
    is_subagent: bool,
    has_identity: bool,
    raw_target_id: Option<String>,
    raw_web_chat_id: Option<String>,
    raw_web_url: Option<String>,
    raw_parent_sid: Option<String>,
    redacted_haystack: String,
    json_obj: Value,
}

fn enrich_history_item(
    item: HistorySessionItem,
    live_active_sids: &HashSet<String>,
    live_map: &HashMap<String, SessionSummary>,
    running_calls_map: &HashMap<String, u64>,
    secrets: &[String],
) -> EnrichedHistorySession {
    let row = item.row;
    let live = live_map.get(&row.session_id);
    let is_active = row.status != "archived"
        && (live_active_sids.contains(&row.session_id) || row.status == "active");
    let status_str = if is_active { "active".to_string() } else { row.status };
    let bucket = if is_active {
        HistorySessionStateFilter::Active
    } else if status_str == "archived" {
        HistorySessionStateFilter::Archived
    } else {
        HistorySessionStateFilter::Ended
    };
    let last_seen = live.map(|l| l.last_seen.max(row.last_seen)).unwrap_or(row.last_seen);
    let pinned = live.map(|l| l.pinned).unwrap_or(row.pinned);
    let total_tc = live
        .map(|l| l.tool_call_count.max(row.tool_call_count))
        .unwrap_or(row.tool_call_count)
        .max(item.exact_tool_call_count);
    let running_calls = running_calls_map.get(&row.session_id).copied().unwrap_or(0);
    let meta = live.map(|l| l.meta.clone()).unwrap_or(row.meta);
    let target_id = live.and_then(|l| l.target_id.clone()).or(row.target_id);
    let client_name = live.and_then(|l| l.client_name.clone()).or(row.client_name);
    let is_subagent = is_subagent_meta(&meta);

    let mut obj = Map::with_capacity(22);
    for (k, v) in [
        ("sessionId", json!(row.session_id)),
        ("active", json!(is_active)),
        ("runningCalls", json!(running_calls)),
        ("createdAt", json!(row.created_at)),
        ("lastSeen", json!(last_seen)),
        ("toolCallCount", json!(total_tc)),
        ("exactToolCallCount", json!(item.exact_tool_call_count)),
        ("errorCount", json!(item.error_count)),
        ("firstToolCallAt", json!(item.first_tool_call_at)),
        ("lastToolCallAt", json!(item.last_tool_call_at)),
        ("status", json!(status_str)),
        ("archivedAt", json!(row.archived_at)),
        ("pinned", json!(pinned)),
    ] {
        obj.insert(k.into(), v);
    }
    if let Some(ref p) = meta.web_provider {
        obj.insert("webProvider".into(), json!(p));
    }
    if let Some(sub) = meta.is_subagent {
        obj.insert("isSubagent".into(), json!(sub));
    }
    if let Some(auto_title) = meta.web_title_auto {
        obj.insert("webTitleAuto".into(), json!(auto_title));
    }

    let mut hay = redact_with_secrets(&row.session_id, secrets).to_lowercase();
    for (key, val) in [
        ("targetId", target_id.as_deref()),
        ("clientName", client_name.as_deref()),
        ("webChatId", meta.web_chat_id.as_deref()),
        ("webUrl", meta.web_url.as_deref()),
        ("webTitle", meta.web_title.as_deref()),
        ("agentRole", meta.agent_role.as_deref()),
        ("parentSessionId", meta.parent_session_id.as_deref()),
    ] {
        if let Some(raw) = val {
            let red = redact_with_secrets(raw, secrets);
            hay.push('\n');
            hay.push_str(&red.to_lowercase());
            obj.insert(key.into(), json!(red));
        }
    }

    let has_identity = pinned
        || meta.web_chat_id.as_deref().is_some_and(|s| !s.trim().is_empty())
        || meta.web_url.as_deref().is_some_and(|s| !s.trim().is_empty())
        || crate::history_db::has_explicit_web_title(&meta);

    EnrichedHistorySession {
        session_id: row.session_id, bucket, created_at: row.created_at, last_seen,
        pinned, is_subagent, has_identity, raw_target_id: target_id,
        raw_web_chat_id: meta.web_chat_id, raw_web_url: meta.web_url,
        raw_parent_sid: meta.parent_session_id, redacted_haystack: hay,
        json_obj: Value::Object(obj),
    }
}

fn pid_matches_sid(pid: &str, sid: &str) -> bool {
    let p = pid.trim();
    !p.is_empty()
        && (p == sid
            || (p.chars().count() >= 8
                && sid.chars().count() >= 8
                && (sid.starts_with(p) || (p.chars().count() == 8 && sid.chars().take(8).eq(p.chars())))))
}

fn are_cluster_neighbors(a: &EnrichedHistorySession, b: &EnrichedHistorySession) -> bool {
    if a.raw_parent_sid.as_deref().is_some_and(|p| pid_matches_sid(p, &b.session_id))
        || b.raw_parent_sid.as_deref().is_some_and(|p| pid_matches_sid(p, &a.session_id))
        || a.raw_parent_sid.as_deref().filter(|p| !p.trim().is_empty()).is_some_and(|p| Some(p) == b.raw_parent_sid.as_deref())
        || a.raw_web_chat_id.as_deref().filter(|c| !c.is_empty()).is_some_and(|c| Some(c) == b.raw_web_chat_id.as_deref())
        || a.raw_web_url.as_deref().filter(|u| !u.is_empty()).is_some_and(|u| Some(u) == b.raw_web_url.as_deref())
    {
        return true;
    }
    let same_arch = (a.bucket == HistorySessionStateFilter::Archived)
        == (b.bucket == HistorySessionStateFilter::Archived);
    let a_tid = a.raw_target_id.as_deref().filter(|s| !s.is_empty() && *s != "__default__");
    let b_tid = b.raw_target_id.as_deref().filter(|s| !s.is_empty() && *s != "__default__");
    if !same_arch || a_tid != b_tid {
        return false;
    }
    let win = if a_tid.is_none() { 10 * 60 * 1_000 } else { ADJACENT_CLUSTER_WINDOW_MS };
    let unparented_sub_pair = (a.is_subagent && !b.is_subagent && a.raw_parent_sid.is_none())
        || (b.is_subagent && !a.is_subagent && b.raw_parent_sid.is_none());
    let adj_main_pair = !a.is_subagent && !b.is_subagent && !(a.has_identity && b.has_identity);
    (unparented_sub_pair || adj_main_pair)
        && a.created_at <= b.last_seen.max(b.created_at).saturating_add(win)
        && b.created_at <= a.last_seen.max(a.created_at).saturating_add(win)
}

fn expand_cluster_sids(
    items: &[EnrichedHistorySession],
    mut keep: HashSet<String>,
) -> HashSet<String> {
    while !keep.is_empty() {
        let mut added = false;
        for cand in items {
            if !keep.contains(&cand.session_id)
                && items
                    .iter()
                    .any(|k| keep.contains(&k.session_id) && are_cluster_neighbors(k, cand))
                && keep.insert(cand.session_id.clone())
            {
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    keep
}

fn tally_counts<'a>(
    iter: impl IntoIterator<Item = &'a EnrichedHistorySession>,
) -> HistorySessionCounts {
    let mut counts = HistorySessionCounts::default();
    for e in iter {
        counts.total += 1;
        match e.bucket {
            HistorySessionStateFilter::Archived => counts.archived += 1,
            HistorySessionStateFilter::Ended => counts.ended += 1,
            HistorySessionStateFilter::Active => counts.active += 1,
            HistorySessionStateFilter::All => {}
        }
        if e.is_subagent {
            counts.subagents += 1;
        }
        if e.pinned {
            counts.pinned += 1;
        }
    }
    counts
}

pub(super) async fn handle_history_sessions(
    deps: &Arc<PanelDeps>,
    query: Option<&str>,
) -> Response {
    let params = parse_query_params(query);
    let state_filter = match get_query_param(&params, "state").map(str::trim).filter(|s| !s.is_empty()) {
        None => HistorySessionStateFilter::All,
        Some(raw) => match HistorySessionStateFilter::parse_str(raw) {
            Some(st) => st,
            None => {
                return panel_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("不支持的 state 参数: {raw}（支持 all/archived/ended/active）") }),
                );
            }
        },
    };
    let limit = match parse_capped_limit(&params, 400, 1_500) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let pinned_only = is_truthy_flag(get_query_param(&params, "pinned"));
    let q = get_query_param(&params, "q").map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let target_id = get_query_param(&params, "targetId")
        .or_else(|| get_query_param(&params, "target_id"))
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        .map(String::from);

    let secrets = {
        let cfg = deps.config.read().await;
        collect_effective_secrets(&cfg, &deps.logs)
    };
    let needle = q.as_deref().map(|s| s.to_lowercase());
    let q_probes_secret = match (q.as_deref(), needle.as_deref()) {
        (Some(raw_q), Some(n)) => {
            (n.len() >= 4 && secrets.iter().any(|sec| !sec.is_empty() && sec.to_lowercase().contains(n)))
                || redact_with_secrets(raw_q, &secrets) != raw_q
        }
        _ => false,
    };

    deps.history_db.flush_sync(Duration::from_millis(50));
    let live_active_sids = deps.sessions.live_session_ids();
    let live_map: HashMap<String, SessionSummary> = deps
        .sessions
        .list_sessions()
        .into_iter()
        .map(|s| (s.session_id.clone(), s))
        .collect();
    let running_calls_map = deps.tool_calls.running_counts_by_session();

    let result = deps.history_db.query_history_sessions(&HistorySessionQuery {
        q: if q_probes_secret { None } else { q },
        target_id,
        state: if q_probes_secret { HistorySessionStateFilter::All } else { state_filter },
        pinned_only: if q_probes_secret { false } else { pinned_only },
        limit: if q_probes_secret { 1_500 } else { limit },
        live_active_sids: live_active_sids.clone(),
    });
    let mut list: Vec<EnrichedHistorySession> = result
        .sessions
        .into_iter()
        .map(|it| enrich_history_item(it, &live_active_sids, &live_map, &running_calls_map, &secrets))
        .collect();
    let mut counts = result.counts;
    if let Some(ref n) = needle {
        let matched_all: HashSet<String> = list
            .iter()
            .filter(|e| e.redacted_haystack.contains(n.as_str()))
            .map(|e| e.session_id.clone())
            .collect();
        let seeds: HashSet<String> = if q_probes_secret {
            list.iter()
                .filter(|e| {
                    matched_all.contains(&e.session_id)
                        && (!pinned_only || e.pinned)
                        && (state_filter == HistorySessionStateFilter::All || e.bucket == state_filter)
                })
                .take(limit)
                .map(|e| e.session_id.clone())
                .collect()
        } else {
            matched_all.clone()
        };
        let keep = expand_cluster_sids(&list, seeds);
        if q_probes_secret || keep.len() < list.len() {
            let all_matched_cluster = expand_cluster_sids(&list, matched_all);
            counts = tally_counts(list.iter().filter(|e| all_matched_cluster.contains(&e.session_id)));
            list.retain(|e| keep.contains(&e.session_id));
        }
    }

    let sessions_json: Vec<Value> = list.into_iter().map(|e| e.json_obj).collect();
    panel_json(StatusCode::OK, &json!({ "sessions": sessions_json, "counts": counts }))
}

fn recover_call_seq(rec: &ToolCallRecord) -> Option<u64> {
    rec.seq.or_else(|| rec.id.strip_prefix("tc-").and_then(|s| s.parse::<u64>().ok()))
}

fn redact_record_attribution(rec: &mut ToolCallRecord, secrets: &[String]) {
    if let Some(ref mut attr) = rec.attribution {
        attr.parent_session_id = attr.parent_session_id.take().map(|s| redact_with_secrets(&s, secrets));
        attr.orchestrator_sid = attr.orchestrator_sid.take().map(|s| redact_with_secrets(&s, secrets));
    }
}

fn redact_tool_call_record(rec: &mut ToolCallRecord, secrets: &[String]) {
    rec.seq = recover_call_seq(rec);
    rec.args = redact_with_secrets(&rec.args, secrets);
    rec.result_preview = rec.result_preview.take().map(|p| redact_with_secrets(&p, secrets));
    rec.target_id = rec
        .target_id
        .take()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .map(|t| redact_with_secrets(&t, secrets));
    redact_record_attribution(rec, secrets);
}

pub(super) async fn handle_tool_calls_query(
    deps: &Arc<PanelDeps>,
    query: Option<&str>,
) -> Response {
    let params = parse_query_params(query);
    let paged = is_truthy_flag(get_query_param(&params, "paged"));
    let include_attribution = is_truthy_flag(get_query_param(&params, "includeAttribution"));

    let mut status_enum: Option<ToolCallStatus> = None;
    let mut status_str: Option<String> = None;
    if let Some(st_raw) = get_query_param(&params, "status").map(str::trim).filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all")) {
        let Some(parsed) = ToolCallStatus::parse_str(st_raw) else {
            return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": format!("不支持的 status 参数：{st_raw}") }));
        };
        status_enum = Some(parsed);
        status_str = Some(st_raw.to_ascii_lowercase());
    }

    let before_seq = match get_query_param(&params, "beforeSeq").map(str::trim).filter(|s| !s.is_empty()) {
        None => None,
        Some(raw) => match raw.parse::<i64>() {
            Ok(n) if n > 0 => Some(n),
            _ => return panel_json(StatusCode::BAD_REQUEST, &json!({ "error": format!("beforeSeq 必须是正整数，收到：{raw}") })),
        },
    };

    let sids = collect_csv_param(&params, &["sid", "sessionId", "sids"]);
    let tools = collect_csv_param(&params, &["tool", "tools"]);
    let non_all_param = |k: &str| {
        get_query_param(&params, k)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(String::from)
    };
    let category = non_all_param("category");
    let source = non_all_param("source");
    let target_id = non_all_param("targetId").or_else(|| non_all_param("target_id"));
    let q = get_query_param(&params, "q").map(str::trim).filter(|s| !s.is_empty()).map(String::from);

    let max_cap = if paged { 200 } else { MAX_TOOL_CALL_QUERY_LIMIT };
    let default_cap = if paged || include_attribution { 80 } else if !sids.is_empty() { 1_000 } else { DEFAULT_TOOL_CALL_LIMIT };
    let limit = match parse_capped_limit(&params, default_cap, max_cap) {
        Ok(n) => n,
        Err(r) => return r,
    };

    let secrets = {
        let cfg = deps.config.read().await;
        collect_effective_secrets(&cfg, &deps.logs)
    };
    let live_active_sids = deps.sessions.live_session_ids();

    deps.history_db.flush_sync(Duration::from_millis(50));
    let mut db_page = deps.history_db.query_global_tool_calls(&GlobalToolCallsQuery {
        sids: sids.clone(), before_seq, tools: tools.clone(), category: category.clone(),
        source: source.clone(), status: status_str, target_id: target_id.clone(), q: q.clone(),
        limit, include_attribution, secrets: secrets.clone(), live_active_sids: live_active_sids.clone(),
    });
    for c in &mut db_page.calls {
        redact_tool_call_record(c, &secrets);
    }

    let sids_mode = !sids.is_empty() && !paged && before_seq.is_none();
    let db_floor_seq: Option<i64> = if !sids_mode && db_page.has_more {
        db_page
            .next_before_seq
            .or_else(|| db_page.calls.iter().filter_map(|c| c.seq).min().map(|s| s as i64))
    } else {
        None
    };
    let enforce_seq = paged || before_seq.is_some() || db_floor_seq.is_some();

    let mem_records = deps.tool_calls.snapshot_memory_records();
    let needle = q.as_ref().map(|s| s.to_lowercase());
    let redact_low = |opt: Option<String>| opt.map(|s| redact_with_secrets(&s, &secrets).to_lowercase());
    let mut sess_text_cache: HashMap<String, (Option<String>, Option<String>)> = if needle.is_some() {
        deps.sessions
            .list_sessions()
            .into_iter()
            .map(|s| (s.session_id, (redact_low(s.meta.agent_role), redact_low(s.meta.web_title))))
            .collect()
    } else {
        HashMap::new()
    };

    let mut by_id: HashMap<String, ToolCallRecord> =
        db_page.calls.drain(..).map(|c| (c.id.clone(), c)).collect();
    let mut new_mem_for_attr: Vec<ToolCallRecord> = Vec::new();

    for mut rec in mem_records {
        rec.seq = recover_call_seq(&rec);
        if enforce_seq && rec.seq.is_none() {
            by_id.remove(&rec.id);
            continue;
        }
        if let Some(sq) = rec.seq {
            if before_seq.is_some_and(|b| (sq as i64) >= b) {
                by_id.remove(&rec.id);
                continue;
            }
            if !by_id.contains_key(&rec.id) && db_floor_seq.is_some_and(|floor| (sq as i64) < floor) {
                continue;
            }
        }

        let raw_target_default = rec
            .target_id
            .as_deref()
            .map(str::trim)
            .is_none_or(|t| t.is_empty() || t == "__default__");
        redact_tool_call_record(&mut rec, &secrets);

        let sids_ok = sids.is_empty() || sids.iter().any(|s| rec.session_id == *s || rec.sid == *s);
        let tools_ok = tools.is_empty() || tools.contains(&rec.tool);
        let cat_ok = category.as_ref().is_none_or(|c| category_matches_tool(c, &rec.tool, rec.source));
        let src_ok = source.as_ref().is_none_or(|src| {
            let rec_src = if rec.source == ToolCallSource::Upstream { "upstream" } else { "builtin" };
            src.eq_ignore_ascii_case(rec_src)
        });
        let status_ok = status_enum.is_none_or(|st| rec.status == st);
        let target_ok = match target_id.as_deref() {
            None => true,
            Some("__default__") => {
                raw_target_default
                    || rec.target_id.as_deref().is_none_or(|t| t.is_empty() || t == "__default__")
            }
            Some(tid) => rec.target_id.as_deref() == Some(tid),
        };
        let q_ok = match needle.as_ref() {
            None => true,
            Some(n) => {
                if !rec.session_id.is_empty()
                    && rec.session_id != "stdio"
                    && !sess_text_cache.contains_key(&rec.session_id)
                {
                    let pair = deps
                        .history_db
                        .get_session_by_id(&rec.session_id)
                        .map(|r| (redact_low(r.meta.agent_role), redact_low(r.meta.web_title)))
                        .unwrap_or((None, None));
                    sess_text_cache.insert(rec.session_id.clone(), pair);
                }
                let sess_hit = sess_text_cache.get(&rec.session_id).is_some_and(|(role, title)| {
                    role.as_ref().is_some_and(|r| r.contains(n))
                        || title.as_ref().is_some_and(|t| t.contains(n))
                });
                sess_hit
                    || rec.tool.to_lowercase().contains(n)
                    || rec.id.to_lowercase().contains(n)
                    || rec.session_id.to_lowercase().contains(n)
                    || rec.sid.to_lowercase().contains(n)
                    || rec.target_id.as_ref().is_some_and(|t| t.to_lowercase().contains(n))
                    || rec.args.to_lowercase().contains(n)
                    || rec.result_preview.as_ref().is_some_and(|p| p.to_lowercase().contains(n))
            }
        };

        if !(sids_ok && tools_ok && cat_ok && src_ok && status_ok && target_ok && q_ok) {
            by_id.remove(&rec.id);
            continue;
        }

        if let Some(existing) = by_id.get_mut(&rec.id) {
            if rec.status == ToolCallStatus::Running || existing.status == ToolCallStatus::Running {
                let prev_attr = existing.attribution.take();
                *existing = rec;
                existing.attribution = prev_attr;
            }
        } else {
            new_mem_for_attr.push(rec);
        }
    }

    if !new_mem_for_attr.is_empty() {
        if include_attribution {
            deps.history_db
                .attach_attributions_for_records(&mut new_mem_for_attr, &secrets, &live_active_sids);
            for rec in &mut new_mem_for_attr {
                redact_record_attribution(rec, &secrets);
            }
        }
        for rec in new_mem_for_attr {
            by_id.insert(rec.id.clone(), rec);
        }
    }

    let mut merged: Vec<ToolCallRecord> = by_id.into_values().collect();
    merged.sort_by(|a, b| {
        if sids_mode {
            b.started_at.cmp(&a.started_at).then_with(|| b.seq.unwrap_or(0).cmp(&a.seq.unwrap_or(0)))
        } else {
            b.seq.unwrap_or(0).cmp(&a.seq.unwrap_or(0)).then_with(|| b.started_at.cmp(&a.started_at))
        }
    });

    let overflowed = merged.len() > limit;
    if overflowed {
        merged.truncate(limit);
    }
    let has_more = db_page.has_more || overflowed;
    let merged_tail_seq = merged.last().and_then(|c| c.seq).map(|s| s as i64);
    let next_before_seq = if !has_more {
        None
    } else if overflowed {
        merged_tail_seq.or(db_page.next_before_seq)
    } else {
        match (merged_tail_seq, db_page.next_before_seq) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    };

    if paged || include_attribution {
        panel_json(
            StatusCode::OK,
            &json!({
                "calls": merged,
                "hasMore": has_more,
                "nextBeforeSeq": next_before_seq,
                "scannedCount": db_page.scanned_count,
                "counts": db_page.counts,
            }),
        )
    } else {
        panel_json(StatusCode::OK, &json!({ "calls": merged }))
    }
}
