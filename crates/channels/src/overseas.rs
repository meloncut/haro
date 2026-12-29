//! Shared transport and text rules. Errors never include request URLs or response bodies.
use anyhow::{Result, anyhow, bail};
use futures_util::StreamExt;
use reqwest::{Client, RequestBuilder};
use serde_json::Value;
use std::time::Duration;
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        handshake::{client::generate_key, derive_accept_key},
        protocol::{Role, WebSocketConfig},
    },
};

pub fn http_client(proxy: &str, timeout: Duration) -> Result<Client> {
    let proxy = haro_core::validate_proxy_url_format(proxy)?;
    let mut b = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout);
    if !proxy.is_empty() {
        b = b.proxy(
            reqwest::Proxy::all(&proxy).map_err(|_| anyhow!("代理地址无效 / Invalid proxy"))?,
        );
    }
    b.build()
        .map_err(|_| anyhow!("无法创建网络连接 / Cannot create network client"))
}

pub fn network_error(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "连接超时，请检查代理和网络 / Connection timed out; check proxy"
    } else {
        "网络或代理连接失败，请检查地址、端口和证书 / Network or proxy unavailable"
    }
}

pub fn diagnosis(platform: &str, status: u16, code: &str) -> String {
    let detail = match (status, code) {
        (401, _) | (_, "invalid_auth" | "not_authed" | "token_revoked" | "token_expired") => {
            "Token 无效或已撤销 / Invalid or revoked token"
        }
        (403, _) | (_, "missing_scope" | "not_allowed_token_type") => {
            "权限不足，请检查 Scopes、频道权限和 Token 类型 / Missing permissions or token scope"
        }
        (429, _) | (_, "ratelimited") => {
            "请求过于频繁，已按 Retry-After 等待 / Rate limited; retry later"
        }
        (_, "not_in_channel" | "channel_not_found") => {
            "请邀请机器人加入目标频道并允许查看消息 / Invite bot to the channel"
        }
        (_, "socket_mode_disabled") => "请先开启 Socket Mode / Enable Socket Mode",
        (_, "disallowed_intents") => {
            "请在 Discord Developer Portal 开启 Message Content Intent / Enable Message Content Intent"
        }
        (409, _) => {
            "已有其他实例轮询此 Token，请只运行一个连接 / Another poller is using this token"
        }
        (400, _) => {
            "请求被平台拒绝，请检查频道、格式及机器人设置 / Request rejected; check channel and settings"
        }
        _ => "平台暂不可用或响应异常，请稍后重试 / Service unavailable or unexpected response",
    };
    format!("{platform}: {detail} ({status})")
}

/// Retry only explicit 429 responses, never ambiguous network failures after a POST.
pub async fn request_json(platform: &str, make: impl Fn() -> RequestBuilder) -> Result<Value> {
    for attempt in 0..=3 {
        let response = make()
            .send()
            .await
            .map_err(|e| anyhow!(network_error(&e)))?;
        let status = response.status().as_u16();
        let header = response
            .headers()
            .get("retry-after")
            .and_then(|h| h.to_str().ok())
            .map(str::to_owned);
        let value: Value = match response.json().await {
            Ok(v) => v,
            Err(_) if status == 429 => Value::Null,
            Err(_) => bail!("{}", diagnosis(platform, status, "")),
        };
        let rate_limited =
            status == 429 || value["error_code"] == 429 || value["error"] == "ratelimited";
        if rate_limited {
            let delay = retry_delay(header.as_deref(), &value);
            if attempt == 3 || delay > Duration::from_secs(120) {
                bail!("{}", diagnosis(platform, 429, ""));
            }
            tokio::time::sleep(delay).await;
            continue;
        }
        if !(200..300).contains(&status) || value["ok"] == false {
            let status = value["error_code"]
                .as_u64()
                .map(|v| v as u16)
                .unwrap_or(status);
            bail!(
                "{}",
                diagnosis(platform, status, value["error"].as_str().unwrap_or(""))
            );
        }
        return Ok(value);
    }
    unreachable!()
}

