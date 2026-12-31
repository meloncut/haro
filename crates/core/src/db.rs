use crate::config::AppSettings;
use crate::identity::{
    friendly_masked_group_label, friendly_masked_user_label, is_opaque_id, normalized_owner_label,
};
use crate::model::{
    Approval, Bulletin, ChatType, Contact, HarnessKind, Message, ReplyMode, Session,
    SkillCandidate, Task, TaskSubscriber, TrustTier,
};
use anyhow::{anyhow, ensure, Result};
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

pub struct Store {
    pub(crate) conn: Mutex<Connection>,
    db_path: PathBuf,
    /// Last topic/project sync: (cheap data signature, unix ms). Avoids a full scan per message.
    pub(crate) theme_sync: Mutex<Option<(String, i64)>>,
}

impl Drop for Store {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        }
    }
}

const MESSAGE_COLUMNS: &str = "id, msg_uid, channel, bot_id, chat_type, chat_id, session_key, sender_id, sender_name, direction, content, is_mentioned, created_at, msg_type, media_meta";
const SESSION_COLUMNS: &str = "session_key, chat_type, chat_id, display_name, trust_tier, reply_mode, harness_session_id, last_memory_hash, mcp_schema_sig, mcp_relay_at, updated_at";
const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct TaskSteerEntry {
    pub instruction: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct CalendarDayCount {
    pub date: String,
    pub count: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct MessagesCalendarResult {
    pub month: String,
    pub days: Vec<CalendarDayCount>,
    pub month_total: usize,
    pub latest_date: Option<String>,
    pub prev_month_last_date: Option<String>,
    pub next_month_first_date: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct MessagesWindowResult {
    pub items: Vec<Message>,
    pub has_more: bool,
    pub has_more_older: bool,
    pub has_more_newer: bool,
    pub next_before_id: Option<i64>,
    pub next_before_created_at: Option<i64>,
    pub next_after_id: Option<i64>,
    pub next_after_created_at: Option<i64>,
    pub total: usize,
    pub date: Option<String>,
    pub anchor_id: Option<i64>,
}

pub fn clamp_tz_offset_minutes(tz_offset_minutes: i32) -> i32 {
    tz_offset_minutes.clamp(-840, 840)
}

pub fn local_tz_offset_minutes() -> i32 {
    chrono::Local::now().offset().local_minus_utc() / 60
}

pub fn local_date_from_ms(ts_ms: i64, tz_offset_minutes: i32) -> Option<String> {
    let off_ms = i64::from(clamp_tz_offset_minutes(tz_offset_minutes)) * 60_000;
    DateTime::from_timestamp_millis(ts_ms.saturating_add(off_ms))
        .map(|dt| dt.format("%Y-%m-%d").to_string())
}

pub fn parse_date_bounds_ms(date: &str, tz_offset_minutes: i32) -> Result<(String, i64, i64)> {
    let trimmed = date.trim();
    let naive = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
        .map_err(|_| anyhow!("日期格式需为 YYYY-MM-DD"))?;
    let off_ms = i64::from(clamp_tz_offset_minutes(tz_offset_minutes)) * 60_000;
    let start_ms = naive
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| anyhow!("无效日期"))?
        .and_utc()
        .timestamp_millis()
        - off_ms;
    Ok((
        naive.format("%Y-%m-%d").to_string(),
        start_ms,
        start_ms + DAY_MS,
    ))
}

pub fn parse_month_bounds_ms(month: &str, tz_offset_minutes: i32) -> Result<(String, i64, i64)> {
    let trimmed = month.trim();
    let parts: Vec<&str> = trimmed.split('-').collect();
    ensure!(parts.len() == 2 && parts[0].len() == 4 && parts[1].len() == 2, "月份格式需为 YYYY-MM");
    let year: i32 = parts[0].parse().map_err(|_| anyhow!("月份格式需为 YYYY-MM"))?;
    let mon: u32 = parts[1].parse().map_err(|_| anyhow!("月份格式需为 YYYY-MM"))?;
    ensure!((1970..=2100).contains(&year) && (1..=12).contains(&mon), "月份超出有效范围");
    let first = NaiveDate::from_ymd_opt(year, mon, 1).ok_or_else(|| anyhow!("无效月份"))?;
    let next_month = if mon == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, mon + 1, 1)
    }
    .ok_or_else(|| anyhow!("无效月份"))?;
    let off_ms = i64::from(clamp_tz_offset_minutes(tz_offset_minutes)) * 60_000;
    let start_ms = first
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| anyhow!("无效月份"))?
        .and_utc()
        .timestamp_millis()
        - off_ms;
    let end_ms = next_month
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| anyhow!("无效月份"))?
        .and_utc()
        .timestamp_millis()
        - off_ms;
    Ok((format!("{:04}-{:02}", first.year(), first.month()), start_ms, end_ms))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BotSessionBinding {
    pub harness_session_id: Option<String>,
    pub last_memory_hash: Option<String>,
    pub mcp_schema_sig: Option<String>,
    pub mcp_relay_at: Option<i64>,
}

const TASK_COLUMNS: &str = "task_id, short_id, title, prompt, visibility, worker_engine, worker_session_id, workspace_path, status, progress_note, result_summary, created_by_session, steps, elapsed_ms, board_order, archived, created_at, updated_at, worker_model, worker_reasoning_effort, readonly_sandbox, auto_resume_count";

/// 单任务在服务重启时自动续跑的默认上限（防止异常任务引发无限重启死循环）。
pub const DEFAULT_MAX_BOOT_AUTO_RESUMES: i64 = 2;

