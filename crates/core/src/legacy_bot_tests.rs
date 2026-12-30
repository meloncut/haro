//! Regression for pre-profile databases without an app_settings row.
use crate::{AppSettings, Store};

#[test]
fn legacy_message_backfill_and_recovered_bot_keep_the_same_identity() {
    let dir = std::env::temp_dir().join(format!("haro-legacy-bot-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("state.db");
    drop(Store::open(&path).unwrap());
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute("DELETE FROM settings WHERE key IN ('app_settings', 'messages_schema_version')", []).unwrap();
        conn.execute("INSERT INTO messages (msg_uid, channel, chat_type, chat_id, session_key, sender_id, sender_name, direction, content, is_mentioned, created_at, bot_id) VALUES ('legacy', 'wecom', 'dm', 'owner', 'dm:owner', 'owner', 'owner', 'in', 'history', 0, 1700000000000, '')", []).unwrap();
    }
    {
        let store = Store::open(&path).unwrap();
        let bot = store.load_settings().primary_bot_profile();
        let message = store.get_message_by_uid("legacy").unwrap();
        assert_eq!(bot.id, "bot-wecom-main");
        assert_eq!(message.bot_id, bot.id);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn new_default_and_explicit_old_profiles_are_distinct() {
    let mut fresh = AppSettings::default();
    fresh.ensure_bots();
    assert_eq!(fresh.bots[0].id, "bot-haro-main");
    fresh.bots[0].id = "bot-wecom-main".into();
    fresh.normalize_bots_preserving_empty();
    let reloaded: AppSettings = serde_json::from_str(&serde_json::to_string(&fresh).unwrap()).unwrap();
    assert_eq!(reloaded.primary_bot_id(), "bot-wecom-main");
}
