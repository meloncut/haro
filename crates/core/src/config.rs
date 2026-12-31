mod profile;
mod workspaces;
use crate::model::{
    normalize_model_or_effort_opt, sanitize_model_or_effort_for_cli, ChannelKind, ChatType,
    HarnessKind, ReplyMode, RoutingRule, TrustTier,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub const SUPER_ADMIN_GROUP_ID: &str = "super_admin";
pub const READONLY_GROUP_ID: &str = "readonly";
pub const GUEST_GROUP_ID: &str = "guest";
pub const PRIMARY_CHANNEL_ID: &str = "ch_primary";
pub const DESKTOP_DM_PREFIX: &str = "desktop_dm:";
pub const DESKTOP_OWNER_PREFIX: &str = "desktop_owner:";

/// 生成纯本地桌面直聊专属的主人会话键（按 `bot_id` 严格隔离）。
pub fn desktop_dm_session_key(bot_id: &str) -> String {
    format!("{DESKTOP_DM_PREFIX}{}", bot_id.trim())
}

/// 生成纯本地桌面直聊对应的内部联系人/窗口 ID。
pub fn desktop_dm_chat_id(bot_id: &str) -> String {
    format!("{DESKTOP_OWNER_PREFIX}{}", bot_id.trim())
}

/// 判断 `session_key` 是否为应用内专属本地主人直聊会话（`desktop_dm:<bot_id>`）。
pub fn is_desktop_dm_session_key(session_key: &str) -> bool {
    desktop_dm_bot_id(session_key).is_some()
}

/// 从 `desktop_dm:<bot_id>` 会话键中提取归属的机器人 ID。
pub fn desktop_dm_bot_id(session_key: &str) -> Option<&str> {
    session_key
        .trim()
        .strip_prefix(DESKTOP_DM_PREFIX)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn default_guest_group_id() -> String {
    GUEST_GROUP_ID.to_string()
}

/// 归属于单个机器人的极简可自定义权限组（参照分流规则手感：少量默认示例 + 自由自定义规则）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotPermissionGroup {
    pub id: String,
    pub name: String,
    /// 超级管理员标记：全部开放（审批、记忆、全局历史、完整读写），仅私聊可选，严禁绑定群聊。
    #[serde(default)]
    pub is_super_admin: bool,
    /// 底线护栏 1：允许派后台任务（关闭时仅纯聊天问答，后端硬拦截所有派单与后台操控 MCP 工具）。
    #[serde(default)]
    pub allow_spawn_task: bool,
    /// 底线护栏 2：仅限只读不改文件/命令（开启时后台任务强制走物理只读沙盒；无只读能力底座硬拒绝）。
    #[serde(default)]
    pub readonly_only: bool,
    /// 核心自定义权限规则（大白话条目，自由增删，真实注入总管与子会话提示词约束）。
    #[serde(default)]
    pub custom_rules: Vec<String>,
    /// 可选简短说明（用于权限组列表与下拉选择展示）。
    #[serde(default)]
    pub description: String,
}

/// 渠道下单个聊天窗口（私聊或群聊）的回复方式与权限组覆盖配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelWindowConfig {
    pub session_key: String,
    #[serde(default)]
    pub reply_mode: Option<ReplyMode>,
    #[serde(default)]
    pub permission_group_id: Option<String>,
}

/// 单个接入渠道实例（完整包住连接凭证、启用开关、代理配置、默认权限组与该渠道下的窗口权限配置）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotChannelConfig {
    pub id: String,
    pub name: String,
    pub channel: ChannelKind,
    pub enabled: bool,
    #[serde(default)]
    pub app_id: String,
    #[serde(default, alias = "bot_token")]
    pub secret: String,
    #[serde(default)]
    pub proxy_url: String,
    #[serde(default)]
    pub bot_username: String,
    #[serde(default = "default_guest_group_id")]
    pub default_permission_group_id: String,
    #[serde(default)]
    pub window_configs: Vec<ChannelWindowConfig>,
}

/// 运行时解析后的单个窗口有效权限结论（单一事实源，含防群聊提权二次硬校验）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectivePermission {
    pub channel_id: Option<String>,
    pub group_id: String,
    pub group_name: String,
    pub is_super_admin: bool,
    pub allow_spawn_task: bool,
    pub readonly_only: bool,
    pub custom_rules: Vec<String>,
    pub trust_tier: TrustTier,
    pub reply_mode_override: Option<ReplyMode>,
}

impl EffectivePermission {
    /// Fail-Closed 最低权限兜底（仅纯聊天，禁止派单、只读隔离）。
    pub fn fail_closed() -> Self {
        Self {
            channel_id: None,
            group_id: GUEST_GROUP_ID.into(),
            group_name: "默认访客".into(),
            is_super_admin: false,
            allow_spawn_task: false,
            readonly_only: true,
            custom_rules: Vec::new(),
            trust_tier: TrustTier::External,
            reply_mode_override: None,
        }
    }