/// 服务启动时对上一进程未结单任务的恢复计划：区分允许自动续跑的任务与已达上限安全收口的任务。
#[derive(Debug, Clone, Default)]
pub struct BootResumePlan {
    pub resumable: Vec<Task>,
    pub exhausted: Vec<Task>,
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

mod group_chat;

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_millis(5000))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        crate::context::check_schema_version(&conn)?;

        let store = Self {
            conn: Mutex::new(conn),
            db_path: path.to_path_buf(),
            theme_sync: Mutex::new(None),
        };
        store.init_schema()?;
        store.init_group_chat_schema()?;
        crate::catalog::migrate(&store.conn.lock().unwrap())?;
        store.catalog_backfill()?;
        crate::context::migrate(&mut store.conn.lock().unwrap())?;
        let _ = store.checkpoint_wal_truncate();
        Ok(store)
    }

    pub fn wal_path(&self) -> PathBuf {
        let mut os = self.db_path.as_os_str().to_os_string();
        os.push("-wal");
        PathBuf::from(os)
    }

    pub fn wal_size_bytes(&self) -> u64 {
        std::fs::metadata(self.wal_path())
            .map(|m| m.len())
            .unwrap_or(0)
    }

    pub fn checkpoint_wal_truncate(&self) -> Result<(i64, i64, i64)> {
        let conn = self.conn.lock().unwrap();
        let row = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
        })?;
        Ok(row)
    }

    pub fn checkpoint_wal_if_large(&self, threshold_bytes: u64) -> Result<bool> {
        if self.wal_size_bytes() < threshold_bytes {
            return Ok(false);
        }
        self.checkpoint_wal_truncate()?;
        Ok(true)
    }

    fn init_schema(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS chat_sessions (
                session_key TEXT PRIMARY KEY,
                chat_type TEXT NOT NULL,
                chat_id TEXT NOT NULL,
                display_name TEXT NOT NULL,
                trust_tier TEXT NOT NULL,
                reply_mode TEXT NOT NULL,
                harness_session_id TEXT,
                last_memory_hash TEXT,
                mcp_schema_sig TEXT,
                mcp_relay_at INTEGER,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS bot_session_bindings (
                bot_id TEXT NOT NULL,
                session_key TEXT NOT NULL,
                harness_session_id TEXT,
                last_memory_hash TEXT,
                mcp_schema_sig TEXT,
                mcp_relay_at INTEGER,
                updated_at INTEGER NOT NULL,
                PRIMARY KEY (bot_id, session_key)
            );

            CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                msg_uid TEXT UNIQUE NOT NULL,
                channel TEXT NOT NULL,
                bot_id TEXT NOT NULL DEFAULT '',
                chat_type TEXT NOT NULL,
                chat_id TEXT NOT NULL,
                session_key TEXT NOT NULL,
                sender_id TEXT NOT NULL,
                sender_name TEXT NOT NULL,
                direction TEXT NOT NULL,
                content TEXT NOT NULL,
                is_mentioned INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                msg_type TEXT NOT NULL DEFAULT 'text',
                media_meta TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_messages_session ON messages(session_key, id DESC);
            CREATE INDEX IF NOT EXISTS idx_messages_in_sender ON messages(sender_id, channel, sender_name) WHERE direction = 'in';

            CREATE TABLE IF NOT EXISTS tasks (
                task_id TEXT PRIMARY KEY,
                short_id INTEGER NOT NULL DEFAULT 0,
                title TEXT NOT NULL,
                prompt TEXT NOT NULL,
                visibility TEXT NOT NULL,
                worker_engine TEXT NOT NULL,
                worker_model TEXT,
                worker_reasoning_effort TEXT,
                worker_session_id TEXT,
                readonly_sandbox INTEGER NOT NULL DEFAULT 0,
                workspace_path TEXT NOT NULL,
                status TEXT NOT NULL,
                progress_note TEXT NOT NULL DEFAULT '',
                result_summary TEXT NOT NULL DEFAULT '',
                created_by_session TEXT NOT NULL,
                steps INTEGER NOT NULL DEFAULT 0,
                elapsed_ms INTEGER NOT NULL DEFAULT 0,
                board_order REAL NOT NULL DEFAULT 0,
                archived INTEGER NOT NULL DEFAULT 0,
                steer_history TEXT NOT NULL DEFAULT '[]',
                auto_resume_count INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS task_subscriptions (
                task_id TEXT NOT NULL,
                session_key TEXT NOT NULL,
                notified INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (task_id, session_key)
            );

            CREATE TABLE IF NOT EXISTS pending_completions (
                task_id TEXT NOT NULL,
                session_key TEXT NOT NULL,
                round INTEGER NOT NULL,
                status TEXT NOT NULL,
                summary TEXT NOT NULL,
                steps INTEGER NOT NULL,
                elapsed_ms INTEGER NOT NULL,
                PRIMARY KEY (task_id, session_key, round)
            );

            CREATE TABLE IF NOT EXISTS completion_deliveries (
                task_id TEXT NOT NULL,
                session_key TEXT NOT NULL,
                round INTEGER NOT NULL,
                msg_uid TEXT NOT NULL,
                delivered_at INTEGER NOT NULL,
                PRIMARY KEY (task_id, session_key, round)
            );

            CREATE TABLE IF NOT EXISTS bulletin_board (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                source_session TEXT NOT NULL,
                summary TEXT NOT NULL,
                visibility TEXT NOT NULL DEFAULT 'internal',
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS task_bot_origins (task_id TEXT PRIMARY KEY, bot_id TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS approval_origins (approval_id TEXT PRIMARY KEY, bot_id TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS approval_receipts (
                approval_id TEXT PRIMARY KEY, task_id TEXT NOT NULL, scope TEXT NOT NULL,
                actor TEXT NOT NULL, decision TEXT NOT NULL, decided_ms INTEGER NOT NULL,
                claimed_ms INTEGER, ready_ms INTEGER
            );
            CREATE INDEX IF NOT EXISTS receipt_task_idx ON approval_receipts(task_id);
            CREATE TABLE IF NOT EXISTS approvals (
                approval_id TEXT PRIMARY KEY,
                task_id TEXT NOT NULL,
                session_key TEXT NOT NULL,
                action_type TEXT NOT NULL,
                summary TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                decided_by TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS skill_candidates (
                candidate_id TEXT PRIMARY KEY,
                skill_name TEXT NOT NULL,
                source_task_id TEXT,
                reason TEXT NOT NULL,
                markdown_content TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending_review',
                installed_path TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS contacts (
                contact_id TEXT PRIMARY KEY,
                kind TEXT NOT NULL DEFAULT 'user',
                display_name TEXT NOT NULL DEFAULT '',
                real_name TEXT NOT NULL DEFAULT '',
                note TEXT NOT NULL DEFAULT '',
                source TEXT NOT NULL DEFAULT 'manual',
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS maintenance_logs (
                log_id INTEGER PRIMARY KEY AUTOINCREMENT,
                trigger_kind TEXT NOT NULL,
                action_kind TEXT NOT NULL,
                task_id TEXT,
                target_path TEXT NOT NULL,
                freed_bytes INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL,
                detail TEXT NOT NULL DEFAULT '',
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_maintenance_logs_created
                ON maintenance_logs(created_at DESC, log_id DESC);
            ",
        )?;
        self.migrate_schema(&conn)?;
        Ok(())
    }

    fn table_columns(conn: &Connection, table: &str) -> Result<HashSet<String>> {
        let sql = format!("PRAGMA table_info({table})");
        let mut stmt = conn.prepare(&sql)?;
        let cols = stmt
            .query_map([], |r| r.get::<_, String>(1))?
            .filter_map(Result::ok)
            .collect();
        Ok(cols)
    }

    /// 幂等向后兼容迁移：安全为已有线上库补齐新增列，绝不清空或破坏历史数据。
    fn migrate_schema(&self, conn: &Connection) -> Result<()> {
        let session_cols = Self::table_columns(conn, "chat_sessions")?;
        if !session_cols.contains("last_memory_hash") {
            conn.execute(
                "ALTER TABLE chat_sessions ADD COLUMN last_memory_hash TEXT",
                [],
            )?;
        }
        if !session_cols.contains("mcp_schema_sig") {
            conn.execute(
                "ALTER TABLE chat_sessions ADD COLUMN mcp_schema_sig TEXT",
                [],
            )?;
        }
        if !session_cols.contains("mcp_relay_at") {
            conn.execute(
                "ALTER TABLE chat_sessions ADD COLUMN mcp_relay_at INTEGER",
                [],
            )?;
        }

        let skill_cols = Self::table_columns(conn, "skill_candidates")?;
        if !skill_cols.contains("installed_path") {
            conn.execute(
                "ALTER TABLE skill_candidates ADD COLUMN installed_path TEXT",
                [],
            )?;
        }
        if !skill_cols.contains("updated_at") {
            conn.execute(
                "ALTER TABLE skill_candidates ADD COLUMN updated_at INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
            conn.execute(
                "UPDATE skill_candidates SET updated_at = created_at WHERE updated_at = 0",
                [],
            )?;
        }
        conn.execute(
            "UPDATE skill_candidates SET status = 'installed' WHERE status = 'approved'",
            [],
        )?;

        let msg_cols = Self::table_columns(conn, "messages")?;
        if !msg_cols.contains("bot_id") {
            conn.execute(
                "ALTER TABLE messages ADD COLUMN bot_id TEXT NOT NULL DEFAULT ''",
                [],
            )?;
        }
        if !msg_cols.contains("msg_type") {
            conn.execute(
                "ALTER TABLE messages ADD COLUMN msg_type TEXT NOT NULL DEFAULT 'text'",
                [],
            )?;
        }
        if !msg_cols.contains("media_meta") {
            conn.execute("ALTER TABLE messages ADD COLUMN media_meta TEXT", [])?;
        }

        // 旧订阅保留第 0 轮，升级时不补发历史消息。
        let sub_cols = Self::table_columns(conn, "task_subscriptions")?;
        for column in ["completion_round", "desktop_only"] {
            if !sub_cols.contains(column) {
                conn.execute(
                    &format!("ALTER TABLE task_subscriptions ADD COLUMN {column} INTEGER NOT NULL DEFAULT 0"),
                    [],
                )?;
            }
        }
        let task_cols = Self::table_columns(conn, "tasks")?;
        if !task_cols.contains("short_id") {
            conn.execute(
                "ALTER TABLE tasks ADD COLUMN short_id INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !task_cols.contains("steps") {
            conn.execute(
                "ALTER TABLE tasks ADD COLUMN steps INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !task_cols.contains("elapsed_ms") {
            conn.execute(
                "ALTER TABLE tasks ADD COLUMN elapsed_ms INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
            // 仅在首次补齐 elapsed_ms 列时，按历史起止时间差回填一次终态耗时
            conn.execute(
                "UPDATE tasks
                 SET elapsed_ms = MAX(0, updated_at - created_at)
                 WHERE elapsed_ms = 0 AND updated_at > created_at AND status IN ('done', 'failed', 'cancelled')",
                [],
            )?;
        }
        if !task_cols.contains("board_order") {
            conn.execute(
                "ALTER TABLE tasks ADD COLUMN board_order REAL NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !task_cols.contains("archived") {
            conn.execute(
                "ALTER TABLE tasks ADD COLUMN archived INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !task_cols.contains("steer_history") {
            conn.execute(
                "ALTER TABLE tasks ADD COLUMN steer_history TEXT NOT NULL DEFAULT '[]'",
                [],
            )?;
        }
        if !task_cols.contains("worker_model") {
            conn.execute("ALTER TABLE tasks ADD COLUMN worker_model TEXT", [])?;
        }
        if !task_cols.contains("worker_reasoning_effort") {
            conn.execute(
                "ALTER TABLE tasks ADD COLUMN worker_reasoning_effort TEXT",
                [],
            )?;
        }
        if !task_cols.contains("readonly_sandbox") {
            conn.execute(
                "ALTER TABLE tasks ADD COLUMN readonly_sandbox INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !task_cols.contains("auto_resume_count") {
            conn.execute(
                "ALTER TABLE tasks ADD COLUMN auto_resume_count INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }

        // 幂等补齐所有尚未分配 short_id 的存量任务，按创建时间从 1 顺排，以后永久固定不变
        let missing_ids: Vec<String> = {
            let mut stmt = conn.prepare(
                "SELECT task_id FROM tasks WHERE short_id <= 0 ORDER BY created_at ASC, task_id ASC",
            )?;
            stmt.query_map([], |r| r.get::<_, String>(0))?
                .filter_map(Result::ok)
                .collect()
        };
        if !missing_ids.is_empty() {
            let mut next_short_id: i64 = conn
                .query_row(
                    "SELECT COALESCE(MAX(short_id), 0) FROM tasks WHERE short_id > 0",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            for tid in missing_ids {
                next_short_id += 1;
                conn.execute(
                    "UPDATE tasks SET short_id = ?1 WHERE task_id = ?2",
                    params![next_short_id, tid],
                )?;
            }
        }
        conn.execute(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_tasks_short_id ON tasks(short_id) WHERE short_id > 0",
            [],
        )?;

        let contact_cols = Self::table_columns(conn, "contacts")?;
        if !contact_cols.contains("real_name") {
            conn.execute(
                "ALTER TABLE contacts ADD COLUMN real_name TEXT NOT NULL DEFAULT ''",
                [],
            )?;
        }

        self.ensure_messages_fts_v2(conn)?;

        let msg_schema_ver: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'messages_schema_version'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if msg_schema_ver.as_deref() != Some("1") {
            let primary_bot_id = conn
                .query_row(
                    "SELECT value FROM settings WHERE key = 'app_settings'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .and_then(|raw| serde_json::from_str::<AppSettings>(&raw).ok())
                .filter(|settings| !settings.bots.is_empty() || settings.has_legacy_flat_bot_config())
                .map(|settings| settings.primary_bot_id())
                // This migration predates named profiles; an unconfigured legacy
                // database belongs to the historical identity, never a new default.
                .unwrap_or_else(|| "bot-wecom-main".into());
            let tx = conn.unchecked_transaction()?;
            tx.execute(
                "UPDATE messages SET bot_id = ?1 WHERE bot_id = ''",
                params![primary_bot_id],
            )?;
            tx.execute(
                "INSERT INTO settings(key, value) VALUES('messages_schema_version', '1')
                 ON CONFLICT(key) DO UPDATE SET value = '1'",
                [],
            )?;
            tx.commit()?;
        }

        // 在历史 bot_id 回填完成之后幂等补建时间范围复合索引（避免全表迁移期双重写索引放大）
        conn.execute_batch(
            "
            CREATE INDEX IF NOT EXISTS idx_messages_created ON messages(created_at, id);
            CREATE INDEX IF NOT EXISTS idx_messages_session_created ON messages(session_key, created_at, id);
            CREATE INDEX IF NOT EXISTS idx_messages_bot_created ON messages(bot_id, created_at, id);
            CREATE INDEX IF NOT EXISTS idx_messages_bot_session_created ON messages(bot_id, session_key, created_at, id);
            PRAGMA analysis_limit=400;
            ANALYZE messages;
            ",
        )?;

        let backfilled_v2: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'opaque_names_backfilled_v2'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if backfilled_v2.as_deref() != Some("1") {
            self.backfill_opaque_display_names(conn)?;
            conn.execute(
                "INSERT INTO settings(key, value) VALUES('opaque_names_backfilled_v2', '1')
                 ON CONFLICT(key) DO UPDATE SET value = '1'",
                [],
            )?;
        }
        Ok(())
    }

    /// 一次性构建或升级为支持中文子串检索的 `trigram` 外部内容 FTS5 索引与增量触发器，此后运行期不再全表 rebuild。
    fn ensure_messages_fts_v2(&self, conn: &Connection) -> Result<()> {
        let fts_sql: Option<String> = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'messages_fts'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let ready: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'messages_fts_v2_ready'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let needs_rebuild = !fts_sql
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains("trigram"))
            || ready.as_deref() != Some("1");
        if needs_rebuild {
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(
                "
                DROP TRIGGER IF EXISTS messages_ai;
                DROP TRIGGER IF EXISTS messages_au;
                DROP TRIGGER IF EXISTS messages_ad;
                DROP TABLE IF EXISTS messages_fts;

                CREATE VIRTUAL TABLE messages_fts USING fts5(
                    content, sender_name, session_key,
                    content='messages', content_rowid='id', tokenize='trigram'
                );

                CREATE TRIGGER messages_ai AFTER INSERT ON messages BEGIN
                    INSERT INTO messages_fts(rowid, content, sender_name, session_key)
                    VALUES (new.id, new.content, new.sender_name, new.session_key);
                END;

                CREATE TRIGGER messages_au AFTER UPDATE OF content, sender_name, session_key ON messages BEGIN
                    INSERT INTO messages_fts(messages_fts, rowid, content, sender_name, session_key)
                    VALUES ('delete', old.id, old.content, old.sender_name, old.session_key);
                    INSERT INTO messages_fts(rowid, content, sender_name, session_key)
                    VALUES (new.id, new.content, new.sender_name, new.session_key);
                END;

                CREATE TRIGGER messages_ad AFTER DELETE ON messages BEGIN
                    INSERT INTO messages_fts(messages_fts, rowid, content, sender_name, session_key)
                    VALUES ('delete', old.id, old.content, old.sender_name, old.session_key);
                END;

                INSERT INTO messages_fts(messages_fts) VALUES('rebuild');
                INSERT INTO settings(key, value) VALUES('messages_fts_v2_ready', '1')
                    ON CONFLICT(key) DO UPDATE SET value = '1';
                ",
            )?;
            tx.commit()?;
        } else {
            conn.execute_batch(
                "
                CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
                    INSERT INTO messages_fts(rowid, content, sender_name, session_key)
                    VALUES (new.id, new.content, new.sender_name, new.session_key);
                END;

                CREATE TRIGGER IF NOT EXISTS messages_au AFTER UPDATE OF content, sender_name, session_key ON messages BEGIN
                    INSERT INTO messages_fts(messages_fts, rowid, content, sender_name, session_key)
                    VALUES ('delete', old.id, old.content, old.sender_name, old.session_key);
                    INSERT INTO messages_fts(rowid, content, sender_name, session_key)
                    VALUES (new.id, new.content, new.sender_name, new.session_key);
                END;

                CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
                    INSERT INTO messages_fts(messages_fts, rowid, content, sender_name, session_key)
                    VALUES ('delete', old.id, old.content, old.sender_name, old.session_key);
                END;
                ",
            )?;
        }
        Ok(())
    }

    /// 幂等清洗历史库中的裸企微 ID、模拟器误写入名、占位群名及底层子会话编号，绝不覆盖人工备注或真实姓名。
    fn backfill_opaque_display_names(&self, conn: &Connection) -> Result<()> {
        let tx = conn.unchecked_transaction()?;
        let settings: AppSettings = tx
            .query_row(
                "SELECT value FROM settings WHERE key = 'app_settings'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();

        // 先清理由旧版联调误写入的 haro_channels 脏联系人记录（手工 manual 备注除外）
        tx.execute(
            "DELETE FROM contacts
             WHERE source = 'haro_channels'
               AND (contact_id LIKE 'sim_%' OR real_name IN ('本地测试', '本地测试窗口'))",
            [],
        )?;

        let owner_label = normalized_owner_label(&settings);
        let mut owner_ids: HashSet<String> = settings.owner_user_ids.iter().cloned().collect();
        for bot in &settings.bots {
            for uid in &bot.owner_user_ids {
                owner_ids.insert(uid.clone());
            }
        }

        let contacts_by_id = load_contacts_map(&tx);

        let sessions: Vec<(String, String, String, String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT session_key, chat_type, chat_id, display_name, trust_tier FROM chat_sessions",
            )?;
            stmt.query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .filter_map(Result::ok)
            .collect()
        };

        for (sk, ct, cid, disp, tier_str) in sessions {
            let is_sim_polluted =
                !cid.starts_with("sim_") && (disp == "本地测试" || disp == "本地测试窗口");
            if !is_opaque_id(&disp, &cid) && !is_sim_polluted {
                continue;
            }
            let target_name = if let Some(c) = contacts_by_id.get(&cid)
                && !c.display_name.trim().is_empty()
                && (c.source == "manual" || !is_opaque_id(&c.display_name, &cid))
            {
                c.display_name.trim().to_string()
            } else if ct == "dm" && (tier_str == "owner" || owner_ids.contains(&cid)) {
                owner_label.clone()
            } else if ct == "dm" {
                friendly_masked_user_label(&cid)
            } else {
                friendly_masked_group_label(&cid, TrustTier::from_str_lossy(&tier_str))
            };
            if target_name != disp {
                tx.execute(
                    "UPDATE chat_sessions SET display_name = ?1 WHERE session_key = ?2",
                    params![target_name, sk],
                )?;
            }
        }

        let sender_pairs: Vec<(String, String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT DISTINCT channel, sender_id, sender_name FROM messages WHERE direction = 'in'",
            )?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .filter_map(Result::ok)
                .collect()
        };

        for (channel, sid, sname) in sender_pairs {
            let is_sim_polluted = channel != "simulator"
                && !sid.starts_with("sim_")
                && (sname == "本地测试" || sname == "本地测试窗口");
            if sname != sid && !is_opaque_id(&sname, &sid) && !is_sim_polluted {
                continue;
            }
            let target_name = if let Some(c) = contacts_by_id.get(&sid)
                && !c.display_name.trim().is_empty()
                && (c.source == "manual" || !is_opaque_id(&c.display_name, &sid))
            {
                c.display_name.trim().to_string()
            } else if owner_ids.contains(&sid) {
                owner_label.clone()
            } else {
                friendly_masked_user_label(&sid)
            };
            if target_name != sname {
                tx.execute(
                    "UPDATE messages SET sender_name = ?1
                     WHERE direction = 'in' AND channel = ?2 AND sender_id = ?3 AND sender_name = ?4",
                    params![target_name, channel, sid, sname],
                )?;
            }
        }

        tx.execute(
            "UPDATE tasks
             SET progress_note = '后台子会话已就绪，开始处理...'
             WHERE progress_note LIKE '子会话已启动（agy:%'
                OR progress_note LIKE '子会话已启动（codex:%'
                OR progress_note LIKE '子会话已启动（claude%'",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }

    // ---------- Settings & Kill Switch ----------

    pub fn load_settings(&self) -> AppSettings {
        let conn = self.conn.lock().unwrap();
        let raw: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'app_settings'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap_or(None);

        let mut settings: AppSettings = raw
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        settings.normalize_bots_preserving_empty();
        // 兼容曾用过旧版默认 bot-wecom-main 直聊、但从未在配置页保存过 app_settings 的老用户：
        // 若库中已存在非模拟器的真实会话或消息记录，自动保留 bot-wecom-main，避免误弹首次引导或与旧会话脱节。
        if settings.bots.is_empty() {
            let has_real_history: bool = conn
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM chat_sessions
                        WHERE session_key NOT LIKE 'dm:sim_%'
                          AND session_key NOT LIKE 'group:sim_%'
                        LIMIT 1
                    ) OR EXISTS(
                        SELECT 1 FROM messages
                        WHERE session_key NOT LIKE 'dm:sim_%'
                          AND session_key NOT LIKE 'group:sim_%'
                        LIMIT 1
                    )",
                    [],
                    |row| row.get::<_, i64>(0).map(|v| v != 0),
                )
                .unwrap_or(false);
            if has_real_history {
                settings.ensure_bots();
                settings.bots[0].id = "bot-wecom-main".into();
            }
        }
        drop(conn);
        settings
    }

    /// Compute the effective worker timeout budget by overlaying optional
    /// `<db_dir>/config.toml` on an in-memory clone without mutating persisted settings.
    pub fn effective_worker_timeout_budget(&self, settings: &AppSettings) -> (Option<u64>, u64) {
        let mut effective = settings.clone();
        if let Some(parent) = self.db_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            effective.apply_worker_timeout_file(&parent.join("config.toml"));
        }
        effective.worker_timeout_budget()
    }

    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        let json = serde_json::to_string(settings)?;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO settings(key, value) VALUES ('app_settings', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![json],
        )?;
        Ok(())
    }

    pub fn is_kill_switch_enabled(&self) -> bool {
        let conn = self.conn.lock().unwrap();
        let val: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'kill_switch'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap_or(None);
        val.as_deref() == Some("true")
    }

    pub fn set_kill_switch(&self, enabled: bool) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO settings(key, value) VALUES ('kill_switch', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![if enabled { "true" } else { "false" }],
        )?;
        Ok(enabled)
    }

    // ---------- Sessions ----------

    pub fn ensure_session(
        &self,
        session_key: &str,
        chat_type: ChatType,
        chat_id: &str,
        display_name: &str,
        default_tier: TrustTier,
    ) -> Result<Session> {
        if let Some(existing) = self.get_session(session_key) {
            if is_opaque_id(&existing.display_name, &existing.chat_id)
                && !display_name.trim().is_empty()
                && !is_opaque_id(display_name, chat_id)
            {
                let conn = self.conn.lock().unwrap();
                let _ = conn.execute(
                    "UPDATE chat_sessions SET display_name = ?1 WHERE session_key = ?2",
                    params![display_name.trim(), session_key],
                );
                drop(conn);
                return Ok(self.get_session(session_key).unwrap_or(existing));
            }
            return Ok(existing);
        }
        let reply_mode = match chat_type {
            ChatType::Group => ReplyMode::MentionOnly,
            ChatType::Dm => ReplyMode::Auto,
        };
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO chat_sessions
             (session_key, chat_type, chat_id, display_name, trust_tier, reply_mode, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                session_key,
                chat_type.as_str(),
                chat_id,
                display_name,
                default_tier.as_str(),
                reply_mode.as_str(),
                ts
            ],
        )?;
        drop(conn);
        Ok(self.get_session(session_key).unwrap())
    }

    pub fn get_session(&self, session_key: &str) -> Option<Session> {
        let conn = self.conn.lock().unwrap();
        let sql = format!("SELECT {SESSION_COLUMNS} FROM chat_sessions WHERE session_key = ?1");
        conn.query_row(&sql, params![session_key], map_session)
            .optional()
            .unwrap_or(None)
    }

    pub fn list_sessions(&self) -> Vec<Session> {
        let conn = self.conn.lock().unwrap();
        let sql = format!(
            "SELECT {SESSION_COLUMNS} FROM chat_sessions ORDER BY updated_at DESC, session_key ASC"
        );
        let mut stmt = conn.prepare(&sql).unwrap();
        stmt.query_map([], map_session)
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    }

    /// 按最近活跃时间倒序分页读取聊天窗口，支持按名称、ID 或会话键搜索。
    pub fn list_sessions_page(
        &self,
        limit: usize,
        offset: usize,
        query: Option<&str>,
    ) -> (Vec<Session>, usize, bool) {
        let conn = self.conn.lock().unwrap();
        let clean_lim = limit.clamp(1, 200);
        let q = query.map(str::trim).unwrap_or("");
        let (where_sql, params_vec): (String, Vec<rusqlite::types::Value>) = if q.is_empty() {
            ("1=1".to_string(), Vec::new())
        } else {
            let pat = format!("%{}%", escape_like_pattern(q));
            (
                "(display_name LIKE ?1 ESCAPE '\\' OR chat_id LIKE ?1 ESCAPE '\\' OR session_key LIKE ?1 ESCAPE '\\')"
                    .to_string(),
                vec![rusqlite::types::Value::Text(pat)],
            )
        };
        let total: usize = {
            let count_sql = format!("SELECT COUNT(*) FROM chat_sessions WHERE {where_sql}");
            let refs: Vec<&dyn rusqlite::ToSql> =
                params_vec.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
            conn.query_row(&count_sql, refs.as_slice(), |r| r.get::<_, i64>(0))
                .unwrap_or(0)
                .max(0) as usize
        };
        let mut page_params = params_vec;
        let lim_idx = page_params.len() + 1;
        page_params.push(rusqlite::types::Value::Integer((clean_lim + 1) as i64));
        let off_idx = page_params.len() + 1;
        page_params.push(rusqlite::types::Value::Integer(offset as i64));
        let sql = format!(
            "SELECT {SESSION_COLUMNS}
             FROM chat_sessions WHERE {where_sql}
             ORDER BY updated_at DESC, session_key ASC
             LIMIT ?{lim_idx} OFFSET ?{off_idx}"
        );
        let refs: Vec<&dyn rusqlite::ToSql> =
            page_params.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
        let mut stmt = conn.prepare(&sql).unwrap();
        let mut items: Vec<Session> = stmt
            .query_map(refs.as_slice(), map_session)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        let has_more = items.len() > clean_lim;
        items.truncate(clean_lim);
        (items, total, has_more)
    }

    /// 只有本机器人收到过真实企微群消息的窗口可以作为跨群候选。
    pub fn received_wecom_groups(&self, bot: &str) -> Result<Vec<Session>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM chat_sessions s
             WHERE s.chat_type='group' AND s.session_key='group:'||s.chat_id
             AND EXISTS (SELECT 1 FROM messages m WHERE m.session_key=s.session_key
               AND m.chat_id=s.chat_id AND m.chat_type='group' AND m.direction='in'
               AND m.sender_id<>m.chat_id AND trim(m.sender_id) NOT IN ('','unknown_user')
               AND m.channel='wecom' AND m.bot_id=?1) ORDER BY s.session_key"
        ))?;
        Ok(stmt.query_map([bot], map_session)?.collect::<rusqlite::Result<_>>()?)
    }

    /// 列出属于指定机器人与入口平台类型的真实聊天窗口（按最近活跃时间倒序，自动排除本地联调 `sim_*` 假窗口）。
    pub fn list_real_sessions_for_bot(
        &self,
        bot_id: &str,
        is_primary_bot: bool,
        channel_kind: &str,
    ) -> Vec<Session> {
        let conn = self.conn.lock().unwrap();
        let clean_bot = bot_id.trim();
        let clean_ch = channel_kind.trim().to_ascii_lowercase();
        let sql = format!(
            "SELECT {SESSION_COLUMNS}
             FROM chat_sessions s
             WHERE s.chat_id NOT LIKE 'sim\\_%' ESCAPE '\\'
               AND s.session_key NOT LIKE 'dm:sim\\_%' ESCAPE '\\'
               AND s.session_key NOT LIKE 'group:sim\\_%' ESCAPE '\\'
               AND s.session_key NOT LIKE 'desktop\\_dm:%' ESCAPE '\\'
               AND (
                 ?3 != 'wecom'
                 OR (
                   s.chat_id NOT LIKE 'tg\\_%' ESCAPE '\\'
                   AND s.session_key NOT LIKE 'dm:tg\\_%' ESCAPE '\\'
                   AND s.session_key NOT LIKE 'group:tg\\_%' ESCAPE '\\'
                 )
               )
               AND (
                 EXISTS (
                   SELECT 1 FROM messages m
                   WHERE m.session_key = s.session_key
                     AND m.channel != 'simulator'
                     AND (
                       m.bot_id = ?1
                       OR (?2 != 0 AND (m.bot_id = '' OR m.bot_id IS NULL))
                     )
                     AND (
                       ?3 = ''
                       OR m.channel = ?3
                       OR (
                         m.direction = 'out'
                         AND m.channel = 'digital_employee'
                         AND ?3 = 'wecom'
                         AND s.chat_id NOT LIKE 'tg\\_%' ESCAPE '\\'
                         AND s.chat_id NOT LIKE 'kook\\_%' ESCAPE '\\'
                       )
                       OR (
                         m.direction = 'out'
                         AND m.channel = 'digital_employee'
                         AND ?3 = 'telegram'
                         AND s.chat_id LIKE 'tg\\_%' ESCAPE '\\'
                       )
                       OR (
                         m.direction = 'out'
                         AND m.channel = 'digital_employee'
                         AND ?3 = 'kook'
                         AND s.chat_id LIKE 'kook\\_%' ESCAPE '\\'
                       )
                     )
                 )
                 OR (
                   ?2 != 0
                   AND (?3 = '' OR ?3 = 'wecom')
                   AND s.chat_id NOT LIKE 'tg\\_%' ESCAPE '\\'
                   AND s.chat_id NOT LIKE 'kook\\_%' ESCAPE '\\'
                   AND NOT EXISTS (
                     SELECT 1 FROM messages m2 WHERE m2.session_key = s.session_key
                   )
                 )
                 OR (
                   ?2 != 0
                   AND ?3 = 'telegram'
                   AND s.chat_id LIKE 'tg\\_%' ESCAPE '\\'
                   AND NOT EXISTS (
                     SELECT 1 FROM messages m2 WHERE m2.session_key = s.session_key
                   )
                 )
                 OR (
                   ?2 != 0
                   AND ?3 = 'kook'
                   AND s.chat_id LIKE 'kook\\_%' ESCAPE '\\'
                   AND NOT EXISTS (
                     SELECT 1 FROM messages m2 WHERE m2.session_key = s.session_key
                   )
                 )
               )
             ORDER BY s.updated_at DESC, s.session_key ASC
             LIMIT 300"
        );
        let Ok(mut stmt) = conn.prepare(&sql) else {
            return Vec::new();
        };
        stmt.query_map(
            params![clean_bot, if is_primary_bot { 1 } else { 0 }, clean_ch],
            map_session,
        )
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    /// 批量解析各会话所属入口平台（优先 `tg_` 前缀判定为 `telegram`，否则查最近一条非 `digital_employee`/`simulator` 消息的 `channel`，缺省 `wecom`）。
    pub fn session_channels_by_keys(&self, session_keys: &[&str]) -> HashMap<String, String> {
        let mut out = HashMap::with_capacity(session_keys.len());
        if session_keys.is_empty() {
            return out;
        }
        let conn = self.conn.lock().unwrap();
        let Ok(mut stmt) = conn.prepare(
            "SELECT channel FROM messages
             WHERE session_key = ?1
               AND channel != ''
               AND channel != 'digital_employee'
               AND channel != 'simulator'
               AND channel != 'desktop'
             ORDER BY id DESC
             LIMIT 1",
        ) else {
            return out;
        };
        for sk in session_keys {
            let trimmed = sk.trim();
            if trimmed.is_empty() {
                continue;
            }
            if crate::is_desktop_dm_session_key(trimmed) {
                out.insert(trimmed.to_string(), "desktop".to_string());
                continue;
            }
            if let Some(inferred) = crate::infer_channel_kind_from_session_key(trimmed) {
                out.insert(trimmed.to_string(), inferred.as_str().to_string());
                continue;
            }
            let detected: Option<String> = stmt
                .query_row(params![trimmed], |r| r.get(0))
                .optional()
                .ok()
                .flatten();
            out.insert(
                trimmed.to_string(),
                detected
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "wecom".to_string()),
            );
        }
        out
    }

    /// 列出聊天工作台可见的会话列表：支持按机器人归属筛选（主机器人兼容历史空 bot_id）及排除本地联调 `sim_*` 假账号。
    pub fn list_sessions_for_chat_view(
        &self,
        bot_id: Option<&str>,
        is_primary_bot: bool,
        exclude_simulator: bool,
    ) -> Vec<Session> {
        let conn = self.conn.lock().unwrap();
        let scoped_bot = normalize_scope_filter(bot_id);
        let mut clauses: Vec<String> = vec!["1=1".to_string()];
        let mut params_vec: Vec<rusqlite::types::Value> = Vec::new();

        if exclude_simulator {
            clauses.push(
                "s.chat_id NOT LIKE 'sim\\_%' ESCAPE '\\'
                 AND s.session_key NOT LIKE 'dm:sim\\_%' ESCAPE '\\'
                 AND s.session_key NOT LIKE 'group:sim\\_%' ESCAPE '\\'"
                    .to_string(),
            );
        }

        if let Some(bid) = scoped_bot {
            let bot_idx = push_sql_param(&mut params_vec, rusqlite::types::Value::Text(bid.to_string()));
            let primary_idx = push_sql_param(
                &mut params_vec,
                rusqlite::types::Value::Integer(if is_primary_bot { 1 } else { 0 }),
            );
            let sim_clause = if exclude_simulator {
                "AND m.channel != 'simulator'"
            } else {
                ""
            };
            let desktop_sk = crate::desktop_dm_session_key(bid);
            let desktop_idx = push_sql_param(&mut params_vec, rusqlite::types::Value::Text(desktop_sk));
            clauses.push(format!(
                "(s.session_key NOT LIKE 'desktop\\_dm:%' ESCAPE '\\' OR s.session_key = ?{desktop_idx})"
            ));
            clauses.push(format!(
                "(EXISTS (
                    SELECT 1 FROM messages m
                    WHERE m.session_key = s.session_key
                      {sim_clause}
                      AND (
                        m.bot_id = ?{bot_idx}
                        OR (?{primary_idx} != 0 AND (m.bot_id = '' OR m.bot_id IS NULL))
                      )
                 )
                 OR s.session_key = ?{desktop_idx}
                 OR (
                    ?{primary_idx} != 0
                    AND s.session_key NOT LIKE 'desktop\\_dm:%' ESCAPE '\\'
                    AND NOT EXISTS (
                      SELECT 1 FROM messages m2 WHERE m2.session_key = s.session_key
                    )
                 ))"
            ));
        } else if exclude_simulator {
            clauses.push(
                "(NOT EXISTS (SELECT 1 FROM messages m0 WHERE m0.session_key = s.session_key)
                  OR EXISTS (SELECT 1 FROM messages m1 WHERE m1.session_key = s.session_key AND m1.channel != 'simulator'))"
                    .to_string(),
            );
        }

        let where_sql = clauses.join(" AND ");
        let sql = format!(
            "SELECT {SESSION_COLUMNS}
             FROM chat_sessions s
             WHERE {where_sql}
             ORDER BY s.updated_at DESC, s.session_key ASC
             LIMIT 400"
        );
        let refs: Vec<&dyn rusqlite::ToSql> =
            params_vec.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
        let Ok(mut stmt) = conn.prepare(&sql) else {
            return Vec::new();
        };
        stmt.query_map(refs.as_slice(), map_session)
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    /// 批量查出指定会话在当前机器人视角下的最新一条消息，复预编译单条索引 `LIMIT 1` 查询，避免全表扫描与排序。
    pub fn latest_messages_by_sessions(
        &self,
        session_keys: &[&str],
        bot_id: Option<&str>,
        is_primary_bot: bool,
        exclude_simulator: bool,
    ) -> HashMap<String, Message> {
        let mut unique: Vec<String> = session_keys
            .iter()
            .map(|k| k.trim())
            .filter(|k| !k.is_empty())
            .map(str::to_string)
            .collect();
        unique.sort();
        unique.dedup();
        if unique.is_empty() {
            return HashMap::new();
        }
        let scoped_bot = normalize_scope_filter(bot_id);
        let conn = self.conn.lock().unwrap();
        let mut map = HashMap::new();

        let mut clauses = vec!["session_key = ?1".to_string()];
        if exclude_simulator {
            clauses.push("channel != 'simulator'".to_string());
        }
        if scoped_bot.is_some() {
            if is_primary_bot {
                clauses.push("(bot_id = ?2 OR bot_id = '' OR bot_id IS NULL)".to_string());
            } else {
                clauses.push("bot_id = ?2".to_string());
            }
        }
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS}
             FROM messages
             WHERE {}
             ORDER BY created_at DESC, id DESC
             LIMIT 1",
            clauses.join(" AND ")
        );
        let Ok(mut stmt) = conn.prepare(&sql) else {
            return map;
        };

        for sk in unique {
            let row = if let Some(bid) = scoped_bot {
                stmt.query_row(params![sk.as_str(), bid], map_message)
                    .optional()
            } else {
                stmt.query_row(params![sk.as_str()], map_message).optional()
            };
            if let Ok(Some(msg)) = row {
                map.insert(msg.session_key.clone(), msg);
            }
        }
        map
    }

    pub fn sessions_map_by_keys(&self, keys: &[&str]) -> HashMap<String, Session> {
        let mut unique: Vec<String> = keys
            .iter()
            .map(|k| k.trim())
            .filter(|k| !k.is_empty())
            .map(str::to_string)
            .collect();
        unique.sort();
        unique.dedup();
        if unique.is_empty() {
            return HashMap::new();
        }
        let conn = self.conn.lock().unwrap();
        let mut map = HashMap::new();
        for chunk in unique.chunks(100) {
            let placeholders = (1..=chunk.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "SELECT {SESSION_COLUMNS}
                 FROM chat_sessions WHERE session_key IN ({placeholders})"
            );
            let refs: Vec<&dyn rusqlite::ToSql> =
                chunk.iter().map(|k| k as &dyn rusqlite::ToSql).collect();
            if let Ok(mut stmt) = conn.prepare(&sql) {
                for sess in stmt
                    .query_map(refs.as_slice(), map_session)
                    .unwrap()
                    .filter_map(Result::ok)
                {
                    map.insert(sess.session_key.clone(), sess);
                }
            }
        }
        map
    }

    pub fn update_session(
        &self,
        session_key: &str,
        trust_tier: Option<TrustTier>,
        reply_mode: Option<ReplyMode>,
        harness_session_id: Option<Option<&str>>,
    ) -> Option<Session> {
        let current = self.get_session(session_key)?;
        let tier = trust_tier.unwrap_or(current.trust_tier);
        let mode = reply_mode.unwrap_or(current.reply_mode);
        let sid_changed = match harness_session_id {
            Some(opt) => opt != current.harness_session_id.as_deref(),
            None => false,
        };
        let sid: Option<String> = match harness_session_id {
            Some(opt) => opt.map(str::to_string),
            None => current.harness_session_id,
        };
        let mcp_sig = if sid_changed {
            None
        } else {
            current.mcp_schema_sig
        };
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        let _ = conn.execute(
            "UPDATE chat_sessions
             SET trust_tier = ?1, reply_mode = ?2, harness_session_id = ?3, mcp_schema_sig = ?4, updated_at = ?5
             WHERE session_key = ?6",
            params![tier.as_str(), mode.as_str(), sid, mcp_sig, ts, session_key],
        );
        drop(conn);
        self.get_session(session_key)
    }

    pub fn update_session_memory_hash(&self, session_key: &str, memory_hash: &str) {
        let conn = self.conn.lock().unwrap();
        let _ = conn.execute(
            "UPDATE chat_sessions SET last_memory_hash = ?1 WHERE session_key = ?2",
            params![memory_hash, session_key],
        );
    }

    /// 读取指定 `(bot_id, session_key)` 的独立总管引擎绑定（优先 `bot_session_bindings`，主机器人平滑兼容旧 `chat_sessions`）。
    pub fn get_bot_session_binding(
        &self,
        bot_id: &str,
        is_primary_bot: bool,
        session_key: &str,
    ) -> BotSessionBinding {
        let bid = bot_id.trim();
        let sk = session_key.trim();
        if sk.is_empty() {
            return BotSessionBinding::default();
        }
        let conn = self.conn.lock().unwrap();
        let mut result = BotSessionBinding::default();
        let mut found_bot_row = false;
        if !bid.is_empty()
            && let Ok(Some(row)) = conn
                .query_row(
                    "SELECT harness_session_id, last_memory_hash, mcp_schema_sig, mcp_relay_at
                     FROM bot_session_bindings
                     WHERE bot_id = ?1 AND session_key = ?2",
                    params![bid, sk],
                    |r| {
                        Ok(BotSessionBinding {
                            harness_session_id: r.get(0)?,
                            last_memory_hash: r.get(1)?,
                            mcp_schema_sig: r.get(2)?,
                            mcp_relay_at: r.get(3)?,
                        })
                    },
                )
                .optional()
        {
            result = row;
            found_bot_row = true;
        }
        // 主机器人或专属本地会话平滑承接历史 chat_sessions 绑定，确保升级零丢失上下文与冷却时间
        if (is_primary_bot || crate::is_desktop_dm_session_key(sk))
            && let Ok(Some(legacy)) = conn
                .query_row(
                    "SELECT harness_session_id, last_memory_hash, mcp_schema_sig, mcp_relay_at
                     FROM chat_sessions
                     WHERE session_key = ?1",
                    params![sk],
                    |r| {
                        Ok(BotSessionBinding {
                            harness_session_id: r.get(0)?,
                            last_memory_hash: r.get(1)?,
                            mcp_schema_sig: r.get(2)?,
                            mcp_relay_at: r.get(3)?,
                        })
                    },
                )
                .optional()
        {
            if !found_bot_row {
                return legacy;
            }
            if result.harness_session_id.is_none() {
                result.harness_session_id = legacy.harness_session_id;
            }
            if result.last_memory_hash.is_none() {
                result.last_memory_hash = legacy.last_memory_hash;
            }
            if result.mcp_schema_sig.is_none() {
                result.mcp_schema_sig = legacy.mcp_schema_sig;
            }
            if result.mcp_relay_at.is_none() {
                result.mcp_relay_at = legacy.mcp_relay_at;
            }
        }
        result
    }

    /// 按 `(bot_id, session_key)` 执行 CAS 总管会话绑定更新，防止多机器人共享同一主人私聊时互相覆写 `harness_session_id`。
    #[allow(clippy::too_many_arguments)]
    pub fn compare_bot_session_binding_with_mcp(
        &self,
        bot_id: &str,
        is_primary_bot: bool,
        session_key: &str,
        previous: Option<&str>,
        next: Option<&str>,
        mcp_schema_sig: Option<&str>,
        mcp_relay_at: Option<i64>,
    ) -> Result<bool> {
        let bid = bot_id.trim();
        let sk = session_key.trim();
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();

        let existing: Option<(Option<String>, Option<String>, Option<i64>)> = if !bid.is_empty() {
            conn.query_row(
                "SELECT harness_session_id, mcp_schema_sig, mcp_relay_at
                 FROM bot_session_bindings
                 WHERE bot_id = ?1 AND session_key = ?2",
                params![bid, sk],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
        } else {
            None
        };

        let legacy_sid: Option<String> = if is_primary_bot || crate::is_desktop_dm_session_key(sk) {
            conn.query_row(
                "SELECT harness_session_id FROM chat_sessions WHERE session_key = ?1",
                params![sk],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
        } else {
            None
        };

        let current_sid = match &existing {
            Some((Some(sid), _, _)) => Some(sid.as_str()),
            _ => legacy_sid.as_deref(),
        };
        if current_sid != previous {
            return Ok(false);
        }

        let next_mcp_sig = if mcp_schema_sig.is_some() {
            mcp_schema_sig.map(str::to_string)
        } else if current_sid == next {
            existing.as_ref().and_then(|(_, sig, _)| sig.clone())
        } else {
            None
        };
        let next_relay_at = mcp_relay_at.or_else(|| existing.as_ref().and_then(|(_, _, r)| *r));

        if !bid.is_empty() {
            conn.execute(
                "INSERT INTO bot_session_bindings
                 (bot_id, session_key, harness_session_id, last_memory_hash, mcp_schema_sig, mcp_relay_at, updated_at)
                 VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6)
                 ON CONFLICT(bot_id, session_key) DO UPDATE SET
                   harness_session_id = excluded.harness_session_id,
                   last_memory_hash = NULL,
                   mcp_schema_sig = excluded.mcp_schema_sig,
                   mcp_relay_at = COALESCE(excluded.mcp_relay_at, bot_session_bindings.mcp_relay_at),
                   updated_at = excluded.updated_at",
                params![bid, sk, next, next_mcp_sig, next_relay_at, ts],
            )?;
        }

        if is_primary_bot || crate::is_desktop_dm_session_key(sk) {
            let _ = conn.execute(
                "UPDATE chat_sessions
                 SET harness_session_id = ?2,
                     last_memory_hash = NULL,
                     mcp_schema_sig = ?3,
                     mcp_relay_at = COALESCE(?4, mcp_relay_at),
                     updated_at = ?5
                 WHERE session_key = ?1",
                params![sk, next, next_mcp_sig, next_relay_at, ts],
            );
        }
        Ok(true)
    }

    pub fn update_bot_session_memory_hash(
        &self,
        bot_id: &str,
        is_primary_bot: bool,
        session_key: &str,
        memory_hash: &str,
    ) {
        let bid = bot_id.trim();
        let sk = session_key.trim();
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        if !bid.is_empty() {
            if is_primary_bot || crate::is_desktop_dm_session_key(sk) {
                let _ = conn.execute(
                    "INSERT INTO bot_session_bindings
                     (bot_id, session_key, harness_session_id, last_memory_hash, mcp_schema_sig, mcp_relay_at, updated_at)
                     VALUES (
                       ?1, ?2,
                       (SELECT harness_session_id FROM chat_sessions WHERE session_key = ?2),
                       ?3,
                       (SELECT mcp_schema_sig FROM chat_sessions WHERE session_key = ?2),
                       (SELECT mcp_relay_at FROM chat_sessions WHERE session_key = ?2),
                       ?4
                     )
                     ON CONFLICT(bot_id, session_key) DO UPDATE SET
                       last_memory_hash = excluded.last_memory_hash,
                       updated_at = excluded.updated_at",
                    params![bid, sk, memory_hash, ts],
                );
            } else {
                let _ = conn.execute(
                    "INSERT INTO bot_session_bindings
                     (bot_id, session_key, last_memory_hash, updated_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(bot_id, session_key) DO UPDATE SET
                       last_memory_hash = excluded.last_memory_hash,
                       updated_at = excluded.updated_at",
                    params![bid, sk, memory_hash, ts],
                );
            }
        }
        if is_primary_bot || crate::is_desktop_dm_session_key(sk) {
            let _ = conn.execute(
                "UPDATE chat_sessions SET last_memory_hash = ?1 WHERE session_key = ?2",
                params![memory_hash, sk],
            );
        }
    }

    pub fn mark_bot_session_mcp_sig(
        &self,
        bot_id: &str,
        is_primary_bot: bool,
        session_key: &str,
        expected_sid: &str,
        mcp_schema_sig: Option<&str>,
    ) -> Result<bool> {
        let bid = bot_id.trim();
        let sk = session_key.trim();
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        let mut changed = false;
        if !bid.is_empty() {
            changed = conn.execute(
                "UPDATE bot_session_bindings
                 SET mcp_schema_sig = ?3, updated_at = ?4
                 WHERE bot_id = ?1 AND session_key = ?2 AND harness_session_id = ?5",
                params![bid, sk, mcp_schema_sig, ts, expected_sid],
            )? == 1;
        }
        if is_primary_bot || crate::is_desktop_dm_session_key(sk) {
            let legacy_changed = conn.execute(
                "UPDATE chat_sessions
                 SET mcp_schema_sig = ?3, updated_at = ?4
                 WHERE session_key = ?1 AND harness_session_id = ?2",
                params![sk, expected_sid, mcp_schema_sig, ts],
            )? == 1;
            changed = changed || legacy_changed;
        }
        Ok(changed)
    }

    pub fn touch_bot_session_mcp_relay_at(
        &self,
        bot_id: &str,
        is_primary_bot: bool,
        session_key: &str,
        ts_ms: i64,
    ) -> Result<bool> {
        let bid = bot_id.trim();
        let sk = session_key.trim();
        let conn = self.conn.lock().unwrap();
        let mut changed = false;
        if !bid.is_empty() {
            changed = conn.execute(
                "INSERT INTO bot_session_bindings (bot_id, session_key, mcp_relay_at, updated_at)
                 VALUES (?1, ?2, ?3, ?3)
                 ON CONFLICT(bot_id, session_key) DO UPDATE SET mcp_relay_at = excluded.mcp_relay_at",
                params![bid, sk, ts_ms],
            )? > 0;
        }
        if is_primary_bot || crate::is_desktop_dm_session_key(sk) {
            let legacy_changed = conn.execute(
                "UPDATE chat_sessions SET mcp_relay_at = ?2 WHERE session_key = ?1",
                params![sk, ts_ms],
            )? == 1;
            changed = changed || legacy_changed;
        }
        Ok(changed)
    }

    pub fn update_session_display_name(
        &self,
        session_key: &str,
        display_name: &str,
    ) -> Option<Session> {
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        let changed = conn
            .execute(
                "UPDATE chat_sessions SET display_name = ?1, updated_at = ?2 WHERE session_key = ?3",
                params![display_name.trim(), ts, session_key],
            )
            .unwrap_or(0);
        drop(conn);
        if changed == 0 {
            return None;
        }
        self.get_session(session_key)
    }

    // ---------- Contacts & Friendly Names ----------

    pub fn list_contacts(&self) -> Vec<Contact> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT contact_id, kind, display_name, real_name, note, source, updated_at
                 FROM contacts ORDER BY updated_at DESC, contact_id ASC",
            )
            .unwrap();
        stmt.query_map([], map_contact)
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    }

    /// 分页读取联系人/群名录，支持按昵称、真实名或备注模糊筛选。
    pub fn list_contacts_page(
        &self,
        limit: usize,
        offset: usize,
        query: Option<&str>,
    ) -> (Vec<Contact>, usize, bool) {
        let conn = self.conn.lock().unwrap();
        let clean_lim = limit.clamp(1, 200);
        let q = query.map(str::trim).unwrap_or("");
        let (where_sql, params_vec): (String, Vec<rusqlite::types::Value>) = if q.is_empty() {
            ("1=1".to_string(), Vec::new())
        } else {
            let pat = format!("%{}%", escape_like_pattern(q));
            (
                "(display_name LIKE ?1 ESCAPE '\\' OR real_name LIKE ?1 ESCAPE '\\' OR note LIKE ?1 ESCAPE '\\' OR contact_id LIKE ?1 ESCAPE '\\')"
                    .to_string(),
                vec![rusqlite::types::Value::Text(pat)],
            )
        };
        let total: usize = {
            let count_sql = format!("SELECT COUNT(*) FROM contacts WHERE {where_sql}");
            let refs: Vec<&dyn rusqlite::ToSql> =
                params_vec.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
            conn.query_row(&count_sql, refs.as_slice(), |r| r.get::<_, i64>(0))
                .unwrap_or(0)
                .max(0) as usize
        };
        let mut page_params = params_vec;
        let lim_idx = page_params.len() + 1;
        page_params.push(rusqlite::types::Value::Integer((clean_lim + 1) as i64));
        let off_idx = page_params.len() + 1;
        page_params.push(rusqlite::types::Value::Integer(offset as i64));
        let sql = format!(
            "SELECT contact_id, kind, display_name, real_name, note, source, updated_at
             FROM contacts WHERE {where_sql}
             ORDER BY updated_at DESC, contact_id ASC
             LIMIT ?{lim_idx} OFFSET ?{off_idx}"
        );
        let refs: Vec<&dyn rusqlite::ToSql> =
            page_params.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
        let mut stmt = conn.prepare(&sql).unwrap();
        let mut items: Vec<Contact> = stmt
            .query_map(refs.as_slice(), map_contact)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        let has_more = items.len() > clean_lim;
        items.truncate(clean_lim);
        (items, total, has_more)
    }

    pub fn contacts_map(&self) -> HashMap<String, Contact> {
        let conn = self.conn.lock().unwrap();
        load_contacts_map(&conn)
    }

    pub fn get_contact(&self, contact_id: &str) -> Option<Contact> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT contact_id, kind, display_name, real_name, note, source, updated_at
             FROM contacts WHERE contact_id = ?1",
            params![contact_id],
            map_contact,
        )
        .optional()
        .unwrap_or(None)
    }

    /// 桌面端/主人手工起备注或清空备注，并同步回填会话名称与历史入站消息发送人。
    pub fn upsert_contact_manual(
        &self,
        contact_id: &str,
        kind: &str,
        display_name: &str,
        note: Option<&str>,
    ) -> Result<Option<Contact>> {
        let cid = contact_id.trim();
        let clean_name = display_name.trim();
        let clean_kind = if kind.trim() == "group" { "group" } else { "user" };
        let ts = now_ms();
        let settings = self.load_settings();
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;

        let existing: Option<Contact> = tx
            .query_row(
                "SELECT contact_id, kind, display_name, real_name, note, source, updated_at
                 FROM contacts WHERE contact_id = ?1",
                params![cid],
                map_contact,
            )
            .optional()?;

        let result_contact = if clean_name.is_empty() {
            // 清空手动备注：若有真实名称则恢复为真实名称，否则移除记录并重算默认称呼
            let next_contact = if let Some(prev) = existing
                && !prev.real_name.trim().is_empty()
            {
                tx.execute(
                    "UPDATE contacts SET display_name = real_name, note = COALESCE(?1, note), source = 'wecom_api', updated_at = ?2 WHERE contact_id = ?3",
                    params![note.map(str::trim), ts, cid],
                )?;
                tx.query_row(
                    "SELECT contact_id, kind, display_name, real_name, note, source, updated_at
                     FROM contacts WHERE contact_id = ?1",
                    params![cid],
                    map_contact,
                )
                .optional()?
            } else {
                tx.execute("DELETE FROM contacts WHERE contact_id = ?1", params![cid])?;
                None
            };

            let fallback_name = if let Some(ref c) = next_contact {
                c.display_name.clone()
            } else if clean_kind == "group" {
                let tier = tx
                    .query_row(
                        "SELECT trust_tier FROM chat_sessions WHERE chat_id = ?1 AND chat_type = 'group' LIMIT 1",
                        params![cid],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                    .map(|s| TrustTier::from_str_lossy(&s))
                    .unwrap_or(TrustTier::Internal);
                friendly_masked_group_label(cid, tier)
            } else if settings.is_owner_any(cid) {
                normalized_owner_label(&settings)
            } else {
                friendly_masked_user_label(cid)
            };

            sync_contact_name_rows(&tx, cid, clean_kind, &fallback_name)?;
            next_contact
        } else {
            let real_name = existing.as_ref().map(|c| c.real_name.clone()).unwrap_or_default();
            let next_note = note
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|| existing.as_ref().map(|c| c.note.clone()).unwrap_or_default());

            tx.execute(
                "INSERT INTO contacts (contact_id, kind, display_name, real_name, note, source, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'manual', ?6)
                 ON CONFLICT(contact_id) DO UPDATE SET
                   kind = excluded.kind,
                   display_name = excluded.display_name,
                   note = excluded.note,
                   source = 'manual',
                   updated_at = excluded.updated_at",
                params![cid, clean_kind, clean_name, real_name, next_note, ts],
            )?;

            sync_contact_name_rows(&tx, cid, clean_kind, clean_name)?;

            tx.query_row(
                "SELECT contact_id, kind, display_name, real_name, note, source, updated_at
                 FROM contacts WHERE contact_id = ?1",
                params![cid],
                map_contact,
            )
            .optional()?
        };

        tx.commit()?;
        Ok(result_contact)
    }

    /// 写入企微渠道或自建应用 API 查到的真实姓名/群名：若已有人工备注则仅保存 real_name 不覆盖手工备注。
    pub fn upsert_contact_real_name(
        &self,
        contact_id: &str,
        kind: &str,
        real_name: &str,
        source: &str,
    ) -> Result<Option<Contact>> {
        let cid = contact_id.trim();
        let clean_real = real_name.trim();
        if cid.is_empty() || clean_real.is_empty() || is_opaque_id(clean_real, cid) {
            return Ok(self.get_contact(cid));
        }
        let clean_kind = if kind.trim() == "group" { "group" } else { "user" };
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;

        let existing: Option<Contact> = tx
            .query_row(
                "SELECT contact_id, kind, display_name, real_name, note, source, updated_at
                 FROM contacts WHERE contact_id = ?1",
                params![cid],
                map_contact,
            )
            .optional()?;

        let is_manual = existing.as_ref().is_some_and(|c| c.source == "manual");
        if is_manual {
            tx.execute(
                "UPDATE contacts SET real_name = ?1, updated_at = ?2 WHERE contact_id = ?3",
                params![clean_real, ts, cid],
            )?;
        } else {
            tx.execute(
                "INSERT INTO contacts (contact_id, kind, display_name, real_name, note, source, updated_at)
                 VALUES (?1, ?2, ?3, ?3, '', ?4, ?5)
                 ON CONFLICT(contact_id) DO UPDATE SET
                   kind = excluded.kind,
                   display_name = excluded.display_name,
                   real_name = excluded.real_name,
                   source = excluded.source,
                   updated_at = excluded.updated_at",
                params![cid, clean_kind, clean_real, source, ts],
            )?;
            sync_contact_name_rows(&tx, cid, clean_kind, clean_real)?;
        }

        let saved = tx
            .query_row(
                "SELECT contact_id, kind, display_name, real_name, note, source, updated_at
                 FROM contacts WHERE contact_id = ?1",
                params![cid],
                map_contact,
            )
            .optional()?;
        tx.commit()?;
        Ok(saved)
    }

    /// 当主人称呼配置更新时，同步刷新未手工改过备注的主人会话与历史消息发信人名称。
    pub fn refresh_owner_names(&self, settings: &AppSettings) -> Result<usize> {
        let owner_label = normalized_owner_label(settings);
        let mut owner_ids: HashSet<String> = settings.owner_user_ids.iter().cloned().collect();
        for bot in &settings.bots {
            for uid in &bot.owner_user_ids {
                owner_ids.insert(uid.clone());
            }
        }
        if owner_ids.is_empty() {
            return Ok(0);
        }

        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let contacts_by_id = load_contacts_map(&tx);
        let mut msg_updated = 0usize;

        for oid in owner_ids {
            if let Some(c) = contacts_by_id.get(&oid)
                && (c.source == "manual" || !c.real_name.trim().is_empty())
            {
                continue;
            }
            tx.execute(
                "UPDATE chat_sessions SET display_name = ?1
                 WHERE chat_type = 'dm' AND chat_id = ?2",
                params![owner_label, oid],
            )?;
            msg_updated += tx.execute(
                "UPDATE messages SET sender_name = ?1
                 WHERE direction = 'in' AND sender_id = ?2 AND sender_name != ?1",
                params![owner_label, oid],
            )?;
        }

        tx.commit()?;
        Ok(msg_updated)
    }

    /// 列出所有可能需要补全企微真名的联系人/群 ID（排除 sim_、内置账号及已有人工/API 名称的记录）。
    pub fn list_syncable_contact_targets(&self, force: bool) -> Vec<(String, String)> {
        let conn = self.conn.lock().unwrap();
        let contacts_by_id = load_contacts_map(&conn);
        let mut seen = HashSet::new();
        let mut targets = Vec::new();

        let mut push_target = |id: String, kind: &str| {
            let cid = id.trim().to_string();
            if cid.is_empty()
                || cid.starts_with("sim_")
                || cid.starts_with("tg_")
                || cid.starts_with("kook_")
                || matches!(
                    cid.as_str(),
                    "digital_employee" | "owner_app" | "simulator" | "unknown_user"
                )
            {
                return;
            }
            if !force
                && let Some(c) = contacts_by_id.get(&cid)
                && !c.real_name.trim().is_empty()
            {
                return;
            }
            if seen.insert((cid.clone(), kind.to_string())) {
                targets.push((cid, kind.to_string()));
            }
        };

        if let Ok(mut stmt) = conn.prepare("SELECT chat_id, chat_type FROM chat_sessions") {
            let rows: Vec<(String, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .filter_map(Result::ok)
                .collect();
            for (cid, ct) in rows {
                let kind = if ct == "group" { "group" } else { "user" };
                push_target(cid, kind);
            }
        }
        if let Ok(mut stmt) =
            conn.prepare("SELECT DISTINCT sender_id FROM messages WHERE direction = 'in'")
        {
            let rows: Vec<String> = stmt
                .query_map([], |r| r.get(0))
                .unwrap()
                .filter_map(Result::ok)
                .collect();
            for sid in rows {
                push_target(sid, "user");
            }
        }
        targets
    }

    // ---------- Messages ----------

    #[allow(clippy::too_many_arguments)]
    pub fn insert_message(
        &self,
        msg_uid: &str,
        channel: &str,
        chat_type: ChatType,
        chat_id: &str,
        session_key: &str,
        sender_id: &str,
        sender_name: &str,
        direction: &str,
        content: &str,
        is_mentioned: bool,
    ) -> Option<Message> {
        self.insert_message_full(
            msg_uid,
            channel,
            "",
            chat_type,
            chat_id,
            session_key,
            sender_id,
            sender_name,
            direction,
            content,
            is_mentioned,
            "text",
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_message_for_bot(
        &self,
        msg_uid: &str,
        channel: &str,
        bot_id: &str,
        chat_type: ChatType,
        chat_id: &str,
        session_key: &str,
        sender_id: &str,
        sender_name: &str,
        direction: &str,
        content: &str,
        is_mentioned: bool,
    ) -> Option<Message> {
        self.insert_message_full(
            msg_uid,
            channel,
            bot_id,
            chat_type,
            chat_id,
            session_key,
            sender_id,
            sender_name,
            direction,
            content,
            is_mentioned,
            "text",
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_message_with_media(
        &self,
        msg_uid: &str,
        channel: &str,
        chat_type: ChatType,
        chat_id: &str,
        session_key: &str,
        sender_id: &str,
        sender_name: &str,
        direction: &str,
        content: &str,
        is_mentioned: bool,
        msg_type: &str,
        media_meta: Option<&serde_json::Value>,
    ) -> Option<Message> {
        self.insert_message_full(
            msg_uid,
            channel,
            "",
            chat_type,
            chat_id,
            session_key,
            sender_id,
            sender_name,
            direction,
            content,
            is_mentioned,
            msg_type,
            media_meta,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_message_with_media_for_bot(
        &self,
        msg_uid: &str,
        channel: &str,
        bot_id: &str,
        chat_type: ChatType,
        chat_id: &str,
        session_key: &str,
        sender_id: &str,
        sender_name: &str,
        direction: &str,
        content: &str,
        is_mentioned: bool,
        msg_type: &str,
        media_meta: Option<&serde_json::Value>,
    ) -> Option<Message> {
        self.insert_message_full(
            msg_uid,
            channel,
            bot_id,
            chat_type,
            chat_id,
            session_key,
            sender_id,
            sender_name,
            direction,
            content,
            is_mentioned,
            msg_type,
            media_meta,
            None,
        )
    }

    /// 统一底层消息入库入口，支持显式 `bot_id` 与可选自定义时间戳（用于历史回放与压测构造）。
    #[allow(clippy::too_many_arguments)]
    pub fn insert_message_full(
        &self,
        msg_uid: &str,
        channel: &str,
        bot_id: &str,
        chat_type: ChatType,
        chat_id: &str,
        session_key: &str,
        sender_id: &str,
        sender_name: &str,
        direction: &str,
        content: &str,
        is_mentioned: bool,
        msg_type: &str,
        media_meta: Option<&serde_json::Value>,
        created_at_override: Option<i64>,
    ) -> Option<Message> {
        let ts = created_at_override.unwrap_or_else(now_ms);
        let clean_bot = bot_id.trim();
        let meta_raw = media_meta.and_then(|v| serde_json::to_string(v).ok());
        let conn = self.conn.lock().unwrap();
        let inserted = conn
            .execute(
                "INSERT OR IGNORE INTO messages
                 (msg_uid, channel, bot_id, chat_type, chat_id, session_key, sender_id, sender_name, direction, content, is_mentioned, created_at, msg_type, media_meta)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    msg_uid,
                    channel,
                    clean_bot,
                    chat_type.as_str(),
                    chat_id,
                    session_key,
                    sender_id,
                    sender_name,
                    direction,
                    content,
                    if is_mentioned { 1 } else { 0 },
                    ts,
                    msg_type,
                    meta_raw
                ],
            )
            .unwrap_or(0);
        if inserted == 0 {
            return None;
        }
        let id = conn.last_insert_rowid();
        let _ = conn.execute(
            "UPDATE chat_sessions SET updated_at = ?1 WHERE session_key = ?2 AND updated_at < ?1",
            params![ts, session_key],
        );
        Some(Message {
            id,
            msg_uid: msg_uid.into(),
            channel: channel.into(),
            bot_id: clean_bot.into(),
            chat_type,
            chat_id: chat_id.into(),
            session_key: session_key.into(),
            sender_id: sender_id.into(),
            sender_name: sender_name.into(),
            direction: direction.into(),
            content: content.into(),
            is_mentioned,
            created_at: ts,
            msg_type: msg_type.into(),
            media_meta: media_meta.cloned(),
        })
    }

    /// 毫秒级查询某会话最近一条带 `bot_id` 的消息归属（进程重启后无需全量缓存即可精准路由回信）。
    pub fn latest_session_bot_id(&self, session_key: &str) -> Option<String> {
        let sk = session_key.trim();
        if sk.is_empty() {
            return None;
        }
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT bot_id FROM messages WHERE session_key = ?1 AND bot_id != '' ORDER BY id DESC LIMIT 1",
            params![sk],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .unwrap_or(None)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    }

    pub fn get_message_by_uid(&self, msg_uid: &str) -> Option<Message> {
        let conn = self.conn.lock().unwrap();
        let sql = format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE msg_uid = ?1");
        conn.query_row(&sql, params![msg_uid], map_message)
            .optional()
            .unwrap_or(None)
    }

    pub fn recent_messages(&self, session_key: Option<&str>, limit: usize) -> Vec<Message> {
        let (items, _, _, _) = self.recent_messages_page(session_key, None, None, limit);
        items
    }

    /// 按 `(bot_id, session_key)` 拉取指定机器人的近期上下文消息（主机器人兼容历史空 `bot_id`），彻底防止多机器人上下文串台。
    pub fn recent_messages_for_bot(
        &self,
        bot_id: &str,
        is_primary_bot: bool,
        session_key: &str,
        limit: usize,
    ) -> Vec<Message> {
        let clean_lim = limit.clamp(1, 300);
        let sk = session_key.trim();
        let bid = bot_id.trim();
        if sk.is_empty() {
            return Vec::new();
        }
        let conn = self.conn.lock().unwrap();
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS}
             FROM messages
             WHERE session_key = ?1
               AND (
                 bot_id = ?2
                 OR (?3 != 0 AND (bot_id = '' OR bot_id IS NULL))
               )
             ORDER BY id DESC
             LIMIT ?4"
        );
        let Ok(mut stmt) = conn.prepare(&sql) else {
            return Vec::new();
        };
        let mut items: Vec<Message> = stmt
            .query_map(
                params![sk, bid, if is_primary_bot { 1 } else { 0 }, clean_lim as i64],
                map_message,
            )
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default();
        items.reverse();
        items
    }

    /// 游标分页拉取消息（返回时间正序切片、`has_more`、`next_before_id` 与匹配总数）。
    /// 当携带 `query` 时自动启用 `messages_fts` `trigram` 检索并用 `LIKE` 兜底短词和特殊符号。
    pub fn recent_messages_page(
        &self,
        session_key: Option<&str>,
        before_id: Option<i64>,
        query: Option<&str>,
        limit: usize,
    ) -> (Vec<Message>, bool, Option<i64>, usize) {
        let clean_lim = limit.clamp(1, 300);
        let conn = self.conn.lock().unwrap();
        let (base_where, base_params) = build_message_filter_sql(session_key, None, query);
        let total = count_messages_where(&conn, &base_where, &base_params);
        let mut page_params = base_params;
        let mut page_where = base_where;
        if let Some(bid) = before_id.filter(|v| *v > 0) {
            let idx = page_params.len() + 1;
            page_params.push(rusqlite::types::Value::Integer(bid));
            page_where.push_str(&format!(" AND id < ?{idx}"));
        }
        let mut items = fetch_messages_slice(
            &conn,
            &page_where,
            page_params,
            "id DESC",
            clean_lim + 1,
        );
        let has_more = items.len() > clean_lim;
        items.truncate(clean_lim);
        let next_before_id = if has_more {
            items.last().map(|m| m.id)
        } else {
            None
        };
        items.reverse();
        (items, has_more, next_before_id, total)
    }

    /// 按单月时间窗口 `[month_start_ms, month_end_ms)` 走索引聚合有消息日期，并返回全库最近及跨月相邻有消息日期。
    pub fn query_messages_calendar(
        &self,
        month: Option<&str>,
        tz_offset_minutes: i32,
        session_key: Option<&str>,
        bot_id: Option<&str>,
        query: Option<&str>,
    ) -> Result<MessagesCalendarResult> {
        self.query_messages_calendar_scoped(
            month,
            tz_offset_minutes,
            session_key,
            bot_id,
            false,
            false,
            query,
        )
    }

    /// 带主机器人历史空 `bot_id` 兼容与模拟器过滤选项的月历聚合查询。
    #[allow(clippy::too_many_arguments)]
    pub fn query_messages_calendar_scoped(
        &self,
        month: Option<&str>,
        tz_offset_minutes: i32,
        session_key: Option<&str>,
        bot_id: Option<&str>,
        include_unassigned_bot: bool,
        exclude_simulator: bool,
        query: Option<&str>,
    ) -> Result<MessagesCalendarResult> {
        let tz_off = clamp_tz_offset_minutes(tz_offset_minutes);
        let off_ms = i64::from(tz_off) * 60_000;
        let (filter_where, filter_params) = build_message_filter_sql_scoped(
            session_key,
            bot_id,
            include_unassigned_bot,
            exclude_simulator,
            query,
        );
        let conn = self.conn.lock().unwrap();

        let requested_month = month.map(str::trim).filter(|s| !s.is_empty());
        let is_search = query.map(str::trim).is_some_and(|s| !s.is_empty());
        // 显式指定月份且处于搜索态时，跳过全库最新命中时间戳查询，避免多一次全文扫描
        let latest_ts = if requested_month.is_some() && is_search {
            None
        } else {
            query_edge_created_at(&conn, &filter_where, &filter_params, None, true)
        };
        let latest_date = latest_ts.and_then(|ts| local_date_from_ms(ts, tz_off));

        let target_month = if let Some(m) = requested_month {
            m.to_string()
        } else if let Some(ref ld) = latest_date {
            ld[..7].to_string()
        } else {
            local_date_from_ms(now_ms(), tz_off)
                .map(|d| d[..7].to_string())
                .unwrap_or_else(|| "2026-01".to_string())
        };
        let (canon_month, month_start_ms, month_end_ms) =
            parse_month_bounds_ms(&target_month, tz_off)?;

        let mut day_params = filter_params.clone();
        let off_idx = push_sql_param(&mut day_params, rusqlite::types::Value::Integer(off_ms));
        let start_idx = push_sql_param(&mut day_params, rusqlite::types::Value::Integer(month_start_ms));
        let end_idx = push_sql_param(&mut day_params, rusqlite::types::Value::Integer(month_end_ms));
        let day_sql = format!(
            "SELECT
                CASE
                    WHEN (created_at + ?{off_idx}) >= 0 THEN (created_at + ?{off_idx}) / {DAY_MS}
                    ELSE ((created_at + ?{off_idx}) - {adj}) / {DAY_MS}
                END AS epoch_day,
                COUNT(*) AS cnt
             FROM messages
             WHERE {filter_where} AND created_at >= ?{start_idx} AND created_at < ?{end_idx}
             GROUP BY epoch_day
             ORDER BY epoch_day ASC",
            adj = DAY_MS - 1
        );
        let refs: Vec<&dyn rusqlite::ToSql> =
            day_params.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
        let mut stmt = conn.prepare(&day_sql)?;
        let mut days = Vec::new();
        let mut month_total = 0usize;
        let rows = stmt.query_map(refs.as_slice(), |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })?;
        for row in rows.filter_map(Result::ok) {
            let (epoch_day, cnt_raw) = row;
            if let Some(dt) = DateTime::from_timestamp(epoch_day.saturating_mul(86_400), 0) {
                let cnt = cnt_raw.max(0) as usize;
                month_total += cnt;
                days.push(CalendarDayCount {
                    date: dt.format("%Y-%m-%d").to_string(),
                    count: cnt,
                });
            }
        }

        let prev_month_last_date = query_edge_created_at(
            &conn,
            &filter_where,
            &filter_params,
            Some(("<", month_start_ms)),
            true,
        )
        .and_then(|ts| local_date_from_ms(ts, tz_off));

        let next_month_first_date = query_edge_created_at(
            &conn,
            &filter_where,
            &filter_params,
            Some((">=", month_end_ms)),
            false,
        )
        .and_then(|ts| local_date_from_ms(ts, tz_off));

        Ok(MessagesCalendarResult {
            month: canon_month,
            days,
            month_total,
            latest_date,
            prev_month_last_date,
            next_month_first_date,
        })
    }

    /// 统一的高性能按天切片 / 上下文跳转 / 全局 FTS5 分页检索入口。
    #[allow(clippy::too_many_arguments)]
    pub fn query_messages_window(
        &self,
        session_key: Option<&str>,
        bot_id: Option<&str>,
        date: Option<&str>,
        around_id: Option<i64>,
        before_created_at: Option<i64>,
        before_id: Option<i64>,
        after_created_at: Option<i64>,
        after_id: Option<i64>,
        query: Option<&str>,
        tz_offset_minutes: i32,
        limit: usize,
    ) -> Result<MessagesWindowResult> {
        self.query_messages_window_scoped(
            session_key,
            bot_id,
            false,
            false,
            date,
            around_id,
            before_created_at,
            before_id,
            after_created_at,
            after_id,
            query,
            tz_offset_minutes,
            limit,
        )
    }

    /// 带主机器人历史空 `bot_id` 兼容与模拟器过滤选项的消息切片/连续流检索入口。
    #[allow(clippy::too_many_arguments)]
    pub fn query_messages_window_scoped(
        &self,
        session_key: Option<&str>,
        bot_id: Option<&str>,
        include_unassigned_bot: bool,
        exclude_simulator: bool,
        date: Option<&str>,
        around_id: Option<i64>,
        before_created_at: Option<i64>,
        before_id: Option<i64>,
        after_created_at: Option<i64>,
        after_id: Option<i64>,
        query: Option<&str>,
        tz_offset_minutes: i32,
        limit: usize,
    ) -> Result<MessagesWindowResult> {
        let tz_off = clamp_tz_offset_minutes(tz_offset_minutes);
        let clean_query = query.map(str::trim).filter(|s| !s.is_empty());
        let clean_date = date.map(str::trim).filter(|s| !s.is_empty());

        if let Some(q_text) = clean_query {
            let clean_lim = limit.clamp(1, 200);
            let (mut base_where, mut base_params) = build_message_filter_sql_scoped(
                session_key,
                bot_id,
                include_unassigned_bot,
                exclude_simulator,
                Some(q_text),
            );
            let mut resolved_date = None;
            if let Some(d_str) = clean_date {
                let (canon_date, ds, de) = parse_date_bounds_ms(d_str, tz_off)?;
                resolved_date = Some(canon_date);
                let s_idx = push_sql_param(&mut base_params, rusqlite::types::Value::Integer(ds));
                let e_idx = push_sql_param(&mut base_params, rusqlite::types::Value::Integer(de));
                base_where.push_str(&format!(" AND created_at >= ?{s_idx} AND created_at < ?{e_idx}"));
            }
            let conn = self.conn.lock().unwrap();
            let total = count_messages_where(&conn, &base_where, &base_params);
            let mut page_where = base_where;
            let mut page_params = base_params;
            append_before_cursor(&mut page_where, &mut page_params, before_created_at, before_id);
            let mut items = fetch_messages_slice(
                &conn,
                &page_where,
                page_params,
                "created_at DESC, id DESC",
                clean_lim + 1,
            );
            let has_more_older = items.len() > clean_lim;
            items.truncate(clean_lim);
            let next_before_id = if has_more_older {
                items.last().map(|m| m.id)
            } else {
                None
            };
            let next_before_created_at = if has_more_older {
                items.last().map(|m| m.created_at)
            } else {
                None
            };
            return Ok(MessagesWindowResult {
                items,
                has_more: has_more_older,
                has_more_older,
                has_more_newer: false,
                next_before_id,
                next_before_created_at,
                next_after_id: None,
                next_after_created_at: None,
                total,
                date: resolved_date,
                anchor_id: None,
            });
        }

        if clean_date.is_some() || around_id.filter(|v| *v > 0).is_some() {
            let clean_lim = limit.clamp(1, 200);
            let (scope_where, scope_params) = build_message_filter_sql_scoped(
                session_key,
                bot_id,
                include_unassigned_bot,
                exclude_simulator,
                None,
            );
            let conn = self.conn.lock().unwrap();

            let target_anchor: Option<(i64, i64)> = if let Some(aid) = around_id.filter(|v| *v > 0) {
                let mut a_params = scope_params.clone();
                let id_idx = push_sql_param(&mut a_params, rusqlite::types::Value::Integer(aid));
                let a_sql = format!(
                    "SELECT id, created_at FROM messages WHERE id = ?{id_idx} AND {scope_where}"
                );
                let refs: Vec<&dyn rusqlite::ToSql> =
                    a_params.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
                conn.query_row(&a_sql, refs.as_slice(), |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?
            } else {
                None
            };

            let date_to_parse = if let Some(d_str) = clean_date {
                d_str.to_string()
            } else if let Some((_, ats)) = target_anchor {
                local_date_from_ms(ats, tz_off)
                    .ok_or_else(|| anyhow!("无法解析目标消息日期"))?
            } else {
                local_date_from_ms(now_ms(), tz_off)
                    .ok_or_else(|| anyhow!("无法获取当前日期"))?
            };
            let (canon_date, day_start_ms, day_end_ms) =
                parse_date_bounds_ms(&date_to_parse, tz_off)?;

            let (day_where, day_params) = append_day_window_bounds(
                &scope_where,
                &scope_params,
                day_start_ms,
                (day_end_ms, false),
            );
            let total = count_messages_where(&conn, &day_where, &day_params);

            if let Some((aid, ats)) =
                target_anchor.filter(|(_, ats)| *ats >= day_start_ms && *ats < day_end_ms)
            {
                let half = (clean_lim / 2).max(1);
                let rest = clean_lim.saturating_sub(half);

                let (mut older_where, mut older_params) = append_day_window_bounds(
                    &scope_where,
                    &scope_params,
                    day_start_ms,
                    (ats, true),
                );
                let ats_idx = push_sql_param(&mut older_params, rusqlite::types::Value::Integer(ats));
                let aid_idx = push_sql_param(&mut older_params, rusqlite::types::Value::Integer(aid));
                older_where.push_str(&format!(" AND (created_at, id) <= (?{ats_idx}, ?{aid_idx})"));
                let mut older = fetch_messages_slice(
                    &conn,
                    &older_where,
                    older_params,
                    "created_at DESC, id DESC",
                    half + 1,
                );
                let has_more_older = older.len() > half;
                older.truncate(half);
                older.reverse();

                let (newer, has_more_newer) = if rest > 0 {
                    let (mut newer_where, mut newer_params) = append_day_window_bounds(
                        &scope_where,
                        &scope_params,
                        day_start_ms.max(ats),
                        (day_end_ms, false),
                    );
                    let n_ats_idx =
                        push_sql_param(&mut newer_params, rusqlite::types::Value::Integer(ats));
                    let n_aid_idx =
                        push_sql_param(&mut newer_params, rusqlite::types::Value::Integer(aid));
                    newer_where.push_str(&format!(
                        " AND (created_at, id) > (?{n_ats_idx}, ?{n_aid_idx})"
                    ));
                    let mut n_items = fetch_messages_slice(
                        &conn,
                        &newer_where,
                        newer_params,
                        "created_at ASC, id ASC",
                        rest + 1,
                    );
                    let more_n = n_items.len() > rest;
                    n_items.truncate(rest);
                    (n_items, more_n)
                } else {
                    let more_n = exists_in_day_after(
                        &conn,
                        &scope_where,
                        &scope_params,
                        day_start_ms,
                        day_end_ms,
                        ats,
                        aid,
                    );
                    (Vec::new(), more_n)
                };

                let mut combined = older;
                combined.extend(newer);
                return Ok(build_day_window_result(
                    combined,
                    has_more_older,
                    has_more_newer,
                    total,
                    canon_date,
                    Some(aid),
                ));
            }

            if let (Some(ac), Some(ai)) = (after_created_at, after_id.filter(|v| *v > 0)) {
                let (mut newer_where, mut newer_params) = append_day_window_bounds(
                    &scope_where,
                    &scope_params,
                    day_start_ms.max(ac),
                    (day_end_ms, false),
                );
                let ac_idx = push_sql_param(&mut newer_params, rusqlite::types::Value::Integer(ac));
                let ai_idx = push_sql_param(&mut newer_params, rusqlite::types::Value::Integer(ai));
                newer_where.push_str(&format!(" AND (created_at, id) > (?{ac_idx}, ?{ai_idx})"));
                let mut items = fetch_messages_slice(
                    &conn,
                    &newer_where,
                    newer_params,
                    "created_at ASC, id ASC",
                    clean_lim + 1,
                );
                let has_more_newer = items.len() > clean_lim;
                items.truncate(clean_lim);
                let has_more_older = items
                    .first()
                    .is_some_and(|first| {
                        exists_in_day_before(
                            &conn,
                            &scope_where,
                            &scope_params,
                            day_start_ms,
                            day_end_ms,
                            first.created_at,
                            first.id,
                        )
                    });
                return Ok(build_day_window_result(
                    items,
                    has_more_older,
                    has_more_newer,
                    total,
                    canon_date,
                    None,
                ));
            }

            let has_before = before_created_at.is_some() || before_id.is_some_and(|v| v > 0);
            let upper_bound = before_created_at
                .map(|bc| (bc.min(day_end_ms.saturating_sub(1)), true))
                .unwrap_or((day_end_ms, false));
            let (mut older_where, mut older_params) = append_day_window_bounds(
                &scope_where,
                &scope_params,
                day_start_ms,
                upper_bound,
            );
            append_before_cursor(&mut older_where, &mut older_params, before_created_at, before_id);
            let mut items = fetch_messages_slice(
                &conn,
                &older_where,
                older_params,
                "created_at DESC, id DESC",
                clean_lim + 1,
            );
            let has_more_older = items.len() > clean_lim;
            items.truncate(clean_lim);
            items.reverse();
            let has_more_newer = if has_before {
                items.last().is_some_and(|last| {
                    exists_in_day_after(
                        &conn,
                        &scope_where,
                        &scope_params,
                        day_start_ms,
                        day_end_ms,
                        last.created_at,
                        last.id,
                    )
                })
            } else {
                false
            };
            return Ok(build_day_window_result(
                items,
                has_more_older,
                has_more_newer,
                total,
                canon_date,
                None,
            ));
        }

        let clean_lim = limit.clamp(1, 200);
        let (base_where, base_params) = build_message_filter_sql_scoped(
            session_key,
            bot_id,
            include_unassigned_bot,
            exclude_simulator,
            None,
        );
        let conn = self.conn.lock().unwrap();
        let total = count_messages_where(&conn, &base_where, &base_params);

        // 连续流正向翻页（DOM 达到上限裁掉底部后点击「加载更晚消息」）
        if let (Some(ac), Some(ai)) = (after_created_at, after_id.filter(|v| *v > 0)) {
            let mut newer_where = base_where.clone();
            let mut newer_params = base_params.clone();
            let ac_idx = push_sql_param(&mut newer_params, rusqlite::types::Value::Integer(ac));
            let ai_idx = push_sql_param(&mut newer_params, rusqlite::types::Value::Integer(ai));
            newer_where.push_str(&format!(" AND (created_at, id) > (?{ac_idx}, ?{ai_idx})"));
            let mut items = fetch_messages_slice(
                &conn,
                &newer_where,
                newer_params,
                "created_at ASC, id ASC",
                clean_lim + 1,
            );
            let has_more_newer = items.len() > clean_lim;
            items.truncate(clean_lim);
            let has_more_older = items.first().is_some_and(|first| {
                let mut older_where = base_where.clone();
                let mut older_params = base_params.clone();
                let fc_idx =
                    push_sql_param(&mut older_params, rusqlite::types::Value::Integer(first.created_at));
                let fi_idx = push_sql_param(&mut older_params, rusqlite::types::Value::Integer(first.id));
                older_where.push_str(&format!(" AND (created_at, id) < (?{fc_idx}, ?{fi_idx})"));
                exists_messages_where(&conn, &older_where, &older_params)
            });
            let next_before_id = if has_more_older {
                items.first().map(|m| m.id)
            } else {
                None
            };
            let next_before_created_at = if has_more_older {
                items.first().map(|m| m.created_at)
            } else {
                None
            };
            let next_after_id = if has_more_newer {
                items.last().map(|m| m.id)
            } else {
                None
            };
            let next_after_created_at = if has_more_newer {
                items.last().map(|m| m.created_at)
            } else {
                None
            };
            return Ok(MessagesWindowResult {
                items,
                has_more: has_more_older,
                has_more_older,
                has_more_newer,
                next_before_id,
                next_before_created_at,
                next_after_id,
                next_after_created_at,
                total,
                date: None,
                anchor_id: None,
            });
        }

        let has_before = before_created_at.is_some() || before_id.is_some_and(|v| v > 0);
        let mut page_where = base_where.clone();
        let mut page_params = base_params.clone();
        append_before_cursor(&mut page_where, &mut page_params, before_created_at, before_id);
        let mut items = fetch_messages_slice(
            &conn,
            &page_where,
            page_params,
            "created_at DESC, id DESC",
            clean_lim + 1,
        );
        let has_more_older = items.len() > clean_lim;
        items.truncate(clean_lim);
        items.reverse();
        let has_more_newer = if has_before {
            items.last().is_some_and(|last| {
                let mut newer_where = base_where.clone();
                let mut newer_params = base_params.clone();
                let lc_idx =
                    push_sql_param(&mut newer_params, rusqlite::types::Value::Integer(last.created_at));
                let li_idx = push_sql_param(&mut newer_params, rusqlite::types::Value::Integer(last.id));
                newer_where.push_str(&format!(" AND (created_at, id) > (?{lc_idx}, ?{li_idx})"));
                exists_messages_where(&conn, &newer_where, &newer_params)
            })
        } else {
            false
        };
        let next_before_id = if has_more_older {
            items.first().map(|m| m.id)
        } else {
            None
        };
        let next_before_created_at = if has_more_older {
            items.first().map(|m| m.created_at)
        } else {
            None
        };
        let next_after_id = if has_more_newer {
            items.last().map(|m| m.id)
        } else {
            None
        };
        let next_after_created_at = if has_more_newer {
            items.last().map(|m| m.created_at)
        } else {
            None
        };
        Ok(MessagesWindowResult {
            items,
            has_more: has_more_older,
            has_more_older,
            has_more_newer,
            next_before_id,
            next_before_created_at,
            next_after_id,
            next_after_created_at,
            total,
            date: None,
            anchor_id: None,
        })
    }

    pub fn search_messages(&self, query: &str, limit: usize) -> Vec<Message> {
        let terms: Vec<&str> = query.split_whitespace().filter(|s| !s.is_empty()).collect();
        if terms.is_empty() {
            return Vec::new();
        }
        let clean_lim = limit.clamp(1, 300);
        let conn = self.conn.lock().unwrap();
        let (where_sql, params_vec) = build_message_filter_sql(None, None, Some(query));
        fetch_messages_slice(&conn, &where_sql, params_vec, "id DESC", clean_lim)
    }

    /// 清理超期冷数据并回收上限之外的历史组织事件明细与已缺失原文件资源的大段摘录；
    /// 核心任务、史诗目标/结论、会话关联与汇总记录永久保留。
    pub fn prune_cold_records(&self, retention_days: u64, now_ms: i64) -> Result<(usize, usize)> {
        let days = retention_days.clamp(7, 3650) as i64;
        let cutoff_ms = now_ms.saturating_sub(days * 86_400_000);
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;

        let deleted_events = tx.execute(
            "DELETE FROM organization_events
             WHERE state <> 'pending'
               AND event_type <> 'catalog_consolidated'
               AND (
                   updated_at < ?1
                   OR event_id NOT IN (
                       SELECT event_id FROM organization_events
                       WHERE state <> 'pending'
                       ORDER BY event_id DESC LIMIT 2000
                   )
               )
               AND NOT (
                   event_type = 'archive_sync'
                   AND event_id = (
                       SELECT MAX(x.event_id)
                       FROM organization_events x
                       WHERE x.object_kind = organization_events.object_kind
                         AND x.object_id = organization_events.object_id
                         AND x.event_type = 'archive_sync'
                   )
               )",
            params![cutoff_ms],
        )?;

        let trimmed_excerpts = tx.execute(
            "UPDATE epic_resources
             SET excerpt = substr(CASE WHEN length(summary) > 0 THEN summary ELSE excerpt END, 1, 1024)
             WHERE resource_state = 'missing'
               AND updated_at < ?1
               AND length(excerpt) > 1024
               AND (
                   task_id IS NULL
                   OR EXISTS (
                       SELECT 1 FROM tasks t
                       WHERE t.task_id = epic_resources.task_id
                         AND t.status IN ('done', 'failed', 'cancelled')
                   )
               )",
            params![cutoff_ms],
        )?;

        tx.commit()?;
        Ok((deleted_events, trimmed_excerpts))
    }

    // ---------- Tasks ----------

    #[allow(clippy::too_many_arguments)]
    pub fn create_task(
        &self,
        task_id: &str,
        title: &str,
        prompt: &str,
        visibility: &str,
        worker_engine: HarnessKind,
        workspace_path: &str,
        created_by_session: &str,
        initial_status: &str,
        initial_note: &str,
    ) -> Result<Task> {
        self.create_task_classified(task_id,title,prompt,visibility,worker_engine,workspace_path,created_by_session,initial_status,initial_note,None,None,None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_task_classified(
        &self,
        task_id: &str,
        title: &str,
        prompt: &str,
        visibility: &str,
        worker_engine: HarnessKind,
        workspace_path: &str,
        created_by_session: &str,
        initial_status: &str,
        initial_note: &str,
        classification: Option<&serde_json::Value>,
        context_mode: Option<&str>,
        message_span: Option<(i64, i64)>,
    ) -> Result<Task> {
        self.create_task_classified_inner(
            task_id,
            title,
            prompt,
            visibility,
            worker_engine,
            None,
            None,
            false,
            workspace_path,
            created_by_session,
            initial_status,
            initial_note,
            classification,
            None,
            context_mode,
            message_span,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_task_with_backend_classification(
        &self,
        task_id: &str,
        title: &str,
        prompt: &str,
        visibility: &str,
        worker_engine: HarnessKind,
        workspace_path: &str,
        created_by_session: &str,
        initial_status: &str,
        initial_note: &str,
        caller_classification: Option<&serde_json::Value>,
        backend_ai_classification: Option<&serde_json::Value>,
        context_mode: Option<&str>,
        message_span: Option<(i64, i64)>,
    ) -> Result<Task> {
        self.create_task_classified_inner(
            task_id,
            title,
            prompt,
            visibility,
            worker_engine,
            None,
            None,
            false,
            workspace_path,
            created_by_session,
            initial_status,
            initial_note,
            caller_classification,
            backend_ai_classification,
            context_mode,
            message_span,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_task_with_route_and_classification(
        &self,
        task_id: &str,
        title: &str,
        prompt: &str,
        visibility: &str,
        worker_engine: HarnessKind,
        worker_model: Option<&str>,
        worker_reasoning_effort: Option<&str>,
        workspace_path: &str,
        created_by_session: &str,
        initial_status: &str,
        initial_note: &str,
        caller_classification: Option<&serde_json::Value>,
        backend_ai_classification: Option<&serde_json::Value>,
        context_mode: Option<&str>,
        message_span: Option<(i64, i64)>,
    ) -> Result<Task> {
        self.create_task_classified_inner(
            task_id,
            title,
            prompt,
            visibility,
            worker_engine,
            worker_model,
            worker_reasoning_effort,
            false,
            workspace_path,
            created_by_session,
            initial_status,
            initial_note,
            caller_classification,
            backend_ai_classification,
            context_mode,
            message_span,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_task_with_route_and_sandbox(
        &self,
        task_id: &str,
        title: &str,
        prompt: &str,
        visibility: &str,
        worker_engine: HarnessKind,
        worker_model: Option<&str>,
        worker_reasoning_effort: Option<&str>,
        readonly_sandbox: bool,
        workspace_path: &str,
        created_by_session: &str,
        initial_status: &str,
        initial_note: &str,
        caller_classification: Option<&serde_json::Value>,
        backend_ai_classification: Option<&serde_json::Value>,
        context_mode: Option<&str>,
        message_span: Option<(i64, i64)>,
    ) -> Result<Task> {
        self.create_task_classified_inner(
            task_id,
            title,
            prompt,
            visibility,
            worker_engine,
            worker_model,
            worker_reasoning_effort,
            readonly_sandbox,
            workspace_path,
            created_by_session,
            initial_status,
            initial_note,
            caller_classification,
            backend_ai_classification,
            context_mode,
            message_span,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn create_task_classified_inner(
        &self,
        task_id: &str,
        title: &str,
        prompt: &str,
        visibility: &str,
        worker_engine: HarnessKind,
        worker_model: Option<&str>,
        worker_reasoning_effort: Option<&str>,
        readonly_sandbox: bool,
        workspace_path: &str,
        created_by_session: &str,
        initial_status: &str,
        initial_note: &str,
        caller_classification: Option<&serde_json::Value>,
        backend_ai_classification: Option<&serde_json::Value>,
        context_mode: Option<&str>,
        message_span: Option<(i64, i64)>,
    ) -> Result<Task> {
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        let mut tx = conn.unchecked_transaction()?;
        let next_short_id: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(short_id), 0) + 1 FROM tasks WHERE short_id > 0",
                [],
                |r| r.get(0),
            )
            .unwrap_or(1);
        let clean_model = worker_model.map(str::trim).filter(|s| !s.is_empty());
        let clean_effort = worker_reasoning_effort
            .map(str::trim)
            .filter(|s| !s.is_empty());
        tx.execute(
            "INSERT INTO tasks
             (task_id, short_id, title, prompt, visibility, worker_engine, worker_model, worker_reasoning_effort, readonly_sandbox, workspace_path, status, progress_note, created_by_session, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                task_id,
                next_short_id,
                title,
                prompt,
                visibility,
                worker_engine.as_str(),
                clean_model,
                clean_effort,
                if readonly_sandbox { 1 } else { 0 },
                workspace_path,
                initial_status,
                initial_note,
                created_by_session,
                ts,
                ts
            ],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO task_subscriptions (task_id, session_key, notified) VALUES (?1, ?2, 0)",
            params![task_id, created_by_session],
        )?;
        if let Some(cls) = caller_classification {
            crate::catalog::assign_dispatch(&tx, task_id, Some(cls))?;
        } else if let Some(ai_cls) = backend_ai_classification {
            let ai_ok = {
                let mut sp = tx.savepoint()?;
                match crate::catalog::assign_backend_ai_classification(&sp, task_id, ai_cls) {
                    Ok(()) => {
                        sp.commit()?;
                        true
                    }
                    Err(err) => {
                        eprintln!(
                            "[catalog] 后端 AI 语义归类落库失败，平滑回退确定性直建 ({task_id}): {err}"
                        );
                        sp.rollback()?;
                        false
                    }
                }
            };
            if !ai_ok {
                crate::catalog::assign_dispatch(&tx, task_id, None)?;
            }
        } else {
            crate::catalog::assign_dispatch(&tx, task_id, None)?;
        }
        crate::catalog::link_dispatch_segment(&tx, task_id, message_span)?;
        let context_mode=context_mode.unwrap_or("summary_first");
        anyhow::ensure!(matches!(context_mode,"summary_first"|"none"),"400:召回模式不支持");
        tx.execute("INSERT INTO settings(key,value) VALUES(?1,?2)",params![format!("catalog_context_mode:{task_id}"),context_mode])?;
        tx.commit()?;
        drop(conn);
        Ok(self.get_task(task_id).unwrap())
    }

    pub fn get_task(&self, task_id: &str) -> Option<Task> {
        let conn = self.conn.lock().unwrap();
        Self::task_with_subscribers(&conn, task_id)
    }

    fn task_with_subscribers(conn: &Connection, task_id: &str) -> Option<Task> {
        let sql = format!("SELECT {TASK_COLUMNS} FROM tasks WHERE task_id = ?1");
        let mut task = conn
            .query_row(&sql, params![task_id], map_task)
            .optional()
            .unwrap_or(None)?;
        task.subscribers = load_subscribers(&conn, &task.task_id);
        Some(task)
    }

    /// 兼容解析 `#21` / `＃21` / `21` 短号与底层长 `task_id`（精确 task_id 优先）。
    pub fn resolve_task_ref(&self, ref_str: &str) -> Option<Task> {
        let trimmed = ref_str.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(exact) = self.get_task(trimmed) {
            return Some(exact);
        }
        let num_str = trimmed
            .strip_prefix('#')
            .or_else(|| trimmed.strip_prefix('＃'))
            .unwrap_or(trimmed)
            .trim();
        if !num_str.is_empty()
            && num_str.bytes().all(|b| b.is_ascii_digit())
            && let Ok(short_id) = num_str.parse::<i64>()
            && short_id > 0
        {
            let conn = self.conn.lock().unwrap();
            let sql = format!("SELECT {TASK_COLUMNS} FROM tasks WHERE short_id = ?1");
            let mut task = conn
                .query_row(&sql, params![short_id], map_task)
                .optional()
                .unwrap_or(None)?;
            task.subscribers = load_subscribers(&conn, &task.task_id);
            return Some(task);
        }
        None
    }

    pub fn list_tasks_for_tier(&self, tier: TrustTier, include_finished: bool) -> Vec<Task> {
        let conn = self.conn.lock().unwrap();
        let vis = visibility_sql_clause(tier);
        let status_clause = if include_finished {
            "1=1"
        } else {
            "status IN ('queued', 'running', 'waiting_approval')"
        };
        let sql = format!(
            "SELECT {TASK_COLUMNS} FROM tasks WHERE ({vis}) AND ({status_clause}) ORDER BY updated_at DESC LIMIT 60"
        );
        let mut stmt = conn.prepare(&sql).unwrap();
        let mut rows: Vec<Task> = stmt
            .query_map([], map_task)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        load_subscribers_for_tasks(&conn, &mut rows);
        rows
    }

    /// 供桌面看板展示使用：优先保证活跃与未归档任务完整返回，最多拉取近 `limit` 条。
    pub fn list_tasks_for_board(&self, tier: TrustTier, limit: usize) -> Vec<Task> {
        let conn = self.conn.lock().unwrap();
        let vis = visibility_sql_clause(tier);
        let sql = format!(
            "SELECT {TASK_COLUMNS} FROM tasks
             WHERE ({vis})
             ORDER BY
               CASE WHEN status IN ('queued', 'running', 'waiting_approval') THEN 0 ELSE 1 END ASC,
               archived ASC,
               updated_at DESC
             LIMIT ?1"
        );
        let mut stmt = conn.prepare(&sql).unwrap();
        let mut rows: Vec<Task> = stmt
            .query_map(params![limit as i64], map_task)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        load_subscribers_for_tasks(&conn, &mut rows);
        rows
    }

    /// 批量读取指定 task_id 列表的任务详情（含订阅者），避免外层关联查询 N+1 锁表。
    pub fn get_tasks_map_by_ids(&self, task_ids: &[String]) -> HashMap<String, Task> {
        let mut unique: Vec<&str> = Vec::new();
        let mut seen = HashSet::new();
        for tid in task_ids {
            let trimmed = tid.trim();
            if !trimmed.is_empty() && seen.insert(trimmed) {
                unique.push(trimmed);
            }
        }
        if unique.is_empty() {
            return HashMap::new();
        }
        let conn = self.conn.lock().unwrap();
        let mut tasks = Vec::new();
        for chunk in unique.chunks(500) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!("SELECT {TASK_COLUMNS} FROM tasks WHERE task_id IN ({placeholders})");
            let Ok(mut stmt) = conn.prepare(&sql) else {
                continue;
            };
            let params: Vec<&dyn rusqlite::ToSql> =
                chunk.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            if let Ok(rows) = stmt.query_map(params.as_slice(), map_task) {
                tasks.extend(rows.filter_map(Result::ok));
            }
        }
        load_subscribers_for_tasks(&conn, &mut tasks);
        tasks.into_iter().map(|t| (t.task_id.clone(), t)).collect()
    }

    /// 按短号、长编号或关键词检索任务历史（用于总管查历史/查进度）。
    pub fn search_tasks_for_tier(&self, query: &str, tier: TrustTier, limit: usize) -> Vec<Task> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        if let Some(exact) = self.resolve_task_ref(trimmed)
            && tier.can_access_visibility(&exact.visibility)
        {
            return vec![exact];
        }
        let pattern = format!("%{trimmed}%");
        let conn = self.conn.lock().unwrap();
        let vis = visibility_sql_clause(tier);
        let sql = format!(
            "SELECT {TASK_COLUMNS} FROM tasks
             WHERE ({vis}) AND (task_id LIKE ?1 OR title LIKE ?1 OR result_summary LIKE ?1 OR progress_note LIKE ?1)
             ORDER BY updated_at DESC LIMIT ?2"
        );
        let mut stmt = conn.prepare(&sql).unwrap();
        let mut rows: Vec<Task> = stmt
            .query_map(params![pattern, limit as i64], map_task)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        load_subscribers_for_tasks(&conn, &mut rows);
        rows
    }

    /// 列出所有任务（仅用于空间治理引擎核对工作区活跃引用与缓冲期，绝不截断）。
    pub fn list_all_tasks_for_maintenance(&self) -> Vec<Task> {
        let conn = self.conn.lock().unwrap();
        let sql = format!("SELECT {TASK_COLUMNS} FROM tasks ORDER BY created_at ASC");
        let mut stmt = conn.prepare(&sql).unwrap();
        stmt.query_map([], map_task)
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    }

    /// 列出满足自动归档条件的终态未归档任务（排除正在执行的活跃任务）。
    pub fn list_auto_archive_candidates(
        &self,
        cutoff_ms: i64,
        active_runtime_ids: &[String],
    ) -> Vec<Task> {
        let conn = self.conn.lock().unwrap();
        let sql = format!(
            "SELECT {TASK_COLUMNS} FROM tasks
             WHERE status IN ('done', 'failed', 'cancelled')
               AND archived = 0
               AND updated_at <= ?1
             ORDER BY updated_at ASC"
        );
        let mut stmt = conn.prepare(&sql).unwrap();
        stmt.query_map(params![cutoff_ms], map_task)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|t| !active_runtime_ids.iter().any(|id| id == &t.task_id))
            .collect()
    }

    /// 写入一条空间治理 / 自动归档审计日志（保留最近 500 条防止无限膨胀）。
    #[allow(clippy::too_many_arguments)]
    pub fn record_maintenance_log(
        &self,
        trigger_kind: &str,
        action_kind: &str,
        task_id: Option<&str>,
        target_path: &str,
        freed_bytes: u64,
        status: &str,
        detail: &str,
    ) -> Result<()> {
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO maintenance_logs(trigger_kind, action_kind, task_id, target_path, freed_bytes, status, detail, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                trigger_kind,
                action_kind,
                task_id,
                target_path,
                freed_bytes.min(i64::MAX as u64) as i64,
                status,
                detail.chars().take(400).collect::<String>(),
                ts
            ],
        )?;
        conn.execute(
            "DELETE FROM maintenance_logs
             WHERE log_id NOT IN (
                SELECT log_id FROM maintenance_logs ORDER BY created_at DESC, log_id DESC LIMIT 500
             )",
            [],
        )?;
        Ok(())
    }

    pub fn list_maintenance_logs(&self, limit: usize) -> Vec<serde_json::Value> {
        let lim = limit.clamp(1, 200) as i64;
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT log_id, trigger_kind, action_kind, task_id, target_path, freed_bytes, status, detail, created_at
                 FROM maintenance_logs ORDER BY created_at DESC, log_id DESC LIMIT ?1",
            )
            .unwrap();
        stmt.query_map(params![lim], |r| {
            Ok(serde_json::json!({
                "log_id": r.get::<_, i64>(0)?,
                "trigger_kind": r.get::<_, String>(1)?,
                "action_kind": r.get::<_, String>(2)?,
                "task_id": r.get::<_, Option<String>>(3)?,
                "target_path": r.get::<_, String>(4)?,
                "freed_bytes": r.get::<_, i64>(5)?,
                "status": r.get::<_, String>(6)?,
                "detail": r.get::<_, String>(7)?,
                "created_at": r.get::<_, i64>(8)?,
            }))
        })
        .unwrap()
        .filter_map(Result::ok)
        .collect()
    }

    pub fn load_maintenance_summary(&self) -> serde_json::Value {
        let conn = self.conn.lock().unwrap();
        let raw: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'space_governance_summary'",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap_or(None);
        raw.and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| {
                serde_json::json!({
                    "last_run_at": null,
                    "last_checked_at": null,
                    "last_trigger": null,
                    "last_freed_bytes": 0,
                    "total_freed_bytes": 0,
                    "last_summary": "尚未执行过自动瘦身检查",
                })
            })
    }

    pub fn save_maintenance_summary(&self, summary: &serde_json::Value) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO settings(key, value) VALUES ('space_governance_summary', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![summary.to_string()],
        )?;
        Ok(())
    }

    /// 列出所有仍处于 queued / running 状态的活跃任务（不截断条数、不按可见域过滤，专用于并发锁检查）。
    pub fn list_active_tasks(&self) -> Vec<Task> {
        let conn = self.conn.lock().unwrap();
        let sql = format!(
            "SELECT {TASK_COLUMNS} FROM tasks WHERE status IN ('queued', 'running') ORDER BY created_at ASC"
        );
        let mut stmt = conn.prepare(&sql).unwrap();
        let mut rows: Vec<Task> = stmt
            .query_map([], map_task)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        load_subscribers_for_tasks(&conn, &mut rows);
        rows
    }

    /// 服务启动时，将上一进程异常退出遗留的 queued/running 任务按自动续跑上限分流：
    /// 未超上限者递增 `auto_resume_count` 并切回 queued 等待原会话自动续跑；
    /// 达到上限者安全收口为 failed，防止异常任务导致无限重启循环。
    pub fn prepare_interrupted_tasks_for_boot_resume(
        &self,
        max_auto_resumes: i64,
    ) -> BootResumePlan {
        let cap = max_auto_resumes.max(0);
        let ts = now_ms();
        let mut resumable_ids: Vec<String> = Vec::new();
        let mut exhausted_ids: Vec<String> = Vec::new();
        {
            let conn = self.conn.lock().unwrap();
            let Ok(tx) = conn.unchecked_transaction() else {
                return BootResumePlan::default();
            };
            let sql = format!(
                "SELECT {TASK_COLUMNS} FROM tasks WHERE status IN ('queued', 'running') ORDER BY created_at ASC, task_id ASC"
            );
            let candidates: Vec<Task> = tx
                .prepare(&sql)
                .ok()
                .and_then(|mut stmt| {
                    stmt.query_map([], map_task)
                        .ok()
                        .map(|rows| rows.filter_map(Result::ok).collect())
                })
                .unwrap_or_default();

            for task in candidates {
                if tx.query_row("SELECT EXISTS(SELECT 1 FROM approval_receipts WHERE task_id=?1 AND decision='approved' AND claimed_ms IS NOT NULL)
                    AND NOT EXISTS(SELECT 1 FROM approval_receipts WHERE task_id=?1 AND decision='approved' AND claimed_ms IS NULL)",
                    [&task.task_id], |r| r.get::<_,bool>(0)).unwrap_or(true) {
                    let _ = tx.execute("UPDATE tasks SET status='failed',progress_note='审批已交给执行器，重启后需核实结果，禁止重复执行',updated_at=?2 WHERE task_id=?1",params![task.task_id,ts]);
                    exhausted_ids.push(task.task_id);
                    continue;
                }
                if cap > 0 && task.auto_resume_count < cap {
                    let next_count = task.auto_resume_count + 1;
                    let has_session = task
                        .worker_session_id
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty());
                    let note = if has_session {
                        format!(
                            "中枢已重启，正在沿用原会话自动续跑（第 {next_count}/{cap} 次）..."
                        )
                    } else {
                        format!(
                            "中枢已重启，正在原工作目录自动续跑（第 {next_count}/{cap} 次）..."
                        )
                    };
                    let changed = tx
                        .execute(
                            "UPDATE tasks
                             SET status = 'queued',
                                 auto_resume_count = ?1,
                                 progress_note = ?2,
                                 result_summary = '',
                                 updated_at = ?3
                             WHERE task_id = ?4 AND status IN ('queued', 'running')",
                            params![next_count, note, ts, task.task_id],
                        )
                        .unwrap_or(0);
                    if changed > 0 {
                        let _ = tx.execute(
                            "UPDATE task_subscriptions SET notified = 0 WHERE task_id = ?1",
                            params![task.task_id],
                        );
                        resumable_ids.push(task.task_id);
                    }
                } else {
                    let note = format!(
                        "中枢连续重启导致自动续跑已达上限（{cap} 次），已安全收口"
                    );
                    let summary = format!(
                        "中枢连续重启期间该任务已自动续跑达上限（{cap} 次），为防止异常任务死循环已安全收口；确认问题排除后可点击「继续执行」在原会话手动续跑。"
                    );
                    let changed = tx
                        .execute(
                            "UPDATE tasks
                             SET status = 'failed',
                                 progress_note = ?1,
                                 result_summary = CASE
                                     WHEN trim(result_summary) = '' THEN ?2
                                     ELSE result_summary
                                 END,
                                 elapsed_ms = CASE
                                     WHEN elapsed_ms <= 0 AND ?3 > created_at THEN ?3 - created_at
                                     ELSE elapsed_ms
                                 END,
                                 updated_at = ?3
                             WHERE task_id = ?4 AND status IN ('queued', 'running')",
                            params![note, summary, ts, task.task_id],
                        )
                        .unwrap_or(0);
                    if changed > 0 {
                        exhausted_ids.push(task.task_id);
                    }
                }
            }
            if tx.commit().is_err() {
                return BootResumePlan::default();
            }
        }

        BootResumePlan {
            resumable: resumable_ids
                .into_iter()
                .filter_map(|id| self.get_task(&id))
                .collect(),
            exhausted: exhausted_ids
                .into_iter()
                .filter_map(|id| self.get_task(&id))
                .collect(),
        }
    }

    /// 原子将 `failed` / `cancelled` 任务原地切回 `queued`，保留原 task_id、short_id、工作目录与原会话 ID，
    /// 同时归零自动续跑计数并重置订阅通知标记，确保续跑完成后再次汇报。
    pub fn prepare_task_for_manual_resume(
        &self,
        task_id: &str,
        progress_note: &str,
    ) -> Option<Task> {
        let ts = now_ms();
        let changed = {
            let conn = self.conn.lock().unwrap();
            let tx = conn.unchecked_transaction().ok()?;
            let updated = tx
                .execute(
                    "UPDATE tasks
                     SET status = 'queued',
                         archived = 0,
                         auto_resume_count = 0,
                         progress_note = ?1,
                         result_summary = '',
                         updated_at = ?2
                     WHERE task_id = ?3 AND status IN ('failed', 'cancelled')",
                    params![progress_note, ts, task_id],
                )
                .unwrap_or(0);
            if updated == 0 {
                return None;
            }
            let _ = tx.execute(
                "UPDATE task_subscriptions SET notified = 0 WHERE task_id = ?1",
                params![task_id],
            );
            tx.commit().ok()?;
            updated
        };
        if changed == 0 {
            return None;
        }
        self.get_task(task_id)
    }

    /// 服务启动时，将上一进程异常退出遗留的 queued/running 任务自动收口为 failed，避免永久卡住自迭代串行锁。
    pub fn reconcile_interrupted_tasks_on_boot(&self) -> usize {
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE tasks
             SET status = 'failed',
                 progress_note = '中枢服务已重启，上一次运行中任务已自动收口',
                 result_summary = CASE
                     WHEN trim(result_summary) = '' THEN '中枢服务发生重启，该任务在重启前未正常结单，已自动收口以便继续派单。'
                     ELSE result_summary
                 END,
                 elapsed_ms = CASE
                     WHEN elapsed_ms <= 0 AND ?1 > created_at THEN ?1 - created_at
                     ELSE elapsed_ms
                 END,
                 updated_at = ?1
             WHERE status IN ('queued', 'running')",
            params![ts],
        )
        .unwrap_or(0)
    }

    pub fn update_task(
        &self,
        task_id: &str,
        status: Option<&str>,
        progress_note: Option<&str>,
        result_summary: Option<&str>,
        worker_session_id: Option<&str>,
    ) -> Option<Task> {
        let current = self.get_task(task_id)?;
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        let _ = conn.execute(
            "UPDATE tasks
             SET status = ?1, progress_note = ?2, result_summary = ?3, worker_session_id = ?4, updated_at = ?5
             WHERE task_id = ?6",
            params![
                status.unwrap_or(&current.status),
                progress_note.unwrap_or(&current.progress_note),
                result_summary.unwrap_or(&current.result_summary),
                worker_session_id.or(current.worker_session_id.as_deref()),
                ts,
                task_id
            ],
        );
        drop(conn);
        self.get_task(task_id)
    }

    /// 仅当任务当前状态仍在 `expected_statuses` 内时原子更新状态/备注，防止竞态覆盖已完成或已取消任务。
    pub fn update_task_if_status_in(
        &self,
        task_id: &str,
        expected_statuses: &[&str],
        status: Option<&str>,
        progress_note: Option<&str>,
    ) -> Option<Task> {
        if expected_statuses.is_empty() {
            return None;
        }
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        let placeholders = std::iter::repeat_n("?", expected_statuses.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "UPDATE tasks
             SET status = COALESCE(?1, status),
                 progress_note = COALESCE(?2, progress_note),
                 updated_at = ?3
             WHERE task_id = ?4 AND status IN ({placeholders})"
        );
        let mut params: Vec<&dyn rusqlite::ToSql> = vec![&status, &progress_note, &ts, &task_id];
        for s in expected_statuses {
            params.push(s as &dyn rusqlite::ToSql);
        }
        let changed = conn.execute(&sql, params.as_slice()).unwrap_or(0);
        drop(conn);
        if changed == 0 {
            return None;
        }
        self.get_task(task_id)
    }

    pub fn update_task_metrics(
        &self,
        task_id: &str,
        steps: Option<i64>,
        elapsed_ms: Option<i64>,
        progress_note: Option<&str>,
    ) -> Option<Task> {
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        let changed = conn
            .execute(
                "UPDATE tasks
                 SET steps = COALESCE(?1, steps),
                     elapsed_ms = COALESCE(?2, elapsed_ms),
                     progress_note = COALESCE(?3, progress_note),
                     updated_at = ?4
                 WHERE task_id = ?5 AND status IN ('queued', 'running')",
                params![steps, elapsed_ms, progress_note, ts, task_id],
            )
            .unwrap_or(0);
        drop(conn);
        if changed == 0 {
            return None;
        }
        self.get_task(task_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_task(
        &self,
        task_id: &str,
        status: &str,
        progress_note: &str,
        result_summary: Option<&str>,
        worker_session_id: Option<&str>,
        steps: Option<i64>,
        elapsed_ms: Option<i64>,
    ) -> Option<Task> {
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction().ok()?;
        let changed = tx
            .execute(
                "UPDATE tasks
                 SET status = ?1,
                     progress_note = ?2,
                     result_summary = COALESCE(?3, result_summary),
                     worker_session_id = COALESCE(?4, worker_session_id),
                     steps = COALESCE(?5, steps),
                     elapsed_ms = COALESCE(?6, elapsed_ms),
                     updated_at = ?7
                 WHERE task_id = ?8 AND status IN ('queued', 'running')",
                params![
                    status,
                    progress_note,
                    result_summary,
                    worker_session_id,
                    steps,
                    elapsed_ms,
                    ts,
                    task_id
                ],
            )
            .unwrap_or(0);
        if changed == 0 {
            return None;
        }
        // 只在成功结单时开启一轮通知。即使上轮汇报仍在等待总管，也不能覆盖本轮。
        if matches!(status, "done" | "failed") {
            tx.execute(
                "UPDATE task_subscriptions SET notified=0, completion_round=completion_round+1
                 WHERE task_id=?1",
                [task_id],
            ).ok()?;
            // 每位订阅者单独保留本轮结果，避免下一轮结单覆盖排队中的汇报。
            tx.execute(
                "INSERT INTO pending_completions
                 SELECT t.task_id,s.session_key,s.completion_round,t.status,t.result_summary,t.steps,t.elapsed_ms
                 FROM tasks t JOIN task_subscriptions s USING(task_id) WHERE t.task_id=?1",
                [task_id],
            ).ok()?;
        }
        let task = Self::task_with_subscribers(&tx, task_id)?;
        tx.commit().ok()?;
        Some(task)
    }

    pub fn rename_task_title(&self, task_ref: &str, new_title: &str) -> Option<Task> {
        let current = self.resolve_task_ref(task_ref)?;
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        let _ = conn.execute(
            "UPDATE tasks SET title = ?1, updated_at = ?2 WHERE task_id = ?3",
            params![new_title, ts, current.task_id],
        );
        drop(conn);
        self.get_task(&current.task_id)
    }

    pub fn update_task_board_state(
        &self,
        task_ref: &str,
        board_order: Option<f64>,
        archived: Option<bool>,
    ) -> Option<Task> {
        let current = self.resolve_task_ref(task_ref)?;
        let ts = now_ms();
        let next_order = board_order.unwrap_or(current.board_order);
        let next_archived = if archived.unwrap_or(current.archived) {
            1i64
        } else {
            0i64
        };
        let conn = self.conn.lock().unwrap();
        let _ = conn.execute(
            "UPDATE tasks SET board_order = ?1, archived = ?2, updated_at = ?3 WHERE task_id = ?4",
            params![next_order, next_archived, ts, current.task_id],
        );
        drop(conn);
        self.get_task(&current.task_id)
    }

    pub fn subscribe_task(&self, task_ref: &str, session_key: &str, caller_tier: TrustTier) -> bool {
        let Some(task) = self.resolve_task_ref(task_ref) else {
            return false;
        };
        if !caller_tier.can_access_visibility(&task.visibility) {
            return false;
        }
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO task_subscriptions (task_id,session_key,notified,desktop_only)
             SELECT ?1,?2,0,COALESCE(MAX(desktop_only),0) FROM task_subscriptions WHERE task_id=?1",
            params![task.task_id, session_key],
        ).is_ok()
    }

    pub fn restrict_task_to_desktop(&self, task_id: &str) -> Result<()> {
        self.conn.lock().unwrap().execute(
            "UPDATE task_subscriptions SET desktop_only=1 WHERE task_id=?1", [task_id],
        )?;
        Ok(())
    }

    pub fn pending_completion_tasks(&self) -> Result<Vec<Task>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT p.task_id,p.session_key,p.round,p.status,p.summary,p.steps,p.elapsed_ms
             FROM pending_completions p JOIN tasks t USING(task_id)
             WHERE t.archived=0
               AND NOT EXISTS(
                   SELECT 1 FROM completion_deliveries d
                   WHERE d.task_id=p.task_id AND d.session_key=p.session_key AND d.round=p.round
               )
             ORDER BY p.rowid",
        )?;
        let mut rows = stmt.query([])?;
        let mut tasks = Vec::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let sk: String = row.get(1)?;
            let Some(mut task) = Self::task_with_subscribers(&conn, &id) else { continue };
            task.subscribers.retain(|s| s.session_key == sk);
            let Some(sub) = task.subscribers.first_mut() else { continue };
            sub.completion_round = row.get(2)?;
            sub.notified = false;
            task.status = row.get(3)?;
            task.result_summary = row.get(4)?;
            task.steps = row.get(5)?;
            task.elapsed_ms = row.get(6)?;
            tasks.push(task);
        }
        Ok(tasks)
    }

    pub fn completion_pending(&self, id: &str, sk: &str, round: i64) -> bool {
        self.conn.lock().unwrap().query_row(
            "SELECT NOT EXISTS(
                 SELECT 1 FROM completion_deliveries WHERE task_id=?1 AND session_key=?2 AND round=?3
             ) AND (
                 EXISTS(SELECT 1 FROM pending_completions WHERE task_id=?1 AND session_key=?2 AND round=?3)
                 OR EXISTS(SELECT 1 FROM task_subscriptions WHERE task_id=?1 AND session_key=?2
                           AND ?3=0 AND completion_round=0 AND notified=0)
             )",
            params![id, sk, round], |r| r.get(0),
        ).unwrap_or(false)
    }

    pub fn is_completion_delivered(&self, task_id: &str, session_key: &str, round: i64) -> bool {
        self.conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM completion_deliveries WHERE task_id=?1 AND session_key=?2 AND round=?3)",
                params![task_id, session_key, round],
                |r| r.get(0),
            )
            .unwrap_or(false)
    }

    /// 检查同一任务在同一窗口的近期（`window_ms` 内）是否已成功外发过完全相同正文的结单汇报，防止重启续跑或回调抖动连发两条相同汇报。
    pub fn has_recent_identical_completion(
        &self,
        task_id: &str,
        session_key: &str,
        content: &str,
        window_ms: i64,
    ) -> bool {
        let normalized = content.trim();
        if normalized.is_empty() || window_ms <= 0 {
            return false;
        }
        let cutoff = now_ms().saturating_sub(window_ms);
        let conn = self.conn.lock().unwrap();
        let mut stmt = match conn.prepare(
            "SELECT m.content
             FROM completion_deliveries d
             JOIN messages m ON m.msg_uid = d.msg_uid
             WHERE d.task_id = ?1
               AND d.session_key = ?2
               AND d.delivered_at >= ?3
             ORDER BY d.delivered_at DESC
             LIMIT 5",
        ) {
            Ok(s) => s,
            Err(_) => return false,
        };
        let rows = stmt
            .query_map(params![task_id, session_key, cutoff], |r| r.get::<_, String>(0))
            .ok();
        let Some(rows) = rows else {
            return false;
        };
        for row in rows.flatten() {
            if row.trim() == normalized {
                return true;
            }
        }
        false
    }

    pub fn mark_subscription_notified(&self, task_id: &str, session_key: &str, round: i64) {
        self.mark_subscription_notified_with_uid(task_id, session_key, round, "");
    }

    pub fn mark_subscription_notified_with_uid(
        &self,
        task_id: &str,
        session_key: &str,
        round: i64,
        msg_uid: &str,
    ) {
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        let result = (|| -> rusqlite::Result<()> {
            let tx = conn.unchecked_transaction()?;
            tx.execute(
                "DELETE FROM pending_completions WHERE task_id=?1 AND session_key=?2 AND round=?3",
                params![task_id, session_key, round],
            )?;
            tx.execute(
                "UPDATE task_subscriptions SET notified=1 WHERE task_id=?1 AND session_key=?2 AND completion_round=?3",
                params![task_id, session_key, round],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO completion_deliveries (task_id, session_key, round, msg_uid, delivered_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![task_id, session_key, round, msg_uid, ts],
            )?;
            tx.commit()
        })();
        if let Err(err) = result {
            eprintln!("记录结单通知失败 task_id={task_id} round={round}: {err}");
        }
    }

    pub fn record_task_steer(&self, task_id: &str, instruction: &str) -> Result<()> {
        let clean = instruction.trim();
        if clean.is_empty() {
            return Ok(());
        }
        let clipped: String = clean.chars().take(2000).collect();
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let raw: Option<String> = tx
            .query_row(
                "SELECT steer_history FROM tasks WHERE task_id = ?1",
                params![task_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(existing_raw) = raw else {
            return Ok(());
        };
        let mut history: Vec<TaskSteerEntry> =
            serde_json::from_str(&existing_raw).unwrap_or_default();
        history.push(TaskSteerEntry {
            instruction: clipped,
            created_at: now_ms(),
        });
        if history.len() > 20 {
            let drain_count = history.len() - 20;
            history.drain(0..drain_count);
        }
        let serialized = serde_json::to_string(&history)?;
        tx.execute(
            "UPDATE tasks SET steer_history = ?1 WHERE task_id = ?2",
            params![serialized, task_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn get_task_steer_history(&self, task_id: &str) -> Vec<TaskSteerEntry> {
        let conn = self.conn.lock().unwrap();
        let raw: Option<String> = conn
            .query_row(
                "SELECT steer_history FROM tasks WHERE task_id = ?1",
                params![task_id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        raw.and_then(|s| serde_json::from_str::<Vec<TaskSteerEntry>>(&s).ok())
            .unwrap_or_default()
    }

    // ---------- Bulletins ----------

    pub fn add_bulletin(
        &self,
        source_session: &str,
        summary: &str,
        visibility: &str,
    ) -> Result<Bulletin> {
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO bulletin_board (source_session, summary, visibility, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![source_session, summary, visibility, ts],
        )?;
        let id = conn.last_insert_rowid();
        Ok(Bulletin {
            id,
            source_session: source_session.into(),
            summary: summary.into(),
            visibility: visibility.into(),
            created_at: ts,
        })
    }

    pub fn list_bulletins(&self, tier: TrustTier, limit: usize) -> Vec<Bulletin> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT id, source_session, summary, visibility, created_at
                 FROM bulletin_board ORDER BY id DESC LIMIT ?1",
            )
            .unwrap();
        stmt.query_map(params![limit as i64], |r| {
            Ok(Bulletin {
                id: r.get(0)?,
                source_session: r.get(1)?,
                summary: r.get(2)?,
                visibility: r.get(3)?,
                created_at: r.get(4)?,
            })
        })
        .unwrap()
        .filter_map(Result::ok)
        .filter(|b| tier.can_access_visibility(&b.visibility))
        .collect()
    }

    pub fn delete_bulletin(&self, id: i64) -> bool {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM bulletin_board WHERE id = ?1", params![id])
            .unwrap_or(0)
            > 0
    }

    // ---------- Approvals ----------

    // Approval and task must agree even if the process stops before dispatch.
    pub fn settle_approval(
        &self,
        ap: &Approval,
        task: &Task,
        actor: &str,
        approve: bool,
        scope: &str,
    ) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let ts = now_ms();
        let decision = if approve { "approved" } else { "rejected" };
        let pending: i64 = tx.query_row(
            "SELECT count(*) FROM approvals WHERE task_id=?1 AND status='pending'",
            [&ap.task_id],
            |r| r.get(0),
        )?;
        ensure!(
            !approve || pending == 1,
            "409:同任务有多张待办，请先逐单驳回多余申请"
        );
        ensure!(tx.execute("UPDATE approvals SET status=?1,decided_by=?2,updated_at=?3
            WHERE approval_id=?4 AND task_id=?5 AND action_type=?6 AND summary=?7 AND status='pending' AND created_at=?8 AND session_key=?9",
            params![decision,actor,ts,ap.approval_id,task.task_id,ap.action_type,ap.summary,ap.created_at,ap.session_key])? == 1, "409:审批已处理或变更");
        let (state, note) = if approve {
            ("queued", "审批通过，等待执行")
        } else if pending > 1 {
            ("waiting_approval", "已驳回一单，仍有其他待办")
        } else {
            ("cancelled", "高危申请已被主人驳回")
        };
        ensure!(tx.execute("UPDATE tasks SET status=?1,progress_note=?2,updated_at=?3 WHERE task_id=?4
            AND status='waiting_approval' AND title=?5 AND prompt=?6 AND workspace_path=?7 AND updated_at=?8 AND archived=0",
            params![state,note,ts,task.task_id,task.title,task.prompt,task.workspace_path,task.updated_at])? == 1,"409:任务已变化，请重新查看");
        if approve {
            tx.execute(
                "UPDATE tasks SET result_summary='',auto_resume_count=0 WHERE task_id=?1",
                [&task.task_id],
            )?;
            tx.execute(
                "UPDATE task_subscriptions SET notified=0 WHERE task_id=?1",
                [&task.task_id],
            )?;
        }
        tx.execute("INSERT INTO approval_receipts(approval_id,task_id,scope,actor,decision,decided_ms) VALUES (?1,?2,?3,?4,?5,?6)",
            params![ap.approval_id,task.task_id,scope,actor,decision,ts])?;
        tx.commit()?;
        Ok(())
    }

    pub fn has_approval(&self, task_id: &str) -> bool {
        self.conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM approvals WHERE task_id=?1)",
                [task_id],
                |r| r.get(0),
            )
            .unwrap_or(true)
    }

    /// A queued authorization survives restart. Once handed to a worker it cannot be replayed.
    pub fn claim_approval(&self, task_id: &str) -> Result<Option<String>> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM approvals WHERE task_id=?1)",
            [task_id],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(None);
        }
        let scope = tx
            .query_row(
                "UPDATE approval_receipts SET claimed_ms=?2 WHERE task_id=?1
            AND claimed_ms IS NULL AND decision='approved'
            AND EXISTS(SELECT 1 FROM tasks WHERE task_id=?1 AND status='queued')
            AND NOT EXISTS(SELECT 1 FROM approvals WHERE task_id=?1 AND status='pending')
            RETURNING scope",
                params![task_id, now_ms()],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .ok_or_else(|| anyhow!("无可用的一次性批准，请核对现场后重新申请"))?;
        tx.commit()?;
        Ok(Some(scope))
    }

    pub fn mark_approval_ready(&self, task_id: &str) {
        let _=self.conn.lock().unwrap().execute("UPDATE approval_receipts SET ready_ms=?2
            WHERE task_id=?1 AND claimed_ms IS NOT NULL AND ready_ms IS NULL AND approval_id=(
              SELECT approval_id FROM approval_receipts WHERE task_id=?1 ORDER BY rowid DESC LIMIT 1)",
            params![task_id,now_ms()]);
    }

    pub fn approval_ready(&self, id: &str) -> bool {
        self.conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT ready_ms IS NOT NULL FROM approval_receipts WHERE approval_id=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap_or(false)
    }

    pub fn record_task_bot(&self, task_id: &str, bot: &str) -> Result<()> {
        self.conn.lock().unwrap().execute(
            "INSERT INTO task_bot_origins VALUES(?1,?2)",
            params![task_id, bot],
        )?;
        Ok(())
    }

    pub fn task_bot_at_creation(&self, t: &Task) -> Option<String> {
        let conn = self.conn.lock().unwrap();
        conn.query_row("SELECT COALESCE((SELECT bot_id FROM task_bot_origins WHERE task_id=?1),
            (SELECT CASE WHEN count(DISTINCT bot_id)=1 THEN min(bot_id) END FROM messages
             WHERE session_key=?2 AND created_at<=?3 AND direction='in' AND channel IN ('wecom','telegram','kook','discord','slack') AND bot_id!=''))",
            params![t.task_id,t.created_by_session,t.created_at],|r|r.get(0)).ok()
            .or_else(||crate::desktop_dm_bot_id(&t.created_by_session).map(str::to_owned))
    }

    pub fn approval_bot(&self, ap: &Approval) -> Option<String> {
        let conn = self.conn.lock().unwrap();
        // Legacy rows have no bot column. Never infer from a later message.
        conn.query_row("SELECT COALESCE((SELECT bot_id FROM approval_origins WHERE approval_id=?1),
            (SELECT CASE WHEN count(DISTINCT bot_id)=1 THEN min(bot_id) END FROM messages
             WHERE session_key=?2 AND created_at<=?3 AND direction='in' AND channel IN ('wecom','telegram','kook','discord','slack') AND bot_id!=''))",
            params![ap.approval_id,ap.session_key,ap.created_at], |r|r.get(0)).ok()
            .or_else(||crate::desktop_dm_bot_id(&ap.session_key).map(str::to_owned))
    }

    pub fn latest_approval(&self, task_id: &str) -> Option<Approval> {
        let id: String = self.conn.lock().unwrap().query_row("SELECT approval_id FROM approvals WHERE task_id=?1 ORDER BY created_at DESC,rowid DESC LIMIT 1",
            [task_id], |r|r.get(0)).ok()?;
        self.get_approval(&id)
    }

    pub fn create_approval(
        &self,
        id: &str,
        task_id: &str,
        session: &str,
        action: &str,
        summary: &str,
    ) -> Result<Approval> {
        self.create_bot_approval(id, task_id, session, action, summary, None)
    }

    pub fn create_bot_approval(
        &self,
        approval_id: &str,
        task_id: &str,
        session_key: &str,
        action_type: &str,
        summary: &str,
        bot_id: Option<&str>,
    ) -> Result<Approval> {
        let ts = now_ms();
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        ensure!(tx.execute("UPDATE tasks SET status='waiting_approval',progress_note='等待主人审批',updated_at=?2
            WHERE task_id=?1 AND status NOT IN ('queued','running') AND archived=0 AND NOT EXISTS(SELECT 1 FROM approval_receipts WHERE task_id=?1 AND decision='approved' AND claimed_ms IS NULL)",
            params![task_id,ts])? == 1, "409:任务不可挂起");
        tx.execute(
            "INSERT INTO approvals (approval_id, task_id, session_key, action_type, summary, status, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?7)",
            params![approval_id, task_id, session_key, action_type, summary, ts, ts],
        )?;
        if let Some(bot) = bot_id {
            tx.execute(
                "INSERT OR IGNORE INTO task_bot_origins VALUES(?1,?2)",
                params![task_id, bot],
            )?;
            ensure!(
                tx.query_row(
                    "SELECT bot_id=?2 FROM task_bot_origins WHERE task_id=?1",
                    params![task_id, bot],
                    |r| r.get::<_, bool>(0)
                )?,
                "403:任务所属机器人不匹配"
            );
            tx.execute(
                "INSERT INTO approval_origins VALUES(?1,?2)",
                params![approval_id, bot],
            )?;
        }
        tx.commit()?;
        Ok(Approval {
            approval_id: approval_id.into(),
            task_id: task_id.into(),
            session_key: session_key.into(),
            action_type: action_type.into(),
            summary: summary.into(),
            status: "pending".into(),
            decided_by: None,
            created_at: ts,
            updated_at: ts,
        })
    }

    pub fn list_approvals(&self, status_filter: Option<&str>) -> Vec<Approval> {
        let conn = self.conn.lock().unwrap();
        let sql = match status_filter {
            Some(_) => {
                "SELECT approval_id, task_id, session_key, action_type, summary, status, decided_by, created_at, updated_at
                 FROM approvals WHERE status = ?1 ORDER BY created_at DESC"
            }
            None => {
                "SELECT approval_id, task_id, session_key, action_type, summary, status, decided_by, created_at, updated_at
                 FROM approvals WHERE status='pending' OR approval_id IN
                 (SELECT approval_id FROM approvals ORDER BY created_at DESC LIMIT 50) ORDER BY created_at DESC"
            }
        };
        let mut stmt = conn.prepare(sql).unwrap();
        let map = |r: &rusqlite::Row<'_>| {
            Ok(Approval {
                approval_id: r.get(0)?,
                task_id: r.get(1)?,
                session_key: r.get(2)?,
                action_type: r.get(3)?,
                summary: r.get(4)?,
                status: r.get(5)?,
                decided_by: r.get(6)?,
                created_at: r.get(7)?,
                updated_at: r.get(8)?,
            })
        };
        match status_filter {
            Some(st) => stmt
                .query_map(params![st], map)
                .unwrap()
                .filter_map(Result::ok)
                .collect(),
            None => stmt
                .query_map([], map)
                .unwrap()
                .filter_map(Result::ok)
                .collect(),
        }
    }

    pub fn get_approval(&self, approval_id: &str) -> Option<Approval> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT approval_id, task_id, session_key, action_type, summary, status, decided_by, created_at, updated_at
             FROM approvals WHERE approval_id = ?1",
            params![approval_id],
            |r| {
                Ok(Approval {
                    approval_id: r.get(0)?,
                    task_id: r.get(1)?,
                    session_key: r.get(2)?,
                    action_type: r.get(3)?,
                    summary: r.get(4)?,
                    status: r.get(5)?,
                    decided_by: r.get(6)?,
                    created_at: r.get(7)?,
                    updated_at: r.get(8)?,
                })
            },
        )
        .optional()
        .unwrap_or(None)
    }

    // ---------- Skill Candidates ----------

    pub fn create_skill_candidate(
        &self,
        candidate_id: &str,
        skill_name: &str,
        source_task_id: Option<&str>,
        reason: &str,
        markdown_content: &str,
    ) -> Result<SkillCandidate> {
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO skill_candidates (candidate_id, skill_name, source_task_id, reason, markdown_content, status, installed_path, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'pending_review', NULL, ?6, ?7)",
            params![candidate_id, skill_name, source_task_id, reason, markdown_content, ts, ts],
        )?;
        Ok(SkillCandidate {
            candidate_id: candidate_id.into(),
            skill_name: skill_name.into(),
            source_task_id: source_task_id.map(str::to_string),
            reason: reason.into(),
            markdown_content: markdown_content.into(),
            status: "pending_review".into(),
            installed_path: None,
            created_at: ts,
            updated_at: ts,
        })
    }

    pub fn list_skill_candidates(&self) -> Vec<SkillCandidate> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT candidate_id, skill_name, source_task_id, reason, markdown_content, status, installed_path, created_at, updated_at
                 FROM skill_candidates ORDER BY created_at DESC LIMIT 80",
            )
            .unwrap();
        stmt.query_map([], map_skill_candidate)
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    }

    pub fn get_skill_candidate(&self, candidate_id: &str) -> Option<SkillCandidate> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT candidate_id, skill_name, source_task_id, reason, markdown_content, status, installed_path, created_at, updated_at
             FROM skill_candidates WHERE candidate_id = ?1",
            params![candidate_id],
            map_skill_candidate,
        )
        .optional()
        .unwrap_or(None)
    }

    pub fn has_skill_candidate_for_task(&self, task_id: &str) -> bool {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM skill_candidates WHERE source_task_id = ?1)",
            params![task_id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
            != 0
    }

    pub fn has_pending_skill_named(&self, skill_name: &str) -> bool {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM skill_candidates WHERE skill_name = ?1 AND status = 'pending_review')",
            params![skill_name],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
            != 0
    }

    pub fn update_skill_candidate(
        &self,
        candidate_id: &str,
        skill_name: &str,
        markdown_content: &str,
        reason: Option<&str>,
    ) -> Option<SkillCandidate> {
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        let changed = conn
            .execute(
                "UPDATE skill_candidates
                 SET skill_name = ?1, markdown_content = ?2, reason = COALESCE(?3, reason), updated_at = ?4
                 WHERE candidate_id = ?5 AND status = 'pending_review'",
                params![skill_name, markdown_content, reason, ts, candidate_id],
            )
            .unwrap_or(0);
        drop(conn);
        if changed == 0 {
            return None;
        }
        self.get_skill_candidate(candidate_id)
    }

    pub fn update_skill_status(
        &self,
        candidate_id: &str,
        status: &str,
        installed_path: Option<&str>,
    ) -> Option<SkillCandidate> {
        let ts = now_ms();
        let conn = self.conn.lock().unwrap();
        let changed = conn
            .execute(
                "UPDATE skill_candidates
                 SET status = ?1, installed_path = ?2, updated_at = ?3
                 WHERE candidate_id = ?4 AND status = 'pending_review'",
                params![status, installed_path, ts, candidate_id],
            )
            .unwrap_or(0);
        drop(conn);
        if changed == 0 {
            return None;
        }
        self.get_skill_candidate(candidate_id)
    }

    /// 从技能草稿表中删除单条记录（不触碰已安装的磁盘文件，用于清理已驳回或不再需要的历史记录）。
    pub fn delete_skill_candidate(&self, candidate_id: &str) -> Result<bool> {
        let clean = candidate_id.trim();
        if clean.is_empty() {
            return Ok(false);
        }
        let conn = self.conn.lock().unwrap();
        let affected = conn.execute(
            "DELETE FROM skill_candidates WHERE candidate_id = ?1",
            params![clean],
        )?;
        Ok(affected > 0)
    }
}

