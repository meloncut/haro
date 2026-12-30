use super::*;
use haro_core::HarnessKind;
use haro_core::group_chat::GroupChatConfig;

static HISTORY_PERMIT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

#[derive(Deserialize)]
pub(super) struct GroupQuery {
    session_key: String,
    bot_id: Option<String>,
}

fn resolve(st: &AppState, q: &GroupQuery) -> anyhow::Result<(haro_core::BotProfile, Session)> {
    let session = st
        .store
        .get_session(&q.session_key)
        .ok_or_else(|| anyhow::anyhow!("群会话不存在"))?;
    anyhow::ensure!(session.chat_type == ChatType::Group, "仅支持群会话");
    let settings = st.store.load_settings();
    let bid = q
        .bot_id
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "all")
        .map(str::to_string)
        .or_else(|| st.store.latest_session_bot_id(&q.session_key))
        .ok_or_else(|| anyhow::anyhow!("请先选择群所属机器人"))?;
    let bot = settings
        .bots
        .iter()
        .find(|b| b.id == bid)
        .ok_or_else(|| anyhow::anyhow!("机器人不存在"))?
        .clone();
    let belongs = bot.channels.iter().any(|ch| {
        ch.window_configs
            .iter()
            .any(|w| w.session_key == q.session_key)
    }) || !st
        .store
        .group_context(&bid, settings.is_primary_bot_id(&bid), &q.session_key, 1)
        .is_empty();
    anyhow::ensure!(belongs, "该群不属于所选机器人");
    Ok((bot, session))
}

pub(super) async fn get_config(
    State(st): State<AppState>,
    Query(q): Query<GroupQuery>,
) -> Json<Value> {
    let (bot, _) = match resolve(&st, &q) {
        Ok(v) => v,
        Err(e) => return err(400, e.to_string()),
    };
    match st.store.group_chat_config(&bot.id, &q.session_key) {
        Ok(config) => {
            let engine = config.gatekeeper_engine.unwrap_or(bot.orchestrator_harness);
            ok(
                json!({"bot_id":bot.id,"config":config,"gatekeeper_engine":engine,
                "default_gatekeeper_model":haro_harness::gatekeeper::default_model(engine),
                "gatekeeper_note":match engine {
                    HarnessKind::Antigravity => "默认使用 Antigravity 原生无会话 RPC（flash_lite / gemini-3.5-flash-lite），失败或超时会安全跳过；@ 回复正常",
                    HarnessKind::Codex => "默认使用 Codex 无会话模式（gpt-6-luna low），失败或超时会安全跳过；@ 回复正常",
                    _ => "门卫失败或超时会安全跳过；需确认所选模型在本机可用",
                }}),
            )
        }
        Err(_) => err(500, "群配置读取失败"),
    }
}

#[derive(Deserialize)]
pub(super) struct SaveGroupConfig {
    #[serde(flatten)]
    query: GroupQuery,
    config: GroupChatConfig,
}

pub(super) async fn save_config(
    State(st): State<AppState>,
    Json(req): Json<SaveGroupConfig>,
) -> Json<Value> {
    let (bot, _) = match resolve(&st, &req.query) {
        Ok(v) => v,
        Err(e) => return err(400, e.to_string()),
    };
    if let Err(e) = req.config.validate() {
        return err(400, e.to_string());
    }
    match st
        .store
        .save_group_chat_config(&bot.id, &req.query.session_key, &req.config)
    {
        Ok(()) => {
            st.bus.publish(
                "group_config_updated",
                &json!({"bot_id":bot.id,"session_key":req.query.session_key}),
            );
            ok(json!({"config":req.config}))
        }
        Err(_) => err(500, "群配置保存失败"),
    }
}

#[derive(Deserialize)]
pub(super) struct PullHistory {
    #[serde(flatten)]
    query: GroupQuery,
    limit: usize,
    #[serde(default)]
    cursor: Option<String>,
}

