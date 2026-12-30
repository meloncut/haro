//! Messages HTTP handlers. API paths are registered in the composition root.
use axum::extract::{Query, State};
use axum::{Json};
use serde::{Deserialize};
use serde_json::{json, Value};
use std::collections::{HashMap};
use haro_core::{local_tz_offset_minutes, resolve_user_display_name, AppSettings, ChatType, Contact, Message, ReplyMode, TrustTier};
use super::{AppState, ok, err};
use super::snapshot::{enrich_session_json, enrich_message_json, enrich_message_json_with_tz};

#[derive(Deserialize)]
pub(super) struct PageQuery {
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    contact_id: Option<String>,
    #[serde(default)]
    bot_id: Option<String>,
    #[serde(default)]
    exclude_simulator: Option<bool>,
    #[serde(default)]
    include_virtual_owner: Option<bool>,
}

pub(super) fn summarize_message_preview(m: &Message) -> String {
    if m.msg_type == "image" {
        let caption = m.content.trim();
        if caption.is_empty() {
            return "[图片]".to_string();
        }
        let cleaned = caption.replace('\n', " ");
        let short: String = cleaned.chars().take(60).collect();
        return format!("[图片] {short}");
    }
    let trimmed = m.content.trim();
    let display_text = if (trimmed.starts_with('[') || trimmed.starts_with('{'))
        && trimmed.contains("\"type\"")
        && trimmed.contains("\"card\"")
        && trimmed.contains("\"modules\"")
    {
        let (card_text, card_imgs) = haro_channels::parse_kook_card_message(trimmed, "", false);
        if card_text == "【图片】" && !card_imgs.is_empty() {
            "[图片]".to_string()
        } else if !card_imgs.is_empty() {
            format!("[图文] {card_text}")
        } else {
            card_text
        }
    } else {
        m.content.clone()
    };
    let single_line = display_text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = single_line.chars();
    let short: String = chars.by_ref().take(72).collect();
    if chars.next().is_some() {
        format!("{short}…")
    } else {
        short
    }
}

pub(super) fn collect_bot_owner_dm_candidates(bot: &haro_core::BotProfile, settings: &AppSettings) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let super_admin_ids: std::collections::HashSet<&str> = bot
        .permission_groups
        .iter()
        .filter(|g| g.is_super_admin)
        .map(|g| g.id.as_str())
        .collect();
    for ch in &bot.channels {
        for wc in &ch.window_configs {
            if let Some(uid) = wc.session_key.strip_prefix("dm:")
                && let Some(gid) = wc.permission_group_id.as_deref()
                && super_admin_ids.contains(gid)
            {
                let clean = uid.trim();
                if !clean.is_empty()
                    && !clean.starts_with("sim_")
                    && !ids.iter().any(|x| x == clean)
                {
                    ids.push(clean.to_string());
                }
            }
        }
    }
    for uid in &bot.owner_user_ids {
        let clean = uid.trim();
        if !clean.is_empty()
            && !clean.starts_with("sim_")
            && !ids.iter().any(|x| x == clean)
        {
            ids.push(clean.to_string());
        }
    }
    if ids.is_empty() && bot.has_external_channels() && settings.is_primary_bot_id(&bot.id) {
        for uid in &settings.owner_user_ids {
            let clean = uid.trim();
            if !clean.is_empty()
                && !clean.starts_with("sim_")
                && !ids.iter().any(|x| x == clean)
            {
                ids.push(clean.to_string());
            }
        }
    }
    ids
}

