//! Protocol-independent channel metadata. Wire enum values remain stable.
use crate::ChannelKind;

pub struct ChannelDescriptor {
    pub kind: ChannelKind,
    pub short_name: &'static str,
    pub session_prefix: &'static str,
    pub supported: bool,
    pub requires_app_id: bool,
    pub app_id_is_secret: bool,
    pub retain_failed_connection: bool,
}

pub static CHANNEL_DESCRIPTORS: &[ChannelDescriptor] = &[
    ChannelDescriptor { kind: ChannelKind::WeCom, short_name: "企业微信", session_prefix: "", supported: true, requires_app_id: true, app_id_is_secret: false, retain_failed_connection: false },
    ChannelDescriptor { kind: ChannelKind::Telegram, short_name: "Telegram", session_prefix: "tg_", supported: true, requires_app_id: false, app_id_is_secret: false, retain_failed_connection: true },
    ChannelDescriptor { kind: ChannelKind::Kook, short_name: "KOOK", session_prefix: "kook_", supported: true, requires_app_id: false, app_id_is_secret: false, retain_failed_connection: true },
    ChannelDescriptor { kind: ChannelKind::Discord, short_name: "Discord", session_prefix: "discord_", supported: true, requires_app_id: false, app_id_is_secret: false, retain_failed_connection: true },
    ChannelDescriptor { kind: ChannelKind::Slack, short_name: "Slack", session_prefix: "slack_", supported: true, requires_app_id: true, app_id_is_secret: true, retain_failed_connection: true },
    ChannelDescriptor { kind: ChannelKind::Feishu, short_name: "飞书", session_prefix: "", supported: false, requires_app_id: true, app_id_is_secret: false, retain_failed_connection: false },
    ChannelDescriptor { kind: ChannelKind::DingTalk, short_name: "钉钉", session_prefix: "", supported: false, requires_app_id: true, app_id_is_secret: false, retain_failed_connection: false },
];

impl ChannelKind {
    pub fn descriptor(self) -> &'static ChannelDescriptor {
        CHANNEL_DESCRIPTORS.iter().find(|d| d.kind == self).expect("channel descriptor must be registered")
    }
}

impl ChannelDescriptor {
    pub fn has_credentials(&self, app_id: &str, secret: &str) -> bool {
        self.supported && !secret.trim().is_empty() && (!self.requires_app_id || !app_id.trim().is_empty())
    }
    pub fn redact_credentials(&self, app_id: &mut String, secret: &mut String) {
        secret.clear();
        if self.app_id_is_secret { app_id.clear(); }
    }
}

#[cfg(test)] mod tests {
    use super::*;
    #[test] fn every_wire_kind_has_one_descriptor_and_secret_policy() {
        for kind in ChannelKind::ALL {
            assert_eq!(CHANNEL_DESCRIPTORS.iter().filter(|d| d.kind == kind).count(), 1);
            let d = kind.descriptor();
            assert!(!d.has_credentials("app", ""));
            assert_eq!(d.has_credentials("app", "token"), d.supported);
            let (mut app, mut secret) = ("app".into(), "token".into());
            d.redact_credentials(&mut app, &mut secret);
            assert!(secret.is_empty());
            assert_eq!(app.is_empty(), d.app_id_is_secret);
        }
    }
}
