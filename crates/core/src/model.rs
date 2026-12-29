use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustTier {
    Owner,
    Internal,
    External,
}

impl TrustTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Internal => "internal",
            Self::External => "external",
        }
    }

    pub fn zh_label(&self) -> &'static str {
        match self {
            Self::Owner => "主人",
            Self::Internal => "内部同事",
            Self::External => "外部客户",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "owner" => Self::Owner,
            "internal" => Self::Internal,
            _ => Self::External,
        }
    }

    pub fn can_access_visibility(&self, visibility: &str) -> bool {
        match self {
            Self::Owner => true,
            Self::Internal => visibility != "owner_only",
            Self::External => visibility == "public",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatType {
    Dm,
    Group,
}

impl ChatType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Dm => "dm",
            Self::Group => "group",
        }
    }

    pub fn zh_label(&self) -> &'static str {
        match self {
            Self::Dm => "私聊",
            Self::Group => "群聊",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        if s == "group" { Self::Group } else { Self::Dm }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyMode {
    Silent,
    MentionOnly,
    Auto,
}

impl ReplyMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Silent => "silent",
            Self::MentionOnly => "mention_only",
            Self::Auto => "auto",
        }
    }

    pub fn zh_label(&self) -> &'static str {
        match self {
            Self::Silent => "静默观察",
            Self::MentionOnly => "仅 @ 回复",
            Self::Auto => "自动回复",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "silent" => Self::Silent,
            "mention_only" => Self::MentionOnly,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ChannelKind {
    #[serde(rename = "wecom", alias = "we_com")]
    WeCom,
    #[serde(rename = "telegram", alias = "tg")]
    Telegram,
    #[serde(rename = "kook", alias = "kaiheila")]
    Kook,
    #[serde(rename = "discord")]
    Discord,
    #[serde(rename = "slack")]
    Slack,
    #[serde(rename = "feishu")]
    Feishu,
    #[serde(rename = "dingtalk", alias = "ding_talk")]
    DingTalk,
}

impl ChannelKind {
    pub const ALL: [Self; 7] = [
        Self::WeCom,
        Self::Telegram,
        Self::Kook,
        Self::Discord,
        Self::Slack,
        Self::Feishu,
        Self::DingTalk,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::WeCom => "wecom",
            Self::Telegram => "telegram",
            Self::Kook => "kook",
            Self::Discord => "discord",
            Self::Slack => "slack",
            Self::Feishu => "feishu",
            Self::DingTalk => "dingtalk",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::WeCom => "企业微信智能机器人",
            Self::Telegram => "Telegram 机器人",
            Self::Kook => "KOOK 机器人",
            Self::Discord => "Discord",
            Self::Slack => "Slack",
            Self::Feishu => "飞书机器人",
            Self::DingTalk => "钉钉机器人",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelInfo {
    pub kind: ChannelKind,
    pub display_name: String,
    pub supported: bool,
    pub enabled: bool,
    pub configured: bool,
    pub online: bool,
    pub note: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessKind {
    Antigravity,
    Codex,
    ClaudeCode,
}

impl HarnessKind {
    pub const ALL: [Self; 3] = [Self::Antigravity, Self::Codex, Self::ClaudeCode];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Codex => "codex",
            Self::ClaudeCode => "claude_code",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Antigravity => "Antigravity",
            Self::Codex => "Codex (ChatGPT)",
            Self::ClaudeCode => "Claude Code",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "antigravity" | "agy" => Some(Self::Antigravity),
            "codex" | "chatgpt" => Some(Self::Codex),
            "claude_code" | "claude-code" | "claude" => Some(Self::ClaudeCode),
            _ => None,
        }
    }
}

impl fmt::Display for HarnessKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffortOption {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOption {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub family: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub supported_efforts: Vec<EffortOption>,
    #[serde(default)]
    pub default_effort: Option<String>,
}

/// Validates model ID or reasoning effort strings to prevent CLI/TOML injection and stray whitespace.
pub fn is_valid_model_or_effort_token(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed != raw {
        return false;
    }
    let mut bytes = trimmed.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'-'))
}

/// Normalizes an optional model/effort string: trims whitespace, maps empty to `None`, rejects unsafe characters.
pub fn normalize_model_or_effort_opt(raw: Option<&str>) -> anyhow::Result<Option<String>> {
    let Some(s) = raw else {
        return Ok(None);
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if !is_valid_model_or_effort_token(trimmed) {
        anyhow::bail!(
            "模型或思考强度仅支持字母、数字及 . _ : / -，且需以字母或数字开头（<=128 字符）"
        );
    }
    Ok(Some(trimmed.to_string()))
}

/// Returns a safe normalized token for internal runtime invocation; ignores invalid values rather than injecting unsafe flags.
pub fn sanitize_model_or_effort_for_cli(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || !is_valid_model_or_effort_token(trimmed) {
        return None;
    }
    Some(trimmed.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessInfo {
    pub kind: HarnessKind,
    pub display_name: String,
    pub available: bool,
    pub app_installed: bool,
    pub binary_path: Option<String>,
    pub version: Option<String>,
    pub capabilities: Vec<String>,
    pub note: String,
    #[serde(default)]
    pub models: Vec<ModelOption>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub model_source: String,
    #[serde(default)]
    pub models_live: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingRule {
    pub id: String,
    pub name: String,
    pub keywords: Vec<String>,
    pub target_harness: HarnessKind,
    #[serde(default)]
    pub target_model: Option<String>,
    #[serde(default)]
    pub target_reasoning_effort: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub session_key: String,
    pub chat_type: ChatType,
    pub chat_id: String,
    pub display_name: String,
    pub trust_tier: TrustTier,
    pub reply_mode: ReplyMode,
    pub harness_session_id: Option<String>,
    #[serde(default)]
    pub last_memory_hash: Option<String>,
    #[serde(default)]
    pub mcp_schema_sig: Option<String>,
    #[serde(default)]
    pub mcp_relay_at: Option<i64>,
    pub updated_at: i64,
}

fn default_msg_type() -> String {
    "text".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: i64,
    pub msg_uid: String,
    pub channel: String,
    #[serde(default)]
    pub bot_id: String,
    pub chat_type: ChatType,
    pub chat_id: String,
    pub session_key: String,
    pub sender_id: String,
    pub sender_name: String,
    pub direction: String, // "in" | "out"
    pub content: String,
    pub is_mentioned: bool,
    pub created_at: i64,
    #[serde(default = "default_msg_type")]
    pub msg_type: String,
    #[serde(default)]
    pub media_meta: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSubscriber {
    pub session_key: String,
    pub notified: bool,
    #[serde(skip)]
    pub completion_round: i64,
    #[serde(skip)]
    pub desktop_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub task_id: String,
    #[serde(default)]
    pub short_id: i64,
    pub title: String,
    pub prompt: String,
    pub visibility: String, // "owner_only" | "internal"
    pub worker_engine: HarnessKind,
    #[serde(default)]
    pub worker_model: Option<String>,
    #[serde(default)]
    pub worker_reasoning_effort: Option<String>,
    pub worker_session_id: Option<String>,
    #[serde(default)]
    pub readonly_sandbox: bool,
    pub workspace_path: String,
    pub status: String, // "queued" | "running" | "waiting_approval" | "done" | "failed" | "cancelled"
    pub progress_note: String,
    pub result_summary: String,
    pub created_by_session: String,
    pub subscribers: Vec<TaskSubscriber>,
    #[serde(default)]
    pub steps: i64,
    #[serde(default)]
    pub elapsed_ms: i64,
    #[serde(default)]
    pub board_order: f64,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub auto_resume_count: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

impl Task {
    /// 返回面向人展示的简短编号（如 `#21`），在尚未分配短号时回退到底层长 `task_id`。
    pub fn short_ref(&self) -> String {
        if self.short_id > 0 {
            format!("#{}", self.short_id)
        } else {
            self.task_id.clone()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bulletin {
    pub id: i64,
    pub source_session: String,
    pub summary: String,
    pub visibility: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Approval {
    pub approval_id: String,
    pub task_id: String,
    pub session_key: String,
    pub action_type: String,
    pub summary: String,
    pub status: String, // "pending" | "approved" | "rejected"
    pub decided_by: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillCandidate {
    pub candidate_id: String,
    pub skill_name: String,
    pub source_task_id: Option<String>,
    pub reason: String,
    pub markdown_content: String,
    pub status: String, // "pending_review" | "installed" | "rejected"
    pub installed_path: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Contact {
    pub contact_id: String,
    pub kind: String, // "user" | "group"
    pub display_name: String,
    #[serde(default)]
    pub real_name: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub source: String, // "manual" | "wecom_api" | "haro_channels"
    pub updated_at: i64,
}

/// Signed URLs and keys are transient, never logged or serialized.
#[derive(Clone)]
pub struct IncomingImage {
    pub url: String,
    pub key: Option<String>,
    pub quoted: bool,
}

impl std::fmt::Debug for IncomingImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IncomingImage(redacted)")
    }
}

/// Transient attachment locators; never serialize signed URLs, Telegram file IDs or credentials.
#[derive(Clone, Default)]
pub struct IncomingAttachment {
    pub url: String,
    pub file_id: String,
    pub name: String,
    pub kind: String,
    pub quoted: bool,
}
impl std::fmt::Debug for IncomingAttachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IncomingAttachment(redacted)")
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageQuote {
    pub sender: String,
    pub text: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboundMessage {
    #[serde(skip)]
    pub images: Vec<IncomingImage>,
    #[serde(skip)]
    pub attachments: Vec<IncomingAttachment>,
    #[serde(default)]
    pub quote: Option<MessageQuote>,
    /// Only set by live adapters for original direct text. Zero means no source timestamp.
    #[serde(skip)]
    pub direct_sent_ms: Option<i64>,
    pub msg_uid: String,
    pub channel: String,
    #[serde(default)]
    pub bot_id: Option<String>,
    #[serde(default)]
    pub channel_id: Option<String>,
    pub chat_type: ChatType,
    pub chat_id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub content: String,
    pub is_mentioned: bool,
    pub explicit_trust_tier: Option<TrustTier>,
    pub chat_display_name: Option<String>,
}
