use crate::{ChannelAdapter, ChannelRuntimeStatus, InboundCallback};
use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_tungstenite::{connect_async, tungstenite::Message as WsMessage};
use tracing::{info, warn};
use haro_core::{
    BotChannelConfig, BotProfile, ChannelKind, ChatType, InboundMessage, IncomingImage,
};

pub const DEFAULT_KOOK_API_BASE: &str = "https://www.kookapp.cn/api/v3";
/// KOOK KMarkdown 单条消息上限约 5000 字符，预留余量在 4500 字符安全分段。
pub const MAX_KOOK_MESSAGE_CHARS: usize = 4500;
const SEND_HTTP_TIMEOUT_SECS: u64 = 30;
const VERIFY_HTTP_TIMEOUT_SECS: u64 = 15;
const HEARTBEAT_INTERVAL_SECS: u64 = 30;
const STREAM_EDIT_MIN_INTERVAL_MS: u64 = 1200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KookBotIdentity {
    pub id: String,
    pub username: String,
    pub identify_num: String,
}

impl KookBotIdentity {
    pub fn display_tag(&self) -> String {
        if self.identify_num.trim().is_empty() {
            self.username.clone()
        } else {
            format!("{}#{}", self.username, self.identify_num)
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct KookApiResponse<T> {
    code: i64,
    #[serde(default)]
    message: String,
    #[serde(default)]
    data: Option<T>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct KookUserMe {
    #[serde(default)]
    id: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    identify_num: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct KookGatewayIndex {
    #[serde(default)]
    url: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct KookMsgCreateResp {
    #[serde(default)]
    msg_id: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct KookAssetResp {
    #[serde(default)]
    url: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct KookAuthor {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub nickname: String,
    #[serde(default)]
    pub identify_num: String,
    #[serde(default)]
    pub bot: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct KookEventExtra {
    #[serde(default)]
    pub guild_id: String,
    #[serde(default)]
    pub channel_name: String,
    #[serde(default)]
    pub mention: Vec<String>,
    #[serde(default)]
    pub mention_all: bool,
    #[serde(default)]
    pub mention_here: bool,
    #[serde(default)]
    pub author: Option<KookAuthor>,
    #[serde(default)]
    pub quote: Option<Value>,
    #[serde(default)]
    pub attachments: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KookEventData {
    #[serde(default)]
    pub channel_type: String,
    #[serde(rename = "type", default)]
    pub msg_type: i64,
    #[serde(default)]
    pub target_id: String,
    #[serde(default)]
    pub author_id: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub msg_id: String,
    #[serde(default)]
    pub msg_timestamp: i64,
    #[serde(default)]
    pub extra: KookEventExtra,
}

/// 严禁在任何日志或报错中泄露明文 KOOK Bot Token。
pub fn redact_kook_secret(text: &str, token: &str) -> String {
    let clean = token.trim();
    if clean.is_empty() {
        return text.to_string();
    }
    text.replace(clean, "<REDACTED_KOOK_TOKEN>")
}

/// 解析标准化或原始 KOOK 用户/频道 ID（去掉 `kook_` 前缀并校验非空数字/安全标识）。
pub fn parse_kook_target_id(raw: &str) -> Result<String> {
    let clean = raw.trim();
    let stripped = clean
        .strip_prefix("dm:")
        .or_else(|| clean.strip_prefix("group:"))
        .unwrap_or(clean)
        .trim();
    let id = stripped.strip_prefix("kook_").unwrap_or(stripped).trim();
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        bail!("无效的 KOOK 目标 ID：{clean}");
    }
    Ok(id.to_string())
}

/// 将标准 GFM Markdown 表格转换为 KOOK KMarkdown 易读的分组列表（自动跳过代码块内部，避免破坏示例代码）。
pub fn format_kook_outbound_markdown(text: &str) -> String {
    if !text.contains('|') {
        return text.to_string();
    }

    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut in_fence = false;
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i];
        let trimmed_start = line.trim_start();
        if trimmed_start.starts_with("```") {
            in_fence = !in_fence;
            out.push(line.to_string());
            i += 1;
            continue;
        }
        if !in_fence
            && i + 1 < lines.len()
            && is_markdown_table_header_row(line)
            && is_markdown_table_separator_row(lines[i + 1])
        {
            let headers = split_markdown_table_cells(line);
            let mut rows: Vec<Vec<String>> = Vec::new();
            let mut j = i + 2;
            while j < lines.len() {
                let candidate = lines[j];
                if candidate.trim().is_empty()
                    || candidate.trim_start().starts_with("```")
                    || !candidate.contains('|')
                {
                    break;
                }
                rows.push(split_markdown_table_cells(candidate));
                j += 1;
            }
            if !headers.is_empty() && !rows.is_empty() {
                for row in rows {
                    let first_val = row.first().map(|s| s.trim()).unwrap_or("");
                    let first_hdr = headers.first().map(|s| s.trim()).unwrap_or("");
                    if headers.len() == 2 {
                        let second_val = row.get(1).map(|s| s.trim()).unwrap_or("");
                        if !first_val.is_empty() {
                            out.push(format!("• **{}**：{}", first_val, second_val));
                        } else if !second_val.is_empty() {
                            out.push(format!("• {}", second_val));
                        }
                    } else {
                        let title = if !first_val.is_empty() {
                            format!("• **{}**", first_val)
                        } else if !first_hdr.is_empty() {
                            format!("• **{}**", first_hdr)
                        } else {
                            "• 项目".to_string()
                        };
                        out.push(title);
                        let col_count = headers.len().max(row.len());
                        for col in 1..col_count {
                            let h = headers.get(col).map(|s| s.trim()).unwrap_or("");
                            let v = row.get(col).map(|s| s.trim()).unwrap_or("");
                            if v.is_empty() {
                                continue;
                            }
                            if !h.is_empty() {
                                out.push(format!("  - {}：{}", h, v));
                            } else {
                                out.push(format!("  - {}", v));
                            }
                        }
                    }
                }
                i = j;
                continue;
            }
        }
        out.push(line.to_string());
        i += 1;
    }

    out.join("\n")
}

fn is_markdown_table_header_row(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.contains('|') {
        return false;
    }
    let cells = split_markdown_table_cells(trimmed);
    cells.len() >= 2 && cells.iter().any(|c| !c.trim().is_empty())
}

fn is_markdown_table_separator_row(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.contains('|') || !trimmed.contains('-') {
        return false;
    }
    let cells = split_markdown_table_cells(trimmed);
    if cells.len() < 2 {
        return false;
    }
    cells.iter().all(|c| {
        let cell = c.trim();
        let core = cell.trim_start_matches(':').trim_end_matches(':');
        !core.is_empty() && core.bytes().all(|b| b == b'-')
    })
}

fn split_markdown_table_cells(line: &str) -> Vec<String> {
    let mut trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix('|') {
        trimmed = rest;
    }
    if let Some(rest) = trimmed.strip_suffix('|')
        && !rest.ends_with('\\')
    {
        trimmed = rest;
    }
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek() == Some(&'|') {
            chars.next();
            current.push('|');
        } else if ch == '|' {
            cells.push(current.trim().to_string());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    cells.push(current.trim().to_string());
    cells
}

/// 追踪文本片段结束时的未闭合代码围栏语言（如 `Some("rust")` 或 `Some("")`）。
fn trailing_open_code_fence(chunk: &str) -> Option<String> {
    let mut open_lang: Option<String> = None;
    for line in chunk.split('\n') {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("```") {
            if open_lang.is_some() {
                open_lang = None;
            } else {
                let lang = rest.trim().split_whitespace().next().unwrap_or("");
                open_lang = Some(lang.to_string());
            }
        }
    }
    open_lang
}

/// 按 KOOK 单条最大字符长度安全分段，优先按换行切分，绝不在多字节字符中间截断，并自动闭合/续接跨段代码围栏。
pub fn split_kook_message(text: &str, max_chars: usize) -> Vec<String> {
    let limit = max_chars.max(32);
    if text.trim().is_empty() {
        return Vec::new();
    }
    if text.chars().count() <= limit {
        return vec![text.to_string()];
    }

    let mut chunks = Vec::new();
    let mut remaining = text.to_string();
    while !remaining.trim().is_empty() {
        if remaining.chars().count() <= limit {
            chunks.push(remaining);
            break;
        }
        // 为可能补上的代码围栏闭合行 "\n```" 预留 4 字符安全余量
        let soft_limit = limit.saturating_sub(4).max(16);
        let mut split_byte = remaining.len();
        let mut last_newline_byte = None;
        for (count, (idx, ch)) in remaining.char_indices().enumerate() {
            if count >= soft_limit {
                split_byte = idx;
                break;
            }
            if ch == '\n' && count >= soft_limit / 2 {
                last_newline_byte = Some(idx + ch.len_utf8());
            }
        }
        let cut = last_newline_byte.unwrap_or(split_byte);
        let mut head = remaining[..cut].trim_end().to_string();
        let tail = remaining[cut..].trim_start_matches('\n').to_string();

        if let Some(lang) = trailing_open_code_fence(&head)
            && !tail.trim().is_empty()
        {
            head.push_str("\n```");
            let reopen = format!("```{lang}\n");
            remaining = format!("{reopen}{tail}");
        } else {
            remaining = tail;
        }

        if !head.trim().is_empty() {
            chunks.push(head);
        }
    }
    chunks
}

pub fn build_kook_http_client(timeout: Duration) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| anyhow!("初始化 KOOK HTTP 客户端失败：{e}"))
}

/// 调用 KOOK 官方 `GET /api/v3/user/me` 校验 Bot Token 有效性并返回机器人身份。
pub async fn verify_kook_bot_token(
    token: &str,
    api_base_override: Option<&str>,
) -> Result<KookBotIdentity> {
    let clean_token = token.trim();
    if clean_token.is_empty() {
        bail!("请先填写 KOOK Bot Token");
    }
    let client = build_kook_http_client(Duration::from_secs(VERIFY_HTTP_TIMEOUT_SECS))?;
    let base = api_base_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_KOOK_API_BASE)
        .trim_end_matches('/');
    let url = format!("{base}/user/me");
    let resp = client
        .get(&url)
        .header("Authorization", format!("Bot {clean_token}"))
        .send()
        .await
        .map_err(|e| anyhow!("请求 KOOK user/me 失败：{}", redact_kook_secret(&e.without_url().to_string(), clean_token)))?;
    let status = resp.status();
    let body: KookApiResponse<KookUserMe> = resp
        .json()
        .await
        .map_err(|e| anyhow!("解析 KOOK user/me 响应失败：{e}"))?;
    if !status.is_success() || body.code != 0 {
        let msg = if body.message.trim().is_empty() {
            format!("HTTP {status} / code={}", body.code)
        } else {
            body.message
        };
        bail!("KOOK Token 校验失败：{msg}");
    }
    let me = body.data.ok_or_else(|| anyhow!("KOOK user/me 响应缺少 data"))?;
    Ok(KookBotIdentity {
        id: me.id,
        username: me.username,
        identify_num: me.identify_num,
    })
}

async fn fetch_kook_gateway_url(
    client: &reqwest::Client,
    api_base: &str,
    token: &str,
) -> Result<String> {
    let url = format!("{}/gateway/index?compress=0", api_base.trim_end_matches('/'));
    let resp = client
        .get(&url)
        .header("Authorization", format!("Bot {}", token.trim()))
        .send()
        .await
        .map_err(|e| anyhow!("获取 KOOK Gateway 地址失败：{}", redact_kook_secret(&e.without_url().to_string(), token)))?;
    let status = resp.status();
    let body: KookApiResponse<KookGatewayIndex> = resp
        .json()
        .await
        .map_err(|e| anyhow!("解析 KOOK Gateway 响应失败：{e}"))?;
    if !status.is_success() || body.code != 0 {
        bail!("获取 KOOK Gateway 失败：code={} {}", body.code, body.message);
    }
    let gw = body
        .data
        .map(|d| d.url)
        .filter(|u| !u.trim().is_empty())
        .ok_or_else(|| anyhow!("KOOK Gateway 地址为空"))?;
    Ok(gw)
}

pub fn format_kook_sender_name(author: Option<&KookAuthor>, author_id: &str) -> String {
    if let Some(a) = author {
        if !a.nickname.trim().is_empty() {
            return a.nickname.trim().to_string();
        }
        if !a.username.trim().is_empty() {
            if !a.identify_num.trim().is_empty() {
                return format!("{}#{}", a.username.trim(), a.identify_num.trim());
            }
            return a.username.trim().to_string();
        }
    }
    format!("KOOK 用户 {author_id}")
}

/// 清除 KMarkdown 中指向机器人自身的 `(met)<bot_id>(met)` 提及标记。
pub fn strip_kook_bot_mention(content: &str, bot_id: &str) -> String {
    let clean_bot = bot_id.trim();
    if clean_bot.is_empty() {
        return content.trim().to_string();
    }
    let tag = format!("(met){clean_bot}(met)");
    content.replace(&tag, " ").trim().to_string()
}

/// 清洗 KOOK KMarkdown 专有语法标记，输出干净可读正文（保留代码块内部原样）。
/// 支持：`(met)bot_id(met)` 剥离、`(met)all/here/uid(met)`、`(chn)cid(chn)`、`(rol)rid(rol)`、
/// `(emj)name(emj)[id]`、`(spl)text(spl)`、`(ins)text(ins)`、`(font)text(font)[theme]`。
pub fn clean_kook_kmarkdown(content: &str, bot_id: &str) -> String {
    if content.trim().is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(content.len());
    let mut rest = content;
    while let Some(fence_pos) = rest.find("```") {
        let before = &rest[..fence_pos];
        out.push_str(&clean_kook_kmarkdown_segment(before, bot_id));
        let after_open = &rest[fence_pos + 3..];
        if let Some(close_rel) = after_open.find("```") {
            let block_end = fence_pos + 3 + close_rel + 3;
            out.push_str(&rest[fence_pos..block_end]);
            rest = &rest[block_end..];
        } else {
            out.push_str(&rest[fence_pos..]);
            rest = "";
            break;
        }
    }
    if !rest.is_empty() {
        out.push_str(&clean_kook_kmarkdown_segment(rest, bot_id));
    }
    // 清理被剥离 @ 提及后残留的行首尾多余空格，但保留换行结构
    let cleaned_lines: Vec<String> = out
        .split('\n')
        .map(|l| l.trim_end().to_string())
        .collect();
    cleaned_lines.join("\n").trim().to_string()
}

fn clean_kook_kmarkdown_segment(segment: &str, bot_id: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    let mut rest = segment;
    while let Some(tick_pos) = rest.find('`') {
        let before = &rest[..tick_pos];
        out.push_str(&clean_kook_kmarkdown_plain(before, bot_id));
        let after_tick = &rest[tick_pos + 1..];
        if let Some(close_rel) = after_tick.find('`') {
            let end = tick_pos + 1 + close_rel + 1;
            out.push_str(&rest[tick_pos..end]);
            rest = &rest[end..];
        } else {
            out.push_str(&rest[tick_pos..]);
            rest = "";
            break;
        }
    }
    if !rest.is_empty() {
        out.push_str(&clean_kook_kmarkdown_plain(rest, bot_id));
    }
    out
}

fn clean_kook_kmarkdown_plain(raw: &str, bot_id: &str) -> String {
    let clean_bot = bot_id.trim();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    let bytes = raw.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'(' {
            let slice = &raw[i..];
            if let Some((replacement, consumed)) = parse_kook_kmd_tag(slice, clean_bot) {
                out.push_str(&replacement);
                i += consumed;
                continue;
            }
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    // 压缩连续双空格（保留缩进和换行）
    let mut collapsed = String::with_capacity(out.len());
    let mut prev_space = false;
    for ch in out.chars() {
        if ch == ' ' {
            if !prev_space {
                collapsed.push(' ');
            }
            prev_space = true;
        } else {
            prev_space = false;
            collapsed.push(ch);
        }
    }
    collapsed
}

fn parse_kook_kmd_tag(slice: &str, bot_id: &str) -> Option<(String, usize)> {
    const TAGS: &[&str] = &["met", "chn", "rol", "emj", "spl", "ins", "font"];
    for &tag in TAGS {
        let marker = format!("({tag})");
        if let Some(after_open) = slice.strip_prefix(&marker)
            && let Some(close_rel) = after_open.find(&marker)
        {
            let inner = &after_open[..close_rel];
            let mut consumed = marker.len() + close_rel + marker.len();
            // (emj)name(emj)[id] 与 (font)text(font)[theme] 后紧跟可选的 [...]
            if matches!(tag, "emj" | "font")
                && let Some(after_close) = slice[consumed..].strip_prefix('[')
                && let Some(bracket_end) = after_close.find(']')
            {
                consumed += 1 + bracket_end + 1;
            }
            let replacement = match tag {
                "met" => {
                    let target = inner.trim();
                    if !bot_id.is_empty() && target == bot_id {
                        " ".to_string()
                    } else if target.eq_ignore_ascii_case("all") {
                        "@全体成员".to_string()
                    } else if target.eq_ignore_ascii_case("here") {
                        "@在线成员".to_string()
                    } else if target.is_empty() {
                        String::new()
                    } else {
                        format!("@{target}")
                    }
                }
                "chn" => {
                    let cid = inner.trim();
                    if cid.is_empty() {
                        String::new()
                    } else {
                        format!("#频道{cid}")
                    }
                }
                "rol" => {
                    let rid = inner.trim();
                    if rid.is_empty() {
                        String::new()
                    } else {
                        format!("@角色{rid}")
                    }
                }
                "emj" => {
                    let name = inner.trim();
                    if name.is_empty() {
                        String::new()
                    } else {
                        format!("[{name}]")
                    }
                }
                "spl" | "ins" | "font" => inner.to_string(),
                _ => String::new(),
            };
            return Some((replacement, consumed));
        }
    }
    None
}

fn format_human_file_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn format_kook_media_summary(
    kind: &str,
    name: Option<&str>,
    size_bytes: Option<u64>,
    url: Option<&str>,
) -> Option<String> {
    let label = match kind.to_ascii_lowercase().as_str() {
        "audio" | "voice" => "语音",
        "video" => "视频",
        _ => "文件",
    };
    let clean_name = name.map(str::trim).filter(|s| !s.is_empty());
    let clean_url = url.map(str::trim).filter(|s| !s.is_empty());
    let size_part = size_bytes
        .filter(|&n| n > 0)
        .map(|n| format!("（{}）", format_human_file_size(n)))
        .unwrap_or_default();
    match (clean_name, clean_url) {
        (Some(n), Some(u)) => Some(format!("【{label}】{n}{size_part} ({u})")),
        (Some(n), None) => Some(format!("【{label}】{n}{size_part}")),
        (None, Some(u)) => Some(format!("【{label}】{u}{size_part}")),
        (None, None) => None,
    }
}

fn extract_kook_attachments(
    attachments: Option<&Value>,
    fallback_kind: Option<&str>,
    fallback_url: Option<&str>,
    texts: &mut Vec<String>,
    images: &mut Vec<IncomingImage>,
    quoted: bool,
) {
    let mut found_non_image = false;
    if let Some(att) = attachments {
        let items: Vec<&Value> = match att {
            Value::Array(arr) => arr.iter().collect(),
            Value::Object(_) => vec![att],
            _ => Vec::new(),
        };
        for item in items {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let kind = obj
                .get("type")
                .and_then(Value::as_str)
                .or(fallback_kind)
                .unwrap_or("");
            let url = obj
                .get("url")
                .or_else(|| obj.get("src"))
                .and_then(Value::as_str)
                .or(fallback_url);
            if kind.eq_ignore_ascii_case("image") {
                push_kook_image_url(images, url, None, quoted);
            } else if matches!(
                kind.to_ascii_lowercase().as_str(),
                "file" | "video" | "audio" | "voice"
            ) {
                let name = obj
                    .get("name")
                    .or_else(|| obj.get("title"))
                    .and_then(Value::as_str);
                let size = obj.get("size").and_then(Value::as_u64);
                if let Some(summary) = format_kook_media_summary(kind, name, size, url) {
                    texts.push(if quoted {
                        format!("【引用消息】{summary}")
                    } else {
                        summary
                    });
                    found_non_image = true;
                }
            }
        }
    }
    if !found_non_image
        && let Some(kind) = fallback_kind
        && let Some(summary) = format_kook_media_summary(kind, None, None, fallback_url)
    {
        texts.push(if quoted {
            format!("【引用消息】{summary}")
        } else {
            summary
        });
    }
}

fn push_kook_image_url(
    images: &mut Vec<IncomingImage>,
    raw_url: Option<&str>,
    fallback_url: Option<&str>,
    quoted: bool,
) {
    let picked = raw_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| fallback_url.map(str::trim).filter(|s| !s.is_empty()));
    if let Some(url) = picked {
        images.push(IncomingImage {
            url: url.to_string(),
            key: None,
            quoted,
        });
    }
}

fn extract_kook_card_text_node(
    node: &Value,
    bot_id: &str,
    texts: &mut Vec<String>,
    images: &mut Vec<IncomingImage>,
    quoted: bool,
) {
    let Some(obj) = node.as_object() else {
        if let Some(s) = node.as_str() {
            let cleaned = clean_kook_kmarkdown(s, bot_id);
            if !cleaned.is_empty() {
                texts.push(cleaned);
            }
        }
        return;
    };
    let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "image" => {
            push_kook_image_url(
                images,
                obj.get("src").and_then(Value::as_str),
                obj.get("fallbackUrl")
                    .or_else(|| obj.get("fallback_url"))
                    .and_then(Value::as_str),
                quoted,
            );
        }
        "button" => {
            let mut label_parts = Vec::new();
            if let Some(t) = obj.get("text") {
                extract_kook_card_text_node(t, bot_id, &mut label_parts, images, quoted);
            }
            let label = label_parts.join(" ").trim().to_string();
            let click = obj.get("click").and_then(Value::as_str).unwrap_or("");
            let value = obj
                .get("value")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if click == "link" {
                if let (false, Some(url)) = (label.is_empty(), value) {
                    texts.push(format!("[{label}]({url})"));
                } else if let Some(url) = value {
                    texts.push(url.to_string());
                } else if !label.is_empty() {
                    texts.push(label);
                }
            } else if !label.is_empty() {
                texts.push(label);
            }
        }
        "paragraph" => {
            if let Some(fields) = obj.get("fields").and_then(Value::as_array) {
                for field in fields {
                    extract_kook_card_text_node(field, bot_id, texts, images, quoted);
                }
            }
        }
        "plain-text" | "kmarkdown" | "" => {
            if let Some(raw) = obj.get("content").and_then(Value::as_str) {
                let cleaned = clean_kook_kmarkdown(raw, bot_id);
                if !cleaned.is_empty() {
                    texts.push(cleaned);
                }
            }
        }
        _ => {
            if let Some(raw) = obj.get("content").and_then(Value::as_str) {
                let cleaned = clean_kook_kmarkdown(raw, bot_id);
                if !cleaned.is_empty() {
                    texts.push(cleaned);
                }
            }
        }
    }
    if let Some(elements) = obj.get("elements").and_then(Value::as_array) {
        for el in elements {
            extract_kook_card_text_node(el, bot_id, texts, images, quoted);
        }
    }
}

fn extract_kook_card_module(
    module: &Value,
    bot_id: &str,
    texts: &mut Vec<String>,
    images: &mut Vec<IncomingImage>,
    quoted: bool,
) {
    let Some(obj) = module.as_object() else {
        return;
    };
    let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "divider" => {}
        "header" | "section" => {
            if let Some(text) = obj.get("text") {
                extract_kook_card_text_node(text, bot_id, texts, images, quoted);
            }
            if let Some(accessory) = obj.get("accessory") {
                let acc_type = accessory.get("type").and_then(Value::as_str).unwrap_or("");
                if acc_type == "image" || acc_type == "button" {
                    extract_kook_card_text_node(accessory, bot_id, texts, images, quoted);
                }
            }
        }
        "container" | "image-group" | "context" | "action-group" => {
            if let Some(elements) = obj.get("elements").and_then(Value::as_array) {
                for el in elements {
                    extract_kook_card_text_node(el, bot_id, texts, images, quoted);
                }
            }
        }
        "image" => {
            extract_kook_card_text_node(module, bot_id, texts, images, quoted);
        }
        "file" | "audio" | "video" => {
            let title = obj
                .get("title")
                .or_else(|| obj.get("name"))
                .and_then(Value::as_str);
            let src = obj
                .get("src")
                .or_else(|| obj.get("url"))
                .and_then(Value::as_str);
            let size = obj.get("size").and_then(Value::as_u64);
            if let Some(summary) = format_kook_media_summary(kind, title, size, src) {
                texts.push(summary);
            }
        }
        "countdown" => {
            if let Some(end_time) = obj.get("endTime").and_then(Value::as_i64) {
                texts.push(format!("【倒计时】结束时间戳 {end_time}"));
            } else {
                texts.push("【倒计时】".into());
            }
        }
        "invite" => {
            if let Some(code) = obj.get("code").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                texts.push(format!("【邀请链接】{code}"));
            } else {
                texts.push("【邀请链接】".into());
            }
        }
        _ => {
            if let Some(text) = obj.get("text") {
                extract_kook_card_text_node(text, bot_id, texts, images, quoted);
            }
            if let Some(elements) = obj.get("elements").and_then(Value::as_array) {
                for el in elements {
                    extract_kook_card_text_node(el, bot_id, texts, images, quoted);
                }
            }
        }
    }
}

/// 解析 KOOK CardMessage（`type=10`）中的文本、链接按钮、媒体附件与嵌套图片，永不向前端或 AI 泄露原始卡片 JSON。
pub fn parse_kook_card_message(
    raw_content: &str,
    bot_id: &str,
    quoted: bool,
) -> (String, Vec<IncomingImage>) {
    let trimmed = raw_content.trim();
    if trimmed.is_empty() {
        return (String::new(), Vec::new());
    }
    let Ok(parsed) = serde_json::from_str::<Value>(trimmed) else {
        return (clean_kook_kmarkdown(trimmed, bot_id), Vec::new());
    };

    let cards: Vec<&Value> = match &parsed {
        Value::Array(arr) => arr.iter().collect(),
        Value::Object(_) => vec![&parsed],
        _ => return (clean_kook_kmarkdown(trimmed, bot_id), Vec::new()),
    };

    let mut texts = Vec::new();
    let mut images = Vec::new();
    let mut saw_card_structure = false;

    for card in cards {
        let Some(obj) = card.as_object() else {
            continue;
        };
        if let Some(modules) = obj.get("modules").and_then(Value::as_array) {
            saw_card_structure = true;
            for module in modules {
                extract_kook_card_module(module, bot_id, &mut texts, &mut images, quoted);
            }
        } else if obj.get("type").is_some() {
            saw_card_structure = true;
            extract_kook_card_module(card, bot_id, &mut texts, &mut images, quoted);
        }
    }

    if texts.is_empty() && !images.is_empty() {
        return ("【图片】".to_string(), images);
    }
    if !texts.is_empty() {
        return (texts.join("\n"), images);
    }
    if saw_card_structure {
        return ("【卡片消息】".to_string(), images);
    }
    (trimmed.to_string(), Vec::new())
}

fn parse_kook_quote(
    quote: &Value,
    bot_id: &str,
    texts: &mut Vec<String>,
    images: &mut Vec<IncomingImage>,
) {
    let Some(obj) = quote.as_object() else {
        return;
    };
    let q_type = obj.get("type").and_then(Value::as_i64).unwrap_or(1);
    let q_content = obj
        .get("content")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    match q_type {
        1 | 9 => {
            let cleaned = clean_kook_kmarkdown(q_content, bot_id);
            if !cleaned.is_empty() {
                texts.push(format!("【引用消息】{cleaned}"));
            }
            extract_kook_attachments(obj.get("attachments"), None, None, texts, images, true);
        }
        2 => {
            if !q_content.is_empty() {
                push_kook_image_url(images, Some(q_content), None, true);
            }
        }
        3 => {
            extract_kook_attachments(
                obj.get("attachments"),
                Some("video"),
                (!q_content.is_empty()).then_some(q_content),
                texts,
                images,
                true,
            );
        }
        4 => {
            extract_kook_attachments(
                obj.get("attachments"),
                Some("file"),
                (!q_content.is_empty()).then_some(q_content),
                texts,
                images,
                true,
            );
        }
        8 => {
            extract_kook_attachments(
                obj.get("attachments"),
                Some("audio"),
                (!q_content.is_empty()).then_some(q_content),
                texts,
                images,
                true,
            );
        }
        10 => {
            let (card_text, card_images) = parse_kook_card_message(q_content, bot_id, true);
            if !card_text.is_empty() && card_text != "【图片】" {
                texts.push(format!("【引用消息】{card_text}"));
            }
            images.extend(card_images);
        }
        _ => {}
    }
}

/// 将 KOOK Gateway `s=0` 事件解析为统一 `InboundMessage`（忽略系统事件与机器人自身消息）。
pub fn parse_kook_event(
    data: &KookEventData,
    bot_id: &str,
) -> Option<InboundMessage> {
    parse_kook_event_inner(data, bot_id, false)
}

fn parse_kook_event_inner(data: &KookEventData, bot_id: &str, history: bool) -> Option<InboundMessage> {
    // 忽略系统事件 (255) 与系统账号 ("1")
    if data.msg_type == 255 || data.author_id.trim().is_empty() || data.author_id == "1" {
        return None;
    }
    if !history && !bot_id.is_empty() && data.author_id == bot_id {
        return None;
    }
    if !history && data.extra.author.as_ref().is_some_and(|a| a.bot) {
        return None;
    }

    let chat_type = match data.channel_type.trim().to_ascii_uppercase().as_str() {
        "PERSON" => ChatType::Dm,
        "GROUP" => ChatType::Group,
        _ => return None,
    };

    let mut texts = Vec::new();
    let mut images = Vec::new();
    if let Some(ref quote) = data.extra.quote {
        parse_kook_quote(quote, bot_id, &mut texts, &mut images);
    }

    let raw_content = data.content.trim();
    match data.msg_type {
        // 1=文字, 9=KMarkdown
        1 | 9 => {
            let cleaned = clean_kook_kmarkdown(raw_content, bot_id);
            if !cleaned.is_empty() {
                texts.push(cleaned);
            }
            extract_kook_attachments(
                data.extra.attachments.as_ref(),
                None,
                None,
                &mut texts,
                &mut images,
                false,
            );
        }
        // 2=图片（content 为 KOOK CDN 图片 URL）
        2 => {
            if !raw_content.is_empty() {
                push_kook_image_url(&mut images, Some(raw_content), None, false);
            }
        }
        // 3=视频
        3 => {
            extract_kook_attachments(
                data.extra.attachments.as_ref(),
                Some("video"),
                (!raw_content.is_empty()).then_some(raw_content),
                &mut texts,
                &mut images,
                false,
            );
        }
        // 4=文件附件
        4 => {
            extract_kook_attachments(
                data.extra.attachments.as_ref(),
                Some("file"),
                (!raw_content.is_empty()).then_some(raw_content),
                &mut texts,
                &mut images,
                false,
            );
        }
        // 8=语音/音频
        8 => {
            extract_kook_attachments(
                data.extra.attachments.as_ref(),
                Some("audio"),
                (!raw_content.is_empty()).then_some(raw_content),
                &mut texts,
                &mut images,
                false,
            );
        }
        // 10=卡片消息：解析文本、链接、媒体附件与嵌套图片
        10 => {
            let (card_text, card_images) = parse_kook_card_message(raw_content, bot_id, false);
            if !card_text.is_empty() && !(card_text == "【图片】" && !texts.is_empty()) {
                texts.push(card_text);
            }
            images.extend(card_images);
        }
        _ => return None,
    }

    if texts.is_empty() && !images.is_empty() {
        texts.push("【图片】".into());
    }
    let content = texts.join("\n");
    if content.is_empty() {
        return None;
    }

    let sender_id = format!("kook_{}", data.author_id.trim());
    let chat_id = match chat_type {
        ChatType::Dm => sender_id.clone(),
        ChatType::Group => {
            let tid = data.target_id.trim();
            if tid.is_empty() {
                return None;
            }
            format!("kook_{tid}")
        }
    };

    let is_mentioned = match chat_type {
        ChatType::Dm => true,
        ChatType::Group => {
            let mention_tag = format!("(met){bot_id}(met)");
            (!bot_id.is_empty()
                && (data.extra.mention.iter().any(|m| m == bot_id)
                    || data.content.contains(&mention_tag)))
                || (!bot_id.is_empty() && data.extra.quote.as_ref()
                    .and_then(|q|q.pointer("/author/id")).and_then(Value::as_str)==Some(bot_id))
        }
    };

    let sender_name = format_kook_sender_name(data.extra.author.as_ref(), &data.author_id);
    let chat_name = match chat_type {
        ChatType::Dm => sender_name.clone(),
        ChatType::Group => {
            let cname = data.extra.channel_name.trim();
            if cname.is_empty() {
                format!("KOOK 频道 {}", data.target_id.trim())
            } else {
                format!("#{cname}")
            }
        }
    };

    let msg_id = if data.msg_id.trim().is_empty() {
        format!("kook-{}", uuid::Uuid::new_v4())
    } else {
        format!("kook:{}", data.msg_id.trim())
    };
    let direct_sent_ms = (chat_type == ChatType::Dm && data.msg_timestamp > 0)
        .then_some(data.msg_timestamp);

    Some(InboundMessage {
        attachments:vec![], quote:None,
        msg_uid: msg_id,
        channel: "kook".into(),
        bot_id: None,
        channel_id: None,
        chat_type,
        chat_id,
        chat_display_name: Some(chat_name),
        sender_id,
        sender_name,
        content,
        is_mentioned,
        explicit_trust_tier: None,
        images,
        direct_sent_ms,
    })
}

/// HTTP history is normalized through the same media/card/quote parser as live events.
fn parse_history_item(item: &Value, target: &str, bot_id: &str) -> Option<crate::HistoryMessage> {
    let id=item.get("id")?.as_str()?.trim();
    let created_at=item.get("create_at")?.as_i64()?;
    if id.is_empty() || id.len()>128 || created_at<=0 {return None;}
    let data:KookEventData=serde_json::from_value(json!({
        "channel_type":"GROUP", "target_id":target, "type":item.get("type")?,
        "content":item.get("content")?, "msg_id":id, "msg_timestamp":created_at,
        "author_id":item.pointer("/author/id")?,
        "extra":{"author":item.get("author"),"mention":item.get("mention").cloned().unwrap_or(json!([])),
            "quote":item.get("quote"),"attachments":item.get("attachments")}
    })).ok()?;
    Some(crate::HistoryMessage {message:parse_kook_event_inner(&data,bot_id,true)?,created_at,outgoing:data.author_id==bot_id})
}

async fn fetch_channel_history(http: &reqwest::Client, api_base: &str, token: &str, bot_id: &str, target: &str, limit: usize) -> Result<Vec<crate::HistoryMessage>> {
    anyhow::ensure!((1..=500).contains(&limit),"历史条数须为 1～500");
    let target=parse_kook_target_id(target)?;
    let mut cursor=String::new();
    let mut seen=std::collections::HashSet::new();
    let mut items=Vec::new();
    let mut fetched=0;
    // At most ten pages even if the server repeats a cursor or sends malformed entries.
    for _ in 0..10 {
        let size=(limit-fetched).min(50);
        let mut query=vec![("target_id",target.clone()),("page_size",size.to_string())];
        if !cursor.is_empty() {query.push(("msg_id",cursor.clone()));query.push(("flag","before".into()));}
        let mut response=http.get(format!("{}/message/list",api_base.trim_end_matches('/')))
            .header("Authorization",format!("Bot {token}")).query(&query).timeout(Duration::from_secs(15))
            .send().await.map_err(|_|anyhow!("KOOK 历史请求失败"))?;
        anyhow::ensure!(response.status().is_success(),"KOOK 历史请求返回 HTTP {}",response.status().as_u16());
        let mut bytes=Vec::new();
        while let Some(chunk)=response.chunk().await.map_err(|_|anyhow!("KOOK 历史响应中断"))? {
            anyhow::ensure!(bytes.len()+chunk.len()<=4*1024*1024,"KOOK 历史响应超限");bytes.extend(chunk);
        }
        let body:Value=serde_json::from_slice(&bytes).map_err(|_|anyhow!("KOOK 历史响应格式无效"))?;
        anyhow::ensure!(body["code"].as_i64()==Some(0),"KOOK 历史读取被拒绝，请检查频道权限（code={}）",body["code"].as_i64().unwrap_or(-1));
        let page=body.pointer("/data/items").and_then(Value::as_array).ok_or_else(||anyhow!("KOOK 历史缺少消息列表"))?;
        if page.is_empty() {break;}
        let mut ordered=page.iter().collect::<Vec<_>>();
        ordered.sort_by_key(|v|(v["create_at"].as_i64().unwrap_or(0),v["id"].as_str().unwrap_or("")));
        let next=ordered.first().and_then(|v|v["id"].as_str()).unwrap_or("").to_string();
        let mut new_ids=0;
        for item in ordered.into_iter().rev().take(size) {
            let Some(id)=item["id"].as_str().filter(|s|!s.is_empty()) else {continue;};
            if !seen.insert(id.to_string()) {continue;}
            new_ids+=1; fetched+=1;
            if let Some(msg)=parse_history_item(item,&target,bot_id) {items.push(msg);}
        }
        if fetched>=limit || page.len()<size || next.is_empty() || next==cursor || new_ids==0 {break;}
        cursor=next;
    }
    items.sort_by(|a,b|(a.created_at,&a.message.msg_uid).cmp(&(b.created_at,&b.message.msg_uid)));
    Ok(items)
}

#[derive(Clone)]
struct StreamSlot {
    msg_id: String,
    chat_type: ChatType,
    last_edit: Instant,
    last_content: String,
}

#[derive(Clone)]
struct KookCredentials {
    token: String,
    api_base: String,
    http: reqwest::Client,
}

/// KOOK（开黑啦）官方 WebSocket 长连接入口适配器。
pub struct KookChannel {
    online: Arc<AtomicBool>,
    runtime_status: Arc<Mutex<ChannelRuntimeStatus>>,
    creds: Arc<Mutex<Option<KookCredentials>>>,
    streams: Arc<Mutex<HashMap<String, StreamSlot>>>,
    stop_tx: Arc<Mutex<Option<watch::Sender<bool>>>>,
    task: Arc<Mutex<Option<JoinHandle<()>>>>,
    api_base_override: Option<String>,
}

impl Default for KookChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl KookChannel {
    pub fn new() -> Self {
        Self {
            online: Arc::new(AtomicBool::new(false)),
            runtime_status: Arc::new(Mutex::new(ChannelRuntimeStatus::default())),
            creds: Arc::new(Mutex::new(None)),
            streams: Arc::new(Mutex::new(HashMap::new())),
            stop_tx: Arc::new(Mutex::new(None)),
            task: Arc::new(Mutex::new(None)),
            api_base_override: None,
        }
    }

    pub fn with_api_base(api_base: impl Into<String>) -> Self {
        let mut ch = Self::new();
        ch.api_base_override = Some(api_base.into());
        ch
    }

    fn set_status(&self, online: bool, bot_username: Option<String>, last_error: Option<String>) {
        self.online.store(online, Ordering::SeqCst);
        let mut st = self.runtime_status.lock().unwrap();
        st.online = online;
        if bot_username.is_some() {
            st.bot_username = bot_username;
        }
        st.last_error = last_error;
    }

    pub async fn start_channel(
        &self,
        cfg: BotChannelConfig,
        on_inbound: InboundCallback,
    ) -> Result<()> {
        self.stop().await;

        let token = cfg.secret.trim().to_string();
        if token.is_empty() {
            self.set_status(false, None, Some("未配置 KOOK Bot Token".into()));
            bail!("未配置 KOOK Bot Token");
        }

        let api_base = self
            .api_base_override
            .clone()
            .unwrap_or_else(|| DEFAULT_KOOK_API_BASE.to_string());
        let http = build_kook_http_client(Duration::from_secs(SEND_HTTP_TIMEOUT_SECS))?;
        *self.creds.lock().unwrap() = Some(KookCredentials {
            token: token.clone(),
            api_base: api_base.clone(),
            http: http.clone(),
        });

        let (tx, mut rx) = watch::channel(false);
        *self.stop_tx.lock().unwrap() = Some(tx);

        let online_flag = self.online.clone();
        let status_slot = self.runtime_status.clone();
        let cached_name = cfg.bot_username.trim().to_string();
        if !cached_name.is_empty() {
            self.runtime_status.lock().unwrap().bot_username = Some(cached_name);
        }

        let handle = tokio::spawn(async move {
            let mut backoff_secs = 2u64;
            let mut session_id: Option<String> = None;
            let mut last_sn: i64 = 0;

            loop {
                if *rx.borrow() {
                    break;
                }

                // 1. 校验身份并获取机器人 user_id
                let identity = match verify_kook_bot_token(&token, Some(&api_base)).await {
                    Ok(id) => {
                        let tag = id.display_tag();
                        {
                            let mut st = status_slot.lock().unwrap();
                            st.bot_username = Some(tag);
                        }
                        id
                    }
                    Err(e) => {
                        online_flag.store(false, Ordering::SeqCst);
                        {
                            let mut st = status_slot.lock().unwrap();
                            st.online = false;
                            st.last_error = Some(e.to_string());
                        }
                        warn!("KOOK Bot 鉴权失败，{backoff_secs}s 后重试: {e}");
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                            _ = rx.changed() => { break; }
                        }
                        backoff_secs = (backoff_secs * 2).min(60);
                        continue;
                    }
                };

                // 2. 获取 Gateway WebSocket 地址
                let mut ws_url = match fetch_kook_gateway_url(&http, &api_base, &token).await {
                    Ok(u) => u,
                    Err(e) => {
                        online_flag.store(false, Ordering::SeqCst);
                        {
                            let mut st = status_slot.lock().unwrap();
                            st.online = false;
                            st.last_error = Some(e.to_string());
                        }
                        warn!("获取 KOOK Gateway 失败，{backoff_secs}s 后重试: {e}");
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                            _ = rx.changed() => { break; }
                        }
                        backoff_secs = (backoff_secs * 2).min(60);
                        continue;
                    }
                };

                if let Some(ref sid) = session_id {
                    let sep = if ws_url.contains('?') { '&' } else { '?' };
                    ws_url = format!("{ws_url}{sep}resume=1&sn={last_sn}&session_id={sid}");
                }

                // 3. 建立 WebSocket 长连接
                let ws_stream = match connect_async(&ws_url).await {
                    Ok((ws, _)) => ws,
                    Err(e) => {
                        let msg = format!(
                            "连接 KOOK WebSocket 失败：{}",
                            redact_kook_secret(&e.to_string(), &token)
                        );
                        online_flag.store(false, Ordering::SeqCst);
                        {
                            let mut st = status_slot.lock().unwrap();
                            st.online = false;
                            st.last_error = Some(msg.clone());
                        }
                        warn!("{msg}，{backoff_secs}s 后重连");
                        session_id = None;
                        last_sn = 0;
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                            _ = rx.changed() => { break; }
                        }
                        backoff_secs = (backoff_secs * 2).min(60);
                        continue;
                    }
                };

                let (mut ws_sink, mut ws_read) = ws_stream.split();
                let mut hb_interval =
                    tokio::time::interval(Duration::from_secs(HEARTBEAT_INTERVAL_SECS));
                hb_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                hb_interval.tick().await; // 跳过首次立即触发
                let mut waiting_pong = false;
                let mut reset_session = false;

                loop {
                    tokio::select! {
                        _ = rx.changed() => {
                            let _ = ws_sink.close().await;
                            online_flag.store(false, Ordering::SeqCst);
                            status_slot.lock().unwrap().online = false;
                            return;
                        }
                        _ = hb_interval.tick() => {
                            if waiting_pong {
                                warn!("KOOK WebSocket 心跳 PONG 超时，准备重连");
                                break;
                            }
                            let ping = json!({ "s": 2, "sn": last_sn }).to_string();
                            if ws_sink.send(WsMessage::Text(ping.into())).await.is_err() {
                                break;
                            }
                            waiting_pong = true;
                        }
                        frame = ws_read.next() => {
                            let Some(frame_res) = frame else {
                                break;
                            };
                            let msg = match frame_res {
                                Ok(m) => m,
                                Err(e) => {
                                    warn!("KOOK WebSocket 读取异常: {e}");
                                    break;
                                }
                            };
                            let text = match msg {
                                WsMessage::Text(t) => t.to_string(),
                                WsMessage::Ping(p) => {
                                    let _ = ws_sink.send(WsMessage::Pong(p)).await;
                                    continue;
                                }
                                WsMessage::Close(_) => break,
                                _ => continue,
                            };
                            let Ok(val) = serde_json::from_str::<Value>(&text) else {
                                continue;
                            };
                            let sig = val.get("s").and_then(Value::as_i64).unwrap_or(-1);
                            match sig {
                                // HELLO
                                1 => {
                                    let code = val.pointer("/d/code").and_then(Value::as_i64).unwrap_or(-1);
                                    if code == 0 {
                                        if let Some(sid) = val.pointer("/d/session_id").and_then(Value::as_str) {
                                            session_id = Some(sid.to_string());
                                        }
                                        backoff_secs = 2;
                                        online_flag.store(true, Ordering::SeqCst);
                                        {
                                            let mut st = status_slot.lock().unwrap();
                                            st.online = true;
                                            st.last_error = None;
                                        }
                                        info!("KOOK 机器人 {} 长连接已上线", identity.display_tag());
                                    } else {
                                        let err_msg = format!("KOOK HELLO 握手失败：code={code}");
                                        online_flag.store(false, Ordering::SeqCst);
                                        {
                                            let mut st = status_slot.lock().unwrap();
                                            st.online = false;
                                            st.last_error = Some(err_msg.clone());
                                        }
                                        warn!("{err_msg}");
                                        reset_session = true;
                                        break;
                                    }
                                }
                                // EVENT
                                0 => {
                                    if let Some(sn) = val.get("sn").and_then(Value::as_i64)
                                        && sn > last_sn
                                    {
                                        last_sn = sn;
                                    }
                                    if let Some(d) = val.get("d")
                                        && let Ok(ev) = serde_json::from_value::<KookEventData>(d.clone())
                                        && let Some(inbound) = parse_kook_event(&ev, &identity.id)
                                    {
                                        on_inbound(inbound);
                                    }
                                }
                                // PONG
                                3 => {
                                    waiting_pong = false;
                                }
                                // RECONNECT
                                5 => {
                                    warn!("KOOK Gateway 下发 RECONNECT 指令，清理会话并重连");
                                    reset_session = true;
                                    break;
                                }
                                // RESUME_ACK
                                6 => {
                                    backoff_secs = 2;
                                    online_flag.store(true, Ordering::SeqCst);
                                    {
                                        let mut st = status_slot.lock().unwrap();
                                        st.online = true;
                                        st.last_error = None;
                                    }
                                    info!("KOOK 长连接会话已无损恢复");
                                }
                                _ => {}
                            }
                        }
                    }
                }

                online_flag.store(false, Ordering::SeqCst);
                status_slot.lock().unwrap().online = false;
                if reset_session {
                    session_id = None;
                    last_sn = 0;
                }
                if *rx.borrow() {
                    break;
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                    _ = rx.changed() => { break; }
                }
                backoff_secs = (backoff_secs * 2).min(60);
            }
        });

