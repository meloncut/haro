mod snapshot;
use snapshot::*;
mod media;
use media::*;
mod mcp;
use mcp::*;
mod knowledge;
use knowledge::*;
mod desktop;
use desktop::*;
mod tasks;
use tasks::*;
mod contacts;
use contacts::*;
mod messages;
use messages::*;
mod settings;
use settings::*;
mod bots;
use bots::*;
#[cfg(test)]
mod overseas_tests;
mod catalog;
mod context;
mod group_chat;
use anyhow::Result;
use axum::extract::{Query, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::Stream;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;
use tower_http::cors::CorsLayer;
use tower_http::services::ServeDir;
use tracing::info;
use uuid::Uuid;
use haro_channels::{ChannelManager, InboundCallback};
use haro_core::{
    AppSettings, ChatType, EventBus,
    MemoryStore, Session, Store,
};
use haro_harness::HarnessRegistry;
use haro_hub::{EvolutionEngine, Orchestrator, WorkerPool};

#[derive(Clone)]
pub struct AppState {
    inbound_order: InboundOrder,
    pub store: Arc<Store>,
    pub memory: Arc<MemoryStore>,
    pub registry: HarnessRegistry,
    pub channels: ChannelManager,
    pub workers: WorkerPool,
    pub evolution: EvolutionEngine,
    pub orchestrator: Orchestrator,
    pub bus: EventBus,
    pub local_access_token: Arc<String>,
    pub codex_owner_token: Arc<String>,
    pub mcp_bridge_token: Arc<String>,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub vault_root: Option<PathBuf>,
    pub hub_url: Arc<std::sync::RwLock<Option<String>>>,
    pub archive_sync: haro_hub::ArchiveSyncService,
    pub maintenance: haro_hub::SpaceGovernanceService,
}

type InboundTail = (Uuid, tokio::sync::oneshot::Receiver<()>);
type InboundOrder = Arc<std::sync::Mutex<HashMap<(Option<String>, String), InboundTail>>>;

impl AppState {
    pub fn bootstrap(data_dir: PathBuf) -> Result<Self> {
        let detected_vault = haro_core::VaultPaths::detect_from_data_dir(&data_dir).or_else(|| {
            haro_core::resolve_runtime_paths()
                .vault()
                .filter(|v| {
                    haro_core::vault::normalize_dir_path(&v.data_dir())
                        == haro_core::vault::normalize_dir_path(&data_dir)
                })
                .cloned()
        });
        let (cache_dir, vault_root) = if let Some(ref vault) = detected_vault {
            let _ = vault.ensure_layout();
            (vault.cache_dir(), Some(vault.root().to_path_buf()))
        } else {
            (data_dir.clone(), None)
        };
        let store = Arc::new(Store::open(&data_dir.join("state.db"))?);
        store.catalog_index_resources()?;
        let settings = store.load_settings();
        let skills_root = if let Some(ref vault) = detected_vault {
            PathBuf::from(settings.effective_skills_install_root_with_vault(Some(vault)))
        } else {
            PathBuf::from(AppSettings::expand_tilde_path(&settings.skills_install_root))
        };
        let memory = Arc::new(MemoryStore::new(data_dir.join("MEMORY.md"), skills_root));
        let _ = settings.sync_vault_config_snapshot(&data_dir);
        let bus = EventBus::new(1024);
        let local_access_token = Arc::new(Uuid::new_v4().to_string());
        let codex_owner_token = Arc::new(Uuid::new_v4().to_string());
        let mcp_bridge_token = Arc::new(Uuid::new_v4().to_string());
        let hub_url = Arc::new(std::sync::RwLock::new(Some(format!(
            "http://127.0.0.1:{}",
            settings.port
        ))));
        let registry = HarnessRegistry::with_access_token_and_shared_url(
            codex_owner_token.clone(),
            hub_url.clone(),
        );
        let channels = ChannelManager::new();
        let workers = WorkerPool::new(store.clone(), memory.clone(), registry.clone(), bus.clone());
        let evolution = EvolutionEngine::new(store.clone(), memory.clone(), bus.clone());
        let orchestrator = Orchestrator::new(
            store.clone(),
            memory.clone(),
            registry.clone(),
            channels.clone(),
            workers.clone(),
            evolution.clone(),
            bus.clone(),
        );

        let archive_sync = haro_hub::ArchiveSyncService::new(store.clone(), registry.clone(), workers.clone(), bus.clone());
        let maintenance = haro_hub::SpaceGovernanceService::new(
            store.clone(),
            workers.clone(),
            archive_sync.clone(),
            bus.clone(),
            data_dir.clone(),
        );
        Ok(Self {
            inbound_order: Default::default(),
            store,
            memory,
            registry,
            channels,
            workers,
            evolution,
            orchestrator,
            bus,
            local_access_token,
            codex_owner_token,
            mcp_bridge_token,
            data_dir,
            cache_dir,
            vault_root,
            hub_url,
            archive_sync,
            maintenance,
        })
    }

    pub fn inbound_callback(&self) -> InboundCallback {
        let orch = self.orchestrator.clone();
        let order = self.inbound_order.clone();
        Arc::new(move |msg| {
            let o = orch.clone();
            let source = o.inbound_source_channel(&msg);
            // Reserve order synchronously, before task scheduling or image downloads.
            let order = order.clone();
            let key = (msg.bot_id.clone(), format!("{}:{}", msg.chat_type.as_str(), msg.chat_id));
            let id = Uuid::new_v4();
            let (done, tail) = tokio::sync::oneshot::channel();
            let previous = order.lock().unwrap().insert(key.clone(), (id, tail));
            tokio::spawn(async move {
                if let Some((_, wait)) = previous {
                    let _ = wait.await;
                }
                // Check again after waiting for earlier downloads: a saved
                // card can change platform, credentials or be disabled meanwhile.
                if source == o.inbound_source_channel(&msg) {
                    o.ingest(msg, false).await;
                }
                let mut map = order.lock().unwrap();
                if map.get(&key).is_some_and(|entry| entry.0 == id) {
                    map.remove(&key);
                }
                let _ = done.send(());
            });
        })
    }

    pub async fn start_channels(&self) {
        self.archive_sync.start();
        self.maintenance.start();
        let archive_sync_probe = self.archive_sync.clone();
        tokio::spawn(async move {
            archive_sync_probe.auto_verify_adapters_if_unset().await;
        });

        // 启动时静默检查并刷新 Antigravity 宿主缓存的 haro-hub MCP 工具（避免原路径覆盖升级后仍驻留旧进程）
        let mcp_registry = self.registry.clone();
        let mcp_store = self.store.clone();
        tokio::spawn(async move {
            if let Ok(agy) = mcp_registry.get(haro_core::HarnessKind::Antigravity) {
                let sig = haro_core::mcp_schema::capability_signature();
                let required = haro_core::mcp_schema::required_tool_names();
                let force_refresh =
                    mcp_store.antigravity_refreshed_mcp_sig().as_deref() != Some(sig.as_str());
                if agy
                    .ensure_mcp_tools_fresh(&sig, &required, force_refresh)
                    .await
                    && force_refresh
                {
                    let _ = mcp_store.set_antigravity_refreshed_mcp_sig(&sig);
                }
            }
        });

        // 将耗时的 CLI 版本探测 (`codex --version` / `claude --version`) 移到后台初始化与低频刷新
        let probe_registry = self.registry.clone();
        let probe_bus = self.bus.clone();
        tokio::spawn(async move {
            let initial = probe_registry.probe_all().await;
            let mut last_snapshot = serde_json::to_string(&initial).unwrap_or_default();
            probe_bus.publish("harnesses_updated", &json!({ "harnesses": initial }));
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(600));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let refreshed = probe_registry.probe_all().await;
                let serialized = serde_json::to_string(&refreshed).unwrap_or_default();
                if serialized != last_snapshot {
                    last_snapshot = serialized;
                    probe_bus.publish("harnesses_updated", &json!({ "harnesses": refreshed }));
                }
            }
        });

        // 定期在阻塞线程池执行低侵入 WAL 回收，避免高负载下 WAL 无限膨胀
        let wal_store = self.store.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(300));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            ticker.tick().await;
            let mut ticks = 0usize;
            loop {
                ticker.tick().await;
                ticks += 1;
                let s = wal_store.clone();
                let force_truncate = ticks.is_multiple_of(6);
                let _ = tokio::task::spawn_blocking(move || {
                    if force_truncate {
                        let _ = s.checkpoint_wal_truncate();
                    } else {
                        let _ = s.checkpoint_wal_if_large(1024 * 1024);
                    }
                })
                .await;
            }
        });

        let settings = self.store.load_settings();
        self.channels
            .start_all(&settings, self.inbound_callback())
            .await;
        if !settings.channels.wecom.corp_id.trim().is_empty()
            && !settings.channels.wecom.corp_secret.trim().is_empty()
        {
            let orch = self.orchestrator.clone();
            tokio::spawn(async move {
                let _ = orch.sync_contacts_from_wecom(false).await;
            });
        }
    }
}

