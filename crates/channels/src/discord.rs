//! Discord API v10: Gateway, rich messages, threads, history and multipart uploads.
use crate::{HistoryMessage, InboundCallback, overseas::*, socket_channel::Runtime};
use anyhow::{Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use haro_core::{BotChannelConfig, ChatType, InboundMessage, IncomingAttachment, MessageQuote};
use serde_json::{Value, json};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

const API: &str = "https://discord.com/api/v10";
const INTENTS: u64 = 1 | (1 << 9) | (1 << 12) | (1 << 15);
fn strv<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

pub fn target(raw: &str) -> Result<&str> {
    let id = raw.strip_prefix("discord_").unwrap_or(raw);
    if id.is_empty() || id.len() > 24 || !id.bytes().all(|b| b.is_ascii_digit()) {
        bail!("Discord 频道 ID 无效 / Invalid channel ID");
    }
    Ok(id)
}
pub async fn verify(token: &str, proxy: &str) -> Result<Value> {
    let http = http_client(proxy, Duration::from_secs(15))?;
    let me = request_json("Discord", || {
        http.get(format!("{API}/users/@me"))
            .header("Authorization", format!("Bot {}", token.trim()))
    })
    .await?;
    if me["bot"] != true {
        bail!("请使用 Discord Bot Token / A bot token is required");
    }
    let _ = request_json("Discord", || {
        http.get(format!("{API}/gateway/bot"))
            .header("Authorization", format!("Bot {}", token.trim()))
    })
    .await?;
    Ok(
        json!({"id":me["id"],"username":me["username"],"warning":"REST 校验通过；Message Content Intent 与长连接状态以连接后诊断为准"}),
    )
}

fn clean_text(v: &Value, bot: &str) -> String {
    let mut text = strv(v, "content").to_string();
    if let Some(users) = v["mentions"].as_array() {
        for user in users {
            let id = strv(user, "id");
            if id.is_empty() {
                continue;
            }
            let name = if id == bot {
                "".to_string()
            } else {
                format!(
                    "@{}",
                    strv(user, "global_name")
                        .trim()
                        .to_string()
                        .chars()
                        .collect::<String>()
                )
            };
            let name = if name == "@" {
                format!("@{}", strv(user, "username"))
            } else {
                name
            };
            text = text
                .replace(&format!("<@{id}>"), &name)
                .replace(&format!("<@!{id}>"), &name);
        }
    }
    for embed in v["embeds"].as_array().into_iter().flatten() {
        for k in ["title", "description"] {
            if let Some(t) = embed[k].as_str().filter(|t| !t.is_empty()) {
                text.push_str(&format!("\n{t}"));
            }
        }
        for f in embed["fields"].as_array().into_iter().flatten() {
            text.push_str(&format!("\n{}: {}", strv(f, "name"), strv(f, "value")));
        }
        if let Some(t) = embed.pointer("/footer/text").and_then(Value::as_str) {
            text.push_str(&format!("\n{t}"));
        }
    }
    for sticker in v["sticker_items"].as_array().into_iter().flatten() {
        text.push_str(&format!("\n【贴纸 / Sticker】{}", strv(sticker, "name")));
    }
    text.trim().to_string()
}
fn media(v: &Value, quoted: bool) -> Vec<IncomingAttachment> {
    let mut files = Vec::new();
    for a in v["attachments"].as_array().into_iter().flatten() {
        let mime = strv(a, "content_type");
        let kind = if mime.starts_with("image/") {
            "image"
        } else if mime.starts_with("audio/") {
            "audio"
        } else if mime.starts_with("video/") {
            "video"
        } else {
            "file"
        };
        files.push(IncomingAttachment {
            url: strv(a, "url").into(),
            name: strv(a, "filename").into(),
            kind: kind.into(),
            quoted,
            ..Default::default()
        });
    }
    for e in v["embeds"].as_array().into_iter().flatten() {
        for key in ["image", "thumbnail", "video"] {
            let item = &e[key];
            let url = item["proxy_url"]
                .as_str()
                .or_else(|| item["url"].as_str())
                .unwrap_or("");
            if !url.is_empty() && !files.iter().any(|f| f.url == url) {
                files.push(IncomingAttachment {
                    url: url.into(),
                    name: format!("embed-{key}"),
                    kind: if key == "video" { "video" } else { "image" }.into(),
                    quoted,
                    ..Default::default()
                });
            }
        }
    }
    for s in v["sticker_items"].as_array().into_iter().flatten() {
        let id = strv(s, "id");
        if target(id).is_err() {
            continue;
        }
        let (ext, kind) = match s["format_type"].as_u64() {
            Some(3) => ("json", "file"),
            Some(4) => ("gif", "image"),
            _ => ("png", "image"),
        };
        files.push(IncomingAttachment {
            url: format!("https://cdn.discordapp.com/stickers/{id}.{ext}"),
            name: format!("{}.{}", strv(s, "name"), ext),
            kind: kind.into(),
            quoted,
            ..Default::default()
        });
    }
    files
}
pub fn parse_message(
    v: &Value,
    bot: &str,
    channel_id: &str,
    history: bool,
) -> Option<InboundMessage> {
    if !history && (v.pointer("/author/bot") == Some(&json!(true)) || v.get("webhook_id").is_some())
    {
        return None;
    }
    let id = strv(v, "id");
    let channel = target(strv(v, "channel_id")).ok()?;
    if target(id).is_err() {
        return None;
    }
    if !matches!(v["type"].as_u64().unwrap_or(0), 0 | 19 | 21) {
        return None;
    }
    let author = &v["author"];
    let mut text = clean_text(v, bot);
    let mut attachments = media(v, false);
    let quote = v
        .get("referenced_message")
        .filter(|q| q.is_object())
        .map(|q| {
            attachments.extend(media(q, true));
            MessageQuote {
                sender: strv(&q["author"], "username").into(),
                text: clean_text(q, bot).chars().take(4000).collect(),
            }
        });
    if text.is_empty() && !attachments.is_empty() {
        text = "【附件 / Attachment】".into();
    }
    if text.is_empty() && quote.is_none() {
        return None;
    }
    let guild = v.get("guild_id").is_some_and(|g| !g.is_null());
    let mentioned = v["mentions"]
        .as_array()
        .is_some_and(|a| a.iter().any(|u| strv(u, "id") == bot))
        || v.pointer("/referenced_message/author/id")
            .and_then(Value::as_str)
            == Some(bot);
    Some(InboundMessage {
        images: vec![],
        attachments,
        quote,
        direct_sent_ms: None,
        msg_uid: format!("discord:{channel_id}:{channel}:{id}"),
        channel: "discord".into(),
        bot_id: None,
        channel_id: Some(channel_id.into()),
        chat_type: if guild { ChatType::Group } else { ChatType::Dm },
        chat_id: format!("discord_{channel}"),
        sender_id: format!("discord_{}", strv(author, "id")),
        sender_name: author["global_name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(strv(author, "username"))
            .into(),
        content: text,
        is_mentioned: mentioned,
        explicit_trust_tier: None,
        chat_display_name: None,
    })
}

#[derive(Default)]
pub struct GatewaySession {
    id: String,
    resume_url: String,
    sequence: Option<u64>,
    bot: String,
}
pub fn identify(token: &str) -> Value {
    json!({"op":2,"d":{"token":token,"intents":INTENTS,"properties":{"os":std::env::consts::OS,"browser":"Haro","device":"Haro"}}})
}
pub fn close_diagnosis(code: u16) -> Option<String> {
    match code {
        4014 => Some(diagnosis("Discord", 400, "disallowed_intents")),
        4004 => Some(diagnosis("Discord", 401, "")),
        4010..=4013 => Some(
            "Discord Gateway 配置无效，请检查分片与 Intents / Invalid gateway configuration".into(),
        ),
        _ => None,
    }
}
pub async fn connection(
    cfg: &BotChannelConfig,
    http: &reqwest::Client,
    status: &Runtime,
    cb: &InboundCallback,
    session: &mut GatewaySession,
) -> Result<()> {
    let gateway = if session.id.is_empty() {
        let v = request_json("Discord", || {
            http.get(format!("{API}/gateway/bot"))
                .header("Authorization", format!("Bot {}", cfg.secret))
        })
        .await?;
        if v.pointer("/session_start_limit/remaining")
            .and_then(Value::as_u64)
            == Some(0)
        {
            let wait = v
                .pointer("/session_start_limit/reset_after")
                .and_then(Value::as_u64)
                .unwrap_or(60000);
            status.lock().unwrap().last_error = Some(
                "Gateway 当日连接配额已用尽，等待配额恢复 / Session start limit reached".into(),
            );
            tokio::time::sleep(Duration::from_millis(wait.max(5000))).await;
            bail!("Gateway 配额恢复后重试");
        }
        strv(&v, "url").to_string()
    } else {
        session.resume_url.clone()
    };
    let mut url = trusted_url(&gateway, &["discord.gg", "discord.com"], true)?;
    url.query_pairs_mut()
        .append_pair("v", "10")
        .append_pair("encoding", "json");
    let ws = websocket(http, url.as_str(), &["discord.gg", "discord.com"]).await?;
    run_gateway(ws, cfg, status, cb, session).await
}
async fn run_gateway(
    mut ws: tokio_tungstenite::WebSocketStream<reqwest::Upgraded>,
    cfg: &BotChannelConfig,
    status: &Runtime,
    cb: &InboundCallback,
    session: &mut GatewaySession,
) -> Result<()> {
    let hello = tokio::time::timeout(Duration::from_secs(15), next_json(&mut ws))
        .await
        .map_err(|_| anyhow!("Discord Hello 超时"))??;
    if hello["op"] != 10 {
        bail!("Discord Hello 无效");
    }
    let ms = hello
        .pointer("/d/heartbeat_interval")
        .and_then(Value::as_u64)
        .filter(|n| (1000..=120000).contains(n))
        .ok_or_else(|| anyhow!("Discord 心跳间隔无效"))?;
    let auth = if session.id.is_empty() {
        identify(&cfg.secret)
    } else {
        json!({"op":6,"d":{"token":cfg.secret,"session_id":session.id,"seq":session.sequence}})
    };
    ws.send(Message::Text(auth.to_string().into()))
        .await
        .map_err(|_| anyhow!("Discord 身份握手发送失败"))?;
    let jitter = (uuid::Uuid::new_v4().as_u128() % ms as u128) as u64;
    let mut beat = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_millis(jitter),
        Duration::from_millis(ms),
    );
    beat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut acknowledged = true;
    loop {
        tokio::select! {
            _=beat.tick()=>{
                if !acknowledged {bail!("Discord 心跳无响应，正在恢复会话 / Heartbeat ACK missing");}
                ws.send(Message::Text(json!({"op":1,"d":session.sequence}).to_string().into())).await.map_err(|_|anyhow!("Discord 心跳发送失败"))?;
                acknowledged=false;
            }
            frame=ws.next()=>{
                let frame=frame.ok_or_else(||anyhow!("Discord 连接结束"))?.map_err(|_|anyhow!("Discord 连接中断"))?;
                let v:Value=match frame {
                    Message::Text(t)=>serde_json::from_str(&t).map_err(|_|anyhow!("Discord 消息格式异常"))?,
                    Message::Close(c)=>{
                        if let Some(c)=c {let code=u16::from(c.code); if let Some(e)=close_diagnosis(code){bail!("{e}");} if matches!(code,4007|4009|1000|1001){session.id.clear();}}
                        bail!("Discord 断开，正在恢复 / Reconnecting");
                    },
                    Message::Ping(p)=>{ws.send(Message::Pong(p)).await.map_err(|_|anyhow!("Discord Pong 失败"))?;continue;}, _=>continue
                };
                if let Some(s)=v["s"].as_u64(){session.sequence=Some(s);}
                match v["op"].as_u64() {
                    Some(11)=>acknowledged=true,
                    Some(1)=>{ws.send(Message::Text(json!({"op":1,"d":session.sequence}).to_string().into())).await.map_err(|_|anyhow!("Discord 心跳失败"))?;},
                    Some(7)=>bail!("Discord 请求恢复连接"),
                    Some(9)=>{if v["d"]!=true {session.id.clear();session.sequence=None;} tokio::time::sleep(Duration::from_secs(5)).await; bail!("Discord 会话失效，正在重新连接");},
                    Some(0)=>match strv(&v,"t") {
                        "READY"=>{session.id=strv(&v["d"],"session_id").into();session.resume_url=strv(&v["d"],"resume_gateway_url").into();session.bot=strv(&v["d"]["user"],"id").into();let mut s=status.lock().unwrap();s.online=true;s.bot_username=Some(strv(&v["d"]["user"],"username").into());s.last_error=None;},
                        "RESUMED"=>{let mut s=status.lock().unwrap();s.online=true;s.last_error=None;},
                        "MESSAGE_CREATE"=>{if let Some(msg)=parse_message(&v["d"],&session.bot,&cfg.id,false){cb(msg);}},_=>{}
                    }, _=>{}
                }
            }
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
    let id = target(chat)?;
    let chunks = checked_chunks(&tables_to_lists(text), 2000)?;
    for chunk in chunks {
        let nonce = uuid::Uuid::new_v4().as_u128().to_string();
        let nonce = &nonce[..25.min(nonce.len())];
        request_json("Discord",|| http.post(format!("{base}/channels/{id}/messages")).header("Authorization",format!("Bot {}",cfg.secret)).json(&json!({"content":chunk,"allowed_mentions":{"parse":[]},"nonce":nonce,"enforce_nonce":true}))).await?;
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
    send_image_at(http, cfg, chat, name, bytes, API).await
}
async fn send_image_at(
    http: &reqwest::Client,
    cfg: &BotChannelConfig,
    chat: &str,
    name: &str,
    bytes: &[u8],
    base: &str,
) -> Result<String> {
    let id = target(chat)?;
    let value=request_json("Discord",||http.post(format!("{base}/channels/{id}/messages")).header("Authorization",format!("Bot {}",cfg.secret))
        .multipart(reqwest::multipart::Form::new().text("payload_json",json!({"allowed_mentions":{"parse":[]},"attachments":[{"id":0,"filename":name}]}).to_string())
        .part("files[0]",reqwest::multipart::Part::bytes(bytes.to_vec()).file_name(name.to_string())))).await?;
    Ok(strv(&value, "id").to_string())
}
pub async fn history(
    http: &reqwest::Client,
    cfg: &BotChannelConfig,
    chat: &str,
    limit: usize,
) -> Result<Vec<HistoryMessage>> {
    history_at(http, cfg, chat, limit, API).await
}
async fn history_at(
    http: &reqwest::Client,
    cfg: &BotChannelConfig,
    chat: &str,
    limit: usize,
    base: &str,
) -> Result<Vec<HistoryMessage>> {
    let id = target(chat)?;
    let mut before = String::new();
    let mut rows = Vec::new();
    let me = request_json("Discord", || {
        http.get(format!("{base}/users/@me"))
            .header("Authorization", format!("Bot {}", cfg.secret))
    })
    .await?;
    while rows.len() < limit.min(500) {
        let count = (limit.min(500) - rows.len()).min(100);
        let value = request_json("Discord", || {
            let r = http
                .get(format!("{base}/channels/{id}/messages"))
                .header("Authorization", format!("Bot {}", cfg.secret))
                .query(&[("limit", count.to_string())]);
            if before.is_empty() {
                r
            } else {
                r.query(&[("before", &before)])
            }
        })
        .await?;
        let items = value
            .as_array()
            .ok_or_else(|| anyhow!("Discord 历史响应格式异常"))?;
        if items.is_empty() {
            break;
        }
        let next = strv(items.last().unwrap(), "id").to_string();
        if next == before || next.is_empty() {
            break;
        }
        before = next;
        for item in items {
            let mut item = item.clone();
            item["channel_id"] = json!(id);
            item["guild_id"] = json!("history");
            if let Some(msg) = parse_message(&item, strv(&me, "id"), &cfg.id, true) {
                let time = strv(&item, "id")
                    .parse::<u64>()
                    .map(|id| ((id >> 22) + 1420070400000) as i64)
                    .unwrap_or(0);
                rows.push(HistoryMessage {
                    outgoing: strv(&item["author"], "id") == strv(&me, "id"),
                    message: msg,
                    created_at: time,
                });
            }
        }
        if items.len() < count {
            break;
        }
    }
    rows.sort_by_key(|r| r.created_at);
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_dm_guild_thread_quote_and_rich_media() {
        let mut v = json!({"id":"123","channel_id":"456","guild_id":"789","author":{"id":"99","username":"Ada"},"content":"<@42> hello","mentions":[{"id":"42"}],"attachments":[{"url":"https://cdn.discordapp.com/a.png","filename":"a.png","content_type":"image/png"}],"embeds":[{"title":"Card","description":"Body","fields":[{"name":"A","value":"B"}]}],"referenced_message":{"author":{"id":"42","username":"Bot"},"content":"Earlier"},"sticker_items":[{"id":"123","name":"Wave","format_type":1}]});
        let m = parse_message(&v, "42", "dc", false).unwrap();
        assert_eq!(m.chat_type, ChatType::Group);
        assert!(m.is_mentioned);
        assert!(m.content.contains("Card"));
        assert!(!m.content.contains("<@"));
        assert_eq!(m.attachments.len(), 2);
        assert_eq!(m.quote.unwrap().text, "Earlier");
        v.as_object_mut().unwrap().remove("guild_id");
        assert_eq!(
            parse_message(&v, "42", "dc", false).unwrap().chat_type,
            ChatType::Dm
        );
        v["author"]["bot"] = json!(true);
        assert!(parse_message(&v, "42", "dc", false).is_none());
        assert!(parse_message(&v, "42", "dc", true).is_some());
        assert!(close_diagnosis(4014).unwrap().contains("Intent"));
        assert_eq!(identify("test")["d"]["intents"], INTENTS);
    }

    fn config() -> BotChannelConfig {
        serde_json::from_value(json!({"id":"test","name":"test","channel":"discord","enabled":true,"secret":"test-only-token"})).unwrap()
    }
    #[tokio::test]
    async fn rest_text_multipart_and_history_use_real_wire_contracts() {
        use axum::{
            Json, Router,
            body::to_bytes,
            extract::{Request, State},
            routing::any,
        };
        use std::sync::{Arc, Mutex};
        type Calls = Arc<Mutex<Vec<(String, String, String)>>>;
        let calls: Calls = Arc::default();
        let app=Router::new().route("/{*path}",any(|State(c):State<Calls>,req:Request|async move {
            let path=req.uri().to_string();let method=req.method().clone();let auth=req.headers().get("authorization").unwrap().to_str().unwrap().to_string();assert_eq!(auth,"Bot test-only-token");
            let ct=req.headers().get("content-type").and_then(|v|v.to_str().ok()).unwrap_or("").to_string();let body=to_bytes(req.into_body(),1<<20).await.unwrap();c.lock().unwrap().push((path.clone(),ct,String::from_utf8_lossy(&body).into()));
            Json(if path=="/users/@me"{json!({"id":"42","bot":true})}else if method==axum::http::Method::GET {json!([{"id":"12345","author":{"id":"42","username":"Bot","bot":true},"content":"old"}])}else{json!({"id":"88"})})
        })).with_state(calls.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        send_text_at(
            &http,
            &config(),
            "discord_9",
            &format!("**hello**\n```rust\n{}\n```", "x".repeat(4000)),
            &base,
        )
        .await
        .unwrap();
        assert_eq!(
            send_image_at(
                &http,
                &config(),
                "discord_9",
                "pic.png",
                b"png-bytes",
                &base
            )
            .await
            .unwrap(),
            "88"
        );
        let history = history_at(&http, &config(), "discord_9", 5, &base)
            .await
            .unwrap();
        assert_eq!(history.len(), 1);
        assert!(history[0].outgoing);
        assert_eq!(history[0].message.chat_type, ChatType::Group);
        let calls = calls.lock().unwrap();
        let texts = calls
            .iter()
            .filter(|(_, ct, _)| ct == "application/json")
            .collect::<Vec<_>>();
        assert!(texts.len() > 1);
        for (_, _, body) in texts {
            let v: Value = serde_json::from_str(body).unwrap();
            assert!(v["content"].as_str().unwrap().encode_utf16().count() <= 2000);
            assert_eq!(v["allowed_mentions"]["parse"], json!([]));
            assert_eq!(v["enforce_nonce"], true);
        }
        let multipart = calls
            .iter()
            .find(|(_, ct, _)| ct.starts_with("multipart/form-data"))
            .unwrap();
        assert!(multipart.2.contains("files[0]"));
        assert!(multipart.2.contains("payload_json"));
        assert!(multipart.2.contains("png-bytes"));
        server.abort();
    }
    #[tokio::test]
    async fn gateway_identify_heartbeat_resume_and_dispatch() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for round in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                ws.send(Message::Text(
                    json!({"op":10,"d":{"heartbeat_interval":1000}})
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
                let auth: Value =
                    serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap())
                        .unwrap();
                assert_eq!(auth["op"], if round == 0 { 2 } else { 6 });
                if round == 1 {
                    assert_eq!(auth["d"]["session_id"], "s1");
                    assert_eq!(auth["d"]["seq"], 10);
                }
                let ready = if round == 0 {
                    json!({"op":0,"t":"READY","s":1,"d":{"session_id":"s1","resume_gateway_url":"wss://gateway.discord.gg","user":{"id":"42","username":"Bot"}}})
                } else {
                    json!({"op":0,"t":"RESUMED","s":11,"d":{}})
                };
                ws.send(Message::Text(ready.to_string().into()))
                    .await
                    .unwrap();
                ws.send(Message::Text(json!({"op":1}).to_string().into()))
                    .await
                    .unwrap();
                let heartbeat: Value =
                    serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap())
                        .unwrap();
                assert_eq!(heartbeat["op"], 1);
                ws.send(Message::Text(json!({"op":11}).to_string().into()))
                    .await
                    .unwrap();
                ws.send(Message::Text(json!({"op":0,"t":"MESSAGE_CREATE","s":10,"d":{"id":format!("{}",100+round),"channel_id":"9","author":{"id":"5","username":"Ada"},"content":"hello"}}).to_string().into())).await.unwrap();
                ws.send(Message::Text(json!({"op":7}).to_string().into()))
                    .await
                    .unwrap();
            }
        });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let state = Runtime::default();
        let mut session = GatewaySession::default();
        let messages = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let copy = messages.clone();
        let cb: InboundCallback = std::sync::Arc::new(move |m| copy.lock().unwrap().push(m));
        for _ in 0..2 {
            let ws = websocket_http(&http, format!("http://{address}/").parse().unwrap())
                .await
                .unwrap();
            assert!(
                tokio::time::timeout(
                    Duration::from_secs(4),
                    run_gateway(ws, &config(), &state, &cb, &mut session)
                )
                .await
                .unwrap()
                .is_err()
            );
        }
        server.await.unwrap();
        assert_eq!(messages.lock().unwrap().len(), 2);
        assert_eq!(session.id, "s1");
        assert!(state.lock().unwrap().online);
    }
    #[tokio::test]
    async fn gateway_missing_heartbeat_ack_forces_reconnect() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            ws.send(Message::Text(
                json!({"op":10,"d":{"heartbeat_interval":1000}})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            while ws.next().await.is_some() {}
        });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let ws = websocket_http(&http, format!("http://{address}/").parse().unwrap())
            .await
            .unwrap();
        let cb: InboundCallback = std::sync::Arc::new(|_| {});
        let mut session = GatewaySession::default();
        let err = tokio::time::timeout(
            Duration::from_secs(4),
            run_gateway(ws, &config(), &Runtime::default(), &cb, &mut session),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(err.to_string().contains("ACK"));
        server.abort();
    }
}