        *self.task.lock().unwrap() = Some(handle);
        Ok(())
    }

    fn get_creds(&self) -> Result<KookCredentials> {
        self.creds
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| anyhow!("KOOK 渠道尚未初始化"))
    }

    async fn create_message(
        &self,
        chat_type: ChatType,
        raw_target_id: &str,
        msg_type: i64,
        content: &str,
    ) -> Result<String> {
        let creds = self.get_creds()?;
        let target_id = parse_kook_target_id(raw_target_id)?;
        let endpoint = match chat_type {
            ChatType::Dm => "direct-message/create",
            ChatType::Group => "message/create",
        };
        let url = format!("{}/{endpoint}", creds.api_base.trim_end_matches('/'));
        let resp = creds
            .http
            .post(&url)
            .header("Authorization", format!("Bot {}", creds.token))
            .json(&json!({
                "type": msg_type,
                "target_id": target_id,
                "content": content,
            }))
            .send()
            .await
            .map_err(|e| {
                anyhow!(
                    "发送 KOOK 消息失败：{}",
                    redact_kook_secret(&e.without_url().to_string(), &creds.token)
                )
            })?;
        let status = resp.status();
        let body: KookApiResponse<KookMsgCreateResp> = resp
            .json()
            .await
            .map_err(|e| anyhow!("解析 KOOK 发信响应失败：{e}"))?;
        if !status.is_success() || body.code != 0 {
            bail!("发送 KOOK 消息失败：code={} {}", body.code, body.message);
        }
        Ok(body.data.map(|d| d.msg_id).unwrap_or_default())
    }

    async fn update_message(
        &self,
        chat_type: ChatType,
        msg_id: &str,
        content: &str,
    ) -> Result<()> {
        let creds = self.get_creds()?;
        let endpoint = match chat_type {
            ChatType::Dm => "direct-message/update",
            ChatType::Group => "message/update",
        };
        let url = format!("{}/{endpoint}", creds.api_base.trim_end_matches('/'));
        let resp = creds
            .http
            .post(&url)
            .header("Authorization", format!("Bot {}", creds.token))
            .json(&json!({
                "msg_id": msg_id,
                "content": content,
            }))
            .send()
            .await
            .map_err(|e| {
                anyhow!(
                    "更新 KOOK 消息失败：{}",
                    redact_kook_secret(&e.without_url().to_string(), &creds.token)
                )
            })?;
        let status = resp.status();
        let body: KookApiResponse<Value> = resp
            .json()
            .await
            .map_err(|e| anyhow!("解析 KOOK 更新响应失败：{e}"))?;
        if !status.is_success() || body.code != 0 {
            bail!("更新 KOOK 消息失败：code={} {}", body.code, body.message);
        }
        Ok(())
    }

    async fn upload_asset(&self, filename: &str, bytes: Vec<u8>) -> Result<String> {
        let creds = self.get_creds()?;
        let url = format!("{}/asset/create", creds.api_base.trim_end_matches('/'));
        let clean_name = if filename.trim().is_empty() {
            "image.png".to_string()
        } else {
            filename.trim().to_string()
        };
        let detected_mime = crate::detect_image_format(&bytes).map(|f| f.mime_type());
        let part = match detected_mime {
            Some(mime) => Part::bytes(bytes)
                .file_name(clean_name)
                .mime_str(mime)
                .map_err(|e| anyhow!("设置 KOOK 图片 MIME 失败：{e}"))?,
            None => Part::bytes(bytes).file_name(clean_name),
        };
        let form = Form::new().part("file", part);
        let resp = creds
            .http
            .post(&url)
            .header("Authorization", format!("Bot {}", creds.token))
            .multipart(form)
            .send()
            .await
            .map_err(|e| {
                anyhow!(
                    "上传 KOOK 图片资源失败：{}",
                    redact_kook_secret(&e.without_url().to_string(), &creds.token)
                )
            })?;
        let status = resp.status();
        let body: KookApiResponse<KookAssetResp> = resp
            .json()
            .await
            .map_err(|e| anyhow!("解析 KOOK 上传响应失败：{e}"))?;
        if !status.is_success() || body.code != 0 {
            bail!("上传 KOOK 图片失败：code={} {}", body.code, body.message);
        }
        body.data
            .map(|d| d.url)
            .filter(|u| !u.trim().is_empty())
            .ok_or_else(|| anyhow!("KOOK 上传响应缺少 url"))
    }
}

