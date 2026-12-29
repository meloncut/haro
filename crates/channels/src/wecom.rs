use crate::media::{
    md5_hex, MAX_IMAGE_BYTES, MAX_UPLOAD_CHUNKS, MIN_IMAGE_BYTES, UPLOAD_CHUNK_BYTES,
};
use crate::{ChannelAdapter, InboundCallback};
use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex, Notify, Semaphore};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tracing::{info, warn};
use uuid::Uuid;
use haro_core::{BotProfile, ChannelKind, ChatType, InboundMessage};

const WECOM_WS_URL: &str = "wss://openws.work.weixin.qq.com";
const ACK_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CHUNK_RETRIES: usize = 2;
const OUTBOUND_QUEUE_CAP: usize = 512;
const MAX_CONCURRENT_IMAGE_UPLOADS: usize = 4;
const PENDING_REQ_TTL: Duration = Duration::from_secs(900);
const ACTIVE_STREAM_TTL: Duration = Duration::from_secs(1800);
const UPLOAD_LOCK_TTL: Duration = Duration::from_secs(1800);
const MAX_SESSION_MAP_ENTRIES: usize = 1024;
const CRITICAL_SEND_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct ActiveStream {
    req_id: String,
    stream_id: String,
    updated_at: Instant,
}

type TimedStringMap = Arc<Mutex<HashMap<String, (String, Instant)>>>;
type UploadLockMap = Arc<Mutex<HashMap<String, (Arc<AsyncMutex<()>>, Instant)>>>;

fn prune_timed_map<V>(
    map: &mut HashMap<String, (V, Instant)>,
    now: Instant,
    ttl: Duration,
    max_entries: usize,
    can_evict: impl Fn(&V) -> bool,
) {
    map.retain(|_, (val, ts)| !can_evict(val) || now.saturating_duration_since(*ts) <= ttl);
    if map.len() > max_entries {
        let mut evictable: Vec<(String, Instant)> = map
            .iter()
            .filter(|(_, (val, _))| can_evict(val))
            .map(|(k, (_, ts))| (k.clone(), *ts))
            .collect();
        evictable.sort_by_key(|(_, ts)| *ts);
        let overflow = map.len().saturating_sub(max_entries);
        for (k, _) in evictable.into_iter().take(overflow) {
            map.remove(&k);
        }
    }
}

