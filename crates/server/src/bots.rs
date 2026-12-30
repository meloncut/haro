//! Bots HTTP handlers. API paths are registered in the composition root.
use axum::extract::{Query, State};
use axum::{Json};
use serde::{Deserialize};
use serde_json::{json, Value};
use uuid::{Uuid};
use haro_core::{resolve_session_display_name, resolve_user_display_name, AppSettings, BotProfile, ChatType, ReplyMode, TrustTier};
use super::{AppState, ok, err};

pub(super) fn masked_settings(mut settings: AppSettings) -> Value {
    settings.normalize_bots_preserving_empty();
    let primary_bot = settings.primary_bot_profile();
    let effective_workspace_root = settings.effective_workspace_root(Some(&primary_bot));
    let default_workspace_root = settings.default_workspace_root();
    let effective_orchestrator_workspace =
        settings.effective_orchestrator_workspace(Some(&primary_bot));
    let effective_tasks_workspace_root =
        settings.effective_tasks_workspace_root(Some(&primary_bot));
    let effective_repositories_root = settings
        .effective_repositories_root(Some(&primary_bot))
        .unwrap_or_default();
    let default_repositories_root = settings
        .default_repositories_root()
        .unwrap_or_default();
    let dev_skills_repositories_root = AppSettings::default_dev_skills_config_path()
        .as_deref()
        .and_then(AppSettings::read_dev_skills_repositories_root)
        .unwrap_or_default();
    let effective_personas_dir = settings.effective_personas_dir(Some(&primary_bot));
    let effective_skills_root = settings.effective_skills_install_root();
    let runtime_paths = haro_core::resolve_runtime_paths();
    let runtime_vault = runtime_paths.vault().cloned();
    let ws_vault = haro_core::VaultPaths::from_root(&effective_workspace_root);
    let home_dir = haro_core::host_home_dir_string();
    let wecom_has_secret = !settings.channels.wecom.secret.is_empty();
    let wecom_has_corp_secret = !settings.channels.wecom.corp_secret.is_empty();
    let telegram_has_secret = !settings.channels.telegram.bot_token.is_empty();
    let kook_has_secret = !settings.channels.kook.bot_token.is_empty();
    let feishu_has_secret = !settings.channels.feishu.app_secret.is_empty();
    let dingtalk_has_secret = !settings.channels.dingtalk.client_secret.is_empty();
    settings.channels.wecom.secret.clear();
    settings.channels.wecom.corp_secret.clear();
    settings.channels.telegram.bot_token.clear();
    settings.channels.telegram.proxy_url =
        haro_core::redact_proxy_credentials(&settings.channels.telegram.proxy_url);
    settings.channels.kook.bot_token.clear();
    settings.channels.feishu.app_secret.clear();
    settings.channels.dingtalk.client_secret.clear();

    let bot_secret_flags: serde_json::Map<String, Value> = settings
        .bots
        .iter()
        .map(|b| (b.id.clone(), Value::Bool(!b.secret.is_empty())))
        .collect();
    let mut channel_secret_flags = serde_json::Map::new();
    let mut channel_secret_masks = serde_json::Map::new();
    for bot in &mut settings.bots {
        bot.secret.clear();
        if bot.channel.descriptor().app_id_is_secret { bot.app_id.clear(); }
        for ch in &mut bot.channels {
            let key = haro_channels::channel_runtime_key(&bot.id, &ch.id);
            let has_secret = !ch.secret.is_empty();
            channel_secret_flags.insert(key.clone(), Value::Bool(has_secret));
            if has_secret {
                channel_secret_masks.insert(
                    key,
                    Value::String(haro_core::mask_secret_token(&ch.secret)),
                );
            }
            ch.secret.clear();
            if ch.channel.descriptor().app_id_is_secret { ch.app_id.clear(); }
            ch.proxy_url = haro_core::redact_proxy_credentials(&ch.proxy_url);
        }
    }

    let mut val = serde_json::to_value(settings).unwrap_or_default();
    val["secret_flags"] = json!({
        "wecom": wecom_has_secret,
        "wecom_corp": wecom_has_corp_secret,
        "telegram": telegram_has_secret,
        "kook": kook_has_secret,
        "feishu": feishu_has_secret,
        "dingtalk": dingtalk_has_secret,
    });
    val["bot_secret_flags"] = Value::Object(bot_secret_flags);
    val["channel_secret_flags"] = Value::Object(channel_secret_flags);
    val["channel_secret_masks"] = Value::Object(channel_secret_masks);
    val["effective_workspace_root"] = json!(effective_workspace_root);
    val["default_workspace_root"] = json!(default_workspace_root);
    val["effective_orchestrator_workspace"] = json!(effective_orchestrator_workspace);
    val["effective_tasks_workspace_root"] = json!(effective_tasks_workspace_root);
    val["effective_repositories_root"] = json!(effective_repositories_root);
    val["default_repositories_root"] = json!(default_repositories_root);
    val["dev_skills_repositories_root"] = json!(dev_skills_repositories_root);
    val["effective_personas_dir"] = json!(effective_personas_dir);
    val["effective_skills_root"] = json!(effective_skills_root);
    val["vault_active"] = json!(runtime_vault.is_some());
    val["vault_root"] = json!(
        runtime_vault
            .as_ref()
            .map(|v| v.root().to_string_lossy().to_string())
            .unwrap_or_default()
    );
    val["effective_data_dir"] = json!(runtime_paths.data_dir().to_string_lossy());
    val["effective_cache_dir"] = json!(runtime_paths.cache_dir().to_string_lossy());
    val["effective_ssh_dir"] = json!(
        runtime_vault
            .as_ref()
            .map(|v| v.ssh_dir().to_string_lossy().to_string())
            .unwrap_or_else(|| ws_vault.ssh_dir().to_string_lossy().to_string())
    );
    val["home_dir"] = json!(home_dir);
    val
}