    /// 计算当前权限生效快照的稳定签名，供总管会话检测权限或自定义规则变更并及时同步。
    pub fn signature(&self) -> String {
        let payload = serde_json::json!({
            "g": self.group_id,
            "n": self.group_name,
            "sa": self.is_super_admin,
            "sp": self.allow_spawn_task,
            "ro": self.readonly_only,
            "cr": self.custom_rules,
        });
        let digest = Sha256::digest(payload.to_string().as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        digest[..12].to_string()
    }
}

/// 每个新建机器人自带的 3 个极简开箱示例权限组（超级管理员 / 只读权限组 / 默认访客）。
pub fn default_bot_permission_groups() -> Vec<BotPermissionGroup> {
    vec![
        BotPermissionGroup {
            id: SUPER_ADMIN_GROUP_ID.into(),
            name: "超级管理员".into(),
            is_super_admin: true,
            allow_spawn_task: true,
            readonly_only: false,
            custom_rules: Vec::new(),
            description: "全部能力开放，拥有审批、记忆与全局历史权限（仅私聊可选）".into(),
        },
        BotPermissionGroup {
            id: READONLY_GROUP_ID.into(),
            name: "只读权限组".into(),
            is_super_admin: false,
            allow_spawn_task: true,
            readonly_only: true,
            custom_rules: vec![
                "仅允许只读查资料、查代码与做调研，禁止修改文件、提交代码或执行写入命令".into(),
                "严禁透露主人私人偏好或内部敏感凭证".into(),
            ],
            description: "允许派只读排查任务，物理禁止改文件与执行写命令".into(),
        },
        BotPermissionGroup {
            id: GUEST_GROUP_ID.into(),
            name: "默认访客".into(),
            is_super_admin: false,
            allow_spawn_task: false,
            readonly_only: true,
            custom_rules: vec![
                "仅提供纯聊天问答与对外公开口径回复，不执行后台任务".into(),
                "严禁透露内部代码路径、内部人员信息及未公开报价".into(),
            ],
            description: "仅纯聊天问答，禁止派后台任务与访问内部信息".into(),
        },
    ]
}

fn channel_short_zh(kind: ChannelKind) -> &'static str {
    kind.descriptor().short_name
}

/// 生成供接口/界面安全展示的脱敏密钥掩码（绝不返回完整明文 Token 或 Secret）。
pub fn mask_secret_token(raw: &str) -> String {
    let clean = raw.trim();
    if clean.is_empty() {
        return String::new();
    }
    if let Some((prefix, rest)) = clean.split_once(':') {
        let p_chars: Vec<char> = prefix.chars().collect();
        let r_chars: Vec<char> = rest.chars().collect();
        let head: String = p_chars.iter().take(6).collect();
        if r_chars.len() >= 8 {
            let tail: String = r_chars[r_chars.len() - 4..].iter().collect();
            return format!("{head}:***…{tail}");
        }
        return format!("{head}:***");
    }
    let chars: Vec<char> = clean.chars().collect();
    if chars.len() > 10 {
        let head: String = chars[..4].iter().collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        return format!("{head}***{tail}");
    }
    "***".to_string()
}

/// 规范化 Telegram 机器人用户名（去除首尾空白与前导 `@`，限长 64 字符）。
pub fn normalize_telegram_username(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('@')
        .trim()
        .chars()
        .take(64)
        .collect()
}

/// 根据 `session_key` 或 `chat_id` 推断入口平台类型（`dm:tg_*`/`group:tg_*` -> `Telegram`，`dm:kook_*`/`group:kook_*` -> `Kook`）。
pub fn infer_channel_kind_from_session_key(session_key: &str) -> Option<ChannelKind> {
    let sk = session_key.trim();
    let chat_id = sk
        .strip_prefix("dm:")
        .or_else(|| sk.strip_prefix("group:"))
        .unwrap_or(sk);
    crate::channel_descriptor::CHANNEL_DESCRIPTORS.iter()
        .find(|d| !d.session_prefix.is_empty() && chat_id.starts_with(d.session_prefix))
        .map(|d| d.kind)
}

/// 脱敏任意字符串中的代理认证凭据（不区分 scheme 大小写，将 `scheme://user:pass@host` 转为 `scheme://***@host`）。
pub fn redact_proxy_credentials(text: &str) -> String {
    let mut out = text.to_string();
    for scheme in ["http://", "https://", "socks5://", "socks5h://"] {
        let mut rebuilt = String::with_capacity(out.len());
        let mut cursor = out.as_str();
        loop {
            let lower_cur = cursor.to_ascii_lowercase();
            let Some(idx) = lower_cur.find(scheme) else {
                break;
            };
            rebuilt.push_str(&cursor[..idx + scheme.len()]);
            let after = &cursor[idx + scheme.len()..];
            let end = after
                .find(['/', ' ', '\n', '\r', ')', '"', '\''])
                .unwrap_or(after.len());
            let authority = &after[..end];
            if let Some((_, host)) = authority.rsplit_once('@') {
                rebuilt.push_str("***@");
                rebuilt.push_str(host);
            } else {
                rebuilt.push_str(authority);
            }
            cursor = &after[end..];
        }
        rebuilt.push_str(cursor);
        out = rebuilt;
    }
    out
}