pub(super) async fn get_sessions_page(
    State(st): State<AppState>,
    Query(q): Query<PageQuery>,
) -> Json<Value> {
    let store = st.store.clone();
    let lim = q.limit.unwrap_or(50).clamp(1, 200);
    let offset = q.offset.unwrap_or(0);
    let search = q.q.clone();
    let raw_bot_id = q.bot_id.clone();
    let exclude_sim = q.exclude_simulator.unwrap_or(false);
    let include_virtual_owner = q.include_virtual_owner.unwrap_or(false);

    let res = tokio::task::spawn_blocking(move || {
        let settings = store.load_settings();
        let contacts_map = store.contacts_map();
        let use_chat_view = raw_bot_id.is_some() || exclude_sim || include_virtual_owner;
        if !use_chat_view {
            let (items, total, has_more) = store.list_sessions_page(lim, offset, search.as_deref());
            let json_items: Vec<Value> = items
                .iter()
                .map(|s| enrich_session_json(s, contacts_map.get(&s.chat_id), &settings))
                .collect();
            return (json_items, total, has_more);
        }

        let scoped_bot_id = raw_bot_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "all");
        let target_bot = scoped_bot_id
            .and_then(|bid| settings.bots.iter().find(|b| b.id == bid));
        let is_primary_bot = scoped_bot_id.is_some_and(|bid| settings.is_primary_bot_id(bid));

        let sessions = store.list_sessions_for_chat_view(scoped_bot_id, is_primary_bot, exclude_sim);
        let keys: Vec<&str> = sessions.iter().map(|s| s.session_key.as_str()).collect();
        let latest_map =
            store.latest_messages_by_sessions(&keys, scoped_bot_id, is_primary_bot, exclude_sim);
        let channel_map = store.session_channels_by_keys(&keys);

        let mut rows: Vec<(bool, i64, String, Value)> = Vec::new();
        let mut seen_keys: std::collections::HashSet<String> = std::collections::HashSet::new();

        for s in &sessions {
            seen_keys.insert(s.session_key.clone());
            let mut v = enrich_session_json(s, contacts_map.get(&s.chat_id), &settings);

            let (is_owner_dm, can_desktop_chat, eff_trust_tier, eff_group_name, eff_reply_mode, has_channel_reply_override) =
                if let Some(bot) = target_bot {
                    let eff = bot.resolve_effective_permission(
                        None,
                        &s.session_key,
                        s.chat_type,
                        (s.chat_type == ChatType::Dm).then_some(s.chat_id.as_str()),
                        s.trust_tier,
                    );
                    // 严格遵守 #92 不变量：绝不用可能陈旧的 chat_sessions.trust_tier 覆盖当前机器人有效权限判定，
                    // 且 can_desktop_chat 与后端 ingest_desktop_message 共用同一白名单函数，杜绝前后端权限漂移
                    let can_chat = s.chat_type == ChatType::Dm
                        && bot.is_allowed_desktop_chat_session(&settings, &s.session_key);
                    let owner_dm = s.chat_type == ChatType::Dm && (eff.is_super_admin || can_chat);
                    let super_group_name = bot
                        .permission_groups
                        .iter()
                        .find(|g| g.is_super_admin)
                        .map(|g| g.name.trim())
                        .filter(|n| !n.is_empty())
                        .unwrap_or("超级管理员")
                        .to_string();
                    let display_group_name = if owner_dm
                        && (!eff.is_super_admin || eff.group_name.trim().is_empty())
                    {
                        super_group_name
                    } else {
                        eff.group_name
                    };
                    (
                        owner_dm,
                        can_chat,
                        if owner_dm { TrustTier::Owner } else { eff.trust_tier },
                        display_group_name,
                        eff.reply_mode_override.unwrap_or(s.reply_mode),
                        eff.reply_mode_override.is_some(),
                    )
                } else {
                    let owner_dm = s.chat_type == ChatType::Dm
                        && (haro_core::is_desktop_dm_session_key(&s.session_key)
                            || settings.is_owner_any(&s.chat_id));
                    let eff_tier = if owner_dm {
                        TrustTier::Owner
                    } else if s.trust_tier == TrustTier::Owner {
                        TrustTier::External
                    } else {
                        s.trust_tier
                    };
                    let fallback_group = if owner_dm {
                        "超级管理员".to_string()
                    } else {
                        eff_tier.zh_label().to_string()
                    };
                    // 汇总视角未绑定具体机器人，不开放桌面直聊
                    (owner_dm, false, eff_tier, fallback_group, s.reply_mode, false)
                };

            let last_msg = latest_map.get(&s.session_key);
            let last_msg_preview = last_msg.map(summarize_message_preview).unwrap_or_default();
            let last_msg_at = last_msg.map(|m| m.created_at).unwrap_or(s.updated_at);
            let last_msg_sender = last_msg
                .map(|m| {
                    if m.direction == "out" {
                        settings.bot_display_name(&m.bot_id)
                    } else {
                        resolve_user_display_name(
                            &m.sender_id,
                            Some(&m.sender_name),
                            contacts_map.get(&m.sender_id),
                            Some(s),
                            &settings,
                        )
                    }
                })
                .unwrap_or_default();

            v["trust_tier"] = Value::String(eff_trust_tier.as_str().into());
            v["trust_tier_label"] = Value::String(eff_trust_tier.zh_label().into());
            v["reply_mode"] = Value::String(eff_reply_mode.as_str().into());
            v["reply_mode_label"] = Value::String(eff_reply_mode.zh_label().into());
            v["has_channel_reply_override"] = Value::Bool(has_channel_reply_override);
            v["is_owner_dm"] = Value::Bool(is_owner_dm);
            v["can_desktop_chat"] = Value::Bool(can_desktop_chat);
            v["effective_permission_group_name"] = Value::String(eff_group_name);
            v["last_message_preview"] = Value::String(last_msg_preview);
            v["last_message_at"] = Value::Number(last_msg_at.into());
            v["last_message_sender"] = Value::String(last_msg_sender);
            v["channel"] = Value::String(
                channel_map
                    .get(&s.session_key)
                    .cloned()
                    .unwrap_or_else(|| {
                        if haro_core::is_desktop_dm_session_key(&s.session_key) {
                            "desktop".to_string()
                        } else if let Some(inferred) =
                            haro_core::infer_channel_kind_from_session_key(&s.session_key)
                        {
                            inferred.as_str().to_string()
                        } else {
                            "wecom".to_string()
                        }
                    }),
            );
            v["is_virtual"] = Value::Bool(false);
            if let Some(bid) = scoped_bot_id {
                v["bot_id"] = Value::String(bid.into());
            } else if let Some(m) = last_msg {
                v["bot_id"] = Value::String(m.bot_id.clone());
            }

            let sort_ts = last_msg_at.max(s.updated_at);
            rows.push((is_owner_dm, sort_ts, s.session_key.clone(), v));
        }

        // 选中具体机器人且启用虚拟主人私聊兜底时：若已配置的主人私聊尚未出现在真实历史中，自动置顶补出
        if include_virtual_owner && let Some(bot) = target_bot {
            let has_owner_dm = rows.iter().any(|(is_owner, _, _, _)| *is_owner);
            if !has_owner_dm {
                for owner_uid in collect_bot_owner_dm_candidates(bot, &settings) {
                    let sk = format!("dm:{owner_uid}");
                    if seen_keys.contains(&sk) {
                        continue;
                    }
                    let eff = bot.resolve_effective_permission(
                        None,
                        &sk,
                        ChatType::Dm,
                        Some(&owner_uid),
                        TrustTier::External,
                    );
                    if !bot.is_allowed_desktop_chat_session(&settings, &sk) {
                        continue;
                    }
                    seen_keys.insert(sk.clone());
                    let display = resolve_user_display_name(
                        &owner_uid,
                        None,
                        contacts_map.get(&owner_uid),
                        None,
                        &settings,
                    );
                    let eff_reply = eff.reply_mode_override.unwrap_or(ReplyMode::Auto);
                    let super_group_name = bot
                        .permission_groups
                        .iter()
                        .find(|g| g.is_super_admin)
                        .map(|g| g.name.trim())
                        .filter(|n| !n.is_empty())
                        .unwrap_or("超级管理员")
                        .to_string();
                    let eff_group_name =
                        if !eff.is_super_admin || eff.group_name.trim().is_empty() {
                            super_group_name
                        } else {
                            eff.group_name
                        };
                    let v = json!({
                        "session_key": sk,
                        "chat_type": "dm",
                        "chat_id": owner_uid,
                        "display_name": display,
                        "resolved_display_name": display,
                        "trust_tier": "owner",
                        "trust_tier_label": TrustTier::Owner.zh_label(),
                        "reply_mode": eff_reply.as_str(),
                        "reply_mode_label": eff_reply.zh_label(),
                        "chat_type_label": ChatType::Dm.zh_label(),
                        "contact_source": contacts_map.get(&owner_uid).map(|c| c.source.as_str()).unwrap_or(""),
                        "contact_real_name": contacts_map.get(&owner_uid).map(|c| c.real_name.as_str()).unwrap_or(""),
                        "contact_note": contacts_map.get(&owner_uid).map(|c| c.note.as_str()).unwrap_or(""),
                        "updated_at": 0,
                        "is_owner_dm": true,
                        "can_desktop_chat": true,
                        "effective_permission_group_name": eff_group_name,
                        "last_message_preview": "暂未有历史对话",
                        "last_message_at": 0,
                        "last_message_sender": "",
                        "channel": haro_core::infer_channel_kind_from_session_key(&sk)
                            .map(|k| k.as_str())
                            .unwrap_or("wecom"),
                        "is_virtual": true,
                        "bot_id": bot.id,
                    });
                    rows.push((true, i64::MAX / 2, sk, v));
                    break;
                }
            }
            // 纯本地无渠道机器人或尚未配置外部主人时，自动置顶专属本地直聊会话（desktop_dm:<bot_id>），新建即可开聊
            let has_owner_dm_after = rows.iter().any(|(is_owner, _, _, _)| *is_owner);
            if !has_owner_dm_after {
                let sk = haro_core::desktop_dm_session_key(&bot.id);
                if !seen_keys.contains(&sk) {
                    seen_keys.insert(sk.clone());
                    let chat_id = haro_core::desktop_dm_chat_id(&bot.id);
                    let display = resolve_user_display_name(
                        &chat_id,
                        None,
                        contacts_map.get(&chat_id),
                        None,
                        &settings,
                    );
                    let eff = bot.resolve_effective_permission(
                        None,
                        &sk,
                        ChatType::Dm,
                        Some(&chat_id),
                        TrustTier::Owner,
                    );
                    let eff_group_name = if eff.group_name.trim().is_empty() {
                        "超级管理员".to_string()
                    } else {
                        eff.group_name
                    };
                    let v = json!({
                        "session_key": sk,
                        "chat_type": "dm",
                        "chat_id": chat_id,
                        "display_name": display,
                        "resolved_display_name": display,
                        "trust_tier": "owner",
                        "trust_tier_label": TrustTier::Owner.zh_label(),
                        "reply_mode": ReplyMode::Auto.as_str(),
                        "reply_mode_label": ReplyMode::Auto.zh_label(),
                        "chat_type_label": ChatType::Dm.zh_label(),
                        "contact_source": contacts_map.get(&chat_id).map(|c| c.source.as_str()).unwrap_or(""),
                        "contact_real_name": contacts_map.get(&chat_id).map(|c| c.real_name.as_str()).unwrap_or(""),
                        "contact_note": contacts_map.get(&chat_id).map(|c| c.note.as_str()).unwrap_or(""),
                        "updated_at": 0,
                        "is_owner_dm": true,
                        "can_desktop_chat": true,
                        "effective_permission_group_name": eff_group_name,
                        "last_message_preview": "应用内直聊就绪 · 发条消息开始对话",
                        "last_message_at": 0,
                        "last_message_sender": "",
                        "channel": "desktop",
                        "is_virtual": true,
                        "bot_id": bot.id,
                    });
                    rows.push((true, i64::MAX / 2, sk, v));
                }
            }
        }

        if let Some(q_raw) = search.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let needle = q_raw.to_lowercase();
            rows.retain(|(_, _, _, v)| {
                let fields = [
                    "resolved_display_name",
                    "display_name",
                    "chat_id",
                    "session_key",
                    "last_message_preview",
                    "contact_note",
                ];
                fields.iter().any(|k| {
                    v.get(*k)
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.to_lowercase().contains(&needle))
                })
            });
        }

        rows.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        let total = rows.len();
        let page_items: Vec<Value> = rows
            .into_iter()
            .skip(offset)
            .take(lim)
            .map(|(_, _, _, v)| v)
            .collect();
        let has_more = offset.saturating_add(page_items.len()) < total;
        (page_items, total, has_more)
    })
    .await;
    match res {
        Ok((items, total, has_more)) => ok(json!({
            "items": items,
            "total": total,
            "has_more": has_more,
            "offset": offset,
            "limit": lim,
        })),
        Err(e) => err(500, format!("加载会话列表失败: {e}")),
    }
}

