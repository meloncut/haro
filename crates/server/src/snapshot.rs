//! Read models for the state endpoint.
use axum::extract::{State};
use axum::{Json};
use serde_json::{json, Value};
use std::collections::{HashMap};
use haro_core::{approval_action_zh, clean_task_display_title, local_date_from_ms, local_tz_offset_minutes, resolve_session_display_name, resolve_source_display_name, resolve_user_display_name, task_status_zh, AppSettings, Contact, Message, Session, Task, TrustTier};
use super::{AppState, ok, err};
use super::bots::{masked_settings};
pub(super) fn enrich_session_json(
    s: &Session,
    contact: Option<&Contact>,
    settings: &AppSettings,
) -> Value {
    let mut v = serde_json::to_value(s).unwrap_or_default();
    let resolved = resolve_session_display_name(s, contact, settings);
    v["resolved_display_name"] = Value::String(resolved);
    v["trust_tier_label"] = Value::String(s.trust_tier.zh_label().into());
    v["reply_mode_label"] = Value::String(s.reply_mode.zh_label().into());
    v["chat_type_label"] = Value::String(s.chat_type.zh_label().into());
    v["contact_source"] = Value::String(contact.map(|c| c.source.clone()).unwrap_or_default());
    v["contact_real_name"] = Value::String(contact.map(|c| c.real_name.clone()).unwrap_or_default());
    v["contact_note"] = Value::String(contact.map(|c| c.note.clone()).unwrap_or_default());
    v
}

pub(super) fn enrich_message_json(
    m: &Message,
    sessions_map: &HashMap<String, Session>,
    contacts_map: &HashMap<String, Contact>,
    settings: &AppSettings,
) -> Value {
    enrich_message_json_with_tz(m, sessions_map, contacts_map, settings, local_tz_offset_minutes())
}

pub(super) fn enrich_message_json_with_tz(
    m: &Message,
    sessions_map: &HashMap<String, Session>,
    contacts_map: &HashMap<String, Contact>,
    settings: &AppSettings,
    tz_offset_minutes: i32,
) -> Value {
    let mut v = serde_json::to_value(m).unwrap_or_default();
    let sender_contact = contacts_map.get(&m.sender_id);
    let session_contact = contacts_map.get(&m.chat_id);
    let bot_display = settings.bot_display_name(&m.bot_id);
    let sender_display = if m.direction == "out" {
        bot_display.clone()
    } else {
        resolve_user_display_name(
            &m.sender_id,
            Some(&m.sender_name),
            sender_contact,
            sessions_map.get(&m.session_key),
            settings,
        )
    };
    let session_display = resolve_source_display_name(
        &m.session_key,
        sessions_map,
        contacts_map,
        settings,
    );
    v["bot_display_name"] = Value::String(bot_display);
    if let Some(day) = local_date_from_ms(m.created_at, tz_offset_minutes) {
        v["local_date"] = Value::String(day);
    }
    v["sender_display_name"] = Value::String(sender_display);
    v["session_display_name"] = Value::String(session_display);
    v["sender_contact_id"] = Value::String(m.sender_id.clone());
    v["session_contact_id"] = Value::String(m.chat_id.clone());
    v["sender_contact_source"] = Value::String(sender_contact.map(|c| c.source.clone()).unwrap_or_default());
    v["sender_contact_note"] = Value::String(sender_contact.map(|c| c.note.clone()).unwrap_or_default());
    v["session_contact_source"] = Value::String(session_contact.map(|c| c.source.clone()).unwrap_or_default());
    v["session_contact_note"] = Value::String(session_contact.map(|c| c.note.clone()).unwrap_or_default());
    v
}