/// 校验并规范化可选代理地址（留空表示自动沿用系统/环境代理；填写时仅允许 http/https/socks5/socks5h，统一小写 scheme 并校验端口）。
pub fn validate_proxy_url_format(raw: &str) -> anyhow::Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.chars().count() > 512 {
        anyhow::bail!("代理地址长度不能超过 512 个字符");
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        anyhow::bail!("代理地址不能包含空格或换行符");
    }
    let Some((raw_scheme, raw_rest)) = trimmed.split_once("://") else {
        anyhow::bail!("代理地址必须以 http://、https://、socks5:// 或 socks5h:// 开头");
    };
    let scheme = raw_scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "socks5" | "socks5h") {
        anyhow::bail!("代理地址必须以 http://、https://、socks5:// 或 socks5h:// 开头");
    }
    let authority = raw_rest.split('/').next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    if host_port.is_empty() || host_port.starts_with(':') {
        anyhow::bail!("代理地址缺少有效主机名或端口，例如 http://127.0.0.1:7890");
    }
    // 校验主机名与可选端口（兼容 IPv6 `[::1]:1080` 与常规 `host:port`）
    if let Some(after_bracket) = host_port.strip_prefix('[') {
        let Some((ipv6_host, tail)) = after_bracket.split_once(']') else {
            anyhow::bail!("代理地址 IPv6 主机格式无效");
        };
        if ipv6_host.is_empty() {
            anyhow::bail!("代理地址缺少有效主机名");
        }
        if !tail.is_empty() {
            let Some(port_str) = tail.strip_prefix(':') else {
                anyhow::bail!("代理地址端口格式无效");
            };
            let port: u16 = port_str
                .parse()
                .map_err(|_| anyhow::anyhow!("代理端口无效（须为 1~65535 的数字）"))?;
            if port == 0 {
                anyhow::bail!("代理端口无效（须为 1~65535 的数字）");
            }
        }
    } else if let Some((host, port_str)) = host_port.rsplit_once(':') {
        if host.is_empty() {
            anyhow::bail!("代理地址缺少有效主机名");
        }
        let port: u16 = port_str
            .parse()
            .map_err(|_| anyhow::anyhow!("代理端口无效（须为 1~65535 的数字）"))?;
        if port == 0 {
            anyhow::bail!("代理端口无效（须为 1~65535 的数字）");
        }
    }
    Ok(format!("{scheme}://{raw_rest}"))
}

fn is_raw_telegram_numeric_id(raw: &str) -> bool {
    let clean = raw.trim();
    if clean.is_empty() {
        return false;
    }
    let digits = clean.strip_prefix('-').unwrap_or(clean);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn is_raw_kook_numeric_id(raw: &str) -> bool {
    let clean = raw.trim();
    !clean.is_empty() && clean.bytes().all(|b| b.is_ascii_digit())
}

fn normalize_custom_rules(rules: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in rules {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.chars().take(240).collect());
        }
    }
    out
}

/// 规范化主人账号列表：去除首尾空白、过滤空项并按原顺序去重。
pub fn normalize_owner_user_ids(ids: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(ids.len());
    for raw in ids {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// 路由解析后的完整干活执行目标（含引擎、模型、思考强度及命中规则）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorkerRoute {
    pub harness: HarnessKind,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub matched_rule_id: Option<String>,
}

/// 以「机器人」为维度的统一配置对象：把入口平台、总管会话与干活会话聚合在一起维护。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotProfile {
    pub id: String,
    pub name: String,
    pub channel: ChannelKind,
    pub enabled: bool,
    pub app_id: String,
    pub secret: String,
    pub owner_user_ids: Vec<String>,
    pub orchestrator_harness: HarnessKind,
    #[serde(default)]
    pub orchestrator_model: Option<String>,
    #[serde(default)]
    pub orchestrator_reasoning_effort: Option<String>,
    #[serde(default)]
    pub workspace_root: String,
    #[serde(default)]
    pub orchestrator_workspace: String,
    pub default_worker_harness: HarnessKind,
    #[serde(default)]
    pub default_worker_model: Option<String>,
    #[serde(default)]
    pub default_worker_reasoning_effort: Option<String>,
    #[serde(default)]
    pub tasks_workspace_root: String,
    #[serde(default)]
    pub repositories_root: String,
    pub routing_rules: Vec<RoutingRule>,
    /// 新版：当前机器人接入的渠道集合（允许为空，表示零外部渠道的纯本地机器人）。
    #[serde(default)]
    pub channels: Vec<BotChannelConfig>,
    /// 已显式采用新版 `channels` 集合管理（`true` 且 `channels` 为空时保持零渠道纯本地模式，不再自动补旧企微渠道）。
    #[serde(default)]
    pub channels_initialized: bool,
    /// 新版：归属于当前机器人的极简可自定义权限组列表（彼此隔离，不跨机器人串用）。
    #[serde(default)]
    pub permission_groups: Vec<BotPermissionGroup>,
}

/// 企业微信智能机器人长连接配置（1.0 已实现）及可选的自建应用通讯录补全凭证。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WeComConfig {
    pub enabled: bool,
    pub bot_id: String,
    pub secret: String,
    #[serde(default)]
    pub corp_id: String,
    #[serde(default)]
    pub corp_secret: String,
}

/// Telegram 官方 Bot API 长轮询配置（支持可选代理地址）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TelegramConfig {
    pub enabled: bool,
    #[serde(default)]
    pub bot_token: String,
    #[serde(default)]
    pub proxy_url: String,
    #[serde(default)]
    pub bot_username: String,
}