fn parse_session_chat(session_key: &str) -> Option<(ChatType, String)> {
    let trimmed = session_key.trim();
    if let Some(rest) = trimmed.strip_prefix("dm:") {
        return Some((ChatType::Dm, rest.to_string()));
    }
    if let Some(rest) = trimmed.strip_prefix("group:") {
        return Some((ChatType::Group, rest.to_string()));
    }
    None
}

#[async_trait]
impl ChannelAdapter for KookChannel {
    async fn fetch_history(&self, target: &str, limit: usize) -> Result<Vec<crate::HistoryMessage>> {
        anyhow::ensure!((1..=500).contains(&limit),"历史条数须为 1～500");
        let creds=self.get_creds()?;
        let identity=verify_kook_bot_token(&creds.token,Some(&creds.api_base)).await?;
        fetch_channel_history(&creds.http,&creds.api_base,&creds.token,&identity.id,target,limit).await
    }
    fn kind(&self) -> ChannelKind {
        ChannelKind::Kook
    }

    fn is_online(&self) -> bool {
        self.online.load(Ordering::SeqCst)
    }

    fn runtime_status(&self) -> ChannelRuntimeStatus {
        self.runtime_status.lock().unwrap().clone()
    }

    async fn start_bot(&self, bot: BotProfile, on_inbound: InboundCallback) -> Result<()> {
        let cfg = BotChannelConfig {
            id: "primary".into(),
            name: bot.name,
            channel: ChannelKind::Kook,
            enabled: bot.enabled,
            app_id: bot.app_id,
            secret: bot.secret,
            proxy_url: String::new(),
            bot_username: String::new(),
            default_permission_group_id: String::new(),
            window_configs: Vec::new(),
        };
        self.start_channel(cfg, on_inbound).await
    }