/// Builds an isolated MCP-only router (no desktop/admin endpoints) for the local Unix socket.
pub fn build_mcp_router(state: AppState) -> Router {
    Router::new()
        .route("/api/hub/find-epics", post(catalog::find))
        .route("/api/hub/get-epic-context", post(catalog::context))
        .route("/api/hub/spawn-task", post(hub_spawn_task))
        .route("/api/hub/subscribe-task", post(hub_subscribe_task))
        .route("/api/hub/steer-task", post(hub_steer_task))
        .route("/api/hub/cancel-task", post(hub_cancel_task))
        .route("/api/hub/resume-task", post(hub_resume_task))
        .route("/api/hub/add-bulletin", post(hub_add_bulletin))
        .route("/api/hub/request-approval", post(hub_request_approval))
        .route("/api/hub/search-history", post(hub_search_history))
        .route("/api/hub/record-lesson", post(hub_record_lesson))
        .route("/api/hub/propose-memory", post(context::hub_propose))
        .route("/api/hub/review-memory-candidate", post(context::hub_review))
        .route("/api/hub/list-groups", post(hub_list_groups))
        .route("/api/hub/send-group-message", post(hub_send_group_message))
        .route("/api/hub/send-image", post(hub_send_image))
        .route("/api/hub/set-contact-alias", post(hub_set_contact_alias))
        .layer(axum::Extension(catalog::McpSocketTransport(true)))
        .with_state(state)
}