pub(super) async fn pull_history(
    State(st): State<AppState>,
    Json(req): Json<PullHistory>,
) -> Json<Value> {
    if !(1..=500).contains(&req.limit) {
        return err(400, "条数须为 1～500");
    }
    let (bot, session) = match resolve(&st, &req.query) {
        Ok(v) => v,
        Err(e) => return err(400, e.to_string()),
    };
    let Some(kind) =
        haro_core::infer_channel_kind_from_session_key(&session.session_key).filter(|k| {
            matches!(
                k,
                haro_core::ChannelKind::Kook
                    | haro_core::ChannelKind::Discord
                    | haro_core::ChannelKind::Slack
            )
        })
    else {
        return err(
            400,
            "该渠道不支持历史补拉 / History is not available for this channel",
        );
    };
    let candidates = bot
        .channels
        .iter()
        .filter(|ch| ch.enabled && ch.channel == kind)
        .collect::<Vec<_>>();
    let explicit = candidates
        .iter()
        .filter(|ch| {
            ch.window_configs
                .iter()
                .any(|w| w.session_key == session.session_key)
        })
        .copied()
        .collect::<Vec<_>>();
    let ch = if explicit.len() == 1 {
        explicit[0]
    } else if candidates.len() == 1 {
        candidates[0]
    } else {
        return err(400, "无法唯一确定群所属渠道，请先配置渠道归属");
    };
    let Some(adapter) = st.channels.exact_adapter(&bot.id, &ch.id, kind) else {
        return err(409, "渠道未在线");
    };
    let Ok(_permit) = HISTORY_PERMIT.try_acquire() else {
        return err(409, "历史补拉正在进行，请稍后重试");
    };
    let rows = match tokio::time::timeout(
        std::time::Duration::from_secs(90),
        adapter.fetch_history_page(&session.chat_id, req.limit, req.cursor.as_deref()),
    )
    .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return err(502, e.to_string()),
        Err(_) => return err(504, "历史读取超时，未开始补档"),
    };
    let mut imported = 0;
    let mut duplicates = 0;
    let mut failed = 0;
    let mut warning = String::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(120);
    let still_enabled = || {
        st.store.load_settings().bots.iter().any(|b| {
            b.id == bot.id
                && b.channels
                    .iter()
                    .any(|c| c.id == ch.id && c.enabled && c.channel == kind)
        })
    };
    let next_cursor = rows.next_cursor;
    for row in rows.messages.into_iter().take(req.limit) {
        if tokio::time::Instant::now() >= deadline {
            warning = "部分附件补档耗时较长，本次已暂停；可再次补拉".into();
            break;
        }
        if !still_enabled() {
            warning = "渠道已停用，补档已暂停".into();
            break;
        }
        let mut m = row.message;
        if matches!(
            kind,
            haro_core::ChannelKind::Discord | haro_core::ChannelKind::Slack
        ) {
            m.msg_uid = format!("{}:{}", bot.id, m.msg_uid);
        }
        if st.store.get_message_by_uid(&m.msg_uid).is_some() {
            duplicates += 1;
            continue;
        }
        let media = if m.images.is_empty() && m.attachments.is_empty() && m.quote.is_none() {
            None
        } else {
            Some(
                haro_channels::incoming::receive_message(&m, Some(ch), Some(st.data_dir.clone()))
                    .await,
            )
        };
        if !still_enabled() {
            warning = "渠道已停用，补档已暂停".into();
            break;
        }
        let history_session_key = format!("{}:{}", m.chat_type.as_str(), m.chat_id);
        if history_session_key != session.session_key {
            let _ = st.store.ensure_session(
                &history_session_key,
                m.chat_type,
                &m.chat_id,
                &format!("{} · Thread", session.display_name),
                haro_core::TrustTier::External,
            );
        }
        let inserted = st.store.insert_message_full(
            &m.msg_uid,
            kind.as_str(),
            &bot.id,
            ChatType::Group,
            &m.chat_id,
            &format!("{}:{}", m.chat_type.as_str(), m.chat_id),
            &m.sender_id,
            &m.sender_name,
            if row.outgoing { "out" } else { "in" },
            &m.content,
            m.is_mentioned,
            if media.is_some() {
                if m.content == "【图片】" {
                    "image"
                } else {
                    "mixed"
                }
            } else {
                "text"
            },
            media.as_ref().map(|r| r.metadata()),
            Some(row.created_at),
        );
        if let Some(message) = inserted {
            if let Some(receipt) = media {
                receipt.keep();
            }
            imported += 1;
            st.bus.publish("message_created", &message);
        } else if st.store.get_message_by_uid(&m.msg_uid).is_some() {
            duplicates += 1;
        } else {
            failed += 1;
            warning = "部分消息写入失败，可再次补拉".into();
            break;
        }
    }
    // Deliberately never call orchestrator.ingest: history cannot schedule either L1 or L2.
    if let Some(s) = st.store.get_session(&session.session_key) {
        st.bus.publish("session_updated", &s);
    }
    ok(
        json!({"imported":imported,"duplicates":duplicates,"failed":failed,"next_cursor":if failed == 0 && warning.is_empty() {next_cursor} else {req.cursor},"warning":warning,"session_key":session.session_key,"tokens_used":0}),
    )
}

#[cfg(test)]
mod tests {
    use haro_core::{BotProfile, InboundMessage, TrustTier};
    use super::*;
    use async_trait::async_trait;
    use haro_channels::{ChannelAdapter, HistoryMessage, InboundCallback};
    use tower::ServiceExt;

