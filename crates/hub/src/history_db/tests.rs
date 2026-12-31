use std::collections::HashSet;
use std::fs;
use std::time::Duration;

use rusqlite::{Connection, params};
use serde_json::json;

use crate::oauth::now_ms;
use crate::sessions::SessionWebMeta;
use crate::tool_calls::{ToolCallSource, ToolCallStatus};

use super::codec::encode_text;
use super::*;

fn temp_db_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nexus-history-db-{tag}-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let _ = fs::create_dir_all(&dir);
    dir
}

#[test]
fn history_db_persists_compresses_self_heals_and_prunes_by_retention() {
    let dir = temp_db_dir("core");
    let (db, seed0) = HistoryDb::open(&dir, 7).expect("open fresh history.db");
    assert_eq!(seed0.max_local_job_seq, 0);

    let now = now_ms();
    let big_output = "Build step succeeded with zero warnings.\n".repeat(120);
    db.upsert_job(PersistedJobRow {
        job_key: make_job_history_key("local", "job-12", now),
        job_id: "job-12".into(),
        node_id: "local".into(),
        node_label: "本机主控".into(),
        pid: Some(4321),
        origin: "job_start".into(),
        status: "running".into(),
        exit_code: None,
        terminated_reason: None,
        started_at_ms: now,
        updated_at_ms: now,
        elapsed_ms: 500,
        total_bytes: big_output.len() as u64,
        omitted_bytes: 0,
        spill_capped: false,
        cwd: Some("D:/repo".into()),
        scope: None,
        target_id: None,
        target_label: None,
        session_id: Some("sid-12345678".into()),
        command_summary: "cargo build --workspace".into(),
        command: "cargo build --workspace --all-targets --release".into(),
        output_raw_len: big_output.len(),
        output: Some(big_output.clone()),
    });

    let old_ts = now.saturating_sub(10 * 86_400_000);
    db.append_log(PersistedLogRow {
        ts_ms: old_ts,
        level: "info".into(),
        sid: Some("12345678".into()),
        event: "old.evt".into(),
        line: "old log line".into(),
    });
    db.append_log(PersistedLogRow {
        ts_ms: now,
        level: "info".into(),
        sid: Some("12345678".into()),
        event: "new.evt".into(),
        line: "fresh log line".into(),
    });
    db.shutdown_flush(Duration::from_secs(2));

    let (db2, seed1) = HistoryDb::open(&dir, 7).expect("reopen history.db");
    assert_eq!(seed1.max_local_job_seq, 12);
    let job = db2
        .get_job_with_output(None, "local", "job-12")
        .expect("job-12 persisted");
    assert_eq!(job.status, "exited");
    assert_eq!(job.terminated_reason.as_deref(), Some("server_restarted"));
    assert_eq!(job.output.as_deref(), Some(big_output.as_str()));

    let logs_q = db2.query_logs(None, None, None, None, 50, &[]);
    assert_eq!(logs_q.lines.len(), 1);
    assert!(logs_q.lines[0].contains("fresh log line"));

    let stats = db2.storage_stats(7);
    assert!(stats.saved_bytes > 0);
    db2.shutdown_flush(Duration::from_secs(2));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn schema_v2_migrates_v1_table_and_rescues_orphan_sessions_from_tool_calls() {
    let dir = temp_db_dir("v2-orphan");
    let db_path = dir.join("history.db");

    // 1) 手工构造无 archived_at / pinned 列的旧版 v1 数据库，且 sessions 表为空（模拟被误 DELETE）
    let now = now_ms();
    let t0 = now.saturating_sub(3_600_000);
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, val TEXT NOT NULL);
             INSERT INTO meta(key, val) VALUES ('schema_version', '1');
             CREATE TABLE sessions (
                 session_id TEXT PRIMARY KEY,
                 created_at INTEGER NOT NULL,
                 last_seen INTEGER NOT NULL,
                 status TEXT NOT NULL DEFAULT 'active',
                 resumable INTEGER NOT NULL DEFAULT 1,
                 tool_call_count INTEGER NOT NULL DEFAULT 0,
                 target_id TEXT,
                 client_name TEXT,
                 web_provider TEXT,
                 web_chat_id TEXT,
                 web_url TEXT,
                 web_title TEXT,
                 agent_role TEXT,
                 is_subagent INTEGER,
                 parent_session_id TEXT
             );
             CREATE TABLE tool_calls (
                 id TEXT PRIMARY KEY,
                 seq INTEGER NOT NULL,
                 session_id TEXT NOT NULL,
                 sid TEXT NOT NULL,
                 tool TEXT NOT NULL,
                 source TEXT NOT NULL,
                 upstream_id TEXT,
                 target_id TEXT,
                 status TEXT NOT NULL,
                 started_at INTEGER NOT NULL,
                 ended_at INTEGER,
                 duration_ms INTEGER,
                 args_raw_len INTEGER NOT NULL DEFAULT 0,
                 args_encoding INTEGER NOT NULL,
                 args_blob BLOB NOT NULL,
                 args_truncated INTEGER NOT NULL DEFAULT 0,
                 result_raw_len INTEGER NOT NULL DEFAULT 0,
                 result_encoding INTEGER,
                 result_blob BLOB,
                 result_truncated INTEGER NOT NULL DEFAULT 0,
                 is_error INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX idx_sessions_status_seen ON sessions(status, last_seen DESC);",
        )
        .unwrap();

        let main_bind_args = json!({
            "target_id": "nexus-repo",
            "web_chat_id": "/working_dir/c_0d6485bb52cf5321/task.md",
            "web_title": "历史归档中心架构重构"
        })
        .to_string();
        let (m_enc, m_blob, m_len) = encode_text(&main_bind_args);
        conn.execute(
            "INSERT INTO tool_calls (id, seq, session_id, sid, tool, source, target_id, status, started_at, ended_at, args_raw_len, args_encoding, args_blob)
             VALUES ('tc-1', 1, '50d99f18-main-orch', '50d99f18', 'target_bind', 'builtin', 'nexus-repo', 'ok', ?1, ?2, ?3, ?4, ?5)",
            params![t0 as i64, (t0 + 100) as i64, m_len as i64, m_enc, m_blob],
        )
        .unwrap();

        let (r_enc, r_blob, r_len) = encode_text("{\"path\":\"Cargo.toml\"}");
        conn.execute(
            "INSERT INTO tool_calls (id, seq, session_id, sid, tool, source, target_id, status, started_at, ended_at, args_raw_len, args_encoding, args_blob)
             VALUES ('tc-2', 2, '50d99f18-main-orch', '50d99f18', 'read', 'builtin', 'nexus-repo', 'ok', ?1, ?2, ?3, ?4, ?5)",
            params![(t0 + 200) as i64, (t0 + 500) as i64, r_len as i64, r_enc, r_blob],
        )
        .unwrap();

        let sub_bind_args = json!({
            "is_subagent": true,
            "agent_role": "SQLite归档引擎构建",
            "parent_session_id": "50d99f18-main-orch",
            "target_id": "nexus-repo",
            "web_chat_id": "/working_dir/c_0d6485bb52cf5321/subtask.md"
        })
        .to_string();
        let (s_enc, s_blob, s_len) = encode_text(&sub_bind_args);
        conn.execute(
            "INSERT INTO tool_calls (id, seq, session_id, sid, tool, source, target_id, status, started_at, ended_at, args_raw_len, args_encoding, args_blob)
             VALUES ('tc-3', 3, 'a1b2c3d4-sub-worker', 'a1b2c3d4', 'target_bind', 'builtin', 'nexus-repo', 'ok', ?1, ?2, ?3, ?4, ?5)",
            params![(t0 + 600) as i64, (t0 + 900) as i64, s_len as i64, s_enc, s_blob],
        )
        .unwrap();
    }

    // 2) 用新版 HistoryDb::open 打开，自动完成 v2 列迁移与孤儿回填救援
    let (db, seed) = HistoryDb::open(&dir, 7).expect("migrate v1 -> v2 and rescue orphans");
    assert!(
        seed.sessions.is_empty(),
        "回填出的归档孤儿会话不应挤入活跃工作区内存启动种子"
    );

    let main_row = db
        .get_session_by_id("50d99f18-main-orch")
        .expect("主控孤儿会话应成功复活");
    assert_eq!(main_row.status, "archived");
    assert!(!main_row.resumable);
    assert_eq!(main_row.tool_call_count, 2);
    assert_eq!(main_row.created_at, t0);
    assert_eq!(main_row.last_seen, t0 + 500);
    assert_eq!(main_row.archived_at, Some(t0 + 500));
    assert_eq!(main_row.target_id.as_deref(), Some("nexus-repo"));
    assert_eq!(main_row.meta.web_chat_id.as_deref(), Some("0d6485bb52cf5321"));
    assert_eq!(
        main_row.meta.web_title.as_deref(),
        Some("历史归档中心架构重构")
    );
    assert_eq!(
        main_row.meta.web_url.as_deref(),
        Some(concat!("https:", "//gemini.google.com/app/0d6485bb52cf5321"))
    );

    let sub_row = db
        .get_session_by_id("a1b2c3d4-sub-worker")
        .expect("子代理孤儿会话应成功复活");
    assert_eq!(sub_row.status, "archived");
    assert_eq!(sub_row.meta.is_subagent, Some(true));
    assert_eq!(sub_row.meta.agent_role.as_deref(), Some("SQLite归档引擎构建"));
    assert_eq!(
        sub_row.meta.parent_session_id.as_deref(),
        Some("50d99f18-main-orch")
    );
    assert_eq!(sub_row.meta.web_chat_id.as_deref(), Some("0d6485bb52cf5321"));
    assert_eq!(sub_row.meta.web_url, None, "子代理传 web_chat_id 时严禁合成顶层网页链接");

    // 校验 v1 同名旧索引已升级重建为含 pinned DESC 的 v2 定义，且新增 idx_tool_calls_session_agg 覆盖索引已就绪
    {
        let inspect = schema::open_read_connection(&db_path).unwrap();
        let idx_sql: String = inspect
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'idx_sessions_status_seen'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(idx_sql.to_ascii_lowercase().contains("pinned desc"), "旧 v1 索引必须重建包含 pinned DESC: {idx_sql}");
        let agg_idx_exists: i64 = inspect
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_tool_calls_session_agg'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(agg_idx_exists, 1);
    }

    // 3) 验证搜索子代理角色时，双向簇闭合自动带回主控父会话
    let hist = db.query_history_sessions(&HistorySessionQuery {
        q: Some("SQLite归档引擎".into()),
        state: HistorySessionStateFilter::Archived,
        ..Default::default()
    });
    assert_eq!(hist.sessions.len(), 2, "簇闭合必须同时带回子代理与主控父会话");
    let stats = db.storage_stats(7);
    assert_eq!(stats.archived_sessions_count, 2);
    assert_eq!(stats.subagents_count, 1);

    db.shutdown_flush(Duration::from_secs(2));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn orphan_backfill_clear_preserves_title_ignores_errors_and_sanitizes_fallback() {
    let dir = temp_db_dir("v2-clear-multi");
    let db_path = dir.join("history.db");
    let t0 = now_ms().saturating_sub(600_000) as i64;
    {
        let conn = schema::open_write_connection(&db_path, t0 as u64).unwrap();
        let insert_tc = |id: &str, seq: i64, sid: &str, tid: Option<&str>, st: &str, is_err: i64, args_val: serde_json::Value| {
            let s = args_val.to_string();
            let (enc, blob, raw_len) = encode_text(&s);
            conn.execute(
                "INSERT INTO tool_calls (id, seq, session_id, sid, tool, source, target_id, status, started_at, ended_at, args_raw_len, args_encoding, args_blob, is_error)
                 VALUES (?1, ?2, ?3, 'shortid', 'target_bind', 'builtin', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![id, seq, sid, tid, st, t0 + seq * 100, t0 + seq * 100 + 20, raw_len as i64, enc, blob, is_err],
            )
            .unwrap();
        };

        // 主会话：先绑定 + 传 web_title + 显式 is_subagent:false 带 agent_role -> 二次 clear:true(不传 web_title) -> 三次失败调用
        insert_tc("c1", 1, "clear-main-sid", Some("nexus-repo"), "ok", 0, json!({
            "target_id": "nexus-repo",
            "web_chat_id": "c_0d6485bb52cf5321",
            "web_title": "多轮解绑保留标题测试",
            "is_subagent": false,
            "agent_role": "蜂巢总控"
        }));
        insert_tc("c2", 2, "clear-main-sid", Some("nexus-repo"), "ok", 0, json!({ "clear": true }));
        insert_tc("c3", 3, "clear-main-sid", None, "error", 1, json!({
            "target_id": "ghost-repo",
            "web_title": "失败调用不应覆盖"
        }));

        // 子代理：首次误传 web_chat_id 未声明子代理，二次声明 is_subagent:true 但混入畸形字段触发逐字段容错回退
        insert_tc("s1", 4, "sub-fb-sid", None, "ok", 0, json!({ "web_chat_id": "c_6effdc81ab5a508d" }));
        insert_tc("s2", 5, "sub-fb-sid", None, "ok", 0, json!({
            "is_subagent": true,
            "agent_role": "W2-01审计",
            "web_provider": "unsupported_provider",
            "parent_session_id": "invalid parent with spaces"
        }));
    }

    let (db, _) = HistoryDb::open(&dir, 7).expect("reopen and rescue multi-bind orphans");
    let main_row = db.get_session_by_id("clear-main-sid").expect("clear-main-sid rescued");
    assert_eq!(main_row.target_id, None, "clear: true 后不应被前序 tool_calls.target_id 复活");
    assert_eq!(main_row.meta.web_title.as_deref(), Some("多轮解绑保留标题测试"));
    assert_eq!(main_row.meta.is_subagent, Some(false));
    assert_eq!(main_row.meta.agent_role.as_deref(), Some("蜂巢总控"));
    assert_eq!(
        main_row.meta.web_url.as_deref(),
        Some(concat!("https:", "//gemini.google.com/app/0d6485bb52cf5321"))
    );

    let sub_fb = db.get_session_by_id("sub-fb-sid").expect("sub-fb-sid rescued");
    assert_eq!(sub_fb.meta.is_subagent, Some(true));
    assert_eq!(sub_fb.meta.agent_role.as_deref(), Some("W2-01审计"));
    assert_eq!(sub_fb.meta.parent_session_id, None, "畸形 parent_session_id 必须被逐字段校验拒绝");
    assert_eq!(sub_fb.meta.web_url, None, "容错回退确认为子代理后必须清除前序误合成的顶层 web_url");

    db.shutdown_flush(Duration::from_secs(2));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn archive_restore_pin_protection_and_auto_archive_idle_clusters_work_accurately() {
    let dir = temp_db_dir("lifecycle");
    let (db, _) = HistoryDb::open(&dir, 7).unwrap();
    let now = now_ms();
    let old_10d = now.saturating_sub(10 * 86_400_000);
    let idle_30h = now.saturating_sub(30 * 3_600_000);

    // A: 10 天前但已置顶的归档会话（连同其过期 tool_call 必须免于清理）
    db.upsert_session(PersistedSessionRow {
        session_id: "pinned-old-sid".into(),
        created_at: old_10d,
        last_seen: old_10d,
        status: "archived".into(),
        resumable: false,
        tool_call_count: 1,
        target_id: Some("repo-a".into()),
        client_name: Some("Gemini".into()),
        meta: SessionWebMeta {
            web_title: Some("重要里程碑对话".into()),
            ..Default::default()
        },
        archived_at: Some(old_10d),
        pinned: true,
    });
    db.upsert_tool_call(PersistedToolCallRow {
        id: "tc-pin-1".into(),
        seq: 1,
        session_id: "pinned-old-sid".into(),
        sid: "pinned-o".into(),
        tool: "read".into(),
        source: ToolCallSource::Builtin,
        upstream_id: None,
        target_id: Some("repo-a".into()),
        status: ToolCallStatus::Ok,
        started_at: old_10d,
        ended_at: Some(old_10d + 10),
        duration_ms: Some(10),
        args: "{}".into(),
        args_truncated: false,
        result_preview: Some("keep me".into()),
        result_truncated: false,
        is_error: false,
    });

    // B: 10 天前未置顶的普通归档会话（应被 7 天保留期淘汰）
    db.upsert_session(PersistedSessionRow {
        session_id: "unpinned-old-sid".into(),
        created_at: old_10d,
        last_seen: old_10d,
        status: "archived".into(),
        resumable: false,
        tool_call_count: 1,
        target_id: None,
        client_name: None,
        meta: SessionWebMeta::default(),
        archived_at: Some(old_10d),
        pinned: false,
    });
    db.upsert_tool_call(PersistedToolCallRow {
        id: "tc-old-2".into(),
        seq: 2,
        session_id: "unpinned-old-sid".into(),
        sid: "unpinned".into(),
        tool: "bash".into(),
        source: ToolCallSource::Builtin,
        upstream_id: None,
        target_id: None,
        status: ToolCallStatus::Ok,
        started_at: old_10d,
        ended_at: Some(old_10d + 10),
        duration_ms: Some(10),
        args: "{}".into(),
        args_truncated: false,
        result_preview: None,
        result_truncated: false,
        is_error: false,
    });

    // C: 空闲 30 小时的主从簇（满足 24h 空闲自动归档，且归档后不篡改原始 last_seen）
    db.upsert_session(PersistedSessionRow {
        session_id: "idle-parent".into(),
        created_at: idle_30h,
        last_seen: idle_30h,
        status: "dormant".into(),
        resumable: true,
        tool_call_count: 2,
        target_id: Some("repo-b".into()),
        client_name: Some("Gemini".into()),
        meta: SessionWebMeta::default(),
        archived_at: None,
        pinned: false,
    });
    db.upsert_session(PersistedSessionRow {
        session_id: "idle-child".into(),
        created_at: idle_30h,
        last_seen: idle_30h,
        status: "ended".into(),
        resumable: false,
        tool_call_count: 1,
        target_id: Some("repo-b".into()),
        client_name: Some("Gemini".into()),
        meta: SessionWebMeta {
            is_subagent: Some(true),
            agent_role: Some("子代理测试".into()),
            parent_session_id: Some("idle-parent".into()),
            ..Default::default()
        },
        archived_at: None,
        pinned: false,
    });
    db.flush_sync(Duration::from_secs(1));

    // 若父会话仍在活跃保护集中，子代理即使已结束 30h 也不应被拆散归档
    let mut active_prot = HashSet::new();
    active_prot.insert("idle-parent".to_string());
    let idle_cutoff = now.saturating_sub(24 * 3_600_000);
    let none_archived = db.auto_archive_idle_now(idle_cutoff, now, &active_prot);
    assert!(none_archived.is_empty(), "父会话仍活跃时同簇子代理不得被单独归档");

    // 保护解除后整簇自动归档，且保留原始 last_seen
    let auto_archived = db.auto_archive_idle_now(idle_cutoff, now, &HashSet::new());
    assert_eq!(auto_archived.len(), 2);
    let p_after = db.get_session_by_id("idle-parent").unwrap();
    assert_eq!(p_after.status, "archived");
    assert_eq!(p_after.last_seen, idle_30h);
    assert_eq!(p_after.archived_at, Some(now));

    // 恢复后主会话回到 dormant(resumable=true)，子代理回到 ended(resumable=false)
    let restored = db.restore_sessions_sync(&["idle-parent".into(), "idle-child".into()]);
    assert_eq!(restored.len(), 2);
    let p_rest = db.get_session_by_id("idle-parent").unwrap();
    let c_rest = db.get_session_by_id("idle-child").unwrap();
    assert_eq!(p_rest.status, "dormant");
    assert!(p_rest.resumable);
    assert_eq!(p_rest.archived_at, None);
    assert_eq!(c_rest.status, "ended");
    assert!(!c_rest.resumable);

    // 执行 7 天保留期清理：unpinned-old-sid 及 tc-old-2 被清，pinned-old-sid 及 tc-pin-1 完整幸存
    let cutoff_7d = now.saturating_sub(7 * 86_400_000);
    let rep = db.prune_expired_now(Some(cutoff_7d), cutoff_7d, &HashSet::new());
    assert_eq!(rep.deleted_sessions, 1);
    assert_eq!(rep.deleted_tool_calls, 1);
    assert!(db.get_session_by_id("pinned-old-sid").is_some());
    assert!(db.get_session_by_id("unpinned-old-sid").is_none());
    assert_eq!(
        db.query_tool_calls(Some("pinned-old-sid"), None, None, None, 10, &[])
            .len(),
        1
    );

    db.shutdown_flush(Duration::from_secs(2));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn global_tool_calls_cursor_pagination_category_search_and_3_level_attribution() {
    let dir = temp_db_dir("global-tc");
    let (db, _) = HistoryDb::open(&dir, 7).unwrap();
    let now = now_ms();

    db.upsert_session(PersistedSessionRow {
        session_id: "orch-main-1".into(),
        created_at: now - 10_000,
        last_seen: now - 1_000,
        status: "archived".into(),
        resumable: false,
        tool_call_count: 1,
        target_id: Some("nexus-mcp".into()),
        client_name: Some("Gemini".into()),
        meta: SessionWebMeta {
            web_provider: Some("gemini".into()),
            web_chat_id: Some("0d6485bb52cf5321".into()),
            web_title: Some("历史归档中心与全自动生命周期治理".into()),
            ..Default::default()
        },
        archived_at: Some(now - 500),
        pinned: false,
    });
    db.upsert_session(PersistedSessionRow {
        session_id: "sub-agent-2a".into(),
        created_at: now - 9_000,
        last_seen: now - 2_000,
        status: "archived".into(),
        resumable: false,
        tool_call_count: 4,
        target_id: Some("nexus-mcp".into()),
        client_name: Some("Gemini".into()),
        meta: SessionWebMeta {
            agent_role: Some("全局历史工具调用设计".into()),
            is_subagent: Some(true),
            parent_session_id: Some("orch-main-1".into()),
            ..Default::default()
        },
        archived_at: Some(now - 500),
        pinned: false,
    });

    let tools = [
        (1u64, "read", "{\"path\":\"a.rs\"}", "fn alpha()"),
        (2u64, "write", "{\"path\":\"b.rs\"}", "written needle_xyz"),
        (3u64, "bash", "{\"command\":\"cargo test\"}", "test result: ok"),
        (4u64, "edit", "{\"path\":\"c.rs\"}", "edited needle_xyz"),
    ];
    for (seq, tool, args, res) in tools {
        db.upsert_tool_call(PersistedToolCallRow {
            id: format!("tc-{seq}"),
            seq,
            session_id: "sub-agent-2a".into(),
            sid: "sub-agen".into(),
            tool: tool.into(),
            source: ToolCallSource::Builtin,
            upstream_id: None,
            target_id: Some("nexus-mcp".into()),
            status: ToolCallStatus::Ok,
            started_at: now - 8_000 + seq * 100,
            ended_at: Some(now - 8_000 + seq * 100 + 20),
            duration_ms: Some(20),
            args: args.into(),
            args_truncated: false,
            result_preview: Some(res.into()),
            result_truncated: false,
            is_error: false,
        });
    }
    db.flush_sync(Duration::from_secs(1));

    // 第 1 页（limit=2）
    let page1 = db.query_global_tool_calls(&GlobalToolCallsQuery {
        limit: 2,
        include_attribution: true,
        ..Default::default()
    });
    assert_eq!(page1.calls.len(), 2);
    assert_eq!(page1.calls[0].seq, Some(4));
    assert_eq!(page1.calls[1].seq, Some(3));
    assert!(page1.has_more);
    assert_eq!(page1.next_before_seq, Some(3));

    // 验证 3 级归属还原：子代理角色 + 父总代理标题 + 自动合成 Gemini 网页直达链接
    let attr = page1.calls[0].attribution.as_ref().expect("attribution present");
    assert_eq!(attr.session_status, "archived");
    assert!(attr.is_subagent);
    assert_eq!(attr.agent_role.as_deref(), Some("全局历史工具调用设计"));
    assert_eq!(attr.parent_session_id.as_deref(), Some("orch-main-1"));
    assert_eq!(attr.orchestrator_sid.as_deref(), Some("orch-main-1"));
    assert_eq!(
        attr.orchestrator_title.as_deref(),
        Some("历史归档中心与全自动生命周期治理")
    );
    assert_eq!(
        attr.web_url.as_deref(),
        Some(concat!("https:", "//gemini.google.com/app/0d6485bb52cf5321"))
    );

    // 第 2 页（before_seq = 3）
    let page2 = db.query_global_tool_calls(&GlobalToolCallsQuery {
        before_seq: page1.next_before_seq,
        limit: 2,
        include_attribution: true,
        ..Default::default()
    });
    assert_eq!(page2.calls.len(), 2);
    assert_eq!(page2.calls[0].seq, Some(2));
    assert_eq!(page2.calls[1].seq, Some(1));
    assert!(!page2.has_more);
    assert_eq!(page2.next_before_seq, None);

    // 分类过滤 category="write" + 关键词搜索 q="needle_xyz"
    let filtered = db.query_global_tool_calls(&GlobalToolCallsQuery {
        category: Some("write".into()),
        q: Some("needle_xyz".into()),
        limit: 10,
        ..Default::default()
    });
    assert_eq!(filtered.calls.len(), 2);
    assert_eq!(filtered.calls[0].tool, "edit");
    assert_eq!(filtered.calls[1].tool, "write");

    db.shutdown_flush(Duration::from_secs(2));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn auto_titled_sessions_do_not_act_as_explicit_identity_in_clustering_or_subagent_detection() {
    use super::{has_explicit_web_title, is_subagent_meta};

    // 1. Channel A 自动标题（web_title_auto = Some(true)）不算显式身份，也不会把子代理误判为主会话
    let auto_sub_meta = SessionWebMeta {
        web_title: Some("查看 parser.rs".into()),
        web_title_auto: Some(true),
        agent_role: Some("Reviewer".into()),
        ..Default::default()
    };
    assert!(!has_explicit_web_title(&auto_sub_meta));
    assert!(
        is_subagent_meta(&auto_sub_meta),
        "含 agent_role 且仅有自动标题的会话仍应判定为子代理"
    );

    let explicit_main_meta = SessionWebMeta {
        web_title: Some("显式主会话".into()),
        web_title_auto: None,
        agent_role: Some("Reviewer".into()),
        ..Default::default()
    };
    assert!(has_explicit_web_title(&explicit_main_meta));
    assert!(!is_subagent_meta(&explicit_main_meta));

    // 2. 同时间窗口内两个仅带自动标题的主会话在簇扩展中合并；两个显式标题主会话保持隔离
    let dir = temp_db_dir("auto-title-cluster");
    let (db, _) = HistoryDb::open(&dir, 7).expect("open db");
    let base_ts = 1_700_000_000_000u64;

    let make_row = |sid: &str, ts: u64, title: &str, auto: Option<bool>| PersistedSessionRow {
        session_id: sid.into(),
        created_at: ts,
        last_seen: ts + 10_000,
        status: "dormant".into(),
        resumable: true,
        tool_call_count: 2,
        target_id: None,
        client_name: Some("Gemini".into()),
        meta: SessionWebMeta {
            web_title: Some(title.into()),
            web_title_auto: auto,
            ..Default::default()
        },
        archived_at: None,
        pinned: false,
    };

    db.upsert_session(make_row("auto-sess-1", base_ts, "查看 parser.rs", Some(true)));
    db.upsert_session(make_row("auto-sess-2", base_ts + 30_000, "编辑 parser.rs", Some(true)));
    db.upsert_session(make_row("explicit-a", base_ts + 40_000, "主会话 A", None));
    db.upsert_session(make_row("explicit-b", base_ts + 50_000, "主会话 B", None));
    db.flush_sync(Duration::from_secs(2));

    let auto_cluster = db.expand_session_cluster_ids(&["auto-sess-1".into()], true, true);
    assert!(
        auto_cluster.iter().any(|s| s == "auto-sess-2"),
        "同窗口两个自动标题会话应合并到同一簇，实际: {auto_cluster:?}"
    );

    let explicit_cluster = db.expand_session_cluster_ids(&["explicit-a".into()], true, true);
    assert!(
        !explicit_cluster.iter().any(|s| s == "explicit-b"),
        "同窗口两个显式命名主会话必须保持隔离，实际: {explicit_cluster:?}"
    );

    db.shutdown_flush(Duration::from_secs(2));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn init_schema_backfills_existing_unbound_session_targets_from_tool_calls() {
    let dir = temp_db_dir("unbound-target-backfill");
    let db_path = dir.join("history.db");
    let t0 = now_ms().saturating_sub(300_000) as i64;
    {
        let conn = schema::open_write_connection(&db_path, t0 as u64).unwrap();
        let insert_sess = |sid: &str, tid: Option<&str>, title: &str| {
            conn.execute(
                "INSERT INTO sessions (session_id, created_at, last_seen, status, resumable, tool_call_count, target_id, web_title, web_title_auto, pinned)
                 VALUES (?1, ?2, ?3, 'dormant', 1, 2, ?4, ?5, 1, 0)",
                params![sid, t0, t0 + 10_000, tid, title],
            )
            .unwrap();
        };
        let insert_tc = |id: &str, seq: i64, sid: &str, tool: &str, tid: Option<&str>, st: &str, is_err: i64, args_val: serde_json::Value| {
            let s = args_val.to_string();
            let (enc, blob, raw_len) = encode_text(&s);
            conn.execute(
                "INSERT INTO tool_calls (id, seq, session_id, sid, tool, source, target_id, status, started_at, ended_at, args_raw_len, args_encoding, args_blob, is_error)
                 VALUES (?1, ?2, ?3, 'shortid', ?4, 'builtin', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![id, seq, sid, tool, tid, st, t0 + seq * 100, t0 + seq * 100 + 20, raw_len as i64, enc, blob, is_err],
            )
            .unwrap();
        };

        // 1. 历史未绑定会话（热切换前只传无状态 target_id，外加一次仅报 web_title 的 target_bind）-> 应回填首次成功工具调用的 target_id
        insert_sess("legacy-stateless", None, "查看 narrow_delete_ask.rs");
        insert_tc("t1", 1, "legacy-stateless", "target_bind", None, "ok", 0, json!({ "web_title": "查看 narrow_delete_ask.rs" }));
        insert_tc("t2", 2, "legacy-stateless", "read", Some("prj_l7nbzmpk"), "ok", 0, json!({ "path": "a.rs", "target_id": "prj_l7nbzmpk" }));
        insert_tc("t3", 3, "legacy-stateless", "read", Some("prj_later"), "ok", 0, json!({ "path": "b.rs", "target_id": "prj_later" }));

        // 2. 显式 target_bind { clear: true } 解绑过的会话 -> 绝不可复活旧 target_id
        insert_sess("explicit-cleared", None, "手动解绑会话");
        insert_tc("c1", 4, "explicit-cleared", "read", Some("prj_l7nbzmpk"), "ok", 0, json!({ "path": "a.rs", "target_id": "prj_l7nbzmpk" }));
        insert_tc("c2", 5, "explicit-cleared", "target_bind", None, "ok", 0, json!({ "clear": true }));

        // 3. 仅有失败工具调用的未绑定会话 -> 不可回填
        insert_sess("only-error-calls", None, "失败调用会话");
        insert_tc("e1", 6, "only-error-calls", "read", Some("prj_ghost"), "error", 1, json!({ "path": "x.rs", "target_id": "prj_ghost" }));

        // 4. 已有 target_id 的会话 -> 不可被覆盖
        insert_sess("already-bound", Some("prj_existing"), "已绑定会话");
        insert_tc("b1", 7, "already-bound", "read", Some("prj_other"), "ok", 0, json!({ "path": "c.rs", "target_id": "prj_other" }));
    }

    let (db, seed) = HistoryDb::open(&dir, 7).expect("reopen and backfill unbound session targets");
    let seed_by_id = |sid: &str| {
        seed.sessions
            .iter()
            .find(|s| s.session_id == sid)
            .and_then(|s| s.target_id.clone())
    };

    assert_eq!(
        seed_by_id("legacy-stateless").as_deref(),
        Some("prj_l7nbzmpk"),
        "历史无状态 target_id 会话应在启动时回填首次成功调用的 target_id"
    );
    assert_eq!(
        db.get_session_by_id("legacy-stateless").unwrap().target_id.as_deref(),
        Some("prj_l7nbzmpk")
    );
    assert_eq!(
        seed_by_id("explicit-cleared"),
        None,
        "显式 clear: true 解绑后的会话不可被历史 tool_calls 复活"
    );
    assert_eq!(
        seed_by_id("only-error-calls"),
        None,
        "仅失败工具调用不可触发历史 target_id 回填"
    );
    assert_eq!(
        seed_by_id("already-bound").as_deref(),
        Some("prj_existing"),
        "已绑定 target_id 的会话不可被覆盖"
    );

    db.shutdown_flush(Duration::from_secs(2));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn apply_target_bind_call_normalizes_default_and_blocks_backfill_override() {
    let dir = temp_db_dir("default-target-bind-replay");
    let db_path = dir.join("history.db");
    let t0 = now_ms().saturating_sub(300_000) as i64;
    {
        let conn = schema::open_write_connection(&db_path, t0 as u64).unwrap();
        let insert_sess = |sid: &str, tid: Option<&str>, title: &str| {
            conn.execute(
                "INSERT INTO sessions (session_id, created_at, last_seen, status, resumable, tool_call_count, target_id, web_title, web_title_auto, pinned)
                 VALUES (?1, ?2, ?3, 'dormant', 1, 2, ?4, ?5, 1, 0)",
                params![sid, t0, t0 + 10_000, tid, title],
            )
            .unwrap();
        };
        let insert_tc = |id: &str, seq: i64, sid: &str, tool: &str, tid: Option<&str>, args_val: serde_json::Value| {
            let s = args_val.to_string();
            let (enc, blob, raw_len) = encode_text(&s);
            conn.execute(
                "INSERT INTO tool_calls (id, seq, session_id, sid, tool, source, target_id, status, started_at, ended_at, args_raw_len, args_encoding, args_blob, is_error)
                 VALUES (?1, ?2, ?3, 'shortid', ?4, 'builtin', ?5, 'ok', ?6, ?7, ?8, ?9, ?10, 0)",
                params![id, seq, sid, tool, tid, t0 + seq * 100, t0 + seq * 100 + 20, raw_len as i64, enc, blob],
            )
            .unwrap();
        };

        // 1. 先有命名目标工具调用，再显式 target_bind(target_id: " DEFAULT ") -> 启动回填不得写入 "DEFAULT" 也不得改写为 prj_alpha
        insert_sess("explicit-default-sess", None, "显式默认工作区会话");
        insert_tc("d1", 1, "explicit-default-sess", "read", Some("prj_alpha"), json!({ "path": "a.rs", "target_id": "prj_alpha" }));
        insert_tc("d2", 2, "explicit-default-sess", "target_bind", None, json!({ "target_id": " DEFAULT " }));

        // 2. 孤儿会话救援：仅有 target_bind(target_id: "default") 后带命名目标读 -> 救援落库 target_id 必须为 NULL
        insert_tc("o1", 3, "orphan-default-sess", "target_bind", None, json!({ "target_id": "default" }));
        insert_tc("o2", 4, "orphan-default-sess", "read", Some("prj_alpha"), json!({ "path": "b.rs", "target_id": "prj_alpha" }));
    }

    let (db, seed) = HistoryDb::open(&dir, 7).expect("reopen and replay default target_bind");
    let seed_by_id = |sid: &str| {
        seed.sessions
            .iter()
            .find(|s| s.session_id == sid)
            .map(|s| s.target_id.clone())
    };

    assert_eq!(
        seed_by_id("explicit-default-sess"),
        Some(None),
        "显式 target_bind(default) 会话在启动回填后应保持 target_id == None，不可写入 default 或被 prj_alpha 覆写"
    );
    assert_eq!(
        db.get_session_by_id("explicit-default-sess").unwrap().target_id,
        None
    );
    assert_eq!(
        db.get_session_by_id("orphan-default-sess").unwrap().target_id,
        None,
        "孤儿会话重放 target_bind(default) 后应保持 target_id == None"
    );

    db.shutdown_flush(Duration::from_secs(2));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn v4_t05_cold_path_replays_scoped_subagent_handles_orthogonally() {
    use std::collections::HashSet;
    use super::GlobalToolCallsQuery;

    let dir = temp_db_dir("v4-t05-scoped-cold-replay");
    let db_path = dir.join("history.db");
    let t0 = now_ms().saturating_sub(300_000) as i64;
    {
        let conn = schema::open_write_connection(&db_path, t0 as u64).unwrap();
        let insert_sess = |sid: &str,
                           tid: Option<&str>,
                           chat_id: Option<&str>,
                           title: Option<&str>,
                           title_auto: Option<i64>,
                           is_sub: Option<i64>| {
            conn.execute(
                "INSERT INTO sessions (
                    session_id, created_at, last_seen, status, resumable, tool_call_count,
                    target_id, web_chat_id, web_title, web_title_auto, is_subagent, pinned
                 ) VALUES (?1, ?2, ?3, 'dormant', 1, 1, ?4, ?5, ?6, ?7, ?8, 0)",
                params![sid, t0, t0 + 10_000, tid, chat_id, title, title_auto, is_sub],
            )
            .unwrap();
        };
        let insert_tc = |id: &str,
                         seq: i64,
                         sid: &str,
                         tool: &str,
                         tid: Option<&str>,
                         st: &str,
                         is_err: i64,
                         args_val: serde_json::Value| {
            let s = args_val.to_string();
            let (enc, blob, raw_len) = encode_text(&s);
            conn.execute(
                "INSERT INTO tool_calls (
                    id, seq, session_id, sid, tool, source, target_id, status,
                    started_at, ended_at, args_raw_len, args_encoding, args_blob, is_error
                 ) VALUES (?1, ?2, ?3, 'shortid', ?4, 'builtin', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    id,
                    seq,
                    sid,
                    tool,
                    tid,
                    st,
                    t0 + seq * 100,
                    t0 + seq * 100 + 20,
                    raw_len as i64,
                    enc,
                    blob,
                    is_err
                ],
            )
            .unwrap();
        };

        // 1. 已有非空 target_id 且曾被旧版写入自动标题的子代理会话 -> 应回填 is_subagent=1, agent_role 并清理自动标题
        insert_sess(
            "existing-bound-sub",
            Some("prj_l7nbzmpk"),
            None,
            Some("查看 lib.rs"),
            Some(1),
            None,
        );
        insert_tc(
            "s1",
            1,
            "existing-bound-sub",
            "read",
            Some("prj_l7nbzmpk"),
            "ok",
            0,
            json!({ "path": "src/lib.rs", "target_id": "prj_l7nbzmpk#Spec-1" }),
        );

        // 2. 仅有业务报错（is_error=1）但 target_id 已通过路由校验写入的子代理调用 -> 照常恢复子代理角色
        insert_sess("failed-business-sub", Some("prj_l7nbzmpk"), None, None, None, None);
        insert_tc(
            "s2",
            2,
            "failed-business-sub",
            "read",
            Some("prj_l7nbzmpk"),
            "error",
            1,
            json!({ "path": "missing.rs", "target_id": "prj_l7nbzmpk#c_aecfecb752a0dc56/UI/UX Reviewer" }),
        );

        // 3. target_id IS NULL 且 is_error=1 的 "default#..." 或未知目标报错 -> 冷路径按既定 SQL 条件保守跳过
        insert_sess("failed-default-sub", None, None, None, None, None);
        insert_tc(
            "s3",
            3,
            "failed-default-sub",
            "read",
            None,
            "error",
            1,
            json!({ "path": "missing.rs", "target_id": "default#Denied-Default" }),
        );
        insert_tc(
            "s4",
            4,
            "failed-default-sub",
            "read",
            None,
            "error",
            1,
            json!({ "path": "missing.rs", "target_id": "unknown_prj#Ghost" }),
        );

        // 4. 成功的 "default#..." 调用（target_id IS NULL, is_error=0）-> 应恢复角色且保持 target_id 为 None
        insert_sess("ok-default-sub", None, None, None, None, None);
        insert_tc(
            "s5",
            5,
            "ok-default-sub",
            "glob",
            None,
            "ok",
            0,
            json!({ "pattern": "*.rs", "target_id": "default#Standards-1" }),
        );

        // 5. file_transfer 双端 # 冲突应被共用校验器跳过，合法单端/双端同范围 # 应正常恢复
        insert_sess("conflict-ft-sess", None, None, None, None, None);
        insert_tc(
            "s6",
            6,
            "conflict-ft-sess",
            "file_transfer",
            Some("prj_b"),
            "error",
            1,
            json!({
                "src_path": "a.txt",
                "dst_path": "b.txt",
                "src_target_id": "prj_a#Spec-1",
                "dst_target_id": "prj_b#Spec-2"
            }),
        );

        insert_sess("ok-ft-sess", Some("prj_b"), None, None, None, None);
        insert_tc(
            "s7",
            7,
            "ok-ft-sess",
            "file_transfer",
            Some("prj_b"),
            "ok",
            0,
            json!({
                "src_path": "a.txt",
                "dst_path": "b.txt",
                "src_target_id": "default",
                "dst_target_id": "prj_b#Transfer-Worker"
            }),
        );

        // 6. 主会话免疫：携带 web_chat_id、显式非自动 web_title 或 is_subagent=0 的会话不被改写为子代理
        insert_sess(
            "main-with-chat",
            Some("prj_l7nbzmpk"),
            Some("aecfecb752a0dc56"),
            None,
            None,
            None,
        );
        insert_tc(
            "s8",
            8,
            "main-with-chat",
            "read",
            Some("prj_l7nbzmpk"),
            "ok",
            0,
            json!({ "path": "a.rs", "target_id": "prj_l7nbzmpk#Accidental" }),
        );

        insert_sess(
            "main-explicit-title",
            Some("prj_l7nbzmpk"),
            None,
            Some("显式主会话标题"),
            None,
            None,
        );
        insert_tc(
            "s9",
            9,
            "main-explicit-title",
            "read",
            Some("prj_l7nbzmpk"),
            "ok",
            0,
            json!({ "path": "a.rs", "target_id": "prj_l7nbzmpk#Accidental" }),
        );

        insert_sess(
            "main-explicit-false",
            Some("prj_l7nbzmpk"),
            None,
            None,
            None,
            Some(0),
        );
        insert_tc(
            "s10",
            10,
            "main-explicit-false",
            "read",
            Some("prj_l7nbzmpk"),
            "ok",
            0,
            json!({ "path": "a.rs", "target_id": "prj_l7nbzmpk#Accidental" }),
        );

        // 7. 孤儿会话（无 sessions 行）：常规工具带 # 与 target_bind 带 # 均应恢复纯净 target_id 与子代理角色
        insert_tc(
            "o1",
            11,
            "orphan-scoped-grep",
            "grep",
            Some("prj_l7nbzmpk"),
            "ok",
            0,
            json!({ "pattern": "fn main", "target_id": "prj_l7nbzmpk#Orphan-Scout" }),
        );
        insert_tc(
            "o2",
            12,
            "orphan-scoped-bind",
            "target_bind",
            Some("prj_l7nbzmpk"),
            "ok",
            0,
            json!({ "target_id": "prj_l7nbzmpk#Bind-Scout" }),
        );
    }

    let (db, _) = HistoryDb::open(&dir, 7).expect("reopen and backfill scoped subagent sessions");

    let s_bound = db.get_session_by_id("existing-bound-sub").unwrap();
    assert_eq!(s_bound.target_id.as_deref(), Some("prj_l7nbzmpk"));
    assert_eq!(s_bound.meta.is_subagent, Some(true));
    assert_eq!(s_bound.meta.agent_role.as_deref(), Some("Spec-1"));
    assert_eq!(s_bound.meta.web_title, None, "回填为子代理时应清理残留自动摘要标题");

    let s_failed_biz = db.get_session_by_id("failed-business-sub").unwrap();
    assert_eq!(s_failed_biz.meta.is_subagent, Some(true));
    assert_eq!(
        s_failed_biz.meta.agent_role.as_deref(),
        Some("UI/UX Reviewer"),
        "剥离 c_<hex>/ 显式父锚点后应保留含 / 的完整角色名"
    );

    let s_failed_def = db.get_session_by_id("failed-default-sub").unwrap();
    assert_eq!(s_failed_def.meta.is_subagent, None);
    assert_eq!(s_failed_def.meta.agent_role, None);

    let s_ok_def = db.get_session_by_id("ok-default-sub").unwrap();
    assert_eq!(s_ok_def.target_id, None);
    assert_eq!(s_ok_def.meta.is_subagent, Some(true));
    assert_eq!(s_ok_def.meta.agent_role.as_deref(), Some("Standards-1"));

    let s_conflict_ft = db.get_session_by_id("conflict-ft-sess").unwrap();
    assert_eq!(s_conflict_ft.meta.is_subagent, None);
    assert_eq!(s_conflict_ft.meta.agent_role, None);

    let s_ok_ft = db.get_session_by_id("ok-ft-sess").unwrap();
    assert_eq!(s_ok_ft.meta.is_subagent, Some(true));
    assert_eq!(s_ok_ft.meta.agent_role.as_deref(), Some("Transfer-Worker"));

    assert_eq!(
        db.get_session_by_id("main-with-chat").unwrap().meta.is_subagent,
        None
    );
    assert_eq!(
        db.get_session_by_id("main-explicit-title").unwrap().meta.is_subagent,
        None
    );
    assert_eq!(
        db.get_session_by_id("main-explicit-false").unwrap().meta.is_subagent,
        Some(false)
    );

    let o_grep = db.get_session_by_id("orphan-scoped-grep").unwrap();
    assert_eq!(o_grep.target_id.as_deref(), Some("prj_l7nbzmpk"));
    assert_eq!(o_grep.meta.is_subagent, Some(true));
    assert_eq!(o_grep.meta.agent_role.as_deref(), Some("Orphan-Scout"));

    let o_bind = db.get_session_by_id("orphan-scoped-bind").unwrap();
    assert_eq!(
        o_bind.target_id.as_deref(),
        Some("prj_l7nbzmpk"),
        "apply_target_bind_call 必须剥离 # 后缀保持纯净 target_id"
    );
    assert_eq!(o_bind.meta.is_subagent, Some(true));
    assert_eq!(o_bind.meta.agent_role.as_deref(), Some("Bind-Scout"));

    // 删除 sessions 行后，直接走 query_global_tool_calls 的 extract_target_bind_metadata 仍能恢复子代理归属
    db.delete_session("orphan-scoped-grep");
    db.flush_sync(Duration::from_secs(2));
    let page = db.query_global_tool_calls(&GlobalToolCallsQuery {
        sids: vec!["orphan-scoped-grep".into()],
        limit: 10,
        include_attribution: true,
        live_active_sids: HashSet::new(),
        ..Default::default()
    });
    assert_eq!(page.calls.len(), 1);
    let attr = page.calls[0].attribution.as_ref().expect("应附带调用归属");
    assert!(attr.is_subagent);
    assert_eq!(attr.agent_role.as_deref(), Some("Orphan-Scout"));

    db.shutdown_flush(Duration::from_secs(2));
    let _ = fs::remove_dir_all(&dir);
}


#[test]
fn archived_query_sorts_by_archived_at_and_is_not_starved_by_live_rows() {
    let dir = temp_db_dir("archived_sort_regression");
    let (db, _) = HistoryDb::open(&dir, 30).expect("open history db");
    let base = 1_798_000_000_000u64;

    // 1) Insert 6 recent active/dormant sessions with newer last_seen
    for i in 0..6u64 {
        db.upsert_session(PersistedSessionRow {
            session_id: format!("live-{i}"),
            created_at: base + 100_000 + i * 1_000,
            last_seen: base + 200_000 + i * 1_000,
            status: if i % 2 == 0 { "active" } else { "dormant" }.into(),
            resumable: true,
            tool_call_count: 1,
            target_id: None,
            client_name: None,
            meta: SessionWebMeta::default(),
            archived_at: None,
            pinned: false,
        });
    }
    // 2) Insert 2 older sessions and archive the OLDER one MOST RECENTLY
    db.upsert_session(PersistedSessionRow {
        session_id: "arch-old-last-seen-new-arch".into(),
        created_at: base + 1_000,
        last_seen: base + 2_000,
        status: "archived".into(),
        resumable: false,
        tool_call_count: 1,
        target_id: None,
        client_name: None,
        meta: SessionWebMeta::default(),
        archived_at: Some(base + 900_000),
        pinned: false,
    });
    db.upsert_session(PersistedSessionRow {
        session_id: "arch-newer-last-seen-old-arch".into(),
        created_at: base + 50_000,
        last_seen: base + 60_000,
        status: "archived".into(),
        resumable: false,
        tool_call_count: 1,
        target_id: None,
        client_name: None,
        meta: SessionWebMeta::default(),
        archived_at: Some(base + 500_000),
        pinned: false,
    });
    db.flush_sync(Duration::from_secs(2));

    // State=All with limit=4 is filled by live sessions, but counts.archived is still accurate
    let all_res = db.query_history_sessions(&HistorySessionQuery {
        state: HistorySessionStateFilter::All,
        limit: 4,
        ..Default::default()
    });
    assert_eq!(all_res.counts.archived, 2);
    assert!(all_res.sessions.iter().all(|s| s.row.status != "archived"));

    // State=Archived with limit=2 returns both archived rows, newest archived_at FIRST
    let arch_res = db.query_history_sessions(&HistorySessionQuery {
        state: HistorySessionStateFilter::Archived,
        limit: 2,
        ..Default::default()
    });
    assert_eq!(arch_res.sessions.len(), 2);
    assert_eq!(arch_res.sessions[0].row.session_id, "arch-old-last-seen-new-arch");
    assert_eq!(arch_res.sessions[1].row.session_id, "arch-newer-last-seen-old-arch");

    db.shutdown_flush(Duration::from_secs(2));
    let _ = fs::remove_dir_all(&dir);
}
