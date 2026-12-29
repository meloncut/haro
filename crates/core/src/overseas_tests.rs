//! Channel configuration round trips and explicit DM permission boundaries.
use crate::*;
use serde_json::json;

fn configured(kind: ChannelKind) -> AppSettings {
    let mut s = AppSettings::default();
    s.ensure_bots();
    s.bots[0].channels=vec![serde_json::from_value(json!({"id":"overseas","name":"Overseas","channel":kind,"enabled":true,"app_id":if kind==ChannelKind::Slack{"xapp-test-secret"}else{""},"secret":"bot-test-secret"})).unwrap()];
    s.bots[0].channels_initialized = true;
    s.bots[0]
        .validate_and_normalize_channels_and_permissions()
        .unwrap();
    s.sync_runtime_from_primary_bot();
    s
}
#[test]
fn deleting_each_overseas_channel_removes_legacy_credentials_and_never_revives() {
    for kind in [
        ChannelKind::Discord,
        ChannelKind::Slack,
        ChannelKind::Telegram,
    ] {
        let mut s = configured(kind);
        s.bots[0].channels.clear();
        s.bots[0]
            .validate_and_normalize_channels_and_permissions()
            .unwrap();
        s.sync_runtime_from_primary_bot();
        let mut reload: AppSettings =
            serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        reload.normalize_bots_preserving_empty();
        assert!(reload.bots[0].channels.is_empty());
        assert!(reload.bots[0].app_id.is_empty());
        assert!(reload.bots[0].secret.is_empty());
        assert!(!reload.channels.telegram.enabled);
        assert!(reload.channels.telegram.bot_token.is_empty());
    }
}
#[test]
fn slack_snapshot_never_exports_either_token_or_proxy_credentials() {
    let mut s = configured(ChannelKind::Slack);
    s.bots[0].channels[0].proxy_url = "http://user:password@127.0.0.1:7890".into();
    let vault = VaultPaths::from_root(std::env::temp_dir().to_string_lossy().as_ref());
    let snapshot = s.redacted_snapshot_for_vault(&vault).to_string();
    for secret in ["xapp-test-secret", "bot-test-secret", "user:password"] {
        assert!(!snapshot.contains(secret), "snapshot leaked {secret}");
    }
}
#[test]
fn explicit_socket_dm_permissions_work_without_granting_groups_or_other_platforms() {
    for (kind, dm, user) in [
        (ChannelKind::Discord, "discord_123", "discord_456"),
        (ChannelKind::Slack, "slack_D123", "slack_U456"),
    ] {
        let mut s = configured(kind);
        let bot = &mut s.bots[0];
        bot.channels[0].window_configs.push(ChannelWindowConfig {
            session_key: format!("dm:{dm}"),
            permission_group_id: Some(SUPER_ADMIN_GROUP_ID.into()),
            reply_mode: None,
        });
        assert!(
            bot.resolve_effective_permission(
                Some("overseas"),
                &format!("dm:{dm}"),
                ChatType::Dm,
                Some(user),
                TrustTier::External
            )
            .is_super_admin
        );
        assert!(
            !bot.resolve_effective_permission(
                Some("overseas"),
                &format!("dm:{dm}"),
                ChatType::Dm,
                Some("tg_456"),
                TrustTier::External
            )
            .is_super_admin
        );
        assert!(
            !bot.resolve_effective_permission(
                Some("overseas"),
                &format!("group:{dm}"),
                ChatType::Group,
                Some(user),
                TrustTier::Owner
            )
            .is_super_admin
        );
        bot.channels[0].window_configs.clear();
        assert!(
            !bot.resolve_effective_permission(
                Some("overseas"),
                &format!("dm:{dm}"),
                ChatType::Dm,
                Some(user),
                TrustTier::Owner
            )
            .is_super_admin
        );
    }
}
