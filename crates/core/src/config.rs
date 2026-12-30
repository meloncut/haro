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
    match kind {
        ChannelKind::WeCom => "企业微信",
        ChannelKind::Telegram => "Telegram",
        ChannelKind::Kook => "KOOK",
        ChannelKind::Discord => "Discord",
        ChannelKind::Slack => "Slack",
        ChannelKind::Feishu => "飞书",
        ChannelKind::DingTalk => "钉钉",
    }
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
    if chat_id.starts_with("tg_") {
        Some(ChannelKind::Telegram)
    } else if chat_id.starts_with("discord_") {
        Some(ChannelKind::Discord)
    } else if chat_id.starts_with("slack_") {
        Some(ChannelKind::Slack)
    } else if chat_id.starts_with("kook_") {
        Some(ChannelKind::Kook)
    } else {
        None
    }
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

impl BotProfile {
    pub fn is_owner(&self, user_id: &str) -> bool {
        let uid = user_id.trim();
        if uid.is_empty() {
            return false;
        }
        if self.owner_user_ids.iter().any(|id| id == uid) {
            return true;
        }
        let target_sk = format!("dm:{uid}");
        self.channels.iter().any(|ch| {
            ch.window_configs.iter().any(|wc| {
                wc.session_key == target_sk
                    && wc.permission_group_id.as_deref().is_some_and(|gid| {
                        self.permission_groups
                            .iter()
                            .any(|g| g.id == gid && g.is_super_admin)
                    })
            })
        })
    }

    /// 查找本机器人的超级管理员组 ID（无则返回 None）。
    pub fn super_admin_group_id(&self) -> Option<&str> {
        self.permission_groups
            .iter()
            .find(|g| g.is_super_admin)
            .map(|g| g.id.as_str())
    }

    /// 查找本机器人的安全兜底非超管组 ID（优先 guest，否则第一个非超管且禁派单组，再否则任意非超管组）。
    pub fn fallback_non_admin_group_id(&self) -> Option<&str> {
        self.permission_groups
            .iter()
            .find(|g| !g.is_super_admin && g.id == GUEST_GROUP_ID)
            .or_else(|| {
                self.permission_groups
                    .iter()
                    .find(|g| !g.is_super_admin && !g.allow_spawn_task)
            })
            .or_else(|| self.permission_groups.iter().find(|g| !g.is_super_admin))
            .map(|g| g.id.as_str())
    }

    /// 幂等补齐新旧配置的 `permission_groups` 与 `channels`（平滑兼容历史单渠道与 `owner_user_ids`）。
    pub fn ensure_channels_and_permissions(&mut self) {
        if self.permission_groups.is_empty() {
            self.permission_groups = default_bot_permission_groups();
        }
        if self.super_admin_group_id().is_none() {
            self.permission_groups.insert(
                0,
                default_bot_permission_groups()
                    .into_iter()
                    .find(|g| g.is_super_admin)
                    .unwrap(),
            );
        }
        if self.fallback_non_admin_group_id().is_none() {
            self.permission_groups.push(
                default_bot_permission_groups()
                    .into_iter()
                    .find(|g| g.id == GUEST_GROUP_ID)
                    .unwrap(),
            );
        }
        for group in &mut self.permission_groups {
            if group.is_super_admin {
                group.allow_spawn_task = true;
                group.readonly_only = false;
            } else if !group.allow_spawn_task {
                group.readonly_only = true;
            }
            group.custom_rules = normalize_custom_rules(&group.custom_rules);
        }

        let fallback_gid = self
            .fallback_non_admin_group_id()
            .unwrap_or(GUEST_GROUP_ID)
            .to_string();
        let super_gid = self
            .super_admin_group_id()
            .unwrap_or(SUPER_ADMIN_GROUP_ID)
            .to_string();

        if self.channels.is_empty() {
            let has_legacy_external_config = !self.channels_initialized
                || !self.app_id.trim().is_empty()
                || !self.secret.trim().is_empty()
                || !self.owner_user_ids.is_empty();
            if has_legacy_external_config {
                let bot_label = if self.name.trim().is_empty() {
                    "默认机器人"
                } else {
                    self.name.trim()
                };
                let mut window_configs = Vec::new();
                for uid in normalize_owner_user_ids(&self.owner_user_ids) {
                    window_configs.push(ChannelWindowConfig {
                        session_key: format!("dm:{uid}"),
                        reply_mode: None,
                        permission_group_id: Some(super_gid.clone()),
                    });
                }
                self.channels.push(BotChannelConfig {
                    id: PRIMARY_CHANNEL_ID.into(),
                    name: format!("{} · {}", channel_short_zh(self.channel), bot_label),
                    channel: self.channel,
                    enabled: self.enabled,
                    app_id: self.app_id.clone(),
                    secret: self.secret.clone(),
                    proxy_url: String::new(),
                    bot_username: String::new(),
                    default_permission_group_id: fallback_gid.clone(),
                    window_configs,
                });
                self.channels_initialized = true;
            }
        } else {
            self.channels_initialized = true;
            // 历史 owner_user_ids 若不在任何渠道窗口配置里，仅补齐到同平台渠道（不跨平台误灌入已删渠道的旧账号）
            let existing_owners: HashSet<String> = self
                .channels
                .iter()
                .flat_map(|ch| ch.window_configs.iter())
                .filter_map(|wc| wc.session_key.strip_prefix("dm:").map(str::to_string))
                .collect();
            let missing_owners: Vec<String> = normalize_owner_user_ids(&self.owner_user_ids)
                .into_iter()
                .filter(|uid| !existing_owners.contains(uid))
                .collect();
            for uid in missing_owners {
                let target_idx = if uid.starts_with("tg_") {
                    self.channels
                        .iter()
                        .position(|c| c.channel == ChannelKind::Telegram)
                } else if uid.starts_with("kook_") {
                    self.channels
                        .iter()
                        .position(|c| c.channel == ChannelKind::Kook)
                } else {
                    self.channels
                        .iter()
                        .position(|c| c.channel == ChannelKind::WeCom)
                };
                if let Some(target_ch) = target_idx.and_then(|idx| self.channels.get_mut(idx)) {
                    target_ch.window_configs.push(ChannelWindowConfig {
                        session_key: format!("dm:{uid}"),
                        reply_mode: None,
                        permission_group_id: Some(super_gid.clone()),
                    });
                }
            }
            // 修复悬空或非法的渠道默认组与窗口组引用
            let valid_ids: HashSet<String> = self
                .permission_groups
                .iter()
                .map(|g| g.id.clone())
                .collect();
            let super_ids: HashSet<String> = self
                .permission_groups
                .iter()
                .filter(|g| g.is_super_admin)
                .map(|g| g.id.clone())
                .collect();
            for ch in &mut self.channels {
                if !valid_ids.contains(&ch.default_permission_group_id)
                    || super_ids.contains(&ch.default_permission_group_id)
                {
                    ch.default_permission_group_id = fallback_gid.clone();
                }
                for wc in &mut ch.window_configs {
                    if let Some(ref gid) = wc.permission_group_id {
                        let is_group_chat = wc.session_key.starts_with("group:");
                        if !valid_ids.contains(gid) || (is_group_chat && super_ids.contains(gid)) {
                            wc.permission_group_id = None;
                        }
                    }
                }
            }
        }
        self.sync_legacy_fields_from_channels();
    }

    /// 反向同步旧版顶层单渠道字段与 `owner_user_ids`，确保旧代码路径、联调和热重载完全兼容。
    pub fn sync_legacy_fields_from_channels(&mut self) {
        if let Some(primary) = self
            .channels
            .iter()
            .find(|c| c.channel == ChannelKind::WeCom && c.enabled)
            .or_else(|| self.channels.iter().find(|c| c.enabled))
            .or_else(|| self.channels.iter().find(|c| c.channel == ChannelKind::WeCom))
            .or_else(|| self.channels.first())
            .cloned()
        {
            self.channel = primary.channel;
            self.enabled = primary.enabled;
            self.app_id = primary.app_id;
            self.secret = primary.secret;
        } else if self.channels_initialized {
            // 零渠道纯本地机器人：清理旧版外部凭证，保持本地启用就绪状态
            self.enabled = true;
            self.app_id.clear();
            self.secret.clear();
        }
        let super_ids: HashSet<&str> = self
            .permission_groups
            .iter()
            .filter(|g| g.is_super_admin)
            .map(|g| g.id.as_str())
            .collect();
        let mut derived_owners = Vec::new();
        for ch in &self.channels {
            for wc in &ch.window_configs {
                if let Some(uid) = wc.session_key.strip_prefix("dm:")
                    && wc
                        .permission_group_id
                        .as_deref()
                        .is_some_and(|gid| super_ids.contains(gid))
                {
                    let clean = uid.trim();
                    if !clean.is_empty() && !derived_owners.iter().any(|x| x == clean) {
                        derived_owners.push(clean.to_string());
                    }
                }
            }
        }
        self.owner_user_ids = derived_owners;
    }

    /// 保存前严格校验与规范化权限组及渠道配置（原子校验：失败时不破坏原对象，返回明确错误供 `/api/bots/save` 拦截 400）。
    pub fn validate_and_normalize_channels_and_permissions(&mut self) -> anyhow::Result<()> {
        let mut draft = self.clone();
        draft.validate_and_normalize_channels_and_permissions_inner()?;
        *self = draft;
        Ok(())
    }