fn map_contact(r: &rusqlite::Row<'_>) -> rusqlite::Result<Contact> {
    Ok(Contact {
        contact_id: r.get(0)?,
        kind: r.get(1)?,
        display_name: r.get(2)?,
        real_name: r.get(3)?,
        note: r.get(4)?,
        source: r.get(5)?,
        updated_at: r.get(6)?,
    })
}

fn load_contacts_map(conn: &Connection) -> HashMap<String, Contact> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT contact_id, kind, display_name, real_name, note, source, updated_at FROM contacts",
    ) else {
        return HashMap::new();
    };
    stmt.query_map([], map_contact)
        .unwrap()
        .filter_map(Result::ok)
        .map(|c| (c.contact_id.clone(), c))
        .collect()
}

fn sync_contact_name_rows(
    conn: &Connection,
    contact_id: &str,
    kind: &str,
    next_name: &str,
) -> Result<()> {
    let chat_type = if kind == "group" { "group" } else { "dm" };
    conn.execute(
        "UPDATE chat_sessions SET display_name = ?1 WHERE chat_id = ?2 AND chat_type = ?3 AND display_name != ?1",
        params![next_name, contact_id, chat_type],
    )?;
    if kind != "group" {
        // `messages_au` 触发器会按变更行自动增量同步 `messages_fts`，无需整表 rebuild。
        conn.execute(
            "UPDATE messages SET sender_name = ?1 WHERE direction = 'in' AND sender_id = ?2 AND sender_name != ?1",
            params![next_name, contact_id],
        )?;
    }
    Ok(())
}