pub(super) async fn save_bot(State(st): State<AppState>, Json(mut bot): Json<BotProfile>) -> Json<Value> {
    if let Err(e) = bot.sanitize_models_and_efforts() {
        return err(400, e.to_string());
    }
    let mut settings = st.store.load_settings();
    settings.normalize_bots_preserving_empty();

    if bot.id.trim().is_empty() {
        bot.id = if settings.bots.is_empty() { "bot-haro-main".into() } else { format!("bot-{}", &Uuid::new_v4().simple().to_string()[..8]) };
    }
    if bot.name.trim().is_empty() {
        bot.name = "未命名机器人".into();
    }
    bot.owner_user_ids = haro_core::normalize_owner_user_ids(&bot.owner_user_ids);

    // 保留已有渠道未重新填写的密钥（兼容旧顶层 secret 与新版 channels[*].secret；显式零渠道纯本地机器人绝不回填旧密钥）
    if let Some(existing) = settings.bots.iter().find(|b| b.id == bot.id) {
        let legacy_single_channel_payload =
            bot.channels.is_empty() && !bot.channels_initialized && !bot.app_id.trim().is_empty();
        if legacy_single_channel_payload && bot.secret.trim().is_empty() {
            bot.secret = existing.secret.clone();
        }
        for ch in &mut bot.channels {
            let old_ch = existing.channels.iter().find(|c| c.id == ch.id && c.channel == ch.channel);
            if ch.channel == haro_core::ChannelKind::Slack && ch.app_id.trim().is_empty() {
                if let Some(prev) = old_ch.filter(|c|c.channel == ch.channel) {ch.app_id=prev.app_id.clone();}
            }
            let token_unchanged = ch.secret.trim().is_empty();
            if token_unchanged {
                if let Some(prev_ch) = old_ch {
                    ch.secret = prev_ch.secret.clone();
                } else if ch.id == haro_core::PRIMARY_CHANNEL_ID && existing.channel == ch.channel {
                    ch.secret = existing.secret.clone();
                }
            }
            if ch.bot_username.trim().is_empty()
                && token_unchanged
                && let Some(prev_ch) = old_ch
            {
                ch.bot_username = prev_ch.bot_username.clone();
            }
            if let Some(prev_ch) = old_ch
                && !prev_ch.proxy_url.is_empty()
                && ch.proxy_url.trim() == haro_core::redact_proxy_credentials(&prev_ch.proxy_url)
            {
                ch.proxy_url = prev_ch.proxy_url.clone();
            }
        }
    }

    if let Err(e) = bot.validate_and_normalize_channels_and_permissions() {
        return err(400, e.to_string());
    }

    let mut creds_changed = true;
    let mut removed_channel_ids: Vec<String> = Vec::new();
    if let Some(existing) = settings.bots.iter_mut().find(|b| b.id == bot.id) {
        let new_ids: std::collections::HashSet<&str> =
            bot.channels.iter().map(|c| c.id.as_str()).collect();
        removed_channel_ids = existing
            .channels
            .iter()
            .filter(|c| !new_ids.contains(c.id.as_str()))
            .map(|c| c.id.clone())
            .collect();
        let old_conn_sig: Vec<(String, haro_core::ChannelKind, bool, String, String, String)> =
            existing
                .channels
                .iter()
                .map(|c| {
                    (
                        c.id.clone(),
                        c.channel,
                        c.enabled,
                        c.app_id.clone(),
                        c.secret.clone(),
                        c.proxy_url.clone(),
                    )
                })
                .collect();
        let new_conn_sig: Vec<(String, haro_core::ChannelKind, bool, String, String, String)> =
            bot.channels
                .iter()
                .map(|c| {
                    (
                        c.id.clone(),
                        c.channel,
                        c.enabled,
                        c.app_id.clone(),
                        c.secret.clone(),
                        c.proxy_url.clone(),
                    )
                })
                .collect();
        creds_changed = old_conn_sig != new_conn_sig;
        *existing = bot.clone();
    } else {
        settings.bots.push(bot.clone());
    }

    settings.sync_runtime_from_primary_bot();
    if let Err(e) = st.store.save_settings(&settings) {
        return err(500, format!("保存机器人配置失败: {e}"));
    }
    let _ = settings.sync_vault_config_snapshot(&st.data_dir);
    let _ = st.store.refresh_owner_names(&settings);

    // 将本机器人全部真实聊天窗口（含显式配置与走渠道默认组的存量会话）的权限级别与回复方式同步回 chat_sessions
    let mut synced_keys: std::collections::HashSet<String> = std::collections::HashSet::new();
    for ch in &bot.channels {
        for wc in &ch.window_configs {
            if !synced_keys.insert(wc.session_key.clone()) {
                continue;
            }
            if let Some(existing_sess) = st.store.get_session(&wc.session_key) {
                let eff = bot.resolve_effective_permission(
                    Some(&ch.id),
                    &existing_sess.session_key,
                    existing_sess.chat_type,
                    if existing_sess.chat_type == ChatType::Dm {
                        Some(existing_sess.chat_id.as_str())
                    } else {
                        None
                    },
                    existing_sess.trust_tier,
                );
                let target_reply = wc.reply_mode.unwrap_or(match existing_sess.chat_type {
                    ChatType::Group => ReplyMode::MentionOnly,
                    ChatType::Dm => ReplyMode::Auto,
                });
                let tier_changed = existing_sess.trust_tier != eff.trust_tier;
                let reply_changed = existing_sess.reply_mode != target_reply;
                if (tier_changed || reply_changed)
                    && let Some(updated_sess) = st.store.update_session(
                        &existing_sess.session_key,
                        tier_changed.then_some(eff.trust_tier),
                        reply_changed.then_some(target_reply),
                        None,
                    )
                {
                    st.bus.publish("session_updated", &updated_sess);
                }
            }
        }
    }
    let is_primary = settings.primary_bot_id() == bot.id;
    for ch in &bot.channels {
        let real_sessions = st
            .store
            .list_real_sessions_for_bot(&bot.id, is_primary, ch.channel.as_str());
        for existing_sess in real_sessions {
            if !synced_keys.insert(existing_sess.session_key.clone()) {
                continue;
            }
            let eff = bot.resolve_effective_permission(
                Some(&ch.id),
                &existing_sess.session_key,
                existing_sess.chat_type,
                if existing_sess.chat_type == ChatType::Dm {
                    Some(existing_sess.chat_id.as_str())
                } else {
                    None
                },
                existing_sess.trust_tier,
            );
            if existing_sess.trust_tier != eff.trust_tier
                && let Some(updated_sess) = st.store.update_session(
                    &existing_sess.session_key,
                    Some(eff.trust_tier),
                    None,
                    None,
                )
            {
                st.bus.publish("session_updated", &updated_sess);
            }
        }
    }

    if !removed_channel_ids.is_empty() {
        st.orchestrator
            .prune_removed_channel_routes(&removed_channel_ids);
    }
    if creds_changed {
        st.channels.reload_bot(&bot, st.inbound_callback()).await;
    }

    st.bus.publish("settings_updated", &json!({ "bot_id": bot.id }));
    ok(json!({
        "bot_id": bot.id,
        "settings": masked_settings(settings.clone()),
        "channels": st.channels.list_status(&settings),
        "bot_online_flags": st.channels.bot_online_map(&settings),
        "channel_online_flags": st.channels.channel_online_map(&settings),
        "channel_runtime_status": st.channels.channel_runtime_map(&settings),
    }))
}