pub fn retry_delay(header: Option<&str>, value: &Value) -> Duration {
    let seconds = header
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| value["retry_after"].as_f64())
        .or_else(|| {
            value
                .pointer("/parameters/retry_after")
                .and_then(Value::as_f64)
        })
        .filter(|n| n.is_finite() && *n >= 0.0)
        .unwrap_or(1.0);
    Duration::from_secs_f64(seconds.clamp(0.05, 86400.0))
}

pub async fn upload_bytes(make: impl Fn() -> RequestBuilder) -> Result<()> {
    for attempt in 0..=3 {
        let response = make()
            .send()
            .await
            .map_err(|e| anyhow!(network_error(&e)))?;
        if response.status().as_u16() == 429 {
            let wait = retry_delay(
                response
                    .headers()
                    .get("retry-after")
                    .and_then(|h| h.to_str().ok()),
                &Value::Null,
            );
            if attempt == 3 || wait > Duration::from_secs(120) {
                bail!("{}", diagnosis("Upload", 429, ""));
            }
            tokio::time::sleep(wait).await;
            continue;
        }
        if !response.status().is_success() {
            bail!("{}", diagnosis("Upload", response.status().as_u16(), ""));
        }
        return Ok(());
    }
    unreachable!()
}

pub fn trusted_url(raw: &str, domains: &[&str], websocket: bool) -> Result<reqwest::Url> {
    let u = reqwest::Url::parse(raw).map_err(|_| anyhow!("地址无效 / Invalid URL"))?;
    let host = u.domain().unwrap_or("").to_ascii_lowercase();
    if u.scheme() != if websocket { "wss" } else { "https" }
        || u.port().is_some()
        || !u.username().is_empty()
        || u.password().is_some()
        || !domains
            .iter()
            .any(|d| host == *d || host.ends_with(&format!(".{d}")))
    {
        bail!("地址不在渠道信任范围 / Untrusted channel URL");
    }
    Ok(u)
}

/// reqwest performs CONNECT/SOCKS and TLS, including proxy credentials and system proxy.
pub async fn websocket(
    client: &Client,
    raw: &str,
    domains: &[&str],
) -> Result<WebSocketStream<reqwest::Upgraded>> {
    let mut url = trusted_url(raw, domains, true)?;
    url.set_scheme("https")
        .map_err(|_| anyhow!("WebSocket 地址无效"))?;
    websocket_http(client, url).await
}

// Kept private to the crate: callers must validate official hosts first. Tests use a
// loopback server here so no credentials or messages ever reach a real service.
pub(crate) async fn websocket_http(
    client: &Client,
    url: reqwest::Url,
) -> Result<WebSocketStream<reqwest::Upgraded>> {
    let key = generate_key();
    let response = client
        .get(url)
        .version(reqwest::Version::HTTP_11)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", &key)
        .send()
        .await
        .map_err(|e| anyhow!(network_error(&e)))?;
    if response.status().as_u16() != 101
        || response
            .headers()
            .get("Sec-WebSocket-Accept")
            .and_then(|h| h.to_str().ok())
            != Some(derive_accept_key(key.as_bytes()).as_str())
    {
        bail!("WebSocket 握手失败，请检查代理是否支持长连接 / WebSocket handshake rejected");
    }
    let stream = response
        .upgrade()
        .await
        .map_err(|_| anyhow!("WebSocket 升级失败"))?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(4 << 20))
        .max_frame_size(Some(4 << 20));
    Ok(WebSocketStream::from_raw_socket(stream, Role::Client, Some(config)).await)
}

pub fn tables_to_lists(text: &str) -> String {
    crate::format_kook_outbound_markdown(text)
}