fn escape_like_pattern(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn push_sql_param(vec: &mut Vec<rusqlite::types::Value>, val: rusqlite::types::Value) -> usize {
    vec.push(val);
    vec.len()
}

fn normalize_scope_filter(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty() && *s != "all")
}

/// 组装消息检索的 `WHERE` 子句：支持 `session_key`、`bot_id` 与全文条件；
/// 3 字及以上词条优先走 `messages_fts`（trigram）收敛候选行，短中文词和特殊符号保留 `LIKE` 兜底。
fn build_message_filter_sql(
    session_key: Option<&str>,
    bot_id: Option<&str>,
    query: Option<&str>,
) -> (String, Vec<rusqlite::types::Value>) {
    build_message_filter_sql_scoped(session_key, bot_id, false, false, query)
}

fn build_message_filter_sql_scoped(
    session_key: Option<&str>,
    bot_id: Option<&str>,
    include_unassigned_bot: bool,
    exclude_simulator: bool,
    query: Option<&str>,
) -> (String, Vec<rusqlite::types::Value>) {
    let mut clauses = vec!["1=1".to_string()];
    let mut params_vec: Vec<rusqlite::types::Value> = Vec::new();

    if let Some(sk) = normalize_scope_filter(session_key) {
        let idx = push_sql_param(&mut params_vec, rusqlite::types::Value::Text(sk.to_string()));
        clauses.push(format!("session_key = ?{idx}"));
    }
    if exclude_simulator {
        clauses.push(
            "channel != 'simulator'
             AND chat_id NOT LIKE 'sim\\_%' ESCAPE '\\'
             AND session_key NOT LIKE 'dm:sim\\_%' ESCAPE '\\'
             AND session_key NOT LIKE 'group:sim\\_%' ESCAPE '\\'"
                .to_string(),
        );
    }

    if let Some(bid) = normalize_scope_filter(bot_id) {
        let idx = push_sql_param(&mut params_vec, rusqlite::types::Value::Text(bid.to_string()));
        if include_unassigned_bot {
            clauses.push(format!("(bot_id = ?{idx} OR bot_id = '' OR bot_id IS NULL)"));
        } else {
            clauses.push(format!("bot_id = ?{idx}"));
        }
    }

    let terms: Vec<&str> = query
        .unwrap_or("")
        .split_whitespace()
        .filter(|s| !s.is_empty())
        .collect();
    if terms.is_empty() {
        return (clauses.join(" AND "), params_vec);
    }

    let fts_terms: Vec<String> = terms
        .iter()
        .filter(|t| {
            let non_quote = t.chars().filter(|c| *c != '"').count();
            non_quote >= 3 && !t.chars().any(char::is_control)
        })
        .map(|t| {
            let escaped = t.replace('"', "\"\"");
            format!("{{content sender_name}} : \"{escaped}\"")
        })
        .collect();
    if !fts_terms.is_empty() {
        let fts_query = fts_terms.join(" AND ");
        let idx = push_sql_param(&mut params_vec, rusqlite::types::Value::Text(fts_query));
        clauses.push(format!(
            "id IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?{idx})"
        ));
    }

    for term in terms {
        let pat = format!("%{}%", escape_like_pattern(term));
        let idx = push_sql_param(&mut params_vec, rusqlite::types::Value::Text(pat));
        clauses.push(format!(
            "(content LIKE ?{idx} ESCAPE '\\' OR sender_name LIKE ?{idx} ESCAPE '\\')"
        ));
    }
    (clauses.join(" AND "), params_vec)
}