#[derive(Deserialize)]
pub(super) struct TelegramVerifyReq {
    #[serde(default)]
    bot_id: Option<String>,
    #[serde(default)]
    channel_id: Option<String>,
    #[serde(default)]
    bot_token: Option<String>,
    #[serde(default)]
    proxy_url: Option<String>,
}

pub(super) async fn verify_telegram_channel(
    State(st): State<AppState>,
    Json(req): Json<TelegramVerifyReq>,
) -> Json<Value> {
    let mut settings = st.store.load_settings();
    settings.normalize_bots_preserving_empty();

    let saved_ch = req.bot_id.as_deref().and_then(|bid| {
        let clean_bid = bid.trim();
        let clean_cid = req.channel_id.as_deref().map(str::trim).unwrap_or("");
        settings.bots.iter().find(|b| b.id == clean_bid).and_then(|b| {
            b.channels
                .iter()
                .find(|c| !clean_cid.is_empty() && c.id == clean_cid)
        })
    });

    let token = req
        .bot_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| saved_ch.map(|c| c.secret.trim().to_string()).filter(|s| !s.is_empty()))
        .unwrap_or_default();

    if token.is_empty() {
        return err(400, "请先填写 Telegram Bot Token");
    }

    let raw_proxy = match req.proxy_url.as_deref() {
        Some(p) => {
            if let Some(prev_ch) = saved_ch
                && !prev_ch.proxy_url.is_empty()
                && p.trim() == haro_core::redact_proxy_credentials(&prev_ch.proxy_url)
            {
                prev_ch.proxy_url.clone()
            } else {
                p.to_string()
            }
        }
        None => saved_ch.map(|c| c.proxy_url.clone()).unwrap_or_default(),
    };
    let clean_proxy = match haro_core::validate_proxy_url_format(&raw_proxy) {
        Ok(p) => p,
        Err(e) => return err(400, e.to_string()),
    };

    let identity = match haro_channels::registry::verify(haro_core::ChannelKind::Telegram, &token, "", &clean_proxy).await {
        Ok(id) => id,
        Err(e) => return err(400, e.to_string()),
    };

    // 仅当校验对象使用已保存 Token（未输入未保存的新 Token）时，才回填并持久化 bot_username，避免只读测试产生脏写副作用
    let req_tok_clean = req.bot_token.as_deref().map(str::trim).unwrap_or("");
    if let (Some(bid), Some(cid), Some(uname)) = (
        req.bot_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        req.channel_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        identity.username.as_deref(),
    ) && let Some(bot_mut) = settings.bots.iter_mut().find(|b| b.id == bid)
        && let Some(ch_mut) = bot_mut.channels.iter_mut().find(|c| c.id == cid)
        && ch_mut.channel == haro_core::ChannelKind::Telegram
        && (req_tok_clean.is_empty() || req_tok_clean == ch_mut.secret.trim())
        && ch_mut.bot_username != uname
    {
        ch_mut.bot_username = uname.to_string();
        let _ = st.store.save_settings(&settings);
        let _ = settings.sync_vault_config_snapshot(&st.data_dir);
    }

    ok(identity.payload)
}

