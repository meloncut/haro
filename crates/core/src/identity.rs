use crate::config::AppSettings;
use crate::model::{ChatType, Contact, Session, TrustTier};
use std::collections::HashMap;

/// 判断字符串是否为不透明技术编号或历史拼凑的裸 ID（如 `wo7Vv_...`、`dm:...`、`群聊 wr...`）。
pub fn is_opaque_id(candidate: &str, raw_id: &str) -> bool {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.starts_with("dm:")
        || trimmed.starts_with("group:")
        || trimmed.starts_with("desktop_dm:")
        || trimmed.starts_with("desktop_owner")
        || trimmed.starts_with("agy:")
        || trimmed.starts_with("联系人(")
        || trimmed.starts_with("群(")
    {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix("群聊 ") {
        return is_raw_opaque_token(rest.trim(), raw_id);
    }
    is_raw_opaque_token(trimmed, raw_id)
}

fn is_raw_opaque_token(token: &str, raw_id: &str) -> bool {
    if token.is_empty() {
        return true;
    }
    if !token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return false;
    }
    if token.starts_with("sim_") || token.starts_with("tg_") || token.starts_with("kook_") {
        return true;
    }
    if (token.starts_with("wo")
        || token.starts_with("wm")
        || token.starts_with("wr")
        || token.starts_with("wb"))
        && token.len() >= 12
    {
        return true;
    }
    if (token.starts_with("T-") || token.starts_with("AP-") || token.starts_with("SK-"))
        && token.len() >= 10
        && token.bytes().any(|b| b.is_ascii_digit())
    {
        return true;
    }
    let hex_chars = token.bytes().filter(|b| b.is_ascii_hexdigit()).count();
    if hex_chars >= 16
        && token
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || b == b'-' || b == b'_')
    {
        return true;
    }
    if !raw_id.is_empty()
        && token == raw_id
        && token.len() >= 12
        && (token.contains('_') || token.bytes().any(|b| b.is_ascii_digit()))
    {
        return true;
    }
    let has_digit = token.bytes().any(|b| b.is_ascii_digit());
    let has_alpha = token.bytes().any(|b| b.is_ascii_alphabetic());
    token.len() > 16 && has_digit && has_alpha && !is_readable_multiword_code(token)
}

fn is_readable_multiword_code(token: &str) -> bool {
    let parts: Vec<&str> = token
        .split(['-', '_'])
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() < 2 {
        return false;
    }
    let alpha_words = parts
        .iter()
        .filter(|p| p.len() >= 3 && p.bytes().all(|b| b.is_ascii_alphabetic()))
        .count();
    alpha_words >= 2
}

/// 从不透明编号中截取末 4 位字母数字作为友好尾号（例如 `wo7Vv_...wqlnA` -> `qlnA`）。
pub fn tail_tag(id: &str) -> String {
    let stripped = id
        .trim()
        .strip_prefix("dm:")
        .or_else(|| id.trim().strip_prefix("group:"))
        .unwrap_or(id.trim());
    let alnum: Vec<char> = stripped
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if alnum.len() >= 4 {
        return alnum[alnum.len() - 4..].iter().collect();
    }
    let chars: Vec<char> = stripped.chars().collect();
    if chars.is_empty() {
        return "未知".into();
    }
    let start = chars.len().saturating_sub(4);
    chars[start..].iter().collect()
}

pub fn friendly_masked_user_label(user_id: &str) -> String {
    match user_id.trim() {
        "" | "unknown_user" => "未知联系人".into(),
        "owner_app" => "桌面控制台".into(),
        "simulator" => "本地联调".into(),
        "sim_owner" => "本地联调（主人）".into(),
        id if id.starts_with("sim_") => format!("模拟用户 · 尾号{}", tail_tag(id)),
        id if id.starts_with("tg_") => format!("Telegram 用户 · 尾号{}", tail_tag(id)),
        id if id.starts_with("kook_") => format!("KOOK 用户 · 尾号{}", tail_tag(id)),
        id => format!("私聊用户 · 尾号{}", tail_tag(id)),
    }
}