    struct HistoryAdapter(haro_core::ChannelKind);
    #[async_trait]
    impl ChannelAdapter for HistoryAdapter {
        fn kind(&self) -> haro_core::ChannelKind {
            self.0
        }
        fn is_online(&self) -> bool {
            true
        }
        async fn start_bot(&self, _: BotProfile, _: InboundCallback) -> Result<()> {
            Ok(())
        }
        async fn stop(&self) {}
        async fn send_reply(&self, _: &str, _: ChatType, _: &str, _: &str) -> bool {
            panic!("history must not reply")
        }
        async fn fetch_history(&self, target: &str, limit: usize) -> Result<Vec<HistoryMessage>> {
            assert!(target.starts_with(match self.0 {
                haro_core::ChannelKind::Slack => "slack_",
                haro_core::ChannelKind::Discord => "discord_",
                _ => "kook_",
            }));
            assert_eq!(limit, 50);
            Ok(vec![HistoryMessage {
                created_at: 123_000,
                outgoing: false,
                message: InboundMessage {
                    images: vec![],
                    attachments: vec![],
                    quote: None,
                    direct_sent_ms: None,
                    msg_uid: format!("{}:old", self.0.as_str()),
                    channel: self.0.as_str().into(),
                    bot_id: None,
                    channel_id: None,
                    chat_type: ChatType::Group,
                    chat_id: target.into(),
                    sender_id: "kook_member".into(),
                    sender_name: "成员".into(),
                    content: "@机器人 旧问题，勿回应".into(),
                    is_mentioned: true,
                    explicit_trust_tier: None,
                    chat_display_name: None,
                },
            }])
        }
    }

    #[tokio::test]
    async fn authenticated_history_is_idempotent_zero_ai_and_config_isolated() {
        for (kind, chat_id) in [
            (haro_core::ChannelKind::Kook, "kook_123"),
            (haro_core::ChannelKind::Discord, "discord_123"),
            (haro_core::ChannelKind::Slack, "slack_C123~10.001"),
        ] {
            let session_key = format!("group:{chat_id}");
            let (st, _) = crate::tests::test_app_state();
            let mut settings = st.store.load_settings();
            settings.ensure_bots();
            let bot = &mut settings.bots[0];
            let bid = bot.id.clone();
            bot.channels[0].channel = kind;
            bot.channels[0].enabled = true;
            bot.channels[0]
                .window_configs
                .push(haro_core::ChannelWindowConfig {
                    session_key: session_key.clone(),
                    reply_mode: None,
                    permission_group_id: None,
                });
            let cid = bot.channels[0].id.clone();
            st.store.save_settings(&settings).unwrap();
            st.store
                .ensure_session(
                    &session_key,
                    ChatType::Group,
                    chat_id,
                    "测试群",
                    TrustTier::External,
                )
                .unwrap();
            st.channels.register_channel_adapter(
                &format!("{bid}:{cid}"),
                None,
                Arc::new(HistoryAdapter(kind)),
            );
            let app = build_router(st.clone(), None);
            let payload = json!({"session_key":&session_key,"bot_id":bid,"limit":50});
            let make_req = |token: Option<&str>| {
                let mut r = axum::http::Request::builder()
                    .method("POST")
                    .uri(if kind == haro_core::ChannelKind::Kook {
                        "/api/channels/kook/history"
                    } else {
                        "/api/channels/history"
                    })
                    .header("content-type", "application/json");
                if let Some(token) = token {
                    r = r.header("x-haro-token", token);
                }
                r.body(axum::body::Body::from(payload.to_string())).unwrap()
            };
            let denied = app.clone().oneshot(make_req(None)).await.unwrap();
            assert_eq!(denied.status(), 401);
            for expected in [1, 0] {
                let res = app
                    .clone()
                    .oneshot(make_req(Some(st.local_access_token.as_str())))
                    .await
                    .unwrap();
                assert_eq!(res.status(), 200);
                let data: Value = serde_json::from_slice(
                    &axum::body::to_bytes(res.into_body(), 65536).await.unwrap(),
                )
                .unwrap();
                assert_eq!(data["status_code"], 0);
                assert_eq!(data["data"]["imported"], expected);
                assert_eq!(data["data"]["tokens_used"], 0);
            }
            let rows = st.store.group_context(&bid, false, &session_key, 20);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].created_at, 123_000);
            assert!(
                st.store
                    .get_session(&session_key)
                    .unwrap()
                    .harness_session_id
                    .is_none()
            );
            let q = GroupQuery {
                session_key: session_key.clone(),
                bot_id: Some("nonexistent".into()),
            };
            assert!(resolve(&st, &q).is_err());
            let req = SaveGroupConfig {
                query: GroupQuery {
                    session_key: session_key.clone(),
                    bot_id: Some(bid.clone()),
                },
                config: GroupChatConfig {
                    role: "客服群".into(),
                    ..Default::default()
                },
            };
            assert_eq!(
                save_config(State(st.clone()), Json(req)).await.0["status_code"],
                0
            );
            assert_eq!(
                st.store.group_chat_config(&bid, &session_key).unwrap().role,
                "客服群"
            );
        }
    }
}