    fn validate_and_normalize_channels_and_permissions_inner(&mut self) -> anyhow::Result<()> {
        if self.permission_groups.is_empty() {
            self.permission_groups = default_bot_permission_groups();
        }
        let mut seen_gids = HashSet::new();
        for (idx, group) in self.permission_groups.iter_mut().enumerate() {
            group.id = group.id.trim().to_string();
            if group.id.is_empty() {
                group.id = format!("pg_{}", idx + 1);
            }
            if !seen_gids.insert(group.id.clone()) {
                anyhow::bail!("权限组 ID 重复：{}", group.id);
            }
            group.name = group.name.trim().to_string();
            if group.name.is_empty() {
                anyhow::bail!("权限组名称不能为空");
            }
            if group.name.chars().count() > 32 {
                anyhow::bail!("权限组名称不能超过 32 个字符");
            }
            group.description = group.description.trim().chars().take(160).collect();
            group.custom_rules = normalize_custom_rules(&group.custom_rules);
            if group.is_super_admin {
                group.allow_spawn_task = true;
                group.readonly_only = false;
            } else if !group.allow_spawn_task {
                group.readonly_only = true;
            }
        }

        if self.super_admin_group_id().is_none() {
            self.permission_groups.insert(
                0,
                default_bot_permission_groups()
                    .into_iter()
                    .find(|g| g.is_super_admin)
                    .unwrap(),
            );
        }
        if self.fallback_non_admin_group_id().is_none() {
            self.permission_groups.push(
                default_bot_permission_groups()
                    .into_iter()
                    .find(|g| g.id == GUEST_GROUP_ID)
                    .unwrap(),
            );
        }

        let valid_gids: HashSet<String> = self
            .permission_groups
            .iter()
            .map(|g| g.id.clone())
            .collect();
        let super_gids: HashSet<String> = self
            .permission_groups
            .iter()
            .filter(|g| g.is_super_admin)
            .map(|g| g.id.clone())
            .collect();
        let fallback_gid = self
            .fallback_non_admin_group_id()
            .unwrap_or(GUEST_GROUP_ID)
            .to_string();

        if self.channels.is_empty() {
            let has_legacy_external_config = !self.channels_initialized
                && (!self.app_id.trim().is_empty()
                    || !self.secret.trim().is_empty()
                    || !self.owner_user_ids.is_empty());
            if has_legacy_external_config {
                self.ensure_channels_and_permissions();
            } else {
                // 允许零外部渠道的纯本地机器人直接保存并启用
                self.channels_initialized = true;
                self.app_id.clear();
                self.secret.clear();
            }
        } else {
            self.channels_initialized = true;
            // 兼容旧客户端仅修改顶层 owner_user_ids 而未同步改 channels[*].window_configs 的保存请求
            let super_gid = self
                .super_admin_group_id()
                .unwrap_or(SUPER_ADMIN_GROUP_ID)
                .to_string();
            let existing_sks: HashSet<String> = self
                .channels
                .iter()
                .flat_map(|c| c.window_configs.iter().map(|w| w.session_key.clone()))
                .collect();
            let missing_owners: Vec<String> = normalize_owner_user_ids(&self.owner_user_ids)
                .into_iter()
                .filter(|uid| !existing_sks.contains(&format!("dm:{uid}")))
                .collect();
            for uid in missing_owners {
                let target_idx = if uid.starts_with("tg_") {
                    self.channels
                        .iter()
                        .position(|c| c.channel == ChannelKind::Telegram)
                } else if uid.starts_with("kook_") {
                    self.channels
                        .iter()
                        .position(|c| c.channel == ChannelKind::Kook)
                } else {
                    self.channels
                        .iter()
                        .position(|c| c.channel == ChannelKind::WeCom)
                };
                if let Some(target_ch) = target_idx.and_then(|idx| self.channels.get_mut(idx)) {
                    target_ch.window_configs.push(ChannelWindowConfig {
                        session_key: format!("dm:{uid}"),
                        reply_mode: None,
                        permission_group_id: Some(super_gid.clone()),
                    });
                }
            }
        }

        let mut seen_cids = HashSet::new();
        for (idx, ch) in self.channels.iter_mut().enumerate() {
            ch.id = ch.id.trim().to_string();
            if ch.id.is_empty() {
                ch.id = if idx == 0 {
                    PRIMARY_CHANNEL_ID.into()
                } else {
                    format!("ch_{}", idx + 1)
                };
            }
            if !seen_cids.insert(ch.id.clone()) {
                anyhow::bail!("接入渠道 ID 重复：{}", ch.id);
            }
            ch.name = ch.name.trim().to_string();
            if ch.name.is_empty() {
                ch.name = format!("{} · 渠道 {}", channel_short_zh(ch.channel), idx + 1);
            }
            ch.app_id = ch.app_id.trim().to_string();
            ch.secret = ch.secret.trim().to_string();
            ch.proxy_url = validate_proxy_url_format(&ch.proxy_url)?;
            ch.bot_username = normalize_telegram_username(&ch.bot_username);
            ch.default_permission_group_id = ch.default_permission_group_id.trim().to_string();
            if super_gids.contains(&ch.default_permission_group_id) {
                anyhow::bail!("渠道「{}」的新窗口默认权限组不能设为超级管理员", ch.name);
            }
            if !valid_gids.contains(&ch.default_permission_group_id) {
                ch.default_permission_group_id = fallback_gid.clone();
            }

            let mut deduped: Vec<ChannelWindowConfig> = Vec::new();
            let mut seen_sk = HashSet::new();
            for mut wc in ch.window_configs.drain(..) {
                wc.session_key = wc.session_key.trim().to_string();
                if wc.session_key.is_empty() {
                    continue;
                }
                let is_dm = wc.session_key.starts_with("dm:");
                let is_group = wc.session_key.starts_with("group:");
                if !is_dm && !is_group {
                    anyhow::bail!(
                        "窗口标识格式无效（须以 dm: 或 group: 开头）：{}",
                        wc.session_key
                    );
                }
                let raw_target_id = wc
                    .session_key
                    .strip_prefix("dm:")
                    .or_else(|| wc.session_key.strip_prefix("group:"))
                    .map(str::trim)
                    .unwrap_or("");
                if raw_target_id.is_empty() {
                    anyhow::bail!("窗口标识缺少账号或群 ID：{}", wc.session_key);
                }
                if ch.channel == ChannelKind::Telegram
                    && !raw_target_id.starts_with("tg_")
                    && is_raw_telegram_numeric_id(raw_target_id)
                {
                    let prefix = if is_group { "group:" } else { "dm:" };
                    wc.session_key = format!("{prefix}tg_{raw_target_id}");
                } else if ch.channel == ChannelKind::Kook
                    && !raw_target_id.starts_with("kook_")
                    && is_raw_kook_numeric_id(raw_target_id)
                {
                    let prefix = if is_group { "group:" } else { "dm:" };
                    wc.session_key = format!("{prefix}kook_{raw_target_id}");
                }
                if let Some(ref gid) = wc.permission_group_id {
                    let clean_gid = gid.trim();
                    if clean_gid.is_empty() {
                        wc.permission_group_id = None;
                    } else if is_group && super_gids.contains(clean_gid) {
                        anyhow::bail!(
                            "群聊窗口（{}）禁止绑定超级管理员权限组，防止群聊提权",
                            wc.session_key
                        );
                    } else if !valid_gids.contains(clean_gid) {
                        wc.permission_group_id = None;
                    } else {
                        wc.permission_group_id = Some(clean_gid.to_string());
                    }
                }
                if seen_sk.insert(wc.session_key.clone()) {
                    deduped.push(wc);
                } else if let Some(existing) =
                    deduped.iter_mut().find(|x| x.session_key == wc.session_key)
                {
                    *existing = wc;
                }
            }
            ch.window_configs = deduped;
        }

        self.sync_legacy_fields_from_channels();
        Ok(())
    }

    /// 查找指定 `channel_id` 或主渠道。
    pub fn find_channel(&self, channel_id: Option<&str>) -> Option<&BotChannelConfig> {
        if let Some(cid) = channel_id.map(str::trim).filter(|s| !s.is_empty())
            && let Some(found) = self.channels.iter().find(|c| c.id == cid)
        {
            return Some(found);
        }
        self.channels
            .iter()
            .find(|c| c.channel == ChannelKind::WeCom && c.enabled)
            .or_else(|| self.channels.iter().find(|c| c.channel == ChannelKind::WeCom))
            .or_else(|| self.channels.iter().find(|c| c.enabled))
            .or_else(|| self.channels.first())
    }

    /// 查找最适合处理指定会话的渠道（按 `channel_id` > 窗口显式归属 > `session_key` 平台前缀推断 > 主渠道）。
    pub fn find_channel_for_session(
        &self,
        channel_id: Option<&str>,
        session_key: &str,
    ) -> Option<&BotChannelConfig> {
        if let Some(cid) = channel_id.map(str::trim).filter(|s| !s.is_empty())
            && let Some(found) = self.channels.iter().find(|c| c.id == cid)
        {
            return Some(found);
        }
        let sk = session_key.trim();
        if let Some(found) = self
            .channels
            .iter()
            .find(|ch| ch.window_configs.iter().any(|w| w.session_key == sk))
        {
            return Some(found);
        }
        if let Some(inferred_kind) = infer_channel_kind_from_session_key(sk) {
            return self
                .channels
                .iter()
                .find(|c| c.channel == inferred_kind && c.enabled)
                .or_else(|| self.channels.iter().find(|c| c.channel == inferred_kind))
                .or_else(|| self.find_channel(None));
        }
        self.find_channel(None)
    }

    /// 判断当前机器人是否已配置任意外部接入渠道（为空时代表纯本地直聊机器人）。
    pub fn has_external_channels(&self) -> bool {
        !self.channels.is_empty()
    }

    /// 解析该机器人在桌面端默认直聊的主人会话键：
    /// 优先复用已绑定超级管理员的外部私聊（优先企微以共享上下文），无外部主人绑定或纯本地机器人自动使用 `desktop_dm:<bot_id>`。
    pub fn desktop_owner_session_key(&self, settings: &AppSettings) -> String {
        let super_ids: HashSet<&str> = self
            .permission_groups
            .iter()
            .filter(|g| g.is_super_admin)
            .map(|g| g.id.as_str())
            .collect();
        let pick_from_channels = |prefer_wecom: bool| -> Option<String> {
            for ch in &self.channels {
                if prefer_wecom && ch.channel != ChannelKind::WeCom {
                    continue;
                }
                for wc in &ch.window_configs {
                    if let Some(uid) = wc.session_key.strip_prefix("dm:") {
                        let clean = uid.trim();
                        if !clean.is_empty()
                            && !clean.starts_with("sim_")
                            && wc
                                .permission_group_id
                                .as_deref()
                                .is_some_and(|gid| super_ids.contains(gid))
                        {
                            return Some(format!("dm:{clean}"));
                        }
                    }
                }
            }
            None
        };
        if let Some(sk) = pick_from_channels(true).or_else(|| pick_from_channels(false)) {
            return sk;
        }
        if let Some(uid) = self
            .owner_user_ids
            .iter()
            .map(|s| s.trim())
            .find(|s| {
                if s.is_empty() || s.starts_with("sim_") {
                    return false;
                }
                let sk = format!("dm:{s}");
                self.resolve_effective_permission(
                    None,
                    &sk,
                    ChatType::Dm,
                    Some(s),
                    TrustTier::External,
                )
                .is_super_admin
            })
        {
            return format!("dm:{uid}");
        }
        if self.has_external_channels()
            && settings.is_primary_bot_id(&self.id)
            && let Some(uid) = settings
                .owner_user_ids
                .iter()
                .map(|s| s.trim())
                .find(|s| {
                    if s.is_empty() || s.starts_with("sim_") {
                        return false;
                    }
                    let sk = format!("dm:{s}");
                    let explicitly_configured = self.channels.iter().any(|ch| {
                        ch.window_configs
                            .iter()
                            .any(|w| w.session_key == sk && w.permission_group_id.is_some())
                    });
                    !explicitly_configured
                        || self
                            .resolve_effective_permission(
                                None,
                                &sk,
                                ChatType::Dm,
                                Some(s),
                                TrustTier::External,
                            )
                            .is_super_admin
                })
        {
            return format!("dm:{uid}");
        }
        desktop_dm_session_key(&self.id)
    }

    /// 后端硬校验：判断 `session_key` 是否允许在桌面端以主人身份向当前机器人发送直聊消息。
    /// 严格仅放行：当前机器人自己的 `desktop_dm:<bot_id>`，或本机器人下拥有超级管理员权限的主人私聊 `dm:<owner>`；
    /// 一切群聊、非主人同事/外部私聊、`sim_*` 模拟窗口及其他机器人的本地会话一律拒绝。
    pub fn is_allowed_desktop_chat_session(&self, settings: &AppSettings, session_key: &str) -> bool {
        let sk = session_key.trim();
        if sk.is_empty() {
            return false;
        }
        if let Some(target_bid) = desktop_dm_bot_id(sk) {
            return !self.id.trim().is_empty() && target_bid == self.id.trim();
        }
        if sk.starts_with("group:")
            || sk.starts_with("dm:sim_")
            || sk.starts_with("group:sim_")
            || sk.contains(":simulator")
        {
            return false;
        }
        let Some(uid) = sk.strip_prefix("dm:").map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        if self
            .resolve_effective_permission(None, sk, ChatType::Dm, Some(uid), TrustTier::External)
            .is_super_admin
        {
            return true;
        }
        let explicitly_configured = self.channels.iter().any(|ch| {
            ch.window_configs
                .iter()
                .any(|w| w.session_key == sk && w.permission_group_id.is_some())
        });
        !explicitly_configured
            && self.has_external_channels()
            && settings.is_primary_bot_id(&self.id)
            && settings.owner_user_ids.iter().any(|id| id.trim() == uid)
    }