pub(super) async fn get_state(State(st): State<AppState>) -> Json<Value> {
    let harnesses = st.registry.cached_probes().await;
    let store = st.store.clone();
    let memory = st.memory.clone();

    let blocking_res = tokio::task::spawn_blocking(move || {
        let settings = store.load_settings();
        let memory_content = memory.read_raw();
        let memory_warnings = memory.unrecognized_headings(&memory_content);

        let (contacts, contacts_total, contacts_has_more) = store.list_contacts_page(100, 0, None);
        let contacts_map = store.contacts_map();
        let (sessions, sessions_total, sessions_has_more) = store.list_sessions_page(50, 0, None);
        let tasks = store.list_tasks_for_board(TrustTier::Owner, 150);
        let tasks_map: HashMap<String, Task> = tasks
            .iter()
            .map(|t| (t.task_id.clone(), t.clone()))
            .collect();
        let board_ids: Vec<String> = tasks.iter().map(|t| t.task_id.clone()).collect();
        let enrichment_map = store
            .tasks_board_enrichment_batch(&board_ids)
            .unwrap_or_default();

        let bulletins = store.list_bulletins(TrustTier::Owner, 30);
        let approvals = store.list_approvals(None);
        let skill_candidates = store.list_skill_candidates();
        let (recent_messages, messages_has_more, messages_next_before_id, messages_total) =
            store.recent_messages_page(None, None, None, 60);

        let mut needed_session_keys: Vec<&str> = Vec::new();
        for t in &tasks {
            needed_session_keys.push(t.created_by_session.as_str());
        }
        for b in &bulletins {
            needed_session_keys.push(b.source_session.as_str());
        }
        for a in &approvals {
            needed_session_keys.push(a.session_key.as_str());
        }
        for m in &recent_messages {
            needed_session_keys.push(m.session_key.as_str());
        }
        let mut sessions_map = store.sessions_map_by_keys(&needed_session_keys);
        for s in &sessions {
            sessions_map
                .entry(s.session_key.clone())
                .or_insert_with(|| s.clone());
        }

        let mut missing_task_ids: Vec<String> = approvals
            .iter()
            .map(|a| a.task_id.as_str())
            .chain(
                skill_candidates
                    .iter()
                    .filter_map(|c| c.source_task_id.as_deref()),
            )
            .filter(|tid| !tid.is_empty() && !tasks_map.contains_key(*tid))
            .map(str::to_string)
            .collect();
        missing_task_ids.sort();
        missing_task_ids.dedup();
        let extra_tasks = store.get_tasks_map_by_ids(&missing_task_ids);
        let lookup_task = |tid: &str| tasks_map.get(tid).or_else(|| extra_tasks.get(tid));

        let sessions_json: Vec<Value> = sessions
            .iter()
            .map(|s| enrich_session_json(s, contacts_map.get(&s.chat_id), &settings))
            .collect();

        let tasks_json: Vec<Value> = tasks
            .iter()
            .map(|t| {
                let mut v = serde_json::to_value(t).unwrap_or_default();
                if let Some((epic_id, theme_id, archive_sync)) = enrichment_map.get(&t.task_id) {
                    v["epic_id"] = epic_id.clone();
                    v["theme_id"] = theme_id.clone();
                    v["archive_sync"] = archive_sync.clone();
                } else {
                    v["epic_id"] = Value::Null;
                    v["theme_id"] = Value::Null;
                    v["archive_sync"] = json!({ "sessions": [] });
                }
                v["short_ref"] = Value::String(t.short_ref());
                v["title_display"] = Value::String(clean_task_display_title(&t.title));
                v["status_label"] = Value::String(task_status_zh(&t.status).into());
                v["created_by_display_name"] = Value::String(resolve_source_display_name(
                    &t.created_by_session,
                    &sessions_map,
                    &contacts_map,
                    &settings,
                ));
                v
            })
            .collect();

        let bulletins_json: Vec<Value> = bulletins
            .into_iter()
            .map(|b| {
                let mut v = serde_json::to_value(&b).unwrap_or_default();
                v["source_display_name"] = Value::String(resolve_source_display_name(
                    &b.source_session,
                    &sessions_map,
                    &contacts_map,
                    &settings,
                ));
                v
            })
            .collect();

        let approvals_json: Vec<Value> = approvals
            .into_iter()
            .map(|a| {
                let mut v = serde_json::to_value(&a).unwrap_or_default();
                let linked = lookup_task(&a.task_id);
                v["action_label"] = Value::String(approval_action_zh(&a.action_type));
                v["session_display_name"] = Value::String(resolve_source_display_name(
                    &a.session_key,
                    &sessions_map,
                    &contacts_map,
                    &settings,
                ));
                v["task_short_ref"] = Value::String(
                    linked.map(|t| t.short_ref()).unwrap_or_default(),
                );
                v["task_title"] = Value::String(
                    linked
                        .map(|t| clean_task_display_title(&t.title))
                        .unwrap_or_default(),
                );
                v
            })
            .collect();

        let skill_candidates_json: Vec<Value> = skill_candidates
            .into_iter()
            .map(|c| {
                let mut v = serde_json::to_value(&c).unwrap_or_default();
                let linked = c.source_task_id.as_deref().and_then(lookup_task);
                v["source_task_short_ref"] = Value::String(
                    linked.map(|t| t.short_ref()).unwrap_or_default(),
                );
                v["source_task_title"] = Value::String(
                    linked
                        .map(|t| clean_task_display_title(&t.title))
                        .unwrap_or_default(),
                );
                v
            })
            .collect();

        let messages_json: Vec<Value> = recent_messages
            .iter()
            .map(|m| enrich_message_json(m, &sessions_map, &contacts_map, &settings))
            .collect();

        let kill_switch = store.is_kill_switch_enabled();

        (
            settings,
            contacts,
            contacts_total,
            contacts_has_more,
            sessions_json,
            sessions_total,
            sessions_has_more,
            tasks_json,
            bulletins_json,
            approvals_json,
            skill_candidates_json,
            messages_json,
            messages_total,
            messages_has_more,
            messages_next_before_id,
            memory_content,
            memory_warnings,
            kill_switch,
        )
    })
    .await;

    let (
        settings,
        contacts,
        contacts_total,
        contacts_has_more,
        sessions_json,
        sessions_total,
        sessions_has_more,
        tasks_json,
        bulletins_json,
        approvals_json,
        skill_candidates_json,
        messages_json,
        messages_total,
        messages_has_more,
        messages_next_before_id,
        memory_content,
        memory_warnings,
        kill_switch,
    ) = match blocking_res {
        Ok(v) => v,
        Err(e) => return err(500, format!("加载系统状态失败: {e}")),
    };

    let channels = st.channels.list_status(&settings);
    let bot_online_flags = st.channels.bot_online_map(&settings);
    let channel_online_flags = st.channels.channel_online_map(&settings);
    let channel_runtime_status = st.channels.channel_runtime_map(&settings);

    ok(json!({
        "settings": masked_settings(settings),
        "channels": channels,
        "bot_online_flags": bot_online_flags,
        "channel_online_flags": channel_online_flags,
        "channel_runtime_status": channel_runtime_status,
        "harnesses": harnesses,
        "kill_switch": kill_switch,
        "active_task_ids": st.workers.active_task_ids(),
        "contacts": contacts,
        "contacts_total": contacts_total,
        "contacts_has_more": contacts_has_more,
        "sessions": sessions_json,
        "sessions_total": sessions_total,
        "sessions_has_more": sessions_has_more,
        "tasks": tasks_json,
        "bulletins": bulletins_json,
        "approvals": approvals_json,
        "skill_candidates": skill_candidates_json,
        "recent_messages": messages_json,
        "messages_total": messages_total,
        "messages_has_more": messages_has_more,
        "messages_next_before_id": messages_next_before_id,
        "memory_content": memory_content,
        "memory_warnings": memory_warnings,
    }))
}
