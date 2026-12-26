use crate::{ChannelAdapter, ChannelRuntimeStatus, InboundCallback};
use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{info, warn};
use wecom_core::{
    normalize_telegram_username, redact_proxy_credentials, validate_proxy_url_format,
    BotChannelConfig, BotProfile, ChannelKind, ChatType, InboundMessage,
};

pub const DEFAULT_TELEGRAM_API_BASE: &str = "https://api.telegram.org";
pub const MAX_TELEGRAM_MESSAGE_UTF16: usize = 4096;
const POLL_TIMEOUT_SECS: u64 = 25;
const POLL_HTTP_TIMEOUT_SECS: u64 = 45;
const SEND_HTTP_TIMEOUT_SECS: u64 = 30;
const VERIFY_HTTP_TIMEOUT_SECS: u64 = 15;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelegramBotIdentity {
    pub id: i64,
    pub first_name: String,
    pub username: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct TgApiResponse<T> {
    ok: bool,
    #[serde(default)]
    result: Option<T>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    error_code: Option<i64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct TgUser {
    pub id: i64,
    #[serde(default)]
    pub is_bot: bool,
    #[serde(default)]
    pub first_name: String,
    #[serde(default)]
    pub last_name: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TgChat {
    pub id: i64,
    #[serde(rename = "type", default)]
    pub chat_type: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub first_name: Option<String>,
    #[serde(default)]
    pub last_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TgMessageEntity {
    #[serde(rename = "type", default)]
    pub entity_type: String,
    #[serde(default)]
    pub offset: usize,
    #[serde(default)]
    pub length: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TgReplyMessage {
    #[serde(default)]
    pub from: Option<TgUser>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TgMessage {
    #[serde(default)]
    pub date: i64,
    #[serde(flatten)]
    pub extra: std::collections::HashMap<String, serde_json::Value>,
    pub message_id: i64,
    #[serde(default)]
    pub from: Option<TgUser>,
    pub chat: TgChat,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub entities: Vec<TgMessageEntity>,
    #[serde(default)]
    pub caption_entities: Vec<TgMessageEntity>,
    #[serde(default)]
    pub reply_to_message: Option<Box<TgReplyMessage>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TgUpdate {
    pub update_id: i64,
    #[serde(default)]
    pub message: Option<TgMessage>,
}

/// 严禁在任何日志或报错中泄露明文 Bot Token 或代理认证凭据。
pub fn redact_telegram_secret(text: &str, token: &str) -> String {
    let mut out = text.to_string();
    let clean_tok = token.trim();
    if !clean_tok.is_empty() {
        out = out.replace(clean_tok, "<REDACTED_TOKEN>");
    }
    // 兜底脱敏任何 `/bot<digits>:<secret>` 形态的 URL 片段
    let mut sanitized = String::with_capacity(out.len());
    let mut rest = out.as_str();
    while let Some(pos) = rest.find("/bot") {
        let after_bot = &rest[pos + 4..];
        let seg_end = after_bot
            .find(['/', '?', '#', ' ', ')', '"', '\''])
            .unwrap_or(after_bot.len());
        let seg = &after_bot[..seg_end];
        let looks_like_token = seg
            .split_once(':')
            .is_some_and(|(num, sec)| !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) && !sec.is_empty());
        if looks_like_token {
            sanitized.push_str(&rest[..pos + 4]);
            sanitized.push_str("<REDACTED_TOKEN>");
            rest = &after_bot[seg_end..];
        } else {
            sanitized.push_str(&rest[..pos + 4]);
            rest = after_bot;
        }
    }
    sanitized.push_str(rest);
    redact_proxy_credentials(&sanitized)
}

pub fn sanitize_reqwest_error(err: reqwest::Error, token: &str) -> String {
    let is_timeout = err.is_timeout();
    let is_connect = err.is_connect();
    let raw = err.without_url().to_string();
    let redacted = redact_telegram_secret(&raw, token);
    if is_timeout {
        format!("连接 Telegram 超时（{redacted}）")
    } else if is_connect {
        format!("无法连接到 Telegram 服务器，请检查网络或代理设置（{redacted}）")
    } else {
        format!("请求 Telegram 接口失败（{redacted}）")
    }
}

/// 构造 Telegram HTTP 客户端：填写 `proxy_url` 时显式走指定代理，留空时自动沿用系统/环境代理。
pub fn build_telegram_http_client(proxy_url: &str, timeout: Duration) -> Result<reqwest::Client> {
    let clean_proxy = validate_proxy_url_format(proxy_url)?;
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(15));
    if !clean_proxy.is_empty() {
        let proxy = reqwest::Proxy::all(&clean_proxy)
            .map_err(|e| anyhow!("代理地址格式无效：{}", redact_proxy_credentials(&e.to_string())))?;
        builder = builder.proxy(proxy);
    }
    builder
        .build()
        .map_err(|e| anyhow!("初始化 Telegram HTTP 客户端失败：{}", redact_proxy_credentials(&e.to_string())))
}

/// 解析标准化或原始 Telegram `chat_id`（去掉 `tg_` 前缀并校验有符号 64 位整数格式）。
pub fn parse_telegram_chat_id(raw: &str) -> Result<String> {
    let clean = raw.trim();
    let stripped = clean.strip_prefix("tg_").unwrap_or(clean).trim();
    let parsed: i64 = stripped
        .parse()
        .map_err(|_| anyhow!("无效的 Telegram 聊天窗口 ID：{clean}"))?;
    Ok(parsed.to_string())
}

/// 按 Telegram `sendMessage` 单条最大 UTF-16 长度（4096）安全分段，绝不在多字节字符中间截断。
pub fn split_telegram_message(text: &str, max_utf16_len: usize) -> Vec<String> {
    let limit = max_utf16_len.max(16);
    if text.trim().is_empty() {
        return Vec::new();
    }
    if text.encode_utf16().count() <= limit {
        return vec![text.to_string()];
    }

    let mut chunks = Vec::new();
    let mut remaining = text;
    while !remaining.is_empty() {
        let total_u16: usize = remaining.chars().map(char::len_utf16).sum();
        if total_u16 <= limit {
            let trimmed = remaining.trim_matches('\r');
            if !trimmed.is_empty() {
                chunks.push(trimmed.to_string());
            }
            break;
        }

        let mut u16_acc = 0usize;
        let mut hard_split_byte = 0usize;
        let mut last_para_byte = None;
        let mut last_newline_byte = None;
        let mut last_space_byte = None;
        let mut prev_was_nl = false;

        for (byte_idx, ch) in remaining.char_indices() {
            let w = ch.len_utf16();
            if u16_acc + w > limit {
                break;
            }
            u16_acc += w;
            let next_byte = byte_idx + ch.len_utf8();
            hard_split_byte = next_byte;
            if ch == '\n' {
                if prev_was_nl {
                    last_para_byte = Some(next_byte);
                }
                last_newline_byte = Some(next_byte);
                prev_was_nl = true;
            } else if ch != '\r' {
                prev_was_nl = false;
                if ch.is_whitespace() {
                    last_space_byte = Some(next_byte);
                }
            }
        }

        // 优先在段落换行 > 单行换行 > 空格处切分（要求切分点至少过半，避免碎块）
        let min_preferred = hard_split_byte / 2;
        let split_at = last_para_byte
            .filter(|&b| b >= min_preferred)
            .or_else(|| last_newline_byte.filter(|&b| b >= min_preferred))
            .or_else(|| last_space_byte.filter(|&b| b >= min_preferred))
            .unwrap_or(hard_split_byte);

        let split_at = if split_at == 0 {
            remaining
                .chars()
                .next()
                .map(char::len_utf8)
                .unwrap_or(remaining.len())
        } else {
            split_at
        };

        let (head, tail) = remaining.split_at(split_at);
        let head_clean = head.trim_end_matches([' ', '\t', '\r', '\n']);
        if !head_clean.trim().is_empty() {
            chunks.push(head_clean.to_string());
        }
        remaining = tail.trim_start_matches(['\r', '\n']);
    }
    chunks
}

fn extract_utf16_slice(text: &str, offset_utf16: usize, length_utf16: usize) -> Option<String> {
    if length_utf16 == 0 {
        return None;
    }
    let end_utf16 = offset_utf16.checked_add(length_utf16)?;
    let mut cur_utf16 = 0usize;
    let mut start_byte = None;
    let mut end_byte = None;

    for (byte_idx, ch) in text.char_indices() {
        if cur_utf16 == offset_utf16 && start_byte.is_none() {
            start_byte = Some(byte_idx);
        }
        cur_utf16 += ch.len_utf16();
        if cur_utf16 == end_utf16 {
            end_byte = Some(byte_idx + ch.len_utf8());
            break;
        }
        if cur_utf16 > end_utf16 {
            break;
        }
    }

    match (start_byte, end_byte) {
        (Some(s), Some(e)) if s < e => Some(text[s..e].to_string()),
        _ => None,
    }
}

fn contains_at_mention_token(text: &str, bot_username_lower: &str) -> bool {
    if bot_username_lower.is_empty() {
        return false;
    }
    let needle = format!("@{bot_username_lower}");
    let lower = text.to_lowercase();
    let mut search_from = 0usize;
    while let Some(rel_idx) = lower[search_from..].find(&needle) {
        let abs_start = search_from + rel_idx;
        let abs_end = abs_start + needle.len();
        let before_ok = lower[..abs_start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
        let after_ok = lower[abs_end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
        if before_ok && after_ok {
            return true;
        }
        search_from = abs_end;
    }
    false
}

/// 判定 Telegram 群聊消息是否触发了本机器人（`@bot_username`、`/cmd@bot_username` 或直接回复机器人消息）。
pub fn detect_telegram_mention(
    msg: &TgMessage,
    text: &str,
    entities: &[TgMessageEntity],
    bot_tg_id: Option<i64>,
    bot_username: Option<&str>,
) -> bool {
    if msg.chat.chat_type == "private" {
        return true;
    }
    let norm_username = bot_username
        .map(normalize_telegram_username)
        .unwrap_or_default()
        .to_lowercase();

    // 1. 直接回复了本机器人发出的消息
    if let Some(reply) = msg.reply_to_message.as_deref()
        && let Some(ref reply_from) = reply.from
    {
        if bot_tg_id.is_some_and(|bid| reply_from.id == bid) {
            return true;
        }
        if !norm_username.is_empty()
            && reply_from
                .username
                .as_deref()
                .map(|u| normalize_telegram_username(u).to_lowercase())
                .is_some_and(|u| u == norm_username)
        {
            return true;
        }
    }

    if norm_username.is_empty() {
        return false;
    }
    let expected_mention = format!("@{norm_username}");

    // 2. 精确校验 Telegram entities（UTF-16 偏移）
    for ent in entities {
        if let Some(slice) = extract_utf16_slice(text, ent.offset, ent.length) {
            let slice_lower = slice.to_lowercase();
            if ent.entity_type == "mention" && slice_lower == expected_mention {
                return true;
            }
            if ent.entity_type == "bot_command" && slice_lower.ends_with(&expected_mention) {
                return true;
            }
        }
    }

    // 3. 文本边界回退匹配
    contains_at_mention_token(text, &norm_username)
}

/// 组合 Telegram 发送者友好称呼（姓名 + `@username` / 仅姓名 / 仅 `@username`）。
pub fn format_telegram_user_name(user: &TgUser) -> String {
    let first = user.first_name.trim();
    let last = user.last_name.as_deref().map(str::trim).unwrap_or("");
    let full = match (first.is_empty(), last.is_empty()) {
        (false, false) => format!("{first} {last}"),
        (false, true) => first.to_string(),
        (true, false) => last.to_string(),
        (true, true) => String::new(),
    };
    let uname = user
        .username
        .as_deref()
        .map(normalize_telegram_username)
        .unwrap_or_default();
    if !full.is_empty() && !uname.is_empty() {
        if full.eq_ignore_ascii_case(&uname) {
            full
        } else {
            format!("{full} (@{uname})")
        }
    } else if !full.is_empty() {
        full
    } else if !uname.is_empty() {
        format!("@{uname}")
    } else {
        format!("tg_{}", user.id)
    }
}

/// 将单条 Telegram `Update` 解析为统一 `InboundMessage`（自动过滤机器人消息、非私聊/群聊与空文本）。
pub fn parse_telegram_update(
    update: &TgUpdate,
    bot_tg_id: Option<i64>,
    bot_username: Option<&str>,
    channel_id: &str,
) -> Option<InboundMessage> {
    let msg = update.message.as_ref()?;
    if let Some(ref from) = msg.from
        && from.is_bot
    {
        return None;
    }

    let chat_type = match msg.chat.chat_type.as_str() {
        "private" => ChatType::Dm,
        "group" | "supergroup" => ChatType::Group,
        _ => return None,
    };

    let (raw_text, entities) = if let Some(ref t) = msg.text {
        (t.as_str(), msg.entities.as_slice())
    } else {
        let c = msg.caption.as_ref()?;
        (c.as_str(), msg.caption_entities.as_slice())
    };
    let content = raw_text.trim();
    if content.is_empty() {
        return None;
    }

    let chat_id = format!("tg_{}", msg.chat.id);
    let (sender_id, sender_name) = match msg.from.as_ref() {
        Some(u) => (format!("tg_{}", u.id), format_telegram_user_name(u)),
        None => (chat_id.clone(), chat_id.clone()),
    };

    let chat_display_name = match chat_type {
        ChatType::Group => msg
            .chat
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        ChatType::Dm => {
            if sender_name != sender_id {
                Some(sender_name.clone())
            } else {
                let first = msg.chat.first_name.as_deref().map(str::trim).unwrap_or("");
                let last = msg.chat.last_name.as_deref().map(str::trim).unwrap_or("");
                let joined = format!("{first} {last}").trim().to_string();
                if !joined.is_empty() {
                    Some(joined)
                } else {
                    msg.chat
                        .username
                        .as_deref()
                        .map(normalize_telegram_username)
                        .filter(|s| !s.is_empty())
                        .map(|u| format!("@{u}"))
                }
            }
        }
    };

    let is_mentioned = detect_telegram_mention(msg, raw_text, entities, bot_tg_id, bot_username);
    let clean_cid = channel_id.trim();
    let msg_uid = format!(
        "tg:{}:{}:{}",
        if clean_cid.is_empty() { "default" } else { clean_cid },
        msg.chat.id,
        msg.message_id
    );

    let direct = msg.text.is_some()
        && msg.from.as_ref().is_some_and(|u| u.id == msg.chat.id)
        && chat_type == ChatType::Dm
        && msg.reply_to_message.is_none()
        && msg.message_id > 0
        && msg.date > 0
        && !entities.iter().any(|e| e.entity_type.contains("quote"))
        && !msg.extra.keys().any(|k| {
            [
                "forward",
                "quote",
                "reply",
                "via_bot",
                "sender_chat",
                "business",
                "edit_date",
            ]
            .iter()
            .any(|x| k.contains(x))
        });
    Some(InboundMessage {
        images: vec![],
        direct_sent_ms: direct.then_some(msg.date.saturating_mul(1000)),
        msg_uid,
        channel: "telegram".into(),
        bot_id: None,
        channel_id: if clean_cid.is_empty() {
            None
        } else {
            Some(clean_cid.to_string())
        },
        chat_type,
        chat_id,
        sender_id,
        sender_name,
        content: content.to_string(),
        is_mentioned,
        explicit_trust_tier: None,
        chat_display_name,
    })
}

/// 调官方 Bot API `getMe` 校验 Token 连通性并获取机器人 `@username`（所有报错严格脱敏）。
pub async fn verify_telegram_bot_token(
    token: &str,
    proxy_url: &str,
    api_base: Option<&str>,
) -> Result<TelegramBotIdentity> {
    let clean_token = token.trim();
    if clean_token.is_empty() {
        bail!("请先填写 Telegram Bot Token");
    }
    let client =
        build_telegram_http_client(proxy_url, Duration::from_secs(VERIFY_HTTP_TIMEOUT_SECS))?;
    let base = api_base
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TELEGRAM_API_BASE)
        .trim_end_matches('/');
    let url = format!("{base}/bot{clean_token}/getMe");
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| anyhow!("{}", sanitize_reqwest_error(e, clean_token)))?;
    let status = resp.status();
    let body_text = resp
        .text()
        .await
        .map_err(|e| anyhow!("{}", sanitize_reqwest_error(e, clean_token)))?;

    let parsed: TgApiResponse<TgUser> = serde_json::from_str(&body_text).map_err(|_| {
        anyhow!(
            "Telegram 返回了无法解析的响应（HTTP {}）",
            status.as_u16()
        )
    })?;

    if !status.is_success() || !parsed.ok {
        let code = parsed.error_code.unwrap_or(status.as_u16() as i64);
        let desc = parsed
            .description
            .as_deref()
            .map(|d| redact_telegram_secret(d, clean_token))
            .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
        if code == 401 {
            bail!("Bot Token 无效或已被 BotFather 撤销（401 Unauthorized）");
        }
        bail!("Telegram 校验失败（{code}）：{desc}");
    }

    let me = parsed
        .result
        .ok_or_else(|| anyhow!("Telegram getMe 响应缺少机器人身份信息"))?;
    Ok(TelegramBotIdentity {
        id: me.id,
        first_name: me.first_name,
        username: me
            .username
            .map(|u| normalize_telegram_username(&u))
            .filter(|u| !u.is_empty()),
    })
}

/// Telegram 官方 Bot API 长轮询适配器（免公网服务器，支持 HTTP/HTTPS/SOCKS5 代理、长文分段与发图）。
pub struct TelegramChannel {
    api_base: String,
    online: Arc<AtomicBool>,
    bot_tg_id: Arc<Mutex<Option<i64>>>,
    bot_username: Arc<Mutex<Option<String>>>,
    last_error: Arc<Mutex<Option<String>>>,
    token: Arc<Mutex<String>>,
    proxy_url: Arc<Mutex<String>>,
    send_client: Arc<Mutex<Option<reqwest::Client>>>,
    shutdown_tx: Arc<Mutex<Option<watch::Sender<bool>>>>,
    poll_handle: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl Default for TelegramChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl TelegramChannel {
    pub fn new() -> Self {
        Self::new_with_api_base(DEFAULT_TELEGRAM_API_BASE)
    }

    pub fn new_with_api_base(api_base: impl Into<String>) -> Self {
        Self {
            api_base: api_base.into().trim_end_matches('/').to_string(),
            online: Arc::new(AtomicBool::new(false)),
            bot_tg_id: Arc::new(Mutex::new(None)),
            bot_username: Arc::new(Mutex::new(None)),
            last_error: Arc::new(Mutex::new(None)),
            token: Arc::new(Mutex::new(String::new())),
            proxy_url: Arc::new(Mutex::new(String::new())),
            send_client: Arc::new(Mutex::new(None)),
            shutdown_tx: Arc::new(Mutex::new(None)),
            poll_handle: Arc::new(Mutex::new(None)),
        }
    }

    pub fn is_online(&self) -> bool {
        self.online.load(Ordering::Relaxed)
    }

    pub fn cached_bot_username(&self) -> Option<String> {
        self.bot_username.lock().unwrap().clone()
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().unwrap().clone()
    }

    /// 按单渠道配置启动 Telegram 长轮询协程（供 `ChannelManager` 调用）。
    pub async fn start_channel(
        &self,
        channel_cfg: BotChannelConfig,
        on_inbound: InboundCallback,
    ) -> Result<()> {
        self.stop().await;

        let clean_token = channel_cfg.secret.trim().to_string();
        if clean_token.is_empty() {
            let err_msg = "未配置 Telegram Bot Token".to_string();
            *self.last_error.lock().unwrap() = Some(err_msg.clone());
            bail!("{err_msg}");
        }
        let clean_proxy = match validate_proxy_url_format(&channel_cfg.proxy_url) {
            Ok(p) => p,
            Err(e) => {
                let err_msg = e.to_string();
                *self.last_error.lock().unwrap() = Some(err_msg.clone());
                bail!("{err_msg}");
            }
        };
        let poll_client = match build_telegram_http_client(
            &clean_proxy,
            Duration::from_secs(POLL_HTTP_TIMEOUT_SECS),
        ) {
            Ok(c) => c,
            Err(e) => {
                let err_msg = e.to_string();
                *self.last_error.lock().unwrap() = Some(err_msg.clone());
                bail!("{err_msg}");
            }
        };
        let send_client = match build_telegram_http_client(
            &clean_proxy,
            Duration::from_secs(SEND_HTTP_TIMEOUT_SECS),
        ) {
            Ok(c) => c,
            Err(e) => {
                let err_msg = e.to_string();
                *self.last_error.lock().unwrap() = Some(err_msg.clone());
                bail!("{err_msg}");
            }
        };

        *self.token.lock().unwrap() = clean_token.clone();
        *self.proxy_url.lock().unwrap() = clean_proxy;
        *self.send_client.lock().unwrap() = Some(send_client);
        *self.last_error.lock().unwrap() = None;
        let initial_username = normalize_telegram_username(&channel_cfg.bot_username);
        if !initial_username.is_empty() {
            *self.bot_username.lock().unwrap() = Some(initial_username);
        }

        let (tx, mut rx) = watch::channel(false);
        *self.shutdown_tx.lock().unwrap() = Some(tx);

        let api_base = self.api_base.clone();
        let online = self.online.clone();
        let bot_tg_id = self.bot_tg_id.clone();
        let bot_username = self.bot_username.clone();
        let last_error = self.last_error.clone();
        let channel_id = channel_cfg.id.clone();
        let channel_name = channel_cfg.name.clone();

        let handle = tokio::spawn(async move {
            let mut next_offset: i64 = 0;
            let mut backoff_secs: u64 = 2;
            let mut identity_verified = false;

            loop {
                if *rx.borrow() {
                    break;
                }

                // 1. 首次或掉线恢复时通过 getMe 校验身份并缓存 @username
                if !identity_verified {
                    let me_url = format!("{api_base}/bot{clean_token}/getMe");
                    let req_fut = poll_client.get(&me_url).send();
                    let resp_res = tokio::select! {
                        _ = rx.changed() => {
                            if *rx.borrow() { break; }
                            continue;
                        }
                        r = req_fut => r,
                    };

                    match resp_res {
                        Ok(resp) => {
                            let status = resp.status();
                            let body_res = tokio::select! {
                                _ = rx.changed() => {
                                    if *rx.borrow() { break; }
                                    continue;
                                }
                                b = resp.text() => b,
                            };
                            match body_res {
                                Ok(body) => {
                                    match serde_json::from_str::<TgApiResponse<TgUser>>(&body) {
                                        Ok(parsed) if status.is_success() && parsed.ok => {
                                            if let Some(me) = parsed.result {
                                                *bot_tg_id.lock().unwrap() = Some(me.id);
                                                let uname = me
                                                    .username
                                                    .map(|u| normalize_telegram_username(&u))
                                                    .filter(|u| !u.is_empty());
                                                *bot_username.lock().unwrap() = uname.clone();
                                                info!(
                                                    channel_id = %channel_id,
                                                    channel_name = %channel_name,
                                                    username = %uname.as_deref().unwrap_or(""),
                                                    "Telegram 渠道已连接，开始长轮询"
                                                );
                                            }
                                            online.store(true, Ordering::Relaxed);
                                            *last_error.lock().unwrap() = None;
                                            identity_verified = true;
                                            backoff_secs = 2;
                                        }
                                        Ok(parsed) => {
                                            let code = parsed.error_code.unwrap_or(status.as_u16() as i64);
                                            let desc = parsed
                                                .description
                                                .as_deref()
                                                .map(|d| redact_telegram_secret(d, &clean_token))
                                                .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
                                            let friendly = if code == 401 {
                                                "Bot Token 无效或已被撤销（401）".to_string()
                                            } else {
                                                format!("Telegram 认证失败（{code}）：{desc}")
                                            };
                                            online.store(false, Ordering::Relaxed);
                                            *last_error.lock().unwrap() = Some(friendly.clone());
                                            warn!(channel_id = %channel_id, error = %friendly, "Telegram getMe 失败");
                                            let wait = if code == 401 { 60 } else { backoff_secs };
                                            backoff_secs = (backoff_secs * 2).min(30);
                                            tokio::select! {
                                                _ = rx.changed() => { if *rx.borrow() { break; } }
                                                _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                                            }
                                            continue;
                                        }
                                        Err(_) => {
                                            let friendly = format!("Telegram 响应格式异常（HTTP {}）", status.as_u16());
                                            online.store(false, Ordering::Relaxed);
                                            *last_error.lock().unwrap() = Some(friendly.clone());
                                            warn!(channel_id = %channel_id, error = %friendly, "Telegram getMe 解析失败");
                                            let wait = backoff_secs;
                                            backoff_secs = (backoff_secs * 2).min(30);
                                            tokio::select! {
                                                _ = rx.changed() => { if *rx.borrow() { break; } }
                                                _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                                            }
                                            continue;
                                        }
                                    }
                                }
                                Err(e) => {
                                    let friendly = sanitize_reqwest_error(e, &clean_token);
                                    online.store(false, Ordering::Relaxed);
                                    *last_error.lock().unwrap() = Some(friendly.clone());
                                    warn!(channel_id = %channel_id, error = %friendly, "Telegram getMe 读取响应失败");
                                    let wait = backoff_secs;
                                    backoff_secs = (backoff_secs * 2).min(30);
                                    tokio::select! {
                                        _ = rx.changed() => { if *rx.borrow() { break; } }
                                        _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                                    }
                                    continue;
                                }
                            }
                        }
                        Err(e) => {
                            let friendly = sanitize_reqwest_error(e, &clean_token);
                            online.store(false, Ordering::Relaxed);
                            *last_error.lock().unwrap() = Some(friendly.clone());
                            warn!(channel_id = %channel_id, error = %friendly, "Telegram getMe 网络连接失败");
                            let wait = backoff_secs;
                            backoff_secs = (backoff_secs * 2).min(30);
                            tokio::select! {
                                _ = rx.changed() => { if *rx.borrow() { break; } }
                                _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                            }
                            continue;
                        }
                    }
                }

                // 2. 长轮询 getUpdates
                let updates_url = format!("{api_base}/bot{clean_token}/getUpdates");
                let mut payload = json!({
                    "timeout": POLL_TIMEOUT_SECS,
                    "allowed_updates": ["message"],
                });
                if next_offset > 0 {
                    payload["offset"] = json!(next_offset);
                }

                let poll_fut = poll_client.post(&updates_url).json(&payload).send();
                let resp_res = tokio::select! {
                    _ = rx.changed() => {
                        if *rx.borrow() { break; }
                        continue;
                    }
                    r = poll_fut => r,
                };

                match resp_res {
                    Ok(resp) => {
                        let status = resp.status();
                        let body_res = tokio::select! {
                            _ = rx.changed() => {
                                if *rx.borrow() { break; }
                                continue;
                            }
                            b = resp.text() => b,
                        };
                        match body_res {
                            Ok(body) => {
                                match serde_json::from_str::<TgApiResponse<Vec<TgUpdate>>>(&body) {
                                    Ok(parsed) if status.is_success() && parsed.ok => {
                                        online.store(true, Ordering::Relaxed);
                                        *last_error.lock().unwrap() = None;
                                        backoff_secs = 2;

                                        let cur_bot_id = *bot_tg_id.lock().unwrap();
                                        let cur_uname = bot_username.lock().unwrap().clone();
                                        for upd in parsed.result.unwrap_or_default() {
                                            next_offset = next_offset.max(upd.update_id + 1);
                                            if let Some(inbound) = parse_telegram_update(
                                                &upd,
                                                cur_bot_id,
                                                cur_uname.as_deref(),
                                                &channel_id,
                                            ) {
                                                on_inbound(inbound);
                                            }
                                        }
                                    }
                                    Ok(parsed) => {
                                        let code = parsed.error_code.unwrap_or(status.as_u16() as i64);
                                        let desc = parsed
                                            .description
                                            .as_deref()
                                            .map(|d| redact_telegram_secret(d, &clean_token))
                                            .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
                                        let friendly = if code == 409 {
                                            "检测到同一 Bot Token 在别处重复轮询或开启了 Webhook（409 Conflict）".to_string()
                                        } else if code == 401 {
                                            identity_verified = false;
                                            "Bot Token 无效或已被撤销（401）".to_string()
                                        } else {
                                            format!("Telegram 拉取消息失败（{code}）：{desc}")
                                        };
                                        online.store(false, Ordering::Relaxed);
                                        *last_error.lock().unwrap() = Some(friendly.clone());
                                        warn!(channel_id = %channel_id, error = %friendly, "Telegram getUpdates 返回错误");
                                        let wait = if code == 401 { 60 } else { backoff_secs };
                                        backoff_secs = (backoff_secs * 2).min(30);
                                        tokio::select! {
                                            _ = rx.changed() => { if *rx.borrow() { break; } }
                                            _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                                        }
                                    }
                                    Err(_) => {
                                        let friendly = format!("Telegram 轮询响应无法解析（HTTP {}）", status.as_u16());
                                        online.store(false, Ordering::Relaxed);
                                        *last_error.lock().unwrap() = Some(friendly.clone());
                                        warn!(channel_id = %channel_id, error = %friendly, "Telegram getUpdates 解析失败");
                                        let wait = backoff_secs;
                                        backoff_secs = (backoff_secs * 2).min(30);
                                        tokio::select! {
                                            _ = rx.changed() => { if *rx.borrow() { break; } }
                                            _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                let friendly = sanitize_reqwest_error(e, &clean_token);
                                online.store(false, Ordering::Relaxed);
                                *last_error.lock().unwrap() = Some(friendly.clone());
                                warn!(channel_id = %channel_id, error = %friendly, "Telegram getUpdates 读取异常");
                                let wait = backoff_secs;
                                backoff_secs = (backoff_secs * 2).min(30);
                                tokio::select! {
                                    _ = rx.changed() => { if *rx.borrow() { break; } }
                                    _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let friendly = sanitize_reqwest_error(e, &clean_token);
                        online.store(false, Ordering::Relaxed);
                        *last_error.lock().unwrap() = Some(friendly.clone());
                        warn!(channel_id = %channel_id, error = %friendly, "Telegram getUpdates 网络异常");
                        let wait = backoff_secs;
                        backoff_secs = (backoff_secs * 2).min(30);
                        tokio::select! {
                            _ = rx.changed() => { if *rx.borrow() { break; } }
                            _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                        }
                    }
                }
            }

            online.store(false, Ordering::Relaxed);
            info!(channel_id = %channel_id, "Telegram 长轮询协程已干净停止");
        });

        *self.poll_handle.lock().unwrap() = Some(handle);
        Ok(())
    }

    async fn send_text_checked(&self, chat_id: &str, text: &str) -> Result<()> {
        if chat_id.starts_with("sim_") {
            return Ok(());
        }
        let tg_chat_id = parse_telegram_chat_id(chat_id)?;
        let chunks = split_telegram_message(text, MAX_TELEGRAM_MESSAGE_UTF16);
        if chunks.is_empty() {
            return Ok(());
        }
        let token = self.token.lock().unwrap().clone();
        if token.is_empty() {
            bail!("Telegram 渠道未配置 Bot Token");
        }
        let client = self
            .send_client
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| anyhow!("Telegram 渠道尚未启动"))?;

        let url = format!("{}/bot{token}/sendMessage", self.api_base);
        for chunk in chunks {
            let payload = json!({
                "chat_id": tg_chat_id,
                "text": chunk,
            });
            let resp = client
                .post(&url)
                .json(&payload)
                .send()
                .await
                .map_err(|e| anyhow!("{}", sanitize_reqwest_error(e, &token)))?;
            let status = resp.status();
            let body = resp
                .text()
                .await
                .map_err(|e| anyhow!("{}", sanitize_reqwest_error(e, &token)))?;
            let parsed: TgApiResponse<Value> = serde_json::from_str(&body).map_err(|_| {
                anyhow!("Telegram sendMessage 响应格式异常（HTTP {}）", status.as_u16())
            })?;
            if !status.is_success() || !parsed.ok {
                let code = parsed.error_code.unwrap_or(status.as_u16() as i64);
                let desc = parsed
                    .description
                    .as_deref()
                    .map(|d| redact_telegram_secret(d, &token))
                    .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
                bail!("Telegram 发送消息失败（{code}）：{desc}");
            }
        }
        Ok(())
    }

    async fn send_photo_checked(
        &self,
        chat_id: &str,
        filename: &str,
        bytes: &[u8],
    ) -> Result<String> {
        let tg_chat_id = parse_telegram_chat_id(chat_id)?;
        let token = self.token.lock().unwrap().clone();
        if token.is_empty() {
            bail!("Telegram 渠道未配置 Bot Token");
        }
        let client = self
            .send_client
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| anyhow!("Telegram 渠道尚未启动"))?;

        let safe_name = if filename.trim().is_empty() {
            "image.png".to_string()
        } else {
            filename.trim().to_string()
        };
        let photo_part = Part::bytes(bytes.to_vec()).file_name(safe_name);
        let form = Form::new()
            .text("chat_id", tg_chat_id)
            .part("photo", photo_part);

        let url = format!("{}/bot{token}/sendPhoto", self.api_base);
        let resp = client
            .post(&url)
            .multipart(form)
            .send()
            .await
            .map_err(|e| anyhow!("{}", sanitize_reqwest_error(e, &token)))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| anyhow!("{}", sanitize_reqwest_error(e, &token)))?;
        let parsed: TgApiResponse<Value> = serde_json::from_str(&body).map_err(|_| {
            anyhow!("Telegram sendPhoto 响应格式异常（HTTP {}）", status.as_u16())
        })?;
        if !status.is_success() || !parsed.ok {
            let code = parsed.error_code.unwrap_or(status.as_u16() as i64);
            let desc = parsed
                .description
                .as_deref()
                .map(|d| redact_telegram_secret(d, &token))
                .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
            bail!("Telegram 发送图片失败（{code}）：{desc}");
        }

        let file_id = parsed
            .result
            .as_ref()
            .and_then(|r| r.get("photo"))
            .and_then(Value::as_array)
            .and_then(|arr| arr.last())
            .and_then(|p| p.get("file_id"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                parsed
                    .result
                    .as_ref()
                    .and_then(|r| r.get("message_id"))
                    .and_then(Value::as_i64)
                    .map(|mid| format!("tg_msg_{mid}"))
            })
            .unwrap_or_else(|| "tg_photo_ok".to_string());

        Ok(file_id)
    }
}

#[async_trait]
impl ChannelAdapter for TelegramChannel {
    fn kind(&self) -> ChannelKind {
        ChannelKind::Telegram
    }

    fn is_online(&self) -> bool {
        self.online.load(Ordering::Relaxed)
    }

    fn runtime_status(&self) -> ChannelRuntimeStatus {
        ChannelRuntimeStatus {
            online: self.is_online(),
            bot_username: self.cached_bot_username(),
            last_error: self.last_error(),
        }
    }

    async fn start_bot(&self, bot: BotProfile, on_inbound: InboundCallback) -> Result<()> {
        let ch_cfg = bot
            .channels
            .iter()
            .find(|c| c.channel == ChannelKind::Telegram && c.enabled)
            .or_else(|| bot.channels.iter().find(|c| c.channel == ChannelKind::Telegram))
            .cloned()
            .unwrap_or(BotChannelConfig {
                id: "ch_telegram".into(),
                name: bot.name.clone(),
                channel: ChannelKind::Telegram,
                enabled: bot.enabled,
                app_id: bot.app_id.clone(),
                secret: bot.secret.clone(),
                proxy_url: String::new(),
                bot_username: String::new(),
                default_permission_group_id: wecom_core::GUEST_GROUP_ID.into(),
                window_configs: Vec::new(),
            });
        self.start_channel(ch_cfg, on_inbound).await
    }

    async fn stop(&self) {
        if let Some(tx) = self.shutdown_tx.lock().unwrap().take() {
            let _ = tx.send(true);
        }
        let handle = self.poll_handle.lock().unwrap().take();
        if let Some(h) = handle {
            let abort = h.abort_handle();
            if tokio::time::timeout(Duration::from_secs(2), h)
                .await
                .is_err()
            {
                abort.abort();
                warn!("Telegram 长轮询停止等待超时，已强制中止后台任务");
            }
        }
        self.online.store(false, Ordering::Relaxed);
    }

    async fn send_reply(
        &self,
        _session_key: &str,
        _chat_type: ChatType,
        chat_id: &str,
        text: &str,
    ) -> bool {
        match self.send_text_checked(chat_id, text).await {
            Ok(()) => true,
            Err(e) => {
                warn!(chat_id = %chat_id, error = %e, "Telegram 回复发送失败");
                false
            }
        }
    }

    fn send_proactive(&self, chat_id: &str, text: &str) -> bool {
        if chat_id.starts_with("sim_") {
            return false;
        }
        let token = self.token.lock().unwrap().clone();
        let client_opt = self.send_client.lock().unwrap().clone();
        let Ok(tg_chat_id) = parse_telegram_chat_id(chat_id) else {
            return false;
        };
        let chunks = split_telegram_message(text, MAX_TELEGRAM_MESSAGE_UTF16);
        let Some(client) = client_opt else {
            return false;
        };
        if token.is_empty() || chunks.is_empty() {
            return false;
        }
        let api_base = self.api_base.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let url = format!("{api_base}/bot{token}/sendMessage");
                for chunk in chunks {
                    let payload = json!({ "chat_id": tg_chat_id, "text": chunk });
                    if let Err(e) = client.post(&url).json(&payload).send().await {
                        warn!(error = %sanitize_reqwest_error(e, &token), "Telegram 主动推送失败");
                        break;
                    }
                }
            });
            true
        } else {
            false
        }
    }

    async fn send_proactive_async(&self, chat_id: &str, text: &str) -> bool {
        match self.send_text_checked(chat_id, text).await {
            Ok(()) => true,
            Err(e) => {
                warn!(chat_id = %chat_id, error = %e, "Telegram 主动消息发送失败");
                false
            }
        }
    }

    async fn send_proactive_checked(&self, chat_id: &str, text: &str) -> Result<()> {
        self.send_text_checked(chat_id, text).await
    }

    async fn send_image(
        &self,
        _session_key: &str,
        _chat_type: ChatType,
        chat_id: &str,
        filename: &str,
        bytes: &[u8],
    ) -> Result<String> {
        self.send_photo_checked(chat_id, filename, bytes).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn split_telegram_message_respects_4096_utf16_limit_and_multibyte_chars() {
        let short = "你好 Telegram 🚀";
        assert_eq!(split_telegram_message(short, 4096), vec![short.to_string()]);
        assert!(split_telegram_message("   \n ", 4096).is_empty());

        // 含中文与 emoji（UTF-16 双代理对）的超长文本，按段落与行边界安全切分
        let para = "这是一段用于测试分段能力的中文内容 🚀✨。\n".repeat(260);
        let parts = split_telegram_message(&para, 4096);
        assert!(parts.len() >= 2);
        for part in &parts {
            assert!(part.encode_utf16().count() <= 4096);
            assert!(!part.is_empty());
        }

        // 无换行纯 emoji 串也不会在 surrogate/char 边界 panic
        let emojis = "🤖".repeat(2500); // 5000 UTF-16 code units
        let emoji_parts = split_telegram_message(&emojis, 4096);
        assert_eq!(emoji_parts.len(), 2);
        assert_eq!(emoji_parts[0].encode_utf16().count(), 4096);
        assert_eq!(emoji_parts[1].encode_utf16().count(), 904);
    }

    #[test]
    fn approvals_exclude_telegram_forwards_replies_and_edits() {
        for key in [
            "none",
            "forward_origin",
            "forward_from",
            "reply_to_message",
            "via_bot",
            "edit_date",
        ] {
            let mut raw = json!({"update_id":1,"message":{"message_id":10,"date":1700000000,"from":{"id":42,"is_bot":false,"first_name":"test"},"chat":{"id":42,"type":"private"},"text":"批准 #1"}});
            if key != "none" {
                raw["message"][key] = json!({})
            }
            let msg =
                parse_telegram_update(&serde_json::from_value(raw).unwrap(), None, None, "tg")
                    .unwrap();
            assert_eq!(msg.direct_sent_ms, (key == "none").then_some(1700000000000));
        }
    }

    #[test]
    fn parse_telegram_update_handles_dm_group_mentions_and_filters_bots() {
        // 1. 私聊解析
        let dm_json = json!({
            "update_id": 1001,
            "message": {
                "message_id": 42,
                "from": {
                    "id": 987654321,
                    "is_bot": false,
                    "first_name": "Mafty",
                    "last_name": "Li",
                    "username": "mafty_dev"
                },
                "chat": {
                    "id": 987654321,
                    "type": "private"
                },
                "text": "帮我看看今天任务"
            }
        });
        let dm_upd: TgUpdate = serde_json::from_value(dm_json).unwrap();
        let dm_msg = parse_telegram_update(&dm_upd, Some(777), Some("haro_bot"), "ch_tg_1").unwrap();
        assert_eq!(dm_msg.channel, "telegram");
        assert_eq!(dm_msg.chat_type, ChatType::Dm);
        assert_eq!(dm_msg.chat_id, "tg_987654321");
        assert_eq!(dm_msg.sender_id, "tg_987654321");
        assert_eq!(dm_msg.sender_name, "Mafty Li (@mafty_dev)");
        assert_eq!(dm_msg.chat_display_name.as_deref(), Some("Mafty Li (@mafty_dev)"));
        assert!(dm_msg.is_mentioned);
        assert_eq!(dm_msg.msg_uid, "tg:ch_tg_1:987654321:42");

        // 2. 群聊被 @bot_username（含前面 emoji 测试 UTF-16 offset！）
        let grp_at_json = json!({
            "update_id": 1002,
            "message": {
                "message_id": 43,
                "from": { "id": 111, "is_bot": false, "first_name": "Alice" },
                "chat": { "id": -1001234567890i64, "type": "supergroup", "title": "研发联调群" },
                "text": "🚀 @Haro_Bot 查一下日志",
                "entities": [
                    { "type": "mention", "offset": 3, "length": 9 }
                ]
            }
        });
        let grp_upd: TgUpdate = serde_json::from_value(grp_at_json).unwrap();
        let grp_msg = parse_telegram_update(&grp_upd, Some(777), Some("haro_bot"), "ch_tg_1").unwrap();
        assert_eq!(grp_msg.chat_type, ChatType::Group);
        assert_eq!(grp_msg.chat_id, "tg_-1001234567890");
        assert_eq!(grp_msg.chat_display_name.as_deref(), Some("研发联调群"));
        assert!(grp_msg.is_mentioned);

        // 3. 群聊未 @ 且未回复机器人 -> is_mentioned = false
        let grp_plain_json = json!({
            "update_id": 1003,
            "message": {
                "message_id": 44,
                "from": { "id": 111, "is_bot": false, "first_name": "Alice" },
                "chat": { "id": -1001234567890i64, "type": "group", "title": "研发联调群" },
                "text": "大家中午吃什么 @haro_bot_other"
            }
        });
        let grp_plain: TgUpdate = serde_json::from_value(grp_plain_json).unwrap();
        let grp_plain_msg =
            parse_telegram_update(&grp_plain, Some(777), Some("haro_bot"), "ch_tg_1").unwrap();
        assert!(!grp_plain_msg.is_mentioned);

        // 4. 群聊直接回复机器人消息 -> is_mentioned = true
        let grp_reply_json = json!({
            "update_id": 1004,
            "message": {
                "message_id": 45,
                "from": { "id": 111, "is_bot": false, "first_name": "Alice" },
                "chat": { "id": -1001234567890i64, "type": "supergroup", "title": "研发联调群" },
                "text": "再详细解释一下第二点",
                "reply_to_message": {
                    "from": { "id": 777, "is_bot": true, "first_name": "Haro", "username": "haro_bot" }
                }
            }
        });
        let grp_reply: TgUpdate = serde_json::from_value(grp_reply_json).unwrap();
        let grp_reply_msg =
            parse_telegram_update(&grp_reply, Some(777), Some("haro_bot"), "ch_tg_1").unwrap();
        assert!(grp_reply_msg.is_mentioned);

        // 5. 机器人自己发的消息必须过滤防止死循环
        let bot_self_json = json!({
            "update_id": 1005,
            "message": {
                "message_id": 46,
                "from": { "id": 777, "is_bot": true, "first_name": "Haro" },
                "chat": { "id": 987654321, "type": "private" },
                "text": "自言自语"
            }
        });
        let bot_upd: TgUpdate = serde_json::from_value(bot_self_json).unwrap();
        assert!(parse_telegram_update(&bot_upd, Some(777), Some("haro_bot"), "ch_tg_1").is_none());
    }

    #[test]
    fn redaction_strips_bot_token_and_proxy_passwords() {
        let token = "7123456789:AAHSecretTokenXYZ_123456";
        let raw = format!(
            "error sending request for url (https://api.telegram.org/bot{token}/getUpdates) via http://alice:superpass@127.0.0.1:7890"
        );
        let clean = redact_telegram_secret(&raw, token);
        assert!(!clean.contains(token));
        assert!(!clean.contains("AAHSecretTokenXYZ"));
        assert!(!clean.contains("superpass"));
        assert!(clean.contains("<REDACTED_TOKEN>"));
        assert!(clean.contains("http://***@127.0.0.1:7890"));
    }

    async fn spawn_mock_tg_server(
        handler: impl Fn(String, String) -> (u16, String) + Send + Sync + 'static,
    ) -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let h = handler.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 65536];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let first_line = req.lines().next().unwrap_or("").to_string();
                    let path = first_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();
                    let body = req
                        .split_once("\r\n\r\n")
                        .map(|(_, b)| b.to_string())
                        .unwrap_or_default();
                    let (status, resp_body) = h(path, body);
                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn verify_and_polling_and_send_photo_work_against_mock_telegram_api() {
        let token = "123456:TEST_TOKEN_SECRET_9999";
        let sent_messages: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sent_photos: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let poll_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let sm = sent_messages.clone();
        let sp = sent_photos.clone();
        let pc = poll_count.clone();

        let (base_url, server_handle) = spawn_mock_tg_server(move |path, body| {
            if path.ends_with("/getMe") {
                return (
                    200,
                    json!({
                        "ok": true,
                        "result": {
                            "id": 777001,
                            "is_bot": true,
                            "first_name": "Haro TG",
                            "username": "haro_test_bot"
                        }
                    })
                    .to_string(),
                );
            }
            if path.ends_with("/getUpdates") {
                let n = pc.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    return (
                        200,
                        json!({
                            "ok": true,
                            "result": [{
                                "update_id": 500,
                                "message": {
                                    "message_id": 10,
                                    "from": { "id": 4242, "is_bot": false, "first_name": "Bob", "username": "bob_tg" },
                                    "chat": { "id": 4242, "type": "private" },
                                    "text": "hello from telegram"
                                }
                            }]
                        })
                        .to_string(),
                    );
                }
                return (200, json!({"ok": true, "result": []}).to_string());
            }
            if path.ends_with("/sendMessage") {
                sm.lock().unwrap().push(body);
                return (200, json!({"ok": true, "result": {"message_id": 88}}).to_string());
            }
            if path.ends_with("/sendPhoto") {
                sp.lock().unwrap().push(body);
                return (
                    200,
                    json!({
                        "ok": true,
                        "result": {
                            "message_id": 89,
                            "photo": [{"file_id": "AgACAgIAAxkBA_test_file_id"}]
                        }
                    })
                    .to_string(),
                );
            }
            (404, json!({"ok": false, "description": "not found"}).to_string())
        })
        .await;

        // 1. 校验 getMe
        let me = verify_telegram_bot_token(token, "", Some(&base_url))
            .await
            .unwrap();
        assert_eq!(me.id, 777001);
        assert_eq!(me.username.as_deref(), Some("haro_test_bot"));

        // 2. 启动长轮询并接收消息
        let ch = TelegramChannel::new_with_api_base(&base_url);
        let received: Arc<Mutex<Vec<InboundMessage>>> = Arc::new(Mutex::new(Vec::new()));
        let rx_clone = received.clone();
        let cfg = BotChannelConfig {
            id: "ch_tg_mock".into(),
            name: "Telegram 测试".into(),
            channel: ChannelKind::Telegram,
            enabled: true,
            app_id: String::new(),
            secret: token.into(),
            proxy_url: String::new(),
            bot_username: String::new(),
            default_permission_group_id: wecom_core::GUEST_GROUP_ID.into(),
            window_configs: Vec::new(),
        };
        ch.start_channel(
            cfg,
            Arc::new(move |msg| {
                rx_clone.lock().unwrap().push(msg);
            }),
        )
        .await
        .unwrap();

        for _ in 0..40 {
            if !received.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(ch.is_online());
        assert_eq!(ch.cached_bot_username().as_deref(), Some("haro_test_bot"));
        {
            let got = received.lock().unwrap();
            assert_eq!(got.len(), 1);
            assert_eq!(got[0].chat_id, "tg_4242");
            assert_eq!(got[0].content, "hello from telegram");
        }

        // 3. 发送文本回复与图片
        assert!(
            ch.send_reply("dm:tg_4242", ChatType::Dm, "tg_4242", "收到啦")
                .await
        );
        assert_eq!(sent_messages.lock().unwrap().len(), 1);
        assert!(sent_messages.lock().unwrap()[0].contains("\"chat_id\":\"4242\""));

        let file_id = ch
            .send_image("dm:tg_4242", ChatType::Dm, "tg_4242", "shot.png", b"\x89PNGtest")
            .await
            .unwrap();
        assert_eq!(file_id, "AgACAgIAAxkBA_test_file_id");
        assert_eq!(sent_photos.lock().unwrap().len(), 1);

        // 4. 优雅停止
        ch.stop().await;
        assert!(!ch.is_online());
        server_handle.abort();
    }
}