fn count_messages_where(
    conn: &Connection,
    where_sql: &str,
    params_vec: &[rusqlite::types::Value],
) -> usize {
    let count_sql = format!("SELECT COUNT(*) FROM messages WHERE {where_sql}");
    let refs: Vec<&dyn rusqlite::ToSql> =
        params_vec.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
    conn.query_row(&count_sql, refs.as_slice(), |r| r.get::<_, i64>(0))
        .unwrap_or(0)
        .max(0) as usize
}

fn exists_messages_where(
    conn: &Connection,
    where_sql: &str,
    params_vec: &[rusqlite::types::Value],
) -> bool {
    let exists_sql = format!("SELECT EXISTS(SELECT 1 FROM messages WHERE {where_sql})");
    let refs: Vec<&dyn rusqlite::ToSql> =
        params_vec.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
    conn.query_row(&exists_sql, refs.as_slice(), |r| r.get::<_, i64>(0))
        .unwrap_or(0)
        != 0
}

fn fetch_messages_slice(
    conn: &Connection,
    where_sql: &str,
    mut params_vec: Vec<rusqlite::types::Value>,
    order_sql: &str,
    limit: usize,
) -> Vec<Message> {
    let lim_idx = push_sql_param(&mut params_vec, rusqlite::types::Value::Integer(limit as i64));
    let sql = format!(
        "SELECT {MESSAGE_COLUMNS}
         FROM messages WHERE {where_sql}
         ORDER BY {order_sql} LIMIT ?{lim_idx}"
    );
    let refs: Vec<&dyn rusqlite::ToSql> =
        params_vec.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    stmt.query_map(refs.as_slice(), map_message)
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
}