pub fn friendly_masked_group_label(chat_id: &str, trust_tier: TrustTier) -> String {
    let clean = chat_id.trim();
    if clean.starts_with("sim_") {
        return format!("模拟群聊 · 尾号{}", tail_tag(clean));
    }
    if clean.starts_with("tg_") {
        return format!("Telegram 群 · 尾号{}", tail_tag(clean));
    }
    if clean.starts_with("kook_") {
        return format!("KOOK 频道 · 尾号{}", tail_tag(clean));
    }
    if trust_tier == TrustTier::External {
        format!("外部群 · 尾号{}", tail_tag(clean))
    } else {
        format!("内部群 · 尾号{}", tail_tag(clean))
    }
}

pub fn normalized_owner_label(settings: &AppSettings) -> String {
    let trimmed = settings.owner_display_name.trim();
    if trimmed.is_empty() {
        "主人".into()
    } else {
        trimmed.to_string()
    }
}

/// 统一解析用户展示名（桌面手动备注 > 真实姓名/群名 > 主人配置称呼 > 友好尾号脱敏标签）。
pub fn resolve_user_display_name(
    user_id: &str,
    raw_name: Option<&str>,
    contact: Option<&Contact>,
    dm_session: Option<&Session>,
    settings: &AppSettings,
) -> String {
    let uid = user_id.trim();
    match uid {
        "digital_employee" => {
            let b = settings.bot_name.trim();
            return if b.is_empty() {
                "数字员工".into()
            } else {
                b.to_string()
            };
        }
        "owner_app" => return "桌面控制台".into(),
        "simulator" => return "本地联调".into(),
        id if id == "desktop_owner" || id.starts_with("desktop_owner:") => {
            if let Some(c) = contact
                && c.source == "manual"
                && !c.display_name.trim().is_empty()
            {
                return c.display_name.trim().to_string();
            }
            return normalized_owner_label(settings);
        }
        _ => {}
    }

    if let Some(c) = contact {
        if c.source == "manual" && !c.display_name.trim().is_empty() {
            return c.display_name.trim().to_string();
        }
        if !c.real_name.trim().is_empty() && !is_opaque_id(&c.real_name, uid) {
            return c.real_name.trim().to_string();
        }
        if !c.display_name.trim().is_empty() && !is_opaque_id(&c.display_name, uid) {
            return c.display_name.trim().to_string();
        }
    }

    if let Some(raw) = raw_name {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !is_opaque_id(trimmed, uid) {
            return trimmed.to_string();
        }
    }

    if settings.is_owner_any(uid) {
        return normalized_owner_label(settings);
    }

    if let Some(sess) = dm_session
        && sess.chat_type == ChatType::Dm
    {
        if sess.trust_tier == TrustTier::Owner {
            return normalized_owner_label(settings);
        }
        if !sess.display_name.trim().is_empty()
            && !is_opaque_id(&sess.display_name, &sess.chat_id)
        {
            return sess.display_name.trim().to_string();
        }
    }

    friendly_masked_user_label(uid)
}

/// 统一解析群聊/私聊会话展示名（桌面手动备注 > 真实群名/真名 > 主人称呼 > 会话现存非裸 ID 名称 > 友好尾号）。
pub fn resolve_session_display_name(
    session: &Session,
    contact: Option<&Contact>,
    settings: &AppSettings,
) -> String {
    if session.session_key == "owner_app" {
        return "桌面控制台".into();
    }

    if let Some(c) = contact {
        if c.source == "manual" && !c.display_name.trim().is_empty() {
            return c.display_name.trim().to_string();
        }
        if !c.real_name.trim().is_empty() && !is_opaque_id(&c.real_name, &session.chat_id) {
            return c.real_name.trim().to_string();
        }
        if !c.display_name.trim().is_empty() && !is_opaque_id(&c.display_name, &session.chat_id) {
            return c.display_name.trim().to_string();
        }
    }

    if session.chat_type == ChatType::Dm
        && (session.trust_tier == TrustTier::Owner
            || settings.is_owner_any(&session.chat_id)
            || crate::is_desktop_dm_session_key(&session.session_key))
    {
        return normalized_owner_label(settings);
    }

    let raw = session.display_name.trim();
    if !raw.is_empty() && !is_opaque_id(raw, &session.chat_id) {
        return raw.to_string();
    }

    match session.chat_type {
        ChatType::Dm => friendly_masked_user_label(&session.chat_id),
        ChatType::Group => friendly_masked_group_label(&session.chat_id, session.trust_tier),
    }
}

