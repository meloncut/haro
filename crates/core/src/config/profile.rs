//! Bot channel permissions, routing and model selection.
use super::*;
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

    pub(super) fn validate_and_normalize_channels_and_permissions_inner(&mut self) -> anyhow::Result<()> {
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