pub(super) async fn get_contacts_page(
    State(st): State<AppState>,
    Query(q): Query<PageQuery>,
) -> Json<Value> {
    let store = st.store.clone();
    let lim = q.limit.unwrap_or(100).clamp(1, 200);
    let offset = q.offset.unwrap_or(0);
    let search = q.q.clone();
    let exact_id = q.contact_id.clone();
    let res = tokio::task::spawn_blocking(move || {
        if let Some(cid) = exact_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let items: Vec<Contact> = store.get_contact(cid).into_iter().collect();
            let total = items.len();
            return (items, total, false);
        }
        store.list_contacts_page(lim, offset, search.as_deref())
    })
    .await;
    match res {
        Ok((items, total, has_more)) => ok(json!({
            "items": items,
            "total": total,
            "has_more": has_more,
            "offset": offset,
            "limit": lim,
        })),
        Err(e) => err(500, format!("加载联系人列表失败: {e}")),
    }
}

#[derive(Deserialize)]
pub(super) struct MessagesCalendarQuery {
    #[serde(default)]
    month: Option<String>,
    #[serde(default)]
    tz_offset_minutes: Option<i32>,
    #[serde(default)]
    session_key: Option<String>,
    #[serde(default)]
    bot_id: Option<String>,
    #[serde(default)]
    exclude_simulator: Option<bool>,
    #[serde(default)]
    q: Option<String>,
}