/// Split Unicode text while closing/reopening code fences. Markdown links, autolinks and
/// inline code are atomic; an impossible oversized token is rejected by checked_chunks.
pub fn split_message(text: &str, limit: usize) -> Vec<String> {
    if text.trim().is_empty() {
        return vec![];
    }
    let limit = limit.max(32);
    let mut out = Vec::new();
    let mut chunk = String::new();
    let mut chunk_units = 0;
    let mut fence = String::new();
    for line in text.split_inclusive('\n') {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            let closing = !fence.is_empty();
            let marker = if closing {
                fence.chars().take(3).collect::<String>()
            } else {
                t.trim_end().chars().take(64).collect()
            };
            if chunk_units + line.encode_utf16().count() + 5 > limit && !chunk.is_empty() {
                flush(&mut chunk, &fence, &mut out);
                chunk_units = chunk.encode_utf16().count();
            }
            chunk.push_str(line);
            chunk_units += line.encode_utf16().count();
            fence = if closing { String::new() } else { marker };
            continue;
        }
        let mut rest = line;
        while !rest.is_empty() {
            let n = atomic_len(rest, fence.is_empty());
            let piece = &rest[..n];
            let reserve = if fence.is_empty() { 0 } else { 5 };
            let piece_units = piece.encode_utf16().count();
            if chunk_units + piece_units + reserve > limit && !chunk.is_empty() {
                flush(&mut chunk, &fence, &mut out);
                chunk_units = chunk.encode_utf16().count();
            }
            chunk.push_str(piece);
            chunk_units += piece_units;
            rest = &rest[n..];
        }
    }
    if !chunk.is_empty() {
        if !fence.is_empty() {
            chunk.push_str(&format!("\n{}", &fence[..3]));
        }
        out.push(chunk);
    }
    out
}

fn flush(chunk: &mut String, fence: &str, out: &mut Vec<String>) {
    if !fence.is_empty() {
        chunk.push_str(&format!("\n{}", &fence[..3]));
    }
    out.push(std::mem::take(chunk));
    if !fence.is_empty() {
        chunk.push_str(fence);
        chunk.push('\n');
    }
}

fn atomic_len(s: &str, links: bool) -> usize {
    if links {
        if let Some((_, end)) = markdown_link_bounds(s) {
            return end + 1;
        }
        if s.starts_with('<')
            && let Some(end) = s.find('>')
        {
            return end + 1;
        }
        if s.starts_with('`')
            && let Some(end) = s[1..].find('`')
        {
            return end + 2;
        }
        if s.starts_with("https://") || s.starts_with("http://") {
            return s.find(char::is_whitespace).unwrap_or(s.len());
        }
        // Keep normal words intact if they fit; long unbroken text still splits by Unicode.
        let word_end = s.char_indices().nth(80).map(|(i, _)| i).unwrap_or(s.len());
        if let Some(end) = s[..word_end].find(char::is_whitespace)
            && end > 0
            && end < 80
        {
            return end;
        }
    }
    s.chars().next().map(char::len_utf8).unwrap_or(0)
}

/// The first closing label bracket must be followed by a URL. Balanced parentheses
/// inside the URL belong to that URL, not to the surrounding Markdown.
fn markdown_link_bounds(s: &str) -> Option<(usize, usize)> {
    if !s.starts_with('[') {
        return None;
    }
    let mid = s.find(']')?;
    if !s[mid..].starts_with("](") {
        return None;
    }
    let mut depth = 1usize;
    for (i, c) in s[mid + 2..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((mid, mid + 2 + i));
                }
            }
            _ => {}
        }
    }
    None
}

pub fn checked_chunks(text: &str, limit: usize) -> Result<Vec<String>> {
    let chunks = split_message(text, limit);
    if chunks.iter().any(|c| c.encode_utf16().count() > limit) {
        bail!(
            "单个链接或代码标记超过平台长度上限，请作为文件发送 / An indivisible link exceeds the message limit"
        );
    }
    Ok(chunks)
}