#[derive(Deserialize)]
pub(super) struct KookVerifyReq {
    #[serde(default)]
    bot_id: Option<String>,
    #[serde(default)]
    channel_id: Option<String>,
    #[serde(default)]
    bot_token: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct SocketVerifyReq {
    #[serde(default)] bot_id: String,
    #[serde(default)] channel_id: String,
    #[serde(default)] bot_token: String,
    #[serde(default)] app_token: String,
    #[serde(default)] proxy_url: String,
}
pub(super) async fn verify_socket_channel(State(st): State<AppState>, axum::extract::Path(kind): axum::extract::Path<String>, Json(req): Json<SocketVerifyReq>) -> Json<Value> {
    let expected = match kind.as_str() {"discord"=>haro_core::ChannelKind::Discord,"slack"=>haro_core::ChannelKind::Slack,_=>return err(400,"不支持该渠道 / Unsupported channel")};
    let settings=st.store.load_settings();
    let saved=settings.bots.iter().find(|b|b.id==req.bot_id).and_then(|b|b.channels.iter().find(|c|c.id==req.channel_id&&c.channel==expected));
    let token=if req.bot_token.trim().is_empty(){saved.map(|c|c.secret.as_str()).unwrap_or("")}else{req.bot_token.trim()};
    let app=if req.app_token.trim().is_empty(){saved.map(|c|c.app_id.as_str()).unwrap_or("")}else{req.app_token.trim()};
    let proxy=if let Some(c)=saved.filter(|c|req.proxy_url==haro_core::redact_proxy_credentials(&c.proxy_url)){c.proxy_url.as_str()}else{req.proxy_url.as_str()};
    if token.is_empty(){return err(400,"请先填写 Bot Token / Bot Token is required");}
    let result=haro_channels::registry::verify(expected,token,app,proxy).await;
    match result {Ok(identity)=>ok(identity.payload),Err(e)=>err(400,e.to_string())}
}

pub(super) async fn verify_kook_channel(
    State(st): State<AppState>,
    Json(req): Json<KookVerifyReq>,
) -> Json<Value> {
    let mut settings = st.store.load_settings();
    settings.normalize_bots_preserving_empty();

    let saved_ch = req.bot_id.as_deref().and_then(|bid| {
        let clean_bid = bid.trim();
        let clean_cid = req.channel_id.as_deref().map(str::trim).unwrap_or("");
        settings.bots.iter().find(|b| b.id == clean_bid).and_then(|b| {
            b.channels
                .iter()
                .find(|c| !clean_cid.is_empty() && c.id == clean_cid)
        })
    });

    let token = req
        .bot_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| saved_ch.map(|c| c.secret.trim().to_string()).filter(|s| !s.is_empty()))
        .unwrap_or_default();

