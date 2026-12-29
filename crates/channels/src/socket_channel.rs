use crate::{
    ChannelAdapter, ChannelRuntimeStatus, HistoryMessage, InboundCallback, discord, overseas, slack,
};
use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use haro_core::{BotChannelConfig, BotProfile, ChannelKind, ChatType};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub type Runtime = Arc<Mutex<ChannelRuntimeStatus>>;

/// Socket channels share lifecycle only; all platform wire formats live in their adapters.
pub struct SocketChannel {
    kind: ChannelKind,
    status: Runtime,
    config: Mutex<Option<(BotChannelConfig, reqwest::Client)>>,
    worker: Mutex<Option<tokio::task::JoinHandle<()>>>,
    send_lock: tokio::sync::Mutex<()>,
    stop_tx: tokio::sync::watch::Sender<u64>,
}
impl SocketChannel {
    pub fn new(kind: ChannelKind) -> Self {
        Self {
            kind,
            status: Arc::default(),
            config: Mutex::new(None),
            worker: Mutex::new(None),
            send_lock: tokio::sync::Mutex::new(()),
            stop_tx: tokio::sync::watch::channel(0).0,
        }
    }
    pub async fn start_channel(&self, cfg: BotChannelConfig, cb: InboundCallback) -> Result<()> {
        self.stop().await;
        let init = overseas::http_client(&cfg.proxy_url, Duration::from_secs(45));
        let http = match init {
            Ok(c) => c,
            Err(e) => {
                self.status.lock().unwrap().last_error = Some(e.to_string());
                return Err(e);
            }
        };
        if cfg.secret.trim().is_empty()
            || (self.kind == ChannelKind::Slack && !cfg.app_id.starts_with("xapp-"))
        {
            let error = "请填写 Bot Token；Slack 还需 xapp- App-Level Token / Missing tokens";
            self.status.lock().unwrap().last_error = Some(error.into());
            bail!(error);
        }
        *self.config.lock().unwrap() = Some((cfg.clone(), http.clone()));
        let status = self.status.clone();
        let kind = self.kind;
        let worker = tokio::spawn(async move {
            // Discord permits at most one Identify per five seconds in a bucket.
            let minimum_delay = if kind == ChannelKind::Discord { 5 } else { 1 };
            let mut delay = minimum_delay;
            let mut session = discord::GatewaySession::default();
            loop {
                let started = std::time::Instant::now();
                let result = if kind == ChannelKind::Discord {
                    discord::connection(&cfg, &http, &status, &cb, &mut session).await
                } else {
                    slack::connection(&cfg, &http, &status, &cb).await
                };
                {
                    let mut s = status.lock().unwrap();
                    s.online = false;
                    s.last_error = Some(
                        result
                            .err()
                            .map(|e| e.to_string())
                            .unwrap_or_else(|| "连接已断开，正在重连 / Reconnecting".into()),
                    );
                }
                let fatal = status.lock().unwrap().last_error.as_ref().is_some_and(|e| {
                    e.contains("(401)")
                        || e.contains("Message Content Intent")
                        || e.contains("Invalid or revoked token")
                        || e.contains("Invalid gateway configuration")
                });
                if fatal {
                    break;
                }
                if started.elapsed() > Duration::from_secs(60) {
                    delay = minimum_delay;
                }
                tokio::time::sleep(Duration::from_millis(
                    delay * 1000 + (uuid::Uuid::new_v4().as_u128() % 500) as u64,
                ))
                .await;
                delay = (delay * 2).min(60);
            }
        });
        *self.worker.lock().unwrap() = Some(worker);
        Ok(())
    }
    fn credentials(&self) -> Result<(BotChannelConfig, reqwest::Client)> {
        self.config
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| anyhow!("渠道已停用 / Channel disabled"))
    }
    async fn text(&self, target: &str, text: &str) -> Result<()> {
        let _guard = self.send_lock.lock().await;
        let mut stopped = self.stop_tx.subscribe();
        let (cfg, http) = self.credentials()?;
        let result = tokio::select! { result = async { match self.kind {
            ChannelKind::Discord => discord::send_text(&http, &cfg, target, text).await,
            ChannelKind::Slack => slack::send_text(&http, &cfg, target, text).await,
            _ => bail!("Unsupported channel"),
        }} => result, _ = stopped.changed() => Err(anyhow!("渠道已停用，已取消发送 / Channel disabled")) };
        self.status.lock().unwrap().last_error = result.as_ref().err().map(|e| e.to_string());
        result
    }
}
#[async_trait]
impl ChannelAdapter for SocketChannel {
    fn kind(&self) -> ChannelKind {
        self.kind
    }
    fn is_online(&self) -> bool {
        self.status.lock().unwrap().online
    }
    fn runtime_status(&self) -> ChannelRuntimeStatus {
        self.status.lock().unwrap().clone()
    }
    async fn start_bot(&self, bot: BotProfile, cb: InboundCallback) -> Result<()> {
        let cfg = bot
            .channels
            .iter()
            .find(|c| c.channel == self.kind && c.enabled)
            .cloned()
            .ok_or_else(|| anyhow!("渠道未配置"))?;
        self.start_channel(cfg, cb).await
    }
    async fn stop(&self) {
        self.stop_tx
            .send_modify(|generation| *generation = generation.wrapping_add(1));
        self.config.lock().unwrap().take();
        let handle = self.worker.lock().unwrap().take();
        if let Some(h) = handle {
            h.abort();
            let _ = h.await;
        }
        self.status.lock().unwrap().online = false;
    }
    async fn send_reply(&self, _: &str, _: ChatType, chat: &str, text: &str) -> bool {
        self.text(chat, text).await.is_ok()
    }
    async fn send_proactive_async(&self, chat: &str, text: &str) -> bool {
        self.text(chat, text).await.is_ok()
    }
    async fn send_proactive_checked(&self, chat: &str, text: &str) -> Result<()> {
        self.text(chat, text).await
    }
    async fn send_image(
        &self,
        _: &str,
        _: ChatType,
        chat: &str,
        name: &str,
        data: &[u8],
    ) -> Result<String> {
        let _guard = self.send_lock.lock().await;
        let mut stopped = self.stop_tx.subscribe();
        let (cfg, http) = self.credentials()?;
        let result = tokio::select! { result = async { if self.kind == ChannelKind::Discord { discord::send_image(&http, &cfg, chat, name, data).await }
        else { slack::send_image(&http, &cfg, chat, name, data).await } } => result,
        _ = stopped.changed() => Err(anyhow!("渠道已停用，已取消发送 / Channel disabled")) };
        self.status.lock().unwrap().last_error = result.as_ref().err().map(|e| e.to_string());
        result
    }
    async fn send_group_image(
        &self,
        chat: &str,
        name: &str,
        data: &[u8],
        check: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<String> {
        check()?;
        self.send_image("", ChatType::Group, chat, name, data).await
    }
    async fn fetch_history_page(
        &self,
        target: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> Result<crate::HistoryPage> {
        if self.kind == ChannelKind::Slack {
            let (cfg, http) = self.credentials()?;
            slack::history_page(&http, &cfg, target, limit, cursor).await
        } else {
            Ok(crate::HistoryPage {
                messages: self.fetch_history(target, limit).await?,
                next_cursor: None,
            })
        }
    }
    async fn fetch_history(&self, target: &str, limit: usize) -> Result<Vec<HistoryMessage>> {
        let (cfg, http) = self.credentials()?;
        if self.kind == ChannelKind::Discord {
            discord::history(&http, &cfg, target, limit).await
        } else {
            slack::history(&http, &cfg, target, limit).await
        }
    }
}
impl Drop for SocketChannel {
    fn drop(&mut self) {
        if let Some(h) = self.worker.get_mut().unwrap().take() {
            h.abort();
        }
    }
}