pub fn build_router(state: AppState, ui_dir: Option<PathBuf>) -> Router {
    let mut router = Router::new()
        .merge(context::router(state.clone()))
        .merge(catalog::router(state.clone()))
        .route("/api/state", get(get_state))
        .route("/api/harnesses", get(get_harnesses))
        .route(
            "/api/settings",
            post(save_settings).route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                catalog::authorize,
            )),
        )
        .route("/api/preferences", post(save_preferences))
        .route(
            "/api/bots/save",
            post(save_bot).route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                catalog::authorize,
            )),
        )
        .route(
            "/api/bots/delete",
            post(delete_bot).route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                catalog::authorize,
            )),
        )
        .route("/api/bots/channel-windows", get(get_bot_channel_windows))
        .route("/api/channels/telegram/verify", post(verify_telegram_channel))
        .route("/api/channels/kook/verify", post(verify_kook_channel))
        .route("/api/channels/{kind}/verify", post(verify_socket_channel).route_layer(axum::middleware::from_fn_with_state(state.clone(), catalog::authorize)))
        .route("/api/channels/history", post(group_chat::pull_history).route_layer(axum::middleware::from_fn_with_state(state.clone(), catalog::authorize)))
        .route("/api/messages/attachment", get(get_message_attachment).route_layer(axum::middleware::from_fn_with_state(state.clone(), catalog::authorize)))
        .route("/api/events", get(stream_events))
        .route("/api/kill-switch", post(set_kill_switch))
        .route("/api/sessions", get(get_sessions_page))
        .route("/api/contacts", get(get_contacts_page))
        .route("/api/messages", get(get_messages))
        .route("/api/messages/calendar", get(get_messages_calendar))
        .route("/api/sessions/messages", get(get_session_messages))
        .route("/api/sessions/update", post(update_session))
        .route("/api/sessions/group-config", get(group_chat::get_config).post(group_chat::save_config)
            .route_layer(axum::middleware::from_fn_with_state(state.clone(),catalog::authorize)))
        .route("/api/channels/kook/history", post(group_chat::pull_history)
            .route_layer(axum::middleware::from_fn_with_state(state.clone(),catalog::authorize)))
        .route("/api/contacts/update", post(update_contact))
        .route("/api/contacts/sync", post(sync_contacts))
        .route("/api/messages/image", get(get_message_image))
        .route(
            "/api/chat/send",
            post(send_desktop_chat).route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                catalog::authorize,
            )),
        )
        .route("/api/tasks/cancel", post(cancel_task))
        .route(
            "/api/tasks/resume",
            post(resume_task).route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                catalog::authorize,
            )),
        )
        .route("/api/tasks/board-move", post(board_move_task))
        .route("/api/tasks/rename", post(rename_task))
        .route("/api/tasks/steer", post(steer_task))
        .route("/api/tasks/images", get(list_task_images))
        .route("/api/tasks/image", get(get_task_image))
        .route("/api/tasks/open-workspace", post(open_task_workspace))
        .route(
            "/api/system/pick-directory",
            post(pick_directory).route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                catalog::authorize,
            )),
        )
        .route(
            "/api/approvals/review",
            post(review_approval).route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                catalog::authorize,
            )),
        )
        .route(
            "/api/approvals/decide",
            post(decide_approval).route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                catalog::authorize,
            )),
        )
        .route("/api/skills/update", post(update_skill))
        .route("/api/skills/decide", post(decide_skill))
        .route("/api/skills/delete", post(delete_skill))
        .route("/api/memory/save", post(save_memory))
        .route("/api/bulletins/create", post(create_bulletin))
        .route("/api/bulletins/delete", post(delete_bulletin))
        .route("/api/simulator/send", post(send_simulator))
        // MCP (haro-hub) 工具回调路由
        .route("/api/hub/find-epics", post(catalog::find))
        .route("/api/hub/get-epic-context", post(catalog::context))
        .route("/api/hub/spawn-task", post(hub_spawn_task))
        .route("/api/hub/subscribe-task", post(hub_subscribe_task))
        .route("/api/hub/steer-task", post(hub_steer_task))
        .route("/api/hub/cancel-task", post(hub_cancel_task))
        .route("/api/hub/resume-task", post(hub_resume_task))
        .route("/api/hub/add-bulletin", post(hub_add_bulletin))
        .route("/api/hub/request-approval", post(hub_request_approval))
        .route("/api/hub/search-history", post(hub_search_history))
        .route("/api/hub/record-lesson", post(hub_record_lesson))
        .route("/api/hub/propose-memory", post(context::hub_propose))
        .route("/api/hub/review-memory-candidate", post(context::hub_review))
        .route("/api/hub/list-groups", post(hub_list_groups))
        .route("/api/hub/send-group-message", post(hub_send_group_message))
        .route("/api/hub/send-image", post(hub_send_image))
        .route("/api/hub/set-contact-alias", post(hub_set_contact_alias))
        .layer(CorsLayer::permissive())
        .with_state(state);

    if let Some(dir) = ui_dir
        && dir.is_dir()
    {
        router = router.fallback_service(ServeDir::new(dir));
    }
    router
}