    if token.is_empty() {
        return err(400, "请先填写 KOOK Bot Token");
    }

    let identity = match haro_channels::registry::verify(haro_core::ChannelKind::Kook, &token, "", "").await {
        Ok(id) => id,
        Err(e) => return err(400, e.to_string()),
    };

    let display_tag = identity.username.clone().unwrap_or_default();
    let req_tok_clean = req.bot_token.as_deref().map(str::trim).unwrap_or("");
    if let (Some(bid), Some(cid)) = (
        req.bot_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        req.channel_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) && let Some(bot_mut) = settings.bots.iter_mut().find(|b| b.id == bid)
        && let Some(ch_mut) = bot_mut.channels.iter_mut().find(|c| c.id == cid)
        && ch_mut.channel == haro_core::ChannelKind::Kook
        && (req_tok_clean.is_empty() || req_tok_clean == ch_mut.secret.trim())
        && ch_mut.bot_username != display_tag
    {
        ch_mut.bot_username = display_tag.clone();
        let _ = st.store.save_settings(&settings);
        let _ = settings.sync_vault_config_snapshot(&st.data_dir);
    }

    ok(identity.payload)
}

#[derive(Deserialize)]
pub(super) struct BotChannelWindowsQuery {
    bot_id: String,
    #[serde(default)]
    channel_id: Option<String>,
}

