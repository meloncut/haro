//! Settings HTTP handlers. API paths are registered in the composition root.
use axum::extract::{State};
use axum::{Json};
use serde::{Deserialize};
use serde_json::{json, Value};
use haro_core::{AppSettings};
use super::{AppState, ok, err};
use super::bots::{masked_settings};

pub(super) async fn get_harnesses(State(st): State<AppState>) -> Json<Value> {
    let harnesses = st.registry.probe_all().await;
    st.bus
        .publish("harnesses_updated", &json!({ "harnesses": &harnesses }));
    ok(json!({ "harnesses": harnesses }))
}

pub(super) fn sanitize_app_settings_models(settings: &mut AppSettings) -> anyhow::Result<()> {
    settings.orchestrator_model =
        haro_core::normalize_model_or_effort_opt(settings.orchestrator_model.as_deref())
            .map_err(|e| anyhow::anyhow!("总管模型 {e}"))?;
    settings.orchestrator_reasoning_effort = haro_core::normalize_model_or_effort_opt(
        settings.orchestrator_reasoning_effort.as_deref(),
    )
    .map_err(|e| anyhow::anyhow!("总管思考强度 {e}"))?;
    settings.default_worker_model =
        haro_core::normalize_model_or_effort_opt(settings.default_worker_model.as_deref())
            .map_err(|e| anyhow::anyhow!("默认执行模型 {e}"))?;
    settings.default_worker_reasoning_effort = haro_core::normalize_model_or_effort_opt(
        settings.default_worker_reasoning_effort.as_deref(),
    )
    .map_err(|e| anyhow::anyhow!("默认执行思考强度 {e}"))?;
    for rule in &mut settings.routing_rules {
        rule.target_model =
            haro_core::normalize_model_or_effort_opt(rule.target_model.as_deref())
                .map_err(|e| anyhow::anyhow!("路由规则「{}」模型 {e}", rule.name))?;
        rule.target_reasoning_effort =
            haro_core::normalize_model_or_effort_opt(rule.target_reasoning_effort.as_deref())
                .map_err(|e| anyhow::anyhow!("路由规则「{}」思考强度 {e}", rule.name))?;
    }
    for bot in &mut settings.bots {
        bot.sanitize_models_and_efforts()?;
    }
    Ok(())
}

pub(super) async fn save_settings(State(st): State<AppState>, Json(mut incoming): Json<AppSettings>) -> Json<Value> {
    if let Err(e) = sanitize_app_settings_models(&mut incoming) {
        return err(400, e.to_string());
    }
    let current = st.store.load_settings();
    // 若前端未重填密钥框，自动保留本地已保存的 Secret Key
    if incoming.channels.wecom.secret.trim().is_empty() {
        incoming.channels.wecom.secret = current.channels.wecom.secret.clone();
    }
    if incoming.channels.wecom.corp_secret.trim().is_empty() {
        incoming.channels.wecom.corp_secret = current.channels.wecom.corp_secret.clone();
    }
    if incoming.channels.telegram.bot_token.trim().is_empty() {
        incoming.channels.telegram.bot_token = current.channels.telegram.bot_token.clone();
    }
    if incoming.channels.kook.bot_token.trim().is_empty() {
        incoming.channels.kook.bot_token = current.channels.kook.bot_token.clone();
    }
    if !current.channels.telegram.proxy_url.is_empty()
        && incoming.channels.telegram.proxy_url.trim()
            == haro_core::redact_proxy_credentials(&current.channels.telegram.proxy_url)
    {
        incoming.channels.telegram.proxy_url = current.channels.telegram.proxy_url.clone();
    }
    match haro_core::validate_proxy_url_format(&incoming.channels.telegram.proxy_url) {
        Ok(p) => incoming.channels.telegram.proxy_url = p,
        Err(e) => return err(400, format!("Telegram 代理地址无效: {e}")),
    }
    if incoming.channels.feishu.app_secret.trim().is_empty() {
        incoming.channels.feishu.app_secret = current.channels.feishu.app_secret.clone();
    }
    if incoming.channels.dingtalk.client_secret.trim().is_empty() {
        incoming.channels.dingtalk.client_secret = current.channels.dingtalk.client_secret.clone();
    }
    incoming.owner_user_ids = haro_core::normalize_owner_user_ids(&incoming.owner_user_ids);
    if incoming.bots.is_empty() {
        incoming.bots = current.bots.clone();
        let primary_id = incoming.primary_bot_id();
        for bot in &mut incoming.bots {
            bot.owner_user_ids = haro_core::normalize_owner_user_ids(&bot.owner_user_ids);
            if bot.id == primary_id && !(bot.channels_initialized && bot.channels.is_empty()) {
                bot.owner_user_ids = incoming.owner_user_ids.clone();
            }
        }
    } else {
        for bot in &mut incoming.bots {
            bot.owner_user_ids = haro_core::normalize_owner_user_ids(&bot.owner_user_ids);
            let old_bot = current.bots.iter().find(|b| b.id == bot.id);
            let legacy_single_channel_payload = bot.channels.is_empty()
                && !bot.channels_initialized
                && !bot.app_id.trim().is_empty();
            if legacy_single_channel_payload
                && bot.secret.trim().is_empty()
                && let Some(prev) = old_bot
            {
                bot.secret = prev.secret.clone();
            }
            for ch in &mut bot.channels {
                ch.secret = ch.secret.trim().to_string();
                let prev_ch = old_bot.and_then(|prev| prev.channels.iter().find(|c| c.id == ch.id && c.channel == ch.channel));
                if ch.channel == haro_core::ChannelKind::Slack && ch.app_id.trim().is_empty() {
                    if let Some(prev) = prev_ch.filter(|c|c.channel == ch.channel) {ch.app_id=prev.app_id.clone();}
                }
                let token_unchanged = ch.secret.is_empty();
                if token_unchanged
                    && let Some(prev) = old_bot
                {
                    if let Some(p_ch) = prev_ch {
                        ch.secret = p_ch.secret.clone();
                    } else if ch.id == haro_core::PRIMARY_CHANNEL_ID && prev.channel == ch.channel && !prev.secret.is_empty() {
                        ch.secret = prev.secret.clone();
                    }
                }
                if ch.bot_username.trim().is_empty()
                    && token_unchanged
                    && let Some(p_ch) = prev_ch
                {
                    ch.bot_username = p_ch.bot_username.clone();
                }
                if let Some(p_ch) = prev_ch
                    && !p_ch.proxy_url.is_empty()
                    && ch.proxy_url.trim() == haro_core::redact_proxy_credentials(&p_ch.proxy_url)
                {
                    ch.proxy_url = p_ch.proxy_url.clone();
                }
            }
            if let Err(e) = bot.validate_and_normalize_channels_and_permissions() {
                return err(400, format!("机器人「{}」渠道或权限组校验失败: {e}", bot.name));
            }
        }
        incoming.sync_runtime_from_primary_bot();
    }
    if let Err(e) = st.store.save_settings(&incoming) {
        return err(500, format!("保存本地配置失败: {e}"));
    }
    let _ = incoming.sync_vault_config_snapshot(&st.data_dir);
    let _ = st.store.refresh_owner_names(&incoming);
    if incoming.channels.wecom.corp_id != current.channels.wecom.corp_id
        || incoming.channels.wecom.corp_secret != current.channels.wecom.corp_secret
    {
        st.orchestrator.invalidate_directory_cache().await;
    }
    st.channels
        .reload(&incoming, st.inbound_callback())
        .await;
    st.bus.publish("settings_updated", &json!({ "saved": true }));
    ok(json!({
        "settings": masked_settings(incoming.clone()),
        "channels": st.channels.list_status(&incoming),
        "bot_online_flags": st.channels.bot_online_map(&incoming),
        "channel_online_flags": st.channels.channel_online_map(&incoming),
        "channel_runtime_status": st.channels.channel_runtime_map(&incoming),
    }))
}