#[cfg(unix)]
struct McpSocketGuard {
    path: PathBuf,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(unix)]
impl Drop for McpSocketGuard {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
fn spawn_mcp_unix_socket(state: &AppState) -> Option<McpSocketGuard> {
    use std::os::unix::fs::PermissionsExt;
    let sock_path = haro_core::effective_unix_socket_path(&state.cache_dir, "haro-mcp.sock");
    if sock_path.as_os_str().len() > 103 {
        tracing::debug!("MCP Unix socket path exceeds 103 bytes, skipping: {}", sock_path.display());
        return None;
    }
    if let Some(parent) = sock_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_file(&sock_path);
    let listener = match tokio::net::UnixListener::bind(&sock_path) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("绑定 MCP 本地 Unix Socket 失败 {}: {e}", sock_path.display());
            return None;
        }
    };
    if let Err(e) = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600)) {
        tracing::warn!("设置 MCP Unix Socket 权限失败 {}: {e}", sock_path.display());
        let _ = std::fs::remove_file(&sock_path);
        return None;
    }
    info!("本地 MCP Unix Socket 已监听 {}", sock_path.display());
    let router = build_mcp_router(state.clone());
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Some(McpSocketGuard { path: sock_path, task })
}

#[cfg(windows)]
struct McpWindowsBridgeGuard {
    path: PathBuf,
}

#[cfg(windows)]
impl Drop for McpWindowsBridgeGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(windows)]
fn write_mcp_windows_bridge(state: &AppState, base_url: &str) -> Option<McpWindowsBridgeGuard> {
    let bridge_path = state.cache_dir.join("haro-mcp-win.json");
    let payload = json!({
        "url": base_url,
        "token": state.mcp_bridge_token.as_str(),
        "pid": std::process::id(),
    });
    let raw = serde_json::to_vec_pretty(&payload).ok()?;
    if let Err(e) = haro_core::write_atomic_file(&bridge_path, &raw, true) {
        tracing::warn!("写入 Windows MCP 本地桥接凭证失败 {}: {e}", bridge_path.display());
        return None;
    }
    info!("Windows 本地 MCP 桥接通道已就绪 {}", bridge_path.display());
    Some(McpWindowsBridgeGuard { path: bridge_path })
}