pub(super) async fn get_bot_channel_windows(
    State(st): State<AppState>,
    Query(q): Query<BotChannelWindowsQuery>,
) -> Json<Value> {
    let settings = st.store.load_settings();
    let Some(bot) = settings.bots.iter().find(|b| b.id == q.bot_id.trim()) else {
        return err(404, "未找到目标机器人配置");
    };
    let Some(ch) = bot.find_channel(q.channel_id.as_deref()) else {
        return ok(json!({
            "bot_id": bot.id,
            "channel_id": Value::Null,
            "channel_kind": Value::Null,
            "bot_username": Value::Null,
            "runtime_status": Value::Null,
            "default_permission_group_id": Value::Null,
            "windows": [],
        }));
    };
    let is_primary_bot = settings.is_primary_bot_id(&bot.id);
    let real_sessions =
        st.store
            .list_real_sessions_for_bot(&bot.id, is_primary_bot, ch.channel.as_str());
    let contacts = st.store.contacts_map();

    let mut seen = std::collections::HashSet::new();
    let mut rows: Vec<Value> = Vec::new();
    for s in real_sessions {
        seen.insert(s.session_key.clone());
        let wc = ch.window_configs.iter().find(|w| w.session_key == s.session_key);
        let eff = bot.resolve_effective_permission(
            Some(&ch.id),
            &s.session_key,
            s.chat_type,
            if s.chat_type == ChatType::Dm {
                Some(s.chat_id.as_str())
            } else {
                None
            },
            s.trust_tier,
        );
        let display_name = resolve_session_display_name(&s, contacts.get(&s.chat_id), &settings);
        let explicit_gid = wc.and_then(|w| w.permission_group_id.clone());
        let reply_mode = wc.and_then(|w| w.reply_mode).unwrap_or(s.reply_mode);
        rows.push(json!({
            "session_key": s.session_key,
            "chat_type": s.chat_type.as_str(),
            "chat_id": s.chat_id,
            "display_name": display_name,
            "updated_at": s.updated_at,
            "has_history": true,
            "reply_mode": reply_mode.as_str(),
            "explicit_reply_mode": wc.and_then(|w| w.reply_mode).map(|r| r.as_str()),
            "permission_group_id": explicit_gid,
            "effective_permission_group_id": eff.group_id,
            "effective_permission_group_name": eff.group_name,
            "is_default_group": explicit_gid.is_none(),
            "is_super_admin": eff.is_super_admin,
        }));
    }

    // 合并仅在渠道 window_configs 中预配置但尚未发过消息的账号/群窗口
    for wc in &ch.window_configs {
        if seen.contains(&wc.session_key) {
            continue;
        }
        let (chat_type, chat_id) = if let Some(uid) = wc.session_key.strip_prefix("dm:") {
            (ChatType::Dm, uid.trim().to_string())
        } else if let Some(gid) = wc.session_key.strip_prefix("group:") {
            (ChatType::Group, gid.trim().to_string())
        } else {
            continue;
        };
        if chat_id.is_empty() || chat_id.starts_with("sim_") {
            continue;
        }
        let eff = bot.resolve_effective_permission(
            Some(&ch.id),
            &wc.session_key,
            chat_type,
            (chat_type == ChatType::Dm).then_some(chat_id.as_str()),
            TrustTier::External,
        );
        let display_name = if chat_type == ChatType::Dm {
            resolve_user_display_name(&chat_id, None, contacts.get(&chat_id), None, &settings)
        } else if let Some(c) = contacts.get(&chat_id)
            && !c.display_name.trim().is_empty()
        {
            c.display_name.trim().to_string()
        } else {
            haro_core::friendly_masked_group_label(&chat_id, eff.trust_tier)
        };
        let default_reply = match chat_type {
            ChatType::Group => ReplyMode::MentionOnly,
            ChatType::Dm => ReplyMode::Auto,
        };
        let reply_mode = wc.reply_mode.unwrap_or(default_reply);
        rows.push(json!({
            "session_key": wc.session_key,
            "chat_type": chat_type.as_str(),
            "chat_id": chat_id,
            "display_name": display_name,
            "updated_at": 0,
            "has_history": false,
            "reply_mode": reply_mode.as_str(),
            "explicit_reply_mode": wc.reply_mode.map(|r| r.as_str()),
            "permission_group_id": wc.permission_group_id,
            "effective_permission_group_id": eff.group_id,
            "effective_permission_group_name": eff.group_name,
            "is_default_group": wc.permission_group_id.is_none(),
            "is_super_admin": eff.is_super_admin,
        }));
    }

    let runtime_status = st
        .channels
        .channel_runtime_map(&settings)
        .remove(&haro_channels::channel_runtime_key(&bot.id, &ch.id))
        .unwrap_or_default();
    ok(json!({
        "bot_id": bot.id,
        "channel_id": ch.id,
        "channel_kind": ch.channel.as_str(),
        "bot_username": runtime_status.bot_username.clone().or_else(|| (!ch.bot_username.is_empty()).then(|| ch.bot_username.clone())),
        "runtime_status": runtime_status,
        "default_permission_group_id": ch.default_permission_group_id,
        "windows": rows,
    }))
}

