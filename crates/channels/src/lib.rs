pub mod overseas;
pub mod discord;
pub mod slack;
pub mod socket_channel;
pub mod incoming;
pub mod contacts;
pub mod kook;
pub mod media;
pub mod telegram;
pub mod wecom;

pub use contacts::WeComDirectoryClient;
pub use kook::{
    clean_kook_kmarkdown, format_kook_outbound_markdown, parse_kook_card_message, parse_kook_event,
    parse_kook_target_id, redact_kook_secret, split_kook_message, verify_kook_bot_token,
    KookBotIdentity, KookChannel, MAX_KOOK_MESSAGE_CHARS,
};
pub use media::{
    detect_image_format, md5_hex, validate_image_path_and_load, ImageFormat, ValidatedImage,
    MAX_IMAGE_BYTES,
};
pub use telegram::{
    build_telegram_http_client, detect_telegram_mention, format_telegram_user_name,
    parse_telegram_chat_id, parse_telegram_update, redact_telegram_secret, split_telegram_message,
    verify_telegram_bot_token, TelegramBotIdentity, TelegramChannel, MAX_TELEGRAM_MESSAGE_UTF16,
};

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use haro_core::{
    infer_channel_kind_from_session_key, AppSettings, BotChannelConfig, BotProfile, ChannelInfo,
    ChannelKind, ChatType, InboundMessage, PRIMARY_CHANNEL_ID,
};

const SESSION_BOT_TTL: Duration = Duration::from_secs(86_400);
const MAX_SESSION_BOT_ENTRIES: usize = 2048;

pub type InboundCallback = Arc<dyn Fn(InboundMessage) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct HistoryMessage {
    pub message: InboundMessage,
    pub created_at: i64,
    pub outgoing: bool,
}

pub struct HistoryPage {
    pub messages: Vec<HistoryMessage>,
    pub next_cursor: Option<String>,
}

/// 单个渠道连接实例的实时运行态（供前端「接入渠道」面板展示在线状态、已校验 `@username` 与脱敏失败原因）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChannelRuntimeStatus {
    pub online: bool,
    #[serde(default)]
    pub bot_username: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
}