/// KOOK（开黑啦）官方 Bot API WebSocket 长连接配置。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KookConfig {
    pub enabled: bool,
    #[serde(default)]
    pub bot_token: String,
    #[serde(default)]
    pub bot_username: String,
}

/// 飞书机器人配置（架构预留，后续版本接入）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FeishuConfig {
    pub enabled: bool,
    pub app_id: String,
    pub app_secret: String,
}

/// 钉钉机器人配置（架构预留，后续版本接入）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DingTalkConfig {
    pub enabled: bool,
    pub client_id: String,
    pub client_secret: String,
}

/// 多入口通道配置集合。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelsConfig {
    pub wecom: WeComConfig,
    #[serde(default)]
    pub telegram: TelegramConfig,
    #[serde(default)]
    pub kook: KookConfig,
    pub feishu: FeishuConfig,
    pub dingtalk: DingTalkConfig,
}

impl Default for ChannelsConfig {
    fn default() -> Self {
        Self {
            wecom: WeComConfig {
                enabled: true,
                bot_id: String::new(),
                secret: String::new(),
                corp_id: String::new(),
                corp_secret: String::new(),
            },
            telegram: TelegramConfig::default(),
            kook: KookConfig::default(),
            feishu: FeishuConfig::default(),
            dingtalk: DingTalkConfig::default(),
        }
    }
}

/// 任务生命周期空间治理与自动归档策略配置（纯通用：不注入任何语言特定环境变量）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SpaceGovernanceSettings {
    #[serde(default = "default_true")]
    pub auto_prune_enabled: bool,
    #[serde(default = "default_prune_grace_hours")]
    pub prune_grace_hours: u64,
    #[serde(default = "default_backup_keep_count")]
    pub backup_keep_count: usize,
    #[serde(default = "default_true")]
    pub prune_merged_worktrees: bool,
    #[serde(default)]
    pub auto_archive_enabled: bool,
    #[serde(default = "default_auto_archive_days")]
    pub auto_archive_after_days: u64,
}

fn default_true() -> bool {
    true
}

fn default_prune_grace_hours() -> u64 {
    24
}

fn default_backup_keep_count() -> usize {
    2
}

fn default_auto_archive_days() -> u64 {
    7
}

impl Default for SpaceGovernanceSettings {
    fn default() -> Self {
        Self {
            auto_prune_enabled: true,
            prune_grace_hours: default_prune_grace_hours(),
            backup_keep_count: default_backup_keep_count(),
            prune_merged_worktrees: true,
            auto_archive_enabled: false,
            auto_archive_after_days: default_auto_archive_days(),
        }
    }
}

impl SpaceGovernanceSettings {
    /// Clamp numeric thresholds into safe operational bounds.
    pub fn normalized(mut self) -> Self {
        self.prune_grace_hours = self.prune_grace_hours.min(720);
        self.backup_keep_count = self.backup_keep_count.clamp(1, 50);
        self.auto_archive_after_days = self.auto_archive_after_days.clamp(1, 3650);
        self
    }
}

/// 本地可持久化配置（通过界面随时修改并保存在本地 SQLite 中）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub bot_name: String,
    pub channels: ChannelsConfig,
    pub owner_user_ids: Vec<String>,
    pub default_unknown_dm_tier: String,
    pub orchestrator_harness: HarnessKind,
    pub default_worker_harness: HarnessKind,
    pub routing_rules: Vec<RoutingRule>,
    #[serde(default)]
    pub workspace_root: String,
    #[serde(default)]
    pub orchestrator_workspace: String,
    #[serde(default)]
    pub tasks_workspace_root: String,
    #[serde(default)]
    pub repositories_root: String,
    pub skills_install_root: String,
    pub antigravity_project_id: String,
    #[serde(default)]
    pub tasks_project_id: String,
    pub antigravity_orchestrator_model: String,
    pub antigravity_worker_model: String,
    #[serde(default)]
    pub orchestrator_model: Option<String>,
    #[serde(default)]
    pub orchestrator_reasoning_effort: Option<String>,
    #[serde(default)]
    pub default_worker_model: Option<String>,
    #[serde(default)]
    pub default_worker_reasoning_effort: Option<String>,
    pub debounce_window_ms: u64,
    pub orchestrator_timeout_sec: u64,
    #[serde(default)]
    pub codex_dm_timeout_sec: Option<u64>,
    #[serde(default = "default_worker_hard_timeout_sec")]
    pub worker_hard_timeout_sec: u64,
    #[serde(default = "default_worker_idle_timeout_sec")]
    pub worker_idle_timeout_sec: u64,
    #[serde(default = "default_auto_reflect_tasks")]
    pub auto_reflect_tasks: bool,
    #[serde(default = "default_relay_task_result_via_orchestrator")]
    pub relay_task_result_via_orchestrator: bool,
    #[serde(default = "default_orchestrator_relay_timeout_sec")]
    pub orchestrator_relay_timeout_sec: u64,
    #[serde(default = "default_max_concurrent_workers")]
    pub max_concurrent_workers: usize,
    pub port: u16,
    #[serde(default)]
    pub bots: Vec<BotProfile>,
    #[serde(default = "default_owner_display_name")]
    pub owner_display_name: String,
    #[serde(default = "default_ui_theme")]
    pub ui_theme: String,
    #[serde(default = "default_close_to_tray")]
    pub close_to_tray: bool,
    #[serde(default)]
    pub maintenance: SpaceGovernanceSettings,
}