pub(super) async fn get_messages_calendar(
    State(st): State<AppState>,
    Query(q): Query<MessagesCalendarQuery>,
) -> Json<Value> {
    let store = st.store.clone();
    let res = tokio::task::spawn_blocking(move || {
        let tz_off = q.tz_offset_minutes.unwrap_or_else(local_tz_offset_minutes);
        let settings = store.load_settings();
        let include_unassigned = q
            .bot_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "all")
            .is_some_and(|bid| settings.is_primary_bot_id(bid));
        store.query_messages_calendar_scoped(
            q.month.as_deref(),
            tz_off,
            q.session_key.as_deref(),
            q.bot_id.as_deref(),
            include_unassigned,
            q.exclude_simulator.unwrap_or(false),
            q.q.as_deref(),
        )
    })
    .await;
    match res {
        Ok(Ok(cal)) => ok(serde_json::to_value(cal).unwrap_or_default()),
        Ok(Err(e)) => err(400, e.to_string()),
        Err(e) => err(500, format!("加载日历索引失败: {e}")),
    }
}

#[derive(Deserialize)]
pub(super) struct MessagesQuery {
    #[serde(default)]
    session_key: Option<String>,
    #[serde(default)]
    bot_id: Option<String>,
    #[serde(default)]
    exclude_simulator: Option<bool>,
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    around_id: Option<i64>,
    #[serde(default)]
    before_created_at: Option<i64>,
    #[serde(default)]
    before_id: Option<i64>,
    #[serde(default)]
    after_created_at: Option<i64>,
    #[serde(default)]
    after_id: Option<i64>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    tz_offset_minutes: Option<i32>,
    #[serde(default)]
    limit: Option<usize>,
}