/// 统一消息入口通道抽象：已实现企业微信与 Telegram 官方长轮询，飞书与钉钉按同一协议预留扩展位。
#[async_trait]
pub trait ChannelAdapter: Send + Sync {
    fn kind(&self) -> ChannelKind;
    fn is_online(&self) -> bool;
    fn runtime_status(&self) -> ChannelRuntimeStatus {
        ChannelRuntimeStatus {
            online: self.is_online(),
            bot_username: None,
            last_error: None,
        }
    }
    async fn start_bot(&self, bot: BotProfile, on_inbound: InboundCallback) -> Result<()>;
    async fn stop(&self);
    async fn fetch_history(&self, _target: &str, _limit: usize) -> Result<Vec<HistoryMessage>> {
        anyhow::bail!("该渠道不支持历史补拉")
    }
    async fn fetch_history_page(&self, target: &str, limit: usize, _cursor: Option<&str>) -> Result<HistoryPage> {
        Ok(HistoryPage { messages: self.fetch_history(target, limit).await?, next_cursor: None })
    }
    async fn start_stream(&self, _session_key: &str, _initial_text: &str) -> bool {
        false
    }
    async fn update_stream(&self, _session_key: &str, _text: &str) -> bool {
        false
    }
    async fn finish_stream_empty(&self, _session_key: &str) {}
    async fn send_reply(
        &self,
        session_key: &str,
        chat_type: ChatType,
        chat_id: &str,
        text: &str,
    ) -> bool;
    fn send_proactive(&self, _chat_id: &str, _text: &str) -> bool {
        false
    }
    async fn send_proactive_async(&self, _chat_id: &str, _text: &str) -> bool {
        false
    }
    async fn send_proactive_checked(&self, _chat_id: &str, _text: &str) -> Result<()> {
        anyhow::bail!("当前入口通道暂不支持主动发送消息")
    }
    async fn send_group_image(
        &self, _chat_id: &str, _filename: &str, _bytes: &[u8],
        _check: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<String> {
        anyhow::bail!("当前通道不支持跨群图片")
    }
    async fn send_image(
        &self,
        _session_key: &str,
        _chat_type: ChatType,
        _chat_id: &str,
        _filename: &str,
        _bytes: &[u8],
    ) -> Result<String> {
        anyhow::bail!("当前入口通道暂不支持直接发送图片")
    }
}

pub fn channel_runtime_key(bot_id: &str, channel_id: &str) -> String {
    format!("{}:{}", bot_id.trim(), channel_id.trim())
}

type ChannelConnSig = (ChannelKind, bool, String, String, String);

/// 多机器人多渠道入口管理器：支持每个机器人并行接入企微、KOOK 与 Telegram 渠道，按 `(bot_id, channel_id)` 独立增量热重载与路由回信。
#[derive(Clone)]
pub struct ChannelManager {
    channels: Arc<Mutex<HashMap<String, Arc<dyn ChannelAdapter>>>>,
    active_configs: Arc<Mutex<HashMap<String, ChannelConnSig>>>,
    session_route: Arc<Mutex<HashMap<String, (String, Instant)>>>,
}

impl Default for ChannelManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ChannelManager {
    pub fn new() -> Self {
        Self {
            channels: Arc::new(Mutex::new(HashMap::new())),
            active_configs: Arc::new(Mutex::new(HashMap::new())),
            session_route: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn start_all(&self, settings: &AppSettings, on_inbound: InboundCallback) {
        let mut s = settings.clone();
        s.normalize_bots_preserving_empty();
        for bot in s.bots {
            self.reload_bot(&bot, on_inbound.clone()).await;
        }
    }

    /// 增量热重载单个机器人名下的渠道连接：仅断开被删除、禁用或凭证变更的渠道，绝不中断同机器人保留的其他在线渠道（如 KOOK）。
    pub async fn reload_bot(&self, bot: &BotProfile, on_inbound: InboundCallback) {
        let mut normalized = bot.clone();
        normalized.ensure_channels_and_permissions();
        let prefix = format!("{}:", normalized.id.trim());

        let mut desired: HashMap<String, (&BotChannelConfig, ChannelConnSig)> = HashMap::new();
        for ch_cfg in &normalized.channels {
            if !ch_cfg.enabled {
                continue;
            }
            let has_required_creds = match ch_cfg.channel {
                ChannelKind::WeCom => {
                    !ch_cfg.app_id.trim().is_empty() && !ch_cfg.secret.trim().is_empty()
                }
                ChannelKind::Telegram | ChannelKind::Kook | ChannelKind::Discord => !ch_cfg.secret.trim().is_empty(),
                ChannelKind::Slack => !ch_cfg.secret.trim().is_empty() && !ch_cfg.app_id.trim().is_empty(),
                ChannelKind::Feishu | ChannelKind::DingTalk => false,
            };
            if !has_required_creds {
                continue;
            }
            let rkey = channel_runtime_key(&normalized.id, &ch_cfg.id);
            let sig = (
                ch_cfg.channel,
                ch_cfg.enabled,
                ch_cfg.app_id.clone(),
                ch_cfg.secret.clone(),
                ch_cfg.proxy_url.clone(),
            );
            desired.insert(rkey, (ch_cfg, sig));
        }

        // 1. 停止并清理已删除、已关闭或配置变更的旧渠道连接，同时清理其残留的 session_route
        let (to_stop, removed_keys): (Vec<Arc<dyn ChannelAdapter>>, Vec<String>) = {
            let mut ch_map = self.channels.lock().unwrap();
            let mut cfg_map = self.active_configs.lock().unwrap();
            let existing_keys: Vec<String> = ch_map
                .keys()
                .filter(|k| k.as_str() == normalized.id || k.starts_with(&prefix))
                .cloned()
                .collect();
            let mut adapters = Vec::new();
            let mut removed = Vec::new();
            for key in existing_keys {
                let keep_unchanged = desired.get(&key).is_some_and(|(_, new_sig)| {
                    cfg_map.get(&key).is_some_and(|old_sig| old_sig == new_sig)
                });
                if !keep_unchanged {
                    if let Some(ch) = ch_map.remove(&key) {
                        adapters.push(ch);
                    }
                    cfg_map.remove(&key);
                    removed.push(key);
                }
            }
            (adapters, removed)
        };
        if !removed_keys.is_empty() {
            let mut routes = self.session_route.lock().unwrap();
            routes.retain(|_, (route, _)| !removed_keys.iter().any(|rk| rk == route));
        }
        for ch in to_stop {
            ch.stop().await;
        }

        // 2. 启动新增或凭证变更的渠道，跳过未变更且仍在运行中的渠道
        for ch_cfg in &normalized.channels {
            let runtime_key = channel_runtime_key(&normalized.id, &ch_cfg.id);
            let Some((_, sig)) = desired.get(&runtime_key) else {
                continue;
            };
            let already_running_unchanged = {
                let ch_map = self.channels.lock().unwrap();
                let cfg_map = self.active_configs.lock().unwrap();
                ch_map.contains_key(&runtime_key)
                    && cfg_map.get(&runtime_key).is_some_and(|old| old == sig)
            };
            if already_running_unchanged {
                continue;
            }

            let session_route = self.session_route.clone();
            let bid = normalized.id.clone();
            let cid = ch_cfg.id.clone();
            let rkey = runtime_key.clone();
            let cb = on_inbound.clone();
            let active_configs = self.active_configs.clone();
            let expected_sig = sig.clone();
            let wrapped: InboundCallback = Arc::new(move |mut msg| {
                if !active_configs.lock().unwrap().get(&rkey).is_some_and(|s| s == &expected_sig) { return; }

                let sk = format!("{}:{}", msg.chat_type.as_str(), msg.chat_id);
                record_session_bot(&session_route, sk, rkey.clone());
                if matches!(msg.channel.as_str(), "discord" | "slack") { msg.msg_uid = format!("{}:{}", bid, msg.msg_uid); }
                msg.bot_id = Some(bid.clone());
                msg.channel_id = Some(cid.clone());
                cb(msg);
            });

            // Publish the accepted generation before spawning a receiver: a fast first
            // event must not be discarded between start() and adapter registration.
            self.active_configs.lock().unwrap().insert(runtime_key.clone(), sig.clone());
            match ch_cfg.channel {
                ChannelKind::WeCom => {
                    let mut single_bot = normalized.clone();
                    single_bot.channel = ch_cfg.channel;
                    single_bot.enabled = ch_cfg.enabled;
                    single_bot.app_id = ch_cfg.app_id.clone();
                    single_bot.secret = ch_cfg.secret.clone();

                    let ch = Arc::new(wecom::WeComChannel::new());
                    if ch.start_bot(single_bot, wrapped).await.is_ok() {
                        self.channels
                            .lock()
                            .unwrap()
                            .insert(runtime_key.clone(), ch as Arc<dyn ChannelAdapter>);
                        self.active_configs
                            .lock()
                            .unwrap()
                            .insert(runtime_key, sig.clone());
                    } else {
                        self.active_configs.lock().unwrap().remove(&runtime_key);
                    }
                }
                ChannelKind::Telegram => {
                    let ch = Arc::new(telegram::TelegramChannel::new());
                    if let Err(e) = ch.start_channel(ch_cfg.clone(), wrapped).await {
                        tracing::warn!(
                            bot_id = %normalized.id,
                            channel_id = %ch_cfg.id,
                            error = %e,
                            "Telegram 渠道启动失败，已记录状态供面板展示"
                        );
                    }
                    self.channels
                        .lock()
                        .unwrap()
                        .insert(runtime_key.clone(), ch as Arc<dyn ChannelAdapter>);
                    self.active_configs
                        .lock()
                        .unwrap()
                        .insert(runtime_key, sig.clone());
                }
                ChannelKind::Kook => {
                    let ch = Arc::new(kook::KookChannel::new());
                    if let Err(e) = ch.start_channel(ch_cfg.clone(), wrapped).await {
                        tracing::warn!(
                            bot_id = %normalized.id,
                            channel_id = %ch_cfg.id,
                            error = %e,
                            "KOOK 渠道启动失败，已记录状态供面板展示"
                        );
                    }
                    self.channels
                        .lock()
                        .unwrap()
                        .insert(runtime_key.clone(), ch as Arc<dyn ChannelAdapter>);
                    self.active_configs
                        .lock()
                        .unwrap()
                        .insert(runtime_key, sig.clone());
                }
                ChannelKind::Discord | ChannelKind::Slack => {
                    let ch = Arc::new(socket_channel::SocketChannel::new(ch_cfg.channel));
                    let _ = ch.start_channel(ch_cfg.clone(), wrapped).await;
                    self.channels.lock().unwrap().insert(runtime_key.clone(), ch);
                    self.active_configs.lock().unwrap().insert(runtime_key, sig.clone());
                }
                ChannelKind::Feishu | ChannelKind::DingTalk => {}
            }
        }
    }

    pub async fn stop_bot(&self, bot_id: &str) {
        let prefix = format!("{}:", bot_id.trim());
        let to_stop: Vec<Arc<dyn ChannelAdapter>> = {
            let mut map = self.channels.lock().unwrap();
            let mut cfg_map = self.active_configs.lock().unwrap();
            let keys: Vec<String> = map
                .keys()
                .filter(|k| k.as_str() == bot_id || k.starts_with(&prefix))
                .cloned()
                .collect();
            for k in &keys {
                cfg_map.remove(k);
            }
            keys.into_iter().filter_map(|k| map.remove(&k)).collect()
        };
        {
            let mut routes = self.session_route.lock().unwrap();
            routes.retain(|_, (route, _)| route.as_str() != bot_id && !route.starts_with(&prefix));
        }
        for ch in to_stop {
            ch.stop().await;
        }
    }

    pub async fn reload(&self, settings: &AppSettings, on_inbound: InboundCallback) {
        self.stop_all().await;
        self.start_all(settings, on_inbound).await;
    }

    pub async fn stop_all(&self) {
        let all: Vec<Arc<dyn ChannelAdapter>> = self
            .channels
            .lock()
            .unwrap()
            .drain()
            .map(|(_, ch)| ch)
            .collect();
        self.active_configs.lock().unwrap().clear();
        self.session_route.lock().unwrap().clear();
        for ch in all {
            ch.stop().await;
        }
    }

    pub fn channel_online_map(&self, settings: &AppSettings) -> HashMap<String, bool> {
        let map = self.channels.lock().unwrap();
        let mut out = HashMap::new();
        for bot in &settings.bots {
            if bot.channels.is_empty() {
                if !bot.channels_initialized {
                    let rkey = channel_runtime_key(&bot.id, PRIMARY_CHANNEL_ID);
                    let online = map
                        .get(&rkey)
                        .or_else(|| map.get(&bot.id))
                        .is_some_and(|ch| ch.is_online());
                    out.insert(rkey, online);
                }
            } else {
                for ch_cfg in &bot.channels {
                    let rkey = channel_runtime_key(&bot.id, &ch_cfg.id);
                    let online = map
                        .get(&rkey)
                        .or_else(|| {
                            (ch_cfg.id == PRIMARY_CHANNEL_ID)
                                .then(|| map.get(&bot.id))
                                .flatten()
                        })
                        .is_some_and(|ch| ch.is_online());
                    out.insert(rkey, online);
                }
            }
        }
        out
    }

    /// 返回每个渠道的实时运行态（含在线状态、已校验 `@username` 与失败原因），供前端面板展示。
    pub fn channel_runtime_map(
        &self,
        settings: &AppSettings,
    ) -> HashMap<String, ChannelRuntimeStatus> {
        let map = self.channels.lock().unwrap();
        let mut out = HashMap::new();
        for bot in &settings.bots {
            for ch_cfg in &bot.channels {
                let rkey = channel_runtime_key(&bot.id, &ch_cfg.id);
                let mut status = map
                    .get(&rkey)
                    .or_else(|| {
                        (ch_cfg.id == PRIMARY_CHANNEL_ID)
                            .then(|| map.get(&bot.id))
                            .flatten()
                    })
                    .map(|ch| ch.runtime_status())
                    .unwrap_or_default();
                if status.bot_username.is_none() && !ch_cfg.bot_username.trim().is_empty() {
                    status.bot_username = Some(ch_cfg.bot_username.trim().to_string());
                }
                out.insert(rkey, status);
            }
        }
        out
    }

    pub fn bot_online_map(&self, settings: &AppSettings) -> HashMap<String, bool> {
        let map = self.channels.lock().unwrap();
        settings
            .bots
            .iter()
            .map(|b| {
                let prefix = format!("{}:", b.id.trim());
                let online = map
                    .iter()
                    .any(|(k, ch)| (k == &b.id || k.starts_with(&prefix)) && ch.is_online());
                (b.id.clone(), online)
            })
            .collect()
    }

    pub fn list_status(&self, settings: &AppSettings) -> Vec<ChannelInfo> {
        let ch_online = self.channel_online_map(settings);
        let ch_runtime = self.channel_runtime_map(settings);
        let mut haro_channelss_cfg: Vec<(&BotProfile, &BotChannelConfig)> = Vec::new();
        let mut telegram_channels_cfg: Vec<(&BotProfile, &BotChannelConfig)> = Vec::new();
        let mut kook_channels_cfg: Vec<(&BotProfile, &BotChannelConfig)> = Vec::new();
        let mut feishu_enabled = false;
        let mut feishu_configured = false;
        let mut ding_enabled = false;
        let mut ding_configured = false;
        for b in &settings.bots {
            for c in &b.channels {
                match c.channel {
                    ChannelKind::WeCom => haro_channelss_cfg.push((b, c)),
                    ChannelKind::Telegram => telegram_channels_cfg.push((b, c)),
                    ChannelKind::Kook => kook_channels_cfg.push((b, c)),
                    ChannelKind::Discord | ChannelKind::Slack => {},
                    ChannelKind::Feishu => {
                        feishu_enabled |= c.enabled;
                        feishu_configured |= !c.app_id.trim().is_empty();
                    }
                    ChannelKind::DingTalk => {
                        ding_enabled |= c.enabled;
                        ding_configured |= !c.app_id.trim().is_empty();
                    }
                }
            }
        }
        let wecom_online = haro_channelss_cfg.iter().any(|(b, c)| {
            *ch_online
                .get(&channel_runtime_key(&b.id, &c.id))
                .unwrap_or(&false)
        });
        let wecom_configured = haro_channelss_cfg
            .iter()
            .any(|(_, c)| !c.app_id.trim().is_empty() && !c.secret.trim().is_empty())
            || settings.bots.iter().any(|b| {
                !b.channels_initialized
                    && b.channel == ChannelKind::WeCom
                    && !b.app_id.trim().is_empty()
                    && !b.secret.trim().is_empty()
            });
        let wecom_enabled = haro_channelss_cfg.iter().any(|(_, c)| c.enabled)
            || settings
                .bots
                .iter()
                .any(|b| !b.channels_initialized && b.channel == ChannelKind::WeCom && b.enabled);

        let telegram_online = telegram_channels_cfg.iter().any(|(b, c)| {
            *ch_online
                .get(&channel_runtime_key(&b.id, &c.id))
                .unwrap_or(&false)
        });
        let telegram_configured = telegram_channels_cfg
            .iter()
            .any(|(_, c)| !c.secret.trim().is_empty());
        let telegram_enabled = telegram_channels_cfg.iter().any(|(_, c)| c.enabled);
        let telegram_error = telegram_channels_cfg.iter().find_map(|(b, c)| {
            ch_runtime
                .get(&channel_runtime_key(&b.id, &c.id))
                .and_then(|st| st.last_error.clone())
        });

        let kook_online = kook_channels_cfg.iter().any(|(b, c)| {
            *ch_online
                .get(&channel_runtime_key(&b.id, &c.id))
                .unwrap_or(&false)
        });
        let kook_configured = kook_channels_cfg
            .iter()
            .any(|(_, c)| !c.secret.trim().is_empty());
        let kook_enabled = kook_channels_cfg.iter().any(|(_, c)| c.enabled);
        let kook_error = kook_channels_cfg.iter().find_map(|(b, c)| {
            ch_runtime
                .get(&channel_runtime_key(&b.id, &c.id))
                .and_then(|st| st.last_error.clone())
        });

        let mut result = vec![
            ChannelInfo {
                kind: ChannelKind::WeCom,
                display_name: ChannelKind::WeCom.display_name().into(),
                supported: true,
                enabled: wecom_enabled,
                configured: wecom_configured,
                online: wecom_online,
                note: if wecom_online {
                    "长连接在线，支持流式气泡与多渠道并行".into()
                } else if wecom_configured && wecom_enabled {
                    "已配置凭证，正在连接企业微信...".into()
                } else {
                    "请在机器人「接入渠道」中填写 Bot ID 与 Secret Key".into()
                },
            },
            ChannelInfo {
                kind: ChannelKind::Telegram,
                display_name: ChannelKind::Telegram.display_name().into(),
                supported: true,
                enabled: telegram_enabled,
                configured: telegram_configured,
                online: telegram_online,
                note: if telegram_online {
                    "官方 Bot API 长轮询在线，支持私聊、群聊与发图".into()
                } else if let Some(err) = telegram_error {
                    err
                } else if telegram_configured && telegram_enabled {
                    "已配置 Bot Token，正在连接 Telegram...".into()
                } else {
                    "请在机器人「接入渠道」中新增 Telegram 渠道并填写 Bot Token".into()
                },
            },
            ChannelInfo {
                kind: ChannelKind::Kook,
                display_name: ChannelKind::Kook.display_name().into(),
                supported: true,
                enabled: kook_enabled,
                configured: kook_configured,
                online: kook_online,
                note: if kook_online {
                    "官方 WebSocket 长连接在线，支持私聊、频道、流式刷新与发图".into()
                } else if let Some(err) = kook_error {
                    err
                } else if kook_configured && kook_enabled {
                    "已配置 Bot Token，正在连接 KOOK Gateway...".into()
                } else {
                    "请在机器人「接入渠道」中新增 KOOK 渠道并填写 Bot Token".into()
                },
            },
            ChannelInfo {
                kind: ChannelKind::Feishu,
                display_name: ChannelKind::Feishu.display_name().into(),
                supported: false,
                enabled: feishu_enabled,
                configured: feishu_configured,
                online: false,
                note: "入口架构已预留，待后续版本接入飞书事件长连接".into(),
            },
            ChannelInfo {
                kind: ChannelKind::DingTalk,
                display_name: ChannelKind::DingTalk.display_name().into(),
                supported: false,
                enabled: ding_enabled,
                configured: ding_configured,
                online: false,
                note: "入口架构已预留，待后续版本接入钉钉 Stream 模式".into(),
            },
        ];
        for kind in [ChannelKind::Discord, ChannelKind::Slack] {
            let configs = settings.bots.iter().flat_map(|b| b.channels.iter().filter(move |c| c.channel == kind).map(move |c| (b,c))).collect::<Vec<_>>();
            result.push(ChannelInfo {kind, display_name:kind.display_name().into(),supported:true,
                enabled:configs.iter().any(|(_,c)|c.enabled), configured:configs.iter().any(|(_,c)|!c.secret.is_empty() && (kind != ChannelKind::Slack || !c.app_id.is_empty())),
                online:configs.iter().any(|(b,c)|*ch_online.get(&channel_runtime_key(&b.id,&c.id)).unwrap_or(&false)),
                note:configs.iter().find_map(|(b,c)|ch_runtime.get(&channel_runtime_key(&b.id,&c.id)).and_then(|s|s.last_error.clone())).unwrap_or_else(||"官方长连接：私聊、频道、Thread 与富媒体 / Socket connection".into()) });
        }
        result
    }

    fn pick_channel(&self, session_key: &str) -> Option<Arc<dyn ChannelAdapter>> {
        let channels = self.channels.lock().unwrap();
        let expected_kind =
            infer_channel_kind_from_session_key(session_key).unwrap_or(ChannelKind::WeCom);

        if let Some((route, _)) = self.session_route.lock().unwrap().get(session_key) {
            if let Some(ch) = channels.get(route)
                && ch.kind() == expected_kind
            {
                return Some(ch.clone());
            }
            let prefix = format!("{route}:");
            if let Some((_, ch)) = channels
                .iter()
                .find(|(k, ch)| k.starts_with(&prefix) && ch.kind() == expected_kind && ch.is_online())
            {
                return Some(ch.clone());
            }
            if let Some((_, ch)) = channels
                .iter()
                .find(|(k, ch)| k.starts_with(&prefix) && ch.kind() == expected_kind)
            {
                return Some(ch.clone());
            }
        }
        channels
            .values()
            .find(|ch| ch.kind() == expected_kind && ch.is_online())
            .or_else(|| channels.values().find(|ch| ch.kind() == expected_kind))
            .cloned()
    }

    pub async fn start_stream(&self, session_key: &str, text: &str) -> bool {
        match self.pick_channel(session_key) {
            Some(ch) => ch.start_stream(session_key, text).await,
            None => false,
        }
    }

    pub async fn update_stream(&self, session_key: &str, text: &str) -> bool {
        match self.pick_channel(session_key) {
            Some(ch) => ch.update_stream(session_key, text).await,
            None => false,
        }
    }

    pub async fn finish_stream_empty(&self, session_key: &str) {
        if let Some(ch) = self.pick_channel(session_key) {
            ch.finish_stream_empty(session_key).await;
        }
    }

    pub async fn send_reply(
        &self,
        session_key: &str,
        chat_type: ChatType,
        chat_id: &str,
        text: &str,
    ) -> bool {
        match self.pick_channel(session_key) {
            Some(ch) => ch.send_reply(session_key, chat_type, chat_id, text).await,
            None => false,
        }
    }

    pub fn send_proactive(&self, session_key: &str, chat_id: &str, text: &str) -> bool {
        match self.pick_channel(session_key) {
            Some(ch) => ch.send_proactive(chat_id, text),
            None => false,
        }
    }

    pub async fn send_proactive_async(&self, session_key: &str, chat_id: &str, text: &str) -> bool {
        match self.pick_channel(session_key) {
            Some(ch) => {
                let target = if ch.kind() == ChannelKind::Kook {
                    session_key
                } else {
                    chat_id
                };
                ch.send_proactive_async(target, text).await
            }
            None => false,
        }
    }

    /// 记录指定会话当前归属的机器人 ID（重启后从数据库恢复上下文路由时调用）。
    pub fn register_session_bot(&self, session_key: &str, bot_id: &str) {
        let sk = session_key.trim();
        let bid = bot_id.trim();
        if !sk.is_empty() && !bid.is_empty() {
            let guard = self.session_route.lock().unwrap();
            let prefix = format!("{bid}:");
            if guard
                .get(sk)
                .is_some_and(|(existing, _)| existing.starts_with(&prefix))
            {
                return;
            }
            drop(guard);
            record_session_bot(&self.session_route, sk.to_string(), bid.to_string());
        }
    }

    pub fn register_session_channel(&self, session_key: &str, bot_id: &str, channel_id: &str) {
        let sk = session_key.trim();
        let bid = bot_id.trim();
        let cid = channel_id.trim();
        if !sk.is_empty() && !bid.is_empty() && !cid.is_empty() {
            record_session_bot(
                &self.session_route,
                sk.to_string(),
                channel_runtime_key(bid, cid),
            );
        }
    }

    #[doc(hidden)]
    pub fn session_bot_id(&self, session_key: &str) -> Option<String> {
        self.session_route
            .lock()
            .unwrap()
            .get(session_key.trim())
            .map(|(route, _)| route.split(':').next().unwrap_or(route).to_string())
    }

    #[doc(hidden)]
    pub fn register_haro_channels(
        &self,
        bot_id: &str,
        session_key: Option<&str>,
        ch: Arc<wecom::WeComChannel>,
    ) {
        self.channels
            .lock()
            .unwrap()
            .insert(bot_id.to_string(), ch as Arc<dyn ChannelAdapter>);
        if let Some(sk) = session_key {
            record_session_bot(&self.session_route, sk.to_string(), bot_id.to_string());
        }
    }

    #[doc(hidden)]
    pub fn register_channel_adapter(
        &self,
        runtime_key: &str,
        session_key: Option<&str>,
        ch: Arc<dyn ChannelAdapter>,
    ) {
        self.channels
            .lock()
            .unwrap()
            .insert(runtime_key.to_string(), ch);
        if let Some(sk) = session_key {
            record_session_bot(&self.session_route, sk.to_string(), runtime_key.to_string());
        }
    }

    pub fn exact_adapter(
        &self,
        bot: &str,
        channel: &str,
        kind: ChannelKind,
    ) -> Option<Arc<dyn ChannelAdapter>> {
        self.channels
            .lock()
            .unwrap()
            .get(&channel_runtime_key(bot, channel))
            .filter(|ch| ch.kind() == kind && ch.is_online())
            .cloned()
    }

    pub fn exact_wecom(&self, bot: &str, channel: &str) -> Result<Arc<dyn ChannelAdapter>> {
        self.channels.lock().unwrap().get(&channel_runtime_key(bot, channel))
            .filter(|ch| ch.kind() == ChannelKind::WeCom && ch.is_online())
            .cloned().ok_or_else(|| anyhow::anyhow!("当前机器人企微未连接"))
    }

    pub async fn send_proactive_checked(&self, session_key: &str, chat_id: &str, text: &str) -> Result<()> {
        let ch = self.pick_channel(session_key).ok_or_else(|| {
            match infer_channel_kind_from_session_key(session_key) {
                Some(ChannelKind::Telegram) => anyhow::anyhow!("当前没有在线的 Telegram 机器人连接"),
                Some(ChannelKind::Kook) => anyhow::anyhow!("当前没有在线的 KOOK 机器人连接"),
                _ => anyhow::anyhow!("当前没有在线的企微机器人连接"),
            }
        })?;
        let target = if ch.kind() == ChannelKind::Kook {
            session_key
        } else {
            chat_id
        };
        ch.send_proactive_checked(target, text).await
    }

    pub async fn send_image(
        &self,
        session_key: &str,
        chat_type: ChatType,
        chat_id: &str,
        filename: &str,
        bytes: &[u8],
    ) -> Result<String> {
        let ch = self.pick_channel(session_key).ok_or_else(|| {
            match infer_channel_kind_from_session_key(session_key) {
                Some(ChannelKind::Telegram) => anyhow::anyhow!("当前没有在线的 Telegram 机器人连接"),
                Some(ChannelKind::Kook) => anyhow::anyhow!("当前没有在线的 KOOK 机器人连接"),
                _ => anyhow::anyhow!("当前没有在线的企微机器人连接"),
            }
        })?;
        ch.send_image(session_key, chat_type, chat_id, filename, bytes)
            .await
    }
}

fn record_session_bot(
    map: &Mutex<HashMap<String, (String, Instant)>>,
    session_key: String,
    bot_id: String,
) {
    let now = Instant::now();
    let mut guard = map.lock().unwrap();
    if guard.len() >= MAX_SESSION_BOT_ENTRIES {
        guard.retain(|_, (_, ts)| now.saturating_duration_since(*ts) <= SESSION_BOT_TTL);
        if guard.len() >= MAX_SESSION_BOT_ENTRIES
            && let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest_key);
        }
    }
    guard.insert(session_key, (bot_id, now));
}

#[cfg(test)]
mod multi_channel_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct StubAdapter {
        kind: ChannelKind,
        online: bool,
        sent_replies: Arc<AtomicUsize>,
        sent_images: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl ChannelAdapter for StubAdapter {
        fn kind(&self) -> ChannelKind {
            self.kind
        }
        fn is_online(&self) -> bool {
            self.online
        }
        async fn start_bot(&self, _bot: BotProfile, _on_inbound: InboundCallback) -> Result<()> {
            Ok(())
        }
        async fn stop(&self) {}
        async fn send_reply(
            &self,
            _session_key: &str,
            _chat_type: ChatType,
            _chat_id: &str,
            _text: &str,
        ) -> bool {
            self.sent_replies.fetch_add(1, Ordering::SeqCst);
            true
        }
        async fn send_image(
            &self,
            _session_key: &str,
            _chat_type: ChatType,
            _chat_id: &str,
            _filename: &str,
            _bytes: &[u8],
        ) -> Result<String> {
            self.sent_images.fetch_add(1, Ordering::SeqCst);
            Ok(format!("{}_img", self.kind.as_str()))
        }
    }

