//! Slack Socket Mode and Web API. Thread targets are persisted in the session ID.
use crate::{HistoryMessage, InboundCallback, overseas::*, socket_channel::Runtime};
use anyhow::{Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use haro_core::{BotChannelConfig, ChatType, InboundMessage, IncomingAttachment, MessageQuote};
use serde_json::{Value, json};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

const API: &str = "https://slack.com/api";
fn strv<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
pub fn target(raw: &str) -> Result<(&str, Option<&str>)> {
    let raw = raw.strip_prefix("slack_").unwrap_or(raw);
    let (channel, thread) = raw
        .split_once('~')
        .map(|(a, b)| (a, Some(b)))
        .unwrap_or((raw, None));
    if channel.len() < 2
        || channel.len() > 32
        || !matches!(channel.as_bytes()[0], b'C' | b'D' | b'G')
        || !channel.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        bail!("Slack 频道 ID 无效 / Invalid conversation ID");
    }
    if let Some(ts) = thread
        && !valid_ts(ts)
    {
        bail!("Slack Thread 时间戳无效 / Invalid thread timestamp");
    }
    Ok((channel, thread))
}
fn valid_ts(ts: &str) -> bool {
    ts.split_once('.').is_some_and(|(a, b)| {
        !a.is_empty()
            && !b.is_empty()
            && a.len() <= 16
            && b.len() <= 10
            && a.bytes().chain(b.bytes()).all(|c| c.is_ascii_digit())
    })
}
async fn api_at(
    http: &reqwest::Client,
    token: &str,
    method: &str,
    body: Value,
    base: &str,
) -> Result<Value> {
    request_json("Slack", || {
        http.post(format!("{base}/{method}"))
            .bearer_auth(token)
            .json(&body)
    })
    .await
}
async fn form_api(
    http: &reqwest::Client,
    token: &str,
    method: &str,
    body: &[(&str, String)],
) -> Result<Value> {
    form_api_at(http, token, method, body, API).await
}
async fn form_api_at(
    http: &reqwest::Client,
    token: &str,
    method: &str,
    body: &[(&str, String)],
    base: &str,
) -> Result<Value> {
    request_json("Slack", || {
        http.post(format!("{base}/{method}"))
            .bearer_auth(token)
            .form(body)
    })
    .await
}
pub async fn verify(token: &str, app_token: &str, proxy: &str) -> Result<Value> {
    if !token.starts_with("xoxb-") || !app_token.starts_with("xapp-") {
        bail!("Slack 需要 xoxb- Bot Token 和 xapp- App-Level Token");
    }
    let http = http_client(proxy, Duration::from_secs(15))?;
    let me = form_api(&http, token, "auth.test", &[]).await?;
    let link = form_api(&http, app_token, "apps.connections.open", &[]).await?;
    trusted_url(strv(&link, "url"), &["slack.com"], true)?;
    Ok(
        json!({"id":me["user_id"],"username":me["user"],"team":me["team"],"warning":"Token 与 Socket Mode 校验通过；请确认事件订阅、Scopes 并邀请机器人入频道"}),
    )
}