    /// 运行时解析指定聊天窗口的有效权限（含群聊防提权硬校验与历史数据平滑兼容）。
    pub fn resolve_effective_permission(
        &self,
        channel_id: Option<&str>,
        session_key: &str,
        chat_type: ChatType,
        sender_id: Option<&str>,
        _legacy_trust_tier: TrustTier,
    ) -> EffectivePermission {
        let mut normalized = self.clone();
        if normalized.permission_groups.is_empty()
            || (normalized.channels.is_empty() && !normalized.channels_initialized)
        {
            normalized.ensure_channels_and_permissions();
        }
        let sk = session_key.trim();

        // -1. 桌面应用内专属本地主人会话（desktop_dm:<bot_id>）：仅允许本机器人且私聊形态，固定享受本机器人超级管理员权限
        if let Some(target_bot_id) = desktop_dm_bot_id(sk) {
            if chat_type != ChatType::Dm
                || normalized.id.trim().is_empty()
                || target_bot_id != normalized.id.trim()
            {
                return EffectivePermission::fail_closed();
            }
            let super_group = normalized
                .permission_groups
                .iter()
                .find(|g| g.is_super_admin)
                .cloned()
                .unwrap_or_else(|| {
                    default_bot_permission_groups()
                        .into_iter()
                        .find(|g| g.is_super_admin)
                        .unwrap()
                });
            return EffectivePermission {
                channel_id: None,
                group_id: super_group.id,
                group_name: super_group.name,
                is_super_admin: true,
                allow_spawn_task: true,
                readonly_only: false,
                custom_rules: super_group.custom_rules,
                trust_tier: TrustTier::Owner,
                reply_mode_override: Some(ReplyMode::Auto),
            };
        }
        let is_simulator = sk.starts_with("dm:sim_")
            || sk.starts_with("group:sim_")
            || sk.contains(":simulator");

        // 优先在指定渠道查找窗口覆盖；若未指定 channel_id 则按显式窗口配置或 session_key 平台前缀推断匹配渠道，最后落回主渠道默认组
        let matched_channel_and_win = if let Some(cid) =
            channel_id.map(str::trim).filter(|s| !s.is_empty())
        {
            normalized.channels.iter().find(|c| c.id == cid).map(|ch| {
                let win = ch.window_configs.iter().find(|w| w.session_key == sk);
                (ch, win)
            })
        } else {
            normalized
                .channels
                .iter()
                .find_map(|ch| {
                    ch.window_configs
                        .iter()
                        .find(|w| w.session_key == sk)
                        .map(|win| (ch, Some(win)))
                })
                .or_else(|| {
                    normalized
                        .find_channel_for_session(None, sk)
                        .map(|ch| (ch, None))
                })
        };

        let reply_mode_override = matched_channel_and_win
            .as_ref()
            .and_then(|(_, w)| w.and_then(|wc| wc.reply_mode));
        let resolved_channel_id = matched_channel_and_win
            .as_ref()
            .map(|(ch, _)| ch.id.clone());

        let explicit_gid = matched_channel_and_win
            .as_ref()
            .and_then(|(_, w)| w.and_then(|wc| wc.permission_group_id.as_deref()));

        // 0. 本地联调模拟器窗口（sim_* / simulator）与真实外部渠道彻底隔离，按本地联调下拉所选等级生效（群聊同样封顶非超管）
        if is_simulator {
            let sim_group = match (chat_type, _legacy_trust_tier) {
                (ChatType::Dm, TrustTier::Owner) => normalized
                    .permission_groups
                    .iter()
                    .find(|g| g.is_super_admin)
                    .cloned(),
                (_, TrustTier::Owner | TrustTier::Internal) => Some(BotPermissionGroup {
                    id: "sim_internal".into(),
                    name: "本地联调内部".into(),
                    is_super_admin: false,
                    allow_spawn_task: true,
                    readonly_only: false,
                    custom_rules: Vec::new(),
                    description: "本地联调模拟内部权限".into(),
                }),
                (_, TrustTier::External) => normalized
                    .permission_groups
                    .iter()
                    .find(|g| !g.is_super_admin && !g.allow_spawn_task)
                    .cloned(),
            };
            let Some(group) = sim_group else {
                return EffectivePermission::fail_closed();
            };
            return EffectivePermission {
                group_id: group.id,
                group_name: group.name,
                is_super_admin: group.is_super_admin && chat_type == ChatType::Dm,
                allow_spawn_task: group.is_super_admin || group.allow_spawn_task,
                readonly_only: if group.is_super_admin {
                    false
                } else {
                    !group.allow_spawn_task || group.readonly_only
                },
                custom_rules: group.custom_rules,
                trust_tier: if group.is_super_admin && chat_type == ChatType::Dm {
                    TrustTier::Owner
                } else if group.allow_spawn_task {
                    TrustTier::Internal
                } else {
                    TrustTier::External
                },
                reply_mode_override,
                channel_id: resolved_channel_id,
            };
        }

        // 1. 显式窗口覆盖优先；2. 私聊主人白名单；3. 渠道默认组
        // 注意：真实窗口严禁用可能陈旧的 chat_sessions.trust_tier 反向覆盖回落结果，确保撤权/删组立即降级生效。
        let selected_group: Option<BotPermissionGroup> = if let Some(gid) = explicit_gid {
            normalized
                .permission_groups
                .iter()
                .find(|g| g.id == gid)
                .cloned()
        } else if chat_type == ChatType::Dm
            && sk
                .strip_prefix("dm:")
                .is_some_and(|uid| normalized.is_owner(uid))
        {
            normalized
                .permission_groups
                .iter()
                .find(|g| g.is_super_admin)
                .cloned()
        } else if let Some((ch, _)) = matched_channel_and_win {
            normalized
                .permission_groups
                .iter()
                .find(|g| g.id == ch.default_permission_group_id)
                .cloned()
        } else {
            None
        };

        let Some(mut group) = selected_group else {
            return EffectivePermission::fail_closed();
        };

        // 防提权二次硬校验：非一对一私聊绝不允许生效超级管理员权限
        let sender_matches_dm = match sender_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(sid) => sk == format!("dm:{sid}") || {
                // Discord/Slack use a conversation ID for an authenticated one-to-one
                // DM, not the peer's user ID. Only an explicitly granted DM window may
                // use this mapping; never infer owner access from a channel default.
                explicit_gid.is_some() && chat_type == ChatType::Dm
                    && matched_channel_and_win.is_some_and(|(ch, _)| {
                        matches!(ch.channel, ChannelKind::Discord | ChannelKind::Slack)
                            && infer_channel_kind_from_session_key(sk) == Some(ch.channel)
                            && infer_channel_kind_from_session_key(sid) == Some(ch.channel)
                            && sk.starts_with("dm:")
                    })
            },
            None => true,
        };
        if group.is_super_admin && (chat_type != ChatType::Dm || !sender_matches_dm) {
            let fallback = matched_channel_and_win
                .and_then(|(ch, _)| {
                    normalized
                        .permission_groups
                        .iter()
                        .find(|g| g.id == ch.default_permission_group_id && !g.is_super_admin)
                })
                .or_else(|| {
                    normalized
                        .permission_groups
                        .iter()
                        .find(|g| !g.is_super_admin && !g.allow_spawn_task)
                })
                .cloned();
            match fallback {
                Some(safe_group) => group = safe_group,
                None => return EffectivePermission::fail_closed(),
            }
        }

        let is_super_admin = group.is_super_admin;
        let allow_spawn_task = is_super_admin || group.allow_spawn_task;
        let readonly_only = if is_super_admin {
            false
        } else if !allow_spawn_task {
            true
        } else {
            group.readonly_only
        };
        let trust_tier = if is_super_admin {
            TrustTier::Owner
        } else if allow_spawn_task {
            TrustTier::Internal
        } else {
            TrustTier::External
        };