fn query_edge_created_at(
    conn: &Connection,
    where_sql: &str,
    base_params: &[rusqlite::types::Value],
    bound: Option<(&str, i64)>,
    desc: bool,
) -> Option<i64> {
    let mut params_vec = base_params.to_vec();
    let mut full_where = where_sql.to_string();
    if let Some((op, val)) = bound {
        let idx = push_sql_param(&mut params_vec, rusqlite::types::Value::Integer(val));
        full_where.push_str(&format!(" AND created_at {op} ?{idx}"));
    }
    let order = if desc {
        "created_at DESC, id DESC"
    } else {
        "created_at ASC, id ASC"
    };
    let sql = format!("SELECT created_at FROM messages WHERE {full_where} ORDER BY {order} LIMIT 1");
    let refs: Vec<&dyn rusqlite::ToSql> =
        params_vec.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
    conn.query_row(&sql, refs.as_slice(), |r| r.get::<_, i64>(0))
        .optional()
        .unwrap_or(None)
}

fn append_before_cursor(
    where_sql: &mut String,
    params_vec: &mut Vec<rusqlite::types::Value>,
    before_created_at: Option<i64>,
    before_id: Option<i64>,
) {
    match (before_created_at, before_id.filter(|v| *v > 0)) {
        (Some(bc), Some(bi)) => {
            let c_idx = push_sql_param(params_vec, rusqlite::types::Value::Integer(bc));
            let i_idx = push_sql_param(params_vec, rusqlite::types::Value::Integer(bi));
            where_sql.push_str(&format!(" AND (created_at, id) < (?{c_idx}, ?{i_idx})"));
        }
        (None, Some(bi)) => {
            let i_idx = push_sql_param(params_vec, rusqlite::types::Value::Integer(bi));
            where_sql.push_str(&format!(" AND id < ?{i_idx}"));
        }
        _ => {}
    }
}

fn append_day_window_bounds(
    base_where: &str,
    base_params: &[rusqlite::types::Value],
    start_inclusive: i64,
    end_bound: (i64, bool),
) -> (String, Vec<rusqlite::types::Value>) {
    let mut where_sql = base_where.to_string();
    let mut params_vec = base_params.to_vec();
    let s_idx = push_sql_param(&mut params_vec, rusqlite::types::Value::Integer(start_inclusive));
    let (end_ts, end_inc) = end_bound;
    let e_idx = push_sql_param(&mut params_vec, rusqlite::types::Value::Integer(end_ts));
    let op = if end_inc { "<=" } else { "<" };
    where_sql.push_str(&format!(
        " AND created_at >= ?{s_idx} AND created_at {op} ?{e_idx}"
    ));
    (where_sql, params_vec)
}