    async fn stop(&self) {
        let tx = self.stop_tx.lock().unwrap().take();
        if let Some(tx) = tx {
            let _ = tx.send(true);
        }
        let handle = self.task.lock().unwrap().take();
        if let Some(handle) = handle {
            handle.abort();
            let _ = handle.await;
        }
        self.streams.lock().unwrap().clear();
        self.set_status(false, None, None);
    }

    async fn start_stream(&self, session_key: &str, initial_text: &str) -> bool {
        let Some((chat_type, chat_id)) = parse_session_chat(session_key) else {
            return false;
        };
        let formatted = if initial_text.trim().is_empty() {
            "思考中…".to_string()
        } else {
            format_kook_outbound_markdown(initial_text.trim())
        };
        let truncated = split_kook_message(&formatted, MAX_KOOK_MESSAGE_CHARS)
            .into_iter()
            .next()
            .unwrap_or_else(|| "思考中…".to_string());
        match self.create_message(chat_type, &chat_id, 9, &truncated).await {
            Ok(msg_id) if !msg_id.is_empty() => {
                self.streams.lock().unwrap().insert(
                    session_key.to_string(),
                    StreamSlot {
                        msg_id,
                        chat_type,
                        last_edit: Instant::now(),
                        last_content: truncated,
                    },
                );
                true
            }
            _ => false,
        }
    }