/// 根据 `session_key`（如 `dm:wo7Vv_...` / `group:wr...` / `owner_app`）解析展示名。
pub fn resolve_source_display_name(
    source_key: &str,
    sessions: &HashMap<String, Session>,
    contacts: &HashMap<String, Contact>,
    settings: &AppSettings,
) -> String {
    let key = source_key.trim();
    if key.is_empty() {
        return "-".into();
    }
    match key {
        "owner_app" => return "桌面控制台".into(),
        "digital_employee" => {
            let b = settings.bot_name.trim();
            return if b.is_empty() {
                "数字员工".into()
            } else {
                b.to_string()
            };
        }
        "simulator" => return "本地联调".into(),
        _ => {}
    }

    if let Some(sess) = sessions.get(key) {
        return resolve_session_display_name(sess, contacts.get(&sess.chat_id), settings);
    }

    if let Some(chat_id) = key.strip_prefix("dm:") {
        return resolve_user_display_name(chat_id, None, contacts.get(chat_id), None, settings);
    }

    if crate::is_desktop_dm_session_key(key) {
        return normalized_owner_label(settings);
    }

    if let Some(chat_id) = key.strip_prefix("group:") {
        if let Some(c) = contacts.get(chat_id) {
            if c.source == "manual" && !c.display_name.trim().is_empty() {
                return c.display_name.trim().to_string();
            }
            if !c.real_name.trim().is_empty() && !is_opaque_id(&c.real_name, chat_id) {
                return c.real_name.trim().to_string();
            }
            if !c.display_name.trim().is_empty() && !is_opaque_id(&c.display_name, chat_id) {
                return c.display_name.trim().to_string();
            }
        }
        return friendly_masked_group_label(chat_id, TrustTier::Internal);
    }

    if is_opaque_id(key, key) {
        friendly_masked_user_label(key)
    } else {
        key.to_string()
    }
}

/// 将底层任务英文状态翻译为面向人的中文状态标签。
pub fn task_status_zh(status: &str) -> &'static str {
    match status {
        "queued" => "排队中",
        "running" => "进行中",
        "waiting_approval" => "待拍板",
        "done" => "已完成",
        "failed" => "执行异常",
        "cancelled" => "已中止",
        _ => "未知状态",
    }
}

/// 将高危审批动作英文标识翻译为通俗中文说明。
pub fn approval_action_zh(action_type: &str) -> String {
    let norm = action_type.trim().to_ascii_lowercase();
    match norm.as_str() {
        "merge" | "git_merge" | "merge_main" | "merge_master" => "合并主干分支".into(),
        "push" | "git_push" => "推送远端分支".into(),
        "deploy" | "publish" | "release" | "prod_deploy" => "生产环境发布".into(),
        "db_write" | "sql_write" | "write_db" | "migrate" => "数据库写入变更".into(),
        "delete" | "cleanup" | "drop" => "删除或清理操作".into(),
        "restart" | "reboot" => "重启服务".into(),
        _ => {
            if !action_type.is_ascii() {
                action_type.trim().to_string()
            } else {
                "高危操作确认".into()
            }
        }
    }
}