fn exists_in_day_before(
    conn: &Connection,
    scope_where: &str,
    scope_params: &[rusqlite::types::Value],
    day_start_ms: i64,
    day_end_ms: i64,
    ts: i64,
    id: i64,
) -> bool {
    let (bound_where, mut params_vec) = append_day_window_bounds(
        scope_where,
        scope_params,
        day_start_ms,
        (ts.min(day_end_ms.saturating_sub(1)), true),
    );
    let ts_idx = push_sql_param(&mut params_vec, rusqlite::types::Value::Integer(ts));
    let id_idx = push_sql_param(&mut params_vec, rusqlite::types::Value::Integer(id));
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE {bound_where} AND (created_at, id) < (?{ts_idx}, ?{id_idx}))"
    );
    let refs: Vec<&dyn rusqlite::ToSql> =
        params_vec.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
    conn.query_row(&sql, refs.as_slice(), |r| r.get::<_, bool>(0))
        .unwrap_or(false)
}

fn exists_in_day_after(
    conn: &Connection,
    scope_where: &str,
    scope_params: &[rusqlite::types::Value],
    day_start_ms: i64,
    day_end_ms: i64,
    ts: i64,
    id: i64,
) -> bool {
    let (bound_where, mut params_vec) = append_day_window_bounds(
        scope_where,
        scope_params,
        day_start_ms.max(ts),
        (day_end_ms, false),
    );
    let ts_idx = push_sql_param(&mut params_vec, rusqlite::types::Value::Integer(ts));
    let id_idx = push_sql_param(&mut params_vec, rusqlite::types::Value::Integer(id));
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE {bound_where} AND (created_at, id) > (?{ts_idx}, ?{id_idx}))"
    );
    let refs: Vec<&dyn rusqlite::ToSql> =
        params_vec.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
    conn.query_row(&sql, refs.as_slice(), |r| r.get::<_, bool>(0))
        .unwrap_or(false)
}

fn build_day_window_result(
    items: Vec<Message>,
    has_more_older: bool,
    has_more_newer: bool,
    total: usize,
    date: String,
    anchor_id: Option<i64>,
) -> MessagesWindowResult {
    let next_before_id = if has_more_older {
        items.first().map(|m| m.id)
    } else {
        None
    };
    let next_before_created_at = if has_more_older {
        items.first().map(|m| m.created_at)
    } else {
        None
    };
    let next_after_id = if has_more_newer {
        items.last().map(|m| m.id)
    } else {
        None
    };
    let next_after_created_at = if has_more_newer {
        items.last().map(|m| m.created_at)
    } else {
        None
    };
    MessagesWindowResult {
        items,
        has_more: has_more_older,
        has_more_older,
        has_more_newer,
        next_before_id,
        next_before_created_at,
        next_after_id,
        next_after_created_at,
        total,
        date: Some(date),
        anchor_id,
    }
}

fn visibility_sql_clause(tier: TrustTier) -> &'static str {
    match tier {
        TrustTier::Owner => "1=1",
        TrustTier::Internal => "visibility != 'owner_only'",
        TrustTier::External => "visibility = 'public'",
    }
}

fn load_subscribers_for_tasks(conn: &Connection, tasks: &mut [Task]) {
    if tasks.is_empty() {
        return;
    }
    let mut by_task: HashMap<String, Vec<TaskSubscriber>> = HashMap::new();
    for chunk in tasks.chunks(500) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT task_id, session_key, notified, completion_round, desktop_only FROM task_subscriptions WHERE task_id IN ({placeholders})"
        );
        let Ok(mut stmt) = conn.prepare(&sql) else {
            continue;
        };
        let params: Vec<&dyn rusqlite::ToSql> =
            chunk.iter().map(|t| &t.task_id as &dyn rusqlite::ToSql).collect();
        if let Ok(rows) = stmt.query_map(params.as_slice(), |r| {
            Ok((
                r.get::<_, String>(0)?,
                TaskSubscriber {
                    session_key: r.get(1)?,
                    notified: r.get::<_, i64>(2)? != 0,
                    completion_round: r.get(3)?,
                    desktop_only: r.get(4)?,
                },
            ))
        }) {
            for (tid, sub) in rows.filter_map(Result::ok) {
                by_task.entry(tid).or_default().push(sub);
            }
        }
    }
    for task in tasks.iter_mut() {
        if let Some(subs) = by_task.remove(&task.task_id) {
            task.subscribers = subs;
        }
    }
}

fn load_subscribers(conn: &Connection, task_id: &str) -> Vec<TaskSubscriber> {
    let mut stmt = conn
        .prepare("SELECT session_key, notified, completion_round, desktop_only FROM task_subscriptions WHERE task_id = ?1")
        .unwrap();
    stmt.query_map(params![task_id], |r| {
        Ok(TaskSubscriber {
            session_key: r.get(0)?,
            notified: r.get::<_, i64>(1)? != 0,
            completion_round: r.get(2)?,
            desktop_only: r.get(3)?,
        })
    })
    .unwrap()
    .filter_map(Result::ok)
    .collect()
}

fn map_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<Session> {
    let ct: String = r.get(1)?;
    let tier: String = r.get(4)?;
    let mode: String = r.get(5)?;
    Ok(Session {
        session_key: r.get(0)?,
        chat_type: ChatType::from_str_lossy(&ct),
        chat_id: r.get(2)?,
        display_name: r.get(3)?,
        trust_tier: TrustTier::from_str_lossy(&tier),
        reply_mode: ReplyMode::from_str_lossy(&mode),
        harness_session_id: r.get(6)?,
        last_memory_hash: r.get(7)?,
        mcp_schema_sig: r.get(8)?,
        mcp_relay_at: r.get(9)?,
        updated_at: r.get(10)?,
    })
}

fn map_skill_candidate(r: &rusqlite::Row<'_>) -> rusqlite::Result<SkillCandidate> {
    Ok(SkillCandidate {
        candidate_id: r.get(0)?,
        skill_name: r.get(1)?,
        source_task_id: r.get(2)?,
        reason: r.get(3)?,
        markdown_content: r.get(4)?,
        status: r.get(5)?,
        installed_path: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
    })
}

fn map_message(r: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    let ct: String = r.get(4)?;
    let msg_type: String = r.get::<_, Option<String>>(13)?.unwrap_or_else(|| "text".into());
    let media_meta: Option<serde_json::Value> = r
        .get::<_, Option<String>>(14)?
        .and_then(|raw| serde_json::from_str(&raw).ok());
    Ok(Message {
        id: r.get(0)?,
        msg_uid: r.get(1)?,
        channel: r.get(2)?,
        bot_id: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
        chat_type: ChatType::from_str_lossy(&ct),
        chat_id: r.get(5)?,
        session_key: r.get(6)?,
        sender_id: r.get(7)?,
        sender_name: r.get(8)?,
        direction: r.get(9)?,
        content: r.get(10)?,
        is_mentioned: r.get::<_, i64>(11)? != 0,
        created_at: r.get(12)?,
        msg_type,
        media_meta,
    })
}