#[derive(Deserialize)]
pub(super) struct BotDeleteReq {
    id: String,
}

pub(super) async fn delete_bot(State(st): State<AppState>, Json(req): Json<BotDeleteReq>) -> Json<Value> {
    let mut settings = st.store.load_settings();
    settings.normalize_bots_preserving_empty();
    if settings.bots.len() <= 1 {
        return err(400, "至少需要保留一个机器人配置");
    }
    let before = settings.bots.len();
    settings.bots.retain(|b| b.id != req.id);
    if settings.bots.len() == before {
        return err(404, "未找到该机器人配置");
    }
    settings.sync_runtime_from_primary_bot();
    if let Err(e) = st.store.save_settings(&settings) {
        return err(500, format!("删除机器人配置失败: {e}"));
    }
    let _ = settings.sync_vault_config_snapshot(&st.data_dir);
    let _ = st.store.refresh_owner_names(&settings);
    st.channels.stop_bot(&req.id).await;
    st.bus.publish("settings_updated", &json!({ "deleted_bot": req.id }));
    ok(json!({
        "deleted": true,
        "settings": masked_settings(settings.clone()),
        "channels": st.channels.list_status(&settings),
        "bot_online_flags": st.channels.bot_online_map(&settings),
        "channel_online_flags": st.channels.channel_online_map(&settings),
        "channel_runtime_status": st.channels.channel_runtime_map(&settings),
    }))
}
