use super::*;
use axum::{body::Body, http::Request};
use tower::ServiceExt;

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