pub fn clean_mrkdwn(text: &str, bot: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let Some(end) = rest.find('>') else {
            break;
        };
        let inner = &rest[1..end];
        if let Some(user) = inner.strip_prefix('@') {
            if user != bot {
                out.push('@');
                out.push_str(user);
            }
        } else if let Some((url, label)) = inner.split_once('|') {
            if url.starts_with("http://") || url.starts_with("https://") {
                out.push_str(&format!("[{label}]({url})"));
            } else {
                out.push_str(label);
            }
        } else if inner.starts_with("http://") || inner.starts_with("https://") {
            out.push_str(inner);
        } else {
            out.push_str(inner.trim_start_matches(['!', '#']));
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .trim()
        .into()
}
fn extract_node(
    v: &Value,
    bot: &str,
    out: &mut Vec<String>,
    files: &mut Vec<IncomingAttachment>,
    depth: usize,
) {
    if depth > 12 {
        return;
    }
    if let Some(a) = v.as_array() {
        for n in a.iter().take(100) {
            extract_node(n, bot, out, files, depth + 1);
        }
        return;
    }
    if !v.is_object() {
        return;
    }
    match strv(v, "type") {
        "user" => {
            let id = strv(v, "user_id");
            if id != bot {
                out.push(format!("@{id}"));
            }
        }
        "link" => {
            let url = strv(v, "url");
            let title = v["text"].as_str().unwrap_or(url);
            out.push(format!("[{title}]({url})"));
        }
        "emoji" => out.push(format!(":{}:", strv(v, "name"))),
        "image" => {
            files.push(IncomingAttachment {
                url: strv(v, "image_url").into(),
                name: strv(v, "alt_text").into(),
                kind: "image".into(),
                ..Default::default()
            });
        }
        _ => {}
    }
    if strv(v, "type") != "link" {
        if let Some(t) = v["text"].as_str() {
            out.push(clean_mrkdwn(t, bot));
        } else if v["text"].is_object() {
            extract_node(&v["text"], bot, out, files, depth + 1);
        }
    }
    for k in ["title", "pretext", "fallback"] {
        if let Some(t) = v[k].as_str() {
            out.push(clean_mrkdwn(t, bot));
        }
    }
    for k in ["elements", "fields", "blocks", "attachments", "accessory"] {
        extract_node(&v[k], bot, out, files, depth + 1);
    }
    for k in ["image_url", "thumb_url"] {
        let url = strv(v, k);
        if !url.is_empty() && !files.iter().any(|f| f.url == url) {
            files.push(IncomingAttachment {
                url: url.into(),
                name: "attachment-image".into(),
                kind: "image".into(),
                ..Default::default()
            });
        }
    }
}
pub fn parse_event(
    v: &Value,
    bot: &str,
    channel_id: &str,
    history: bool,
) -> Option<InboundMessage> {
    if !matches!(strv(v, "type"), "message" | "app_mention" | "") {
        return None;
    }
    let subtype = strv(v, "subtype");
    if !matches!(
        subtype,
        "" | "file_share" | "thread_broadcast" | "bot_message"
    ) {
        return None;
    }
    if !history && (v.get("bot_id").is_some() || strv(v, "user") == bot || subtype == "bot_message")
    {
        return None;
    }
    let (channel, _) = target(strv(v, "channel")).ok()?;
    let ts = strv(v, "ts");
    if !valid_ts(ts) {
        return None;
    }
    // Slack adds thread_ts == ts to a parent once replies exist. It remains a
    // channel message; only actual replies are routed to a Thread here.
    let thread = v["thread_ts"].as_str().filter(|t| valid_ts(t) && *t != ts);
    let mut text = clean_mrkdwn(strv(v, "text"), bot);
    let mut attachments = Vec::new();
    let mut rich = Vec::new();
    extract_node(&v["blocks"], bot, &mut rich, &mut attachments, 0);
    if text.is_empty() {
        text = rich.join(" ");
    }
    rich.clear();
    extract_node(&v["attachments"], bot, &mut rich, &mut attachments, 0);
    for part in rich {
        if !part.is_empty() && !text.contains(&part) {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&part);
        }
    }
    for f in v["files"].as_array().into_iter().flatten() {
        let mime = strv(f, "mimetype");
        let kind = if mime.starts_with("image/") {
            "image"
        } else if mime.starts_with("audio/") {
            "audio"
        } else if mime.starts_with("video/") {
            "video"
        } else {
            "file"
        };
        attachments.push(IncomingAttachment {
            url: f["url_private_download"]
                .as_str()
                .or_else(|| f["url_private"].as_str())
                .unwrap_or("")
                .into(),
            file_id: strv(f, "id").into(),
            name: f["name"].as_str().unwrap_or(strv(f, "title")).into(),
            kind: kind.into(),
            ..Default::default()
        });
    }
    if text.is_empty() && !attachments.is_empty() {
        text = "【附件 / Attachment】".into();
    }
    if text.is_empty() {
        return None;
    }
    let quote = thread.map(|ts| MessageQuote {
        sender: String::new(),
        text: v
            .pointer("/root/text")
            .and_then(Value::as_str)
            .map(|s| clean_mrkdwn(s, bot))
            .unwrap_or_else(|| format!("Thread {ts}")),
    });
    Some(InboundMessage {
        images: vec![],
        attachments,
        quote,
        direct_sent_ms: None,
        msg_uid: format!("slack:{channel_id}:{channel}:{ts}"),
        channel: "slack".into(),
        bot_id: None,
        channel_id: Some(channel_id.into()),
        chat_type: if strv(v, "channel_type") == "im" || channel.starts_with('D') {
            ChatType::Dm
        } else {
            ChatType::Group
        },
        chat_id: format!(
            "slack_{channel}{}",
            thread.map(|t| format!("~{t}")).unwrap_or_default()
        ),
        sender_id: format!("slack_{}", strv(v, "user")),
        sender_name: v
            .pointer("/user_profile/display_name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(strv(v, "user"))
            .into(),
        content: text,
        is_mentioned: strv(v, "type") == "app_mention"
            || strv(v, "text").contains(&format!("<@{bot}>")),
        explicit_trust_tier: None,
        chat_display_name: None,
    })
}

pub async fn connection(
    cfg: &BotChannelConfig,
    http: &reqwest::Client,
    status: &Runtime,
    cb: &InboundCallback,
) -> Result<()> {
    let me = form_api(http, &cfg.secret, "auth.test", &[]).await?;
    let bot = strv(&me, "user_id");
    let link = form_api(http, &cfg.app_id, "apps.connections.open", &[]).await?;
    let ws = websocket(http, strv(&link, "url"), &["slack.com"]).await?;
    run_socket(ws, cfg, bot, strv(&me, "user"), status, cb).await
}
async fn run_socket(
    mut ws: tokio_tungstenite::WebSocketStream<reqwest::Upgraded>,
    cfg: &BotChannelConfig,
    bot: &str,
    name: &str,
    status: &Runtime,
    cb: &InboundCallback,
) -> Result<()> {
    loop {
        // Ping/Pong frames also prove liveness: quiet channels must stay connected.
        let frame = tokio::time::timeout(Duration::from_secs(90), ws.next())
            .await
            .map_err(|_| anyhow!("Slack 长连接无响应，正在重连 / Socket idle timeout"))?
            .ok_or_else(|| anyhow!("Slack 连接结束 / Socket closed"))?
            .map_err(|_| anyhow!("Slack 连接中断 / Socket interrupted"))?;
        let v: Value = match frame {
            Message::Text(t) => {
                serde_json::from_str(&t).map_err(|_| anyhow!("Slack 消息格式异常"))?
            }
            Message::Ping(p) => {
                ws.send(Message::Pong(p))
                    .await
                    .map_err(|_| anyhow!("Slack Pong 失败"))?;
                continue;
            }
            Message::Close(_) => bail!("Slack 连接关闭，正在重连 / Socket closed"),
            _ => continue,
        };
        if let Some(id) = v["envelope_id"].as_str() {
            // ACK before parsing/downloading: Slack's short ACK deadline must not depend on AI or media.
            ws.send(Message::Text(json!({"envelope_id":id}).to_string().into()))
                .await
                .map_err(|_| anyhow!("Slack ACK 失败"))?;
        }
        match strv(&v, "type") {
            "hello" => {
                let mut s = status.lock().unwrap();
                s.online = true;
                s.last_error = None;
                s.bot_username = Some(name.into());
            }
            "disconnect" => bail!("Slack 请求刷新连接 / Socket refresh requested"),
            "events_api" => {
                if let Some(msg) = parse_event(&v["payload"]["event"], bot, &cfg.id, false) {
                    cb(msg);
                }
            }
            _ => {}
        }
    }
}
pub async fn send_text(
    http: &reqwest::Client,
    cfg: &BotChannelConfig,
    chat: &str,
    text: &str,
) -> Result<()> {
    send_text_at(http, cfg, chat, text, API).await
}
async fn send_text_at(
    http: &reqwest::Client,
    cfg: &BotChannelConfig,
    chat: &str,
    text: &str,
    base: &str,
) -> Result<()> {
    let (channel, thread) = target(chat)?;
    for chunk in checked_chunks(&slack_mrkdwn(text), 3500)? {
        let mut body = json!({"channel":channel,"text":chunk,"mrkdwn":true,"unfurl_links":false,"unfurl_media":false,"client_msg_id":uuid::Uuid::new_v4().to_string()});
        if let Some(ts) = thread {
            body["thread_ts"] = json!(ts);
        }
        api_at(http, &cfg.secret, "chat.postMessage", body, base).await?;
    }
    Ok(())
}
pub async fn send_image(
    http: &reqwest::Client,
    cfg: &BotChannelConfig,
    chat: &str,
    name: &str,
    bytes: &[u8],
) -> Result<String> {
    target(chat)?;
    let ticket = form_api(
        http,
        &cfg.secret,
        "files.getUploadURLExternal",
        &[
            ("filename", name.to_string()),
            ("length", bytes.len().to_string()),
        ],
    )
    .await?;
    let upload = trusted_url(strv(&ticket, "upload_url"), &["files.slack.com"], false)?;
    complete_upload(http, cfg, chat, name, bytes, (&ticket, upload), API).await
}
async fn complete_upload(
    http: &reqwest::Client,
    cfg: &BotChannelConfig,
    chat: &str,
    name: &str,
    bytes: &[u8],
    ticket: (&Value, reqwest::Url),
    base: &str,
) -> Result<String> {
    let (channel, thread) = target(chat)?;
    let (ticket, upload) = ticket;
    // Upload URL is already signed: never attach Bot or App Token to this request.
    upload_bytes(|| {
        http.post(upload.clone())
            .header("Content-Type", "application/octet-stream")
            .body(bytes.to_vec())
    })
    .await?;
    let id = strv(ticket, "file_id");
    if id.is_empty() {
        bail!("Slack 上传响应缺少 file_id");
    }
    let mut body = json!({"files":[{"id":id,"title":name}],"channel_id":channel});
    if let Some(ts) = thread {
        body["thread_ts"] = json!(ts);
    }
    api_at(
        http,
        &cfg.secret,
        "files.completeUploadExternal",
        body,
        base,
    )
    .await?;
    Ok(id.into())
}
pub async fn history(
    http: &reqwest::Client,
    cfg: &BotChannelConfig,
    chat: &str,
    limit: usize,
) -> Result<Vec<HistoryMessage>> {
    Ok(history_page(http, cfg, chat, limit, None).await?.messages)
}
pub async fn history_page(
    http: &reqwest::Client,
    cfg: &BotChannelConfig,
    chat: &str,
    limit: usize,
    cursor: Option<&str>,
) -> Result<crate::HistoryPage> {
    history_page_at(http, cfg, chat, limit, cursor, API).await
}
async fn history_page_at(
    http: &reqwest::Client,
    cfg: &BotChannelConfig,
    chat: &str,
    limit: usize,
    cursor: Option<&str>,
    base: &str,
) -> Result<crate::HistoryPage> {
    let (channel, thread) = target(chat)?;
    let me = form_api_at(http, &cfg.secret, "auth.test", &[], base).await?;
    let count = limit.clamp(1, 15);
    let mut args = vec![
        ("channel", channel.to_string()),
        ("limit", count.to_string()),
    ];
    if let Some(ts) = thread {
        args.push(("ts", ts.into()));
    }
    if let Some(cursor) = cursor.filter(|s| !s.is_empty() && s.len() < 4096) {
        args.push(("cursor", cursor.into()));
    }
    let method = if thread.is_some() {
        "conversations.replies"
    } else {
        "conversations.history"
    };
    let value = request_json("Slack", || {
        http.get(format!("{base}/{method}"))
            .bearer_auth(&cfg.secret)
            .query(&args)
    })
    .await?;
    let mut rows = Vec::new();
    for item in value["messages"].as_array().into_iter().flatten() {
        let mut item = item.clone();
        item["channel"] = json!(channel);
        if let Some(ts) = thread {
            item["thread_ts"] = json!(ts);
        }
        if let Some(mut message) = parse_event(&item, strv(&me, "user_id"), &cfg.id, true) {
            if thread.is_some_and(|ts| strv(&item, "ts") == ts) {
                // The same parent can already exist in the channel. Preserve
                // that row and give its Thread context copy a stable identity.
                message.chat_id = chat.to_owned();
                message.msg_uid.push_str(":thread-root");
            }
            let time = strv(&item, "ts")
                .parse::<f64>()
                .map(|n| (n * 1000.0) as i64)
                .unwrap_or(0);
            rows.push(HistoryMessage {
                outgoing: strv(&item, "user") == strv(&me, "user_id"),
                message,
                created_at: time,
            });
        }
    }
    rows.sort_by_key(|r| r.created_at);
    Ok(crate::HistoryPage {
        messages: rows,
        next_cursor: value
            .pointer("/response_metadata/next_cursor")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn external_upload_uses_three_steps_without_leaking_bearer_to_signed_url() {
        use axum::{
            Json, Router,
            body::to_bytes,
            extract::{Request, State},
            response::IntoResponse,
            routing::any,
        };
        use std::sync::{Arc, Mutex};
        type Calls = Arc<Mutex<Vec<(String, Option<String>, Vec<u8>)>>>;
        let calls: Calls = Arc::default();
        let app=Router::new().route("/{*path}",any(|State(c):State<Calls>,req:Request|async move{
            let path=req.uri().to_string();let auth=req.headers().get("authorization").map(|v|v.to_str().unwrap().to_string());let body=to_bytes(req.into_body(),1<<20).await.unwrap().to_vec();
            c.lock().unwrap().push((path.clone(),auth,body));
            if path=="/upload" {return "uploaded".into_response();}
            Json(if path=="/files.getUploadURLExternal"{json!({"ok":true,"file_id":"F1","upload_url":"https://files.slack.com/upload/test"})}else{json!({"ok":true,"files":[{"id":"F1"}]})}).into_response()
        })).with_state(calls.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let cfg: BotChannelConfig = serde_json::from_value(
            json!({"id":"sl","name":"test","channel":"slack","enabled":true,"secret":"xoxb-test"}),
        )
        .unwrap();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let ticket = form_api_at(
            &http,
            &cfg.secret,
            "files.getUploadURLExternal",
            &[("filename", "image.png".into()), ("length", "3".into())],
            &base,
        )
        .await
        .unwrap();
        assert!(trusted_url(strv(&ticket, "upload_url"), &["files.slack.com"], false).is_ok());
        assert_eq!(
            complete_upload(
                &http,
                &cfg,
                "slack_C1~10.001",
                "image.png",
                b"png",
                (&ticket, format!("{base}/upload").parse().unwrap()),
                &base
            )
            .await
            .unwrap(),
            "F1"
        );
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert!(String::from_utf8_lossy(&calls[0].2).contains("length=3"));
        assert_eq!(calls[1].1, None);
        assert_eq!(calls[1].2, b"png");
        assert_eq!(calls[2].1.as_deref(), Some("Bearer xoxb-test"));
        let done: Value = serde_json::from_slice(&calls[2].2).unwrap();
        assert_eq!(done["files"][0]["id"], "F1");
        assert_eq!(done["thread_ts"], "10.001");
        assert_eq!(done["channel_id"], "C1");
        server.abort();
    }
    #[tokio::test]
    async fn sends_mrkdwn_into_original_thread_and_paginates_history() {
        use axum::{
            Json, Router,
            body::to_bytes,
            extract::{Request, State},
            routing::any,
        };
        use std::sync::{Arc, Mutex};
        type Calls = Arc<Mutex<Vec<(String, String)>>>;
        let calls: Calls = Arc::default();
        let app=Router::new().route("/{*path}",any(|State(c):State<Calls>,req:Request|async move{
            let path=req.uri().to_string();assert_eq!(req.headers()["authorization"],"Bearer xoxb-test");let body=to_bytes(req.into_body(),1<<20).await.unwrap();c.lock().unwrap().push((path.clone(),String::from_utf8_lossy(&body).into()));
            Json(if path=="/auth.test"{json!({"ok":true,"user_id":"BOT"})}else if path.starts_with("/conversations.replies"){json!({"ok":true,"messages":[{"user":"U1","ts":"10.001","thread_ts":"10.001","text":"parent plan"},{"user":"U1","ts":"11.001","text":"past"}],"response_metadata":{"next_cursor":"next-page"}})}else{json!({"ok":true,"ts":"10.001"})})
        })).with_state(calls.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let cfg: BotChannelConfig = serde_json::from_value(
            json!({"id":"sl","name":"test","channel":"slack","enabled":true,"secret":"xoxb-test"}),
        )
        .unwrap();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        send_text_at(
            &http,
            &cfg,
            "slack_C1~10.001",
            &format!(
                "**hello** [docs](https://example.org)\n{}",
                "word ".repeat(1400)
            ),
            &base,
        )
        .await
        .unwrap();
        let page = history_page_at(&http, &cfg, "slack_C1~10.001", 50, Some("previous"), &base)
            .await
            .unwrap();
        assert_eq!(page.next_cursor.as_deref(), Some("next-page"));
        assert_eq!(page.messages[0].message.chat_id, "slack_C1~10.001");
        assert_eq!(page.messages.len(), 2);
        let root = &page.messages[0].message;
        let live_root = parse_event(&json!({"channel":"C1","user":"U1","ts":"10.001","text":"parent plan"}), "BOT", "sl", false).unwrap();
        assert_ne!(root.msg_uid, live_root.msg_uid, "Thread root must not collide with an existing channel row");
        assert_eq!(root.content, "parent plan");
        assert!(root.quote.is_none());
        assert_eq!(page.messages[1].message.chat_id, root.chat_id);
        assert_eq!(page.messages[1].message.msg_uid, "slack:sl:C1:11.001");
        let again = history_page_at(&http, &cfg, "slack_C1~10.001", 50, None, &base).await.unwrap();
        assert_eq!(again.messages[0].message.msg_uid, root.msg_uid, "Repeated history must remain idempotent");
        let calls = calls.lock().unwrap();
        let sent = calls
            .iter()
            .filter(|(p, _)| p == "/chat.postMessage")
            .collect::<Vec<_>>();
        assert!(sent.len() > 1);
        for (_, body) in sent {
            let v: Value = serde_json::from_str(body).unwrap();
            assert_eq!(v["channel"], "C1");
            assert_eq!(v["thread_ts"], "10.001");
            assert!(v["text"].as_str().unwrap().encode_utf16().count() <= 3500);
            assert!(v["client_msg_id"].is_string());
        }
        let history = calls
            .iter()
            .find(|(p, _)| p.starts_with("/conversations.replies"))
            .unwrap();
        assert!(history.0.contains("cursor=previous"));
        assert!(history.0.contains("limit=15"));
        assert!(history.0.contains("ts=10.001"));
        server.abort();
    }
    #[test]
    fn thread_parent_stays_in_channel_when_slack_adds_thread_ts() {
        let mut event = json!({"type":"message","channel":"C1","user":"U1","ts":"10.001","text":"parent plan"});
        let live = parse_event(&event, "BOT", "sl", false).unwrap();
        event["thread_ts"] = json!("10.001");
        let history = parse_event(&event, "BOT", "sl", true).unwrap();
        assert_eq!(live.chat_id, "slack_C1");
        assert_eq!(history.chat_id, live.chat_id);
        assert_eq!(history.msg_uid, live.msg_uid);
        assert!(history.quote.is_none());
    }
    #[test]
    fn rich_event_thread_and_duplicate_identity() {
        let mut v = json!({"type":"message","channel":"C123","channel_type":"channel","user":"U9","ts":"1234.0001","thread_ts":"1200.0001","text":"<@UBOT> **Hi** <https://example.org|docs>","files":[{"id":"F1","url_private":"https://files.slack.com/files-pri/a","name":"note.wav","mimetype":"audio/wav"}],"attachments":[{"title":"Card","text":"Details"}]});
        let m = parse_event(&v, "UBOT", "sl", false).unwrap();
        assert!(m.is_mentioned);
        assert_eq!(m.chat_id, "slack_C123~1200.0001");
        assert_eq!(m.attachments[0].kind, "audio");
        assert!(m.content.contains("[docs](https://example.org)"));
        assert!(m.content.contains("Details"));
        v["type"] = json!("app_mention");
        assert_eq!(
            parse_event(&v, "UBOT", "sl", false).unwrap().msg_uid,
            m.msg_uid
        );
        v["bot_id"] = json!("B1");
        assert!(parse_event(&v, "UBOT", "sl", false).is_none());
        assert!(target("slack_C123~123.0001").is_ok());
        assert!(target("slack_C123/../../").is_err());
        assert!(target("slack_C123~abc").is_err());
    }
    #[test]
    fn blocks_without_fallback_are_readable() {
        let v = json!({"type":"message","channel":"D1","user":"U1","ts":"10.001","blocks":[{"type":"rich_text","elements":[{"type":"rich_text_section","elements":[{"type":"text","text":"Hello"},{"type":"user","user_id":"U2"}]}]}]});
        let m = parse_event(&v, "BOT", "sl", false).unwrap();
        assert_eq!(m.chat_type, ChatType::Dm);
        assert!(m.content.contains("Hello @U2"));
        assert!(!m.content.contains("rich_text"));
    }
    #[tokio::test]
    async fn socket_acknowledges_envelopes_and_refreshes_without_losing_thread() {
        use futures_util::StreamExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            ws.send(Message::Text(json!({"type":"hello"}).to_string().into()))
                .await
                .unwrap();
            ws.send(Message::Ping(b"keepalive".to_vec().into()))
                .await
                .unwrap();
            assert_eq!(
                ws.next().await.unwrap().unwrap(),
                Message::Pong(b"keepalive".to_vec().into())
            );
            ws.send(Message::Text(json!({"type":"events_api","envelope_id":"envelope-1","payload":{"event":{"type":"message","user":"U9","channel":"G1","channel_type":"group","ts":"20.001","thread_ts":"10.001","text":"<@BOT> reply"}}}).to_string().into())).await.unwrap();
            let ack: Value =
                serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(ack["envelope_id"], "envelope-1");
            ws.send(Message::Text(
                json!({"type":"disconnect","reason":"refresh_requested"})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        });
        let cfg: BotChannelConfig = serde_json::from_value(
            json!({"id":"sl","name":"test","channel":"slack","enabled":true}),
        )
        .unwrap();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let ws = websocket_http(&http, format!("http://{address}/").parse().unwrap())
            .await
            .unwrap();
        let messages = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let copy = messages.clone();
        let cb: InboundCallback = std::sync::Arc::new(move |m| copy.lock().unwrap().push(m));
        let status = Runtime::default();
        assert!(
            run_socket(ws, &cfg, "BOT", "bot", &status, &cb)
                .await
                .unwrap_err()
                .to_string()
                .contains("refresh")
        );
        server.await.unwrap();
        assert!(status.lock().unwrap().online);
        let m = messages.lock().unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].chat_id, "slack_G1~10.001");
        assert!(m[0].is_mentioned);
    }
}
