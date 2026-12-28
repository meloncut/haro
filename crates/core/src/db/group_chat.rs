use super::*;
use crate::group_chat::GroupChatConfig;

impl Store {
    pub(super) fn init_group_chat_schema(&self) -> Result<()> {
        self.conn.lock().unwrap().execute_batch("CREATE TABLE IF NOT EXISTS group_chat_configs (bot_id TEXT NOT NULL, session_key TEXT NOT NULL, config TEXT NOT NULL, PRIMARY KEY(bot_id, session_key));
            CREATE TABLE IF NOT EXISTS group_reply_budget (id INTEGER PRIMARY KEY, bot_id TEXT NOT NULL, session_key TEXT NOT NULL, created_at INTEGER NOT NULL);
            CREATE INDEX IF NOT EXISTS idx_group_reply_budget ON group_reply_budget(bot_id, session_key, created_at);")?;
        Ok(())
    }

    pub fn group_chat_config(&self, bot: &str, session: &str) -> Result<GroupChatConfig> {
        let raw: Option<String> = self
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT config FROM group_chat_configs WHERE bot_id=?1 AND session_key=?2",
                params![bot, session],
                |r| r.get(0),
            )
            .optional()?;
        let config = raw
            .map(|s| serde_json::from_str::<GroupChatConfig>(&s))
            .transpose()?
            .unwrap_or_default();
        config.validate()?;
        Ok(config)
    }

    pub fn save_group_chat_config(
        &self,
        bot: &str,
        session: &str,
        config: &GroupChatConfig,
    ) -> Result<()> {
        config.validate()?;
        anyhow::ensure!(
            session.starts_with("group:") && !bot.trim().is_empty(),
            "仅支持群会话"
        );
        self.conn.lock().unwrap().execute("INSERT INTO group_chat_configs VALUES(?1,?2,?3) ON CONFLICT(bot_id,session_key) DO UPDATE SET config=excluded.config",
            params![bot,session,serde_json::to_string(config)?])?;
        Ok(())
    }

    pub fn group_budget_available(
        &self,
        bot: &str,
        session: &str,
        c: &GroupChatConfig,
        now: i64,
    ) -> Result<bool> {
        let (count,last):(i64,Option<i64>)=self.conn.lock().unwrap().query_row(
            "SELECT COUNT(*),MAX(created_at) FROM group_reply_budget WHERE bot_id=?1 AND session_key=?2 AND created_at>?3",
            params![bot,session,now.saturating_sub(3_600_000)], |r| Ok((r.get(0)?,r.get(1)?)))?;
        Ok(count < c.hourly_limit.min(60) as i64
            && last.is_none_or(|t| now.saturating_sub(t) >= c.cooldown_sec as i64 * 1000))
    }