pub(super) async fn get_messages(
    State(st): State<AppState>,
    Query(q): Query<MessagesQuery>,
) -> Json<Value> {
    let store = st.store.clone();
    let res = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let tz_off = q.tz_offset_minutes.unwrap_or_else(local_tz_offset_minutes);
        let has_q = q.q.as_deref().is_some_and(|s| !s.trim().is_empty());
        let lim = q.limit.unwrap_or(if has_q { 50 } else { 60 }).clamp(1, 200);
        let settings = store.load_settings();
        let include_unassigned = q
            .bot_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "all")
            .is_some_and(|bid| settings.is_primary_bot_id(bid));
        let window = store.query_messages_window_scoped(
            q.session_key.as_deref(),
            q.bot_id.as_deref(),
            include_unassigned,
            q.exclude_simulator.unwrap_or(false),
            q.date.as_deref(),
            q.around_id,
            q.before_created_at,
            q.before_id,
            q.after_created_at,
            q.after_id,
            q.q.as_deref(),
            tz_off,
            lim,
        )?;
        let contacts_map = store.contacts_map();
        let session_keys: Vec<&str> = window
            .items
            .iter()
            .map(|m| m.session_key.as_str())
            .collect();
        let sessions_map = store.sessions_map_by_keys(&session_keys);
        let items: Vec<Value> = window
            .items
            .iter()
            .map(|m| enrich_message_json_with_tz(m, &sessions_map, &contacts_map, &settings, tz_off))
            .collect();
        Ok(json!({
            "items": items,
            "has_more": window.has_more,
            "has_more_older": window.has_more_older,
            "has_more_newer": window.has_more_newer,
            "next_before_id": window.next_before_id,
            "next_before_created_at": window.next_before_created_at,
            "next_after_id": window.next_after_id,
            "next_after_created_at": window.next_after_created_at,
            "total": window.total,
            "date": window.date,
            "anchor_id": window.anchor_id,
            "tz_offset_minutes": tz_off,
        }))
    })
    .await;
    match res {
        Ok(Ok(data)) => ok(data),
        Ok(Err(e)) => err(400, e.to_string()),
        Err(e) => err(500, format!("加载消息流水失败: {e}")),
    }
}