        EffectivePermission {
            channel_id: resolved_channel_id,
            group_id: group.id,
            group_name: group.name,
            is_super_admin,
            allow_spawn_task,
            readonly_only,
            custom_rules: group.custom_rules,
            trust_tier,
            reply_mode_override,
        }
    }

    pub fn matching_routing_rule(
        &self,
        text: &str,
        harness_filter: Option<HarnessKind>,
    ) -> Option<&RoutingRule> {
        let lower = text.to_lowercase();
        self.routing_rules.iter().find(|rule| {
            if !rule.enabled {
                return false;
            }
            if let Some(expected) = harness_filter
                && rule.target_harness != expected
            {
                return false;
            }
            rule.keywords
                .iter()
                .any(|kw| !kw.is_empty() && lower.contains(&kw.to_lowercase()))
        })
    }

    pub fn pick_worker_harness(&self, requested: Option<HarnessKind>, text: &str) -> HarnessKind {
        if let Some(explicit) = requested {
            return explicit;
        }
        if let Some(rule) = self.matching_routing_rule(text, None) {
            return rule.target_harness;
        }
        self.default_worker_harness
    }

    /// 解析当前机器人总管会话生效的模型与思考强度（仅未迁移旧配置时兼容回退历史 `antigravity_orchestrator_model`）。
    pub fn effective_orchestrator_model_and_effort(
        &self,
        settings: &AppSettings,
    ) -> (Option<String>, Option<String>) {
        let explicit_model = sanitize_model_or_effort_for_cli(self.orchestrator_model.as_deref());
        let model = if let Some(m) = explicit_model {
            Some(m)
        } else if self.orchestrator_harness == HarnessKind::Antigravity {
            if settings.bots.is_empty() {
                sanitize_model_or_effort_for_cli(Some(
                    settings.antigravity_orchestrator_model.as_str(),
                ))
                .or_else(|| Some("flash".into()))
            } else {
                Some("flash".into())
            }
        } else {
            None
        };
        let effort =
            sanitize_model_or_effort_for_cli(self.orchestrator_reasoning_effort.as_deref());
        (model, effort)
    }

    /// 按统一优先级解析后台干活路由：
    /// 显式传参 > 命中启用规则（含手动指定同引擎时继承该规则模型与思考强度） > 同底座机器人默认 > 底座自身默认。
    pub fn resolve_worker_route(
        &self,
        settings: &AppSettings,
        requested_harness: Option<HarnessKind>,
        requested_model: Option<&str>,
        requested_effort: Option<&str>,
        text: &str,
    ) -> ResolvedWorkerRoute {
        let matched_rule = match requested_harness {
            Some(explicit) => self.matching_routing_rule(text, Some(explicit)),
            None => self.matching_routing_rule(text, None),
        };
        let harness = requested_harness
            .or_else(|| matched_rule.map(|r| r.target_harness))
            .unwrap_or(self.default_worker_harness);

        let exp_model = sanitize_model_or_effort_for_cli(requested_model);
        let exp_effort = sanitize_model_or_effort_for_cli(requested_effort);

        let rule_model = matched_rule
            .and_then(|r| sanitize_model_or_effort_for_cli(r.target_model.as_deref()));
        let rule_effort = matched_rule
            .and_then(|r| sanitize_model_or_effort_for_cli(r.target_reasoning_effort.as_deref()));

        let same_as_default = harness == self.default_worker_harness;
        let bot_default_model = if same_as_default {
            sanitize_model_or_effort_for_cli(self.default_worker_model.as_deref())
        } else {
            None
        };
        let bot_default_effort = if same_as_default {
            sanitize_model_or_effort_for_cli(self.default_worker_reasoning_effort.as_deref())
        } else {
            None
        };

        let harness_fallback_model = if harness == HarnessKind::Antigravity {
            if settings.bots.is_empty() {
                sanitize_model_or_effort_for_cli(Some(settings.antigravity_worker_model.as_str()))
                    .or_else(|| Some("pro".into()))
            } else {
                Some("pro".into())
            }
        } else {
            None
        };

        let model = exp_model
            .clone()
            .or_else(|| rule_model.clone())
            .or_else(|| bot_default_model.clone())
            .or(harness_fallback_model);

        let effort = if let Some(e) = exp_effort {
            Some(e)
        } else if let Some(ref em) = exp_model {
            if rule_model.as_ref() == Some(em) {
                rule_effort.or_else(|| {
                    (bot_default_model.as_ref() == Some(em))
                        .then_some(bot_default_effort)
                        .flatten()
                })
            } else if bot_default_model.as_ref() == Some(em) {
                bot_default_effort
            } else {
                None
            }
        } else if matched_rule.is_some() {
            if rule_effort.is_some() {
                rule_effort
            } else if rule_model.is_none() || rule_model == bot_default_model {
                bot_default_effort
            } else {
                None
            }
        } else {
            bot_default_effort
        };

        ResolvedWorkerRoute {
            harness,
            model,
            reasoning_effort: effort,
            matched_rule_id: matched_rule.map(|r| r.id.clone()),
        }
    }

    /// 校验并规范化机器人自身及路由规则中的模型/思考强度字段。
    pub fn sanitize_models_and_efforts(&mut self) -> anyhow::Result<()> {
        self.orchestrator_model =
            normalize_model_or_effort_opt(self.orchestrator_model.as_deref())?;
        self.orchestrator_reasoning_effort =
            normalize_model_or_effort_opt(self.orchestrator_reasoning_effort.as_deref())?;
        self.default_worker_model =
            normalize_model_or_effort_opt(self.default_worker_model.as_deref())?;
        self.default_worker_reasoning_effort =
            normalize_model_or_effort_opt(self.default_worker_reasoning_effort.as_deref())?;
        for rule in &mut self.routing_rules {
            rule.target_model = normalize_model_or_effort_opt(rule.target_model.as_deref())?;
            rule.target_reasoning_effort =
                normalize_model_or_effort_opt(rule.target_reasoning_effort.as_deref())?;
        }
        Ok(())
    }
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
            worker_idle_timeout_sec: 1800,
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

    /// 展开 `~` 与 `~/` 前缀为宿主 HOME 目录，非波浪线路径原样去除首尾空白。
    pub fn expand_tilde_path(raw: &str) -> String {
        crate::vault::expand_home_tilde(raw, None)
    }

    pub fn default_dev_skills_config_path() -> Option<PathBuf> {
        crate::vault::host_home_dir().map(|h| h.join(".development-skills/config.json"))
    }

    /// 规范化目录路径：展开 `~` 并去掉非根路径末尾的 `/` 或 `\`。
    fn normalize_dir_str(raw: &str) -> String {
        let expanded = Self::expand_tilde_path(raw);
        if expanded.len() > 1 {
            let trimmed = expanded.trim_end_matches(['/', '\\']);
            if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
                format!("{trimmed}\\")
            } else {
                trimmed.to_string()
            }
        } else {
            expanded
        }
    }

    fn join_subpath(root: &str, child: &str) -> String {
        let trimmed = Self::normalize_dir_str(root);
        let clean_child = child.trim_matches(['/', '\\']);
        if trimmed.is_empty() {
            return clean_child.to_string();
        }
        if trimmed == "/" {
            format!("/{clean_child}")
        } else if trimmed.ends_with('\\') {
            format!("{trimmed}{}", clean_child.replace('/', "\\"))
        } else if trimmed.contains('\\') && !trimmed.contains('/') {
            format!("{trimmed}\\{}", clean_child.replace('/', "\\"))
        } else {
            format!("{trimmed}/{clean_child}")
        }
    }

    fn infer_vault_root_from_orch(orch: &str) -> Option<String> {
        if let Some(p) = orch
            .strip_suffix("/wecom-orchestrator-hub")
            .filter(|p| !p.is_empty())
        {
            return Some(p.to_string());
        }
        if let Some((parent, tail)) = orch.rsplit_once("/conversations/")
            && !parent.is_empty()
            && !tail.is_empty()
            && !tail.contains('/')
        {
            return Some(parent.to_string());
        }
        None
    }

    /// 从兼容旧版或便携版的总管目录与任务目录反推共享工作空间总目录。
    pub fn infer_workspace_root_from_paths(orch_ws: &str, tasks_root: &str) -> Option<String> {
        let orch = Self::normalize_dir_str(orch_ws);
        let tasks = Self::normalize_dir_str(tasks_root);
        let orch_parent = Self::infer_vault_root_from_orch(&orch);
        let tasks_parent = tasks
            .strip_suffix("/wecom-tasks")
            .or_else(|| tasks.strip_suffix("/tasks"))
            .filter(|p| !p.is_empty())
            .map(str::to_string);

        match (orch_parent, tasks_parent) {
            (Some(p1), Some(p2)) if p1 == p2 => Some(p1),
            (_, Some(p2)) => Some(p2),
            (Some(p1), None) => Some(p1),
            _ => None,
        }
    }

    fn host_default_workspace_root() -> String {
        let home = crate::vault::host_home_dir_string();
        if let Some(vault_root) = crate::vault::resolve_active_vault_root_with_home(&home) {
            return vault_root.to_string_lossy().to_string();
        }
        let legacy_ws = Path::new(&home).join("workspace");
        let legacy_data = Path::new(&home).join(crate::vault::LEGACY_DATA_DIR_NAME);
        if crate::vault::VaultPaths::is_legacy_workspace_root(&legacy_ws) || legacy_data.exists() {
            return Self::join_subpath(&home, "workspace");
        }
        Self::join_subpath(&home, crate::vault::DEFAULT_PORTABLE_DIR_NAME)
    }

    /// 判断给定总目录是否显式/实际处于旧版 `~/workspace/{wecom-orchestrator-hub,wecom-tasks}` 布局。
    fn uses_legacy_subpaths_for_root(
        ws_root: &str,
        bot: Option<&BotProfile>,
        app_orch: &str,
        app_tasks: &str,
    ) -> bool {
        let ws_path = Path::new(ws_root);
        if crate::vault::VaultPaths::is_vault_root(ws_path) {
            return false;
        }
        if crate::vault::VaultPaths::is_legacy_workspace_root(ws_path) {
            return true;
        }
        let check_legacy = |raw: &str| {
            let norm = Self::normalize_dir_str(raw);
            norm.ends_with("/wecom-orchestrator-hub") || norm.ends_with("/wecom-tasks")
        };
        if let Some(b) = bot {
            if Self::normalize_dir_str(&b.workspace_root).is_empty()
                && (check_legacy(&b.orchestrator_workspace) || check_legacy(&b.tasks_workspace_root))
            {
                return true;
            }
            return false;
        }
        Self::normalize_dir_str(ws_root).is_empty()
            && (check_legacy(app_orch) || check_legacy(app_tasks))
    }

    /// 全局默认工作空间总目录（多机器人开启时返回纯净宿主默认总目录，避免被主机器人覆盖值污染）。
    pub fn default_workspace_root(&self) -> String {
        if self.bots.is_empty() {
            let direct = Self::normalize_dir_str(&self.workspace_root);
            if !direct.is_empty() {
                return direct;
            }
            if let Some(inferred) = Self::infer_workspace_root_from_paths(
                &self.orchestrator_workspace,
                &self.tasks_workspace_root,
            ) {
                return inferred;
            }
        }
        Self::host_default_workspace_root()
    }

    /// 解析生效的工作空间总目录：BotProfile.workspace_root > Bot 旧路径反推 > AppSettings 默认值。
    pub fn effective_workspace_root(&self, bot: Option<&BotProfile>) -> String {
        if let Some(b) = bot {
            let direct = Self::normalize_dir_str(&b.workspace_root);
            if !direct.is_empty() {
                return direct;
            }
            if let Some(inferred) =
                Self::infer_workspace_root_from_paths(&b.orchestrator_workspace, &b.tasks_workspace_root)
            {
                return inferred;
            }
        }
        self.default_workspace_root()
    }

    /// 解析生效的总管会话专属目录（兼容显式历史覆盖；未覆盖时按便携仓派生 `conversations/orchestrator` 或 `conversations/<bot_id>`）。
    pub fn effective_orchestrator_workspace(&self, bot: Option<&BotProfile>) -> String {
        if let Some(b) = bot {
            let explicit = Self::normalize_dir_str(&b.orchestrator_workspace);
            if !explicit.is_empty() {
                return explicit;
            }
            if self.bots.is_empty() {
                let app_explicit = Self::normalize_dir_str(&self.orchestrator_workspace);
                if !app_explicit.is_empty() {
                    return app_explicit;
                }
            }
            let ws_root = self.effective_workspace_root(Some(b));
            if Self::uses_legacy_subpaths_for_root(
                &ws_root,
                Some(b),
                &self.orchestrator_workspace,
                &self.tasks_workspace_root,
            ) {
                return Self::join_subpath(&ws_root, "wecom-orchestrator-hub");
            }
            let vault = crate::vault::VaultPaths::from_root(&ws_root);
            let is_primary = self.is_primary_bot_id(&b.id);
            return vault
                .bot_conversation_dir(Some(&b.id), is_primary)
                .to_string_lossy()
                .to_string();
        }
        let app_explicit = Self::normalize_dir_str(&self.orchestrator_workspace);
        if !app_explicit.is_empty() {
            return app_explicit;
        }
        let ws_root = self.default_workspace_root();
        if Self::uses_legacy_subpaths_for_root(
            &ws_root,
            None,
            &self.orchestrator_workspace,
            &self.tasks_workspace_root,
        ) {
            return Self::join_subpath(&ws_root, "wecom-orchestrator-hub");
        }
        crate::vault::VaultPaths::from_root(&ws_root)
            .orchestrator_dir()
            .to_string_lossy()
            .to_string()
    }

    /// 解析生效的后台任务独立目录根路径（兼容显式历史覆盖；未覆盖时按便携仓派生 `<workspace_root>/tasks`）。
    pub fn effective_tasks_workspace_root(&self, bot: Option<&BotProfile>) -> String {
        if let Some(b) = bot {
            let explicit = Self::normalize_dir_str(&b.tasks_workspace_root);
            if !explicit.is_empty() {
                return explicit;
            }
            if self.bots.is_empty() {
                let app_explicit = Self::normalize_dir_str(&self.tasks_workspace_root);
                if !app_explicit.is_empty() {
                    return app_explicit;
                }
            }
            let ws_root = self.effective_workspace_root(Some(b));
            if Self::uses_legacy_subpaths_for_root(
                &ws_root,
                Some(b),
                &self.orchestrator_workspace,
                &self.tasks_workspace_root,
            ) {
                return Self::join_subpath(&ws_root, "wecom-tasks");
            }
            return crate::vault::VaultPaths::from_root(&ws_root)
                .tasks_dir()
                .to_string_lossy()
                .to_string();
        }
        let app_explicit = Self::normalize_dir_str(&self.tasks_workspace_root);
        if !app_explicit.is_empty() {
            return app_explicit;
        }
        let ws_root = self.default_workspace_root();
        if Self::uses_legacy_subpaths_for_root(
            &ws_root,
            None,
            &self.orchestrator_workspace,
            &self.tasks_workspace_root,
        ) {
            return Self::join_subpath(&ws_root, "wecom-tasks");
        }
        crate::vault::VaultPaths::from_root(&ws_root)
            .tasks_dir()
            .to_string_lossy()
            .to_string()
    }

    /// 解析生效的分身人设与参考资料目录（`<workspace_root>/conversations/personas`）。
    pub fn effective_personas_dir(&self, bot: Option<&BotProfile>) -> String {
        let ws_root = self.effective_workspace_root(bot);
        crate::vault::VaultPaths::from_root(&ws_root)
            .personas_dir()
            .to_string_lossy()
            .to_string()
    }

    /// 解析生效的技能安装主仓目录（便携仓激活时优先使用 `<vault>/skills`，兼容自定义显式路径与旧 `~/.agents/skills`）。
    pub fn effective_skills_install_root(&self) -> String {
        let runtime = crate::vault::resolve_runtime_paths();
        self.effective_skills_install_root_with_vault(runtime.vault())
    }

    /// 显式传入便携仓时的技能安装目录解析（供 `AppState::bootstrap` 与单元测试隔离宿主机指针）。
    pub fn effective_skills_install_root_with_vault(
        &self,
        active_vault: Option<&crate::vault::VaultPaths>,
    ) -> String {
        let explicit = Self::normalize_dir_str(&self.skills_install_root);
        let home = crate::vault::host_home_dir_string();
        let default_legacy = Self::join_subpath(&home, ".agents/skills");
        if let Some(vault) = active_vault {
            if explicit.is_empty() || explicit == default_legacy {
                return vault.skills_dir().to_string_lossy().to_string();
            }
            return explicit;
        }
        if !explicit.is_empty() {
            return explicit;
        }
        let ws_root = self.default_workspace_root();
        crate::vault::VaultPaths::from_root(&ws_root)
            .skills_dir()
            .to_string_lossy()
            .to_string()
    }

    /// 从 `~/.development-skills/config.json` 读取 `repositoriesRoot`（兼容 `repositories_root`）。
    pub fn read_dev_skills_repositories_root(path: &Path) -> Option<String> {
        let raw = std::fs::read_to_string(path).ok()?;
        let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
        let repo_root = val
            .get("repositoriesRoot")
            .or_else(|| val.get("repositories_root"))
            .and_then(|v| v.as_str())
            .map(Self::expand_tilde_path)
            .filter(|s| !s.is_empty())?;
        Some(repo_root)
    }

    /// 解析生效的公司仓库根目录：BotProfile > AppSettings > `~/.development-skills/config.json` > `<workspace_root>/code-repos`。
    pub fn effective_repositories_root(&self, bot: Option<&BotProfile>) -> Option<String> {
        self.effective_repositories_root_with_dev_config(
            bot,
            Self::default_dev_skills_config_path().as_deref(),
        )
    }

    pub fn default_repositories_root(&self) -> Option<String> {
        self.default_repositories_root_with_dev_config(
            Self::default_dev_skills_config_path().as_deref(),
        )
    }

    /// 全局默认仓库根目录：仅在无多机器人列表时才回退 legacy `self.repositories_root`，避免被主机器人自定义值污染。
    pub fn default_repositories_root_with_dev_config(
        &self,
        dev_config_path: Option<&Path>,
    ) -> Option<String> {
        if self.bots.is_empty() {
            let app_candidate = Self::expand_tilde_path(&self.repositories_root);
            if !app_candidate.is_empty() {
                return Some(app_candidate);
            }
        }
        if let Some(dev_root) = dev_config_path.and_then(Self::read_dev_skills_repositories_root) {
            return Some(dev_root);
        }
        let ws_root = self.default_workspace_root();
        if !ws_root.is_empty() {
            return Some(
                crate::vault::VaultPaths::from_root(&ws_root)
                    .code_repos_dir()
                    .to_string_lossy()
                    .to_string(),
            );
        }
        None
    }

    fn bot_workspace_root_for_repo_derivation(&self, b: &BotProfile) -> Option<String> {
        let direct = Self::normalize_dir_str(&b.workspace_root);
        if !direct.is_empty() {
            return Some(direct);
        }
        if let Some(inferred) =
            Self::infer_workspace_root_from_paths(&b.orchestrator_workspace, &b.tasks_workspace_root)
        {
            return Some(inferred);
        }
        // 当总目录留空且子目录也均未单独定制时，才安全跟随宿主默认总目录；若已使用独立定制子目录则不强行派生。
        if Self::normalize_dir_str(&b.orchestrator_workspace).is_empty()
            && Self::normalize_dir_str(&b.tasks_workspace_root).is_empty()
        {
            return Some(self.default_workspace_root());
        }
        None
    }

    pub fn effective_repositories_root_with_dev_config(
        &self,
        bot: Option<&BotProfile>,
        dev_config_path: Option<&Path>,
    ) -> Option<String> {
        if let Some(b) = bot {
            let candidate = Self::expand_tilde_path(&b.repositories_root);
            if !candidate.is_empty() {
                return Some(candidate);
            }
            if self.bots.is_empty() {
                let app_candidate = Self::expand_tilde_path(&self.repositories_root);
                if !app_candidate.is_empty() {
                    return Some(app_candidate);
                }
            }
            let explicit_ws = Self::normalize_dir_str(&b.workspace_root);
            if let Some(ws) = self.bot_workspace_root_for_repo_derivation(b) {
                let ws_path = Path::new(&ws);
                let is_portable_vault = crate::vault::VaultPaths::is_vault_root(ws_path)
                    || (!explicit_ws.is_empty()
                        && !crate::vault::VaultPaths::is_legacy_workspace_root(ws_path));
                if is_portable_vault {
                    return Some(
                        crate::vault::VaultPaths::from_root(ws_path)
                            .code_repos_dir()
                            .to_string_lossy()
                            .to_string(),
                    );
                }
                if let Some(dev_root) =
                    dev_config_path.and_then(Self::read_dev_skills_repositories_root)
                {
                    return Some(dev_root);
                }
                return Some(
                    crate::vault::VaultPaths::from_root(ws_path)
                        .code_repos_dir()
                        .to_string_lossy()
                        .to_string(),
                );
            }
            if let Some(dev_root) =
                dev_config_path.and_then(Self::read_dev_skills_repositories_root)
            {
                return Some(dev_root);
            }
            return None;
        }
        self.default_repositories_root_with_dev_config(dev_config_path)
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
            if bot.channel == ChannelKind::Slack { bot.app_id.clear(); }
            for ch in &mut bot.channels {
                ch.secret.clear();
                if ch.channel == ChannelKind::Slack { ch.app_id.clear(); }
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
mod tests {
    use super::*;

    #[test]
    fn deserializes_legacy_app_settings_with_relay_defaults() {
        let mut base = AppSettings {
            bot_name: "哈罗".into(),
            ..AppSettings::default()
        };
        base.channels.wecom.bot_id = "bot_legacy_123".into();
        let mut raw_val = serde_json::to_value(&base).unwrap();
        let obj = raw_val.as_object_mut().unwrap();
        obj.remove("relay_task_result_via_orchestrator");
        obj.remove("orchestrator_relay_timeout_sec");
        obj.remove("auto_reflect_tasks");
        obj.remove("tasks_project_id");
        obj.remove("maintenance");

        let restored: AppSettings = serde_json::from_value(raw_val).unwrap();
        assert_eq!(restored.bot_name, "哈罗");
        assert_eq!(restored.channels.wecom.bot_id, "bot_legacy_123");
        assert!(restored.auto_reflect_tasks);
        assert!(restored.relay_task_result_via_orchestrator);
        assert_eq!(restored.orchestrator_relay_timeout_sec, 40);
        assert_eq!(restored.max_concurrent_workers, 4);
        assert!(restored.tasks_project_id.is_empty());
        assert_eq!(restored.owner_display_name, "主人");
        assert!(restored.close_to_tray);
        assert_eq!(restored.ui_theme, "light");
        assert!(restored.channels.wecom.corp_id.is_empty());
        assert!(restored.channels.wecom.corp_secret.is_empty());
        assert_eq!(restored.maintenance, SpaceGovernanceSettings::default());
        assert!(restored.maintenance.auto_prune_enabled);
        assert_eq!(restored.maintenance.backup_keep_count, 2);
        assert!(!restored.maintenance.auto_archive_enabled);
        assert!(restored.repositories_root.is_empty());
    }

    #[test]
    fn derives_workspace_subdirs_while_preserving_legacy_and_overrides() {
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!(
            "haro-ws-root-{}-{uniq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let dev_cfg = tmp.join("dev-config.json");
        std::fs::write(&dev_cfg, r#"{"repositoriesRoot": "/Users/mafty/code-repos"}"#).unwrap();

        // 1. 兼容历史布局（无 workspace_root 字段，保留原有三个生效目录并推断 workspace_root）
        let legacy_json = serde_json::json!({
            "bot_name": "哈罗",
            "channels": AppSettings::default().channels,
            "owner_user_ids": ["mafty"],
            "default_unknown_dm_tier": "external",
            "orchestrator_harness": "antigravity",
            "default_worker_harness": "antigravity",
            "routing_rules": [],
            "orchestrator_workspace": "/Users/mafty/workspace/wecom-orchestrator-hub",
            "tasks_workspace_root": "/Users/mafty/workspace/wecom-tasks",
            "repositories_root": "",
            "skills_install_root": "/Users/mafty/.agents/skills",
            "antigravity_project_id": "",
            "antigravity_orchestrator_model": "flash",
            "antigravity_worker_model": "pro",
            "debounce_window_ms": 1500,
            "orchestrator_timeout_sec": 90,
            "worker_idle_timeout_sec": 1800,
            "port": 8787,
            "bots": [{
                "id": "bot-wecom-main",
                "name": "哈罗",
                "channel": "wecom",
                "enabled": true,
                "app_id": "a1",
                "secret": "s1",
                "owner_user_ids": ["mafty"],
                "orchestrator_harness": "antigravity",
                "orchestrator_workspace": "/Users/mafty/workspace/wecom-orchestrator-hub",
                "default_worker_harness": "antigravity",
                "tasks_workspace_root": "/Users/mafty/workspace/wecom-tasks",
                "repositories_root": "",
                "routing_rules": []
            }]
        });
        let legacy: AppSettings = serde_json::from_value(legacy_json).unwrap();
        let legacy_bot = legacy.primary_bot_profile();
        assert!(legacy_bot.workspace_root.is_empty());
        assert_eq!(
            legacy.effective_workspace_root(Some(&legacy_bot)),
            "/Users/mafty/workspace"
        );
        assert_eq!(
            legacy.effective_orchestrator_workspace(Some(&legacy_bot)),
            "/Users/mafty/workspace/wecom-orchestrator-hub"
        );
        assert_eq!(
            legacy.effective_tasks_workspace_root(Some(&legacy_bot)),
            "/Users/mafty/workspace/wecom-tasks"
        );
        assert_eq!(
            legacy
                .effective_repositories_root_with_dev_config(Some(&legacy_bot), Some(&dev_cfg))
                .as_deref(),
            Some("/Users/mafty/code-repos")
        );

        // 2. 统一便携目录配置：只填 workspace_root，自动派生 8 项布局（主机器人 conversations/orchestrator，其余 bots/<id>，tasks，code-repos）
        let mut simple = AppSettings {
            workspace_root: "/tmp/haro-alice/".into(),
            orchestrator_workspace: String::new(),
            tasks_workspace_root: String::new(),
            repositories_root: String::new(),
            ..AppSettings::default()
        };
        simple.ensure_bots();
        let b1 = simple.primary_bot_profile();
        assert_eq!(simple.effective_workspace_root(Some(&b1)), "/tmp/haro-alice");
        assert_eq!(
            simple.effective_orchestrator_workspace(Some(&b1)).replace('\\', "/"),
            "/tmp/haro-alice/conversations/orchestrator"
        );
        assert_eq!(
            simple.effective_tasks_workspace_root(Some(&b1)).replace('\\', "/"),
            "/tmp/haro-alice/tasks"
        );
        assert_eq!(
            simple.effective_personas_dir(Some(&b1)).replace('\\', "/"),
            "/tmp/haro-alice/conversations/personas"
        );
        assert_eq!(
            simple
                .effective_repositories_root_with_dev_config(Some(&b1), None)
                .map(|p| p.replace('\\', "/")).as_deref(),
            Some("/tmp/haro-alice/code-repos")
        );
        // 统一便携工作空间总目录优先级高于旧 dev_config，防止跨仓/跨环境迁移串库
        assert_eq!(
            simple
                .effective_repositories_root_with_dev_config(Some(&b1), Some(&dev_cfg))
                .map(|p| p.replace('\\', "/")).as_deref(),
            Some("/tmp/haro-alice/code-repos")
        );

        // 2b. 多机器人共享便携仓时，额外机器人自动隔离到 conversations/<bot_id>/
        let mut multi = simple.clone();
        let mut second_bot = b1.clone();
        second_bot.id = "bot-ops-helper".into();
        second_bot.name = "运维分身".into();
        multi.bots.push(second_bot.clone());
        assert_eq!(
            multi.effective_orchestrator_workspace(Some(&b1)).replace('\\', "/"),
            "/tmp/haro-alice/conversations/orchestrator"
        );
        assert_eq!(
            multi.effective_orchestrator_workspace(Some(&second_bot)).replace('\\', "/"),
            "/tmp/haro-alice/conversations/bot-ops-helper"
        );

        // 3. 历史自定义覆盖兼容性：仅覆盖 tasks_workspace_root 与 repositories_root，总管目录仍随 workspace_root
        let mut custom = simple.clone();
        custom.bots[0].tasks_workspace_root = "/Volumes/FastSSD/haro-tasks".into();
        custom.bots[0].repositories_root = "/Volumes/FastSSD/repos".into();
        custom.sync_runtime_from_primary_bot();
        let b2 = custom.primary_bot_profile();
        assert_eq!(
            custom.effective_orchestrator_workspace(Some(&b2)).replace('\\', "/"),
            "/tmp/haro-alice/conversations/orchestrator"
        );
        assert_eq!(
            custom.effective_tasks_workspace_root(Some(&b2)),
            "/Volumes/FastSSD/haro-tasks"
        );
        assert_eq!(
            custom
                .effective_repositories_root_for_workspace(
                    "/Volumes/FastSSD/haro-tasks/T-1",
                    Some(&dev_cfg)
                )
                .as_deref(),
            Some("/Volumes/FastSSD/repos")
        );

        // 4. 校验 vault 脱敏快照（data/config.json）不包含任何 Secret
        let vault_tmp = tmp.join("vault-snap");
        let vault = crate::vault::VaultPaths::from_root(&vault_tmp);
        vault.ensure_layout().unwrap();
        let mut secret_cfg = simple.clone();
        secret_cfg.ensure_bots();
        secret_cfg.channels.wecom.secret = "super-secret-wecom".into();
        secret_cfg.bots[0].secret = "super-secret-bot".into();
        secret_cfg.workspace_root = vault_tmp.to_string_lossy().to_string();
        secret_cfg.bots[0].workspace_root = vault_tmp.to_string_lossy().to_string();
        secret_cfg.sync_vault_config_snapshot(&vault.data_dir()).unwrap();
        let snap_raw = std::fs::read_to_string(vault.config_json_path()).unwrap();
        assert!(!snap_raw.contains("super-secret"));
        let snap_json: serde_json::Value = serde_json::from_str(&snap_raw).unwrap();
        assert_eq!(
            snap_json["effective_paths"]["tasks"],
            vault.tasks_dir().to_string_lossy().as_ref()
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn resolves_repositories_root_with_dev_config_fallback_and_overrides() {
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!(
            "haro-cfg-root-{}-{uniq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let dev_cfg = tmp.join("config.json");
        std::fs::write(&dev_cfg, r#"{"repositoriesRoot": "/tmp/company-repos"}"#).unwrap();

        let mut settings = AppSettings {
            workspace_root: String::new(),
            orchestrator_workspace: String::new(),
            tasks_workspace_root: String::new(),
            repositories_root: String::new(),
            ..AppSettings::default()
        };
        assert_eq!(
            settings
                .effective_repositories_root_with_dev_config(None, Some(&dev_cfg))
                .as_deref(),
            Some("/tmp/company-repos")
        );

        settings.repositories_root = "/tmp/app-repos".into();
        assert_eq!(
            settings
                .effective_repositories_root_with_dev_config(None, Some(&dev_cfg))
                .as_deref(),
            Some("/tmp/app-repos")
        );

        let mut bot = settings.primary_bot_profile();
        bot.workspace_root.clear();
        bot.repositories_root = "/tmp/bot-repos".into();
        assert_eq!(
            settings
                .effective_repositories_root_with_dev_config(Some(&bot), Some(&dev_cfg))
                .as_deref(),
            Some("/tmp/bot-repos")
        );

        // 多机器人下，主机器人设自定义路径并同步到 settings.repositories_root 时，
        // 留空 repositories_root 的第二个机器人仍必须回退到 dev_config，不被主机器人污染。
        let mut bot2 = settings.primary_bot_profile();
        bot2.id = "bot-ops".into();
        bot2.workspace_root.clear();
        bot2.tasks_workspace_root = "/tmp/bot2-ws".into();
        bot2.repositories_root.clear();
        settings.bots = vec![bot.clone(), bot2];
        settings.sync_runtime_from_primary_bot();
        assert_eq!(settings.repositories_root, "/tmp/bot-repos");
        assert_eq!(
            settings
                .effective_repositories_root_for_workspace("/tmp/bot2-ws/T-1", Some(&dev_cfg))
                .as_deref(),
            Some("/tmp/company-repos")
        );
        assert_eq!(
            settings
                .default_repositories_root_with_dev_config(Some(&dev_cfg))
                .as_deref(),
            Some("/tmp/company-repos")
        );

        // 无 dev_config 时：
        // a) 历史标准布局（未填 workspace_root，但有标准子目录）仍能反推出共享总目录下的 code-repos；
        // b) 显式留空 workspace_root 且仅填自定义子目录（bot2）时返回 None；
        // c) 留空所有路径的新机器人（bot3）与 default_repositories_root 不被主机器人 workspace_root 污染。
        settings.bots[0].workspace_root = "/tmp/bot1-custom-ws".into();
        settings.bots[1].workspace_root.clear();
        settings.bots[1].orchestrator_workspace = "/tmp/bot2-orch".into();
        let mut bot3 = settings.bots[1].clone();
        bot3.id = "bot-fresh".into();
        bot3.workspace_root.clear();
        bot3.orchestrator_workspace.clear();
        bot3.tasks_workspace_root.clear();
        bot3.repositories_root.clear();
        settings.bots.push(bot3.clone());
        settings.sync_runtime_from_primary_bot();

        let expected_host_repo = std::path::Path::new(&settings.default_workspace_root()).join("code-repos").to_string_lossy().to_string();
        assert_ne!(settings.default_workspace_root(), "/tmp/bot1-custom-ws");
        assert_eq!(
            settings.effective_repositories_root_with_dev_config(Some(&bot3), None),
            Some(expected_host_repo.clone())
        );
        assert_eq!(
            settings.default_repositories_root_with_dev_config(None),
            Some(expected_host_repo)
        );
        assert_eq!(
            settings.effective_repositories_root_for_workspace("/tmp/bot2-ws/T-1", None),
            None
        );

        let mut legacy_no_dev = AppSettings::default();
        legacy_no_dev.bots.push(BotProfile {
            id: "legacy-bot".into(),
            name: "Legacy".into(),
            channel: ChannelKind::WeCom,
            enabled: true,
            app_id: "b1".into(),
            secret: "s1".into(),
            owner_user_ids: vec![],
            orchestrator_harness: HarnessKind::Antigravity,
            orchestrator_model: None,
            orchestrator_reasoning_effort: None,
            workspace_root: String::new(),
            orchestrator_workspace: "/Users/alice/ws/wecom-orchestrator-hub".into(),
            default_worker_harness: HarnessKind::Codex,
            default_worker_model: None,
            default_worker_reasoning_effort: None,
            tasks_workspace_root: "/Users/alice/ws/wecom-tasks".into(),
            repositories_root: String::new(),
            routing_rules: vec![],
            channels: vec![],
            channels_initialized: false,
            permission_groups: vec![],
        });
        assert_eq!(
            legacy_no_dev.effective_repositories_root_with_dev_config(
                Some(&legacy_no_dev.bots[0]),
                None
            ).map(|p|p.replace('\\',"/")),
            Some("/Users/alice/ws/code-repos".to_string())
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn resolve_worker_route_enforces_priority_and_isolates_harnesses() {
        let settings = AppSettings::default();
        let bot = BotProfile {
            id: "bot-main".into(),
            name: "哈罗".into(),
            channel: ChannelKind::WeCom,
            enabled: true,
            app_id: "b1".into(),
            secret: String::new(),
            owner_user_ids: vec!["mafty".into()],
            orchestrator_harness: HarnessKind::Codex,
            orchestrator_model: None,
            orchestrator_reasoning_effort: Some("medium".into()),
            workspace_root: String::new(),
            orchestrator_workspace: String::new(),
            default_worker_harness: HarnessKind::Codex,
            default_worker_model: Some("gpt-6.3-astra".into()),
            default_worker_reasoning_effort: Some("high".into()),
            tasks_workspace_root: String::new(),
            repositories_root: String::new(),
            routing_rules: vec![
                RoutingRule {
                    id: "r-codex-fast".into(),
                    name: "快速脚本".into(),
                    keywords: vec!["脚本".into()],
                    target_harness: HarnessKind::Codex,
                    target_model: Some("gpt-6.2-sol".into()),
                    target_reasoning_effort: Some("low".into()),
                    enabled: true,
                },
                RoutingRule {
                    id: "r-claude".into(),
                    name: "评审".into(),
                    keywords: vec!["评审".into()],
                    target_harness: HarnessKind::ClaudeCode,
                    target_model: Some("claude-opus-5-5".into()),
                    target_reasoning_effort: Some("max".into()),
                    enabled: true,
                },
                RoutingRule {
                    id: "r-agy-disabled".into(),
                    name: "停用规则".into(),
                    keywords: vec!["网页".into()],
                    target_harness: HarnessKind::Antigravity,
                    target_model: Some("gemini-4-neon".into()),
                    target_reasoning_effort: Some("xhigh".into()),
                    enabled: false,
                },
            ],
            channels: vec![],
            channels_initialized: false,
            permission_groups: vec![],
        };

        // 0. Codex 总管留空模型时绝不串用 Antigravity 的 "flash"
        assert_eq!(
            bot.effective_orchestrator_model_and_effort(&settings),
            (None, Some("medium".into()))
        );

        // 1. 未命中规则 -> 走同底座默认（Codex）
        let r_def = bot.resolve_worker_route(&settings, None, None, None, "查一个数据库字段");
        assert_eq!(r_def.harness, HarnessKind::Codex);
        assert_eq!(r_def.model.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(r_def.reasoning_effort.as_deref(), Some("high"));

        // 2. 命中启用规则，未指定引擎 -> 继承规则引擎、模型与思考强度
        let r_rule = bot.resolve_worker_route(&settings, None, None, None, "帮我写个脚本");
        assert_eq!(r_rule.harness, HarnessKind::Codex);
        assert_eq!(r_rule.model.as_deref(), Some("gpt-6.2-sol"));
        assert_eq!(r_rule.reasoning_effort.as_deref(), Some("low"));

        // 3. 手动指定同引擎但未传 model/effort -> 同样继承命中的同引擎规则模型与思考强度
        let r_same_eng = bot.resolve_worker_route(
            &settings,
            Some(HarnessKind::ClaudeCode),
            None,
            None,
            "做一次代码评审",
        );
        assert_eq!(r_same_eng.harness, HarnessKind::ClaudeCode);
        assert_eq!(r_same_eng.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(r_same_eng.reasoning_effort.as_deref(), Some("max"));

        // 4. 手动指定其他引擎（Antigravity），未命中启用规则 -> 不串用 Codex 默认模型，按 Antigravity 默认 "pro"
        let r_cross = bot.resolve_worker_route(
            &settings,
            Some(HarnessKind::Antigravity),
            None,
            None,
            "打开网页看看",
        );
        assert_eq!(r_cross.harness, HarnessKind::Antigravity);
        assert_eq!(r_cross.model.as_deref(), Some("pro"));
        assert_eq!(r_cross.reasoning_effort, None);

        // 5. 显式传入 model / reasoning_effort -> 覆盖一切规则
        let r_exp = bot.resolve_worker_route(
            &settings,
            Some(HarnessKind::ClaudeCode),
            Some("claude-sonnet-5-5"),
            Some("medium"),
            "做一次代码评审",
        );
        assert_eq!(r_exp.harness, HarnessKind::ClaudeCode);
        assert_eq!(r_exp.model.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(r_exp.reasoning_effort.as_deref(), Some("medium"));

        // 6. 显式更换不同模型但未传 effort -> 不把原规则的思考强度错配给新模型
        let r_exp_model_only = bot.resolve_worker_route(
            &settings,
            Some(HarnessKind::Codex),
            Some("gpt-6-luna"),
            None,
            "帮我写个脚本",
        );
        assert_eq!(r_exp_model_only.model.as_deref(), Some("gpt-6-luna"));
        assert_eq!(r_exp_model_only.reasoning_effort, None);

        // 7. 另一底座为默认且未配默认模型 -> Codex/Claude 返回 None，绝不返回 Antigravity "pro"
        let claude_bot = BotProfile {
            default_worker_harness: HarnessKind::ClaudeCode,
            default_worker_model: None,
            default_worker_reasoning_effort: None,
            routing_rules: vec![],
            ..bot.clone()
        };
        let r_claude_none =
            claude_bot.resolve_worker_route(&settings, None, None, None, "普通任务");
        assert_eq!(r_claude_none.harness, HarnessKind::ClaudeCode);
        assert_eq!(r_claude_none.model, None);
        assert_eq!(r_claude_none.reasoning_effort, None);
    }

    #[test]
    fn sanitize_models_rejects_unsafe_characters_and_normalizes_empty() {
        let mut bot = AppSettings::default().primary_bot_profile();
        bot.orchestrator_model = Some("  ".into());
        bot.default_worker_model = Some("gpt-6.3-astra".into());
        bot.default_worker_reasoning_effort = Some("xhigh".into());
        bot.sanitize_models_and_efforts().unwrap();
        assert_eq!(bot.orchestrator_model, None);
        assert_eq!(bot.default_worker_model.as_deref(), Some("gpt-6.3-astra"));

        bot.orchestrator_model = Some("bad\"value\n".into());
        assert!(bot.sanitize_models_and_efforts().is_err());

        bot.orchestrator_model = Some("-bad-flag".into());
        assert!(bot.sanitize_models_and_efforts().is_err());
    }

    #[test]
    fn antigravity_primary_bot_reset_to_default_resets_legacy_fields_and_isolates_siblings() {
        let mut settings = AppSettings::default();
        let mut primary = settings.primary_bot_profile();
        primary.id = "bot-primary".into();
        primary.orchestrator_harness = HarnessKind::Antigravity;
        primary.orchestrator_model = Some("gemini-4-neon".into());
        primary.default_worker_harness = HarnessKind::Antigravity;
        primary.default_worker_model = Some("claude-opus-5-5".into());

        let mut secondary = primary.clone();
        secondary.id = "bot-secondary".into();
        secondary.orchestrator_model = None;
        secondary.default_worker_model = None;
        secondary.routing_rules = vec![RoutingRule {
            id: "r-agy-empty".into(),
            name: "Antigravity 默认".into(),
            keywords: vec!["画图".into()],
            target_harness: HarnessKind::Antigravity,
            target_model: None,
            target_reasoning_effort: None,
            enabled: true,
        }];

        settings.bots = vec![primary.clone(), secondary.clone()];
        settings.sync_runtime_from_primary_bot();
        assert_eq!(settings.antigravity_orchestrator_model, "gemini-4-neon");
        assert_eq!(settings.antigravity_worker_model, "claude-opus-5-5");

        // 同批另一个未设模型的 Antigravity 机器人与规则不得串用到主机器人的专用型号
        assert_eq!(
            secondary.effective_orchestrator_model_and_effort(&settings).0.as_deref(),
            Some("flash")
        );
        let r_sec = secondary.resolve_worker_route(&settings, None, None, None, "帮我画图");
        assert_eq!(r_sec.model.as_deref(), Some("pro"));

        // 主机器人将模型切回默认 (None) 后应复位历史兼容字段并返回 flash / pro
        settings.bots[0].orchestrator_model = None;
        settings.bots[0].default_worker_model = None;
        settings.sync_runtime_from_primary_bot();
        assert_eq!(settings.antigravity_orchestrator_model, "flash");
        assert_eq!(settings.antigravity_worker_model, "pro");

        // 显式指定模型时，若命中规则或机器人默认未绑定该同型号，不得错配旧 thinking effort
        let rule_empty_model_with_effort = BotProfile {
            default_worker_harness: HarnessKind::ClaudeCode,
            default_worker_model: None,
            default_worker_reasoning_effort: Some("high".into()),
            routing_rules: vec![RoutingRule {
                id: "r-no-model".into(),
                name: "强推理规则".into(),
                keywords: vec!["架构".into()],
                target_harness: HarnessKind::ClaudeCode,
                target_model: None,
                target_reasoning_effort: Some("max".into()),
                enabled: true,
            }],
            ..primary
        };
        let r_explicit_haiku = rule_empty_model_with_effort.resolve_worker_route(
            &settings,
            Some(HarnessKind::ClaudeCode),
            Some("claude-haiku-4-5-20251001"),
            None,
            "看看架构文档",
        );
        assert_eq!(r_explicit_haiku.model.as_deref(), Some("claude-haiku-4-5-20251001"));
        assert_eq!(r_explicit_haiku.reasoning_effort, None);
    }

    #[test]
    fn default_settings_has_no_placeholder_owners_and_normalization_dedups() {
        let mut defaults = AppSettings::default();
        assert!(defaults.owner_user_ids.is_empty());
        defaults.ensure_bots();
        assert!(defaults.bots[0].owner_user_ids.is_empty());

        let normalized = normalize_owner_user_ids(&[
            "  wo7Vv_OWNER_1  ".into(),
            "".into(),
            "   ".into(),
            "wo7Vv_OWNER_1".into(),
            "wo7Vv_OWNER_2".into(),
        ]);
        assert_eq!(
            normalized,
            vec!["wo7Vv_OWNER_1".to_string(), "wo7Vv_OWNER_2".to_string()]
        );
    }

    #[test]
    fn bot_channels_and_permission_groups_migrate_validate_and_prevent_group_escalation() {
        let mut settings = AppSettings {
            bot_name: "办公助手".into(),
            owner_user_ids: vec!["wo_owner_1".into()],
            ..Default::default()
        };
        settings.channels.wecom.bot_id = "aib_test_1".into();
        settings.channels.wecom.secret = "sec_test_1".into();
        settings.ensure_bots();

        let bot = &settings.bots[0];
        assert_eq!(bot.permission_groups.len(), 3);
        assert!(bot.permission_groups[0].is_super_admin);
        assert_eq!(bot.channels.len(), 1);
        assert_eq!(bot.channels[0].id, PRIMARY_CHANNEL_ID);
        assert_eq!(bot.channels[0].app_id, "aib_test_1");
        assert_eq!(bot.channels[0].default_permission_group_id, GUEST_GROUP_ID);

        // 原主人私聊平滑映射为超级管理员
        let owner_perm = bot.resolve_effective_permission(
            Some(PRIMARY_CHANNEL_ID),
            "dm:wo_owner_1",
            ChatType::Dm,
            Some("wo_owner_1"),
            TrustTier::External,
        );
        assert!(owner_perm.is_super_admin);
        assert!(owner_perm.allow_spawn_task);
        assert!(!owner_perm.readonly_only);
        assert_eq!(owner_perm.trust_tier, TrustTier::Owner);

        // 未知新群默认落入默认访客（禁止派单）
        let guest_group = bot.resolve_effective_permission(
            Some(PRIMARY_CHANNEL_ID),
            "group:wr_new_1",
            ChatType::Group,
            Some("wo_owner_1"),
            TrustTier::External,
        );
        assert!(!guest_group.is_super_admin);
        assert!(!guest_group.allow_spawn_task);
        assert!(guest_group.readonly_only);
        assert_eq!(guest_group.trust_tier, TrustTier::External);

        // 校验层硬拦截群聊绑定超级管理员与渠道默认组设为超级管理员
        let mut bad_bot = bot.clone();
        bad_bot.channels[0].window_configs.push(ChannelWindowConfig {
            session_key: "group:wr_evil".into(),
            reply_mode: Some(ReplyMode::MentionOnly),
            permission_group_id: Some(SUPER_ADMIN_GROUP_ID.into()),
        });
        assert!(bad_bot.validate_and_normalize_channels_and_permissions().is_err());

        let mut bad_default = bot.clone();
        bad_default.channels[0].default_permission_group_id = SUPER_ADMIN_GROUP_ID.into();
        assert!(bad_default.validate_and_normalize_channels_and_permissions().is_err());

        // 即使强行写入脏配置，运行时防提权硬校验也绝不放行群聊拿超管权限
        let runtime_guard = bad_bot.resolve_effective_permission(
            Some(PRIMARY_CHANNEL_ID),
            "group:wr_evil",
            ChatType::Group,
            Some("wo_owner_1"),
            TrustTier::Owner,
        );
        assert!(!runtime_guard.is_super_admin);
        assert!(!runtime_guard.allow_spawn_task);

        // 删除被窗口引用的自定义组后自动安全回退默认组
        let mut editable = bot.clone();
        editable.channels[0].window_configs.push(ChannelWindowConfig {
            session_key: "dm:wo_colleague".into(),
            reply_mode: Some(ReplyMode::Auto),
            permission_group_id: Some(READONLY_GROUP_ID.into()),
        });
        editable.validate_and_normalize_channels_and_permissions().unwrap();
        let ro_perm = editable.resolve_effective_permission(
            Some(PRIMARY_CHANNEL_ID),
            "dm:wo_colleague",
            ChatType::Dm,
            Some("wo_colleague"),
            TrustTier::External,
        );
        assert!(!ro_perm.is_super_admin);
        assert!(ro_perm.allow_spawn_task);
        assert!(ro_perm.readonly_only);
        assert!(!ro_perm.custom_rules.is_empty());

        editable.permission_groups.retain(|g| g.id != READONLY_GROUP_ID);
        editable.validate_and_normalize_channels_and_permissions().unwrap();
        let after_del = editable.resolve_effective_permission(
            Some(PRIMARY_CHANNEL_ID),
            "dm:wo_colleague",
            ChatType::Dm,
            Some("wo_colleague"),
            TrustTier::Internal,
        );
        assert_eq!(after_del.group_id, GUEST_GROUP_ID);
        assert!(!after_del.allow_spawn_task);
        assert!(after_del.readonly_only);
        assert_eq!(after_del.trust_tier, TrustTier::External);

        // 即使 DB 曾落库 Owner，取消超级管理员并移出主人列表后也必须立即回落为默认访客
        editable.owner_user_ids.clear();
        editable.channels[0].window_configs.clear();
        let after_revoke_owner = editable.resolve_effective_permission(
            Some(PRIMARY_CHANNEL_ID),
            "dm:wo_owner_1",
            ChatType::Dm,
            Some("wo_owner_1"),
            TrustTier::Owner,
        );
        assert!(!after_revoke_owner.is_super_admin);
        assert!(!after_revoke_owner.allow_spawn_task);
        assert_eq!(after_revoke_owner.group_id, GUEST_GROUP_ID);
        assert_eq!(after_revoke_owner.trust_tier, TrustTier::External);
    }

    #[test]
    fn telegram_channel_validation_masking_anti_escalation_and_default_isolation() {
        // 1. Token 掩码绝不暴露完整明文
        let raw_tok = "7123456789:AAHSecretTokenXYZ_9876";
        let masked = mask_secret_token(raw_tok);
        assert!(!masked.contains("AAHSecretTokenXYZ"));
        assert!(masked.starts_with("712345"));
        assert!(masked.ends_with("9876"));

        // 2. 代理地址校验：空值允许、http/https/socks5/socks5h 允许、非法协议或含空格拒绝
        assert_eq!(validate_proxy_url_format("  ").unwrap(), "");
        assert_eq!(
            validate_proxy_url_format("socks5://127.0.0.1:1080").unwrap(),
            "socks5://127.0.0.1:1080"
        );
        assert_eq!(
            validate_proxy_url_format("http://127.0.0.1:7890").unwrap(),
            "http://127.0.0.1:7890"
        );
        assert!(validate_proxy_url_format("ftp://127.0.0.1:21").is_err());
        assert!(validate_proxy_url_format("http://127.0.0.1:7890 bad").is_err());
        assert!(validate_proxy_url_format("http://127.0.0.1:abc").is_err());
        assert!(validate_proxy_url_format("http://127.0.0.1:99999").is_err());
        assert_eq!(
            validate_proxy_url_format("SOCKS5://alice:pass@127.0.0.1:1080").unwrap(),
            "socks5://alice:pass@127.0.0.1:1080"
        );
        assert_eq!(
            redact_proxy_credentials("HTTP://alice:secret@127.0.0.1:7890"),
            "HTTP://***@127.0.0.1:7890"
        );

        // 3. Telegram 渠道配置：数字预配置 ID 自动补 tg_ 前缀、群聊严禁选超管、私聊可选超管
        let mut settings = AppSettings::default();
        settings.ensure_bots();
        let mut bot = settings.bots[0].clone();
        bot.channels[0].default_permission_group_id = READONLY_GROUP_ID.into();
        bot.channels.push(BotChannelConfig {
            id: "ch_tg_1".into(),
            name: "Telegram · 随身助手".into(),
            channel: ChannelKind::Telegram,
            enabled: true,
            app_id: String::new(),
            secret: raw_tok.into(),
            proxy_url: "socks5://127.0.0.1:1080".into(),
            bot_username: "@my_haro_bot".into(),
            default_permission_group_id: GUEST_GROUP_ID.into(),
            window_configs: vec![ChannelWindowConfig {
                session_key: "dm:987654321".into(),
                reply_mode: Some(ReplyMode::Auto),
                permission_group_id: Some(SUPER_ADMIN_GROUP_ID.into()),
            }],
        });
        bot.validate_and_normalize_channels_and_permissions().unwrap();
        let tg_ch = bot.channels.iter().find(|c| c.id == "ch_tg_1").unwrap();
        assert_eq!(tg_ch.bot_username, "my_haro_bot");
        assert_eq!(tg_ch.window_configs[0].session_key, "dm:tg_987654321");
        assert!(bot.is_owner("tg_987654321"));

        // 设为超管的 Telegram 私聊享有完整超管权限
        let owner_perm = bot.resolve_effective_permission(
            None,
            "dm:tg_987654321",
            ChatType::Dm,
            Some("tg_987654321"),
            TrustTier::External,
        );
        assert!(owner_perm.is_super_admin);
        assert_eq!(owner_perm.trust_tier, TrustTier::Owner);

        // 未显式配置的 Telegram 新窗口（即使未传 channel_id）也必须落入 Telegram 渠道默认组（guest），绝不误落入企微默认组（readonly）
        let new_tg_perm = bot.resolve_effective_permission(
            None,
            "dm:tg_555666",
            ChatType::Dm,
            Some("tg_555666"),
            TrustTier::External,
        );
        assert_eq!(new_tg_perm.group_id, GUEST_GROUP_ID);
        assert!(!new_tg_perm.allow_spawn_task);

        // Telegram 群聊绑定超级管理员必须被硬拒绝
        let mut bad_group = bot.clone();
        bad_group.channels[1].window_configs.push(ChannelWindowConfig {
            session_key: "group:-1001234567890".into(),
            reply_mode: Some(ReplyMode::MentionOnly),
            permission_group_id: Some(SUPER_ADMIN_GROUP_ID.into()),
        });
        assert!(bad_group.validate_and_normalize_channels_and_permissions().is_err());
    }

    #[test]
    fn zero_channel_local_bot_and_desktop_dm_permission_isolation() {
        let mut settings = AppSettings::default();
        let mut local_bot = BotProfile {
            id: "bot-local-1".into(),
            name: "本地小助手".into(),
            channel: ChannelKind::WeCom,
            enabled: true,
            app_id: String::new(),
            secret: String::new(),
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
            channels: vec![],
            channels_initialized: true,
            permission_groups: vec![],
        };
        local_bot
            .validate_and_normalize_channels_and_permissions()
            .unwrap();
        assert!(local_bot.channels.is_empty());
        assert!(local_bot.channels_initialized);
        assert!(local_bot.enabled);
        assert!(!local_bot.has_external_channels());
        assert_eq!(local_bot.permission_groups.len(), 3);

        // 重载/二次 ensure 不得重新生成占位企微渠道
        local_bot.ensure_channels_and_permissions();
        assert!(local_bot.channels.is_empty());

        settings.bots = vec![local_bot.clone()];
        settings.sync_runtime_from_primary_bot();
        assert!(!settings.channels.wecom.enabled);
        assert!(settings.channels.wecom.bot_id.is_empty());

        // 零渠道机器人的桌面默认直聊会话为 desktop_dm:<bot_id>
        assert_eq!(
            local_bot.desktop_owner_session_key(&settings),
            "desktop_dm:bot-local-1"
        );
        assert!(local_bot.is_allowed_desktop_chat_session(&settings, "desktop_dm:bot-local-1"));
        // 严禁跨机器人、群聊、外聊或模拟窗口直聊
        assert!(!local_bot.is_allowed_desktop_chat_session(&settings, "desktop_dm:bot-other"));
        assert!(!local_bot.is_allowed_desktop_chat_session(&settings, "group:wr_team"));
        assert!(!local_bot.is_allowed_desktop_chat_session(&settings, "dm:wo_colleague"));
        assert!(!local_bot.is_allowed_desktop_chat_session(&settings, "dm:sim_owner"));

        // 本机器人 desktop_dm 固定享受超级管理员权限，跨机器人 desktop_dm 与群聊形态强制 fail-closed
        let own_perm = local_bot.resolve_effective_permission(
            None,
            "desktop_dm:bot-local-1",
            ChatType::Dm,
            Some("desktop_owner:bot-local-1"),
            TrustTier::External,
        );
        assert!(own_perm.is_super_admin);
        assert!(own_perm.allow_spawn_task);
        assert!(!own_perm.readonly_only);
        assert_eq!(own_perm.trust_tier, TrustTier::Owner);

        let other_perm = local_bot.resolve_effective_permission(
            None,
            "desktop_dm:bot-other",
            ChatType::Dm,
            Some("desktop_owner:bot-other"),
            TrustTier::Owner,
        );
        assert!(!other_perm.is_super_admin);
        assert!(!other_perm.allow_spawn_task);
        assert_eq!(other_perm.trust_tier, TrustTier::External);

        let fake_group_perm = local_bot.resolve_effective_permission(
            None,
            "desktop_dm:bot-local-1",
            ChatType::Group,
            None,
            TrustTier::Owner,
        );
        assert!(!fake_group_perm.is_super_admin);
        assert!(!fake_group_perm.allow_spawn_task);
    }

    #[test]
    fn normalize_bots_preserving_empty_keeps_fresh_install_zero_bots_and_migrates_legacy() {
        // 1. 全新空配置不伪造默认机器人，留给首次启动引导创建
        let mut fresh = AppSettings::default();
        assert!(!fresh.has_legacy_flat_bot_config());
        fresh.normalize_bots_preserving_empty();
        assert!(fresh.bots.is_empty());

        // 2. 旧版扁平企微配置仍自动迁移为 bot-wecom-main，确保老用户无损
        let mut legacy = AppSettings::default();
        legacy.channels.wecom.bot_id = "aib_legacy_01".into();
        legacy.channels.wecom.secret = "sec_legacy_01".into();
        legacy.channels.wecom.enabled = true;
        assert!(legacy.has_legacy_flat_bot_config());
        legacy.normalize_bots_preserving_empty();
        assert_eq!(legacy.bots.len(), 1);
        assert_eq!(legacy.bots[0].id, "bot-wecom-main");
        assert_eq!(legacy.bots[0].channels[0].app_id, "aib_legacy_01");
    }

    #[test]
    fn deleting_primary_wecom_channel_clears_legacy_fields_and_never_resurrects_on_reload() {
        let mut settings = AppSettings::default();
        settings.channels.wecom.enabled = true;
        settings.channels.wecom.bot_id = "aib_old_wecom".into();
        settings.channels.wecom.secret = "sec_old_wecom".into();
        settings.owner_user_ids = vec!["wo_old_owner".into()];
        settings.ensure_bots();
        assert_eq!(settings.bots[0].channels.len(), 1);
        assert_eq!(settings.bots[0].channels[0].id, PRIMARY_CHANNEL_ID);

        // 添加 KOOK 渠道，并配置 KOOK 主人
        settings.bots[0].channels.push(BotChannelConfig {
            id: "ch_kook_1".into(),
            name: "KOOK · 个人中枢".into(),
            channel: ChannelKind::Kook,
            enabled: true,
            app_id: String::new(),
            secret: "1/kook-token==".into(),
            proxy_url: String::new(),
            bot_username: "Haro#8888".into(),
            default_permission_group_id: GUEST_GROUP_ID.into(),
            window_configs: vec![ChannelWindowConfig {
                session_key: "dm:kook_3597329697".into(),
                reply_mode: Some(ReplyMode::Auto),
                permission_group_id: Some(SUPER_ADMIN_GROUP_ID.into()),
            }],
        });
        settings.bots[0]
            .validate_and_normalize_channels_and_permissions()
            .unwrap();
        settings.sync_runtime_from_primary_bot();

        // 场景一：删除原主企微渠道 ch_primary，仅保留 KOOK 渠道
        settings.bots[0]
            .channels
            .retain(|c| c.id != PRIMARY_CHANNEL_ID);
        settings.bots[0].channels_initialized = true;
        settings.bots[0]
            .validate_and_normalize_channels_and_permissions()
            .unwrap();
        settings.sync_runtime_from_primary_bot();

        // 模拟落盘后重新加载并归一化，企微渠道绝不复活
        let serialized = serde_json::to_string(&settings).unwrap();
        let mut reloaded: AppSettings = serde_json::from_str(&serialized).unwrap();
        reloaded.normalize_bots_preserving_empty();

        let bot = &reloaded.bots[0];
        assert!(bot.channels_initialized);
        assert_eq!(bot.channels.len(), 1);
        assert_eq!(bot.channels[0].id, "ch_kook_1");
        assert_eq!(bot.channels[0].channel, ChannelKind::Kook);
        assert_eq!(bot.channel, ChannelKind::Kook);
        assert!(bot.enabled);
        assert!(bot.app_id.is_empty());
        assert_eq!(bot.owner_user_ids, vec!["kook_3597329697".to_string()]);
        // 已删企微渠道的旧主人不能污染 KOOK 窗口配置
        assert!(
            !bot.channels[0]
                .window_configs
                .iter()
                .any(|w| w.session_key == "dm:wo_old_owner")
        );
        // 旧版顶层企微配置已彻底清空
        assert!(!reloaded.channels.wecom.enabled);
        assert!(reloaded.channels.wecom.bot_id.is_empty());
        assert!(reloaded.channels.wecom.secret.is_empty());
        assert!(reloaded.channels.kook.enabled);

        // 场景二：继续删除最后一个 KOOK 渠道，即使请求体残留脏顶层字段，保存校验后彻底清空且重载不得复活 ch_primary
        reloaded.bots[0].channels.clear();
        reloaded.bots[0].app_id = "stale_app_id".into();
        reloaded.bots[0].secret = "stale_secret".into();
        reloaded.bots[0].owner_user_ids = vec!["kook_3597329697".into()];
        reloaded.bots[0].channels_initialized = true;
        reloaded.bots[0]
            .validate_and_normalize_channels_and_permissions()
            .unwrap();
        reloaded.sync_runtime_from_primary_bot();

        let serialized_empty = serde_json::to_string(&reloaded).unwrap();
        let mut reloaded_empty: AppSettings = serde_json::from_str(&serialized_empty).unwrap();
        reloaded_empty.normalize_bots_preserving_empty();

        let empty_bot = &reloaded_empty.bots[0];
        assert!(empty_bot.channels_initialized);
        assert!(empty_bot.channels.is_empty());
        assert!(empty_bot.enabled);
        assert!(empty_bot.app_id.is_empty());
        assert!(empty_bot.secret.is_empty());
        assert!(empty_bot.owner_user_ids.is_empty());
        assert!(!reloaded_empty.channels.wecom.enabled);
        assert!(reloaded_empty.channels.wecom.bot_id.is_empty());
        assert!(!reloaded_empty.channels.kook.enabled);
        assert!(reloaded_empty.channels.kook.bot_token.is_empty());
    }

    #[test]
    fn disabled_wecom_with_enabled_kook_keeps_bot_enabled() {
        let mut bot = BotProfile {
            id: "bot-mixed".into(),
            name: "混排机器人".into(),
            channel: ChannelKind::WeCom,
            enabled: false,
            app_id: String::new(),
            secret: String::new(),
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
            channels: vec![
                BotChannelConfig {
                    id: PRIMARY_CHANNEL_ID.into(),
                    name: "企微".into(),
                    channel: ChannelKind::WeCom,
                    enabled: false,
                    app_id: "aib_disabled".into(),
                    secret: "sec_disabled".into(),
                    proxy_url: String::new(),
                    bot_username: String::new(),
                    default_permission_group_id: GUEST_GROUP_ID.into(),
                    window_configs: vec![],
                },
                BotChannelConfig {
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
                },
            ],
            channels_initialized: true,
            permission_groups: vec![],
        };
        bot.validate_and_normalize_channels_and_permissions().unwrap();
        assert!(bot.enabled);
        assert_eq!(bot.channel, ChannelKind::Kook);
    }
}