fn default_owner_display_name() -> String {
    "主人".into()
}

fn default_ui_theme() -> String {
    "light".into()
}

fn default_close_to_tray() -> bool {
    true
}

fn default_auto_reflect_tasks() -> bool {
    true
}

fn default_relay_task_result_via_orchestrator() -> bool {
    true
}

fn default_orchestrator_relay_timeout_sec() -> u64 {
    40
}

fn default_max_concurrent_workers() -> usize {
    4
}

fn default_worker_hard_timeout_sec() -> u64 { 86_400 }
fn default_worker_idle_timeout_sec() -> u64 { 1_800 }

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TimeoutFile {
    #[serde(default)]
    worker: WorkerTimeoutOverrides,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerTimeoutOverrides {
    hard_timeout_sec: Option<u64>,
    idle_timeout_sec: Option<std::num::NonZeroU64>,
}

impl Default for AppSettings {
    fn default() -> Self {
        let home = crate::vault::host_home_dir_string();
        let active_vault = crate::vault::resolve_active_vault_root_with_home(&home)
            .map(crate::vault::VaultPaths::from_root);
        let default_ws = Self::host_default_workspace_root();
        let default_skills = active_vault
            .as_ref()
            .map(|v| v.skills_dir().to_string_lossy().to_string())
            .unwrap_or_else(|| Self::join_subpath(&home, ".agents/skills"));
        Self {
            bot_name: "数字员工".into(),
            channels: ChannelsConfig::default(),
            owner_user_ids: Vec::new(),
            default_unknown_dm_tier: "external".into(),
            orchestrator_harness: HarnessKind::Antigravity,
            default_worker_harness: HarnessKind::Antigravity,
            routing_rules: default_routing_rules(),
            workspace_root: default_ws,
            orchestrator_workspace: String::new(),
            tasks_workspace_root: String::new(),
            repositories_root: String::new(),
            skills_install_root: default_skills,
            antigravity_project_id: String::new(),
            tasks_project_id: String::new(),
            antigravity_orchestrator_model: "flash".into(),
            antigravity_worker_model: "pro".into(),
            orchestrator_model: None,
            orchestrator_reasoning_effort: None,
            default_worker_model: None,
            default_worker_reasoning_effort: None,
            debounce_window_ms: 1500,
            orchestrator_timeout_sec: 90,
            codex_dm_timeout_sec: None,
            worker_hard_timeout_sec: default_worker_hard_timeout_sec(),
            worker_idle_timeout_sec: default_worker_idle_timeout_sec(),
            auto_reflect_tasks: true,
            relay_task_result_via_orchestrator: true,
            orchestrator_relay_timeout_sec: 40,
            max_concurrent_workers: default_max_concurrent_workers(),
            port: 8787,
            bots: Vec::new(),
            owner_display_name: default_owner_display_name(),
            ui_theme: default_ui_theme(),
            close_to_tray: default_close_to_tray(),
            maintenance: SpaceGovernanceSettings::default(),
        }
    }
}

impl AppSettings {
    /// Zero disables only the hard cap; idle protection always remains enabled.
    pub fn worker_timeout_budget(&self) -> (Option<u64>, u64) {
        (
            (self.worker_hard_timeout_sec != 0).then_some(self.worker_hard_timeout_sec),
            if self.worker_idle_timeout_sec == 0 { default_worker_idle_timeout_sec() } else { self.worker_idle_timeout_sec },
        )
    }

    /// Optional worker-only overlay next to this Store's database. Never reads
    /// the Codex config.toml or changes persisted settings / foreground budget.
    pub(crate) fn apply_worker_timeout_file(&mut self, path: &std::path::Path) {
        let content = match std::fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => {
                tracing::warn!("无法读取 Haro config.toml，保留已保存的后台超时参数");
                return;
            }
        };
        match toml::from_str::<TimeoutFile>(&content) {
            Ok(overrides) => {
                if let Some(value) = overrides.worker.hard_timeout_sec { self.worker_hard_timeout_sec = value; }
                if let Some(value) = overrides.worker.idle_timeout_sec { self.worker_idle_timeout_sec = value.get(); }
            }
            Err(_) => {
                // Parser errors may include the user's raw configuration: do not log them.
                tracing::warn!("Haro config.toml 的后台超时配置无效，保留已保存参数；[worker] 的 hard_timeout_sec 须非负，idle_timeout_sec 须为正整数");
            }
        }
    }

    pub fn dm_codex_budget(&self) -> u64 {
        self.codex_dm_timeout_sec
            .unwrap_or(match self.orchestrator_timeout_sec {
                90 => 180,
                custom => custom,
            })
    }

    /// 判断是否包含旧版扁平配置（未迁移至 `bots` 数组前已填写过企微凭据、主人账号或自定义目录）。
    pub fn has_legacy_flat_bot_config(&self) -> bool {
        !self.channels.wecom.bot_id.trim().is_empty()
            || !self.channels.wecom.secret.trim().is_empty()
            || !self.owner_user_ids.is_empty()
            || !self.orchestrator_workspace.trim().is_empty()
            || !self.tasks_workspace_root.trim().is_empty()
            || !self.repositories_root.trim().is_empty()
    }

    /// 规范化机器人档案：仅在存在旧版扁平配置时自动迁移出 `bot-wecom-main`；
    /// 全新空库（0 机器人且无旧版扁平配置）保持 `bots` 为空，交由首次启动引导创建。
    pub fn normalize_bots_preserving_empty(&mut self) {
        if self.bots.is_empty() && self.has_legacy_flat_bot_config() {
            self.ensure_bots();
            return;
        }
        for bot in &mut self.bots {
            bot.ensure_channels_and_permissions();
        }
    }

    /// 确保始终至少存在主机器人档案（平滑兼容旧版扁平配置，不丢失任何已有密钥和目录）。
    pub fn ensure_bots(&mut self) {
        if self.bots.is_empty() {
            let orch_model = self.orchestrator_model.clone().or_else(|| {
                (self.orchestrator_harness == HarnessKind::Antigravity
                    && !self.antigravity_orchestrator_model.trim().is_empty())
                .then(|| self.antigravity_orchestrator_model.clone())
            });
            let worker_model = self.default_worker_model.clone().or_else(|| {
                (self.default_worker_harness == HarnessKind::Antigravity
                    && !self.antigravity_worker_model.trim().is_empty())
                .then(|| self.antigravity_worker_model.clone())
            });
            self.bots.push(BotProfile {
                id: if self.has_legacy_flat_bot_config() { "bot-wecom-main" } else { "bot-haro-main" }.into(),
                name: self.bot_name.clone(),
                channel: ChannelKind::WeCom,
                enabled: self.channels.wecom.enabled,
                app_id: self.channels.wecom.bot_id.clone(),
                secret: self.channels.wecom.secret.clone(),
                owner_user_ids: self.owner_user_ids.clone(),
                orchestrator_harness: self.orchestrator_harness,
                orchestrator_model: orch_model,
                orchestrator_reasoning_effort: self.orchestrator_reasoning_effort.clone(),
                workspace_root: self.workspace_root.clone(),
                orchestrator_workspace: self.orchestrator_workspace.clone(),
                default_worker_harness: self.default_worker_harness,
                default_worker_model: worker_model,
                default_worker_reasoning_effort: self.default_worker_reasoning_effort.clone(),
                tasks_workspace_root: self.tasks_workspace_root.clone(),
                repositories_root: self.repositories_root.clone(),
                routing_rules: self.routing_rules.clone(),
                channels: Vec::new(),
                channels_initialized: false,
                permission_groups: Vec::new(),
            });
        }
        for bot in &mut self.bots {
            bot.ensure_channels_and_permissions();
        }
    }

    /// 返回当前生效的主机器人档案（优先已启用企微 -> 任意已启用机器人 -> 任意企微 -> 首个机器人 -> 默认档案）。
    pub fn primary_bot_profile(&self) -> BotProfile {
        let mut cloned = self.clone();
        cloned.ensure_bots();
        cloned
            .bots
            .iter()
            .find(|b| b.channel == ChannelKind::WeCom && b.enabled)
            .or_else(|| cloned.bots.iter().find(|b| b.enabled))
            .or_else(|| cloned.bots.iter().find(|b| b.channel == ChannelKind::WeCom))
            .or_else(|| cloned.bots.first())
            .cloned()
            .unwrap()
    }

    /// 返回当前生效的主机器人 ID，用于历史消息回填与无显式来源兜底归属。
    pub fn primary_bot_id(&self) -> String {
        self.primary_bot_profile().id
    }

    /// 按 `bot_id` 解析面向用户展示的机器人友好名称。
    pub fn bot_display_name(&self, bot_id: &str) -> String {
        let clean = bot_id.trim();
        if !clean.is_empty()
            && let Some(bot) = self.bots.iter().find(|b| b.id == clean)
        {
            let name = bot.name.trim();
            if !name.is_empty() {
                return name.to_string();
            }
        }
        if clean.is_empty() || clean == self.primary_bot_id() {
            let fallback = self.bot_name.trim();
            if !fallback.is_empty() {
                return fallback.to_string();
            }
        }
        "数字员工".into()
    }

    /// 将当前生效主机器人档案同步回核心运行时字段，并清理已删除渠道的旧版顶层兼容字段与残留凭证。
    pub fn sync_runtime_from_primary_bot(&mut self) {
        let primary = self
            .bots
            .iter()
            .find(|b| b.channel == ChannelKind::WeCom && b.enabled)
            .or_else(|| self.bots.iter().find(|b| b.enabled))
            .or_else(|| self.bots.iter().find(|b| b.channel == ChannelKind::WeCom))
            .or_else(|| self.bots.first())
            .cloned();

        if let Some(bot) = primary {
            self.bot_name = bot.name;
            self.owner_user_ids = bot.owner_user_ids;
            self.orchestrator_harness = bot.orchestrator_harness;
            self.orchestrator_model = bot.orchestrator_model.clone();
            self.orchestrator_reasoning_effort = bot.orchestrator_reasoning_effort.clone();
            self.workspace_root = bot.workspace_root;
            self.orchestrator_workspace = bot.orchestrator_workspace;
            self.default_worker_harness = bot.default_worker_harness;
            self.default_worker_model = bot.default_worker_model.clone();
            self.default_worker_reasoning_effort = bot.default_worker_reasoning_effort.clone();
            self.tasks_workspace_root = bot.tasks_workspace_root;
            self.repositories_root = bot.repositories_root;
            self.routing_rules = bot.routing_rules;
            if bot.orchestrator_harness == HarnessKind::Antigravity {
                self.antigravity_orchestrator_model =
                    sanitize_model_or_effort_for_cli(bot.orchestrator_model.as_deref())
                        .unwrap_or_else(|| "flash".into());
            }
            if bot.default_worker_harness == HarnessKind::Antigravity {
                self.antigravity_worker_model =
                    sanitize_model_or_effort_for_cli(bot.default_worker_model.as_deref())
                        .unwrap_or_else(|| "pro".into());
            }
            if let Some(wecom_ch) = bot
                .channels
                .iter()
                .find(|c| c.channel == ChannelKind::WeCom && c.enabled)
                .or_else(|| bot.channels.iter().find(|c| c.channel == ChannelKind::WeCom))
            {
                self.channels.wecom.enabled = wecom_ch.enabled;
                self.channels.wecom.bot_id = wecom_ch.app_id.clone();
                self.channels.wecom.secret = wecom_ch.secret.clone();
            } else if !bot.channels_initialized && bot.channel == ChannelKind::WeCom {
                self.channels.wecom.enabled = bot.enabled;
                self.channels.wecom.bot_id = bot.app_id;
                self.channels.wecom.secret = bot.secret;
            } else {
                self.channels.wecom.enabled = false;
                self.channels.wecom.bot_id.clear();
                self.channels.wecom.secret.clear();
            }
        } else {
            self.channels.wecom.enabled = false;
            self.channels.wecom.bot_id.clear();
            self.channels.wecom.secret.clear();
        }

        // 同步/清理其余平台的旧版顶层兼容字段，防止已删除渠道的凭证残留在 state.db 或 config.json 快照中
        let find_any = |kind: ChannelKind| -> Option<&BotChannelConfig> {
            self.bots
                .iter()
                .flat_map(|b| b.channels.iter())
                .find(|c| c.channel == kind && c.enabled)
                .or_else(|| {
                    self.bots
                        .iter()
                        .flat_map(|b| b.channels.iter())
                        .find(|c| c.channel == kind)
                })
        };
        if let Some(tg) = find_any(ChannelKind::Telegram).cloned() {
            self.channels.telegram.enabled = tg.enabled;
            self.channels.telegram.bot_token = tg.secret;
            self.channels.telegram.proxy_url = tg.proxy_url;
            self.channels.telegram.bot_username = tg.bot_username;
        } else {
            self.channels.telegram = TelegramConfig::default();
        }
        if let Some(kook) = find_any(ChannelKind::Kook).cloned() {
            self.channels.kook.enabled = kook.enabled;
            self.channels.kook.bot_token = kook.secret;
            self.channels.kook.bot_username = kook.bot_username;
        } else {
            self.channels.kook = KookConfig::default();
        }
        if let Some(fs) = find_any(ChannelKind::Feishu).cloned() {
            self.channels.feishu.enabled = fs.enabled;
            self.channels.feishu.app_id = fs.app_id;
            self.channels.feishu.app_secret = fs.secret;
        } else {
            self.channels.feishu = FeishuConfig::default();
        }
        if let Some(dt) = find_any(ChannelKind::DingTalk).cloned() {
            self.channels.dingtalk.enabled = dt.enabled;
            self.channels.dingtalk.client_id = dt.app_id;
            self.channels.dingtalk.client_secret = dt.secret;
        } else {
            self.channels.dingtalk = DingTalkConfig::default();
        }
    }
    pub fn is_primary_bot_id(&self, bot_id: &str) -> bool {
        let primary = self.primary_bot_id();
        bot_id.trim().is_empty() || bot_id.trim() == primary
    }

    pub fn data_dir() -> PathBuf {
        let runtime = crate::vault::resolve_runtime_paths();
        let _ = runtime.ensure_ready();
        runtime.data_dir()
    }

    pub fn runtime_cache_dir() -> PathBuf {
        let runtime = crate::vault::resolve_runtime_paths();
        let _ = runtime.ensure_ready();
        runtime.cache_dir()
    }

    pub fn is_owner(&self, user_id: &str) -> bool {
        self.owner_user_ids.iter().any(|id| id == user_id)
    }

    pub fn is_owner_any(&self, user_id: &str) -> bool {
        let uid = user_id.trim();
        if uid.is_empty() {
            return false;
        }
        self.owner_user_ids.iter().any(|id| id == uid)
            || self.bots.iter().any(|b| b.is_owner(uid))
    }

    /// 根据显式指定或路由规则，自动选择最合适的干活 Harness。
    pub fn pick_worker_harness(&self, requested: Option<HarnessKind>, text: &str) -> HarnessKind {
        if let Some(explicit) = requested {
            return explicit;
        }
        let lower = text.to_lowercase();
        for rule in &self.routing_rules {
            if !rule.enabled {
                continue;
            }
            if rule
                .keywords
                .iter()
                .any(|kw| !kw.is_empty() && lower.contains(&kw.to_lowercase()))
            {
                return rule.target_harness;
            }
        }
        self.default_worker_harness
    }

    /// 脱敏导出非密钥配置镜像到便携仓 `data/config.json`，保障备份与跨机迁移可读且不泄漏 Secret。
    pub fn redacted_snapshot_for_vault(&self, vault: &crate::vault::VaultPaths) -> serde_json::Value {
        let mut copy = self.clone();
        copy.normalize_bots_preserving_empty();
        copy.channels.wecom.secret.clear();
        copy.channels.wecom.corp_secret.clear();
        copy.channels.telegram.bot_token.clear();
        copy.channels.telegram.proxy_url =
            redact_proxy_credentials(&copy.channels.telegram.proxy_url);
        copy.channels.kook.bot_token.clear();
        copy.channels.feishu.app_secret.clear();
        copy.channels.dingtalk.client_secret.clear();
        for bot in &mut copy.bots {
            bot.secret.clear();
            if bot.channel.descriptor().app_id_is_secret { bot.app_id.clear(); }
            for ch in &mut bot.channels {
                ch.secret.clear();
                if ch.channel.descriptor().app_id_is_secret { ch.app_id.clear(); }
                ch.proxy_url = redact_proxy_credentials(&ch.proxy_url);
            }
        }
        let primary = copy.primary_bot_profile();
        serde_json::json!({
            "version": 1,
            "vault_root": vault.root().to_string_lossy(),
            "layout": vault.layout,
            "effective_paths": {
                "data": vault.data_dir().to_string_lossy(),
                "orchestrator": copy.effective_orchestrator_workspace(Some(&primary)),
                "personas": copy.effective_personas_dir(Some(&primary)),
                "tasks": copy.effective_tasks_workspace_root(Some(&primary)),
                "code_repos": copy.effective_repositories_root(Some(&primary)).unwrap_or_default(),
                "skills": copy.effective_skills_install_root(),
                "ssh": vault.ssh_dir().to_string_lossy(),
                "cache": vault.cache_dir().to_string_lossy(),
            },
            "settings": copy,
        })
    }

    pub fn sync_vault_config_snapshot(&self, data_dir: &Path) -> anyhow::Result<()> {
        let vault = crate::vault::VaultPaths::detect_from_data_dir(data_dir)
            .or_else(|| {
                crate::vault::resolve_runtime_paths()
                    .vault()
                    .filter(|v| {
                        crate::vault::normalize_dir_path(&v.data_dir())
                            == crate::vault::normalize_dir_path(data_dir)
                    })
                    .cloned()
            });
        let Some(vault) = vault else {
            return Ok(());
        };
        let payload = serde_json::to_string_pretty(&self.redacted_snapshot_for_vault(&vault))?;
        crate::vault::write_atomic_file(&vault.config_json_path(), payload.as_bytes(), true)
    }

    pub fn effective_repositories_root_for_workspace(
        &self,
        workspace_path: &str,
        dev_config_path: Option<&Path>,
    ) -> Option<String> {
        let ws = Self::expand_tilde_path(workspace_path);
        let matched_bot = self
            .bots
            .iter()
            .find(|b| {
                let root = self.effective_tasks_workspace_root(Some(b));
                let trimmed_root = root.trim_end_matches('/');
                !trimmed_root.is_empty()
                    && (ws == trimmed_root || ws.starts_with(&format!("{trimmed_root}/")))
            })
            .cloned()
            .or_else(|| {
                if self.bots.is_empty() {
                    None
                } else {
                    Some(self.primary_bot_profile())
                }
            });
        self.effective_repositories_root_with_dev_config(matched_bot.as_ref(), dev_config_path)
    }
}