/// 剥离旧任务标题开头遗留的 `T-20261211-001-xxxx` 技术前缀。
pub fn clean_task_display_title(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.starts_with("T-")
        && let Some(idx) = trimmed.find(|c: char| c.is_whitespace() || matches!(c, '·' | ':' | '：'))
    {
        let prefix = &trimmed[..idx];
        if prefix.len() >= 10 && prefix.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            let rest = trimmed[idx..]
                .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '·' | ':' | '：' | '-'));
            if !rest.is_empty() {
                return rest.to_string();
            }
        }
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_contact(id: &str, display: &str, real: &str, source: &str) -> Contact {
        Contact {
            contact_id: id.into(),
            kind: "user".into(),
            display_name: display.into(),
            real_name: real.into(),
            note: String::new(),
            source: source.into(),
            updated_at: 1,
        }
    }

    #[test]
    fn identity_priority_resolves_manual_real_owner_and_masked_cleanly() {
        let settings = AppSettings {
            bot_name: "哈罗".into(),
            owner_display_name: "老板".into(),
            owner_user_ids: vec!["wo7Vv_DAAAloxVJ65PfgI_7IXo8wqlnA".into()],
            ..AppSettings::default()
        };

        let oid = "wo7Vv_DAAAloxVJ65PfgI_7IXo8wqlnA";
        // 1. 无真实名且无备注时，主人识别为自定义主人称呼，绝不露 wo7Vv_...
        assert_eq!(
            resolve_user_display_name(oid, Some(oid), None, None, &settings),
            "老板"
        );
        // 2. 企微 API 拉到真名时，在无人工备注时优先于默认主人称呼
        let api_contact = sample_contact(oid, "李丛嘉", "李丛嘉", "wecom_api");
        assert_eq!(
            resolve_user_display_name(oid, Some(oid), Some(&api_contact), None, &settings),
            "李丛嘉"
        );
        // 3. 桌面一键备注（manual）优先覆盖自动展示名
        let manual_contact = sample_contact(oid, "产品老李", "李丛嘉", "manual");
        assert_eq!(
            resolve_user_display_name(oid, Some(oid), Some(&manual_contact), None, &settings),
            "产品老李"
        );

        // 4. 陌生外部人绝不裸露长 ID，折叠为尾号标签
        let ext_id = "wo999_AAAbbbCCCdddEEEfff1234";
        assert_eq!(
            resolve_user_display_name(ext_id, Some(ext_id), None, None, &settings),
            "私聊用户 · 尾号1234"
        );
        // 5. 内置账号翻译
        assert_eq!(
            resolve_user_display_name("digital_employee", None, None, None, &settings),
            "哈罗"
        );
        assert_eq!(
            resolve_user_display_name("owner_app", None, None, None, &settings),
            "桌面控制台"
        );
        assert_eq!(
            friendly_masked_user_label("sim_owner"),
            "本地联调（主人）"
        );
    }

    #[test]
    fn opaque_id_detection_and_labels_cover_all_prefixes() {
        assert!(is_opaque_id("wo7Vv_DAAAloxVJ65PfgI_7IXo8wqlnA", "wo7Vv_DAAAloxVJ65PfgI_7IXo8wqlnA"));
        assert!(is_opaque_id("dm:wo7Vv_DAAAloxVJ65PfgI_7IXo8wqlnA", ""));
        assert!(is_opaque_id("group:wr1234567890abcdef", ""));
        assert!(is_opaque_id("群聊 wr1234567890abcdef", ""));
        assert!(is_opaque_id("联系人(wo7Vv_DA)", ""));
        assert!(is_opaque_id("T-20261211-002-365b", ""));
        assert!(is_opaque_id("550e8400-e29b-41d4-a716-446655440000", ""));
        assert!(is_opaque_id("a9b8c7d6e5f4g3h2j1", ""));
        assert!(!is_opaque_id("WeCom-Project-2026", "wr888_PROJECT_9999"));
        assert!(!is_opaque_id("Release_Group_2026_v1", "wr888_REL_9999"));
        assert!(!is_opaque_id("研发群", "wr1234567890abcdef"));
        assert!(!is_opaque_id("主人（我）", "wo7Vv_DAAAloxVJ65PfgI_7IXo8wqlnA"));
        assert!(!is_opaque_id("Alex", "wo123"));

        assert_eq!(
            friendly_masked_group_label("wr1234567890abcd", TrustTier::Internal),
            "内部群 · 尾号abcd"
        );
        assert_eq!(
            friendly_masked_group_label("wr1234567890abcd", TrustTier::External),
            "外部群 · 尾号abcd"
        );
        assert_eq!(approval_action_zh("deploy"), "生产环境发布");
        assert_eq!(approval_action_zh("merge"), "合并主干分支");
        assert_eq!(task_status_zh("running"), "进行中");
        assert_eq!(
            clean_task_display_title("T-20261211-001-b0c8 · 排查企微日志"),
            "排查企微日志"
        );
        assert!(is_opaque_id("tg_12345", "tg_12345"));
        assert_eq!(
            friendly_masked_user_label("tg_987654321"),
            "Telegram 用户 · 尾号4321"
        );
        assert_eq!(
            friendly_masked_group_label("tg_-1001234567890", TrustTier::External),
            "Telegram 群 · 尾号7890"
        );
    }
}