pub fn slack_mrkdwn(text: &str) -> String {
    let text = tables_to_lists(text);
    let mut out = String::new();
    let mut code = false;
    for (i, segment) in text.split("```").enumerate() {
        if i > 0 {
            out.push_str("```");
            code = !code;
        }
        if code {
            out.push_str(segment);
            continue;
        }
        let mut rest = segment;
        while !rest.is_empty() {
            if rest.starts_with('`')
                && let Some(end) = rest[1..].find('`')
            {
                out.push_str(&rest[..end + 2]);
                rest = &rest[end + 2..];
                continue;
            }
            if let Some((mid, end)) = markdown_link_bounds(rest) {
                let url = &rest[mid + 2..end];
                if url.starts_with("https://") || url.starts_with("http://") {
                    out.push_str(&format!(
                        "<{}|{}>",
                        slack_escape(url).replace('|', "%7C"),
                        slack_escape(&rest[1..mid]).replace('|', "¦")
                    ));
                    rest = &rest[end + 1..];
                    continue;
                }
            }
            if rest.starts_with("**") || rest.starts_with("~~") {
                out.push(rest.chars().next().unwrap());
                rest = &rest[2..];
                continue;
            }
            let c = rest.chars().next().unwrap();
            out.push_str(&slack_escape(&c.to_string()));
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}
fn slack_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub async fn next_json(ws: &mut WebSocketStream<reqwest::Upgraded>) -> Result<Value> {
    while let Some(frame) = ws.next().await {
        match frame.map_err(|_| anyhow!("WebSocket 连接中断"))? {
            tokio_tungstenite::tungstenite::Message::Text(t) => {
                return serde_json::from_str(&t).map_err(|_| anyhow!("WebSocket 消息格式异常"));
            }
            tokio_tungstenite::tungstenite::Message::Close(_) => bail!("WebSocket 已关闭"),
            _ => {}
        }
    }
    bail!("WebSocket 连接结束")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn unicode_fences_links_and_tables() {
        let text = format!(
            "{}\n```rust\n{}\n```\n[link](https://example.org/a_(b))",
            "你好😀 ".repeat(100),
            "let x = 1;\n".repeat(100)
        );
        let c = checked_chunks(&text, 200).unwrap();
        assert!(c.len() > 3);
        for s in c {
            assert!(s.encode_utf16().count() <= 200);
            assert_eq!(s.matches("```").count() % 2, 0);
        }
        assert!(checked_chunks(&format!("https://example.org/{}", "x".repeat(300)), 200).is_err());
        assert!(tables_to_lists("| A | B |\n|---|---|\n| x | y |").contains("**x**"));
        assert_eq!(
            slack_mrkdwn("**bold** ~~gone~~ [hi](https://a.test) `**x**`"),
            "*bold* ~gone~ <https://a.test|hi> `**x**`"
        );
        assert!(!slack_mrkdwn("<!channel>").contains("<!channel>"));
        assert_eq!(
            slack_mrkdwn("[doc](https://example.org/a_(b)) tail"),
            "<https://example.org/a_(b)|doc> tail"
        );
        let link = "[doc](https://example.org/a_(b))";
        assert!(
            checked_chunks(&format!("{} {link}", "x ".repeat(45)), 100)
                .unwrap()
                .iter()
                .any(|c| c.contains(link))
        );
    }
    #[test]
    fn rate_limits_and_diagnostics() {
        assert_eq!(
            retry_delay(Some("2.5"), &json!({})),
            Duration::from_millis(2500)
        );
        assert_eq!(
            retry_delay(None, &json!({"parameters":{"retry_after":3}})),
            Duration::from_secs(3)
        );
        assert!(diagnosis("Discord", 400, "disallowed_intents").contains("Message Content Intent"));
        assert!(diagnosis("Slack", 200, "missing_scope").contains("Scopes"));
        for raw in [
            "http://cdn.discordapp.com/a",
            "https://cdn.discordapp.com.evil/a",
            "https://user:pass@cdn.discordapp.com/a",
            "https://127.0.0.1/a",
        ] {
            assert!(trusted_url(raw, &["discordapp.com"], false).is_err());
        }
    }
    #[tokio::test]
    async fn retries_explicit_429_without_replaying_other_errors() {
        use axum::{Json, Router, extract::State, routing::post};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route(
                "/",
                post(|State(n): State<Arc<AtomicUsize>>| async move {
                    if n.fetch_add(1, Ordering::SeqCst) == 0 {
                        (
                            axum::http::StatusCode::TOO_MANY_REQUESTS,
                            Json(json!({"retry_after":0.05})),
                        )
                    } else {
                        (axum::http::StatusCode::OK, Json(json!({"ok":true})))
                    }
                }),
            )
            .with_state(calls.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let client = Client::builder().no_proxy().build().unwrap();
        assert_eq!(
            request_json("test", || client.post(&url)).await.unwrap()["ok"],
            true
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        task.abort();
    }
}