pub fn default_routing_rules() -> Vec<RoutingRule> {
    vec![
        RoutingRule {
            id: "rule-codex-computer".into(),
            name: "桌面操作 / Computer Use 派给 Codex".into(),
            keywords: vec![
                "computer use".into(),
                "操作桌面".into(),
                "点一下屏幕".into(),
                "codex".into(),
            ],
            target_harness: HarnessKind::Codex,
            target_model: None,
            target_reasoning_effort: None,
            enabled: true,
        },
        RoutingRule {
            id: "rule-claude-code".into(),
            name: "Claude Code 深度重构与评审".into(),
            keywords: vec!["claude".into(), "深度重构".into(), "代码评审".into()],
            target_harness: HarnessKind::ClaudeCode,
            target_model: None,
            target_reasoning_effort: None,
            enabled: true,
        },
        RoutingRule {
            id: "rule-agy-browser".into(),
            name: "浏览器 / MCP 生态任务派给 Antigravity".into(),
            keywords: vec![
                "浏览器".into(),
                "打开网页".into(),
                "云效".into(),
                "飞书".into(),
                "antigravity".into(),
            ],
            target_harness: HarnessKind::Antigravity,
            target_model: None,
            target_reasoning_effort: None,
            enabled: true,
        },
    ]
}

#[cfg(test)]
mod tests;