/// 企业微信「智能机器人」WebSocket 长连接双向通道（免公网、内置心跳、自动重连与原生流式气泡）。
pub struct WeComChannel {
    ws_url: String,
    online: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    stop_signal: Arc<Notify>,
    outbound_tx: Arc<Mutex<Option<mpsc::Sender<String>>>>,
    pending_req_ids: TimedStringMap,
    pending_acks: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>>,
    active_streams: Arc<Mutex<HashMap<String, ActiveStream>>>,
    upload_locks: UploadLockMap,
    upload_semaphore: Arc<Semaphore>,
    task: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl Default for WeComChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl WeComChannel {
    pub fn new() -> Self {
        Self::new_with_url(WECOM_WS_URL)
    }

    pub fn new_with_url(ws_url: impl Into<String>) -> Self {
        Self {
            ws_url: ws_url.into(),
            online: Arc::new(AtomicBool::new(false)),
            running: Arc::new(AtomicBool::new(false)),
            stop_signal: Arc::new(Notify::new()),
            outbound_tx: Arc::new(Mutex::new(None)),
            pending_req_ids: Arc::new(Mutex::new(HashMap::new())),
            pending_acks: Arc::new(Mutex::new(HashMap::new())),
            active_streams: Arc::new(Mutex::new(HashMap::new())),
            upload_locks: Arc::new(Mutex::new(HashMap::new())),
            upload_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_IMAGE_UPLOADS)),
            task: Arc::new(Mutex::new(None)),
        }
    }

    pub fn is_online(&self) -> bool {
        self.online.load(Ordering::Relaxed)
    }

    fn send_json(&self, frame: Value) -> bool {
        let tx_opt = self.outbound_tx.lock().unwrap().clone();
        if let Some(tx) = tx_opt {
            match tx.try_send(frame.to_string()) {
                Ok(()) => return true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    warn!("企微下行发送队列已满（上限 {OUTBOUND_QUEUE_CAP}），跳过过载中间帧");
                    return false;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => return false,
            }
        }
        false
    }

    /// 关键终态回复与收尾帧发送：允许短时等待有界队列空位，避免和图片分片或并发推送抢满时丢弃终态答复。
    async fn send_critical_json_with_timeout(&self, frame: Value, wait: Duration) -> bool {
        let tx_opt = self.outbound_tx.lock().unwrap().clone();
        let Some(tx) = tx_opt else {
            return false;
        };
        match tokio::time::timeout(wait, tx.send(frame.to_string())).await {
            Ok(Ok(())) => true,
            Ok(Err(_)) => false,
            Err(_) => {
                warn!("企微关键回复等待下行队列空位超时（{}ms）", wait.as_millis());
                false
            }
        }
    }

    async fn send_critical_json(&self, frame: Value) -> bool {
        self.send_critical_json_with_timeout(frame, CRITICAL_SEND_WAIT)
            .await
    }

    fn chat_upload_lock(&self, chat_id: &str) -> Arc<AsyncMutex<()>> {
        let now = Instant::now();
        let mut map = self.upload_locks.lock().unwrap();
        prune_timed_map(&mut map, now, UPLOAD_LOCK_TTL, MAX_SESSION_MAP_ENTRIES, |lock| {
            Arc::strong_count(lock) <= 1
        });
        let entry = map
            .entry(chat_id.to_string())
            .or_insert_with(|| (Arc::new(AsyncMutex::new(())), now));
        entry.1 = now;
        entry.0.clone()
    }

    fn next_req_id(prefix: &str) -> String {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let rand_hex = &Uuid::new_v4().simple().to_string()[..8];
        format!("{prefix}_{ts}_{rand_hex}")
    }

    async fn send_and_wait_ack(&self, cmd: &str, body: Value, timeout: Duration) -> Result<Value> {
        if !self.is_online() {
            bail!("企业微信长连接尚未在线");
        }
        let req_id = Self::next_req_id(cmd);
        let (ack_tx, ack_rx) = oneshot::channel::<Value>();
        self.pending_acks
            .lock()
            .unwrap()
            .insert(req_id.clone(), ack_tx);

        let frame = json!({
            "cmd": cmd,
            "headers": { "req_id": req_id },
            "body": body,
        });

        let tx_opt = self.outbound_tx.lock().unwrap().clone();
        let sent = if let Some(tx) = tx_opt {
            tx.send(frame.to_string()).await.is_ok()
        } else {
            false
        };
        if !sent {
            self.pending_acks.lock().unwrap().remove(&req_id);
            bail!("企业微信长连接发送通道不可用");
        }

        let ack_frame = match tokio::time::timeout(timeout, ack_rx).await {
            Ok(Ok(frame)) => frame,
            Ok(Err(_)) => {
                self.pending_acks.lock().unwrap().remove(&req_id);
                bail!("等待企微回执期间长连接已断开（{cmd}）");
            }
            Err(_) => {
                self.pending_acks.lock().unwrap().remove(&req_id);
                bail!("等待企微回执超时（{cmd}, req_id={req_id}）");
            }
        };

        let errcode = ack_frame
            .get("errcode")
            .and_then(Value::as_i64)
            .unwrap_or(-1);
        if errcode != 0 {
            let errmsg = ack_frame
                .get("errmsg")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            bail!("企微接口返回错误（{cmd}）: errcode={errcode}, errmsg={errmsg}");
        }
        Ok(ack_frame)
    }

    /// 企微长连接三步分片上传临时图片素材：`init -> chunk x N -> finish`，返回 `media_id`。
    pub async fn upload_image(&self, filename: &str, bytes: &[u8]) -> Result<String> {
        let total_size = bytes.len();
        if total_size < MIN_IMAGE_BYTES {
            bail!("图片大小过小（{total_size} 字节），无法上传");
        }
        if total_size > MAX_IMAGE_BYTES {
            bail!("图片大小超过 10MB 上限（{total_size} 字节）");
        }
        let total_chunks = total_size.div_ceil(UPLOAD_CHUNK_BYTES);
        if total_chunks > MAX_UPLOAD_CHUNKS {
            bail!("图片分片数量超出企微 100 片上限（{total_chunks}）");
        }

        let clean_name = if filename.trim().is_empty() {
            "image.png"
        } else {
            filename.trim()
        };
        let md5 = md5_hex(bytes);

        let init_ack = self
            .send_and_wait_ack(
                "aibot_upload_media_init",
                json!({
                    "type": "image",
                    "filename": clean_name,
                    "total_size": total_size,
                    "total_chunks": total_chunks,
                    "md5": md5,
                }),
                ACK_TIMEOUT,
            )
            .await?;

        let upload_id = init_ack
            .pointer("/body/upload_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("企微 upload_media_init 响应缺少 upload_id: {init_ack}"))?
            .to_string();

        // 逐片串行上传并等待每片 ACK，避免乱序或并发突发触发 846616 not all chunks received
        for chunk_index in 0..total_chunks {
            let start = chunk_index * UPLOAD_CHUNK_BYTES;
            let end = (start + UPLOAD_CHUNK_BYTES).min(total_size);
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes[start..end]);

            let mut last_err = None;
            for attempt in 0..=MAX_CHUNK_RETRIES {
                match self
                    .send_and_wait_ack(
                        "aibot_upload_media_chunk",
                        json!({
                            "upload_id": upload_id,
                            "chunk_index": chunk_index,
                            "base64_data": b64,
                        }),
                        Duration::from_secs(20),
                    )
                    .await
                {
                    Ok(_) => {
                        last_err = None;
                        break;
                    }
                    Err(err) => {
                        last_err = Some(err);
                        if attempt < MAX_CHUNK_RETRIES {
                            tokio::time::sleep(Duration::from_millis(500 * (attempt as u64 + 1)))
                                .await;
                        }
                    }
                }
            }
            if let Some(err) = last_err {
                return Err(anyhow!(
                    "企微上传图片第 {}/{} 分片失败: {err}",
                    chunk_index + 1,
                    total_chunks
                ));
            }
        }

        let finish_ack = self
            .send_and_wait_ack(
                "aibot_upload_media_finish",
                json!({ "upload_id": upload_id }),
                ACK_TIMEOUT,
            )
            .await?;

        let media_id = finish_ack
            .pointer("/body/media_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("企微 upload_media_finish 响应缺少 media_id: {finish_ack}"))?
            .to_string();

        info!(
            "企微图片素材上传完成: filename={} size={} chunks={} media_id={}",
            clean_name, total_size, total_chunks, media_id
        );
        Ok(media_id)
    }

    /// 主动推送图片消息（上传临时素材获取 `media_id` 后通过 `aibot_send_msg` 投递，不干扰流式气泡）。
    pub async fn send_image_message(
        &self,
        chat_id: &str,
        filename: &str,
        bytes: &[u8],
    ) -> Result<String> {
        self.checked_image(chat_id, filename, bytes, &|| Ok(())).await
    }

    async fn checked_image(
        &self, chat_id: &str, filename: &str, bytes: &[u8],
        check: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<String> {
        if chat_id.starts_with("sim_") {
            bail!("仿真会话不走真实企微发送图片");
        }
        if !self.is_online() {
            bail!("企业微信长连接尚未在线");
        }

        let chat_lock = self.chat_upload_lock(chat_id);
        let _chat_guard = chat_lock.lock().await;
        let _permit = self
            .upload_semaphore
            .acquire()
            .await
            .map_err(|_| anyhow!("图片上传信号量已关闭"))?;
        let media_id = self.upload_image(filename, bytes).await?;
        check()?;
        let _ack = self
            .send_and_wait_ack(
                "aibot_send_msg",
                json!({
                    "chatid": chat_id,
                    "msgtype": "image",
                    "image": { "media_id": media_id },
                }),
                ACK_TIMEOUT,
            )
            .await?;
        Ok(media_id)
    }

    /// 主动推送通知（不消耗当前会话的流式气泡或 pending req_id，避免打断正在进行的回复）。
    pub fn send_proactive(&self, chat_id: &str, text: &str) -> bool {
        if chat_id.starts_with("sim_") || !self.is_online() {
            return false;
        }
        let frame = json!({
            "cmd": "aibot_send_msg",
            "headers": { "req_id": Self::next_req_id("aibot_send_msg") },
            "body": {
                "chatid": chat_id,
                "msgtype": "markdown",
                "markdown": { "content": text }
            }
        });
        self.send_json(frame)
    }

    /// 主动推送 Markdown 文本并等待企微服务端回执确认。
    pub async fn send_proactive_checked(&self, chat_id: &str, text: &str) -> Result<()> {
        if chat_id.starts_with("sim_") {
            return Ok(());
        }
        let _ack = self
            .send_and_wait_ack(
                "aibot_send_msg",
                json!({
                    "chatid": chat_id,
                    "msgtype": "markdown",
                    "markdown": { "content": text }
                }),
                ACK_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    async fn send_reply_with_wait(
        &self,
        session_key: &str,
        chat_id: &str,
        text: &str,
        wait: Duration,
    ) -> bool {
        if chat_id.starts_with("sim_") || !self.is_online() {
            return false;
        }
        let active = self.active_streams.lock().unwrap().get(session_key).cloned();
        if let Some(active) = active {
            let frame = json!({
                "cmd": "aibot_respond_msg",
                "headers": { "req_id": active.req_id },
                "body": {
                    "msgtype": "stream",
                    "stream": {
                        "id": active.stream_id,
                        "finish": true,
                        "content": text,
                    }
                }
            });
            if self.send_critical_json_with_timeout(frame, wait).await {
                let mut streams = self.active_streams.lock().unwrap();
                if streams.get(session_key).is_some_and(|s| s.stream_id == active.stream_id) {
                    streams.remove(session_key);
                }
                return true;
            }
            return false;
        }
        let pending = self
            .pending_req_ids
            .lock()
            .unwrap()
            .get(session_key)
            .cloned()
            .filter(|(_, ts)| Instant::now().saturating_duration_since(*ts) <= PENDING_REQ_TTL);
        if let Some((req_id, _)) = pending {
            let stream_id = format!("stream_{}", Uuid::new_v4().simple());
            let frame = json!({
                "cmd": "aibot_respond_msg",
                "headers": { "req_id": req_id },
                "body": {
                    "msgtype": "stream",
                    "stream": {
                        "id": stream_id,
                        "finish": true,
                        "content": text,
                    }
                }
            });
            if self.send_critical_json_with_timeout(frame, wait).await {
                let mut reqs = self.pending_req_ids.lock().unwrap();
                if reqs.get(session_key).is_some_and(|(r, _)| *r == req_id) {
                    reqs.remove(session_key);
                }
                return true;
            }
            return false;
        }

        // 后台任务异步结单或主动推送：使用 aibot_send_msg
        let frame = json!({
            "cmd": "aibot_send_msg",
            "headers": { "req_id": Self::next_req_id("aibot_send_msg") },
            "body": {
                "chatid": chat_id,
                "msgtype": "markdown",
                "markdown": { "content": text }
            }
        });
        self.send_critical_json_with_timeout(frame, wait).await
    }
}

#[async_trait]
impl ChannelAdapter for WeComChannel {
    fn kind(&self) -> ChannelKind {
        ChannelKind::WeCom
    }

    fn is_online(&self) -> bool {
        self.online.load(Ordering::Relaxed)
    }

    async fn start_bot(&self, bot: BotProfile, on_inbound: InboundCallback) -> Result<()> {
        self.stop().await;
        if !bot.enabled || bot.app_id.trim().is_empty() || bot.secret.trim().is_empty() {
            return Ok(());
        }

        self.running.store(true, Ordering::SeqCst);
        let ws_url = self.ws_url.clone();
        let online = self.online.clone();
        let running = self.running.clone();
        let stop_signal = self.stop_signal.clone();
        let outbound_tx_slot = self.outbound_tx.clone();
        let pending_req_ids = self.pending_req_ids.clone();
        let pending_acks = self.pending_acks.clone();
        let active_streams = self.active_streams.clone();
        let bot_id_cred = bot.app_id.trim().to_string();
        let secret_cred = bot.secret.trim().to_string();
        let bot_name = bot.name.clone();
        let bot_profile_id = bot.id.clone();

        let handle = tokio::spawn(async move {
            let mut backoff_sec = 2u64;
            while running.load(Ordering::SeqCst) {
                let connect_res = tokio::select! {
                    _ = stop_signal.notified() => break,
                    res = tokio_tungstenite::connect_async(&ws_url) => res,
                };
                match connect_res {
                    Ok((ws_stream, _)) => {
                        info!("机器人 [{}] 已建立企业微信 WebSocket 连接", bot_name);
                        backoff_sec = 2;
                        let (mut ws_sink, mut ws_read) = ws_stream.split();
                        let (tx, mut rx) = mpsc::channel::<String>(OUTBOUND_QUEUE_CAP);
                        *outbound_tx_slot.lock().unwrap() = Some(tx.clone());

                        // 发送认证帧
                        let auth_req_id = format!("aibot_subscribe_{}", Uuid::new_v4().simple());
                        let auth_frame = json!({
                            "cmd": "aibot_subscribe",
                            "headers": { "req_id": auth_req_id },
                            "body": {
                                "bot_id": bot_id_cred,
                                "secret": secret_cred,
                            }
                        });
                        let _ = tx.try_send(auth_frame.to_string());

                        let mut heartbeat = tokio::time::interval(Duration::from_secs(30));
                        heartbeat.tick().await;

                        loop {
                            tokio::select! {
                                _ = stop_signal.notified() => {
                                    let _ = ws_sink.close().await;
                                    break;
                                }
                                Some(out_text) = rx.recv() => {
                                    if ws_sink.send(WsMsg::Text(out_text.into())).await.is_err() {
                                        break;
                                    }
                                }
                                _ = heartbeat.tick() => {
                                    if online.load(Ordering::Relaxed) {
                                        let ping = json!({
                                            "cmd": "ping",
                                            "headers": { "req_id": format!("ping_{}", Uuid::new_v4().simple()) }
                                        });
                                        if ws_sink.send(WsMsg::Text(ping.to_string().into())).await.is_err() {
                                            break;
                                        }
                                    }
                                }
                                incoming = ws_read.next() => {
                                    match incoming {
                                        Some(Ok(WsMsg::Text(raw))) => {
                                            handle_frame(
                                                &raw,
                                                &online,
                                                &tx,
                                                &pending_req_ids,
                                                &pending_acks,
                                                &bot_profile_id,
                                                &bot_name,
                                                &on_inbound,
                                            );
                                        }
                                        Some(Ok(WsMsg::Ping(data))) => {
                                            let _ = ws_sink.send(WsMsg::Pong(data)).await;
                                        }
                                        Some(Ok(WsMsg::Close(_))) | None | Some(Err(_)) => break,
                                        _ => {}
                                    }
                                }
                            }
                        }

                        online.store(false, Ordering::SeqCst);
                        *outbound_tx_slot.lock().unwrap() = None;
                        pending_acks.lock().unwrap().clear();
                        active_streams.lock().unwrap().clear();
                        let now = Instant::now();
                        let mut pending = pending_req_ids.lock().unwrap();
                        prune_timed_map(
                            &mut pending,
                            now,
                            PENDING_REQ_TTL,
                            MAX_SESSION_MAP_ENTRIES,
                            |_| true,
                        );
                    }
                    Err(err) => {
                        warn!("机器人 [{}] 连接企微长连接失败（{backoff_sec}s 后重连）: {err}", bot_name);
                    }
                }

                if !running.load(Ordering::SeqCst) {
                    break;
                }
                tokio::select! {
                    _ = stop_signal.notified() => break,
                    _ = tokio::time::sleep(Duration::from_secs(backoff_sec)) => {}
                }
                backoff_sec = (backoff_sec * 2).min(30);
            }
            online.store(false, Ordering::SeqCst);
        });
        *self.task.lock().unwrap() = Some(handle);

        Ok(())
    }

    async fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        self.online.store(false, Ordering::SeqCst);
        self.stop_signal.notify_waiters();
        let handle = self.task.lock().unwrap().take();
        if let Some(h) = handle {
            h.abort();
            let _ = h.await;
        }
        *self.outbound_tx.lock().unwrap() = None;
        self.pending_acks.lock().unwrap().clear();
        self.active_streams.lock().unwrap().clear();
        self.pending_req_ids.lock().unwrap().clear();
    }

    async fn start_stream(&self, session_key: &str, initial_text: &str) -> bool {
        if !self.is_online() {
            return false;
        }
        let now = Instant::now();
        let req_id = self
            .pending_req_ids
            .lock()
            .unwrap()
            .remove(session_key)
            .filter(|(_, ts)| now.saturating_duration_since(*ts) <= PENDING_REQ_TTL)
            .map(|(req_id, _)| req_id);
        let Some(req_id) = req_id else { return false };
        let stream_id = format!("stream_{}", Uuid::new_v4().simple());
        let frame = json!({
            "cmd": "aibot_respond_msg",
            "headers": { "req_id": req_id },
            "body": {
                "msgtype": "stream",
                "stream": {
                    "id": stream_id,
                    "finish": false,
                    "content": initial_text,
                }
            }
        });
        if self.send_json(frame) {
            let mut streams = self.active_streams.lock().unwrap();
            streams.retain(|_, st| now.saturating_duration_since(st.updated_at) <= ACTIVE_STREAM_TTL);
            streams.insert(
                session_key.to_string(),
                ActiveStream {
                    req_id,
                    stream_id,
                    updated_at: now,
                },
            );
            return true;
        }
        false
    }

    async fn update_stream(&self, session_key: &str, text: &str) -> bool {
        if !self.is_online() {
            return false;
        }
        let active = {
            let mut map = self.active_streams.lock().unwrap();
            if let Some(st) = map.get_mut(session_key) {
                st.updated_at = Instant::now();
                Some(st.clone())
            } else {
                None
            }
        };
        let Some(active) = active else { return false };
        let frame = json!({
            "cmd": "aibot_respond_msg",
            "headers": { "req_id": active.req_id },
            "body": {
                "msgtype": "stream",
                "stream": {
                    "id": active.stream_id,
                    "finish": false,
                    "content": text,
                }
            }
        });
        self.send_json(frame)
    }

    async fn finish_stream_empty(&self, session_key: &str) {
        let active = self.active_streams.lock().unwrap().get(session_key).cloned();
        if let Some(active) = active {
            let frame = json!({
                "cmd": "aibot_respond_msg",
                "headers": { "req_id": active.req_id },
                "body": {
                    "msgtype": "stream",
                    "stream": {
                        "id": active.stream_id,
                        "finish": true,
                        "content": "已收到。",
                    }
                }
            });
            if self.send_critical_json(frame).await {
                let mut streams = self.active_streams.lock().unwrap();
                if streams.get(session_key).is_some_and(|s| s.stream_id == active.stream_id) {
                    streams.remove(session_key);
                }
                let mut reqs = self.pending_req_ids.lock().unwrap();
                if reqs.get(session_key).is_some_and(|(r, _)| *r == active.req_id) {
                    reqs.remove(session_key);
                }
            }
        } else {
            self.pending_req_ids.lock().unwrap().remove(session_key);
        }
    }

    async fn send_reply(
        &self,
        session_key: &str,
        _chat_type: ChatType,
        chat_id: &str,
        text: &str,
    ) -> bool {
        self.send_reply_with_wait(session_key, chat_id, text, CRITICAL_SEND_WAIT)
            .await
    }

    fn send_proactive(&self, chat_id: &str, text: &str) -> bool {
        WeComChannel::send_proactive(self, chat_id, text)
    }

    async fn send_proactive_async(&self, chat_id: &str, text: &str) -> bool {
        if chat_id.starts_with("sim_") || !self.is_online() {
            return false;
        }
        let frame = json!({
            "cmd": "aibot_send_msg",
            "headers": { "req_id": Self::next_req_id("aibot_send_msg") },
            "body": {
                "chatid": chat_id,
                "msgtype": "markdown",
                "markdown": { "content": text }
            }
        });
        self.send_critical_json(frame).await
    }

    async fn send_proactive_checked(&self, chat_id: &str, text: &str) -> Result<()> {
        WeComChannel::send_proactive_checked(self, chat_id, text).await
    }

    async fn send_group_image(
        &self, chat_id: &str, filename: &str, bytes: &[u8],
        check: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<String> {
        self.checked_image(chat_id, filename, bytes, check).await
    }

    async fn send_image(
        &self,
        _session_key: &str,
        _chat_type: ChatType,
        chat_id: &str,
        filename: &str,
        bytes: &[u8],
    ) -> Result<String> {
        self.send_image_message(chat_id, filename, bytes).await
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_frame(
    raw: &str,
    online: &AtomicBool,
    tx: &mpsc::Sender<String>,
    pending_req_ids: &Mutex<HashMap<String, (String, Instant)>>,
    pending_acks: &Mutex<HashMap<String, oneshot::Sender<Value>>>,
    bot_profile_id: &str,
    bot_name: &str,
    on_inbound: &InboundCallback,
) {
    let Ok(frame) = serde_json::from_str::<Value>(raw) else {
        return;
    };
    let cmd = frame.get("cmd").and_then(Value::as_str).unwrap_or("");
    let req_id = frame
        .pointer("/headers/req_id")
        .and_then(Value::as_str)
        .unwrap_or("");

    // 1. 认证响应、心跳回执与业务指令 ACK（无 cmd）
    if cmd.is_empty() {
        if req_id.starts_with("aibot_subscribe") {
            if frame.get("errcode").and_then(Value::as_i64) == Some(0) {
                online.store(true, Ordering::SeqCst);
                info!("企业微信智能机器人长连接认证成功，已在线待命");
            } else {
                warn!("企业微信长连接认证失败: {frame}");
            }
            return;
        }
        if !req_id.is_empty()
            && let Some(ack_tx) = pending_acks.lock().unwrap().remove(req_id)
        {
            let _ = ack_tx.send(frame);
        }
        return;
    }

    // 2. 进入会话欢迎语
    if cmd == "aibot_event_callback" {
        if frame.pointer("/body/event/eventtype").and_then(Value::as_str) == Some("enter_chat") {
            let welcome = json!({
                "cmd": "aibot_respond_welcome_msg",
                "headers": { "req_id": req_id },
                "body": {
                    "msgtype": "text",
                    "text": {
                        "content": format!("你好，我是「{bot_name}」，已接入本机多引擎数字员工中枢，直接发消息即可。")
                    }
                }
            });
            let _ = tx.try_send(welcome.to_string());
        }
        return;
    }

    // 3. 收到聊天消息
    if cmd != "aibot_msg_callback" {
        return;
    }
    let Some(body) = frame.get("body") else { return };
    let msg_id = body
        .get("msgid")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("aibot-{}", Uuid::new_v4().simple()));
    let chat_type = if body.get("chattype").and_then(Value::as_str) == Some("group") {
        ChatType::Group
    } else {
        ChatType::Dm
    };
    let sender_id = body
        .pointer("/from/userid")
        .and_then(Value::as_str)
        .unwrap_or("unknown_user")
        .to_string();
    let sender_name = body
        .pointer("/from/name")
        .or_else(|| body.pointer("/from/alias"))
        .or_else(|| body.pointer("/from/nickname"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != sender_id)
        .unwrap_or("")
        .to_string();
    let chat_id = if chat_type == ChatType::Group {
        body.get("chatid")
            .and_then(Value::as_str)
            .unwrap_or(&sender_id)
            .to_string()
    } else {
        sender_id.clone()
    };
    let chat_display_name = if chat_type == ChatType::Group {
        body.get("chatname")
            .or_else(|| body.get("chat_name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != chat_id)
            .map(str::to_string)
    } else if !sender_name.is_empty() && sender_name != sender_id {
        Some(sender_name.clone())
    } else {
        None
    };

    let (content, images) = crate::incoming::parse(body);
    if content.is_empty() {
        return;
    }

    let session_key = format!("{}:{}", chat_type.as_str(), chat_id);
    if !req_id.is_empty() {
        let now = Instant::now();
        let mut pending = pending_req_ids.lock().unwrap();
        prune_timed_map(
            &mut pending,
            now,
            PENDING_REQ_TTL,
            MAX_SESSION_MAP_ENTRIES,
            |_| true,
        );
        pending.insert(session_key, (req_id.to_string(), now));
    }

    // Fail closed on quoted, forwarded, mixed and synthetic frames.
    let direct = images.is_empty()
        && body["chattype"] == "single"
        && body["msgtype"] == "text"
        && body["msgid"].as_str().is_some_and(|s| !s.trim().is_empty())
        && body
            .pointer("/from/userid")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
        && !req_id.is_empty()
        && !body.as_object().unwrap().keys().any(|k| {
            ["quote", "mixed", "forward", "reply", "refer", "history"]
                .iter()
                .any(|x| k.contains(x))
        });
    let sent = body
        .get("create_time")
        .or_else(|| body.get("createtime"))
        .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
        .map(|n| {
            if n < 10_000_000_000 {
                n.saturating_mul(1000)
            } else {
                n
            }
        })
        .unwrap_or(0);
    on_inbound(InboundMessage {
        attachments: vec![], quote: None,
        images,
        direct_sent_ms: direct.then_some(sent),
        msg_uid: format!("aibot-{msg_id}"),
        channel: "wecom".into(),
        bot_id: Some(bot_profile_id.to_string()),
        channel_id: None,
        chat_type,
        chat_id,
        sender_id,
        sender_name,
        content,
        is_mentioned: true,
        explicit_trust_tier: None,
        chat_display_name,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    fn sample_bot() -> BotProfile {
        BotProfile {
            id: "bot-test".into(),
            name: "测试哈罗".into(),
            channel: ChannelKind::WeCom,
            enabled: true,
            app_id: "bot_id_123".into(),
            secret: "secret_xyz".into(),
            owner_user_ids: vec!["mafty".into()],
            orchestrator_harness: haro_core::HarnessKind::Antigravity,
            orchestrator_model: None,
            orchestrator_reasoning_effort: None,
            workspace_root: String::new(),
            orchestrator_workspace: "/tmp".into(),
            default_worker_harness: haro_core::HarnessKind::Antigravity,
            default_worker_model: None,
            default_worker_reasoning_effort: None,
            tasks_workspace_root: "/tmp".into(),
            repositories_root: String::new(),
            routing_rules: vec![],
            channels: vec![],
            channels_initialized: false,
            permission_groups: vec![],
        }
    }

    #[tokio::test]
    async fn upload_and_send_image_follows_wecom_aibot_chunk_protocol() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = Arc::new(Mutex::new(Vec::<Value>::new()));
        let recorded_srv = recorded.clone();

        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (mut write, mut read) = ws.split();
            let mut uploaded_chunks: Vec<(usize, Vec<u8>)> = Vec::new();
            let mut fail_chunk_0_once = true;

            while let Some(Ok(msg)) = read.next().await {
                let WsMsg::Text(txt) = msg else { continue };
                let frame: Value = serde_json::from_str(&txt).unwrap();
                recorded_srv.lock().unwrap().push(frame.clone());
                let cmd = frame.get("cmd").and_then(Value::as_str).unwrap_or("");
                let req_id = frame.pointer("/headers/req_id").and_then(Value::as_str).unwrap_or("");

                let reply = match cmd {
                    "aibot_subscribe" => json!({
                        "headers": { "req_id": req_id },
                        "errcode": 0,
                        "errmsg": "ok"
                    }),
                    "aibot_upload_media_init" => {
                        assert_eq!(frame.pointer("/body/type").and_then(Value::as_str), Some("image"));
                        uploaded_chunks.clear();
                        json!({
                            "headers": { "req_id": req_id },
                            "errcode": 0,
                            "errmsg": "ok",
                            "body": { "upload_id": "up_test_001" }
                        })
                    }
                    "aibot_upload_media_chunk" => {
                        let idx = frame.pointer("/body/chunk_index").and_then(Value::as_u64).unwrap() as usize;
                        let b64 = frame.pointer("/body/base64_data").and_then(Value::as_str).unwrap();
                        let raw = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
                        if idx == 0 && fail_chunk_0_once {
                            fail_chunk_0_once = false;
                            json!({
                                "headers": { "req_id": req_id },
                                "errcode": 846615,
                                "errmsg": "temporary chunk error"
                            })
                        } else {
                            uploaded_chunks.push((idx, raw));
                            json!({
                                "headers": { "req_id": req_id },
                                "errcode": 0,
                                "errmsg": "ok"
                            })
                        }
                    }
                    "aibot_upload_media_finish" => {
                        assert_eq!(uploaded_chunks.len(), 2);
                        json!({
                            "headers": { "req_id": req_id },
                            "errcode": 0,
                            "errmsg": "ok",
                            "body": { "media_id": "MEDIA_ID_999", "type": "image" }
                        })
                    }
                    "aibot_send_msg" => {
                        if frame.pointer("/body/chatid").and_then(Value::as_str) == Some("blocked_chat") {
                            json!({
                                "headers": { "req_id": req_id },
                                "errcode": 40001,
                                "errmsg": "unauthorized chat"
                            })
                        } else {
                            json!({
                                "headers": { "req_id": req_id },
                                "errcode": 0,
                                "errmsg": "ok"
                            })
                        }
                    }
                    _ => json!({ "headers": { "req_id": req_id }, "errcode": 0 }),
                };
                if write.send(WsMsg::Text(reply.to_string().into())).await.is_err() {
                    break;
                }
            }
        });

        let channel = WeComChannel::new_with_url(format!("ws://{addr}"));
        let cb: InboundCallback = Arc::new(|_| {});
        channel.start_bot(sample_bot(), cb).await.unwrap();

        for _ in 0..40 {
            if channel.is_online() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(channel.is_online());

        // >512KB 图片触发 2 个分片上传 + 第 0 片瞬时报错自动重试 + aibot_send_msg 发送 image 帧
        let mut payload = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
        payload.resize(UPLOAD_CHUNK_BYTES + 4096, 0xAB);
        let expected_md5 = md5_hex(&payload);

        let media_id = channel
            .send_image_message("mafty", "pixel_haro.png", &payload)
            .await
            .unwrap();
        assert_eq!(media_id, "MEDIA_ID_999");

        // 服务端返回非零 errcode 时必须如实报错，不伪造成功
        let err = channel
            .send_image_message("blocked_chat", "pixel_haro.png", &payload)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("40001"));

        let frames = recorded.lock().unwrap().clone();
        let init_frame = frames
            .iter()
            .find(|f| f.get("cmd").and_then(Value::as_str) == Some("aibot_upload_media_init"))
            .unwrap();
        assert_eq!(init_frame.pointer("/body/filename").and_then(Value::as_str), Some("pixel_haro.png"));
        assert_eq!(init_frame.pointer("/body/total_chunks").and_then(Value::as_u64), Some(2));
        assert_eq!(init_frame.pointer("/body/total_size").and_then(Value::as_u64), Some(payload.len() as u64));
        assert_eq!(init_frame.pointer("/body/md5").and_then(Value::as_str), Some(expected_md5.as_str()));

        let send_frame = frames
            .iter()
            .find(|f| {
                f.get("cmd").and_then(Value::as_str) == Some("aibot_send_msg")
                    && f.pointer("/body/chatid").and_then(Value::as_str) == Some("mafty")
            })
            .unwrap();
        assert_eq!(send_frame.pointer("/body/msgtype").and_then(Value::as_str), Some("image"));
        assert_eq!(
            send_frame.pointer("/body/image/media_id").and_then(Value::as_str),
            Some("MEDIA_ID_999")
        );

        channel.stop().await;
        srv.abort();
    }

    #[test]
    fn approval_frame_requires_direct_original_text() {
        let online = AtomicBool::new(true);
        let (tx, _rx) = mpsc::channel(32);
        let captured = Arc::new(Mutex::new(Vec::<InboundMessage>::new()));
        let copy = captured.clone();
        let cb: InboundCallback = Arc::new(move |msg| copy.lock().unwrap().push(msg));
        let frame = json!({"cmd":"aibot_msg_callback","headers":{"req_id":"wx"},
            "body":{"msgid":"1","msgtype":"text","chattype":"single","create_time":1700000000,
                "from":{"userid":"demo"},"text":{"content":"批准 #1"}}});
        for key in [
            "none",
            "quote",
            "forward_origin",
            "mixed",
            "reply_to_message",
        ] {
            let mut raw = frame.clone();
            if key != "none" {
                raw["body"][key] = json!({});
            }
            handle_frame(
                &raw.to_string(),
                &online,
                &tx,
                &Mutex::default(),
                &Mutex::default(),
                "bot",
                "测试",
                &cb,
            );
            let msg = captured.lock().unwrap().pop().unwrap();
            assert_eq!(msg.direct_sent_ms, (key == "none").then_some(1700000000000));
        }
    }

    #[test]
    fn handle_frame_keeps_sender_name_empty_when_channel_omits_display_name() {
        let online = AtomicBool::new(true);
        let (tx, _rx) = mpsc::channel(32);
        let pending_req_ids = Mutex::new(HashMap::new());
        let pending_acks = Mutex::new(HashMap::new());
        let captured = Arc::new(Mutex::new(Vec::<InboundMessage>::new()));
        let cap_ref = captured.clone();
        let cb: InboundCallback = Arc::new(move |msg| {
            cap_ref.lock().unwrap().push(msg);
        });

        let raw_no_name = json!({
            "cmd": "aibot_msg_callback",
            "headers": { "req_id": "req-1" },
            "body": {
                "msgid": "m1",
                "chattype": "single",
                "from": { "userid": "wo7Vv_DAAAloxVJ65PfgI_7IXo8wqlnA" },
                "text": { "content": "测试消息" }
            }
        })
        .to_string();
        handle_frame(
            &raw_no_name,
            &online,
            &tx,
            &pending_req_ids,
            &pending_acks,
            "bot-1",
            "哈罗",
            &cb,
        );

        let msgs = captured.lock().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].sender_name, "");
        assert_eq!(msgs[0].chat_display_name, None);
    }

    #[tokio::test]
    async fn concurrent_image_uploads_to_different_chats_do_not_block_each_other() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let slow_release = Arc::new(Notify::new());
        let slow_release_srv = slow_release.clone();
        let fast_done = Arc::new(AtomicBool::new(false));
        let fast_done_srv = fast_done.clone();

        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (write, mut read) = ws.split();
            let write = Arc::new(AsyncMutex::new(write));

            while let Some(Ok(msg)) = read.next().await {
                let WsMsg::Text(txt) = msg else { continue };
                let frame: Value = serde_json::from_str(&txt).unwrap();
                let cmd = frame.get("cmd").and_then(Value::as_str).unwrap_or("").to_string();
                let req_id = frame
                    .pointer("/headers/req_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();

                let write_ref = write.clone();
                let release_ref = slow_release_srv.clone();
                let fast_done_ref = fast_done_srv.clone();
                tokio::spawn(async move {
                    let reply = match cmd.as_str() {
                        "aibot_subscribe" => json!({ "headers": { "req_id": req_id }, "errcode": 0 }),
                        "aibot_upload_media_init" => {
                            let fname = frame.pointer("/body/filename").and_then(Value::as_str).unwrap_or("");
                            let uid = if fname == "slow.png" { "up_slow" } else { "up_fast" };
                            json!({
                                "headers": { "req_id": req_id },
                                "errcode": 0,
                                "body": { "upload_id": uid }
                            })
                        }
                        "aibot_upload_media_chunk" => {
                            let uid = frame.pointer("/body/upload_id").and_then(Value::as_str).unwrap_or("");
                            if uid == "up_slow" {
                                // 卡住 slow 群的分片上传，直到 fast 群整套发图全部完成并释放信号
                                release_ref.notified().await;
                            }
                            json!({ "headers": { "req_id": req_id }, "errcode": 0 })
                        }
                        "aibot_upload_media_finish" => {
                            let uid = frame.pointer("/body/upload_id").and_then(Value::as_str).unwrap_or("");
                            json!({
                                "headers": { "req_id": req_id },
                                "errcode": 0,
                                "body": { "media_id": format!("MEDIA_{uid}"), "type": "image" }
                            })
                        }
                        "aibot_send_msg" => {
                            let chat_id = frame.pointer("/body/chatid").and_then(Value::as_str).unwrap_or("");
                            if chat_id == "chat_fast" {
                                fast_done_ref.store(true, Ordering::SeqCst);
                                release_ref.notify_waiters();
                            }
                            json!({ "headers": { "req_id": req_id }, "errcode": 0 })
                        }
                        _ => json!({ "headers": { "req_id": req_id }, "errcode": 0 }),
                    };
                    let mut guard = write_ref.lock().await;
                    let _ = guard.send(WsMsg::Text(reply.to_string().into())).await;
                });
            }
        });

        let channel = Arc::new(WeComChannel::new_with_url(format!("ws://{addr}")));
        let cb: InboundCallback = Arc::new(|_| {});
        channel.start_bot(sample_bot(), cb).await.unwrap();
        for _ in 0..40 {
            if channel.is_online() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(channel.is_online());

        let mut payload = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
        payload.resize(512, 0xCC);
        let payload_arc = Arc::new(payload);

        let ch_slow = channel.clone();
        let p_slow = payload_arc.clone();
        let slow_task = tokio::spawn(async move {
            ch_slow
                .send_image_message("chat_slow", "slow.png", &p_slow)
                .await
        });

        tokio::time::sleep(Duration::from_millis(30)).await;
        let fast_res = channel
            .send_image_message("chat_fast", "fast.png", &payload_arc)
            .await
            .unwrap();
        assert_eq!(fast_res, "MEDIA_up_fast");
        assert!(fast_done.load(Ordering::SeqCst));

        let slow_res = tokio::time::timeout(Duration::from_secs(5), slow_task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(slow_res, "MEDIA_up_slow");

        channel.stop().await;
        srv.abort();
    }

    #[test]
    fn outbound_channel_is_bounded_and_timed_maps_evict_stale_entries() {
        let ch = WeComChannel::new();
        let (tx, _rx) = mpsc::channel(OUTBOUND_QUEUE_CAP);
        *ch.outbound_tx.lock().unwrap() = Some(tx);
        for _ in 0..OUTBOUND_QUEUE_CAP {
            assert!(ch.send_json(json!({ "ping": 1 })));
        }
        assert!(
            !ch.send_json(json!({ "overflow": true })),
            "bounded outbound queue must reject overload frames instead of growing unbounded"
        );

        let stale = Instant::now() - Duration::from_secs(3600);
        {
            let mut reqs = ch.pending_req_ids.lock().unwrap();
            reqs.insert("old:1".into(), ("r1".into(), stale));
            reqs.insert("fresh:1".into(), ("r2".into(), Instant::now()));
            prune_timed_map(&mut reqs, Instant::now(), PENDING_REQ_TTL, 1024, |_| true);
            assert!(!reqs.contains_key("old:1"));
            assert!(reqs.contains_key("fresh:1"));
        }
        {
            let mut locks = ch.upload_locks.lock().unwrap();
            locks.insert("old_chat".into(), (Arc::new(AsyncMutex::new(())), stale));
        }
        let _ = ch.chat_upload_lock("new_chat");
        let locks = ch.upload_locks.lock().unwrap();
        assert!(!locks.contains_key("old_chat"));
        assert!(locks.contains_key("new_chat"));
    }

    #[tokio::test]
    async fn send_reply_waits_for_full_queue_drain_and_preserves_stream_on_timeout() {
        let ch = Arc::new(WeComChannel::new());
        ch.online.store(true, Ordering::SeqCst);
        let (tx, mut rx) = mpsc::channel(2);
        *ch.outbound_tx.lock().unwrap() = Some(tx);
        ch.active_streams.lock().unwrap().insert(
            "dm:u1".into(),
            ActiveStream {
                req_id: "req-1".into(),
                stream_id: "stream-1".into(),
                updated_at: Instant::now(),
            },
        );
        // 塞满队列
        assert!(ch.send_json(json!({ "fill": 1 })));
        assert!(ch.send_json(json!({ "fill": 2 })));

        // 超时不丢弃 stream 句柄，保持完整以便后续重发收尾
        assert!(
            !ch.send_reply_with_wait("dm:u1", "u1", "终态答复", Duration::from_millis(30))
                .await
        );
        assert!(ch.active_streams.lock().unwrap().contains_key("dm:u1"));

        // 启动异步消费释放队列空位后，send_reply 成功投递 finish=true 并安全回收流句柄
        let drain = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let _ = rx.recv().await;
            let _ = rx.recv().await;
            rx.recv().await
        });
        assert!(
            ch.send_reply_with_wait("dm:u1", "u1", "终态答复", Duration::from_secs(1))
                .await
        );
        assert!(!ch.active_streams.lock().unwrap().contains_key("dm:u1"));
        let delivered = drain.await.unwrap().unwrap();
        let parsed: Value = serde_json::from_str(&delivered).unwrap();
        assert_eq!(parsed.pointer("/body/stream/finish"), Some(&Value::Bool(true)));
        assert_eq!(parsed.pointer("/body/stream/content"), Some(&json!("终态答复")));
    }
}