#[derive(Deserialize)]
pub(super) struct PreferencesReq {
    #[serde(default)]
    owner_display_name: Option<String>,
    #[serde(default)]
    wecom_corp_id: Option<String>,
    #[serde(default)]
    wecom_corp_secret: Option<String>,
    #[serde(default)]
    clear_wecom_corp_secret: bool,
    #[serde(default)]
    ui_theme: Option<String>,
    close_to_tray: Option<bool>,
}

pub(super) async fn save_preferences(
    State(st): State<AppState>,
    Json(req): Json<PreferencesReq>,
) -> Json<Value> {
    let mut settings = st.store.load_settings();
    if let Some(ref owner_name) = req.owner_display_name {
        let trimmed = owner_name.trim();
        if trimmed.chars().count() > 32 {
            return err(400, "主人称呼请控制在 32 字以内");
        }
        settings.owner_display_name = if trimmed.is_empty() {
            "主人".into()
        } else {
            trimmed.to_string()
        };
    }
    if let Some(ref theme) = req.ui_theme {
        let t = theme.trim().to_ascii_lowercase();
        if t != "light" && t != "dark" {
            return err(400, "界面主题仅支持 light 或 dark");
        }
        settings.ui_theme = t;
    }
    if let Some(close_to_tray) = req.close_to_tray {
        settings.close_to_tray = close_to_tray;
    }
    let mut corp_updated = false;
    if let Some(ref cid) = req.wecom_corp_id {
        let clean_cid = cid.trim().to_string();
        if clean_cid != settings.channels.wecom.corp_id {
            corp_updated = true;
        }
        settings.channels.wecom.corp_id = clean_cid;
    }
    if req.clear_wecom_corp_secret {
        if !settings.channels.wecom.corp_secret.is_empty() {
            corp_updated = true;
        }
        settings.channels.wecom.corp_secret.clear();
    } else if let Some(ref csec) = req.wecom_corp_secret {
        let trimmed = csec.trim();
        if !trimmed.is_empty() {
            if trimmed != settings.channels.wecom.corp_secret {
                corp_updated = true;
            }
            settings.channels.wecom.corp_secret = trimmed.to_string();
        }
    }

    if let Err(e) = st.store.save_settings(&settings) {
        return err(500, format!("保存偏好配置失败: {e}"));
    }
    let _ = settings.sync_vault_config_snapshot(&st.data_dir);
    let _ = st.store.refresh_owner_names(&settings);

    if corp_updated {
        st.orchestrator.invalidate_directory_cache().await;
        if !settings.channels.wecom.corp_id.is_empty()
            && !settings.channels.wecom.corp_secret.is_empty()
        {
            let orch = st.orchestrator.clone();
            tokio::spawn(async move {
                if let Err(e) = orch.sync_contacts_from_wecom(false).await {
                    tracing::warn!(error = %e, "配置更新后后台同步企微通讯录真名失败");
                }
            });
        }
    }

    st.bus.publish("settings_updated", &json!({ "preferences": true }));
    ok(json!({
        "settings": masked_settings(settings),
        "contacts": st.store.list_contacts(),
    }))
}