pub async fn serve_local(state: AppState, port: u16, ui_dir: Option<PathBuf>) -> Result<()> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    serve_local_with_listener(state, listener, ui_dir).await
}

/// 使用预先绑定的本地 TCP 监听器启动 Axum 服务（用于桌面端先完成端口占位校验后再拉起通道与界面）。
pub async fn serve_local_with_listener(
    state: AppState,
    listener: tokio::net::TcpListener,
    ui_dir: Option<PathBuf>,
) -> Result<()> {
    let addr = listener.local_addr()?;
    let base_url = format!("http://{addr}");
    *state.hub_url.write().unwrap() = Some(base_url.clone());
    #[cfg(unix)]
    let _mcp_socket_guard = spawn_mcp_unix_socket(&state);
    #[cfg(windows)]
    let _mcp_win_guard = write_mcp_windows_bridge(&state, &base_url);
    let boot_settings = state.store.load_settings();
    state.orchestrator.recover_completion_notifications();
    let boot_report = state.workers.recover_interrupted_tasks_on_boot(
        boot_settings,
        haro_core::DEFAULT_MAX_BOOT_AUTO_RESUMES,
    );
    if !boot_report.auto_resumed.is_empty()
        || !boot_report.exhausted_failed.is_empty()
        || !boot_report.conflict_failed.is_empty()
        || boot_report.kill_switch_failed > 0
    {
        info!(
            auto_resumed = boot_report.auto_resumed.len(),
            exhausted_failed = boot_report.exhausted_failed.len(),
            conflict_failed = boot_report.conflict_failed.len(),
            kill_switch_failed = boot_report.kill_switch_failed,
            "服务启动自检完成：中断任务已按原会话自动续跑或安全收口"
        );
    }
    info!("本地数字员工中枢已监听 http://{addr}");
    axum::serve(listener, build_router(state, ui_dir)).await?;
    Ok(())
}

fn ok(data: Value) -> Json<Value> {
    Json(json!({ "status_code": 0, "status_msg": "ok", "data": data }))
}

fn err(code: u16, msg: impl Into<String>) -> Json<Value> {
    Json(json!({ "status_code": code, "status_msg": msg.into(), "data": {} }))
}

fn map_tool_result(res: Result<Value>) -> Json<Value> {
    match res {
        Ok(data) => ok(data),
        Err(e) => {
            let text = e.to_string();
            if let Some(msg) = text.strip_prefix("403:") {
                err(403, msg)
            } else if let Some(msg) = text.strip_prefix("404:") {
                err(404, msg)
            } else if let Some(msg) = text.strip_prefix("409:") {
                err(409, msg)
            } else if let Some(msg) = text.strip_prefix("400:") {
                err(400, msg)
            } else {
                err(400, text)
            }
        }
    }
}

/// 返回前端展示用的脱敏配置（不直接明文回传已保存的 Secret，仅标记是否已配置）。
async fn stream_events(
    State(st): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = st.bus.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|item| match item {
        Ok(ev) => serde_json::to_string(&ev)
            .ok()
            .map(|data| Ok(Event::default().data(data))),
        Err(BroadcastStreamRecvError::Lagged(dropped)) => {
            let notice = json!({
                "event_type": "sync_resync",
                "payload": { "dropped": dropped },
            });
            serde_json::to_string(&notice)
                .ok()
                .map(|data| Ok(Event::default().data(data)))
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

#[derive(Deserialize)]
struct KillSwitchReq {
    enabled: bool,
}

async fn set_kill_switch(
    State(st): State<AppState>,
    Json(req): Json<KillSwitchReq>,
) -> Json<Value> {
    let enabled = st.store.set_kill_switch(req.enabled).unwrap_or(req.enabled);
    if enabled {
        st.workers.cancel_all().await;
    }
    st.bus
        .publish("kill_switch_changed", &json!({ "enabled": enabled }));
    ok(json!({ "kill_switch": enabled }))
}

#[cfg(test)]
mod tests;
