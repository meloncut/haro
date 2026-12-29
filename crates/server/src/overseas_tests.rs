use super::*;
use axum::{body::Body, http::Request};
use tower::ServiceExt;

#[tokio::test]
async fn queued_inbound_is_discarded_after_platform_token_or_enabled_changes() {
    for change in ["platform", "token", "disabled"] {
        let (st, tmp) = crate::tests::test_app_state();
        st.store.set_kill_switch(true).unwrap();
        let mut settings = st.store.load_settings();
        settings.ensure_bots();
        let bot = &mut settings.bots[0];
        bot.channels[0].channel = haro_core::ChannelKind::Slack;
        bot.channels[0].enabled = true;
        bot.channels[0].secret = "xoxb-test-old".into();
        let bid = bot.id.clone();
        let cid = bot.channels[0].id.clone();
        st.store.save_settings(&settings).unwrap();
        let mut msg = haro_channels::slack::parse_event(&json!({"channel":"C1","user":"U1","ts":"10.001","text":"queued"}), "BOT", &cid, false).unwrap();
        msg.bot_id = Some(bid.clone());
        let key = (Some(bid), "group:slack_C1".to_string());
        let (gate, wait) = tokio::sync::oneshot::channel();
        st.inbound_order.lock().unwrap().insert(key.clone(), (Uuid::new_v4(), wait));
        st.inbound_callback()(msg.clone());
        match change {
            "platform" => settings.bots[0].channels[0].channel = haro_core::ChannelKind::Discord,
            "token" => settings.bots[0].channels[0].secret = "xoxb-test-new".into(),
            _ => settings.bots[0].channels[0].enabled = false,
        }
        st.store.save_settings(&settings).unwrap();
        gate.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while st.inbound_order.lock().unwrap().contains_key(&key) {
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        assert!(st.store.get_message_by_uid(&msg.msg_uid).is_none(), "stale message persisted after {change}");
        if change == "platform" {
            assert_eq!(st.orchestrator.ingest(msg, false).await["status"], "channel_disabled");
        }
        drop(st);
        let _ = std::fs::remove_dir_all(tmp);
    }
}

#[test]
fn desktop_settings_scrub_slack_app_and_bot_tokens() {
    let mut s = AppSettings::default();
    s.ensure_bots();
    let bot = &mut s.bots[0];
    bot.channels[0].channel = haro_core::ChannelKind::Slack;
    bot.channels[0].app_id = "xapp-local-test-secret".into();
    bot.channels[0].secret = "xoxb-local-test-secret".into();
    bot.validate_and_normalize_channels_and_permissions()
        .unwrap();
    let output = masked_settings(s).to_string();
    assert!(!output.contains("xapp-local-test-secret"));
    assert!(!output.contains("xoxb-local-test-secret"));
}
#[tokio::test]
async fn file_download_is_message_scoped_and_refuses_database_or_traversal() {
    let (st, tmp) = crate::tests::test_app_state();
    let dir = tmp.join("slack-files");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("note.txt");
    std::fs::write(&path, b"hello").unwrap();
    for (uid, p) in [("good", path), ("db", tmp.join("state.db"))] {
        st.store
            .insert_message_with_media_for_bot(
                uid,
                "slack",
                "bot",
                ChatType::Dm,
                "slack_D1",
                "dm:slack_D1",
                "slack_U1",
                "Ada",
                "in",
                "attachment",
                false,
                "mixed",
                Some(&json!({"files":[{"path":p,"name":"note.txt"}]})),
            )
            .unwrap();
    }
    let app = build_router(st.clone(), None);
    for path in [
        "/api/messages/attachment?msg_uid=good",
        "/api/channels/discord/verify",
        "/api/channels/slack/verify",
    ] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(if path.contains("/verify") {
                        "POST"
                    } else {
                        "GET"
                    })
                    .uri(path)
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), 401);
    }

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .header("x-haro-token", st.local_access_token.as_str())
                .uri("/api/messages/attachment?msg_uid=good&index=0")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "application/octet-stream");
    assert_eq!(res.headers()["content-disposition"], "attachment");
    assert_eq!(res.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        axum::body::to_bytes(res.into_body(), 1024).await.unwrap(),
        "hello"
    );
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .header("x-haro-token", st.local_access_token.as_str())
                .uri("/api/messages/attachment?msg_uid=db&index=0")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    let res = app
        .oneshot(
            Request::builder()
                .header("x-haro-token", st.local_access_token.as_str())
                .uri("/api/messages/attachment?msg_uid=good&index=99")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
    drop(st);
    let _ = std::fs::remove_dir_all(tmp);
}