    #[tokio::test]
    async fn channel_manager_routes_wecom_and_telegram_without_cross_talk() {
        let mgr = ChannelManager::new();
        let wecom_replies = Arc::new(AtomicUsize::new(0));
        let wecom_images = Arc::new(AtomicUsize::new(0));
        let tg_replies = Arc::new(AtomicUsize::new(0));
        let tg_images = Arc::new(AtomicUsize::new(0));

        mgr.register_channel_adapter(
            "bot-main:ch_primary",
            None,
            Arc::new(StubAdapter {
                kind: ChannelKind::WeCom,
                online: true,
                sent_replies: wecom_replies.clone(),
                sent_images: wecom_images.clone(),
            }),
        );
        mgr.register_channel_adapter(
            "bot-main:ch_tg_1",
            None,
            Arc::new(StubAdapter {
                kind: ChannelKind::Telegram,
                online: true,
                sent_replies: tg_replies.clone(),
                sent_images: tg_images.clone(),
            }),
        );

        // 重启后仅恢复 bot 级归属时，仍必须按 session_key 平台前缀精准路由到对应渠道
        mgr.register_session_bot("dm:tg_123456", "bot-main");
        mgr.register_session_bot("dm:wo7Vv_abc", "bot-main");

        assert!(
            mgr.send_reply("dm:tg_123456", ChatType::Dm, "tg_123456", "hi tg")
                .await
        );
        let tg_mid = mgr
            .send_image("dm:tg_123456", ChatType::Dm, "tg_123456", "a.png", b"png")
            .await
            .unwrap();
        assert_eq!(tg_mid, "telegram_img");

        assert!(
            mgr.send_reply("dm:wo7Vv_abc", ChatType::Dm, "wo7Vv_abc", "hi wecom")
                .await
        );
        let wc_mid = mgr
            .send_image("dm:wo7Vv_abc", ChatType::Dm, "wo7Vv_abc", "b.png", b"png")
            .await
            .unwrap();
        assert_eq!(wc_mid, "wecom_img");

        assert_eq!(tg_replies.load(Ordering::SeqCst), 1);
        assert_eq!(tg_images.load(Ordering::SeqCst), 1);
        assert_eq!(wecom_replies.load(Ordering::SeqCst), 1);
        assert_eq!(wecom_images.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn reload_bot_stops_deleted_wecom_without_interrupting_retained_kook_channel() {
        use std::sync::atomic::AtomicBool;
        use haro_core::{HarnessKind, GUEST_GROUP_ID};

        struct TrackedAdapter {
            kind: ChannelKind,
            online: Arc<AtomicBool>,
            stopped: Arc<AtomicUsize>,
            last_proactive_target: Arc<Mutex<Option<String>>>,
        }

        #[async_trait]
        impl ChannelAdapter for TrackedAdapter {
            fn kind(&self) -> ChannelKind {
                self.kind
            }
            fn is_online(&self) -> bool {
                self.online.load(Ordering::SeqCst)
            }
            async fn start_bot(&self, _bot: BotProfile, _on_inbound: InboundCallback) -> Result<()> {
                Ok(())
            }
            async fn stop(&self) {
                self.online.store(false, Ordering::SeqCst);
                self.stopped.fetch_add(1, Ordering::SeqCst);
            }
            async fn send_reply(&self, _: &str, _: ChatType, _: &str, _: &str) -> bool {
                true
            }
            async fn send_proactive_checked(&self, chat_id: &str, _text: &str) -> Result<()> {
                *self.last_proactive_target.lock().unwrap() = Some(chat_id.to_string());
                Ok(())
            }
        }

        let mgr = ChannelManager::new();
        let wecom_stopped = Arc::new(AtomicUsize::new(0));
        let kook_stopped = Arc::new(AtomicUsize::new(0));
        let kook_target = Arc::new(Mutex::new(None));

        let wecom = Arc::new(TrackedAdapter {
            kind: ChannelKind::WeCom,
            online: Arc::new(AtomicBool::new(true)),
            stopped: wecom_stopped.clone(),
            last_proactive_target: Arc::new(Mutex::new(None)),
        });
        let kook = Arc::new(TrackedAdapter {
            kind: ChannelKind::Kook,
            online: Arc::new(AtomicBool::new(true)),
            stopped: kook_stopped.clone(),
            last_proactive_target: kook_target.clone(),
        });

        mgr.register_channel_adapter("bot-main:ch_primary", Some("dm:wo_owner"), wecom);
        mgr.register_channel_adapter("bot-main:ch_kook_1", Some("group:kook_9988"), kook);
        mgr.active_configs.lock().unwrap().insert(
            "bot-main:ch_primary".into(),
            (ChannelKind::WeCom, true, "aib_1".into(), "sec_1".into(), String::new()),
        );
        mgr.active_configs.lock().unwrap().insert(
            "bot-main:ch_kook_1".into(),
            (ChannelKind::Kook, true, String::new(), "1/kook==".into(), String::new()),
        );

        // 删除 ch_primary，仅保留未变更的 ch_kook_1
        let updated_bot = BotProfile {
            id: "bot-main".into(),
            name: "主机器人".into(),
            channel: ChannelKind::Kook,
            enabled: true,
            app_id: String::new(),
            secret: "1/kook==".into(),
            owner_user_ids: vec![],
            orchestrator_harness: HarnessKind::Antigravity,
            orchestrator_model: None,
            orchestrator_reasoning_effort: None,
            workspace_root: String::new(),
            orchestrator_workspace: String::new(),
            default_worker_harness: HarnessKind::Codex,
            default_worker_model: None,
            default_worker_reasoning_effort: None,
            tasks_workspace_root: String::new(),
            repositories_root: String::new(),
            routing_rules: vec![],
            channels: vec![BotChannelConfig {
                id: "ch_kook_1".into(),
                name: "KOOK".into(),
                channel: ChannelKind::Kook,
                enabled: true,
                app_id: String::new(),
                secret: "1/kook==".into(),
                proxy_url: String::new(),
                bot_username: String::new(),
                default_permission_group_id: GUEST_GROUP_ID.into(),
                window_configs: vec![],
            }],
            channels_initialized: true,
            permission_groups: vec![],
        };

        let noop_cb: InboundCallback = Arc::new(|_| {});
        mgr.reload_bot(&updated_bot, noop_cb).await;

        // 已删除的企微连接必须被停止且从路由中清除，保留的 KOOK 连接零中断
        assert_eq!(wecom_stopped.load(Ordering::SeqCst), 1);
        assert_eq!(kook_stopped.load(Ordering::SeqCst), 0);
        assert!(mgr.exact_adapter("bot-main", "ch_primary", ChannelKind::WeCom).is_none());
        assert!(mgr.exact_adapter("bot-main", "ch_kook_1", ChannelKind::Kook).is_some());
        assert!(mgr.session_bot_id("dm:wo_owner").is_none());

        // KOOK 群聊主动发信必须透传 group:kook_9988 前缀以便路由到 message/create
        mgr.send_proactive_checked("group:kook_9988", "kook_9988", "测试群聊推送")
            .await
            .unwrap();
        assert_eq!(
            kook_target.lock().unwrap().as_deref(),
            Some("group:kook_9988")
        );
    }
}