    async fn update_stream(&self, session_key: &str, text: &str) -> bool {
        let formatted = format_kook_outbound_markdown(text.trim());
        let Some(preview) = split_kook_message(&formatted, MAX_KOOK_MESSAGE_CHARS)
            .into_iter()
            .next()
        else {
            return false;
        };
        let slot = {
            let map = self.streams.lock().unwrap();
            map.get(session_key).cloned()
        };
        let Some(slot) = slot else {
            return false;
        };
        if slot.last_content == preview
            || slot.last_edit.elapsed() < Duration::from_millis(STREAM_EDIT_MIN_INTERVAL_MS)
        {
            return true;
        }
        if self
            .update_message(slot.chat_type, &slot.msg_id, &preview)
            .await
            .is_ok()
        {
            if let Some(entry) = self.streams.lock().unwrap().get_mut(session_key) {
                entry.last_edit = Instant::now();
                entry.last_content = preview;
            }
            true
        } else {
            false
        }
    }

    async fn finish_stream_empty(&self, session_key: &str) {
        let _ = self.streams.lock().unwrap().remove(session_key);
    }

    async fn send_reply(
        &self,
        session_key: &str,
        chat_type: ChatType,
        chat_id: &str,
        text: &str,
    ) -> bool {
        let formatted = format_kook_outbound_markdown(text);
        let chunks = split_kook_message(&formatted, MAX_KOOK_MESSAGE_CHARS);
        let active_stream = self.streams.lock().unwrap().remove(session_key);
        if chunks.is_empty() {
            return active_stream.is_some();
        }

        let mut start_idx = 0usize;
        if let Some(slot) = active_stream {
            if self
                .update_message(slot.chat_type, &slot.msg_id, &chunks[0])
                .await
                .is_ok()
            {
                start_idx = 1;
            }
        }

        for chunk in &chunks[start_idx..] {
            if let Err(e) = self.create_message(chat_type, chat_id, 9, chunk).await {
                warn!(session_key = %session_key, error = %e, "发送 KOOK 回复失败");
                return false;
            }
        }
        true
    }