fn map_task(r: &rusqlite::Row<'_>) -> rusqlite::Result<Task> {
    let engine: String = r.get(5)?;
    Ok(Task {
        task_id: r.get(0)?,
        short_id: r.get(1)?,
        title: r.get(2)?,
        prompt: r.get(3)?,
        visibility: r.get(4)?,
        worker_engine: HarnessKind::from_str_opt(&engine).unwrap_or(HarnessKind::Antigravity),
        worker_model: r.get(18)?,
        worker_reasoning_effort: r.get(19)?,
        worker_session_id: r.get(6)?,
        readonly_sandbox: r.get::<_, i64>(20).unwrap_or(0) != 0,
        workspace_path: r.get(7)?,
        status: r.get(8)?,
        progress_note: r.get(9)?,
        result_summary: r.get(10)?,
        created_by_session: r.get(11)?,
        subscribers: Vec::new(),
        steps: r.get(12)?,
        elapsed_ms: r.get(13)?,
        board_order: r.get(14)?,
        archived: r.get::<_, i64>(15)? != 0,
        auto_resume_count: r.get::<_, i64>(21).unwrap_or(0),
        created_at: r.get(16)?,
        updated_at: r.get(17)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_db_path(label: &str) -> (PathBuf, PathBuf) {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "haro-db-test-{label}-{}-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default(),
            n
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("state.db");
        (db, dir)
    }

    #[test]
    fn migrates_legacy_schema_preserving_existing_rows() {
        let (db_path, dir) = temp_db_path("legacy-migration");
        {
            // 按线上真实旧库结构建表并写入历史数据（无 last_memory_hash、无 installed_path/updated_at）
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "
                CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                CREATE TABLE chat_sessions (
                    session_key TEXT PRIMARY KEY,
                    chat_type TEXT NOT NULL,
                    chat_id TEXT NOT NULL,
                    display_name TEXT NOT NULL,
                    trust_tier TEXT NOT NULL,
                    reply_mode TEXT NOT NULL,
                    harness_session_id TEXT,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    msg_uid TEXT UNIQUE NOT NULL,
                    channel TEXT NOT NULL,
                    chat_type TEXT NOT NULL,
                    chat_id TEXT NOT NULL,
                    session_key TEXT NOT NULL,
                    sender_id TEXT NOT NULL,
                    sender_name TEXT NOT NULL,
                    direction TEXT NOT NULL,
                    content TEXT NOT NULL,
                    is_mentioned INTEGER NOT NULL DEFAULT 0,
                    created_at INTEGER NOT NULL
                );
                CREATE TABLE tasks (
                    task_id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    prompt TEXT NOT NULL,
                    visibility TEXT NOT NULL,
                    worker_engine TEXT NOT NULL,
                    worker_session_id TEXT,
                    workspace_path TEXT NOT NULL,
                    status TEXT NOT NULL,
                    progress_note TEXT NOT NULL DEFAULT '',
                    result_summary TEXT NOT NULL DEFAULT '',
                    created_by_session TEXT NOT NULL,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE skill_candidates (
                    candidate_id TEXT PRIMARY KEY,
                    skill_name TEXT NOT NULL,
                    source_task_id TEXT,
                    reason TEXT NOT NULL,
                    markdown_content TEXT NOT NULL,
                    status TEXT NOT NULL DEFAULT 'pending_review',
                    created_at INTEGER NOT NULL
                );
                INSERT INTO chat_sessions VALUES (
                    'dm:owner1', 'dm', 'owner1', '主人', 'owner', 'auto', 'agy:conv-1', 1700000000000
                );
                INSERT INTO messages (msg_uid, channel, chat_type, chat_id, session_key, sender_id, sender_name, direction, content, is_mentioned, created_at)
                VALUES ('legacy-msg-1', 'wecom', 'dm', 'owner1', 'dm:owner1', 'owner1', '主人', 'in', '旧聊天记录保留测试', 1, 1700000000500);
                INSERT INTO skill_candidates VALUES (
                    'SK-legacy1', 'legacy-skill', 'T-1', '旧版草稿', '# old', 'approved', 1700000001000
                );
                INSERT INTO skill_candidates VALUES (
                    'SK-legacy2', 'pending-skill', NULL, '待审草稿', '# pending', 'pending_review', 1700000002000
                );
                ",
            )
            .unwrap();
        }

        // 连续两次打开（验证迁移幂等性且不丢失任何数据）
        let store = Store::open(&db_path).unwrap();
        drop(store);
        let store = Store::open(&db_path).unwrap();

        let sess = store.get_session("dm:owner1").unwrap();
        assert_eq!(sess.harness_session_id.as_deref(), Some("agy:conv-1"));
        assert_eq!(sess.last_memory_hash, None);

        store.update_session_memory_hash("dm:owner1", "abc123");
        assert_eq!(
            store.get_session("dm:owner1").unwrap().last_memory_hash.as_deref(),
            Some("abc123")
        );

        let legacy1 = store.get_skill_candidate("SK-legacy1").unwrap();
        assert_eq!(legacy1.status, "installed");
        assert_eq!(legacy1.updated_at, 1700000001000);
        assert_eq!(legacy1.installed_path, None);

        let updated = store
            .update_skill_candidate("SK-legacy2", "renamed-skill", "---\nname: renamed-skill\ndescription: test\n---\n\nbody", None)
            .unwrap();
        assert_eq!(updated.skill_name, "renamed-skill");
        assert!(updated.updated_at >= 1700000002000);

        let installed = store
            .update_skill_status("SK-legacy2", "installed", Some("/tmp/skills/renamed-skill/SKILL.md"))
            .unwrap();
        assert_eq!(installed.status, "installed");
        assert_eq!(
            installed.installed_path.as_deref(),
            Some("/tmp/skills/renamed-skill/SKILL.md")
        );

        let legacy_msg = store.get_message_by_uid("legacy-msg-1").unwrap();
        assert_eq!(legacy_msg.content, "旧聊天记录保留测试");
        assert_eq!(legacy_msg.msg_type, "text");
        assert!(legacy_msg.media_meta.is_none());

        let img_meta = serde_json::json!({
            "file_name": "haro.png",
            "image_path": "/tmp/haro.png",
            "mime": "image/png",
            "size_bytes": 1234,
            "media_id": "M123"
        });
        let img_msg = store
            .insert_message_with_media(
                "img-msg-1",
                "digital_employee",
                ChatType::Dm,
                "owner1",
                "dm:owner1",
                "digital_employee",
                "哈罗",
                "out",
                "[图片] haro.png（1.2 KB）",
                false,
                "image",
                Some(&img_meta),
            )
            .unwrap();
        assert_eq!(img_msg.msg_type, "image");
        let fetched_img = store.get_message_by_uid("img-msg-1").unwrap();
        assert_eq!(fetched_img.msg_type, "image");
        assert_eq!(
            fetched_img.media_meta.as_ref().and_then(|v| v.get("media_id")).and_then(|v| v.as_str()),
            Some("M123")
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn list_active_tasks_and_reconcile_interrupted_on_boot_work() {
        let (db_path, dir) = temp_db_path("active-reconcile");
        let store = Store::open(&db_path).unwrap();

        store
            .create_task("T-q", "排队任务", "p", "owner_only", HarnessKind::Antigravity, "/tmp/a", "dm:o", "queued", "wait")
            .unwrap();
        store
            .create_task("T-r", "运行任务", "p", "internal", HarnessKind::Codex, "/tmp/b", "group:g", "running", "run")
            .unwrap();
        store
            .create_task("T-w", "待审任务", "p", "owner_only", HarnessKind::Antigravity, "/tmp/c", "dm:o", "waiting_approval", "ap")
            .unwrap();
        store
            .create_task("T-d", "完成任务", "p", "owner_only", HarnessKind::Antigravity, "/tmp/d", "dm:o", "done", "ok")
            .unwrap();

        let active = store.list_active_tasks();
        let active_ids: Vec<&str> = active.iter().map(|t| t.task_id.as_str()).collect();
        assert_eq!(active_ids, vec!["T-q", "T-r"]);

        let reconciled = store.reconcile_interrupted_tasks_on_boot();
        assert_eq!(reconciled, 2);
        assert!(store.list_active_tasks().is_empty());
        assert_eq!(store.get_task("T-q").unwrap().status, "failed");
        assert_eq!(store.get_task("T-r").unwrap().status, "failed");
        assert_eq!(store.get_task("T-w").unwrap().status, "waiting_approval");
        assert_eq!(store.get_task("T-d").unwrap().status, "done");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn migrates_legacy_tasks_with_short_ids_and_persists_monotonic_sequence() {
        let (db_path, dir) = temp_db_path("short-id-migration");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "
                CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                CREATE TABLE chat_sessions (
                    session_key TEXT PRIMARY KEY,
                    chat_type TEXT NOT NULL,
                    chat_id TEXT NOT NULL,
                    display_name TEXT NOT NULL,
                    trust_tier TEXT NOT NULL,
                    reply_mode TEXT NOT NULL,
                    harness_session_id TEXT,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    msg_uid TEXT UNIQUE NOT NULL,
                    channel TEXT NOT NULL,
                    chat_type TEXT NOT NULL,
                    chat_id TEXT NOT NULL,
                    session_key TEXT NOT NULL,
                    sender_id TEXT NOT NULL,
                    sender_name TEXT NOT NULL,
                    direction TEXT NOT NULL,
                    content TEXT NOT NULL,
                    is_mentioned INTEGER NOT NULL DEFAULT 0,
                    created_at INTEGER NOT NULL
                );
                CREATE TABLE tasks (
                    task_id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    prompt TEXT NOT NULL,
                    visibility TEXT NOT NULL,
                    worker_engine TEXT NOT NULL,
                    worker_session_id TEXT,
                    workspace_path TEXT NOT NULL,
                    status TEXT NOT NULL,
                    progress_note TEXT NOT NULL DEFAULT '',
                    result_summary TEXT NOT NULL DEFAULT '',
                    created_by_session TEXT NOT NULL,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE skill_candidates (
                    candidate_id TEXT PRIMARY KEY,
                    skill_name TEXT NOT NULL,
                    source_task_id TEXT,
                    reason TEXT NOT NULL,
                    markdown_content TEXT NOT NULL,
                    status TEXT NOT NULL DEFAULT 'pending_review',
                    created_at INTEGER NOT NULL
                );
                INSERT INTO tasks VALUES (
                    'T-20261211-001-b0c8', '最早任务', 'p1', 'owner_only', 'antigravity', NULL, '/tmp/1', 'done', 'ok', '结论1', 'dm:o', 1700000001000, 1700000061000
                );
                INSERT INTO tasks VALUES (
                    'T-20261211-001-59d0', '同日撞号任务二', 'p2', 'internal', 'codex', NULL, '/tmp/2', 'failed', 'err', '异常2', 'group:g', 1700000002000, 1700000022000
                );
                INSERT INTO tasks VALUES (
                    'T-20261211-001-f9b4', '同日撞号任务三', 'p3', 'owner_only', 'claude_code', NULL, '/tmp/3', 'running', 'step', '', 'dm:o', 1700000003000, 1700000010000
                );
                ",
            )
            .unwrap();
        }

        // 连续两次打开，验证幂等与顺序不乱
        let store = Store::open(&db_path).unwrap();
        drop(store);
        let store = Store::open(&db_path).unwrap();

        let t1 = store.get_task("T-20261211-001-b0c8").unwrap();
        let t2 = store.get_task("T-20261211-001-59d0").unwrap();
        let t3 = store.get_task("T-20261211-001-f9b4").unwrap();
        assert_eq!(t1.short_id, 1);
        assert_eq!(t1.short_ref(), "#1");
        assert_eq!(t1.elapsed_ms, 60_000);
        assert_eq!(t2.short_id, 2);
        assert_eq!(t2.elapsed_ms, 20_000);
        assert_eq!(t3.short_id, 3);
        assert_eq!(t3.elapsed_ms, 0);

        // 重启后再新建任务，short_id 延续递增为 4，绝不重置归零
        drop(store);
        let store = Store::open(&db_path).unwrap();
        let t4 = store
            .create_task(
                "T-20261212-001-aaaa",
                "重启后新任务",
                "新指令",
                "owner_only",
                HarnessKind::Antigravity,
                "/tmp/4",
                "dm:o",
                "queued",
                "wait",
            )
            .unwrap();
        assert_eq!(t4.short_id, 4);
        assert_eq!(t4.short_ref(), "#4");

        // 短号与长 ID 解析兼容
        assert_eq!(store.resolve_task_ref("#2").unwrap().task_id, "T-20261211-001-59d0");
        assert_eq!(store.resolve_task_ref("＃2").unwrap().task_id, "T-20261211-001-59d0");
        assert_eq!(store.resolve_task_ref("4").unwrap().task_id, "T-20261212-001-aaaa");
        assert_eq!(
            store.resolve_task_ref("T-20261211-001-b0c8").unwrap().short_id,
            1
        );

        // 改标题、指标更新、排序与归档、按可见域检索
        let renamed = store.rename_task_title("#2", "修好支付分支").unwrap();
        assert_eq!(renamed.title, "修好支付分支");

        let metriced = store
            .update_task_metrics("T-20261212-001-aaaa", Some(7), Some(15_200), Some("推进7步"))
            .unwrap();
        assert_eq!(metriced.steps, 7);
        assert_eq!(metriced.elapsed_ms, 15_200);

        // 已取消/已完成任务拒绝被延迟的 update_task_metrics 或 finish_task 覆写状态
        assert!(store
            .finish_task("T-20261212-001-aaaa", "cancelled", "已被中止", Some("中止"), None, None, None)
            .is_some());
        assert!(store
            .update_task_metrics("T-20261212-001-aaaa", Some(9), Some(20_000), Some("覆盖尝试"))
            .is_none());
        assert!(store
            .finish_task("T-20261212-001-aaaa", "done", "覆盖尝试", Some("覆盖"), None, None, None)
            .is_none());
        let stayed_cancelled = store.get_task("T-20261212-001-aaaa").unwrap();
        assert_eq!(stayed_cancelled.status, "cancelled");
        assert_eq!(stayed_cancelled.progress_note, "已被中止");

        let archived = store
            .update_task_board_state("#1", Some(120.5), Some(true))
            .unwrap();
        assert!(archived.archived);
        assert!((archived.board_order - 120.5).abs() < f64::EPSILON);

        let internal_hits = store.search_tasks_for_tier("#1", TrustTier::Internal, 10);
        assert!(internal_hits.is_empty());
        let owner_hits = store.search_tasks_for_tier("#1", TrustTier::Owner, 10);
        assert!(owner_hits.len() == 1);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn migrates_opaque_ids_and_supports_contact_alias_sync() {
        let (db_path, dir) = temp_db_path("contact-backfill");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "
                CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                CREATE TABLE chat_sessions (
                    session_key TEXT PRIMARY KEY,
                    chat_type TEXT NOT NULL,
                    chat_id TEXT NOT NULL,
                    display_name TEXT NOT NULL,
                    trust_tier TEXT NOT NULL,
                    reply_mode TEXT NOT NULL,
                    harness_session_id TEXT,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    msg_uid TEXT UNIQUE NOT NULL,
                    channel TEXT NOT NULL,
                    chat_type TEXT NOT NULL,
                    chat_id TEXT NOT NULL,
                    session_key TEXT NOT NULL,
                    sender_id TEXT NOT NULL,
                    sender_name TEXT NOT NULL,
                    direction TEXT NOT NULL,
                    content TEXT NOT NULL,
                    is_mentioned INTEGER NOT NULL DEFAULT 0,
                    created_at INTEGER NOT NULL
                );
                CREATE TABLE tasks (
                    task_id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    prompt TEXT NOT NULL,
                    visibility TEXT NOT NULL,
                    worker_engine TEXT NOT NULL,
                    worker_session_id TEXT,
                    workspace_path TEXT NOT NULL,
                    status TEXT NOT NULL,
                    progress_note TEXT NOT NULL DEFAULT '',
                    result_summary TEXT NOT NULL DEFAULT '',
                    created_by_session TEXT NOT NULL,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE skill_candidates (
                    candidate_id TEXT PRIMARY KEY,
                    skill_name TEXT NOT NULL,
                    source_task_id TEXT,
                    reason TEXT NOT NULL,
                    markdown_content TEXT NOT NULL,
                    status TEXT NOT NULL DEFAULT 'pending_review',
                    created_at INTEGER NOT NULL
                );
                INSERT INTO settings VALUES ('app_settings', '{\"bot_name\":\"哈罗\",\"channels\":{\"wecom\":{\"enabled\":true,\"bot_id\":\"b1\",\"secret\":\"s1\"},\"feishu\":{\"enabled\":false,\"app_id\":\"\",\"app_secret\":\"\"},\"dingtalk\":{\"enabled\":false,\"client_id\":\"\",\"client_secret\":\"\"}},\"owner_user_ids\":[\"wo7Vv_OWNER_1234\"],\"default_unknown_dm_tier\":\"external\",\"orchestrator_harness\":\"antigravity\",\"default_worker_harness\":\"antigravity\",\"routing_rules\":[],\"orchestrator_workspace\":\"/tmp\",\"tasks_workspace_root\":\"/tmp\",\"skills_install_root\":\"/tmp\",\"antigravity_project_id\":\"\",\"antigravity_orchestrator_model\":\"flash\",\"antigravity_worker_model\":\"pro\",\"debounce_window_ms\":1500,\"orchestrator_timeout_sec\":90,\"worker_idle_timeout_sec\":1800,\"port\":8787}');
                INSERT INTO chat_sessions VALUES ('dm:wo7Vv_OWNER_1234', 'dm', 'wo7Vv_OWNER_1234', 'wo7Vv_OWNER_1234', 'owner', 'auto', NULL, 1700000000000);
                INSERT INTO chat_sessions VALUES ('group:wr888_GROUP_5678', 'group', 'wr888_GROUP_5678', '群聊 wr888_GROUP_5678', 'internal', 'mention_only', NULL, 1700000000000);
                INSERT INTO messages (msg_uid, channel, chat_type, chat_id, session_key, sender_id, sender_name, direction, content, is_mentioned, created_at)
                VALUES ('m1', 'wecom', 'dm', 'wo7Vv_OWNER_1234', 'dm:wo7Vv_OWNER_1234', 'wo7Vv_OWNER_1234', 'wo7Vv_OWNER_1234', 'in', '查看服务器日志', 1, 1700000000100);
                INSERT INTO messages (msg_uid, channel, chat_type, chat_id, session_key, sender_id, sender_name, direction, content, is_mentioned, created_at)
                VALUES ('m2', 'wecom', 'group', 'wr888_GROUP_5678', 'group:wr888_GROUP_5678', 'wo999_USER_ABCD', 'wo999_USER_ABCD', 'in', '帮我看下订单', 1, 1700000000200);
                INSERT INTO tasks VALUES ('T-legacy-agy', '旧任务', 'p', 'owner_only', 'antigravity', 'agy:01fe2271', '/tmp', 'done', '子会话已启动（agy:01fe2271）', 'ok', 'dm:wo7Vv_OWNER_1234', 1700000000000, 1700000001000);
                ",
            )
            .unwrap();
        }

        let store = Store::open(&db_path).unwrap();
        assert_eq!(
            store.get_session("dm:wo7Vv_OWNER_1234").unwrap().display_name,
            "主人"
        );
        assert_eq!(
            store.get_session("group:wr888_GROUP_5678").unwrap().display_name,
            "内部群 · 尾号5678"
        );
        assert_eq!(store.get_message_by_uid("m1").unwrap().sender_name, "主人");
        assert_eq!(store.get_message_by_uid("m1").unwrap().bot_id, "bot-wecom-main");
        assert_eq!(store.get_message_by_uid("m2").unwrap().bot_id, "bot-wecom-main");
        assert_eq!(
            store.get_message_by_uid("m2").unwrap().sender_name,
            "私聊用户 · 尾号ABCD"
        );
        let legacy_task = store.get_task("T-legacy-agy").unwrap();
        assert_eq!(
            legacy_task.progress_note,
            "后台子会话已就绪，开始处理..."
        );
        assert_eq!(legacy_task.worker_model, None);
        assert_eq!(legacy_task.worker_reasoning_effort, None);

        let routed_task = store
            .create_task_with_route_and_classification(
                "T-routed-codex",
                "带模型测试",
                "检查接口",
                "owner_only",
                HarnessKind::Codex,
                Some("gpt-6.3-astra"),
                Some("xhigh"),
                "/tmp",
                "dm:wo7Vv_OWNER_1234",
                "queued",
                "等待执行",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(routed_task.worker_model.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(routed_task.worker_reasoning_effort.as_deref(), Some("xhigh"));
        let fetched_routed = store.get_task("T-routed-codex").unwrap();
        assert_eq!(fetched_routed.worker_model.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(
            fetched_routed.worker_reasoning_effort.as_deref(),
            Some("xhigh")
        );

        // 手动起备注应同步到历史消息与会话，且 FTS/search_messages 可正常检索新备注名
        let saved = store
            .upsert_contact_manual("wo999_USER_ABCD", "user", "研发老张", Some("后端负责人"))
            .unwrap()
            .unwrap();
        assert_eq!(saved.display_name, "研发老张");
        assert_eq!(saved.source, "manual");
        assert_eq!(
            store.get_message_by_uid("m2").unwrap().sender_name,
            "研发老张"
        );
        assert_eq!(store.search_messages("研发老张", 5).len(), 1);

        // 企微 API 回传真实姓名时：若已有 manual 备注，只存 real_name 不覆盖手工备注
        let api_kept = store
            .upsert_contact_real_name("wo999_USER_ABCD", "user", "张伟", "wecom_api")
            .unwrap()
            .unwrap();
        assert_eq!(api_kept.display_name, "研发老张");
        assert_eq!(api_kept.real_name, "张伟");

        // 清空手工备注后自动回退到已缓存的企微真名
        let reverted = store
            .upsert_contact_manual("wo999_USER_ABCD", "user", "", None)
            .unwrap()
            .unwrap();
        assert_eq!(reverted.display_name, "张伟");
        assert_eq!(reverted.source, "wecom_api");
        assert_eq!(store.get_message_by_uid("m2").unwrap().sender_name, "张伟");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn busy_timeout_wal_checkpoint_and_drop_truncate_keep_wal_bounded() {
        let (db_path, dir) = temp_db_path("wal-truncate");
        let wal_path = dir.join("state.db-wal");
        {
            let store = Store::open(&db_path).unwrap();
            assert_eq!(store.wal_path(), wal_path);
            {
                let conn = store.conn.lock().unwrap();
                let busy: i64 = conn
                    .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
                    .unwrap();
                let mode: String = conn
                    .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                    .unwrap();
                assert!(busy >= 5000, "expected busy_timeout >= 5000, got {busy}");
                assert_eq!(mode.to_lowercase(), "wal");
            }

            // 创建另一条并发连接写入少量记录并持有极短事务，验证 busy_timeout 不立即报 database is locked
            for i in 0..40 {
                store
                    .create_task(
                        &format!("T-wal-{i}"),
                        &format!("WAL 压力测试 {i}"),
                        &"长内容".repeat(400),
                        "owner_only",
                        HarnessKind::Codex,
                        "/tmp/wal",
                        "dm:owner",
                        "done",
                        "完成",
                    )
                    .unwrap();
            }
            assert!(store.wal_size_bytes() > 0, "expected non-empty WAL after batch writes");

            // 超过阈值时自动 TRUNCATE 回收 WAL 至 0 字节
            assert!(store.checkpoint_wal_if_large(1024).unwrap());
            assert_eq!(store.wal_size_bytes(), 0);

            // 再写入一笔形成非空 WAL，验证 Drop 时自动执行 wal_checkpoint(TRUNCATE)
            store
                .create_task(
                    "T-wal-drop",
                    "Drop 清理测试",
                    &"尾部数据".repeat(200),
                    "owner_only",
                    HarnessKind::Codex,
                    "/tmp/wal",
                    "dm:owner",
                    "done",
                    "完成",
                )
                .unwrap();
            assert!(store.wal_size_bytes() > 0);
        }

        // Store Drop 后，WAL 文件应已回收为 0 字节或已清理
        let remaining_wal = std::fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
        assert_eq!(remaining_wal, 0, "WAL must be truncated on Store::drop");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn list_tasks_for_tier_pushes_visibility_and_status_filter_to_sql_before_limit() {
        let (db_path, dir) = temp_db_path("sql-pushdown");
        let store = Store::open(&db_path).unwrap();

        // 先写入 5 条较旧的 internal 活跃任务
        for i in 1..=5 {
            store
                .create_task(
                    &format!("T-int-{i}"),
                    &format!("群任务 {i}"),
                    "执行",
                    "internal",
                    HarnessKind::Codex,
                    "/tmp/int",
                    "group:g1",
                    "running",
                    "进行中",
                )
                .unwrap();
        }
        // 再写入 200 条更新时间戳的 owner_only 任务，远超 list_tasks_for_tier 的 LIMIT 120
        for i in 1..=200 {
            store
                .create_task(
                    &format!("T-own-{i:03}"),
                    &format!("主人任务 {i}"),
                    "执行",
                    "owner_only",
                    HarnessKind::Codex,
                    "/tmp/own",
                    "dm:owner",
                    "done",
                    "完成",
                )
                .unwrap();
        }

        let visible_internal = store.list_tasks_for_tier(TrustTier::Internal, false);
        assert_eq!(
            visible_internal.len(),
            5,
            "SQL WHERE pushdown must not let newer owner_only tasks crowd out internal tasks before LIMIT"
        );
        assert!(visible_internal.iter().all(|t| t.visibility == "internal"));

        let active_owner = store.list_tasks_for_tier(TrustTier::Owner, false);
        assert_eq!(
            active_owner.len(),
            5,
            "active_only=false must filter status IN active inside SQL before LIMIT"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn fts5_search_uses_trigram_index_and_handles_short_cjk_symbols_and_incremental_updates() {
        let (db_path, dir) = temp_db_path("fts5-trigram");
        let store = Store::open(&db_path).unwrap();

        let _ = store.ensure_session("dm:u1", ChatType::Dm, "u1", "张三", TrustTier::Owner);
        store
            .insert_message(
                "msg-1",
                "wecom",
                ChatType::Dm,
                "u1",
                "dm:u1",
                "u1",
                "张三",
                "in",
                "请排查长期高用量卡顿并优化分页检索与锁等待",
                true,
            )
            .unwrap();
        store
            .insert_message(
                "msg-2",
                "wecom",
                ChatType::Dm,
                "u1",
                "dm:u1",
                "u1",
                "张三",
                "in",
                "今日吞吐提升100%且支持 \"quoted\" 参数与短词锁释放",
                false,
            )
            .unwrap();

        // 1. 3 字及以上查询经 EXPLAIN QUERY PLAN 确认走了 messages_fts 虚表索引
        {
            let (where_sql, params_vec) = super::build_message_filter_sql(None, None, Some("高用量"));
            let plan_sql = format!("EXPLAIN QUERY PLAN SELECT id FROM messages WHERE {where_sql}");
            let conn = store.conn.lock().unwrap();
            let refs: Vec<&dyn rusqlite::ToSql> =
                params_vec.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
            let mut stmt = conn.prepare(&plan_sql).unwrap();
            let plans: Vec<String> = stmt
                .query_map(refs.as_slice(), |r| r.get::<_, String>(3))
                .unwrap()
                .filter_map(Result::ok)
                .collect();
            assert!(
                plans.iter().any(|p| p.contains("messages_fts")),
                "expected query plan to use messages_fts, got: {plans:?}"
            );
        }

        // 2. 长词、短中文词（1~2 字）、特殊符号与跨列混合条件均 100% 精确召回
        assert_eq!(store.search_messages("高用量", 10).len(), 1);
        assert_eq!(store.search_messages("卡顿", 10).len(), 1);
        assert_eq!(store.search_messages("锁", 10).len(), 2);
        assert_eq!(store.search_messages("100%", 10).len(), 1);
        assert_eq!(store.search_messages("\"quoted\"", 10).len(), 1);
        assert_eq!(store.search_messages("高用量 锁", 10).len(), 1);
        assert_eq!(store.search_messages("张三 吞吐提升", 10).len(), 1);

        // 3. 改备注与删除消息由 messages_au / messages_ad 触发器按行增量同步到 messages_fts，无需整表 rebuild
        store
            .upsert_contact_manual("u1", "user", "研发主管老张", None)
            .unwrap();
        assert_eq!(store.search_messages("研发主管老张", 10).len(), 2);
        assert_eq!(store.search_messages("研发主管老张 吞吐提升", 10).len(), 1);
        assert_eq!(store.search_messages("张三", 10).len(), 0);

        {
            let conn = store.conn.lock().unwrap();
            conn.execute("DELETE FROM messages WHERE msg_uid = 'msg-2'", [])
                .unwrap();
        }
        assert_eq!(store.search_messages("研发主管老张", 10).len(), 1);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn paginated_messages_sessions_contacts_and_cold_pruning_preserve_core_data() {
        let (db_path, dir) = temp_db_path("page-prune");
        let store = Store::open(&db_path).unwrap();

        for i in 1..=7 {
            let cid = format!("u{i}");
            let sk = format!("dm:{cid}");
            store
                .upsert_contact_manual(&cid, "user", &format!("测试同学{i}"), None)
                .unwrap();
            store
                .ensure_session(&sk, ChatType::Dm, &cid, &format!("测试同学{i}"), TrustTier::Owner)
                .unwrap();
            store
                .insert_message(
                    &format!("m-{i}"),
                    "wecom",
                    ChatType::Dm,
                    &cid,
                    &sk,
                    &cid,
                    &format!("测试同学{i}"),
                    "in",
                    &format!("分页消息第 {i} 条 关键词性能"),
                    true,
                )
                .unwrap();
        }

        let (p1, more1, cursor1, total1) = store.recent_messages_page(None, None, None, 3);
        assert_eq!(total1, 7);
        assert!(more1);
        assert_eq!(p1.len(), 3);
        assert_eq!(p1.iter().map(|m| m.msg_uid.as_str()).collect::<Vec<_>>(), vec!["m-5", "m-6", "m-7"]);
        assert_eq!(cursor1, Some(p1[0].id));

        let (p2, more2, cursor2, total2) = store.recent_messages_page(None, cursor1, None, 3);
        assert_eq!(total2, 7);
        assert!(more2);
        assert_eq!(p2.iter().map(|m| m.msg_uid.as_str()).collect::<Vec<_>>(), vec!["m-2", "m-3", "m-4"]);

        let (p3, more3, cursor3, _) = store.recent_messages_page(None, cursor2, None, 3);
        assert!(!more3);
        assert!(cursor3.is_none());
        assert_eq!(p3.iter().map(|m| m.msg_uid.as_str()).collect::<Vec<_>>(), vec!["m-1"]);

        let (sp1, stotal1, smore1) = store.list_sessions_page(3, 0, Some("测试同学"));
        assert_eq!(stotal1, 7);
        assert!(smore1);
        assert_eq!(sp1.len(), 3);

        let (cp1, ctotal1, cmore1) = store.list_contacts_page(4, 0, None);
        assert_eq!(ctotal1, 7);
        assert!(cmore1);
        assert_eq!(cp1.len(), 4);

        // 冷数据裁剪：旧已完结组织事件与旧 missing 资源大摘录可瘦身，待处理事件、最新归档态与任务/史诗核心保留
        let now = 2_000_000_000_000i64;
        let old = now - 60 * 86_400_000i64;
        store
            .create_task(
                "T-done-cold",
                "旧完结任务",
                "p",
                "owner_only",
                HarnessKind::Codex,
                "/tmp",
                "dm:u1",
                "running",
                "执行中",
            )
            .unwrap();
        let _ = store.finish_task(
            "T-done-cold",
            "done",
            "已完成",
            Some("永久保留核心总结"),
            None,
            None,
            None,
        );
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO organization_events(request_id,event_type,object_kind,object_id,origin,state,payload_json,created_at,updated_at)
                 VALUES('r-old-applied','task_assignment_updated','task','T-done-cold','dispatch','applied','{}',?1,?1),
                       ('r-old-pending','archive_sync','engine_session','codex:pending','user','pending','{}',?1,?1),
                       ('r-old-arch-1','archive_sync','engine_session','codex:s1','user','applied','{}',?1,?1),
                       ('r-old-arch-latest','archive_sync','engine_session','codex:s1','user','applied','{}',?2,?2)",
                params![old, old + 1000],
            )
            .unwrap();
            let big_excerpt = "长摘录测试".repeat(500);
            conn.execute(
                "INSERT INTO epic_resources(resource_id,epic_id,task_id,kind,title,locator,summary,excerpt,resource_state,created_at,updated_at)
                 VALUES('res-old-missing','epic-foundation','T-done-cold','artifact','report.md','/tmp/missing/report.md','报告摘要',?1,'missing',?2,?2)",
                params![big_excerpt, old],
            )
            .unwrap();
        }
        let (deleted_events, trimmed_excerpts) = store.prune_cold_records(30, now).unwrap();
        assert!(deleted_events >= 2);
        assert_eq!(trimmed_excerpts, 1);

        {
            let conn = store.conn.lock().unwrap();
            let pending_exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM organization_events WHERE request_id='r-old-pending')",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(pending_exists);
            let latest_arch_exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM organization_events WHERE request_id='r-old-arch-latest')",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(latest_arch_exists);
            let old_trimmed: (String, String) = conn
                .query_row(
                    "SELECT summary, excerpt FROM epic_resources WHERE resource_id='res-old-missing'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(old_trimmed.0, "报告摘要");
            assert!(!old_trimmed.1.is_empty() && old_trimmed.1.chars().count() <= 1024);
        }
        assert_eq!(
            store.get_task("T-done-cold").unwrap().result_summary,
            "永久保留核心总结"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn calendar_day_pagination_around_jump_and_bot_filter_use_indexes_accurately() {
        let (db_path, dir) = temp_db_path("calendar-index");
        let store = Store::open(&db_path).unwrap();
        let tz = 480; // UTC+8

        // 验证 4 个时间范围索引均已落盘
        {
            let conn = store.conn.lock().unwrap();
            let mut stmt = conn.prepare("PRAGMA index_list(messages)").unwrap();
            let idx_names: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .filter_map(Result::ok)
                .collect();
            for expected in [
                "idx_messages_created",
                "idx_messages_session_created",
                "idx_messages_bot_created",
                "idx_messages_bot_session_created",
            ] {
                assert!(idx_names.iter().any(|n| n == expected), "missing index {expected}: {idx_names:?}");
            }
        }

        // 在 UTC+8 边界构造跨月跨机器人测试消息：
        // - 2026-11-30 23:50+08:00 (UTC 2026-11-30 15:50Z) -> bot-a
        // - 2026-12-01 00:05+08:00 (UTC 2026-11-30 16:05Z) -> bot-b
        // - 2026-12-12 全天写入 120 条消息（bot-a 80 条、bot-b 40 条）
        let ts_nov30 = NaiveDate::from_ymd_opt(2026, 11, 30)
            .unwrap()
            .and_hms_opt(15, 50, 0)
            .unwrap()
            .and_utc()
            .timestamp_millis();
        let ts_dec01_early = NaiveDate::from_ymd_opt(2026, 11, 30)
            .unwrap()
            .and_hms_opt(16, 5, 0)
            .unwrap()
            .and_utc()
            .timestamp_millis();
        let ts_dec12_base = NaiveDate::from_ymd_opt(2026, 12, 12)
            .unwrap()
            .and_hms_opt(2, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp_millis();

        store
            .insert_message_full(
                "nov-30",
                "wecom",
                "bot-a",
                ChatType::Dm,
                "u1",
                "dm:u1",
                "u1",
                "张三",
                "in",
                "十一月边界消息 关键锚点",
                true,
                "text",
                None,
                Some(ts_nov30),
            )
            .unwrap();
        store
            .insert_message_full(
                "dec-01",
                "wecom",
                "bot-b",
                ChatType::Group,
                "g1",
                "group:g1",
                "u2",
                "李四",
                "in",
                "十二月零点刚过消息 关键锚点",
                true,
                "text",
                None,
                Some(ts_dec01_early),
            )
            .unwrap();

        let mut target_mid_id = 0i64;
        for i in 1..=120 {
            let bot = if i % 3 == 0 { "bot-b" } else { "bot-a" };
            let sk = if i % 3 == 0 { "group:g1" } else { "dm:u1" };
            let cid = if i % 3 == 0 { "g1" } else { "u1" };
            let content = if i == 45 {
                "第45条命中目标：排查长周期索引分页跳转".to_string()
            } else {
                format!("十二月十二日第 {i} 条消息")
            };
            let inserted = store
                .insert_message_full(
                    &format!("dec12-{i:03}"),
                    "wecom",
                    bot,
                    if i % 3 == 0 { ChatType::Group } else { ChatType::Dm },
                    cid,
                    sk,
                    "u1",
                    "张三",
                    if i % 2 == 0 { "out" } else { "in" },
                    &content,
                    false,
                    "text",
                    None,
                    Some(ts_dec12_base + (i as i64) * 1000),
                )
                .unwrap();
            if i == 45 {
                target_mid_id = inserted.id;
            }
        }

        // 1. 核对按月日历索引及跨月相邻日（UTC+8 下 11-30 与 12-01 分属两天且跨月）
        let cal_dec = store
            .query_messages_calendar(Some("2026-12"), tz, None, None, None)
            .unwrap();
        assert_eq!(cal_dec.month, "2026-12");
        assert_eq!(cal_dec.latest_date.as_deref(), Some("2026-12-12"));
        assert_eq!(cal_dec.prev_month_last_date.as_deref(), Some("2026-11-30"));
        assert_eq!(cal_dec.next_month_first_date, None);
        assert_eq!(cal_dec.month_total, 121);
        assert_eq!(
            cal_dec.days,
            vec![
                CalendarDayCount { date: "2026-12-01".into(), count: 1 },
                CalendarDayCount { date: "2026-12-12".into(), count: 120 },
            ]
        );

        let cal_nov_bot_b = store
            .query_messages_calendar(Some("2026-11"), tz, None, Some("bot-b"), None)
            .unwrap();
        assert_eq!(cal_nov_bot_b.days.len(), 0);
        assert_eq!(cal_nov_bot_b.next_month_first_date.as_deref(), Some("2026-12-01"));
        assert_eq!(cal_nov_bot_b.latest_date.as_deref(), Some("2026-12-12"));

        let cal_search = store
            .query_messages_calendar(Some("2026-12"), tz, None, None, Some("关键锚点"))
            .unwrap();
        assert_eq!(cal_search.days.len(), 1);
        assert_eq!(cal_search.days[0].date, "2026-12-01");
        assert_eq!(cal_search.prev_month_last_date.as_deref(), Some("2026-11-30"));

        // 2. 单日切片 + before/after 双向分页 + bot_id 过滤
        let day_p1 = store
            .query_messages_window(None, None, Some("2026-12-12"), None, None, None, None, None, None, tz, 50)
            .unwrap();
        assert_eq!(day_p1.total, 120);
        assert_eq!(day_p1.items.len(), 50);
        assert!(day_p1.has_more_older);
        assert!(!day_p1.has_more_newer);
        assert_eq!(day_p1.items[0].msg_uid, "dec12-071");
        assert_eq!(day_p1.items[49].msg_uid, "dec12-120");

        let day_p2 = store
            .query_messages_window(
                None,
                None,
                Some("2026-12-12"),
                None,
                day_p1.next_before_created_at,
                day_p1.next_before_id,
                None,
                None,
                None,
                tz,
                50,
            )
            .unwrap();
        assert_eq!(day_p2.items.len(), 50);
        assert!(day_p2.has_more_older);
        assert!(day_p2.has_more_newer);
        assert_eq!(day_p2.items[0].msg_uid, "dec12-021");
        assert_eq!(day_p2.items[49].msg_uid, "dec12-070");

        let bot_b_day = store
            .query_messages_window(None, Some("bot-b"), Some("2026-12-12"), None, None, None, None, None, None, tz, 60)
            .unwrap();
        assert_eq!(bot_b_day.total, 40);
        assert!(bot_b_day.items.iter().all(|m| m.bot_id == "bot-b"));

        // 3. 全局搜索命中后 around_id 一键跳入中间上下文并支持向更晚翻页
        let hit_search = store
            .query_messages_window(None, None, None, None, None, None, None, None, Some("长周期索引分页跳转"), tz, 20)
            .unwrap();
        assert_eq!(hit_search.total, 1);
        assert_eq!(hit_search.items[0].id, target_mid_id);

        let jumped = store
            .query_messages_window(None, None, Some("2026-12-12"), Some(target_mid_id), None, None, None, None, None, tz, 20)
            .unwrap();
        assert_eq!(jumped.anchor_id, Some(target_mid_id));
        assert!(jumped.has_more_older);
        assert!(jumped.has_more_newer);
        assert!(jumped.items.iter().any(|m| m.id == target_mid_id));

        let newer_after_jump = store
            .query_messages_window(
                None,
                None,
                Some("2026-12-12"),
                None,
                None,
                None,
                jumped.next_after_created_at,
                jumped.next_after_id,
                None,
                tz,
                20,
            )
            .unwrap();
        assert!(!newer_after_jump.items.is_empty());
        assert!(newer_after_jump.items[0].created_at > jumped.items.last().unwrap().created_at);

        // 4. EXPLAIN QUERY PLAN 验证日历聚合与单日范围切片命中索引，无无界全表排序
        {
            let conn = store.conn.lock().unwrap();
            let mut stmt = conn
                .prepare(
                    "EXPLAIN QUERY PLAN
                     SELECT created_at FROM messages
                     WHERE bot_id = 'bot-a' AND created_at >= 1000 AND created_at < 9999999999999
                     ORDER BY created_at DESC, id DESC LIMIT 1",
                )
                .unwrap();
            let plans: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(3))
                .unwrap()
                .filter_map(Result::ok)
                .collect();
            assert!(
                plans.iter().any(|p| p.contains("idx_messages_bot_created")),
                "expected idx_messages_bot_created covering scan, got: {plans:?}"
            );
            assert!(
                !plans.iter().any(|p| p.contains("USE TEMP B-TREE")),
                "unexpected temp b-tree sort in plan: {plans:?}"
            );
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn boot_resume_plan_enforces_cap_and_manual_resume_resets_counter_and_subscriptions() {
        let (db_path, dir) = temp_db_path("boot-and-manual-resume");
        let store = Store::open(&db_path).unwrap();

        store
            .create_task(
                "T-auto",
                "中断任务A",
                "原始指令",
                "owner_only",
                HarnessKind::Codex,
                "/tmp/a",
                "dm:o",
                "running",
                "执行中",
            )
            .unwrap();
        store
            .update_task("T-auto", None, None, None, Some("codex:sess-orig-1"))
            .unwrap();
        store.mark_subscription_notified("T-auto", "dm:o", 0);

        // 第 1 次重启：自动续跑计数 0 -> 1，切回 queued，保留原会话 ID 且重置订阅通知标记
        let plan1 = store.prepare_interrupted_tasks_for_boot_resume(2);
        assert_eq!(plan1.resumable.len(), 1);
        assert!(plan1.exhausted.is_empty());
        assert_eq!(plan1.resumable[0].task_id, "T-auto");
        assert_eq!(plan1.resumable[0].status, "queued");
        assert_eq!(plan1.resumable[0].auto_resume_count, 1);
        assert_eq!(
            plan1.resumable[0].worker_session_id.as_deref(),
            Some("codex:sess-orig-1")
        );
        assert!(!plan1.resumable[0].subscribers[0].notified);

        // 第 2 次重启：自动续跑计数 1 -> 2，仍允许续跑
        store
            .update_task("T-auto", Some("running"), Some("执行中"), None, None)
            .unwrap();
        let plan2 = store.prepare_interrupted_tasks_for_boot_resume(2);
        assert_eq!(plan2.resumable.len(), 1);
        assert_eq!(plan2.resumable[0].auto_resume_count, 2);

        // 第 3 次重启：达到上限 2 次，安全收口为 failed，防止死循环
        let plan3 = store.prepare_interrupted_tasks_for_boot_resume(2);
        assert!(plan3.resumable.is_empty());
        assert_eq!(plan3.exhausted.len(), 1);
        assert_eq!(plan3.exhausted[0].status, "failed");
        assert!(plan3.exhausted[0].result_summary.contains("上限"));

        // 手动续跑：归档后的 failed 任务也可原地恢复 queued、归零 auto_resume_count、取消归档、重置 notified
        store
            .update_task_board_state("T-auto", None, Some(true))
            .unwrap();
        store.mark_subscription_notified("T-auto", "dm:o", 0);
        let resumed = store
            .prepare_task_for_manual_resume("T-auto", "正在沿用原会话继续执行...")
            .expect("manual resume should succeed");
        assert_eq!(resumed.task_id, "T-auto");
        assert_eq!(resumed.status, "queued");
        assert!(!resumed.archived);
        assert_eq!(resumed.auto_resume_count, 0);
        assert_eq!(resumed.result_summary, "");
        assert_eq!(
            resumed.worker_session_id.as_deref(),
            Some("codex:sess-orig-1")
        );
        assert!(!resumed.subscribers[0].notified);

        // 已处于 queued/running 的任务不可重复手动续跑
        assert!(store
            .prepare_task_for_manual_resume("T-auto", "重复")
            .is_none());

        let _ = std::fs::remove_dir_all(dir);
    }
}
