//! 10 万条跨年模拟消息压测工具：验证索引命中率与月历/单日分页/跳转上下文/全局 FTS5 检索的毫秒级响应。

use chrono::{NaiveDate, TimeZone, Utc};
use rusqlite::{params, Connection};
use std::path::Path;
use std::time::Instant;
use wecom_core::Store;

fn explain_plan(db_path: &Path, sql: &str) -> Vec<String> {
    let conn = Connection::open(db_path).unwrap();
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    stmt.query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .filter_map(Result::ok)
        .collect()
}

fn main() {
    let dir = std::env::temp_dir().join(format!("haro-bench-100k-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("bench_100k.db");

    // 1. 初始化空库 schema、索引与 FTS5 触发器
    drop(Store::open(&db_path).unwrap());

    let tz = 480;
    let total_msgs: usize = 100_000;
    let start_ts = Utc
        .from_utc_datetime(
            &NaiveDate::from_ymd_opt(2025, 12, 13)
                .unwrap()
                .and_hms_opt(0, 0, 0)
                .unwrap(),
        )
        .timestamp_millis();

    let t_insert = Instant::now();
    {
        // 单事务批量构造 100,000 条跨越 365 天、2 个机器人、20 个群与私聊窗口的消息（触发 messages_ai 维护 FTS5）
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
        {
            let mut stmt = conn
                .prepare_cached(
                    "INSERT INTO messages
                     (msg_uid, channel, bot_id, chat_type, chat_id, session_key, sender_id, sender_name, direction, content, is_mentioned, created_at, msg_type, media_meta)
                     VALUES (?1, 'wecom', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, 'text', NULL)",
                )
                .unwrap();

            for i in 0..total_msgs {
                let day_offset = (i * 365) / total_msgs;
                // 在第 180 天制造单日突发 1,500 条高频消息场景（测单日大流量分页）
                let ts = if (49_000..50_500).contains(&i) {
                    start_ts + 180 * 86_400_000 + ((i - 49_000) as i64) * 20_000
                } else {
                    start_ts + (day_offset as i64) * 86_400_000 + ((i % 400) as i64) * 180_000
                };
                let bot_id = if i % 4 == 0 {
                    "bot-ops"
                } else {
                    "bot-wecom-main"
                };
                let is_group = i % 3 == 0;
                let chat_type = if is_group { "group" } else { "dm" };
                let chat_id = if is_group {
                    format!("grp_{}", i % 10)
                } else {
                    format!("usr_{}", i % 10)
                };
                let sk = format!("{chat_type}:{chat_id}");
                let dir_str = if i % 2 == 0 { "in" } else { "out" };
                let sender_id = if dir_str == "out" {
                    "digital_employee".to_string()
                } else {
                    chat_id.clone()
                };
                let sender_name = if dir_str == "out" {
                    if bot_id == "bot-ops" {
                        "运维助手".to_string()
                    } else {
                        "哈罗".to_string()
                    }
                } else {
                    format!("同事{}", i % 10)
                };
                let content = if i == 12_345 || i == 49_750 || i == 98_765 {
                    format!("第 {i} 条核心告警：排查线上数据库连接池抖动与日历分页锚点")
                } else {
                    format!("日常协作沟通记录 #{i}：进度同步、版本核对与问题跟进")
                };

                stmt.execute(params![
                    format!("bench-{i:06}"),
                    bot_id,
                    chat_type,
                    chat_id,
                    sk,
                    sender_id,
                    sender_name,
                    dir_str,
                    content,
                    ts
                ])
                .unwrap();
            }
        }
        conn.execute_batch("COMMIT; PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
    }
    let insert_ms = t_insert.elapsed().as_secs_f64() * 1000.0;

    // 2. 验证 10 万条库冷启动 Store::open（内置 PRAGMA analysis_limit=400; ANALYZE messages;，不依赖外部手工 ANALYZE）
    let t_open = Instant::now();
    let store = Store::open(&db_path).unwrap();
    let open_100k_ms = t_open.elapsed().as_secs_f64() * 1000.0;

    // 3. EXPLAIN QUERY PLAN 验证
    let plan_cal = explain_plan(
        &db_path,
        "SELECT (created_at + 28800000) / 86400000 AS d, COUNT(*) FROM messages WHERE created_at >= 1765555200000 AND created_at < 1768233600000 GROUP BY d",
    );
    let plan_cal_bot = explain_plan(
        &db_path,
        "SELECT (created_at + 28800000) / 86400000 AS d, COUNT(*) FROM messages WHERE bot_id = 'bot-ops' AND created_at >= 1765555200000 AND created_at < 1768233600000 GROUP BY d",
    );
    let plan_day = explain_plan(
        &db_path,
        "SELECT id FROM messages WHERE session_key = 'group:grp_0' AND created_at >= 1765555200000 AND created_at < 1765641600000 ORDER BY created_at DESC, id DESC LIMIT 61",
    );
    let plan_latest = explain_plan(
        &db_path,
        "SELECT created_at FROM messages WHERE bot_id = 'bot-ops' ORDER BY created_at DESC, id DESC LIMIT 1",
    );
    let plan_fts = explain_plan(
        &db_path,
        "SELECT id FROM messages WHERE id IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH '{content sender_name} : \"数据库连接池抖动\"') ORDER BY created_at DESC, id DESC LIMIT 51",
    );
    let plan_bot_fts = explain_plan(
        &db_path,
        "SELECT id FROM messages WHERE bot_id = 'bot-ops' AND id IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH '{content sender_name} : \"数据库连接池抖动\"') ORDER BY created_at DESC, id DESC LIMIT 51",
    );
    let plan_session_fts = explain_plan(
        &db_path,
        "SELECT id FROM messages WHERE session_key = 'group:grp_0' AND id IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH '{content sender_name} : \"数据库连接池抖动\"') ORDER BY created_at DESC, id DESC LIMIT 51",
    );

    // 4. 实际毫秒级耗时压测
    let t1 = Instant::now();
    let cal_all = store
        .query_messages_calendar(Some("2026-06"), tz, None, None, None)
        .unwrap();
    let cal_all_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let t2 = Instant::now();
    let cal_bot = store
        .query_messages_calendar(Some("2026-06"), tz, None, Some("bot-ops"), None)
        .unwrap();
    let cal_bot_ms = t2.elapsed().as_secs_f64() * 1000.0;

    let busy_day = "2026-06-11"; // start_ts(2025-12-13) + 180 days = 2026-06-11
    let t3 = Instant::now();
    let day_page1 = store
        .query_messages_window(
            None,
            None,
            Some(busy_day),
            None,
            None,
            None,
            None,
            None,
            None,
            tz,
            60,
        )
        .unwrap();
    let day_p1_ms = t3.elapsed().as_secs_f64() * 1000.0;

    let t4 = Instant::now();
    let day_page2 = store
        .query_messages_window(
            None,
            None,
            Some(busy_day),
            None,
            day_page1.next_before_created_at,
            day_page1.next_before_id,
            None,
            None,
            None,
            tz,
            60,
        )
        .unwrap();
    let day_p2_ms = t4.elapsed().as_secs_f64() * 1000.0;

    let t5 = Instant::now();
    let fts_res = store
        .query_messages_window(
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some("数据库连接池抖动"),
            tz,
            50,
        )
        .unwrap();
    let fts_ms = t5.elapsed().as_secs_f64() * 1000.0;

    let t6 = Instant::now();
    let fts_bot_res = store
        .query_messages_window(
            None,
            Some("bot-ops"),
            None,
            None,
            None,
            None,
            None,
            None,
            Some("数据库连接池抖动"),
            tz,
            50,
        )
        .unwrap();
    let fts_bot_ms = t6.elapsed().as_secs_f64() * 1000.0;

    let hit_mid = fts_res
        .items
        .iter()
        .find(|m| m.content.contains("49750"))
        .unwrap();
    let t7 = Instant::now();
    let jump_res = store
        .query_messages_window(
            None,
            None,
            Some(busy_day),
            Some(hit_mid.id),
            None,
            None,
            None,
            None,
            None,
            tz,
            60,
        )
        .unwrap();
    let jump_ms = t7.elapsed().as_secs_f64() * 1000.0;

    let t8 = Instant::now();
    let cal_search = store
        .query_messages_calendar(Some("2026-06"), tz, None, None, Some("数据库连接池抖动"))
        .unwrap();
    let cal_search_ms = t8.elapsed().as_secs_f64() * 1000.0;

    let t9 = Instant::now();
    let short_cjk_res = store
        .query_messages_window(
            None,
            Some("bot-ops"),
            None,
            None,
            None,
            None,
            None,
            None,
            Some("锁"),
            tz,
            50,
        )
        .unwrap();
    let short_cjk_ms = t9.elapsed().as_secs_f64() * 1000.0;

    // 验证单日游标上限收紧后 EXPLAIN 字节码确实 Execute SeekLE(bc)
    let bc = day_page1.next_before_created_at.unwrap();
    let bi = day_page1.next_before_id.unwrap();
    let cursor_bytecode: Vec<String> = {
        let conn = Connection::open(&db_path).unwrap();
        let mut stmt = conn
            .prepare(&format!(
                "EXPLAIN SELECT id FROM messages WHERE created_at >= 1781107200000 AND created_at <= {bc} AND (created_at, id) < ({bc}, {bi}) ORDER BY created_at DESC, id DESC LIMIT 61"
            ))
            .unwrap();
        stmt.query_map([], |r| {
            Ok(format!("{} p2={} p3={}", r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?))
        })
        .unwrap()
        .filter_map(Result::ok)
        .collect()
    };

    let report = serde_json::json!({
        "total_messages": total_msgs,
        "seed_100k_ms": (insert_ms * 100.0).round() / 100.0,
        "store_open_100k_ms": (open_100k_ms * 100.0).round() / 100.0,
        "plans": {
            "calendar_month": plan_cal,
            "calendar_month_bot": plan_cal_bot,
            "day_slice_session": plan_day,
            "latest_date_bot": plan_latest,
            "fts5_global": plan_fts,
            "bot_fts5_global": plan_bot_fts,
            "session_fts5_global": plan_session_fts,
        },
        "timings_ms": {
            "calendar_month_all": (cal_all_ms * 100.0).round() / 100.0,
            "calendar_month_bot_ops": (cal_bot_ms * 100.0).round() / 100.0,
            "calendar_month_fts5": (cal_search_ms * 100.0).round() / 100.0,
            "busy_day_tail_60": (day_p1_ms * 100.0).round() / 100.0,
            "busy_day_cursor_older_60": (day_p2_ms * 100.0).round() / 100.0,
            "fts5_global_all_bots": (fts_ms * 100.0).round() / 100.0,
            "fts5_global_bot_ops": (fts_bot_ms * 100.0).round() / 100.0,
            "short_cjk_bot_ops": (short_cjk_ms * 100.0).round() / 100.0,
            "context_jump_around_id": (jump_ms * 100.0).round() / 100.0,
        },
        "counts": {
            "cal_2026_06_days": cal_all.days.len(),
            "cal_2026_06_month_total": cal_all.month_total,
            "cal_2026_06_bot_ops_total": cal_bot.month_total,
            "cal_2026_06_search_days": cal_search.days.len(),
            "busy_day_total": day_page1.total,
            "busy_day_p2_len": day_page2.items.len(),
            "fts_hits": fts_res.total,
            "fts_bot_ops_hits": fts_bot_res.total,
            "short_cjk_bot_ops_hits": short_cjk_res.total,
            "jump_slice_len": jump_res.items.len(),
            "jump_has_more_older": jump_res.has_more_older,
            "jump_has_more_newer": jump_res.has_more_newer,
        },
        "cursor_seek_le_present": cursor_bytecode.iter().any(|l| l.starts_with("SeekLE ")),
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap());

    assert_eq!(fts_res.total, 3);
    assert!(jump_res.items.iter().any(|m| m.id == hit_mid.id));
    assert!(plan_cal.iter().any(|p| p.contains("idx_messages_created")));
    assert!(plan_cal_bot.iter().any(|p| p.contains("idx_messages_bot_created")));
    assert!(plan_day.iter().any(|p| p.contains("idx_messages_session_created")));
    assert!(plan_latest.iter().any(|p| p.contains("idx_messages_bot_created")));
    assert!(plan_fts.iter().any(|p| p.contains("messages_fts")));
    assert!(plan_bot_fts.iter().any(|p| p.contains("messages_fts")));
    assert!(plan_session_fts.iter().any(|p| p.contains("messages_fts")));
    assert!(cursor_bytecode.iter().any(|l| l.starts_with("SeekLE ")));
    assert!(!plan_cal.iter().any(|p| p == "SCAN messages"));
    assert!(!plan_day.iter().any(|p| p.contains("USE TEMP B-TREE")));

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