    /// Atomic durable reservation prevents concurrent batches / restarts bypassing the quota.
    pub fn reserve_group_reply(
        &self,
        bot: &str,
        session: &str,
        c: &GroupChatConfig,
        now: i64,
    ) -> Result<Option<i64>> {
        c.validate()?;
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM group_reply_budget WHERE created_at<=?1",
            [now.saturating_sub(3_600_000)],
        )?;
        let n=tx.execute("INSERT INTO group_reply_budget(bot_id,session_key,created_at) SELECT ?1,?2,?3 WHERE
            (SELECT COUNT(*) FROM group_reply_budget WHERE bot_id=?1 AND session_key=?2) < ?4 AND
            NOT EXISTS(SELECT 1 FROM group_reply_budget WHERE bot_id=?1 AND session_key=?2 AND created_at>?5)",
            params![bot,session,now,c.hourly_limit as i64,now.saturating_sub(c.cooldown_sec as i64*1000)])?;
        let id = (n == 1).then(|| tx.last_insert_rowid());
        tx.commit()?;
        Ok(id)
    }

    pub fn finish_group_reply(&self, reservation: i64, sent: bool, now: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        if sent {
            conn.execute(
                "UPDATE group_reply_budget SET created_at=?2 WHERE id=?1",
                params![reservation, now],
            )?;
        } else {
            conn.execute("DELETE FROM group_reply_budget WHERE id=?1", [reservation])?;
        }
        Ok(())
    }

    /// History may be inserted after live messages, so group context uses source time, not row ID.
    pub fn group_context(
        &self,
        bot: &str,
        primary: bool,
        session: &str,
        limit: usize,
    ) -> Vec<Message> {
        let conn = self.conn.lock().unwrap();
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages WHERE session_key=?1 AND (bot_id=?2 OR (?3 AND bot_id='')) ORDER BY created_at DESC,id DESC LIMIT ?4"
        );
        let Ok(mut stmt) = conn.prepare(&sql) else {
            return vec![];
        };
        let mut rows: Vec<Message> = stmt
            .query_map(
                params![session, bot, primary, limit.clamp(1, 20) as i64],
                map_message,
            )
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default();
        rows.reverse();
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn durable_budget_is_atomic_isolated_and_rolling() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let c = GroupChatConfig {
            hourly_limit: 2,
            ..Default::default()
        };
        let first = store
            .reserve_group_reply("b", "group:g", &c, 1_000_000)
            .unwrap()
            .unwrap();
        assert!(
            store
                .reserve_group_reply("b", "group:g", &c, 1_001_000)
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .reserve_group_reply("other", "group:g", &c, 1_001_000)
                .unwrap()
                .is_some()
        );
        store.finish_group_reply(first, false, 1_001_000).unwrap();
        assert!(
            store
                .reserve_group_reply("b", "group:g", &c, 1_002_000)
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .reserve_group_reply("b", "group:g", &c, 1_062_000)
                .unwrap()
                .is_some()
        );
        assert!(
            !store
                .group_budget_available("b", "group:g", &c, 1_200_000)
                .unwrap()
        );
        assert!(
            store
                .group_budget_available("b", "group:g", &c, 4_700_000)
                .unwrap()
        );
        let zero = GroupChatConfig {
            hourly_limit: 0,
            ..c
        };
        assert!(
            store
                .reserve_group_reply("b", "group:z", &zero, 1_000_000)
                .unwrap()
                .is_none()
        );
    }
}
#[test]
fn history_is_idempotent_and_context_is_chronological_and_bounded() {
    let store = Store::open(Path::new(":memory:")).unwrap();
    store
        .ensure_session("group:g", ChatType::Group, "g", "群", TrustTier::External)
        .unwrap();
    for n in (0..30).rev() {
        let add = || {
            store.insert_message_full(
                &format!("kook:{n}"),
                "kook",
                "b",
                ChatType::Group,
                "g",
                "group:g",
                "u",
                "成员",
                "in",
                &format!("m{n}:{}", "中".repeat(600)),
                false,
                "text",
                None,
                Some(n * 1000),
            )
        };
        assert!(add().is_some());
        assert!(add().is_none());
    }
    let rows = store.group_context("b", false, "group:g", 20);
    assert_eq!(rows.len(), 20);
    assert_eq!(rows[0].created_at, 10_000);
    assert_eq!(rows[19].created_at, 29_000);
    let text = crate::group_chat::bounded_group_context(&rows, 20, 4000);
    assert!(text.chars().count() <= 4000);
    assert!(text.contains("m29:"));
    assert!(!text.contains("m10:"));
    assert!(
        store
            .group_context("other", false, "group:g", 20)
            .is_empty()
    );
    let cfg = GroupChatConfig {
        role: "研发群".into(),
        ..Default::default()
    };
    store.save_group_chat_config("b", "group:g", &cfg).unwrap();
    assert_eq!(store.group_chat_config("b", "group:g").unwrap(), cfg);
    assert_eq!(
        store.group_chat_config("other", "group:g").unwrap(),
        GroupChatConfig::default()
    );
}