#[derive(Deserialize)]
pub(super) struct SessionMsgQuery {
    #[serde(default)]
    session_key: String,
    #[serde(default)]
    before_id: Option<i64>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

pub(super) async fn get_session_messages(
    State(st): State<AppState>,
    Query(q): Query<SessionMsgQuery>,
) -> Json<Value> {
    let store = st.store.clone();
    let res = tokio::task::spawn_blocking(move || {
        let settings = store.load_settings();
        let contacts_map = store.contacts_map();
        let key_trim = q.session_key.trim();
        let filter_key = if key_trim.is_empty() || key_trim == "all" {
            None
        } else {
            Some(key_trim)
        };
        let lim = q.limit.unwrap_or(60).clamp(1, 200);
        let (msgs, has_more, next_before_id, total) = store.recent_messages_page(
            filter_key,
            q.before_id,
            q.q.as_deref(),
            lim,
        );
        let session_keys: Vec<&str> = msgs.iter().map(|m| m.session_key.as_str()).collect();
        let sessions_map = store.sessions_map_by_keys(&session_keys);
        let items: Vec<Value> = msgs
            .iter()
            .map(|m| enrich_message_json(m, &sessions_map, &contacts_map, &settings))
            .collect();
        (items, has_more, next_before_id, total)
    })
    .await;
    match res {
        Ok((items, has_more, next_before_id, total)) => ok(json!({
            "items": items,
            "has_more": has_more,
            "next_before_id": next_before_id,
            "total": total,
        })),
        Err(e) => err(500, format!("加载会话消息失败: {e}")),
    }
}

#[derive(Deserialize)]
pub(super) struct DesktopChatSendReq {
    bot_id: String,
    #[serde(default)]
    session_key: String,
    content: String,
    #[serde(default)]
    client_msg_uid: Option<String>,
}

pub(super) async fn send_desktop_chat(
    State(st): State<AppState>,
    Json(req): Json<DesktopChatSendReq>,
) -> (axum::http::StatusCode, Json<Value>) {
    let bid = req.bot_id.trim();
    if bid.is_empty() {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            err(400, "请先选择要对话的机器人"),
        );
    }
    match st
        .orchestrator
        .ingest_desktop_message(bid, &req.session_key, &req.content, req.client_msg_uid.as_deref())
        .await
    {
        Ok((status, bot, session, message)) => {
            let settings = st.store.load_settings();
            let contacts_map = st.store.contacts_map();
            let mut sessions_map = HashMap::new();
            sessions_map.insert(session.session_key.clone(), session.clone());
            let enriched_msg =
                enrich_message_json(&message, &sessions_map, &contacts_map, &settings);
            let mut enriched_sess =
                enrich_session_json(&session, contacts_map.get(&session.chat_id), &settings);
            enriched_sess["is_owner_dm"] = Value::Bool(true);
            enriched_sess["can_desktop_chat"] = Value::Bool(true);
            enriched_sess["bot_id"] = Value::String(bot.id.clone());
            (
                axum::http::StatusCode::OK,
                ok(json!({
                    "status": status,
                    "bot_id": bot.id,
                    "session_key": session.session_key,
                    "message": enriched_msg,
                    "session": enriched_sess,
                })),
            )
        }
        Err(e) => {
            let text = e.to_string();
            if let Some(msg) = text.strip_prefix("403:") {
                (axum::http::StatusCode::FORBIDDEN, err(403, msg))
            } else if let Some(msg) = text.strip_prefix("404:") {
                (axum::http::StatusCode::NOT_FOUND, err(404, msg))
            } else if let Some(msg) = text.strip_prefix("409:") {
                (axum::http::StatusCode::CONFLICT, err(409, msg))
            } else if let Some(msg) = text.strip_prefix("400:") {
                (axum::http::StatusCode::BAD_REQUEST, err(400, msg))
            } else {
                (axum::http::StatusCode::BAD_REQUEST, err(400, text))
            }
        }
    }
}