    async fn send_proactive_async(&self, chat_id: &str, text: &str) -> bool {
        self.send_proactive_checked(chat_id, text).await.is_ok()
    }

    async fn send_proactive_checked(&self, chat_id: &str, text: &str) -> Result<()> {
        let (chat_type, raw_target) = if let Some(rest) = chat_id.trim().strip_prefix("group:") {
            (ChatType::Group, rest)
        } else if let Some(rest) = chat_id.trim().strip_prefix("dm:") {
            (ChatType::Dm, rest)
        } else {
            (ChatType::Dm, chat_id.trim())
        };
        let formatted = format_kook_outbound_markdown(text);
        let chunks = split_kook_message(&formatted, MAX_KOOK_MESSAGE_CHARS);
        if chunks.is_empty() {
            return Ok(());
        }
        for chunk in chunks {
            self.create_message(chat_type, raw_target, 9, &chunk).await?;
        }
        Ok(())
    }

    async fn send_group_image(
        &self,
        chat_id: &str,
        filename: &str,
        bytes: &[u8],
        check: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<String> {
        check()?;
        let asset_url = self.upload_asset(filename, bytes.to_vec()).await?;
        check()?;
        self.create_message(ChatType::Group, chat_id, 2, &asset_url)
            .await
    }

    async fn send_image(
        &self,
        _session_key: &str,
        chat_type: ChatType,
        chat_id: &str,
        filename: &str,
        bytes: &[u8],
    ) -> Result<String> {
        let asset_url = self.upload_asset(filename, bytes.to_vec()).await?;
        self.create_message(chat_type, chat_id, 2, &asset_url).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_kook_dm_and_group_events_and_ignores_self_or_system() {
        let dm_ev = KookEventData {
            channel_type: "PERSON".into(),
            msg_type: 9,
            target_id: "bot_100".into(),
            author_id: "23456789".into(),
            content: "你好哈罗".into(),
            msg_id: "m-dm-1".into(),
            msg_timestamp: 1798276000000,
            extra: KookEventExtra {
                author: Some(KookAuthor {
                    id: "23456789".into(),
                    username: "melon".into(),
                    nickname: "西瓜".into(),
                    identify_num: "0001".into(),
                    bot: false,
                }),
                ..Default::default()
            },
        };
        let dm = parse_kook_event(&dm_ev, "bot_100").expect("DM must parse");
        assert_eq!(dm.channel, "kook");
        assert_eq!(dm.chat_type, ChatType::Dm);
        assert_eq!(dm.chat_id, "kook_23456789");
        assert_eq!(dm.sender_id, "kook_23456789");
        assert_eq!(dm.sender_name, "西瓜");
        assert!(dm.is_mentioned);
        assert_eq!(dm.direct_sent_ms, Some(1798276000000));

        let grp_ev = KookEventData {
            channel_type: "GROUP".into(),
            msg_type: 9,
            target_id: "99887766".into(),
            author_id: "23456789".into(),
            content: "(met)bot_100(met) 帮我看下进度".into(),
            msg_id: "m-grp-1".into(),
            msg_timestamp: 1798276001000,
            extra: KookEventExtra {
                channel_name: "沙海之间".into(),
                mention: vec!["bot_100".into()],
                author: Some(KookAuthor {
                    id: "23456789".into(),
                    username: "melon".into(),
                    identify_num: "0001".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        };
        let grp = parse_kook_event(&grp_ev, "bot_100").expect("Group event must parse");
        assert_eq!(grp.chat_type, ChatType::Group);
        assert_eq!(grp.chat_id, "kook_99887766");
        assert_eq!(grp.chat_display_name.as_deref(), Some("#沙海之间"));
        assert_eq!(grp.content, "帮我看下进度");
        assert!(grp.is_mentioned);

        // 忽略机器人自己发的消息和系统事件
        let mut self_ev = dm_ev.clone();
        self_ev.author_id = "bot_100".into();
        assert!(parse_kook_event(&self_ev, "bot_100").is_none());

        let mut sys_ev = dm_ev;
        sys_ev.msg_type = 255;
        assert!(parse_kook_event(&sys_ev, "bot_100").is_none());
    }

    #[test]
    fn splits_long_kook_messages_safely_on_utf8_boundaries() {
        let text = "第一段中文内容\n".repeat(400);
        let chunks = split_kook_message(&text, 200);
        assert!(chunks.len() > 1);
        for c in &chunks {
            assert!(c.chars().count() <= 200);
            assert!(!c.trim().is_empty());
        }
    }

    #[test]
    fn redacts_kook_token_and_parses_target_ids() {
        assert_eq!(
            redact_kook_secret("auth failed Bot 1/MTIzNDU=/secret==", "1/MTIzNDU=/secret=="),
            "auth failed Bot <REDACTED_KOOK_TOKEN>"
        );
        assert_eq!(parse_kook_target_id("dm:kook_12345").unwrap(), "12345");
        assert_eq!(parse_kook_target_id("group:kook_998877").unwrap(), "998877");
        assert!(parse_kook_target_id("   ").is_err());
    }

    #[test]
    fn parses_kook_plain_image_and_card_single_multi_mixed_and_quote() {
        // 1. 普通图片消息 (msg_type = 2)
        let img_ev = KookEventData {
            channel_type: "PERSON".into(),
            msg_type: 2,
            target_id: "bot_100".into(),
            author_id: "3597329697".into(),
            content: "https://img.kookapp.cn/assets/2026-12/27/plain.png".into(),
            msg_id: "m-img-1".into(),
            msg_timestamp: 1798365800000,
            extra: KookEventExtra::default(),
        };
        let plain_img = parse_kook_event(&img_ev, "bot_100").expect("plain image must parse");
        assert_eq!(plain_img.content, "【图片】");
        assert_eq!(plain_img.images.len(), 1);
        assert_eq!(
            plain_img.images[0].url,
            "https://img.kookapp.cn/assets/2026-12/27/plain.png"
        );
        assert!(!plain_img.images[0].quoted);

        // 2. 真实 KOOK CardMessage 单图 (container -> image)
        let real_card = r#"[{"theme":"invisible","color":"","size":"lg","expand":false,"modules":[{"type":"container","elements":[{"type":"image","src":"https:\/\/img.kookapp.cn\/assets\/2026-12\/27\/hIBf68Ft9T0vz0le.png","alt":"","size":"lg","circle":false,"title":"","fallbackUrl":"","width":1151,"height":770,"fileSize":163340,"elements":[]}]}],"type":"card"}]"#;
        let card_single_ev = KookEventData {
            channel_type: "PERSON".into(),
            msg_type: 10,
            target_id: "bot_100".into(),
            author_id: "3597329697".into(),
            content: real_card.into(),
            msg_id: "m-card-1".into(),
            msg_timestamp: 1798365801000,
            extra: KookEventExtra::default(),
        };
        let card_single =
            parse_kook_event(&card_single_ev, "bot_100").expect("card single image must parse");
        assert_eq!(card_single.content, "【图片】");
        assert_eq!(card_single.images.len(), 1);
        assert_eq!(
            card_single.images[0].url,
            "https://img.kookapp.cn/assets/2026-12/27/hIBf68Ft9T0vz0le.png"
        );

        // 3. CardMessage 多图 (image-group + container + fallbackUrl)
        let multi_card = json!([{
            "type": "card",
            "modules": [
                {
                    "type": "image-group",
                    "elements": [
                        { "type": "image", "src": "https://img.kookapp.cn/assets/a.png" },
                        { "type": "image", "src": "", "fallbackUrl": "https://img.kookapp.cn/assets/b.jpg" }
                    ]
                },
                {
                    "type": "container",
                    "elements": [
                        { "type": "image", "src": "https://img.kookapp.cn/assets/c.webp" }
                    ]
                }
            ]
        }])
        .to_string();
        let (multi_text, multi_imgs) = parse_kook_card_message(&multi_card, "bot_100", false);
        assert_eq!(multi_text, "【图片】");
        assert_eq!(multi_imgs.len(), 3);
        assert_eq!(multi_imgs[0].url, "https://img.kookapp.cn/assets/a.png");
        assert_eq!(multi_imgs[1].url, "https://img.kookapp.cn/assets/b.jpg");
        assert_eq!(multi_imgs[2].url, "https://img.kookapp.cn/assets/c.webp");

        // 4. CardMessage 图文混排 (header + section + accessory image + context + container image)
        let mixed_card = json!([{
            "type": "card",
            "modules": [
                { "type": "header", "text": { "type": "plain-text", "content": "报错截图汇总" } },
                {
                    "type": "section",
                    "text": { "type": "kmarkdown", "content": "(met)bot_100(met) 帮我看看这两张图" },
                    "accessory": { "type": "image", "src": "https://img.kookapp.cn/assets/thumb.png" }
                },
                {
                    "type": "container",
                    "elements": [
                        { "type": "image", "src": "https://img.kookapp.cn/assets/detail.png" }
                    ]
                },
                {
                    "type": "context",
                    "elements": [
                        { "type": "plain-text", "content": "来自 Windows 客户端" }
                    ]
                }
            ]
        }])
        .to_string();
        let mixed_ev = KookEventData {
            channel_type: "GROUP".into(),
            msg_type: 10,
            target_id: "888".into(),
            author_id: "3597329697".into(),
            content: mixed_card,
            msg_id: "m-card-mixed".into(),
            msg_timestamp: 1798365802000,
            extra: KookEventExtra {
                mention: vec!["bot_100".into()],
                ..Default::default()
            },
        };
        let mixed = parse_kook_event(&mixed_ev, "bot_100").expect("mixed card must parse");
        assert_eq!(
            mixed.content,
            "报错截图汇总\n帮我看看这两张图\n来自 Windows 客户端"
        );
        assert_eq!(mixed.images.len(), 2);
        assert_eq!(mixed.images[0].url, "https://img.kookapp.cn/assets/thumb.png");
        assert_eq!(mixed.images[1].url, "https://img.kookapp.cn/assets/detail.png");

        // 5. 引用卡片图片 + 当前纯文本回复
        let quote_ev = KookEventData {
            channel_type: "PERSON".into(),
            msg_type: 9,
            target_id: "bot_100".into(),
            author_id: "3597329697".into(),
            content: "这张图有问题".into(),
            msg_id: "m-quote-1".into(),
            msg_timestamp: 1798365803000,
            extra: KookEventExtra {
                quote: Some(json!({
                    "type": 10,
                    "content": real_card
                })),
                ..Default::default()
            },
        };
        let quoted_msg = parse_kook_event(&quote_ev, "bot_100").expect("quoted image must parse");
        assert_eq!(quoted_msg.content, "这张图有问题");
        assert_eq!(quoted_msg.images.len(), 1);
        assert!(quoted_msg.images[0].quoted);
        assert_eq!(
            quoted_msg.images[0].url,
            "https://img.kookapp.cn/assets/2026-12/27/hIBf68Ft9T0vz0le.png"
        );

        // 6. 非法 JSON 卡片兜底保留原始文本
        let (fallback_text, fallback_imgs) = parse_kook_card_message("not-json-card", "bot_100", false);
        assert_eq!(fallback_text, "not-json-card");
        assert!(fallback_imgs.is_empty());
    }

    #[tokio::test]
    async fn kook_end_to_end_gateway_websocket_stream_reply_and_image_roundtrip() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio_tungstenite::accept_async;

        // 1. 启动本地真实 WebSocket Gateway 模拟服务器
        let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let ws_server = tokio::spawn(async move {
            let (stream, _) = ws_listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            // 发送 HELLO (s=1)
            let hello = json!({
                "s": 1,
                "d": { "code": 0, "session_id": "sess-e2e-001" }
            });
            ws.send(WsMessage::Text(hello.to_string().into())).await.unwrap();

            // 发送一条私聊事件 (s=0, sn=1)
            let dm_event = json!({
                "s": 0,
                "sn": 1,
                "d": {
                    "channel_type": "PERSON",
                    "type": 9,
                    "target_id": "90001",
                    "author_id": "10086",
                    "content": "哈罗在吗",
                    "msg_id": "kook-msg-e2e-1",
                    "msg_timestamp": 1798276100000i64,
                    "extra": {
                        "author": {
                            "id": "10086",
                            "username": "melon",
                            "nickname": "西瓜",
                            "identify_num": "0001",
                            "bot": false
                        }
                    }
                }
            });
            ws.send(WsMessage::Text(dm_event.to_string().into())).await.unwrap();

            // 保持连接直到客户端关闭
            while let Some(Ok(_)) = ws.next().await {}
        });

        // 2. 启动本地轻量 HTTP API 模拟服务器（覆盖 user/me, gateway/index, direct-message/create+update, asset/create）
        let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        let recorded: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let rec_srv = recorded.clone();
        let ws_url = format!("ws://{ws_addr}/gateway");

        let http_server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = http_listener.accept().await else {
                    break;
                };
                let rec = rec_srv.clone();
                let gw = ws_url.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 65536];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req_head = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req_head.lines().next().unwrap_or("");
                    let path = first_line.split_whitespace().nth(1).unwrap_or("");
                    rec.lock().unwrap().push(path.to_string());

                    let body = if path.starts_with("/api/v3/user/me") {
                        json!({
                            "code": 0,
                            "message": "ok",
                            "data": { "id": "90001", "username": "HaroBot", "identify_num": "8888" }
                        })
                    } else if path.starts_with("/api/v3/gateway/index") {
                        json!({
                            "code": 0,
                            "message": "ok",
                            "data": { "url": gw }
                        })
                    } else if path.starts_with("/api/v3/direct-message/create")
                        || path.starts_with("/api/v3/message/create")
                    {
                        json!({
                            "code": 0,
                            "message": "ok",
                            "data": { "msg_id": "reply-msg-001" }
                        })
                    } else if path.starts_with("/api/v3/direct-message/update")
                        || path.starts_with("/api/v3/message/update")
                    {
                        json!({ "code": 0, "message": "ok", "data": {} })
                    } else if path.starts_with("/api/v3/asset/create") {
                        json!({
                            "code": 0,
                            "message": "ok",
                            "data": { "url": "https://img.kookapp.cn/assets/e2e-test.png" }
                        })
                    } else {
                        json!({ "code": 404, "message": "not found", "data": null })
                    };
                    let body_str = body.to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body_str.len(),
                        body_str
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let api_base = format!("http://{http_addr}/api/v3");

        // 3. 验证 verify_kook_bot_token
        let id = verify_kook_bot_token("1/test-token==", Some(&api_base))
            .await
            .expect("verify_kook_bot_token must succeed");
        assert_eq!(id.display_tag(), "HaroBot#8888");

        // 4. 启动 KookChannel 并等待上线 + 收到入站私聊事件
        let channel = KookChannel::with_api_base(api_base);
        let received: Arc<Mutex<Vec<InboundMessage>>> = Arc::new(Mutex::new(Vec::new()));
        let rec_in = received.clone();
        let cb: InboundCallback = Arc::new(move |m| {
            rec_in.lock().unwrap().push(m);
        });

        let cfg = BotChannelConfig {
            id: "ch_kook_1".into(),
            name: "KOOK 联调".into(),
            channel: ChannelKind::Kook,
            enabled: true,
            app_id: String::new(),
            secret: "1/test-token==".into(),
            proxy_url: String::new(),
            bot_username: String::new(),
            default_permission_group_id: "guest".into(),
            window_configs: Vec::new(),
        };
        channel.start_channel(cfg, cb).await.unwrap();

        for _ in 0..40 {
            if channel.is_online() && !received.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(channel.is_online(), "KookChannel should be online after HELLO");
        assert_eq!(
            channel.runtime_status().bot_username.as_deref(),
            Some("HaroBot#8888")
        );

        let inbound = received.lock().unwrap().clone();
        assert_eq!(inbound.len(), 1);
        assert_eq!(inbound[0].chat_id, "kook_10086");
        assert_eq!(inbound[0].content, "哈罗在吗");

        // 5. 测试流式占位 -> 更新 -> 最终回复 -> 上传发图全链路
        let sk = "dm:kook_10086";
        assert!(channel.start_stream(sk, "正在处理...").await);
        assert!(channel.send_reply(sk, ChatType::Dm, "kook_10086", "在的，KOOK 链路已走通！").await);
        let img_msg_id = channel
            .send_image(sk, ChatType::Dm, "kook_10086", "demo.png", b"\x89PNG\r\n\x1a\n")
            .await
            .expect("send_image must succeed");
        assert_eq!(img_msg_id, "reply-msg-001");

        channel.stop().await;
        assert!(!channel.is_online());
        ws_server.abort();
        http_server.abort();

        let hits = recorded.lock().unwrap();
        assert!(hits.iter().any(|p| p.starts_with("/api/v3/user/me")));
        assert!(hits.iter().any(|p| p.starts_with("/api/v3/gateway/index")));
        assert!(hits.iter().any(|p| p.starts_with("/api/v3/direct-message/create")));
        assert!(hits.iter().any(|p| p.starts_with("/api/v3/direct-message/update")));
        assert!(hits.iter().any(|p| p.starts_with("/api/v3/asset/create")));
    }

    #[test]
    fn cleans_kook_kmarkdown_tags_and_preserves_code_blocks() {
        let raw = "(met)bot_100(met) 通知 (met)all(met) 去 (chn)9988(chn) 看 (spl)剧透(spl) (ins)重点(ins) (font)高亮(font)[success] (emj)ok(emj)[123/456] `(met)keep(met)`\n```text\n(met)in_fence(met)\n```";
        let cleaned = clean_kook_kmarkdown(raw, "bot_100");
        assert!(cleaned.contains("通知 @全体成员 去 #频道9988 看 剧透 重点 高亮 [ok]"));
        assert!(cleaned.contains("`(met)keep(met)`"));
        assert!(cleaned.contains("(met)in_fence(met)"));
        assert!(!cleaned.contains("bot_100"));
    }

    #[test]
    fn parses_kook_file_video_audio_card_buttons_and_quotes_without_raw_json() {
        // 1. 文件附件 (type=4)
        let file_ev = KookEventData {
            channel_type: "PERSON".into(),
            msg_type: 4,
            target_id: "bot_100".into(),
            author_id: "3597329697".into(),
            content: "https://img.kookapp.cn/attachments/report.pdf".into(),
            msg_id: "m-file-1".into(),
            msg_timestamp: 1798365900000,
            extra: KookEventExtra {
                attachments: Some(json!({
                    "type": "file",
                    "name": "需求评审.pdf",
                    "size": 20480,
                    "url": "https://img.kookapp.cn/attachments/report.pdf"
                })),
                ..Default::default()
            },
        };
        let file_msg = parse_kook_event(&file_ev, "bot_100").expect("file event must parse");
        assert!(file_msg.content.contains("【文件】需求评审.pdf（20.0 KB）"));
        assert!(file_msg.content.contains("https://img.kookapp.cn/attachments/report.pdf"));

        // 2. 视频 (type=3) 与语音 (type=8)
        let video_ev = KookEventData {
            channel_type: "PERSON".into(),
            msg_type: 3,
            target_id: "bot_100".into(),
            author_id: "3597329697".into(),
            content: "https://img.kookapp.cn/attachments/demo.mp4".into(),
            msg_id: "m-vid-1".into(),
            msg_timestamp: 1798365901000,
            extra: KookEventExtra {
                attachments: Some(json!({
                    "type": "video",
                    "name": "录屏.mp4",
                    "size": 2_097_152,
                    "url": "https://img.kookapp.cn/attachments/demo.mp4"
                })),
                ..Default::default()
            },
        };
        let vid_msg = parse_kook_event(&video_ev, "bot_100").expect("video event must parse");
        assert!(vid_msg.content.contains("【视频】录屏.mp4（2.0 MB）"));

        let audio_ev = KookEventData {
            channel_type: "PERSON".into(),
            msg_type: 8,
            target_id: "bot_100".into(),
            author_id: "3597329697".into(),
            content: "https://img.kookapp.cn/attachments/voice.ogg".into(),
            msg_id: "m-aud-1".into(),
            msg_timestamp: 1798365902000,
            extra: KookEventExtra::default(),
        };
        let aud_msg = parse_kook_event(&audio_ev, "bot_100").expect("audio event must parse");
        assert!(aud_msg.content.contains("【语音】https://img.kookapp.cn/attachments/voice.ogg"));

        // 3. CardMessage 含链接按钮、文件模块与文字（不丢文件模块），以及纯分割线卡片不泄露 JSON
        let rich_card = json!([{
            "type": "card",
            "modules": [
                { "type": "header", "text": { "type": "plain-text", "content": "发版公告" } },
                {
                    "type": "section",
                    "text": { "type": "kmarkdown", "content": "点击查看 (ins)变更详情(ins)" },
                    "accessory": {
                        "type": "button",
                        "click": "link",
                        "value": "https://example.com/release",
                        "text": { "type": "plain-text", "content": "查看详情" }
                    }
                },
                { "type": "file", "title": "changelog.md", "src": "https://img.kookapp.cn/attachments/changelog.md", "size": 4096 },
                { "type": "divider" }
            ]
        }])
        .to_string();
        let (card_text, card_imgs) = parse_kook_card_message(&rich_card, "bot_100", false);
        assert!(card_imgs.is_empty());
        assert!(card_text.contains("发版公告"));
        assert!(card_text.contains("点击查看 变更详情"));
        assert!(card_text.contains("[查看详情](https://example.com/release)"));
        assert!(card_text.contains("【文件】changelog.md（4.0 KB）"));
        assert!(!card_text.contains("\"modules\""));

        let empty_card = json!([{ "type": "card", "modules": [{ "type": "divider" }] }]).to_string();
        let (empty_text, _) = parse_kook_card_message(&empty_card, "bot_100", false);
        assert_eq!(empty_text, "【卡片消息】");

        // 4. 引用文件消息
        let quote_file_ev = KookEventData {
            channel_type: "PERSON".into(),
            msg_type: 9,
            target_id: "bot_100".into(),
            author_id: "3597329697".into(),
            content: "帮我总结这个文档".into(),
            msg_id: "m-qfile-1".into(),
            msg_timestamp: 1798365903000,
            extra: KookEventExtra {
                quote: Some(json!({
                    "type": 4,
                    "content": "https://img.kookapp.cn/attachments/spec.pdf",
                    "attachments": { "type": "file", "name": "spec.pdf", "url": "https://img.kookapp.cn/attachments/spec.pdf" }
                })),
                ..Default::default()
            },
        };
        let qf = parse_kook_event(&quote_file_ev, "bot_100").expect("quoted file must parse");
        assert!(qf.content.contains("【引用消息】【文件】spec.pdf"));
        assert!(qf.content.contains("帮我总结这个文档"));
    }

    #[test]
    fn converts_gfm_tables_to_readable_kook_lists_and_splits_code_fences_cleanly() {
        let md = "概览：\n\n| 渠道 | 状态 | 说明 |\n| --- | :---: | --- |\n| KOOK | 在线 | 支持长连接 |\n| 企微 | 已删除 | 不再重连 |\n\n```markdown\n| 原样 | 表格 |\n| --- | --- |\n| 保留 | 不转 |\n```";
        let out = format_kook_outbound_markdown(md);
        assert!(out.contains("• **KOOK**"));
        assert!(out.contains("  - 状态：在线"));
        assert!(out.contains("  - 说明：支持长连接"));
        assert!(out.contains("• **企微**"));
        assert!(out.contains("| 原样 | 表格 |"), "table inside code fence must remain intact");

        let two_col = "| 项目 | 值 |\n| --- | --- |\n| 提交号 | abc1234 |";
        let out2 = format_kook_outbound_markdown(two_col);
        assert_eq!(out2, "• **提交号**：abc1234");

        // 跨段代码块自动闭合与续接
        let fenced = format!("```rust\n{}\n```", "let x = 1;\n".repeat(30));
        let parts = split_kook_message(&fenced, 120);
        assert!(parts.len() >= 2);
        for p in &parts {
            assert!(p.chars().count() <= 120, "chunk len {} exceeded limit", p.chars().count());
            let fence_count = p.lines().filter(|l| l.trim_start().starts_with("```")).count();
            assert_eq!(fence_count % 2, 0, "every split chunk must have balanced code fences:\n{p}");
        }
    }
}
    #[test]
    fn history_reuses_parser_and_only_direct_bot_reply_triggers() {
        let item=json!({"id":"hist-1","type":9,"content":"收到","create_at":1000,
            "author":{"id":"member","username":"成员"},"quote":{"author":{"id":"robot"},"type":1,"content":"问题"}});
        let parsed=parse_history_item(&item,"123","robot").unwrap();
        assert!(parsed.message.is_mentioned);assert_eq!(parsed.message.msg_uid,"kook:hist-1");
        assert!(parsed.message.content.contains("引用消息"));assert_eq!(parsed.created_at,1000);
        let mut bot_item=item.clone();bot_item["author"]=json!({"id":"robot","bot":true,"username":"助手"});
        assert!(parse_history_item(&bot_item,"123","robot").unwrap().outgoing);
        let event:KookEventData=serde_json::from_value(json!({"channel_type":"GROUP","target_id":"123","author_id":"member","type":9,"content":"(met)all(met) 紧急问题","extra":{"mention_all":true}})).unwrap();
        assert!(!parse_kook_event(&event,"robot").unwrap().is_mentioned);
        let mut invalid=item;invalid["id"]=json!("");assert!(parse_history_item(&invalid,"123","robot").is_none());
    }

    #[tokio::test]
    async fn history_paginates_by_oldest_cursor() {
        use axum::{Router,routing::get,extract::Query,Json};
        let requests=Arc::new(Mutex::new(Vec::<HashMap<String,String>>::new()));
        let observed=requests.clone();
        let app=Router::new().route("/message/list",get(move |Query(q):Query<HashMap<String,String>>| {
            let seen=observed.clone(); async move {
                seen.lock().unwrap().push(q.clone());
                let range=if q.contains_key("msg_id") {0..5} else {5..55};
                let mut items:Vec<Value>=range.map(|n|json!({"id":format!("h{n}"),"create_at":1000+n,"type":1,"content":format!("消息{n}"),"author":{"id":"user"}})).collect();
                items.reverse();Json(json!({"code":0,"data":{"items":items}}))
            }
        }));
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base=format!("http://{}",listener.local_addr().unwrap());
        let server=tokio::spawn(async move {axum::serve(listener,app).await.unwrap();});
        let rows=fetch_channel_history(&reqwest::Client::new(),&base,"test-token","bot","123",55).await.unwrap();
        assert_eq!(rows.len(),55);assert_eq!(rows[0].message.msg_uid,"kook:h0");
        let requests=requests.lock().unwrap();assert_eq!(requests.len(),2);
        assert_eq!(requests[1]["msg_id"],"h5");assert_eq!(requests[1]["flag"],"before");assert_eq!(requests[1]["page_size"],"5");
        server.abort();
    }

    #[tokio::test]
    async fn history_repeated_page_stops_and_is_deduplicated() {
        use axum::{Router,routing::get,Json};
        let count=Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen=count.clone();
        let app=Router::new().route("/message/list",get(move || {
            let seen=seen.clone();async move {
                seen.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
                let items:Vec<_>=(0..50).map(|n|json!({"id":format!("r{n}"),"create_at":1000+n,"type":1,"content":"历史消息","author":{"id":"u"}})).collect();
                Json(json!({"code":0,"data":{"items":items}}))
            }
        }));
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base=format!("http://{}",listener.local_addr().unwrap());
        let server=tokio::spawn(async move {axum::serve(listener,app).await.unwrap();});
        let rows=fetch_channel_history(&reqwest::Client::new(),&base,"test-token","bot","123",100).await.unwrap();
        assert_eq!(rows.len(),50);assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst),2);
        server.abort();
    }
