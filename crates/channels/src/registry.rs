//! Adapter construction and connection lifecycle extension point.
use super::*;
use std::{future::Future, pin::Pin};

pub struct StartedChannel {
    pub adapter: Arc<dyn ChannelAdapter>,
    pub result: Result<()>,
}
type StartFuture = Pin<Box<dyn Future<Output = StartedChannel> + Send>>;
type VerifyFuture<'a> = Pin<Box<dyn Future<Output = Result<VerifiedChannel>> + Send + 'a>>;
pub struct VerifiedChannel {
    pub username: Option<String>,
    pub payload: serde_json::Value,
}
pub struct ChannelRegistration {
    pub kind: ChannelKind,
    pub start: fn(BotProfile, BotChannelConfig, InboundCallback) -> StartFuture,
    pub verify: Option<for<'a> fn(&'a str, &'a str, &'a str) -> VerifyFuture<'a>>,
}

pub static REGISTRY: &[ChannelRegistration] = &[
    ChannelRegistration { kind: ChannelKind::WeCom, start: start_wecom, verify: None },
    ChannelRegistration { kind: ChannelKind::Telegram, start: start_telegram, verify: Some(verify_telegram) },
    ChannelRegistration { kind: ChannelKind::Kook, start: start_kook, verify: Some(verify_kook) },
    ChannelRegistration { kind: ChannelKind::Discord, start: start_socket, verify: Some(verify_discord) },
    ChannelRegistration { kind: ChannelKind::Slack, start: start_socket, verify: Some(verify_slack) },
];

pub fn registration(kind: ChannelKind) -> Option<&'static ChannelRegistration> {
    REGISTRY.iter().find(|entry| entry.kind == kind)
}
fn start_wecom(mut bot: BotProfile, cfg: BotChannelConfig, cb: InboundCallback) -> StartFuture {
    Box::pin(async move {
        bot.channel = cfg.channel; bot.enabled = cfg.enabled; bot.app_id = cfg.app_id; bot.secret = cfg.secret;
        let adapter = Arc::new(wecom::WeComChannel::new());
        let result = adapter.start_bot(bot, cb).await;
        StartedChannel { adapter, result }
    })
}
fn start_telegram(_bot: BotProfile, cfg: BotChannelConfig, cb: InboundCallback) -> StartFuture {
    Box::pin(async move {
        let adapter = Arc::new(telegram::TelegramChannel::new());
        let result = adapter.start_channel(cfg, cb).await;
        StartedChannel { adapter, result }
    })
}
fn start_kook(_bot: BotProfile, cfg: BotChannelConfig, cb: InboundCallback) -> StartFuture {
    Box::pin(async move {
        let adapter = Arc::new(kook::KookChannel::new());
        let result = adapter.start_channel(cfg, cb).await;
        StartedChannel { adapter, result }
    })
}
fn start_socket(_bot: BotProfile, cfg: BotChannelConfig, cb: InboundCallback) -> StartFuture {
    Box::pin(async move {
        let adapter = Arc::new(socket_channel::SocketChannel::new(cfg.channel));
        let result = adapter.start_channel(cfg, cb).await;
        StartedChannel { adapter, result }
    })
}

/// Protocol-specific verification remains inside adapters; routes only select credentials.
pub async fn verify(kind: ChannelKind, token: &str, app: &str, proxy: &str) -> Result<VerifiedChannel> {
    let verify = registration(kind).and_then(|r| r.verify)
        .ok_or_else(|| anyhow::anyhow!("不支持该渠道 / Unsupported channel"))?;
    verify(token, app, proxy).await
}
fn verify_telegram<'a>(token: &'a str, _app: &'a str, proxy: &'a str) -> VerifyFuture<'a> {
    Box::pin(async move {
        let id = telegram::verify_telegram_bot_token(token, proxy, None).await?;
        Ok(VerifiedChannel { username: id.username.clone(), payload: serde_json::json!({"ok":true,"telegram_bot_id":id.id,"first_name":id.first_name,"username":id.username,"masked_token":haro_core::mask_secret_token(token)}) })
    })
}
fn verify_kook<'a>(token: &'a str, _app: &'a str, _proxy: &'a str) -> VerifyFuture<'a> {
    Box::pin(async move {
        let id = kook::verify_kook_bot_token(token, None).await?;
        let tag = id.display_tag();
        Ok(VerifiedChannel { username: Some(tag.clone()), payload: serde_json::json!({"ok":true,"kook_bot_id":id.id,"username":id.username,"identify_num":id.identify_num,"display_tag":tag,"masked_token":haro_core::mask_secret_token(token)}) })
    })
}
fn verify_discord<'a>(token: &'a str, _app: &'a str, proxy: &'a str) -> VerifyFuture<'a> {
    Box::pin(async move { Ok(VerifiedChannel { username: None, payload: discord::verify(token, proxy).await? }) })
}
fn verify_slack<'a>(token: &'a str, app: &'a str, proxy: &'a str) -> VerifyFuture<'a> {
    Box::pin(async move { Ok(VerifiedChannel { username: None, payload: slack::verify(token, app, proxy).await? }) })
}

#[cfg(test)] mod tests {
    use super::*;
    #[test] fn supported_descriptors_have_exactly_one_factory() {
        for kind in ChannelKind::ALL {
            assert_eq!(REGISTRY.iter().filter(|r| r.kind == kind).count(), usize::from(kind.descriptor().supported));
        }
    }
}