#[derive(Deserialize)]
pub(super) struct SessionUpdateReq {
    session_key: String,
    trust_tier: Option<TrustTier>,
    reply_mode: Option<ReplyMode>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    bot_id: Option<String>,
}

pub(super) async fn update_session(
    State(st): State<AppState>,
    Json(req): Json<SessionUpdateReq>,
) -> Json<Value> {
    let Some(existing) = st.store.get_session(&req.session_key) else {
        return err(404, "未找到该会话");
    };
    let mut settings = st.store.load_settings();
    if haro_core::is_desktop_dm_session_key(&existing.session_key)
        && req.reply_mode == Some(ReplyMode::Silent)
    {
        return err(400, "应用内本地直聊窗口固定为主人直通，不支持设为静默观察");
    }
    if req.trust_tier == Some(TrustTier::Owner)
        && (existing.chat_type != ChatType::Dm
            || (!haro_core::is_desktop_dm_session_key(&existing.session_key)
                && !settings.is_owner_any(&existing.chat_id)))
    {
        return err(400, "仅主人账号的私聊窗口可设置为 owner 最高权限");
    }
    let mut updated = st
        .store
        .update_session(&req.session_key, req.trust_tier, req.reply_mode, None)
        .unwrap();

    // 若携带 bot_id 且修改了 reply_mode，同步更新该机器人渠道窗口级 reply_mode 覆盖，避免刷新后被渠道覆盖回弹
    if let (Some(next_mode), Some(raw_bid)) = (req.reply_mode, req.bot_id.as_deref()) {
        let clean_bid = raw_bid.trim();
        if !clean_bid.is_empty() && clean_bid != "all" {
            let mut synced_channel_cfg = false;
            if let Some(bot) = settings.bots.iter_mut().find(|b| b.id == clean_bid) {
                for ch in &mut bot.channels {
                    for wc in &mut ch.window_configs {
                        if wc.session_key == req.session_key && wc.reply_mode.is_some() {
                            wc.reply_mode = Some(next_mode);
                            synced_channel_cfg = true;
                        }
                    }
                }
            }
            if synced_channel_cfg {
                if let Err(e) = st.store.save_settings(&settings) {
                    return err(500, format!("同步渠道窗口回复方式失败: {e}"));
                }
                let _ = settings.sync_vault_config_snapshot(&st.data_dir);
                st.bus.publish("settings_updated", &json!({ "bot_id": clean_bid }));
            }
        }
    }
    if let Some(ref name) = req.display_name {
        let trimmed = name.trim();
        if trimmed.chars().count() > 64 {
            return err(400, "备注名请控制在 64 字以内");
        }
        let kind = if existing.chat_type == ChatType::Group {
            "group"
        } else {
            "user"
        };
        if let Err(e) = st
            .store
            .upsert_contact_manual(&existing.chat_id, kind, trimmed, None)
        {
            return err(500, format!("保存备注失败: {e}"));
        }
        st.bus
            .publish("contacts_updated", &json!({ "contact_id": existing.chat_id }));
        if let Some(fresh) = st.store.get_session(&req.session_key) {
            updated = fresh;
        }
    }
    st.bus.publish("session_updated", &updated);
    ok(json!({ "session": updated }))
}
