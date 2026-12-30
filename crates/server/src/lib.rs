#[cfg(test)]
mod overseas_tests;
mod catalog;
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
use std::path::{Component, Path, PathBuf};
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
    approval_action_zh, clean_task_display_title, local_date_from_ms, local_tz_offset_minutes,
    resolve_session_display_name, resolve_source_display_name, resolve_user_display_name,
    task_status_zh, AppSettings, BotProfile, ChatType, Contact, EventBus, InboundMessage,
    MemoryStore, Message, ReplyMode, Session, Store, Task, TrustTier,
};
use haro_harness::HarnessRegistry;
use haro_hub::{collect_task_image_paths, EvolutionEngine, Orchestrator, WorkerPool};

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
        .route("/api/hub/list-groups", post(hub_list_groups))
        .route("/api/hub/send-group-message", post(hub_send_group_message))
        .route("/api/hub/send-image", post(hub_send_image))
        .route("/api/hub/set-contact-alias", post(hub_set_contact_alias))
        .layer(axum::Extension(catalog::McpSocketTransport(true)))
        .with_state(state)
}

pub fn build_router(state: AppState, ui_dir: Option<PathBuf>) -> Router {
    let mut router = Router::new()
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
fn masked_settings(mut settings: AppSettings) -> Value {
    settings.normalize_bots_preserving_empty();
    let primary_bot = settings.primary_bot_profile();
    let effective_workspace_root = settings.effective_workspace_root(Some(&primary_bot));
    let default_workspace_root = settings.default_workspace_root();
    let effective_orchestrator_workspace =
        settings.effective_orchestrator_workspace(Some(&primary_bot));
    let effective_tasks_workspace_root =
        settings.effective_tasks_workspace_root(Some(&primary_bot));
    let effective_repositories_root = settings
        .effective_repositories_root(Some(&primary_bot))
        .unwrap_or_default();
    let default_repositories_root = settings
        .default_repositories_root()
        .unwrap_or_default();
    let dev_skills_repositories_root = AppSettings::default_dev_skills_config_path()
        .as_deref()
        .and_then(AppSettings::read_dev_skills_repositories_root)
        .unwrap_or_default();
    let effective_personas_dir = settings.effective_personas_dir(Some(&primary_bot));
    let effective_skills_root = settings.effective_skills_install_root();
    let runtime_paths = haro_core::resolve_runtime_paths();
    let runtime_vault = runtime_paths.vault().cloned();
    let ws_vault = haro_core::VaultPaths::from_root(&effective_workspace_root);
    let home_dir = haro_core::host_home_dir_string();
    let wecom_has_secret = !settings.channels.wecom.secret.is_empty();
    let wecom_has_corp_secret = !settings.channels.wecom.corp_secret.is_empty();
    let telegram_has_secret = !settings.channels.telegram.bot_token.is_empty();
    let kook_has_secret = !settings.channels.kook.bot_token.is_empty();
    let feishu_has_secret = !settings.channels.feishu.app_secret.is_empty();
    let dingtalk_has_secret = !settings.channels.dingtalk.client_secret.is_empty();
    settings.channels.wecom.secret.clear();
    settings.channels.wecom.corp_secret.clear();
    settings.channels.telegram.bot_token.clear();
    settings.channels.telegram.proxy_url =
        haro_core::redact_proxy_credentials(&settings.channels.telegram.proxy_url);
    settings.channels.kook.bot_token.clear();
    settings.channels.feishu.app_secret.clear();
    settings.channels.dingtalk.client_secret.clear();

    let bot_secret_flags: serde_json::Map<String, Value> = settings
        .bots
        .iter()
        .map(|b| (b.id.clone(), Value::Bool(!b.secret.is_empty())))
        .collect();
    let mut channel_secret_flags = serde_json::Map::new();
    let mut channel_secret_masks = serde_json::Map::new();
    for bot in &mut settings.bots {
        bot.secret.clear();
        if bot.channel == haro_core::ChannelKind::Slack { bot.app_id.clear(); }
        for ch in &mut bot.channels {
            let key = haro_channels::channel_runtime_key(&bot.id, &ch.id);
            let has_secret = !ch.secret.is_empty();
            channel_secret_flags.insert(key.clone(), Value::Bool(has_secret));
            if has_secret {
                channel_secret_masks.insert(
                    key,
                    Value::String(haro_core::mask_secret_token(&ch.secret)),
                );
            }
            ch.secret.clear();
            if ch.channel == haro_core::ChannelKind::Slack { ch.app_id.clear(); }
            ch.proxy_url = haro_core::redact_proxy_credentials(&ch.proxy_url);
        }
    }

    let mut val = serde_json::to_value(settings).unwrap_or_default();
    val["secret_flags"] = json!({
        "wecom": wecom_has_secret,
        "wecom_corp": wecom_has_corp_secret,
        "telegram": telegram_has_secret,
        "kook": kook_has_secret,
        "feishu": feishu_has_secret,
        "dingtalk": dingtalk_has_secret,
    });
    val["bot_secret_flags"] = Value::Object(bot_secret_flags);
    val["channel_secret_flags"] = Value::Object(channel_secret_flags);
    val["channel_secret_masks"] = Value::Object(channel_secret_masks);
    val["effective_workspace_root"] = json!(effective_workspace_root);
    val["default_workspace_root"] = json!(default_workspace_root);
    val["effective_orchestrator_workspace"] = json!(effective_orchestrator_workspace);
    val["effective_tasks_workspace_root"] = json!(effective_tasks_workspace_root);
    val["effective_repositories_root"] = json!(effective_repositories_root);
    val["default_repositories_root"] = json!(default_repositories_root);
    val["dev_skills_repositories_root"] = json!(dev_skills_repositories_root);
    val["effective_personas_dir"] = json!(effective_personas_dir);
    val["effective_skills_root"] = json!(effective_skills_root);
    val["vault_active"] = json!(runtime_vault.is_some());
    val["vault_root"] = json!(
        runtime_vault
            .as_ref()
            .map(|v| v.root().to_string_lossy().to_string())
            .unwrap_or_default()
    );
    val["effective_data_dir"] = json!(runtime_paths.data_dir().to_string_lossy());
    val["effective_cache_dir"] = json!(runtime_paths.cache_dir().to_string_lossy());
    val["effective_ssh_dir"] = json!(
        runtime_vault
            .as_ref()
            .map(|v| v.ssh_dir().to_string_lossy().to_string())
            .unwrap_or_else(|| ws_vault.ssh_dir().to_string_lossy().to_string())
    );
    val["home_dir"] = json!(home_dir);
    val
}

async fn save_bot(State(st): State<AppState>, Json(mut bot): Json<BotProfile>) -> Json<Value> {
    if let Err(e) = bot.sanitize_models_and_efforts() {
        return err(400, e.to_string());
    }
    let mut settings = st.store.load_settings();
    settings.normalize_bots_preserving_empty();

    if bot.id.trim().is_empty() {
        bot.id = if settings.bots.is_empty() { "bot-haro-main".into() } else { format!("bot-{}", &Uuid::new_v4().simple().to_string()[..8]) };
    }
    if bot.name.trim().is_empty() {
        bot.name = "未命名机器人".into();
    }
    bot.owner_user_ids = haro_core::normalize_owner_user_ids(&bot.owner_user_ids);

    // 保留已有渠道未重新填写的密钥（兼容旧顶层 secret 与新版 channels[*].secret；显式零渠道纯本地机器人绝不回填旧密钥）
    if let Some(existing) = settings.bots.iter().find(|b| b.id == bot.id) {
        let legacy_single_channel_payload =
            bot.channels.is_empty() && !bot.channels_initialized && !bot.app_id.trim().is_empty();
        if legacy_single_channel_payload && bot.secret.trim().is_empty() {
            bot.secret = existing.secret.clone();
        }
        for ch in &mut bot.channels {
            let old_ch = existing.channels.iter().find(|c| c.id == ch.id && c.channel == ch.channel);
            if ch.channel == haro_core::ChannelKind::Slack && ch.app_id.trim().is_empty() {
                if let Some(prev) = old_ch.filter(|c|c.channel == ch.channel) {ch.app_id=prev.app_id.clone();}
            }
            let token_unchanged = ch.secret.trim().is_empty();
            if token_unchanged {
                if let Some(prev_ch) = old_ch {
                    ch.secret = prev_ch.secret.clone();
                } else if ch.id == haro_core::PRIMARY_CHANNEL_ID && existing.channel == ch.channel {
                    ch.secret = existing.secret.clone();
                }
            }
            if ch.bot_username.trim().is_empty()
                && token_unchanged
                && let Some(prev_ch) = old_ch
            {
                ch.bot_username = prev_ch.bot_username.clone();
            }
            if let Some(prev_ch) = old_ch
                && !prev_ch.proxy_url.is_empty()
                && ch.proxy_url.trim() == haro_core::redact_proxy_credentials(&prev_ch.proxy_url)
            {
                ch.proxy_url = prev_ch.proxy_url.clone();
            }
        }
    }

    if let Err(e) = bot.validate_and_normalize_channels_and_permissions() {
        return err(400, e.to_string());
    }

    let mut creds_changed = true;
    let mut removed_channel_ids: Vec<String> = Vec::new();
    if let Some(existing) = settings.bots.iter_mut().find(|b| b.id == bot.id) {
        let new_ids: std::collections::HashSet<&str> =
            bot.channels.iter().map(|c| c.id.as_str()).collect();
        removed_channel_ids = existing
            .channels
            .iter()
            .filter(|c| !new_ids.contains(c.id.as_str()))
            .map(|c| c.id.clone())
            .collect();
        let old_conn_sig: Vec<(String, haro_core::ChannelKind, bool, String, String, String)> =
            existing
                .channels
                .iter()
                .map(|c| {
                    (
                        c.id.clone(),
                        c.channel,
                        c.enabled,
                        c.app_id.clone(),
                        c.secret.clone(),
                        c.proxy_url.clone(),
                    )
                })
                .collect();
        let new_conn_sig: Vec<(String, haro_core::ChannelKind, bool, String, String, String)> =
            bot.channels
                .iter()
                .map(|c| {
                    (
                        c.id.clone(),
                        c.channel,
                        c.enabled,
                        c.app_id.clone(),
                        c.secret.clone(),
                        c.proxy_url.clone(),
                    )
                })
                .collect();
        creds_changed = old_conn_sig != new_conn_sig;
        *existing = bot.clone();
    } else {
        settings.bots.push(bot.clone());
    }

    settings.sync_runtime_from_primary_bot();
    if let Err(e) = st.store.save_settings(&settings) {
        return err(500, format!("保存机器人配置失败: {e}"));
    }
    let _ = settings.sync_vault_config_snapshot(&st.data_dir);
    let _ = st.store.refresh_owner_names(&settings);

    // 将本机器人全部真实聊天窗口（含显式配置与走渠道默认组的存量会话）的权限级别与回复方式同步回 chat_sessions
    let mut synced_keys: std::collections::HashSet<String> = std::collections::HashSet::new();
    for ch in &bot.channels {
        for wc in &ch.window_configs {
            if !synced_keys.insert(wc.session_key.clone()) {
                continue;
            }
            if let Some(existing_sess) = st.store.get_session(&wc.session_key) {
                let eff = bot.resolve_effective_permission(
                    Some(&ch.id),
                    &existing_sess.session_key,
                    existing_sess.chat_type,
                    if existing_sess.chat_type == ChatType::Dm {
                        Some(existing_sess.chat_id.as_str())
                    } else {
                        None
                    },
                    existing_sess.trust_tier,
                );
                let target_reply = wc.reply_mode.unwrap_or(match existing_sess.chat_type {
                    ChatType::Group => ReplyMode::MentionOnly,
                    ChatType::Dm => ReplyMode::Auto,
                });
                let tier_changed = existing_sess.trust_tier != eff.trust_tier;
                let reply_changed = existing_sess.reply_mode != target_reply;
                if (tier_changed || reply_changed)
                    && let Some(updated_sess) = st.store.update_session(
                        &existing_sess.session_key,
                        tier_changed.then_some(eff.trust_tier),
                        reply_changed.then_some(target_reply),
                        None,
                    )
                {
                    st.bus.publish("session_updated", &updated_sess);
                }
            }
        }
    }
    let is_primary = settings.primary_bot_id() == bot.id;
    for ch in &bot.channels {
        let real_sessions = st
            .store
            .list_real_sessions_for_bot(&bot.id, is_primary, ch.channel.as_str());
        for existing_sess in real_sessions {
            if !synced_keys.insert(existing_sess.session_key.clone()) {
                continue;
            }
            let eff = bot.resolve_effective_permission(
                Some(&ch.id),
                &existing_sess.session_key,
                existing_sess.chat_type,
                if existing_sess.chat_type == ChatType::Dm {
                    Some(existing_sess.chat_id.as_str())
                } else {
                    None
                },
                existing_sess.trust_tier,
            );
            if existing_sess.trust_tier != eff.trust_tier
                && let Some(updated_sess) = st.store.update_session(
                    &existing_sess.session_key,
                    Some(eff.trust_tier),
                    None,
                    None,
                )
            {
                st.bus.publish("session_updated", &updated_sess);
            }
        }
    }

    if !removed_channel_ids.is_empty() {
        st.orchestrator
            .prune_removed_channel_routes(&removed_channel_ids);
    }
    if creds_changed {
        st.channels.reload_bot(&bot, st.inbound_callback()).await;
    }

    st.bus.publish("settings_updated", &json!({ "bot_id": bot.id }));
    ok(json!({
        "bot_id": bot.id,
        "settings": masked_settings(settings.clone()),
        "channels": st.channels.list_status(&settings),
        "bot_online_flags": st.channels.bot_online_map(&settings),
        "channel_online_flags": st.channels.channel_online_map(&settings),
        "channel_runtime_status": st.channels.channel_runtime_map(&settings),
    }))
}

#[derive(Deserialize)]
struct TelegramVerifyReq {
    #[serde(default)]
    bot_id: Option<String>,
    #[serde(default)]
    channel_id: Option<String>,
    #[serde(default)]
    bot_token: Option<String>,
    #[serde(default)]
    proxy_url: Option<String>,
}

async fn verify_telegram_channel(
    State(st): State<AppState>,
    Json(req): Json<TelegramVerifyReq>,
) -> Json<Value> {
    let mut settings = st.store.load_settings();
    settings.normalize_bots_preserving_empty();

    let saved_ch = req.bot_id.as_deref().and_then(|bid| {
        let clean_bid = bid.trim();
        let clean_cid = req.channel_id.as_deref().map(str::trim).unwrap_or("");
        settings.bots.iter().find(|b| b.id == clean_bid).and_then(|b| {
            b.channels
                .iter()
                .find(|c| !clean_cid.is_empty() && c.id == clean_cid)
        })
    });

    let token = req
        .bot_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| saved_ch.map(|c| c.secret.trim().to_string()).filter(|s| !s.is_empty()))
        .unwrap_or_default();

    if token.is_empty() {
        return err(400, "请先填写 Telegram Bot Token");
    }

    let raw_proxy = match req.proxy_url.as_deref() {
        Some(p) => {
            if let Some(prev_ch) = saved_ch
                && !prev_ch.proxy_url.is_empty()
                && p.trim() == haro_core::redact_proxy_credentials(&prev_ch.proxy_url)
            {
                prev_ch.proxy_url.clone()
            } else {
                p.to_string()
            }
        }
        None => saved_ch.map(|c| c.proxy_url.clone()).unwrap_or_default(),
    };
    let clean_proxy = match haro_core::validate_proxy_url_format(&raw_proxy) {
        Ok(p) => p,
        Err(e) => return err(400, e.to_string()),
    };

    let identity = match haro_channels::verify_telegram_bot_token(&token, &clean_proxy, None).await {
        Ok(id) => id,
        Err(e) => return err(400, e.to_string()),
    };

    // 仅当校验对象使用已保存 Token（未输入未保存的新 Token）时，才回填并持久化 bot_username，避免只读测试产生脏写副作用
    let req_tok_clean = req.bot_token.as_deref().map(str::trim).unwrap_or("");
    if let (Some(bid), Some(cid), Some(uname)) = (
        req.bot_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        req.channel_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        identity.username.as_deref(),
    ) && let Some(bot_mut) = settings.bots.iter_mut().find(|b| b.id == bid)
        && let Some(ch_mut) = bot_mut.channels.iter_mut().find(|c| c.id == cid)
        && ch_mut.channel == haro_core::ChannelKind::Telegram
        && (req_tok_clean.is_empty() || req_tok_clean == ch_mut.secret.trim())
        && ch_mut.bot_username != uname
    {
        ch_mut.bot_username = uname.to_string();
        let _ = st.store.save_settings(&settings);
        let _ = settings.sync_vault_config_snapshot(&st.data_dir);
    }

    ok(json!({
        "ok": true,
        "telegram_bot_id": identity.id,
        "first_name": identity.first_name,
        "username": identity.username,
        "masked_token": haro_core::mask_secret_token(&token),
    }))
}

#[derive(Deserialize)]
struct KookVerifyReq {
    #[serde(default)]
    bot_id: Option<String>,
    #[serde(default)]
    channel_id: Option<String>,
    #[serde(default)]
    bot_token: Option<String>,
}

#[derive(Deserialize)]
struct SocketVerifyReq {
    #[serde(default)] bot_id: String,
    #[serde(default)] channel_id: String,
    #[serde(default)] bot_token: String,
    #[serde(default)] app_token: String,
    #[serde(default)] proxy_url: String,
}
async fn verify_socket_channel(State(st): State<AppState>, axum::extract::Path(kind): axum::extract::Path<String>, Json(req): Json<SocketVerifyReq>) -> Json<Value> {
    let expected = match kind.as_str() {"discord"=>haro_core::ChannelKind::Discord,"slack"=>haro_core::ChannelKind::Slack,_=>return err(400,"不支持该渠道 / Unsupported channel")};
    let settings=st.store.load_settings();
    let saved=settings.bots.iter().find(|b|b.id==req.bot_id).and_then(|b|b.channels.iter().find(|c|c.id==req.channel_id&&c.channel==expected));
    let token=if req.bot_token.trim().is_empty(){saved.map(|c|c.secret.as_str()).unwrap_or("")}else{req.bot_token.trim()};
    let app=if req.app_token.trim().is_empty(){saved.map(|c|c.app_id.as_str()).unwrap_or("")}else{req.app_token.trim()};
    let proxy=if let Some(c)=saved.filter(|c|req.proxy_url==haro_core::redact_proxy_credentials(&c.proxy_url)){c.proxy_url.as_str()}else{req.proxy_url.as_str()};
    if token.is_empty(){return err(400,"请先填写 Bot Token / Bot Token is required");}
    let result=if expected==haro_core::ChannelKind::Discord{haro_channels::discord::verify(token,proxy).await}else{haro_channels::slack::verify(token,app,proxy).await};
    match result {Ok(identity)=>ok(identity),Err(e)=>err(400,e.to_string())}
}

async fn get_message_attachment(State(st): State<AppState>, Query(q): Query<MessageImageQuery>) -> axum::response::Response {
    use axum::{http::{StatusCode, header}, response::IntoResponse};
    let Some(msg)=st.store.get_message_by_uid(q.msg_uid.trim())else{return StatusCode::NOT_FOUND.into_response();};
    let Some(file)=msg.media_meta.as_ref().and_then(|m|m["files"].as_array()).and_then(|a|a.get(q.index.unwrap_or(0)))else{return StatusCode::NOT_FOUND.into_response();};
    let Some(path)=file["path"].as_str().map(std::path::PathBuf::from)else{return StatusCode::NOT_FOUND.into_response();};
    if !haro_channels::incoming::is_managed_attachment_path(&path,&st.data_dir){return StatusCode::FORBIDDEN.into_response();}
    let Ok(meta)=tokio::fs::metadata(&path).await else{return StatusCode::NOT_FOUND.into_response();};
    if !meta.is_file()||meta.len()>20<<20{return StatusCode::PAYLOAD_TOO_LARGE.into_response();}
    match tokio::fs::read(path).await {
        Ok(bytes)=> ([(header::CONTENT_TYPE,"application/octet-stream"),(header::CONTENT_DISPOSITION,"attachment"),(header::X_CONTENT_TYPE_OPTIONS,"nosniff"),(header::CACHE_CONTROL,"private, no-store")],bytes).into_response(),
        Err(_)=>StatusCode::NOT_FOUND.into_response(),
    }
}

async fn verify_kook_channel(
    State(st): State<AppState>,
    Json(req): Json<KookVerifyReq>,
) -> Json<Value> {
    let mut settings = st.store.load_settings();
    settings.normalize_bots_preserving_empty();

    let saved_ch = req.bot_id.as_deref().and_then(|bid| {
        let clean_bid = bid.trim();
        let clean_cid = req.channel_id.as_deref().map(str::trim).unwrap_or("");
        settings.bots.iter().find(|b| b.id == clean_bid).and_then(|b| {
            b.channels
                .iter()
                .find(|c| !clean_cid.is_empty() && c.id == clean_cid)
        })
    });

    let token = req
        .bot_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| saved_ch.map(|c| c.secret.trim().to_string()).filter(|s| !s.is_empty()))
        .unwrap_or_default();

    if token.is_empty() {
        return err(400, "请先填写 KOOK Bot Token");
    }

    let identity = match haro_channels::verify_kook_bot_token(&token, None).await {
        Ok(id) => id,
        Err(e) => return err(400, e.to_string()),
    };

    let display_tag = identity.display_tag();
    let req_tok_clean = req.bot_token.as_deref().map(str::trim).unwrap_or("");
    if let (Some(bid), Some(cid)) = (
        req.bot_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        req.channel_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) && let Some(bot_mut) = settings.bots.iter_mut().find(|b| b.id == bid)
        && let Some(ch_mut) = bot_mut.channels.iter_mut().find(|c| c.id == cid)
        && ch_mut.channel == haro_core::ChannelKind::Kook
        && (req_tok_clean.is_empty() || req_tok_clean == ch_mut.secret.trim())
        && ch_mut.bot_username != display_tag
    {
        ch_mut.bot_username = display_tag.clone();
        let _ = st.store.save_settings(&settings);
        let _ = settings.sync_vault_config_snapshot(&st.data_dir);
    }

    ok(json!({
        "ok": true,
        "kook_bot_id": identity.id,
        "username": identity.username,
        "identify_num": identity.identify_num,
        "display_tag": display_tag,
        "masked_token": haro_core::mask_secret_token(&token),
    }))
}

#[derive(Deserialize)]
struct BotChannelWindowsQuery {
    bot_id: String,
    #[serde(default)]
    channel_id: Option<String>,
}

async fn get_bot_channel_windows(
    State(st): State<AppState>,
    Query(q): Query<BotChannelWindowsQuery>,
) -> Json<Value> {
    let settings = st.store.load_settings();
    let Some(bot) = settings.bots.iter().find(|b| b.id == q.bot_id.trim()) else {
        return err(404, "未找到目标机器人配置");
    };
    let Some(ch) = bot.find_channel(q.channel_id.as_deref()) else {
        return ok(json!({
            "bot_id": bot.id,
            "channel_id": Value::Null,
            "channel_kind": Value::Null,
            "bot_username": Value::Null,
            "runtime_status": Value::Null,
            "default_permission_group_id": Value::Null,
            "windows": [],
        }));
    };
    let is_primary_bot = settings.is_primary_bot_id(&bot.id);
    let real_sessions =
        st.store
            .list_real_sessions_for_bot(&bot.id, is_primary_bot, ch.channel.as_str());
    let contacts = st.store.contacts_map();

    let mut seen = std::collections::HashSet::new();
    let mut rows: Vec<Value> = Vec::new();
    for s in real_sessions {
        seen.insert(s.session_key.clone());
        let wc = ch.window_configs.iter().find(|w| w.session_key == s.session_key);
        let eff = bot.resolve_effective_permission(
            Some(&ch.id),
            &s.session_key,
            s.chat_type,
            if s.chat_type == ChatType::Dm {
                Some(s.chat_id.as_str())
            } else {
                None
            },
            s.trust_tier,
        );
        let display_name = resolve_session_display_name(&s, contacts.get(&s.chat_id), &settings);
        let explicit_gid = wc.and_then(|w| w.permission_group_id.clone());
        let reply_mode = wc.and_then(|w| w.reply_mode).unwrap_or(s.reply_mode);
        rows.push(json!({
            "session_key": s.session_key,
            "chat_type": s.chat_type.as_str(),
            "chat_id": s.chat_id,
            "display_name": display_name,
            "updated_at": s.updated_at,
            "has_history": true,
            "reply_mode": reply_mode.as_str(),
            "explicit_reply_mode": wc.and_then(|w| w.reply_mode).map(|r| r.as_str()),
            "permission_group_id": explicit_gid,
            "effective_permission_group_id": eff.group_id,
            "effective_permission_group_name": eff.group_name,
            "is_default_group": explicit_gid.is_none(),
            "is_super_admin": eff.is_super_admin,
        }));
    }

    // 合并仅在渠道 window_configs 中预配置但尚未发过消息的账号/群窗口
    for wc in &ch.window_configs {
        if seen.contains(&wc.session_key) {
            continue;
        }
        let (chat_type, chat_id) = if let Some(uid) = wc.session_key.strip_prefix("dm:") {
            (ChatType::Dm, uid.trim().to_string())
        } else if let Some(gid) = wc.session_key.strip_prefix("group:") {
            (ChatType::Group, gid.trim().to_string())
        } else {
            continue;
        };
        if chat_id.is_empty() || chat_id.starts_with("sim_") {
            continue;
        }
        let eff = bot.resolve_effective_permission(
            Some(&ch.id),
            &wc.session_key,
            chat_type,
            (chat_type == ChatType::Dm).then_some(chat_id.as_str()),
            TrustTier::External,
        );
        let display_name = if chat_type == ChatType::Dm {
            resolve_user_display_name(&chat_id, None, contacts.get(&chat_id), None, &settings)
        } else if let Some(c) = contacts.get(&chat_id)
            && !c.display_name.trim().is_empty()
        {
            c.display_name.trim().to_string()
        } else {
            haro_core::friendly_masked_group_label(&chat_id, eff.trust_tier)
        };
        let default_reply = match chat_type {
            ChatType::Group => ReplyMode::MentionOnly,
            ChatType::Dm => ReplyMode::Auto,
        };
        let reply_mode = wc.reply_mode.unwrap_or(default_reply);
        rows.push(json!({
            "session_key": wc.session_key,
            "chat_type": chat_type.as_str(),
            "chat_id": chat_id,
            "display_name": display_name,
            "updated_at": 0,
            "has_history": false,
            "reply_mode": reply_mode.as_str(),
            "explicit_reply_mode": wc.reply_mode.map(|r| r.as_str()),
            "permission_group_id": wc.permission_group_id,
            "effective_permission_group_id": eff.group_id,
            "effective_permission_group_name": eff.group_name,
            "is_default_group": wc.permission_group_id.is_none(),
            "is_super_admin": eff.is_super_admin,
        }));
    }

    let runtime_status = st
        .channels
        .channel_runtime_map(&settings)
        .remove(&haro_channels::channel_runtime_key(&bot.id, &ch.id))
        .unwrap_or_default();
    ok(json!({
        "bot_id": bot.id,
        "channel_id": ch.id,
        "channel_kind": ch.channel.as_str(),
        "bot_username": runtime_status.bot_username.clone().or_else(|| (!ch.bot_username.is_empty()).then(|| ch.bot_username.clone())),
        "runtime_status": runtime_status,
        "default_permission_group_id": ch.default_permission_group_id,
        "windows": rows,
    }))
}

#[derive(Deserialize)]
struct BotDeleteReq {
    id: String,
}

async fn delete_bot(State(st): State<AppState>, Json(req): Json<BotDeleteReq>) -> Json<Value> {
    let mut settings = st.store.load_settings();
    settings.normalize_bots_preserving_empty();
    if settings.bots.len() <= 1 {
        return err(400, "至少需要保留一个机器人配置");
    }
    let before = settings.bots.len();
    settings.bots.retain(|b| b.id != req.id);
    if settings.bots.len() == before {
        return err(404, "未找到该机器人配置");
    }
    settings.sync_runtime_from_primary_bot();
    if let Err(e) = st.store.save_settings(&settings) {
        return err(500, format!("删除机器人配置失败: {e}"));
    }
    let _ = settings.sync_vault_config_snapshot(&st.data_dir);
    let _ = st.store.refresh_owner_names(&settings);
    st.channels.stop_bot(&req.id).await;
    st.bus.publish("settings_updated", &json!({ "deleted_bot": req.id }));
    ok(json!({
        "deleted": true,
        "settings": masked_settings(settings.clone()),
        "channels": st.channels.list_status(&settings),
        "bot_online_flags": st.channels.bot_online_map(&settings),
        "channel_online_flags": st.channels.channel_online_map(&settings),
        "channel_runtime_status": st.channels.channel_runtime_map(&settings),
    }))
}

fn enrich_session_json(
    s: &Session,
    contact: Option<&Contact>,
    settings: &AppSettings,
) -> Value {
    let mut v = serde_json::to_value(s).unwrap_or_default();
    let resolved = resolve_session_display_name(s, contact, settings);
    v["resolved_display_name"] = Value::String(resolved);
    v["trust_tier_label"] = Value::String(s.trust_tier.zh_label().into());
    v["reply_mode_label"] = Value::String(s.reply_mode.zh_label().into());
    v["chat_type_label"] = Value::String(s.chat_type.zh_label().into());
    v["contact_source"] = Value::String(contact.map(|c| c.source.clone()).unwrap_or_default());
    v["contact_real_name"] = Value::String(contact.map(|c| c.real_name.clone()).unwrap_or_default());
    v["contact_note"] = Value::String(contact.map(|c| c.note.clone()).unwrap_or_default());
    v
}

fn enrich_message_json(
    m: &Message,
    sessions_map: &HashMap<String, Session>,
    contacts_map: &HashMap<String, Contact>,
    settings: &AppSettings,
) -> Value {
    enrich_message_json_with_tz(m, sessions_map, contacts_map, settings, local_tz_offset_minutes())
}

fn enrich_message_json_with_tz(
    m: &Message,
    sessions_map: &HashMap<String, Session>,
    contacts_map: &HashMap<String, Contact>,
    settings: &AppSettings,
    tz_offset_minutes: i32,
) -> Value {
    let mut v = serde_json::to_value(m).unwrap_or_default();
    let sender_contact = contacts_map.get(&m.sender_id);
    let session_contact = contacts_map.get(&m.chat_id);
    let bot_display = settings.bot_display_name(&m.bot_id);
    let sender_display = if m.direction == "out" {
        bot_display.clone()
    } else {
        resolve_user_display_name(
            &m.sender_id,
            Some(&m.sender_name),
            sender_contact,
            sessions_map.get(&m.session_key),
            settings,
        )
    };
    let session_display = resolve_source_display_name(
        &m.session_key,
        sessions_map,
        contacts_map,
        settings,
    );
    v["bot_display_name"] = Value::String(bot_display);
    if let Some(day) = local_date_from_ms(m.created_at, tz_offset_minutes) {
        v["local_date"] = Value::String(day);
    }
    v["sender_display_name"] = Value::String(sender_display);
    v["session_display_name"] = Value::String(session_display);
    v["sender_contact_id"] = Value::String(m.sender_id.clone());
    v["session_contact_id"] = Value::String(m.chat_id.clone());
    v["sender_contact_source"] = Value::String(sender_contact.map(|c| c.source.clone()).unwrap_or_default());
    v["sender_contact_note"] = Value::String(sender_contact.map(|c| c.note.clone()).unwrap_or_default());
    v["session_contact_source"] = Value::String(session_contact.map(|c| c.source.clone()).unwrap_or_default());
    v["session_contact_note"] = Value::String(session_contact.map(|c| c.note.clone()).unwrap_or_default());
    v
}

async fn get_state(State(st): State<AppState>) -> Json<Value> {
    let harnesses = st.registry.cached_probes().await;
    let store = st.store.clone();
    let memory = st.memory.clone();

    let blocking_res = tokio::task::spawn_blocking(move || {
        let settings = store.load_settings();
        let memory_content = memory.read_raw();
        let memory_warnings = memory.unrecognized_headings(&memory_content);

        let (contacts, contacts_total, contacts_has_more) = store.list_contacts_page(100, 0, None);
        let contacts_map = store.contacts_map();
        let (sessions, sessions_total, sessions_has_more) = store.list_sessions_page(50, 0, None);
        let tasks = store.list_tasks_for_board(TrustTier::Owner, 150);
        let tasks_map: HashMap<String, Task> = tasks
            .iter()
            .map(|t| (t.task_id.clone(), t.clone()))
            .collect();
        let board_ids: Vec<String> = tasks.iter().map(|t| t.task_id.clone()).collect();
        let enrichment_map = store
            .tasks_board_enrichment_batch(&board_ids)
            .unwrap_or_default();

        let bulletins = store.list_bulletins(TrustTier::Owner, 30);
        let approvals = store.list_approvals(None);
        let skill_candidates = store.list_skill_candidates();
        let (recent_messages, messages_has_more, messages_next_before_id, messages_total) =
            store.recent_messages_page(None, None, None, 60);

        let mut needed_session_keys: Vec<&str> = Vec::new();
        for t in &tasks {
            needed_session_keys.push(t.created_by_session.as_str());
        }
        for b in &bulletins {
            needed_session_keys.push(b.source_session.as_str());
        }
        for a in &approvals {
            needed_session_keys.push(a.session_key.as_str());
        }
        for m in &recent_messages {
            needed_session_keys.push(m.session_key.as_str());
        }
        let mut sessions_map = store.sessions_map_by_keys(&needed_session_keys);
        for s in &sessions {
            sessions_map
                .entry(s.session_key.clone())
                .or_insert_with(|| s.clone());
        }

        let mut missing_task_ids: Vec<String> = approvals
            .iter()
            .map(|a| a.task_id.as_str())
            .chain(
                skill_candidates
                    .iter()
                    .filter_map(|c| c.source_task_id.as_deref()),
            )
            .filter(|tid| !tid.is_empty() && !tasks_map.contains_key(*tid))
            .map(str::to_string)
            .collect();
        missing_task_ids.sort();
        missing_task_ids.dedup();
        let extra_tasks = store.get_tasks_map_by_ids(&missing_task_ids);
        let lookup_task = |tid: &str| tasks_map.get(tid).or_else(|| extra_tasks.get(tid));

        let sessions_json: Vec<Value> = sessions
            .iter()
            .map(|s| enrich_session_json(s, contacts_map.get(&s.chat_id), &settings))
            .collect();

        let tasks_json: Vec<Value> = tasks
            .iter()
            .map(|t| {
                let mut v = serde_json::to_value(t).unwrap_or_default();
                if let Some((epic_id, theme_id, archive_sync)) = enrichment_map.get(&t.task_id) {
                    v["epic_id"] = epic_id.clone();
                    v["theme_id"] = theme_id.clone();
                    v["archive_sync"] = archive_sync.clone();
                } else {
                    v["epic_id"] = Value::Null;
                    v["theme_id"] = Value::Null;
                    v["archive_sync"] = json!({ "sessions": [] });
                }
                v["short_ref"] = Value::String(t.short_ref());
                v["title_display"] = Value::String(clean_task_display_title(&t.title));
                v["status_label"] = Value::String(task_status_zh(&t.status).into());
                v["created_by_display_name"] = Value::String(resolve_source_display_name(
                    &t.created_by_session,
                    &sessions_map,
                    &contacts_map,
                    &settings,
                ));
                v
            })
            .collect();

        let bulletins_json: Vec<Value> = bulletins
            .into_iter()
            .map(|b| {
                let mut v = serde_json::to_value(&b).unwrap_or_default();
                v["source_display_name"] = Value::String(resolve_source_display_name(
                    &b.source_session,
                    &sessions_map,
                    &contacts_map,
                    &settings,
                ));
                v
            })
            .collect();

        let approvals_json: Vec<Value> = approvals
            .into_iter()
            .map(|a| {
                let mut v = serde_json::to_value(&a).unwrap_or_default();
                let linked = lookup_task(&a.task_id);
                v["action_label"] = Value::String(approval_action_zh(&a.action_type));
                v["session_display_name"] = Value::String(resolve_source_display_name(
                    &a.session_key,
                    &sessions_map,
                    &contacts_map,
                    &settings,
                ));
                v["task_short_ref"] = Value::String(
                    linked.map(|t| t.short_ref()).unwrap_or_default(),
                );
                v["task_title"] = Value::String(
                    linked
                        .map(|t| clean_task_display_title(&t.title))
                        .unwrap_or_default(),
                );
                v
            })
            .collect();

        let skill_candidates_json: Vec<Value> = skill_candidates
            .into_iter()
            .map(|c| {
                let mut v = serde_json::to_value(&c).unwrap_or_default();
                let linked = c.source_task_id.as_deref().and_then(lookup_task);
                v["source_task_short_ref"] = Value::String(
                    linked.map(|t| t.short_ref()).unwrap_or_default(),
                );
                v["source_task_title"] = Value::String(
                    linked
                        .map(|t| clean_task_display_title(&t.title))
                        .unwrap_or_default(),
                );
                v
            })
            .collect();

        let messages_json: Vec<Value> = recent_messages
            .iter()
            .map(|m| enrich_message_json(m, &sessions_map, &contacts_map, &settings))
            .collect();

        let kill_switch = store.is_kill_switch_enabled();

        (
            settings,
            contacts,
            contacts_total,
            contacts_has_more,
            sessions_json,
            sessions_total,
            sessions_has_more,
            tasks_json,
            bulletins_json,
            approvals_json,
            skill_candidates_json,
            messages_json,
            messages_total,
            messages_has_more,
            messages_next_before_id,
            memory_content,
            memory_warnings,
            kill_switch,
        )
    })
    .await;

    let (
        settings,
        contacts,
        contacts_total,
        contacts_has_more,
        sessions_json,
        sessions_total,
        sessions_has_more,
        tasks_json,
        bulletins_json,
        approvals_json,
        skill_candidates_json,
        messages_json,
        messages_total,
        messages_has_more,
        messages_next_before_id,
        memory_content,
        memory_warnings,
        kill_switch,
    ) = match blocking_res {
        Ok(v) => v,
        Err(e) => return err(500, format!("加载系统状态失败: {e}")),
    };

    let channels = st.channels.list_status(&settings);
    let bot_online_flags = st.channels.bot_online_map(&settings);
    let channel_online_flags = st.channels.channel_online_map(&settings);
    let channel_runtime_status = st.channels.channel_runtime_map(&settings);

    ok(json!({
        "settings": masked_settings(settings),
        "channels": channels,
        "bot_online_flags": bot_online_flags,
        "channel_online_flags": channel_online_flags,
        "channel_runtime_status": channel_runtime_status,
        "harnesses": harnesses,
        "kill_switch": kill_switch,
        "active_task_ids": st.workers.active_task_ids(),
        "contacts": contacts,
        "contacts_total": contacts_total,
        "contacts_has_more": contacts_has_more,
        "sessions": sessions_json,
        "sessions_total": sessions_total,
        "sessions_has_more": sessions_has_more,
        "tasks": tasks_json,
        "bulletins": bulletins_json,
        "approvals": approvals_json,
        "skill_candidates": skill_candidates_json,
        "recent_messages": messages_json,
        "messages_total": messages_total,
        "messages_has_more": messages_has_more,
        "messages_next_before_id": messages_next_before_id,
        "memory_content": memory_content,
        "memory_warnings": memory_warnings,
    }))
}

async fn get_harnesses(State(st): State<AppState>) -> Json<Value> {
    let harnesses = st.registry.probe_all().await;
    st.bus
        .publish("harnesses_updated", &json!({ "harnesses": &harnesses }));
    ok(json!({ "harnesses": harnesses }))
}

fn sanitize_app_settings_models(settings: &mut AppSettings) -> anyhow::Result<()> {
    settings.orchestrator_model =
        haro_core::normalize_model_or_effort_opt(settings.orchestrator_model.as_deref())
            .map_err(|e| anyhow::anyhow!("总管模型 {e}"))?;
    settings.orchestrator_reasoning_effort = haro_core::normalize_model_or_effort_opt(
        settings.orchestrator_reasoning_effort.as_deref(),
    )
    .map_err(|e| anyhow::anyhow!("总管思考强度 {e}"))?;
    settings.default_worker_model =
        haro_core::normalize_model_or_effort_opt(settings.default_worker_model.as_deref())
            .map_err(|e| anyhow::anyhow!("默认执行模型 {e}"))?;
    settings.default_worker_reasoning_effort = haro_core::normalize_model_or_effort_opt(
        settings.default_worker_reasoning_effort.as_deref(),
    )
    .map_err(|e| anyhow::anyhow!("默认执行思考强度 {e}"))?;
    for rule in &mut settings.routing_rules {
        rule.target_model =
            haro_core::normalize_model_or_effort_opt(rule.target_model.as_deref())
                .map_err(|e| anyhow::anyhow!("路由规则「{}」模型 {e}", rule.name))?;
        rule.target_reasoning_effort =
            haro_core::normalize_model_or_effort_opt(rule.target_reasoning_effort.as_deref())
                .map_err(|e| anyhow::anyhow!("路由规则「{}」思考强度 {e}", rule.name))?;
    }
    for bot in &mut settings.bots {
        bot.sanitize_models_and_efforts()?;
    }
    Ok(())
}

async fn save_settings(State(st): State<AppState>, Json(mut incoming): Json<AppSettings>) -> Json<Value> {
    if let Err(e) = sanitize_app_settings_models(&mut incoming) {
        return err(400, e.to_string());
    }
    let current = st.store.load_settings();
    // 若前端未重填密钥框，自动保留本地已保存的 Secret Key
    if incoming.channels.wecom.secret.trim().is_empty() {
        incoming.channels.wecom.secret = current.channels.wecom.secret.clone();
    }
    if incoming.channels.wecom.corp_secret.trim().is_empty() {
        incoming.channels.wecom.corp_secret = current.channels.wecom.corp_secret.clone();
    }
    if incoming.channels.telegram.bot_token.trim().is_empty() {
        incoming.channels.telegram.bot_token = current.channels.telegram.bot_token.clone();
    }
    if incoming.channels.kook.bot_token.trim().is_empty() {
        incoming.channels.kook.bot_token = current.channels.kook.bot_token.clone();
    }
    if !current.channels.telegram.proxy_url.is_empty()
        && incoming.channels.telegram.proxy_url.trim()
            == haro_core::redact_proxy_credentials(&current.channels.telegram.proxy_url)
    {
        incoming.channels.telegram.proxy_url = current.channels.telegram.proxy_url.clone();
    }
    match haro_core::validate_proxy_url_format(&incoming.channels.telegram.proxy_url) {
        Ok(p) => incoming.channels.telegram.proxy_url = p,
        Err(e) => return err(400, format!("Telegram 代理地址无效: {e}")),
    }
    if incoming.channels.feishu.app_secret.trim().is_empty() {
        incoming.channels.feishu.app_secret = current.channels.feishu.app_secret.clone();
    }
    if incoming.channels.dingtalk.client_secret.trim().is_empty() {
        incoming.channels.dingtalk.client_secret = current.channels.dingtalk.client_secret.clone();
    }
    incoming.owner_user_ids = haro_core::normalize_owner_user_ids(&incoming.owner_user_ids);
    if incoming.bots.is_empty() {
        incoming.bots = current.bots.clone();
        let primary_id = incoming.primary_bot_id();
        for bot in &mut incoming.bots {
            bot.owner_user_ids = haro_core::normalize_owner_user_ids(&bot.owner_user_ids);
            if bot.id == primary_id && !(bot.channels_initialized && bot.channels.is_empty()) {
                bot.owner_user_ids = incoming.owner_user_ids.clone();
            }
        }
    } else {
        for bot in &mut incoming.bots {
            bot.owner_user_ids = haro_core::normalize_owner_user_ids(&bot.owner_user_ids);
            let old_bot = current.bots.iter().find(|b| b.id == bot.id);
            let legacy_single_channel_payload = bot.channels.is_empty()
                && !bot.channels_initialized
                && !bot.app_id.trim().is_empty();
            if legacy_single_channel_payload
                && bot.secret.trim().is_empty()
                && let Some(prev) = old_bot
            {
                bot.secret = prev.secret.clone();
            }
            for ch in &mut bot.channels {
                ch.secret = ch.secret.trim().to_string();
                let prev_ch = old_bot.and_then(|prev| prev.channels.iter().find(|c| c.id == ch.id && c.channel == ch.channel));
                if ch.channel == haro_core::ChannelKind::Slack && ch.app_id.trim().is_empty() {
                    if let Some(prev) = prev_ch.filter(|c|c.channel == ch.channel) {ch.app_id=prev.app_id.clone();}
                }
                let token_unchanged = ch.secret.is_empty();
                if token_unchanged
                    && let Some(prev) = old_bot
                {
                    if let Some(p_ch) = prev_ch {
                        ch.secret = p_ch.secret.clone();
                    } else if ch.id == haro_core::PRIMARY_CHANNEL_ID && prev.channel == ch.channel && !prev.secret.is_empty() {
                        ch.secret = prev.secret.clone();
                    }
                }
                if ch.bot_username.trim().is_empty()
                    && token_unchanged
                    && let Some(p_ch) = prev_ch
                {
                    ch.bot_username = p_ch.bot_username.clone();
                }
                if let Some(p_ch) = prev_ch
                    && !p_ch.proxy_url.is_empty()
                    && ch.proxy_url.trim() == haro_core::redact_proxy_credentials(&p_ch.proxy_url)
                {
                    ch.proxy_url = p_ch.proxy_url.clone();
                }
            }
            if let Err(e) = bot.validate_and_normalize_channels_and_permissions() {
                return err(400, format!("机器人「{}」渠道或权限组校验失败: {e}", bot.name));
            }
        }
        incoming.sync_runtime_from_primary_bot();
    }
    if let Err(e) = st.store.save_settings(&incoming) {
        return err(500, format!("保存本地配置失败: {e}"));
    }
    let _ = incoming.sync_vault_config_snapshot(&st.data_dir);
    let _ = st.store.refresh_owner_names(&incoming);
    if incoming.channels.wecom.corp_id != current.channels.wecom.corp_id
        || incoming.channels.wecom.corp_secret != current.channels.wecom.corp_secret
    {
        st.orchestrator.invalidate_directory_cache().await;
    }
    st.channels
        .reload(&incoming, st.inbound_callback())
        .await;
    st.bus.publish("settings_updated", &json!({ "saved": true }));
    ok(json!({
        "settings": masked_settings(incoming.clone()),
        "channels": st.channels.list_status(&incoming),
        "bot_online_flags": st.channels.bot_online_map(&incoming),
        "channel_online_flags": st.channels.channel_online_map(&incoming),
        "channel_runtime_status": st.channels.channel_runtime_map(&incoming),
    }))
}

#[derive(Deserialize)]
struct PreferencesReq {
    #[serde(default)]
    owner_display_name: Option<String>,
    #[serde(default)]
    wecom_corp_id: Option<String>,
    #[serde(default)]
    wecom_corp_secret: Option<String>,
    #[serde(default)]
    clear_wecom_corp_secret: bool,
    #[serde(default)]
    ui_theme: Option<String>,
    close_to_tray: Option<bool>,
}

async fn save_preferences(
    State(st): State<AppState>,
    Json(req): Json<PreferencesReq>,
) -> Json<Value> {
    let mut settings = st.store.load_settings();
    if let Some(ref owner_name) = req.owner_display_name {
        let trimmed = owner_name.trim();
        if trimmed.chars().count() > 32 {
            return err(400, "主人称呼请控制在 32 字以内");
        }
        settings.owner_display_name = if trimmed.is_empty() {
            "主人".into()
        } else {
            trimmed.to_string()
        };
    }
    if let Some(ref theme) = req.ui_theme {
        let t = theme.trim().to_ascii_lowercase();
        if t != "light" && t != "dark" {
            return err(400, "界面主题仅支持 light 或 dark");
        }
        settings.ui_theme = t;
    }
    if let Some(close_to_tray) = req.close_to_tray {
        settings.close_to_tray = close_to_tray;
    }
    let mut corp_updated = false;
    if let Some(ref cid) = req.wecom_corp_id {
        let clean_cid = cid.trim().to_string();
        if clean_cid != settings.channels.wecom.corp_id {
            corp_updated = true;
        }
        settings.channels.wecom.corp_id = clean_cid;
    }
    if req.clear_wecom_corp_secret {
        if !settings.channels.wecom.corp_secret.is_empty() {
            corp_updated = true;
        }
        settings.channels.wecom.corp_secret.clear();
    } else if let Some(ref csec) = req.wecom_corp_secret {
        let trimmed = csec.trim();
        if !trimmed.is_empty() {
            if trimmed != settings.channels.wecom.corp_secret {
                corp_updated = true;
            }
            settings.channels.wecom.corp_secret = trimmed.to_string();
        }
    }

    if let Err(e) = st.store.save_settings(&settings) {
        return err(500, format!("保存偏好配置失败: {e}"));
    }
    let _ = settings.sync_vault_config_snapshot(&st.data_dir);
    let _ = st.store.refresh_owner_names(&settings);

    if corp_updated {
        st.orchestrator.invalidate_directory_cache().await;
        if !settings.channels.wecom.corp_id.is_empty()
            && !settings.channels.wecom.corp_secret.is_empty()
        {
            let orch = st.orchestrator.clone();
            tokio::spawn(async move {
                if let Err(e) = orch.sync_contacts_from_wecom(false).await {
                    tracing::warn!(error = %e, "配置更新后后台同步企微通讯录真名失败");
                }
            });
        }
    }

    st.bus.publish("settings_updated", &json!({ "preferences": true }));
    ok(json!({
        "settings": masked_settings(settings),
        "contacts": st.store.list_contacts(),
    }))
}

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

#[derive(Deserialize)]
struct PageQuery {
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    contact_id: Option<String>,
    #[serde(default)]
    bot_id: Option<String>,
    #[serde(default)]
    exclude_simulator: Option<bool>,
    #[serde(default)]
    include_virtual_owner: Option<bool>,
}

fn summarize_message_preview(m: &Message) -> String {
    if m.msg_type == "image" {
        let caption = m.content.trim();
        if caption.is_empty() {
            return "[图片]".to_string();
        }
        let cleaned = caption.replace('\n', " ");
        let short: String = cleaned.chars().take(60).collect();
        return format!("[图片] {short}");
    }
    let trimmed = m.content.trim();
    let display_text = if (trimmed.starts_with('[') || trimmed.starts_with('{'))
        && trimmed.contains("\"type\"")
        && trimmed.contains("\"card\"")
        && trimmed.contains("\"modules\"")
    {
        let (card_text, card_imgs) = haro_channels::parse_kook_card_message(trimmed, "", false);
        if card_text == "【图片】" && !card_imgs.is_empty() {
            "[图片]".to_string()
        } else if !card_imgs.is_empty() {
            format!("[图文] {card_text}")
        } else {
            card_text
        }
    } else {
        m.content.clone()
    };
    let single_line = display_text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = single_line.chars();
    let short: String = chars.by_ref().take(72).collect();
    if chars.next().is_some() {
        format!("{short}…")
    } else {
        short
    }
}

fn collect_bot_owner_dm_candidates(bot: &haro_core::BotProfile, settings: &AppSettings) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let super_admin_ids: std::collections::HashSet<&str> = bot
        .permission_groups
        .iter()
        .filter(|g| g.is_super_admin)
        .map(|g| g.id.as_str())
        .collect();
    for ch in &bot.channels {
        for wc in &ch.window_configs {
            if let Some(uid) = wc.session_key.strip_prefix("dm:")
                && let Some(gid) = wc.permission_group_id.as_deref()
                && super_admin_ids.contains(gid)
            {
                let clean = uid.trim();
                if !clean.is_empty()
                    && !clean.starts_with("sim_")
                    && !ids.iter().any(|x| x == clean)
                {
                    ids.push(clean.to_string());
                }
            }
        }
    }
    for uid in &bot.owner_user_ids {
        let clean = uid.trim();
        if !clean.is_empty()
            && !clean.starts_with("sim_")
            && !ids.iter().any(|x| x == clean)
        {
            ids.push(clean.to_string());
        }
    }
    if ids.is_empty() && bot.has_external_channels() && settings.is_primary_bot_id(&bot.id) {
        for uid in &settings.owner_user_ids {
            let clean = uid.trim();
            if !clean.is_empty()
                && !clean.starts_with("sim_")
                && !ids.iter().any(|x| x == clean)
            {
                ids.push(clean.to_string());
            }
        }
    }
    ids
}

async fn get_sessions_page(
    State(st): State<AppState>,
    Query(q): Query<PageQuery>,
) -> Json<Value> {
    let store = st.store.clone();
    let lim = q.limit.unwrap_or(50).clamp(1, 200);
    let offset = q.offset.unwrap_or(0);
    let search = q.q.clone();
    let raw_bot_id = q.bot_id.clone();
    let exclude_sim = q.exclude_simulator.unwrap_or(false);
    let include_virtual_owner = q.include_virtual_owner.unwrap_or(false);

    let res = tokio::task::spawn_blocking(move || {
        let settings = store.load_settings();
        let contacts_map = store.contacts_map();
        let use_chat_view = raw_bot_id.is_some() || exclude_sim || include_virtual_owner;
        if !use_chat_view {
            let (items, total, has_more) = store.list_sessions_page(lim, offset, search.as_deref());
            let json_items: Vec<Value> = items
                .iter()
                .map(|s| enrich_session_json(s, contacts_map.get(&s.chat_id), &settings))
                .collect();
            return (json_items, total, has_more);
        }

        let scoped_bot_id = raw_bot_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "all");
        let target_bot = scoped_bot_id
            .and_then(|bid| settings.bots.iter().find(|b| b.id == bid));
        let is_primary_bot = scoped_bot_id.is_some_and(|bid| settings.is_primary_bot_id(bid));

        let sessions = store.list_sessions_for_chat_view(scoped_bot_id, is_primary_bot, exclude_sim);
        let keys: Vec<&str> = sessions.iter().map(|s| s.session_key.as_str()).collect();
        let latest_map =
            store.latest_messages_by_sessions(&keys, scoped_bot_id, is_primary_bot, exclude_sim);
        let channel_map = store.session_channels_by_keys(&keys);

        let mut rows: Vec<(bool, i64, String, Value)> = Vec::new();
        let mut seen_keys: std::collections::HashSet<String> = std::collections::HashSet::new();

        for s in &sessions {
            seen_keys.insert(s.session_key.clone());
            let mut v = enrich_session_json(s, contacts_map.get(&s.chat_id), &settings);

            let (is_owner_dm, can_desktop_chat, eff_trust_tier, eff_group_name, eff_reply_mode, has_channel_reply_override) =
                if let Some(bot) = target_bot {
                    let eff = bot.resolve_effective_permission(
                        None,
                        &s.session_key,
                        s.chat_type,
                        (s.chat_type == ChatType::Dm).then_some(s.chat_id.as_str()),
                        s.trust_tier,
                    );
                    // 严格遵守 #92 不变量：绝不用可能陈旧的 chat_sessions.trust_tier 覆盖当前机器人有效权限判定，
                    // 且 can_desktop_chat 与后端 ingest_desktop_message 共用同一白名单函数，杜绝前后端权限漂移
                    let can_chat = s.chat_type == ChatType::Dm
                        && bot.is_allowed_desktop_chat_session(&settings, &s.session_key);
                    let owner_dm = s.chat_type == ChatType::Dm && (eff.is_super_admin || can_chat);
                    let super_group_name = bot
                        .permission_groups
                        .iter()
                        .find(|g| g.is_super_admin)
                        .map(|g| g.name.trim())
                        .filter(|n| !n.is_empty())
                        .unwrap_or("超级管理员")
                        .to_string();
                    let display_group_name = if owner_dm
                        && (!eff.is_super_admin || eff.group_name.trim().is_empty())
                    {
                        super_group_name
                    } else {
                        eff.group_name
                    };
                    (
                        owner_dm,
                        can_chat,
                        if owner_dm { TrustTier::Owner } else { eff.trust_tier },
                        display_group_name,
                        eff.reply_mode_override.unwrap_or(s.reply_mode),
                        eff.reply_mode_override.is_some(),
                    )
                } else {
                    let owner_dm = s.chat_type == ChatType::Dm
                        && (haro_core::is_desktop_dm_session_key(&s.session_key)
                            || settings.is_owner_any(&s.chat_id));
                    let eff_tier = if owner_dm {
                        TrustTier::Owner
                    } else if s.trust_tier == TrustTier::Owner {
                        TrustTier::External
                    } else {
                        s.trust_tier
                    };
                    let fallback_group = if owner_dm {
                        "超级管理员".to_string()
                    } else {
                        eff_tier.zh_label().to_string()
                    };
                    // 汇总视角未绑定具体机器人，不开放桌面直聊
                    (owner_dm, false, eff_tier, fallback_group, s.reply_mode, false)
                };

            let last_msg = latest_map.get(&s.session_key);
            let last_msg_preview = last_msg.map(summarize_message_preview).unwrap_or_default();
            let last_msg_at = last_msg.map(|m| m.created_at).unwrap_or(s.updated_at);
            let last_msg_sender = last_msg
                .map(|m| {
                    if m.direction == "out" {
                        settings.bot_display_name(&m.bot_id)
                    } else {
                        resolve_user_display_name(
                            &m.sender_id,
                            Some(&m.sender_name),
                            contacts_map.get(&m.sender_id),
                            Some(s),
                            &settings,
                        )
                    }
                })
                .unwrap_or_default();

            v["trust_tier"] = Value::String(eff_trust_tier.as_str().into());
            v["trust_tier_label"] = Value::String(eff_trust_tier.zh_label().into());
            v["reply_mode"] = Value::String(eff_reply_mode.as_str().into());
            v["reply_mode_label"] = Value::String(eff_reply_mode.zh_label().into());
            v["has_channel_reply_override"] = Value::Bool(has_channel_reply_override);
            v["is_owner_dm"] = Value::Bool(is_owner_dm);
            v["can_desktop_chat"] = Value::Bool(can_desktop_chat);
            v["effective_permission_group_name"] = Value::String(eff_group_name);
            v["last_message_preview"] = Value::String(last_msg_preview);
            v["last_message_at"] = Value::Number(last_msg_at.into());
            v["last_message_sender"] = Value::String(last_msg_sender);
            v["channel"] = Value::String(
                channel_map
                    .get(&s.session_key)
                    .cloned()
                    .unwrap_or_else(|| {
                        if haro_core::is_desktop_dm_session_key(&s.session_key) {
                            "desktop".to_string()
                        } else if let Some(inferred) =
                            haro_core::infer_channel_kind_from_session_key(&s.session_key)
                        {
                            inferred.as_str().to_string()
                        } else {
                            "wecom".to_string()
                        }
                    }),
            );
            v["is_virtual"] = Value::Bool(false);
            if let Some(bid) = scoped_bot_id {
                v["bot_id"] = Value::String(bid.into());
            } else if let Some(m) = last_msg {
                v["bot_id"] = Value::String(m.bot_id.clone());
            }

            let sort_ts = last_msg_at.max(s.updated_at);
            rows.push((is_owner_dm, sort_ts, s.session_key.clone(), v));
        }

        // 选中具体机器人且启用虚拟主人私聊兜底时：若已配置的主人私聊尚未出现在真实历史中，自动置顶补出
        if include_virtual_owner && let Some(bot) = target_bot {
            let has_owner_dm = rows.iter().any(|(is_owner, _, _, _)| *is_owner);
            if !has_owner_dm {
                for owner_uid in collect_bot_owner_dm_candidates(bot, &settings) {
                    let sk = format!("dm:{owner_uid}");
                    if seen_keys.contains(&sk) {
                        continue;
                    }
                    let eff = bot.resolve_effective_permission(
                        None,
                        &sk,
                        ChatType::Dm,
                        Some(&owner_uid),
                        TrustTier::External,
                    );
                    if !bot.is_allowed_desktop_chat_session(&settings, &sk) {
                        continue;
                    }
                    seen_keys.insert(sk.clone());
                    let display = resolve_user_display_name(
                        &owner_uid,
                        None,
                        contacts_map.get(&owner_uid),
                        None,
                        &settings,
                    );
                    let eff_reply = eff.reply_mode_override.unwrap_or(ReplyMode::Auto);
                    let super_group_name = bot
                        .permission_groups
                        .iter()
                        .find(|g| g.is_super_admin)
                        .map(|g| g.name.trim())
                        .filter(|n| !n.is_empty())
                        .unwrap_or("超级管理员")
                        .to_string();
                    let eff_group_name =
                        if !eff.is_super_admin || eff.group_name.trim().is_empty() {
                            super_group_name
                        } else {
                            eff.group_name
                        };
                    let v = json!({
                        "session_key": sk,
                        "chat_type": "dm",
                        "chat_id": owner_uid,
                        "display_name": display,
                        "resolved_display_name": display,
                        "trust_tier": "owner",
                        "trust_tier_label": TrustTier::Owner.zh_label(),
                        "reply_mode": eff_reply.as_str(),
                        "reply_mode_label": eff_reply.zh_label(),
                        "chat_type_label": ChatType::Dm.zh_label(),
                        "contact_source": contacts_map.get(&owner_uid).map(|c| c.source.as_str()).unwrap_or(""),
                        "contact_real_name": contacts_map.get(&owner_uid).map(|c| c.real_name.as_str()).unwrap_or(""),
                        "contact_note": contacts_map.get(&owner_uid).map(|c| c.note.as_str()).unwrap_or(""),
                        "updated_at": 0,
                        "is_owner_dm": true,
                        "can_desktop_chat": true,
                        "effective_permission_group_name": eff_group_name,
                        "last_message_preview": "暂未有历史对话",
                        "last_message_at": 0,
                        "last_message_sender": "",
                        "channel": haro_core::infer_channel_kind_from_session_key(&sk)
                            .map(|k| k.as_str())
                            .unwrap_or("wecom"),
                        "is_virtual": true,
                        "bot_id": bot.id,
                    });
                    rows.push((true, i64::MAX / 2, sk, v));
                    break;
                }
            }
            // 纯本地无渠道机器人或尚未配置外部主人时，自动置顶专属本地直聊会话（desktop_dm:<bot_id>），新建即可开聊
            let has_owner_dm_after = rows.iter().any(|(is_owner, _, _, _)| *is_owner);
            if !has_owner_dm_after {
                let sk = haro_core::desktop_dm_session_key(&bot.id);
                if !seen_keys.contains(&sk) {
                    seen_keys.insert(sk.clone());
                    let chat_id = haro_core::desktop_dm_chat_id(&bot.id);
                    let display = resolve_user_display_name(
                        &chat_id,
                        None,
                        contacts_map.get(&chat_id),
                        None,
                        &settings,
                    );
                    let eff = bot.resolve_effective_permission(
                        None,
                        &sk,
                        ChatType::Dm,
                        Some(&chat_id),
                        TrustTier::Owner,
                    );
                    let eff_group_name = if eff.group_name.trim().is_empty() {
                        "超级管理员".to_string()
                    } else {
                        eff.group_name
                    };
                    let v = json!({
                        "session_key": sk,
                        "chat_type": "dm",
                        "chat_id": chat_id,
                        "display_name": display,
                        "resolved_display_name": display,
                        "trust_tier": "owner",
                        "trust_tier_label": TrustTier::Owner.zh_label(),
                        "reply_mode": ReplyMode::Auto.as_str(),
                        "reply_mode_label": ReplyMode::Auto.zh_label(),
                        "chat_type_label": ChatType::Dm.zh_label(),
                        "contact_source": contacts_map.get(&chat_id).map(|c| c.source.as_str()).unwrap_or(""),
                        "contact_real_name": contacts_map.get(&chat_id).map(|c| c.real_name.as_str()).unwrap_or(""),
                        "contact_note": contacts_map.get(&chat_id).map(|c| c.note.as_str()).unwrap_or(""),
                        "updated_at": 0,
                        "is_owner_dm": true,
                        "can_desktop_chat": true,
                        "effective_permission_group_name": eff_group_name,
                        "last_message_preview": "应用内直聊就绪 · 发条消息开始对话",
                        "last_message_at": 0,
                        "last_message_sender": "",
                        "channel": "desktop",
                        "is_virtual": true,
                        "bot_id": bot.id,
                    });
                    rows.push((true, i64::MAX / 2, sk, v));
                }
            }
        }

        if let Some(q_raw) = search.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let needle = q_raw.to_lowercase();
            rows.retain(|(_, _, _, v)| {
                let fields = [
                    "resolved_display_name",
                    "display_name",
                    "chat_id",
                    "session_key",
                    "last_message_preview",
                    "contact_note",
                ];
                fields.iter().any(|k| {
                    v.get(*k)
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.to_lowercase().contains(&needle))
                })
            });
        }

        rows.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        let total = rows.len();
        let page_items: Vec<Value> = rows
            .into_iter()
            .skip(offset)
            .take(lim)
            .map(|(_, _, _, v)| v)
            .collect();
        let has_more = offset.saturating_add(page_items.len()) < total;
        (page_items, total, has_more)
    })
    .await;
    match res {
        Ok((items, total, has_more)) => ok(json!({
            "items": items,
            "total": total,
            "has_more": has_more,
            "offset": offset,
            "limit": lim,
        })),
        Err(e) => err(500, format!("加载会话列表失败: {e}")),
    }
}

async fn get_contacts_page(
    State(st): State<AppState>,
    Query(q): Query<PageQuery>,
) -> Json<Value> {
    let store = st.store.clone();
    let lim = q.limit.unwrap_or(100).clamp(1, 200);
    let offset = q.offset.unwrap_or(0);
    let search = q.q.clone();
    let exact_id = q.contact_id.clone();
    let res = tokio::task::spawn_blocking(move || {
        if let Some(cid) = exact_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let items: Vec<Contact> = store.get_contact(cid).into_iter().collect();
            let total = items.len();
            return (items, total, false);
        }
        store.list_contacts_page(lim, offset, search.as_deref())
    })
    .await;
    match res {
        Ok((items, total, has_more)) => ok(json!({
            "items": items,
            "total": total,
            "has_more": has_more,
            "offset": offset,
            "limit": lim,
        })),
        Err(e) => err(500, format!("加载联系人列表失败: {e}")),
    }
}

#[derive(Deserialize)]
struct MessagesCalendarQuery {
    #[serde(default)]
    month: Option<String>,
    #[serde(default)]
    tz_offset_minutes: Option<i32>,
    #[serde(default)]
    session_key: Option<String>,
    #[serde(default)]
    bot_id: Option<String>,
    #[serde(default)]
    exclude_simulator: Option<bool>,
    #[serde(default)]
    q: Option<String>,
}

async fn get_messages_calendar(
    State(st): State<AppState>,
    Query(q): Query<MessagesCalendarQuery>,
) -> Json<Value> {
    let store = st.store.clone();
    let res = tokio::task::spawn_blocking(move || {
        let tz_off = q.tz_offset_minutes.unwrap_or_else(local_tz_offset_minutes);
        let settings = store.load_settings();
        let include_unassigned = q
            .bot_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "all")
            .is_some_and(|bid| settings.is_primary_bot_id(bid));
        store.query_messages_calendar_scoped(
            q.month.as_deref(),
            tz_off,
            q.session_key.as_deref(),
            q.bot_id.as_deref(),
            include_unassigned,
            q.exclude_simulator.unwrap_or(false),
            q.q.as_deref(),
        )
    })
    .await;
    match res {
        Ok(Ok(cal)) => ok(serde_json::to_value(cal).unwrap_or_default()),
        Ok(Err(e)) => err(400, e.to_string()),
        Err(e) => err(500, format!("加载日历索引失败: {e}")),
    }
}

#[derive(Deserialize)]
struct MessagesQuery {
    #[serde(default)]
    session_key: Option<String>,
    #[serde(default)]
    bot_id: Option<String>,
    #[serde(default)]
    exclude_simulator: Option<bool>,
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    around_id: Option<i64>,
    #[serde(default)]
    before_created_at: Option<i64>,
    #[serde(default)]
    before_id: Option<i64>,
    #[serde(default)]
    after_created_at: Option<i64>,
    #[serde(default)]
    after_id: Option<i64>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    tz_offset_minutes: Option<i32>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn get_messages(
    State(st): State<AppState>,
    Query(q): Query<MessagesQuery>,
) -> Json<Value> {
    let store = st.store.clone();
    let res = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let tz_off = q.tz_offset_minutes.unwrap_or_else(local_tz_offset_minutes);
        let has_q = q.q.as_deref().is_some_and(|s| !s.trim().is_empty());
        let lim = q.limit.unwrap_or(if has_q { 50 } else { 60 }).clamp(1, 200);
        let settings = store.load_settings();
        let include_unassigned = q
            .bot_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "all")
            .is_some_and(|bid| settings.is_primary_bot_id(bid));
        let window = store.query_messages_window_scoped(
            q.session_key.as_deref(),
            q.bot_id.as_deref(),
            include_unassigned,
            q.exclude_simulator.unwrap_or(false),
            q.date.as_deref(),
            q.around_id,
            q.before_created_at,
            q.before_id,
            q.after_created_at,
            q.after_id,
            q.q.as_deref(),
            tz_off,
            lim,
        )?;
        let contacts_map = store.contacts_map();
        let session_keys: Vec<&str> = window
            .items
            .iter()
            .map(|m| m.session_key.as_str())
            .collect();
        let sessions_map = store.sessions_map_by_keys(&session_keys);
        let items: Vec<Value> = window
            .items
            .iter()
            .map(|m| enrich_message_json_with_tz(m, &sessions_map, &contacts_map, &settings, tz_off))
            .collect();
        Ok(json!({
            "items": items,
            "has_more": window.has_more,
            "has_more_older": window.has_more_older,
            "has_more_newer": window.has_more_newer,
            "next_before_id": window.next_before_id,
            "next_before_created_at": window.next_before_created_at,
            "next_after_id": window.next_after_id,
            "next_after_created_at": window.next_after_created_at,
            "total": window.total,
            "date": window.date,
            "anchor_id": window.anchor_id,
            "tz_offset_minutes": tz_off,
        }))
    })
    .await;
    match res {
        Ok(Ok(data)) => ok(data),
        Ok(Err(e)) => err(400, e.to_string()),
        Err(e) => err(500, format!("加载消息流水失败: {e}")),
    }
}

#[derive(Deserialize)]
struct SessionMsgQuery {
    #[serde(default)]
    session_key: String,
    #[serde(default)]
    before_id: Option<i64>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn get_session_messages(
    State(st): State<AppState>,
    Query(q): Query<SessionMsgQuery>,
) -> Json<Value> {
    let store = st.store.clone();
    let res = tokio::task::spawn_blocking(move || {
        let settings = store.load_settings();
        let contacts_map = store.contacts_map();
        let key_trim = q.session_key.trim();
        let filter_key = if key_trim.is_empty() || key_trim == "all" {
            None
        } else {
            Some(key_trim)
        };
        let lim = q.limit.unwrap_or(60).clamp(1, 200);
        let (msgs, has_more, next_before_id, total) = store.recent_messages_page(
            filter_key,
            q.before_id,
            q.q.as_deref(),
            lim,
        );
        let session_keys: Vec<&str> = msgs.iter().map(|m| m.session_key.as_str()).collect();
        let sessions_map = store.sessions_map_by_keys(&session_keys);
        let items: Vec<Value> = msgs
            .iter()
            .map(|m| enrich_message_json(m, &sessions_map, &contacts_map, &settings))
            .collect();
        (items, has_more, next_before_id, total)
    })
    .await;
    match res {
        Ok((items, has_more, next_before_id, total)) => ok(json!({
            "items": items,
            "has_more": has_more,
            "next_before_id": next_before_id,
            "total": total,
        })),
        Err(e) => err(500, format!("加载会话消息失败: {e}")),
    }
}

#[derive(Deserialize)]
struct DesktopChatSendReq {
    bot_id: String,
    #[serde(default)]
    session_key: String,
    content: String,
    #[serde(default)]
    client_msg_uid: Option<String>,
}

async fn send_desktop_chat(
    State(st): State<AppState>,
    Json(req): Json<DesktopChatSendReq>,
) -> (axum::http::StatusCode, Json<Value>) {
    let bid = req.bot_id.trim();
    if bid.is_empty() {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            err(400, "请先选择要对话的机器人"),
        );
    }
    match st
        .orchestrator
        .ingest_desktop_message(bid, &req.session_key, &req.content, req.client_msg_uid.as_deref())
        .await
    {
        Ok((status, bot, session, message)) => {
            let settings = st.store.load_settings();
            let contacts_map = st.store.contacts_map();
            let mut sessions_map = HashMap::new();
            sessions_map.insert(session.session_key.clone(), session.clone());
            let enriched_msg =
                enrich_message_json(&message, &sessions_map, &contacts_map, &settings);
            let mut enriched_sess =
                enrich_session_json(&session, contacts_map.get(&session.chat_id), &settings);
            enriched_sess["is_owner_dm"] = Value::Bool(true);
            enriched_sess["can_desktop_chat"] = Value::Bool(true);
            enriched_sess["bot_id"] = Value::String(bot.id.clone());
            (
                axum::http::StatusCode::OK,
                ok(json!({
                    "status": status,
                    "bot_id": bot.id,
                    "session_key": session.session_key,
                    "message": enriched_msg,
                    "session": enriched_sess,
                })),
            )
        }
        Err(e) => {
            let text = e.to_string();
            if let Some(msg) = text.strip_prefix("403:") {
                (axum::http::StatusCode::FORBIDDEN, err(403, msg))
            } else if let Some(msg) = text.strip_prefix("404:") {
                (axum::http::StatusCode::NOT_FOUND, err(404, msg))
            } else if let Some(msg) = text.strip_prefix("409:") {
                (axum::http::StatusCode::CONFLICT, err(409, msg))
            } else if let Some(msg) = text.strip_prefix("400:") {
                (axum::http::StatusCode::BAD_REQUEST, err(400, msg))
            } else {
                (axum::http::StatusCode::BAD_REQUEST, err(400, text))
            }
        }
    }
}

#[derive(Deserialize)]
struct MessageImageQuery {
    msg_uid: String,
    #[serde(default)]
    index: Option<usize>,
}

fn incoming_image_blocked_roots(st: &AppState) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    roots.push(st.memory.memory_path().to_path_buf());
    roots.push(st.memory.backup_path());
    if let Some(ref vroot) = st.vault_root {
        let vp = haro_core::VaultPaths::from_root(vroot);
        roots.push(vp.credentials_dir());
        roots.push(vp.cache_dir());
    }
    for sensitive_item in [
        "state.db",
        "state.db-wal",
        "state.db-shm",
        "config.json",
        "backups",
        "vault-pointer.json",
    ] {
        roots.push(st.data_dir.join(sensitive_item));
    }
    if st.cache_dir != st.data_dir {
        roots.push(st.cache_dir.clone());
    }
    roots
}

async fn get_message_image(
    State(st): State<AppState>,
    Query(q): Query<MessageImageQuery>,
) -> impl axum::response::IntoResponse {
    use axum::http::{header, StatusCode};

    let Some(msg) = st.store.get_message_by_uid(q.msg_uid.trim()) else {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            b"message not found".to_vec(),
        );
    };
    if msg.msg_type != "image" && msg.msg_type != "mixed" {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            b"not an image message".to_vec(),
        );
    }

    let outbound_path = if q.index.is_none() {
        msg.media_meta
            .as_ref()
            .and_then(|v| v.get("image_path"))
            .and_then(Value::as_str)
            .map(str::to_string)
    } else {
        None
    };

    let (image_path, is_inbound_managed) = if let Some(path) = outbound_path {
        (path, false)
    } else if let Some(path) = msg
        .media_meta
        .as_ref()
        .and_then(|v| v.get("images"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.get(q.index.unwrap_or(0)))
        .and_then(|item| item.get("path"))
        .and_then(Value::as_str)
        .map(str::to_string)
    {
        (path, true)
    } else {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            b"missing image metadata".to_vec(),
        );
    };

    let blocked_roots = if is_inbound_managed {
        if !haro_channels::incoming::is_managed_incoming_image_path(
            std::path::Path::new(&image_path),
            &st.data_dir,
        ) {
            return (
                StatusCode::FORBIDDEN,
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                b"image outside managed media dir".to_vec(),
            );
        }
        incoming_image_blocked_roots(&st)
    } else {
        task_image_blocked_roots(&st)
    };
    let loaded = tokio::task::spawn_blocking(move || {
        haro_channels::validate_image_path_and_load(&image_path, &blocked_roots)
    })
    .await;

    match loaded {
        Ok(Ok(img)) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, img.mime_type)],
            img.bytes,
        ),
        _ => (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            b"image unavailable".to_vec(),
        ),
    }
}

#[derive(Deserialize)]
struct SessionUpdateReq {
    session_key: String,
    trust_tier: Option<TrustTier>,
    reply_mode: Option<ReplyMode>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    bot_id: Option<String>,
}

async fn update_session(
    State(st): State<AppState>,
    Json(req): Json<SessionUpdateReq>,
) -> Json<Value> {
    let Some(existing) = st.store.get_session(&req.session_key) else {
        return err(404, "未找到该会话");
    };
    let mut settings = st.store.load_settings();
    if haro_core::is_desktop_dm_session_key(&existing.session_key)
        && req.reply_mode == Some(ReplyMode::Silent)
    {
        return err(400, "应用内本地直聊窗口固定为主人直通，不支持设为静默观察");
    }
    if req.trust_tier == Some(TrustTier::Owner)
        && (existing.chat_type != ChatType::Dm
            || (!haro_core::is_desktop_dm_session_key(&existing.session_key)
                && !settings.is_owner_any(&existing.chat_id)))
    {
        return err(400, "仅主人账号的私聊窗口可设置为 owner 最高权限");
    }
    let mut updated = st
        .store
        .update_session(&req.session_key, req.trust_tier, req.reply_mode, None)
        .unwrap();

    // 若携带 bot_id 且修改了 reply_mode，同步更新该机器人渠道窗口级 reply_mode 覆盖，避免刷新后被渠道覆盖回弹
    if let (Some(next_mode), Some(raw_bid)) = (req.reply_mode, req.bot_id.as_deref()) {
        let clean_bid = raw_bid.trim();
        if !clean_bid.is_empty() && clean_bid != "all" {
            let mut synced_channel_cfg = false;
            if let Some(bot) = settings.bots.iter_mut().find(|b| b.id == clean_bid) {
                for ch in &mut bot.channels {
                    for wc in &mut ch.window_configs {
                        if wc.session_key == req.session_key && wc.reply_mode.is_some() {
                            wc.reply_mode = Some(next_mode);
                            synced_channel_cfg = true;
                        }
                    }
                }
            }
            if synced_channel_cfg {
                if let Err(e) = st.store.save_settings(&settings) {
                    return err(500, format!("同步渠道窗口回复方式失败: {e}"));
                }
                let _ = settings.sync_vault_config_snapshot(&st.data_dir);
                st.bus.publish("settings_updated", &json!({ "bot_id": clean_bid }));
            }
        }
    }
    if let Some(ref name) = req.display_name {
        let trimmed = name.trim();
        if trimmed.chars().count() > 64 {
            return err(400, "备注名请控制在 64 字以内");
        }
        let kind = if existing.chat_type == ChatType::Group {
            "group"
        } else {
            "user"
        };
        if let Err(e) = st
            .store
            .upsert_contact_manual(&existing.chat_id, kind, trimmed, None)
        {
            return err(500, format!("保存备注失败: {e}"));
        }
        st.bus
            .publish("contacts_updated", &json!({ "contact_id": existing.chat_id }));
        if let Some(fresh) = st.store.get_session(&req.session_key) {
            updated = fresh;
        }
    }
    st.bus.publish("session_updated", &updated);
    ok(json!({ "session": updated }))
}

#[derive(Deserialize)]
struct ContactUpdateReq {
    contact_id: String,
    #[serde(default)]
    kind: Option<String>,
    display_name: String,
    #[serde(default)]
    note: Option<String>,
}

async fn update_contact(
    State(st): State<AppState>,
    Json(req): Json<ContactUpdateReq>,
) -> Json<Value> {
    let cid = req.contact_id.trim();
    if cid.is_empty() {
        return err(400, "联系人标识不能为空");
    }
    if req.display_name.trim().chars().count() > 64 {
        return err(400, "备注名称请控制在 64 字以内");
    }
    let inferred_kind = req.kind.clone().unwrap_or_else(|| {
        if st
            .store
            .get_session(&format!("group:{cid}"))
            .is_some()
        {
            "group".into()
        } else {
            "user".into()
        }
    });
    let saved = match st.store.upsert_contact_manual(
        cid,
        &inferred_kind,
        &req.display_name,
        req.note.as_deref(),
    ) {
        Ok(c) => c,
        Err(e) => return err(500, format!("更新联系人备注失败: {e}")),
    };

    let settings = st.store.load_settings();
    let resolved_name = if let Some(ref c) = saved {
        c.display_name.clone()
    } else if inferred_kind == "group" {
        let sk = format!("group:{cid}");
        let sess = st.store.get_session(&sk);
        sess.map(|s| resolve_session_display_name(&s, None, &settings))
            .unwrap_or_else(|| haro_core::friendly_masked_group_label(cid, TrustTier::Internal))
    } else {
        resolve_user_display_name(cid, None, None, None, &settings)
    };

    st.bus
        .publish("contacts_updated", &json!({ "contact_id": cid }));
    let sk = if inferred_kind == "group" {
        format!("group:{cid}")
    } else {
        format!("dm:{cid}")
    };
    if let Some(sess) = st.store.get_session(&sk) {
        st.bus.publish("session_updated", &sess);
    }
    ok(json!({
        "contact": saved,
        "resolved_display_name": resolved_name,
    }))
}

#[derive(Deserialize)]
struct ContactSyncReq {
    #[serde(default)]
    force: bool,
}

async fn sync_contacts(
    State(st): State<AppState>,
    body: Option<Json<ContactSyncReq>>,
) -> Json<Value> {
    let force = body.map(|b| b.force).unwrap_or(false);
    map_tool_result(st.orchestrator.sync_contacts_from_wecom(force).await)
}

#[derive(Deserialize)]
struct TaskIdReq {
    task_id: String,
}

async fn cancel_task(State(st): State<AppState>, Json(req): Json<TaskIdReq>) -> Json<Value> {
    match st.orchestrator.cancel_task_from_board(&req.task_id).await {
        Ok(task) => ok(json!({
            "task_id": task.task_id,
            "short_id": task.short_id,
            "short_ref": task.short_ref(),
            "cancelled": true,
            "task": task,
        })),
        Err(e) => map_tool_result(Err(e)),
    }
}

#[derive(Deserialize)]
struct TaskResumeReq {
    task_id: String,
    #[serde(default)]
    instruction: Option<String>,
}

async fn resume_task(State(st): State<AppState>, Json(req): Json<TaskResumeReq>) -> Json<Value> {
    let clean_ref = req.task_id.trim();
    if clean_ref.is_empty() {
        return err(400, "缺少目标任务编号");
    }
    if let Some(ref inst) = req.instruction
        && inst.trim().chars().count() > 4000
    {
        return err(400, "续跑补充说明请控制在 4000 字以内");
    }
    match st
        .orchestrator
        .resume_task_from_board(clean_ref, req.instruction.as_deref())
    {
        Ok(outcome) => ok(json!({
            "task_id": outcome.task.task_id,
            "short_id": outcome.task.short_id,
            "short_ref": outcome.task.short_ref(),
            "resumed": true,
            "reused_session": outcome.reused_session,
            "session_id": outcome.task.worker_session_id,
            "task": outcome.task,
        })),
        Err(e) => map_tool_result(Err(e)),
    }
}

#[derive(Deserialize)]
struct TaskBoardMoveReq {
    task_id: String,
    action: String,
    #[serde(default)]
    target_order: Option<f64>,
    #[serde(default)]
    target_column: Option<String>,
}

fn task_board_column(task: &Task) -> &'static str {
    if task.archived {
        return "archived";
    }
    match task.status.as_str() {
        "queued" => "queued",
        "running" => "running",
        "waiting_approval" | "failed" | "cancelled" => "attention",
        "done" => "done",
        _ => "attention",
    }
}

async fn board_move_task(
    State(st): State<AppState>,
    Json(req): Json<TaskBoardMoveReq>,
) -> Json<Value> {
    let Some(task) = st.store.resolve_task_ref(&req.task_id) else {
        return err(404, "未找到该任务");
    };

    if let Some(order) = req.target_order
        && !order.is_finite()
    {
        return err(400, "排序权重必须是有限数字");
    }

    match req.action.trim() {
        "reorder" => {
            if let Some(ref target_col) = req.target_column
                && target_col.trim() != task_board_column(&task)
            {
                return err(409, "不允许通过排序请求跨栏强改任务状态");
            }
            let updated = st
                .store
                .update_task_board_state(&task.task_id, req.target_order, None)
                .unwrap_or(task);
            st.bus.publish("task_updated", &updated);
            ok(json!({ "task": updated }))
        }
        "archive" | "unarchive" => {
            match st.store.queue_task_archive(&task.task_id,req.action=="archive",&Uuid::new_v4().to_string()) {
                Ok(sync)=> {let updated=st.store.get_task(&task.task_id).unwrap_or(task);st.bus.publish("task_updated",&updated);st.archive_sync.wake();ok(json!({"task":updated,"archive_sync":sync}))},
                Err(e)=>map_tool_result(Err(e))
            }
        }
        "approve" | "reject" => err(409, "请从审批列表查看具体单据，不能按任务直接决定"),
        "cancel" => match st.orchestrator.cancel_task_from_board(&task.task_id).await {
            Ok(updated) => ok(json!({ "task": updated, "cancelled": true })),
            Err(e) => map_tool_result(Err(e)),
        },
        "retry" => match st.orchestrator.retry_task(&task.task_id) {
            Ok(new_task) => ok(json!({ "task": task, "retried_task": new_task })),
            Err(e) => map_tool_result(Err(e)),
        },
        other => err(400, format!("不支持的看板流转动作: {other}")),
    }
}

#[derive(Deserialize)]
struct TaskRenameReq {
    task_id: String,
    title: String,
}

async fn rename_task(
    State(st): State<AppState>,
    Json(req): Json<TaskRenameReq>,
) -> Json<Value> {
    let clean: String = req.title.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return err(400, "任务标题不能为空");
    }
    if clean.chars().count() > 80 {
        return err(400, "任务标题请控制在 80 字以内");
    }
    let Some(updated) = st.store.rename_task_title(&req.task_id, &clean) else {
        return err(404, "未找到该任务");
    };
    st.bus.publish("task_updated", &updated);
    ok(json!({ "task": updated }))
}

#[derive(Deserialize)]
struct TaskSteerReq {
    task_id: String,
    instruction: String,
}

async fn steer_task(State(st): State<AppState>, Json(req): Json<TaskSteerReq>) -> Json<Value> {
    let clean = req.instruction.trim();
    if clean.is_empty() {
        return err(400, "纠偏指令不能为空");
    }
    let Some(task) = st.store.resolve_task_ref(&req.task_id) else {
        return err(404, "未找到该任务");
    };
    if !matches!(task.status.as_str(), "queued" | "running") {
        return err(409, "仅排队中或进行中的任务支持中途纠偏");
    }
    if !st
        .workers
        .steer_task(&task.task_id, clean, TrustTier::Owner, st.store.load_settings())
    {
        return err(409, "纠偏失败：任务不可调整或受中枢串行锁限制");
    }
    let fresh = st.store.get_task(&task.task_id).unwrap_or(task);
    ok(json!({ "task": fresh, "steered": true }))
}

#[derive(Deserialize)]
struct TaskImagesQuery {
    task_id: String,
}

#[derive(Deserialize)]
struct TaskImageQuery {
    task_id: String,
    index: usize,
}

pub(crate) fn task_image_blocked_roots(st: &AppState) -> Vec<PathBuf> {
    let mut roots = haro_core::resolve_runtime_paths().sensitive_roots();
    roots.push(st.memory.memory_path().to_path_buf());
    roots.push(st.memory.backup_path());
    if let Some(ref vroot) = st.vault_root {
        roots.extend(haro_core::VaultPaths::from_root(vroot).sensitive_roots());
    } else {
        for sensitive_item in [
            "state.db",
            "state.db-wal",
            "state.db-shm",
            "config.json",
            "backups",
            "vault-pointer.json",
        ] {
            roots.push(st.data_dir.join(sensitive_item));
        }
        if st.cache_dir != st.data_dir {
            roots.push(st.cache_dir.clone());
        }
    }
    roots
}

fn load_validated_task_images(
    task: &Task,
    settings: &AppSettings,
    blocked_roots: &[PathBuf],
) -> Vec<haro_channels::ValidatedImage> {
    collect_task_image_paths(task, settings, 12)
        .into_iter()
        .filter_map(|p| {
            haro_channels::validate_image_path_and_load(&p.to_string_lossy(), blocked_roots).ok()
        })
        .collect()
}

async fn list_task_images(
    State(st): State<AppState>,
    Query(q): Query<TaskImagesQuery>,
) -> Json<Value> {
    let Some(task) = st.store.resolve_task_ref(&q.task_id) else {
        return err(404, "未找到该任务");
    };
    let settings = st.store.load_settings();
    let blocked_roots = task_image_blocked_roots(&st);
    let task_id = task.task_id.clone();
    let task_for_scan = task.clone();
    let validated = tokio::task::spawn_blocking(move || {
        load_validated_task_images(&task_for_scan, &settings, &blocked_roots)
    })
    .await
    .unwrap_or_default();

    let items: Vec<Value> = validated
        .into_iter()
        .enumerate()
        .map(|(idx, img)| {
            json!({
                "index": idx,
                "file_name": img.filename,
                "file_path": img.canonical_path.to_string_lossy(),
                "format": img.format.as_str(),
                "size_bytes": img.size_bytes,
                "url": format!("/api/tasks/image?task_id={}&index={idx}", task_id),
            })
        })
        .collect();
    ok(json!({ "task_id": task_id, "items": items }))
}

async fn get_task_image(
    State(st): State<AppState>,
    Query(q): Query<TaskImageQuery>,
) -> impl axum::response::IntoResponse {
    use axum::http::{header, StatusCode};

    let Some(task) = st.store.resolve_task_ref(&q.task_id) else {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            b"task not found".to_vec(),
        );
    };
    let settings = st.store.load_settings();
    let blocked_roots = task_image_blocked_roots(&st);
    let index = q.index;
    let loaded = tokio::task::spawn_blocking(move || {
        load_validated_task_images(&task, &settings, &blocked_roots)
            .into_iter()
            .nth(index)
    })
    .await;

    match loaded {
        Ok(Some(img)) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, img.mime_type)],
            img.bytes,
        ),
        _ => (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            b"image unavailable".to_vec(),
        ),
    }
}

fn validate_open_workspace_dir(raw_path: &str, blocked_roots: &[PathBuf]) -> Result<PathBuf> {
    let expanded = haro_hub::worker_pool::expand_tilde(raw_path);
    let trimmed = expanded.trim();
    if trimmed.is_empty() {
        anyhow::bail!("400:任务目录为空");
    }
    let p = Path::new(trimmed);
    if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
        anyhow::bail!("403:仅允许打开本机绝对路径目录");
    }
    let canon = std::fs::canonicalize(p).map_err(|_| anyhow::anyhow!("404:任务目录不存在"))?;
    if !canon.is_dir() {
        anyhow::bail!("400:目标路径不是目录");
    }
    for comp in canon.components() {
        if let Component::Normal(part) = comp {
            let s = part.to_string_lossy();
            if matches!(
                s.as_ref(),
                ".ssh" | ".gnupg" | ".wecom-digital-employee-rs" | ".haro-vault.json"
            ) {
                anyhow::bail!("403:出于安全策略，禁止直接打开系统敏感目录");
            }
        }
    }
    for root in blocked_roots {
        if let Ok(root_canon) = std::fs::canonicalize(root)
            && canon.starts_with(&root_canon)
        {
            anyhow::bail!("403:出于安全策略，禁止打开数据目录");
        }
    }
    const SYSTEM_BLOCKED: &[&str] = &["/etc", "/private/etc", "/System", "/var/root", "/Library/Keychains"];
    for prefix in SYSTEM_BLOCKED {
        if canon.starts_with(Path::new(prefix)) {
            anyhow::bail!("403:出于安全策略，禁止打开系统敏感目录");
        }
    }
    Ok(canon)
}

async fn open_task_workspace(
    State(st): State<AppState>,
    Json(req): Json<TaskIdReq>,
) -> Json<Value> {
    let Some(task) = st.store.resolve_task_ref(&req.task_id) else {
        return err(404, "未找到该任务");
    };
    let blocked_roots = task_image_blocked_roots(&st);
    let canon = match validate_open_workspace_dir(&task.workspace_path, &blocked_roots) {
        Ok(dir) => dir,
        Err(e) => return map_tool_result(Err(e)),
    };
    #[cfg(target_os = "macos")]
    {
        if let Err(e) = std::process::Command::new("open").arg(&canon).spawn() {
            return err(500, format!("打开 Finder 失败: {e}"));
        }
    }
    #[cfg(target_os = "windows")]
    {
        let raw = canon.to_string_lossy();
        let display_path = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
        if let Err(e) = std::process::Command::new("explorer.exe")
            .arg(display_path)
            .spawn()
        {
            return err(500, format!("打开资源管理器失败: {e}"));
        }
    }
    ok(json!({ "opened": true, "workspace_path": canon.to_string_lossy() }))
}

#[derive(Deserialize)]
struct PickDirectoryReq {
    #[serde(default)]
    initial_path: Option<String>,
    #[serde(default)]
    target: Option<String>,
}

fn picker_prompt_for_target(target: Option<&str>) -> &'static str {
    match target.unwrap_or("").trim() {
        "orchestrator_workspace" => "选择总管会话目录",
        "tasks_workspace_root" => "选择后台任务目录",
        "repositories_root" => "选择业务仓库根目录",
        _ => "选择工作空间总目录",
    }
}

fn resolve_picker_initial_dir(raw: Option<&str>, fallback_home: Option<&str>) -> Option<PathBuf> {
    if let Some(r) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        let expanded = haro_hub::worker_pool::expand_tilde(r);
        let p = Path::new(&expanded);
        if p.is_absolute() && !p.components().any(|c| matches!(c, Component::ParentDir)) {
            let mut cur: Option<&Path> = Some(p);
            while let Some(dir) = cur {
                if dir.is_dir()
                    && let Ok(canon) = std::fs::canonicalize(dir)
                    && canon.is_dir()
                {
                    return Some(canon);
                }
                cur = dir.parent();
            }
        }
    }
    fallback_home
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .and_then(|p| std::fs::canonicalize(p).ok())
        .filter(|p| p.is_dir())
}

#[cfg(any(test, target_os = "macos"))]
fn parse_osascript_folder_result(
    success: bool,
    stdout: &str,
    stderr: &str,
) -> Result<Option<String>> {
    if !success {
        let err_text = stderr.trim();
        if err_text.contains("(-128)")
            || err_text.contains("User canceled")
            || err_text.contains("用户已取消")
        {
            return Ok(None);
        }
        anyhow::bail!(
            "{}",
            if err_text.is_empty() {
                "调起系统文件夹选择器失败".to_string()
            } else {
                format!("调起系统文件夹选择器失败: {err_text}")
            }
        );
    }
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let clean = if trimmed.len() > 1 {
        trimmed.trim_end_matches('/').to_string()
    } else {
        trimmed.to_string()
    };
    Ok(Some(clean))
}

#[cfg(any(target_os = "macos", test))]
const MACOS_PICK_DIR_APPLESCRIPT: &str = r#"on run argv
  set promptText to item 1 of argv
  set hasInit to false
  if (count of argv) > 1 then
    set rawPath to item 2 of argv
    if rawPath is not "" then
      try
        set initAlias to POSIX file rawPath as alias
        set hasInit to true
      end try
    end if
  end if
  activate
  if hasInit then
    return POSIX path of (choose folder with prompt promptText default location initAlias)
  else
    return POSIX path of (choose folder with prompt promptText)
  end if
end run"#;

static DIRECTORY_PICKER_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> =
    std::sync::OnceLock::new();

fn try_lock_directory_picker() -> Option<tokio::sync::MutexGuard<'static, ()>> {
    DIRECTORY_PICKER_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .try_lock()
        .ok()
}

#[cfg(target_os = "macos")]
async fn pick_directory_macos(prompt_text: &str, initial_dir: Option<&Path>) -> Result<Option<String>> {
    let mut cmd = tokio::process::Command::new("osascript");
    cmd.arg("-e")
        .arg(MACOS_PICK_DIR_APPLESCRIPT)
        .arg(prompt_text)
        .kill_on_drop(true);
    if let Some(dir) = initial_dir {
        cmd.arg(dir);
    }
    let output = tokio::time::timeout(std::time::Duration::from_secs(120), cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("等待文件夹选择超时，请重试"))?
        .map_err(|e| anyhow::anyhow!("调起系统文件夹选择器失败: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    parse_osascript_folder_result(output.status.success(), &stdout, &stderr)
}

#[cfg(target_os = "windows")]
async fn pick_directory_windows(prompt_text: &str, initial_dir: Option<&Path>) -> Result<Option<String>> {
    let escaped_prompt = prompt_text.replace('\'', "''");
    let init_line = initial_dir
        .map(|p| {
            let raw = p.to_string_lossy();
            let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw).replace('\'', "''");
            format!("$dlg.SelectedPath = '{clean}';")
        })
        .unwrap_or_default();
    let script = format!(
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
         Add-Type -AssemblyName System.Windows.Forms; \
         $dlg = New-Object System.Windows.Forms.FolderBrowserDialog; \
         $dlg.Description = '{escaped_prompt}'; \
         $dlg.ShowNewFolderButton = $true; \
         {init_line} \
         $owner = New-Object System.Windows.Forms.Form; \
         $owner.TopMost = $true; \
         if ($dlg.ShowDialog($owner) -eq [System.Windows.Forms.DialogResult]::OK) {{ \
           [Console]::Out.Write($dlg.SelectedPath) \
         }}"
    );
    let mut cmd = tokio::process::Command::new("powershell.exe");
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.args(["-NoProfile", "-NonInteractive", "-STA", "-Command", &script])
        .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(120), cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("等待文件夹选择超时，请重试"))?
        .map_err(|e| anyhow::anyhow!("调起系统文件夹选择器失败: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("调起系统文件夹选择器失败: {}", stderr.trim());
    }
    let selected = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if selected.is_empty() {
        Ok(None)
    } else {
        Ok(Some(selected))
    }
}

async fn pick_directory(Json(req): Json<PickDirectoryReq>) -> Json<Value> {
    let Some(_picker_guard) = try_lock_directory_picker() else {
        return err(409, "已有系统文件夹选择框正在打开，请先完成或取消当前选择");
    };
    #[cfg(target_os = "macos")]
    {
        let prompt_text = picker_prompt_for_target(req.target.as_deref());
        let home_env = haro_core::host_home_dir().map(|p| p.to_string_lossy().to_string());
        let initial_dir =
            resolve_picker_initial_dir(req.initial_path.as_deref(), home_env.as_deref());
        match pick_directory_macos(prompt_text, initial_dir.as_deref()).await {
            Ok(Some(path)) => ok(json!({ "cancelled": false, "path": path })),
            Ok(None) => ok(json!({ "cancelled": true, "path": Value::Null })),
            Err(e) => err(500, e.to_string()),
        }
    }
    #[cfg(target_os = "windows")]
    {
        let prompt_text = picker_prompt_for_target(req.target.as_deref());
        let home_env = haro_core::host_home_dir().map(|p| p.to_string_lossy().to_string());
        let initial_dir =
            resolve_picker_initial_dir(req.initial_path.as_deref(), home_env.as_deref());
        match pick_directory_windows(prompt_text, initial_dir.as_deref()).await {
            Ok(Some(path)) => ok(json!({ "cancelled": false, "path": path })),
            Ok(None) => ok(json!({ "cancelled": true, "path": Value::Null })),
            Err(e) => err(500, e.to_string()),
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = req;
        err(400, "当前运行环境暂不支持系统文件夹弹窗，请直接输入目录路径")
    }
}

#[derive(Deserialize)]
struct ApprovalReviewReq {
    approval_id: String,
}

async fn review_approval(
    State(st): State<AppState>,
    Json(req): Json<ApprovalReviewReq>,
) -> Json<Value> {
    map_tool_result(st.orchestrator.desktop_review(&req.approval_id))
}

#[derive(Deserialize)]
struct ApprovalDecideReq {
    approval_id: String,
    code: String,
    approve: bool,
}

async fn decide_approval(
    State(st): State<AppState>,
    Json(req): Json<ApprovalDecideReq>,
) -> Json<Value> {
    map_tool_result(
        st.orchestrator
            .desktop_decide(&req.approval_id, &req.code, req.approve)
            .await,
    )
}

#[derive(Deserialize)]
struct SkillUpdateReq {
    candidate_id: String,
    skill_name: String,
    markdown_content: String,
    #[serde(default)]
    reason: Option<String>,
}

async fn update_skill(State(st): State<AppState>, Json(req): Json<SkillUpdateReq>) -> Json<Value> {
    match st.evolution.update_skill_draft(
        &req.candidate_id,
        &req.skill_name,
        &req.markdown_content,
        req.reason.as_deref(),
    ) {
        Ok(Some(item)) => ok(json!({ "skill_candidate": item })),
        Ok(None) => err(404, "技能草稿不存在"),
        Err(e) => err(400, e.to_string()),
    }
}

#[derive(Deserialize)]
struct SkillDecideReq {
    candidate_id: String,
    approve: bool,
    #[serde(default)]
    skill_name: Option<String>,
    #[serde(default)]
    markdown_content: Option<String>,
}

async fn decide_skill(State(st): State<AppState>, Json(req): Json<SkillDecideReq>) -> Json<Value> {
    match st.evolution.decide_skill(
        &req.candidate_id,
        req.approve,
        req.skill_name.as_deref(),
        req.markdown_content.as_deref(),
    ) {
        Ok(Some(item)) => ok(json!({ "skill_candidate": item })),
        Ok(None) => err(404, "技能草稿不存在或已审核"),
        Err(e) => err(400, e.to_string()),
    }
}

#[derive(Deserialize)]
struct SkillDeleteReq {
    candidate_id: String,
}

async fn delete_skill(State(st): State<AppState>, Json(req): Json<SkillDeleteReq>) -> Json<Value> {
    let clean = req.candidate_id.trim();
    if clean.is_empty() {
        return err(400, "缺少技能草稿编号");
    }
    match st.store.delete_skill_candidate(clean) {
        Ok(true) => {}
        Ok(false) => return err(404, "技能记录不存在"),
        Err(e) => return err(500, format!("删除技能记录失败：{e}")),
    }
    st.bus.publish(
        "skill_candidate_deleted",
        &json!({ "candidate_id": clean }),
    );
    ok(json!({ "deleted": true, "candidate_id": clean }))
}

#[derive(Deserialize)]
struct MemoryReq {
    content: String,
}

async fn save_memory(State(st): State<AppState>, Json(req): Json<MemoryReq>) -> Json<Value> {
    if let Err(e) = st.memory.write_raw(&req.content) {
        return err(500, e.to_string());
    }
    let warnings = st.memory.unrecognized_headings(&req.content);
    st.bus
        .publish("memory_updated", &json!({ "manual": true, "warnings": warnings }));
    ok(json!({ "saved": true, "warnings": warnings }))
}

#[derive(Deserialize)]
struct BulletinCreateReq {
    summary: String,
}

async fn create_bulletin(
    State(st): State<AppState>,
    Json(req): Json<BulletinCreateReq>,
) -> Json<Value> {
    let clean = req.summary.trim();
    if clean.is_empty() {
        return err(400, "黑板报内容不能为空");
    }
    match st.store.add_bulletin("owner_app", clean, "internal") {
        Ok(b) => {
            st.bus.publish("bulletin_created", &b);
            ok(json!({ "bulletin": b }))
        }
        Err(e) => err(500, e.to_string()),
    }
}

#[derive(Deserialize)]
struct BulletinDeleteReq {
    bulletin_id: i64,
}

async fn delete_bulletin(
    State(st): State<AppState>,
    Json(req): Json<BulletinDeleteReq>,
) -> Json<Value> {
    if !st.store.delete_bulletin(req.bulletin_id) {
        return err(404, "黑板报记录不存在");
    }
    st.bus
        .publish("bulletin_deleted", &json!({ "id": req.bulletin_id }));
    ok(json!({ "deleted": true }))
}

#[derive(Deserialize)]
struct SimulatorReq {
    chat_type: ChatType,
    chat_id: String,
    chat_display_name: String,
    sender_id: String,
    sender_name: String,
    trust_tier: TrustTier,
    content: String,
    #[serde(default)]
    is_mentioned: bool,
    #[serde(default)]
    bot_id: Option<String>,
}

async fn send_simulator(
    State(st): State<AppState>,
    Json(req): Json<SimulatorReq>,
) -> Json<Value> {
    let chat_id = req.chat_id.trim().to_string();
    if !chat_id.starts_with("sim_") {
        return err(
            400,
            "本地联调窗口 ID 必须以 sim_ 开头，避免污染真实企微会话",
        );
    }
    let sender_id = {
        let trimmed = req.sender_id.trim();
        if trimmed.is_empty() {
            "sim_owner".to_string()
        } else {
            trimmed.to_string()
        }
    };
    let msg = InboundMessage {
        images: vec![],
        attachments: vec![],
        quote: None,
        direct_sent_ms: None,
        msg_uid: format!("sim-{}", Uuid::new_v4().simple()),
        channel: "simulator".into(),
        bot_id: req.bot_id,
        channel_id: None,
        chat_type: req.chat_type,
        chat_id,
        sender_id,
        sender_name: req.sender_name,
        content: req.content,
        is_mentioned: req.is_mentioned,
        explicit_trust_tier: Some(req.trust_tier),
        chat_display_name: Some(req.chat_display_name),
    };
    ok(st.orchestrator.ingest(msg, true).await)
}

// ---------- MCP (/api/hub/*) Handlers ----------

#[derive(Deserialize)]
struct HubSpawnReq {
    session_key: String,
    title: String,
    prompt: String,
    #[serde(default)]
    worker_engine: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    reasoning_effort: Option<String>,
    #[serde(default)]
    workspace_path: Option<String>,
    classification: Option<Value>,
    context_mode: Option<String>,
    #[serde(default)]
    owner_turn_token: Option<String>,
    #[serde(default)]
    turn_token: Option<String>,
}

async fn hub_spawn_task(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
    ext: Option<axum::Extension<catalog::McpSocketTransport>>,
    Json(req): Json<HubSpawnReq>,
) -> Json<Value> {
    let tok = req
        .turn_token
        .as_deref()
        .or(req.owner_turn_token.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            headers
                .get("x-haro-turn-token")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    if !catalog::authorize_hub_tool(
        &st,
        &headers,
        ext.as_ref().map(|e| &e.0),
        &req.session_key,
        tok,
        req.classification.is_some(),
        false,
    ) {
        return err(403, "缺少合法的会话核验凭证或跨窗口越权调用已拦截");
    }
    map_tool_result(
        st.orchestrator
            .tool_spawn_task_with_model_and_token_async(
                &req.session_key,
                &req.title,
                &req.prompt,
                req.worker_engine.as_deref(),
                req.model.as_deref(),
                req.reasoning_effort.as_deref(),
                req.workspace_path.as_deref(),
                req.classification.as_ref(),
                req.context_mode.as_deref(),
                tok,
            )
            .await,
    )
}

#[derive(Deserialize)]
struct HubTaskRefReq {
    session_key: String,
    task_id: String,
    #[serde(default)]
    turn_token: Option<String>,
}

async fn hub_subscribe_task(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
    ext: Option<axum::Extension<catalog::McpSocketTransport>>,
    Json(req): Json<HubTaskRefReq>,
) -> Json<Value> {
    if !catalog::authorize_hub_tool(
        &st,
        &headers,
        ext.as_ref().map(|e| &e.0),
        &req.session_key,
        req.turn_token.as_deref(),
        false,
        false,
    ) {
        return err(403, "缺少合法的会话核验凭证或跨窗口越权调用已拦截");
    }
    map_tool_result(
        st.orchestrator
            .tool_subscribe_task(&req.session_key, &req.task_id),
    )
}

#[derive(Deserialize)]
struct HubSteerReq {
    session_key: String,
    task_id: String,
    instruction: String,
    #[serde(default)]
    turn_token: Option<String>,
}

async fn hub_steer_task(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
    ext: Option<axum::Extension<catalog::McpSocketTransport>>,
    Json(req): Json<HubSteerReq>,
) -> Json<Value> {
    if !catalog::authorize_hub_tool(
        &st,
        &headers,
        ext.as_ref().map(|e| &e.0),
        &req.session_key,
        req.turn_token.as_deref(),
        false,
        false,
    ) {
        return err(403, "缺少合法的会话核验凭证或跨窗口越权调用已拦截");
    }
    map_tool_result(st.orchestrator.tool_steer_task(
        &req.session_key,
        &req.task_id,
        &req.instruction,
    ))
}

async fn hub_cancel_task(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
    ext: Option<axum::Extension<catalog::McpSocketTransport>>,
    Json(req): Json<HubTaskRefReq>,
) -> Json<Value> {
    if !catalog::authorize_hub_tool(
        &st,
        &headers,
        ext.as_ref().map(|e| &e.0),
        &req.session_key,
        req.turn_token.as_deref(),
        false,
        false,
    ) {
        return err(403, "缺少合法的会话核验凭证或跨窗口越权调用已拦截");
    }
    map_tool_result(
        st.orchestrator
            .tool_cancel_task(&req.session_key, &req.task_id)
            .await,
    )
}

#[derive(Deserialize)]
struct HubResumeReq {
    session_key: String,
    task_id: String,
    #[serde(default)]
    instruction: Option<String>,
    #[serde(default)]
    turn_token: Option<String>,
}

async fn hub_resume_task(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
    ext: Option<axum::Extension<catalog::McpSocketTransport>>,
    Json(req): Json<HubResumeReq>,
) -> Json<Value> {
    if !catalog::authorize_hub_tool(
        &st,
        &headers,
        ext.as_ref().map(|e| &e.0),
        &req.session_key,
        req.turn_token.as_deref(),
        false,
        false,
    ) {
        return err(403, "缺少合法的会话核验凭证或跨窗口越权调用已拦截");
    }
    map_tool_result(st.orchestrator.tool_resume_task(
        &req.session_key,
        &req.task_id,
        req.instruction.as_deref(),
    ))
}

#[derive(Deserialize)]
struct HubBulletinReq {
    session_key: String,
    summary: String,
    #[serde(default)]
    turn_token: Option<String>,
}

async fn hub_add_bulletin(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
    ext: Option<axum::Extension<catalog::McpSocketTransport>>,
    Json(req): Json<HubBulletinReq>,
) -> Json<Value> {
    if !catalog::authorize_hub_tool(
        &st,
        &headers,
        ext.as_ref().map(|e| &e.0),
        &req.session_key,
        req.turn_token.as_deref(),
        false,
        false,
    ) {
        return err(403, "缺少合法的会话核验凭证或跨窗口越权调用已拦截");
    }
    map_tool_result(
        st.orchestrator
            .tool_add_bulletin(&req.session_key, &req.summary),
    )
}

#[derive(Deserialize)]
struct HubApprovalReq {
    session_key: String,
    action_type: String,
    summary: String,
    prompt: String,
    #[serde(default)]
    target_task_id: Option<String>,
    #[serde(default)]
    turn_token: Option<String>,
}

async fn hub_request_approval(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
    ext: Option<axum::Extension<catalog::McpSocketTransport>>,
    Json(req): Json<HubApprovalReq>,
) -> Json<Value> {
    if !catalog::authorize_hub_tool(
        &st,
        &headers,
        ext.as_ref().map(|e| &e.0),
        &req.session_key,
        req.turn_token.as_deref(),
        false,
        false,
    ) {
        return err(403, "缺少合法的会话核验凭证或跨窗口越权调用已拦截");
    }
    map_tool_result(
        st.orchestrator
            .tool_request_approval(
                &req.session_key,
                &req.action_type,
                &req.summary,
                &req.prompt,
                req.target_task_id.as_deref(),
                req.turn_token.as_deref(),
            )
            .await,
    )
}

#[derive(Deserialize)]
struct HubSearchReq {
    session_key: String,
    query: String,
    #[serde(default)]
    turn_token: Option<String>,
    #[serde(default)]
    owner_turn_token: Option<String>,
}

async fn hub_search_history(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
    ext: Option<axum::Extension<catalog::McpSocketTransport>>,
    Json(req): Json<HubSearchReq>,
) -> Json<Value> {
    let tok = req.turn_token.as_deref().or(req.owner_turn_token.as_deref());
    if !catalog::authorize_hub_tool(
        &st,
        &headers,
        ext.as_ref().map(|e| &e.0),
        &req.session_key,
        tok,
        true,
        false,
    ) {
        return err(403, "缺少合法的主人总管核验凭证或跨窗口越权调用已拦截");
    }
    map_tool_result(
        st.orchestrator
            .tool_search_history(&req.session_key, &req.query),
    )
}

#[derive(Deserialize)]
struct HubLessonReq {
    session_key: String,
    lesson: String,
    #[serde(default)]
    turn_token: Option<String>,
    #[serde(default)]
    owner_turn_token: Option<String>,
}

async fn hub_record_lesson(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
    ext: Option<axum::Extension<catalog::McpSocketTransport>>,
    Json(req): Json<HubLessonReq>,
) -> Json<Value> {
    let tok = req.turn_token.as_deref().or(req.owner_turn_token.as_deref());
    if !catalog::authorize_hub_tool(
        &st,
        &headers,
        ext.as_ref().map(|e| &e.0),
        &req.session_key,
        tok,
        true,
        false,
    ) {
        return err(403, "缺少合法的主人总管核验凭证或跨窗口越权调用已拦截");
    }
    map_tool_result(
        st.orchestrator
            .tool_record_lesson(&req.session_key, &req.lesson)
            .await,
    )
}

#[derive(Deserialize)]
struct HubSendImageReq {
    session_key: String,
    image_path: String,
    #[serde(default)]
    caption: Option<String>,
    #[serde(default)]
    turn_token: Option<String>,
    #[serde(default)]
    owner_turn_token: Option<String>,
}

async fn hub_list_groups(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
    ext: Option<axum::Extension<catalog::McpSocketTransport>>,
    Json(q): Json<Value>,
) -> Json<Value> {
    let key = q["session_key"].as_str().unwrap_or_default();
    let tok = q["turn_token"].as_str().or(q["owner_turn_token"].as_str())
        .or_else(|| headers.get("x-haro-turn-token").and_then(|v| v.to_str().ok()));
    if !catalog::authorize_hub_tool(&st, &headers, ext.as_ref().map(|e| &e.0), key, tok, false, false) {
        return err(403, "缺少本轮会话授权");
    }
    map_tool_result(st.orchestrator.group_tool(key, tok, &q, false).await)
}

async fn hub_send_group_message(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
    ext: Option<axum::Extension<catalog::McpSocketTransport>>,
    Json(q): Json<Value>,
) -> Json<Value> {
    let key = q["session_key"].as_str().unwrap_or_default();
    let tok = q["turn_token"].as_str().or(q["owner_turn_token"].as_str())
        .or_else(|| headers.get("x-haro-turn-token").and_then(|v| v.to_str().ok()));
    if !catalog::authorize_hub_tool(&st, &headers, ext.as_ref().map(|e| &e.0), key, tok, false, false) {
        return err(403, "缺少本轮会话授权");
    }
    map_tool_result(st.orchestrator.group_tool(key, tok, &q, true).await)
}

async fn hub_send_image(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
    ext: Option<axum::Extension<catalog::McpSocketTransport>>,
    Json(req): Json<HubSendImageReq>,
) -> Json<Value> {
    let tok = req
        .turn_token
        .as_deref()
        .or(req.owner_turn_token.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            headers
                .get("x-haro-turn-token")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    if !catalog::authorize_hub_tool(
        &st,
        &headers,
        ext.as_ref().map(|e| &e.0),
        &req.session_key,
        tok,
        false,
        true,
    ) {
        return err(403, "缺少合法的发图会话核验凭证或跨窗口越权调用已拦截");
    }
    map_tool_result(
        st.orchestrator
            .tool_send_image_with_turn_token(
                &req.session_key,
                &req.image_path,
                req.caption.as_deref(),
                tok,
            )
            .await,
    )
}

#[derive(Deserialize)]
struct HubSetContactAliasReq {
    session_key: String,
    target: String,
    display_name: String,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    turn_token: Option<String>,
    #[serde(default)]
    owner_turn_token: Option<String>,
}

async fn hub_set_contact_alias(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
    ext: Option<axum::Extension<catalog::McpSocketTransport>>,
    Json(req): Json<HubSetContactAliasReq>,
) -> Json<Value> {
    let tok = req.turn_token.as_deref().or(req.owner_turn_token.as_deref());
    if !catalog::authorize_hub_tool(
        &st,
        &headers,
        ext.as_ref().map(|e| &e.0),
        &req.session_key,
        tok,
        true,
        false,
    ) {
        return err(403, "缺少合法的主人总管核验凭证或跨窗口越权调用已拦截");
    }
    map_tool_result(st.orchestrator.tool_set_contact_alias(
        &req.session_key,
        &req.target,
        &req.display_name,
        req.note.as_deref(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use haro_hub::HeuristicOnlyDistiller;

    pub(super) fn test_app_state() -> (AppState, PathBuf) {
        let tmp = std::env::temp_dir().join(format!(
            "haro-server-test-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let store = Arc::new(Store::open(&tmp.join("state.db")).unwrap());
        let settings = AppSettings {
            skills_install_root: tmp.join("skills").to_string_lossy().to_string(),
            tasks_workspace_root: tmp.join("tasks").to_string_lossy().to_string(),
            ..Default::default()
        };
        store.save_settings(&settings).unwrap();

        let memory = Arc::new(MemoryStore::new(tmp.join("MEMORY.md"), tmp.join("skills")));
        let bus = EventBus::new(32);
        let registry = HarnessRegistry::with_defaults();
        let channels = ChannelManager::new();
        let workers = WorkerPool::new(store.clone(), memory.clone(), registry.clone(), bus.clone());
        let evolution = EvolutionEngine::with_distiller(
            store.clone(),
            memory.clone(),
            bus.clone(),
            Arc::new(HeuristicOnlyDistiller),
        );
        let orchestrator = Orchestrator::new(
            store.clone(),
            memory.clone(),
            registry.clone(),
            channels.clone(),
            workers.clone(),
            evolution.clone(),
            bus.clone(),
        );
        let archive_sync = haro_hub::ArchiveSyncService::new(store.clone(),registry.clone(),workers.clone(),bus.clone());
        let maintenance = haro_hub::SpaceGovernanceService::new(
            store.clone(),
            workers.clone(),
            archive_sync.clone(),
            bus.clone(),
            tmp.clone(),
        );
        let state = AppState {
            inbound_order: Default::default(),
            local_access_token: Arc::new("test-local-token".into()),
            codex_owner_token: Arc::new("test-codex-token".into()),
            mcp_bridge_token: Arc::new("test-mcp-token".into()),
            data_dir: tmp.clone(),
            cache_dir: tmp.clone(),
            vault_root: None,
            hub_url: Arc::new(std::sync::RwLock::new(None)),
            archive_sync,
            maintenance,
            store,
            memory,
            registry,
            channels,
            workers,
            evolution,
            orchestrator,
            bus,
        };
        (state, tmp)
    }

    #[tokio::test]
    async fn inbound_images_preserve_order_and_report_errors_without_secrets() {
        let (state, tmp) = test_app_state();
        state.store.set_kill_switch(true).unwrap();
        let key = (None, "dm:demo".to_owned());
        let (gate, wait) = tokio::sync::oneshot::channel();
        state.inbound_order.lock().unwrap().insert(key, (Uuid::new_v4(), wait));
        let mut msg = InboundMessage {
            attachments:vec![], quote:None,
            images: vec![haro_core::IncomingImage {
                url: "http://127.0.0.1/private".into(), key: Some("secret".into()), quoted: false,
            }],
            direct_sent_ms: None, msg_uid: "first".into(), channel: "wecom".into(),
            bot_id: None, channel_id: None, chat_type: ChatType::Dm, chat_id: "demo".into(),
            sender_id: "demo".into(), sender_name: "demo".into(), content: "看图".into(),
            is_mentioned: true, explicit_trust_tier: None, chat_display_name: None,
        };
        state.inbound_callback()(msg.clone());
        msg.images.clear();
        msg.msg_uid = "second".into();
        state.inbound_callback()(msg.clone());
        msg.chat_id = "other".into();
        msg.msg_uid = "other".into();
        state.inbound_callback()(msg);
        let until_saved = |id: &'static str| async {
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                loop {
                    if let Some(m) = state.store.get_message_by_uid(id) { return m; }
                    tokio::task::yield_now().await;
                }
            }).await.unwrap()
        };
        until_saved("other").await;
        assert!(state.store.get_message_by_uid("second").is_none());
        gate.send(()).unwrap();
        let second = until_saved("second").await;
        let first = until_saved("first").await;
        assert!(first.id < second.id);
        assert_eq!(first.msg_type, "mixed");
        assert_eq!(second.msg_type, "text");
        assert!(haro_channels::incoming::hint(&first).contains("信任范围"));
        assert!(!format!("{first:?}").contains("secret"));
        assert!(!format!("{first:?}").contains("127.0.0.1"));
        drop(state);
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn inbound_kook_image_and_mixed_messages_preview_safely_via_api() {
        let (state, tmp) = test_app_state();
        let kook_dir = tmp.join("kook-images");
        std::fs::create_dir_all(&kook_dir).unwrap();
        let img1_path = kook_dir.join("card-1.png");
        let img2_path = kook_dir.join("card-2.png");
        let png1: Vec<u8> = [
            b"\x89PNG\r\n\x1a\n".as_slice(),
            &13u32.to_be_bytes(),
            b"IHDR",
            &[0u8; 17],
        ]
        .concat();
        let png2: Vec<u8> = [
            b"\x89PNG\r\n\x1a\n".as_slice(),
            &13u32.to_be_bytes(),
            b"IHDR",
            &[1u8; 17],
        ]
        .concat();
        std::fs::write(&img1_path, &png1).unwrap();
        std::fs::write(&img2_path, &png2).unwrap();

        let secret_fake_png = tmp.join("secret.png");
        std::fs::write(&secret_fake_png, &png1).unwrap();

        let meta_mixed = json!({
            "images": [
                { "path": img1_path.to_string_lossy(), "bytes": png1.len(), "mime": "image/png", "quoted": false },
                { "path": img2_path.to_string_lossy(), "bytes": png2.len(), "mime": "image/png", "quoted": false }
            ]
        });
        state
            .store
            .insert_message_with_media(
                "kook-mixed-1",
                "kook",
                ChatType::Dm,
                "kook_3597329697",
                "dm:kook_3597329697",
                "kook_3597329697",
                "Mafty",
                "in",
                "两张截图请看",
                true,
                "mixed",
                Some(&meta_mixed),
            )
            .unwrap();

        let meta_tampered = json!({
            "images": [
                { "path": secret_fake_png.to_string_lossy(), "bytes": png1.len(), "mime": "image/png", "quoted": false }
            ]
        });
        state
            .store
            .insert_message_with_media(
                "kook-tampered-1",
                "kook",
                ChatType::Dm,
                "kook_3597329697",
                "dm:kook_3597329697",
                "kook_3597329697",
                "Mafty",
                "in",
                "【图片】",
                true,
                "image",
                Some(&meta_tampered),
            )
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{addr}");

        let r0 = client
            .get(format!("{base}/api/messages/image?msg_uid=kook-mixed-1&index=0"))
            .send()
            .await
            .unwrap();
        assert_eq!(r0.status(), reqwest::StatusCode::OK);
        assert_eq!(r0.bytes().await.unwrap().as_ref(), png1.as_slice());

        let r1 = client
            .get(format!("{base}/api/messages/image?msg_uid=kook-mixed-1&index=1"))
            .send()
            .await
            .unwrap();
        assert_eq!(r1.status(), reqwest::StatusCode::OK);
        assert_eq!(r1.bytes().await.unwrap().as_ref(), png2.as_slice());

        // 非托管目录文件即使在 data_dir 根目录且是合法 PNG 也必须拒绝
        let r_bad = client
            .get(format!("{base}/api/messages/image?msg_uid=kook-tampered-1&index=0"))
            .send()
            .await
            .unwrap();
        assert_eq!(r_bad.status(), reqwest::StatusCode::FORBIDDEN);

        srv.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn skill_update_decide_and_memory_warnings_api_work_end_to_end() {
        let (state, tmp) = test_app_state();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 创建两份待审核草稿
        let c1 = state
            .store
            .create_skill_candidate(
                "SK-api1",
                "owner-rule-1",
                Some("T-1"),
                "测试提炼原因",
                "---\nname: owner-rule-1\ndescription: 初版说明\n---\n\n# owner-rule-1\n\n1. 步骤一\n",
            )
            .unwrap();
        let c2 = state
            .store
            .create_skill_candidate(
                "SK-api2",
                "owner-rule-2",
                None,
                "待驳回草稿",
                "---\nname: owner-rule-2\ndescription: 测试驳回\n---\n\n# owner-rule-2\n\n1. 步骤\n",
            )
            .unwrap();

        // 非法改名应被 400 拒绝
        let bad_res: Value = client
            .post(format!("{base}/api/skills/update"))
            .json(&json!({
                "candidate_id": c1.candidate_id,
                "skill_name": "Bad_Name",
                "markdown_content": "---\nname: Bad_Name\ndescription: ok\n---\n\nbody"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_res["status_code"], 400);

        // 在线改名 + 批准安装（带校验与 installed_path 回写）
        let good_md = "---\nname: check-db-migration\ndescription: 校验迁移脚本规范\n---\n\n# check-db-migration\n\n1. 核对表字段\n";
        let approve_res: Value = client
            .post(format!("{base}/api/skills/decide"))
            .json(&json!({
                "candidate_id": c1.candidate_id,
                "approve": true,
                "skill_name": "check-db-migration",
                "markdown_content": good_md
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(approve_res["status_code"], 0);
        assert_eq!(approve_res["data"]["skill_candidate"]["status"], "installed");
        assert_eq!(
            approve_res["data"]["skill_candidate"]["skill_name"],
            "check-db-migration"
        );
        let installed_path = approve_res["data"]["skill_candidate"]["installed_path"]
            .as_str()
            .unwrap();
        assert!(PathBuf::from(installed_path).exists());

        // 驳回另一条草稿
        let reject_res: Value = client
            .post(format!("{base}/api/skills/decide"))
            .json(&json!({
                "candidate_id": c2.candidate_id,
                "approve": false
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(reject_res["status_code"], 0);
        assert_eq!(reject_res["data"]["skill_candidate"]["status"], "rejected");

        // 保存含未知章节标题的 MEMORY.md，应返回 warnings
        let mem_res: Value = client
            .post(format!("{base}/api/memory/save"))
            .json(&json!({
                "content": "# 长期记忆\n\n## 对外公开口径\n- 礼貌\n\n## 未标识章节\n- 规则\n"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(mem_res["status_code"], 0);
        assert_eq!(mem_res["data"]["warnings"].as_array().unwrap().len(), 1);

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn local_secret_alone_cannot_send_or_list_groups(){
        let (state,_) = test_app_state();
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("x-haro-token",state.local_access_token.parse().unwrap());
        let q=json!({"session_key":"dm:owner","query":"群","text":"消息"});
        let list=hub_list_groups(State(state.clone()),headers.clone(),None,Json(q.clone())).await;
        let send=hub_send_group_message(State(state),headers,None,Json(q)).await;
        assert_eq!(list.0["status_code"],403);
        assert_eq!(send.0["status_code"],403);
    }

    #[tokio::test]
    async fn hub_send_image_and_preview_endpoint_work_end_to_end() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message as WsMsg;
        use haro_channels::{wecom::WeComChannel, ChannelAdapter, InboundCallback};
        use haro_core::{BotProfile, ChannelKind, HarnessKind};

        let (state, tmp) = test_app_state();
        state
            .store
            .ensure_session("dm:mafty_real", ChatType::Dm, "mafty_real", "主人", TrustTier::Owner)
            .unwrap();
        state
            .store
            .ensure_session("dm:ext_client", ChatType::Dm, "ext_client", "客户", TrustTier::External)
            .unwrap();

        // 1. 启动本地模拟企微 WebSocket 网关并挂载到 ChannelManager
        let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let ws_frames = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let ws_frames_srv = ws_frames.clone();

        let ws_srv = tokio::spawn(async move {
            let (stream, _) = ws_listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let (mut write, mut read) = ws.split();
            while let Some(Ok(msg)) = futures_util::StreamExt::next(&mut read).await {
                let WsMsg::Text(txt) = msg else { continue };
                let frame: Value = serde_json::from_str(&txt).unwrap();
                ws_frames_srv.lock().unwrap().push(frame.clone());
                let cmd = frame.get("cmd").and_then(Value::as_str).unwrap_or("");
                let req_id = frame.pointer("/headers/req_id").and_then(Value::as_str).unwrap_or("");
                let reply = match cmd {
                    "aibot_upload_media_init" => json!({
                        "headers": { "req_id": req_id },
                        "errcode": 0,
                        "body": { "upload_id": "up_e2e_1" }
                    }),
                    "aibot_upload_media_finish" => json!({
                        "headers": { "req_id": req_id },
                        "errcode": 0,
                        "body": { "media_id": "MEDIA_E2E_001" }
                    }),
                    _ => json!({
                        "headers": { "req_id": req_id },
                        "errcode": 0,
                        "errmsg": "ok"
                    }),
                };
                if write.send(WsMsg::Text(reply.to_string().into())).await.is_err() {
                    break;
                }
            }
        });

        let ch = Arc::new(WeComChannel::new_with_url(format!("ws://{ws_addr}")));
        let cb: InboundCallback = Arc::new(|_| {});
        ch.start_bot(
            BotProfile {
                id: "bot-e2e".into(),
                name: "哈罗".into(),
                channel: ChannelKind::WeCom,
                enabled: true,
                app_id: "bot_id".into(),
                secret: "sec".into(),
                owner_user_ids: vec!["mafty_real".into()],
                orchestrator_harness: HarnessKind::Antigravity,
                orchestrator_model: None,
                orchestrator_reasoning_effort: None,
                workspace_root: String::new(),
                orchestrator_workspace: "/tmp".into(),
                default_worker_harness: HarnessKind::Antigravity,
                default_worker_model: None,
                default_worker_reasoning_effort: None,
                tasks_workspace_root: "/tmp".into(),
                repositories_root: String::new(),
                routing_rules: vec![],
                channels: vec![],
                channels_initialized: false,
                permission_groups: vec![],
            },
            cb,
        )
        .await
        .unwrap();
        for _ in 0..40 {
            if ch.is_online() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(ch.is_online());
        let mut img_cfg = state.store.load_settings();
        img_cfg.owner_user_ids = vec!["mafty_real".into()];
        img_cfg.bots.clear();
        img_cfg.ensure_bots();
        state.store.save_settings(&img_cfg).unwrap();
        state
            .channels
            .register_haro_channels("bot-e2e", Some("dm:mafty_real"), ch.clone());

        // 2. 启动本地 Axum Hub 服务
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        let img_path = tmp.join("haro_preview.png");
        let mut png_bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        png_bytes.extend_from_slice(&13u32.to_be_bytes());
        png_bytes.extend_from_slice(b"IHDR");
        png_bytes.extend_from_slice(&[0u8; 17]);
        std::fs::write(&img_path, &png_bytes).unwrap();

        // 外部会话调用 /api/hub/send-image 必须返回 403
        let denied: Value = client
            .post(format!("{base}/api/hub/send-image"))
            .json(&json!({
                "session_key": "dm:ext_client",
                "image_path": img_path.to_string_lossy(),
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(denied["status_code"], 403);

        // 主人私聊调用 /api/hub/send-image 成功上传并发送，且记录到 DB
        let ok_res: Value = client
            .post(format!("{base}/api/hub/send-image"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({
                "session_key": "dm:mafty_real",
                "image_path": img_path.to_string_lossy(),
                "caption": "像素哈罗出图预览"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ok_res["status_code"], 0);
        assert_eq!(ok_res["data"]["sent"], true);
        assert_eq!(ok_res["data"]["media_id"], "MEDIA_E2E_001");
        let msg_uid = ok_res["data"]["msg_uid"].as_str().unwrap();

        // /api/messages/image 预览接口可安全回传图片字节
        let preview_resp = client
            .get(format!("{base}/api/messages/image?msg_uid={msg_uid}"))
            .send()
            .await
            .unwrap();
        assert_eq!(preview_resp.status(), 200);
        assert_eq!(
            preview_resp.headers().get("content-type").and_then(|v| v.to_str().ok()),
            Some("image/png")
        );
        assert_eq!(preview_resp.bytes().await.unwrap().as_ref(), png_bytes.as_slice());

        // 确认 WS 确实发出了 image 帧与说明 markdown 帧
        let sent_cmds: Vec<String> = ws_frames
            .lock()
            .unwrap()
            .iter()
            .filter_map(|f| f.get("cmd").and_then(Value::as_str).map(str::to_string))
            .collect();
        assert!(sent_cmds.contains(&"aibot_upload_media_init".to_string()));
        assert!(sent_cmds.contains(&"aibot_upload_media_chunk".to_string()));
        assert!(sent_cmds.contains(&"aibot_upload_media_finish".to_string()));
        assert_eq!(
            sent_cmds.iter().filter(|c| c.as_str() == "aibot_send_msg").count(),
            2
        );

        ch.stop().await;
        ws_srv.abort();
        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn hub_spawn_task_returns_409_on_concurrent_self_iteration() {
        let (state, tmp) = test_app_state();
        let mut cfg = state.store.load_settings();
        cfg.owner_user_ids = vec!["mafty".into()];
        cfg.bots.clear();
        cfg.ensure_bots();
        state.store.save_settings(&cfg).unwrap();
        let hub_repo = tmp.join("hub-repo");
        std::fs::create_dir_all(&hub_repo).unwrap();
        state.workers.set_hub_repo_root(&hub_repo);
        state
            .store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();
        state
            .store
            .create_task(
                "T-running-self",
                "进行中的中枢改造",
                "修改代码",
                "owner_only",
                haro_core::HarnessKind::Codex,
                hub_repo.to_str().unwrap(),
                "dm:mafty",
                "running",
                "执行中",
            )
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        let res: Value = client
            .post(format!("http://{addr}/api/hub/spawn-task"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({
                "session_key": "dm:mafty",
                "title": "第二个中枢迭代任务",
                "prompt": "再改一次",
                "workspace_path": hub_repo.to_string_lossy(),
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        assert_eq!(res["status_code"], 409);
        let msg = res["status_msg"].as_str().unwrap();
        assert!(msg.contains("T-running-self"));
        assert!(msg.contains("进行中的中枢改造"));

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn kanban_board_move_rename_retry_images_and_workspace_guard_work() {
        let (state, tmp) = test_app_state();
        state
            .store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();

        let task_ws = tmp.join("tasks").join("T-img-task");
        std::fs::create_dir_all(&task_ws).unwrap();
        let img_file = task_ws.join("kanban_preview.png");
        let mut png_bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        png_bytes.extend_from_slice(&13u32.to_be_bytes());
        png_bytes.extend_from_slice(b"IHDR");
        png_bytes.extend_from_slice(&[0u8; 17]);
        std::fs::write(&img_file, &png_bytes).unwrap();

        let t_run = state
            .store
            .create_task(
                "T-20261211-001-aaaa",
                "进行中任务",
                "执行检查",
                "owner_only",
                haro_core::HarnessKind::Antigravity,
                task_ws.to_str().unwrap(),
                "dm:mafty",
                "running",
                "推进中",
            )
            .unwrap();
        let t_done = state
            .store
            .create_task(
                "T-20261211-002-bbbb",
                "已完成带图任务",
                "画草图",
                "owner_only",
                haro_core::HarnessKind::Antigravity,
                task_ws.to_str().unwrap(),
                "dm:mafty",
                "done",
                "完成",
            )
            .unwrap();
        state.store.update_task(
            &t_done.task_id,
            Some("done"),
            Some("完成"),
            Some(&format!("已产出预览图 `{}`", img_file.display())),
            None,
        );
        let t_fail = state
            .store
            .create_task(
                "T-20261211-003-cccc",
                "异常可重试任务",
                "重新核对一下",
                "owner_only",
                haro_core::HarnessKind::Codex,
                task_ws.to_str().unwrap(),
                "dm:mafty",
                "failed",
                "超时失败",
            )
            .unwrap();
        let t_wait = state
            .store
            .create_task(
                "T-20261211-004-dddd",
                "待拍板高危操作",
                "准备发布",
                "owner_only",
                haro_core::HarnessKind::Codex,
                task_ws.to_str().unwrap(),
                "dm:mafty",
                "waiting_approval",
                "待审批",
            )
            .unwrap();
        state
            .store
            .create_approval("AP-1", &t_wait.task_id, "dm:mafty", "deploy", "发布")
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. 禁止非法状态篡改：进行中禁止强拖成 done，进行中禁止归档，已完成禁止重试或中止
        let bad_reorder: Value = client
            .post(format!("{base}/api/tasks/board-move"))
            .json(&json!({ "task_id": t_run.task_id, "action": "reorder", "target_column": "done", "target_order": 1.0 }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_reorder["status_code"], 409);

        let bad_archive_run: Value = client
            .post(format!("{base}/api/tasks/board-move"))
            .json(&json!({ "task_id": "#1", "action": "archive" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_archive_run["status_code"], 409);

        let bad_retry_done: Value = client
            .post(format!("{base}/api/tasks/board-move"))
            .json(&json!({ "task_id": "#2", "action": "retry" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_retry_done["status_code"], 409);

        let bad_cancel_done: Value = client
            .post(format!("{base}/api/tasks/cancel"))
            .json(&json!({ "task_id": "#2" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_cancel_done["status_code"], 409);

        // 2. 支持用短号改标题、同栏排序、归档/还原
        let renamed: Value = client
            .post(format!("{base}/api/tasks/rename"))
            .json(&json!({ "task_id": "#2", "title": "精修草图并验收" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(renamed["status_code"], 0);
        assert_eq!(renamed["data"]["task"]["title"], "精修草图并验收");

        let archived: Value = client
            .post(format!("{base}/api/tasks/board-move"))
            .json(&json!({ "task_id": "#2", "action": "archive" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(archived["status_code"], 0);
        assert_eq!(archived["data"]["task"]["archived"], true);
        assert_eq!(archived["data"]["task"]["status"], "done");

        let unarchived: Value = client
            .post(format!("{base}/api/tasks/board-move"))
            .json(&json!({ "task_id": "#2", "action": "unarchive" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(unarchived["status_code"], 0);
        assert_eq!(unarchived["data"]["task"]["archived"], false);

        // 3. 待拍板批准推进 / 驳回，以及失败任务重试新开一条（原失败记录不变）
        let retried: Value = client
            .post(format!("{base}/api/tasks/board-move"))
            .json(&json!({ "task_id": t_fail.task_id, "action": "retry" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(retried["status_code"], 0);
        assert_eq!(retried["data"]["retried_task"]["short_id"], 5);
        assert_eq!(state.store.get_task(&t_fail.task_id).unwrap().status, "failed");

        let rejected: Value = client
            .post(format!("{base}/api/tasks/board-move"))
            .json(&json!({ "task_id": "#4", "action": "reject" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(rejected["status_code"], 409);
        for path in [
            "approvals/review",
            "approvals/decide",
            "bots/save",
            "settings",
        ] {
            let denied = client
                .post(format!("{base}/api/{path}"))
                .json(&json!({}))
                .send()
                .await
                .unwrap();
            assert_eq!(denied.status(), 401);
        }
        let review: Value = client
            .post(format!("{base}/api/approvals/review"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({"approval_id":"AP-1"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        for expected in [0, 409] {
            let result: Value = client
                .post(format!("{base}/api/approvals/decide"))
                .header("x-haro-token", state.local_access_token.as_str())
                .json(&json!({"approval_id":"AP-1","code":review["data"]["code"],"approve":false}))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(result["status_code"], expected);
        }
        assert_eq!(
            state.store.get_task(&t_wait.task_id).unwrap().status,
            "cancelled"
        );

        // 4. 任务产出图列表与按索引安全回传
        let imgs: Value = client
            .get(format!("{base}/api/tasks/images?task_id=%232"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(imgs["status_code"], 0);
        assert_eq!(imgs["data"]["items"].as_array().unwrap().len(), 1);
        let img_url = imgs["data"]["items"][0]["url"].as_str().unwrap();
        let img_resp = client.get(format!("{base}{img_url}")).send().await.unwrap();
        assert_eq!(img_resp.status(), 200);
        assert_eq!(img_resp.bytes().await.unwrap().as_ref(), png_bytes.as_slice());

        // 5. 工作目录打开校验拒绝敏感路径
        assert!(validate_open_workspace_dir(task_ws.to_str().unwrap(), &[AppSettings::data_dir()]).is_ok());
        assert!(validate_open_workspace_dir("/etc", &[AppSettings::data_dir()]).is_err());
        assert!(validate_open_workspace_dir(&AppSettings::data_dir().to_string_lossy(), &[AppSettings::data_dir()]).is_err());

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn contacts_preferences_and_state_enrichment_mask_secrets_and_ids() {
        let (state, tmp) = test_app_state();
        let mut settings = state.store.load_settings();
        settings.owner_user_ids = vec!["wo7Vv_OWNER_5566".into()];
        settings.ensure_bots();
        settings.bots[0].owner_user_ids = vec!["wo7Vv_OWNER_5566".into()];
        state.store.save_settings(&settings).unwrap();

        state
            .store
            .ensure_session(
                "dm:wo7Vv_OWNER_5566",
                ChatType::Dm,
                "wo7Vv_OWNER_5566",
                "wo7Vv_OWNER_5566",
                TrustTier::Owner,
            )
            .unwrap();
        state
            .store
            .insert_message(
                "msg-raw-owner",
                "wecom",
                ChatType::Dm,
                "wo7Vv_OWNER_5566",
                "dm:wo7Vv_OWNER_5566",
                "wo7Vv_OWNER_5566",
                "wo7Vv_OWNER_5566",
                "in",
                "检查状态",
                true,
            )
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. 保存主人称呼、深色主题与可选企微自建应用凭证，返回必须脱敏 corp_secret
        let pref_res: Value = client
            .post(format!("{base}/api/preferences"))
            .json(&json!({
                "owner_display_name": "掌柜",
                "wecom_corp_id": "ww_corp_abc",
                "wecom_corp_secret": "super_secret_corp_token",
                "ui_theme": "dark"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(pref_res["status_code"], 0);
        assert_eq!(pref_res["data"]["settings"]["owner_display_name"], "掌柜");
        assert_eq!(pref_res["data"]["settings"]["ui_theme"], "dark");
        assert_eq!(pref_res["data"]["settings"]["channels"]["wecom"]["corp_id"], "ww_corp_abc");
        assert_eq!(pref_res["data"]["settings"]["channels"]["wecom"]["corp_secret"], "");
        assert_eq!(pref_res["data"]["settings"]["secret_flags"]["wecom_corp"], true);

        // 2. 点击改备注接口写入手动备注并同步 state 展示
        let alias_res: Value = client
            .post(format!("{base}/api/contacts/update"))
            .json(&json!({
                "contact_id": "wo7Vv_OWNER_5566",
                "kind": "user",
                "display_name": "李老板"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(alias_res["status_code"], 0);
        assert_eq!(alias_res["data"]["resolved_display_name"], "李老板");

        let state_res: Value = client
            .get(format!("{base}/api/state"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(state_res["status_code"], 0);
        assert_eq!(
            state_res["data"]["sessions"][0]["resolved_display_name"],
            "李老板"
        );
        assert_eq!(state_res["data"]["sessions"][0]["trust_tier_label"], "主人");
        assert_eq!(
            state_res["data"]["recent_messages"][0]["sender_display_name"],
            "李老板"
        );
        assert_eq!(
            state_res["data"]["recent_messages"][0]["session_display_name"],
            "李老板"
        );

        // 3. 通过 /api/bots/save 新增主人 ID 时自动刷新其历史私聊窗口称呼
        state
            .store
            .ensure_session(
                "dm:wo7Vv_NEW_OWNER_8899",
                ChatType::Dm,
                "wo7Vv_NEW_OWNER_8899",
                "私聊用户 · 尾号8899",
                TrustTier::Owner,
            )
            .unwrap();
        let mut primary_bot = state_res["data"]["settings"]["bots"][0].clone();
        primary_bot["owner_user_ids"] = json!(["wo7Vv_OWNER_5566", "wo7Vv_NEW_OWNER_8899"]);
        let bot_res: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&primary_bot)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bot_res["status_code"], 0);
        assert_eq!(
            state
                .store
                .get_session("dm:wo7Vv_NEW_OWNER_8899")
                .unwrap()
                .display_name,
            "掌柜"
        );

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn api_state_uses_cached_probes_without_spawning_heavy_probe_and_batches_enrichment() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use haro_core::{HarnessInfo, HarnessKind};
        use haro_harness::{Harness, TurnHooks, TurnRequest, TurnResult};

        struct ProbeCountingHarness {
            heavy: Arc<AtomicUsize>,
            fast: Arc<AtomicUsize>,
        }
        #[async_trait::async_trait]
        impl Harness for ProbeCountingHarness {
            fn kind(&self) -> HarnessKind {
                HarnessKind::Codex
            }
            async fn probe(&self) -> HarnessInfo {
                let n = self.heavy.fetch_add(1, Ordering::SeqCst) + 1;
                HarnessInfo {
                    kind: HarnessKind::Codex,
                    display_name: "Codex".into(),
                    available: true,
                    app_installed: false,
                    binary_path: Some("/usr/local/bin/codex".into()),
                    version: Some(format!("2.0.{n}")),
                    capabilities: vec![],
                    models: vec![],
                    default_model: None,
                    model_source: "mock".into(),
                    models_live: false,
                    note: "heavy".into(),
                }
            }
            async fn probe_fast(&self) -> HarnessInfo {
                self.fast.fetch_add(1, Ordering::SeqCst);
                HarnessInfo {
                    kind: HarnessKind::Codex,
                    display_name: "Codex".into(),
                    available: true,
                    app_installed: false,
                    binary_path: Some("/usr/local/bin/codex".into()),
                    version: None,
                    capabilities: vec![],
                    models: vec![],
                    default_model: None,
                    model_source: "mock".into(),
                    models_live: false,
                    note: "fast".into(),
                }
            }
            async fn run_turn(&self, _: TurnRequest, _: TurnHooks) -> anyhow::Result<TurnResult> {
                unreachable!()
            }
        }

        let (mut state, tmp) = test_app_state();
        let heavy = Arc::new(AtomicUsize::new(0));
        let fast = Arc::new(AtomicUsize::new(0));
        state.registry.register(Arc::new(ProbeCountingHarness {
            heavy: heavy.clone(),
            fast: fast.clone(),
        }));

        state
            .store
            .ensure_session("dm:owner", ChatType::Dm, "owner", "主人", TrustTier::Owner)
            .unwrap();
        let cls = json!({"action":"existing_epic","epic_id":"epic-visual-board","reason":"批量富化测试"});
        state
            .store
            .create_task_classified(
                "T-state-batch",
                "状态批量富化任务",
                "验证",
                "owner_only",
                HarnessKind::Codex,
                tmp.to_str().unwrap(),
                "dm:owner",
                "done",
                "ok",
                Some(&cls),
                None,
                None,
            )
            .unwrap();
        state.store.update_task(
            "T-state-batch",
            Some("done"),
            Some("ok"),
            None,
            Some("codex:44444444-5555-4666-8777-888888888888"),
        );
        state.store.catalog_register_sessions().unwrap();
        state
            .store
            .create_approval(
                "APR-state-batch",
                "T-state-batch",
                "dm:owner",
                "skill_promote",
                "批准沉淀",
            )
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. 请求 /api/state 不得触发重探测，且任务 epic_id/theme_id/archive_sync 与审批关联标题完整富化
        let state_res: Value = client
            .get(format!("{base}/api/state"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(state_res["status_code"], 0);
        assert_eq!(heavy.load(Ordering::SeqCst), 0);
        assert_eq!(fast.load(Ordering::SeqCst), 1);

        let tasks = state_res["data"]["tasks"].as_array().unwrap();
        let t = tasks
            .iter()
            .find(|x| x["task_id"] == "T-state-batch")
            .expect("task present");
        assert_eq!(t["epic_id"], "epic-visual-board");
        assert!(t["theme_id"].as_str().is_some());
        assert!(t["archive_sync"]["sessions"].is_array());
        let approvals = state_res["data"]["approvals"].as_array().unwrap();
        assert_eq!(approvals[0]["task_title"], "状态批量富化任务");

        // 2. 显式调用 /api/harnesses 执行全量探测并更新缓存
        let harnesses_res: Value = client
            .get(format!("{base}/api/harnesses"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(harnesses_res["status_code"], 0);
        assert_eq!(heavy.load(Ordering::SeqCst), 1);

        // 3. 再次请求 /api/state 命中缓存版本号且不再重探测
        let state_res2: Value = client
            .get(format!("{base}/api/state"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let codex2 = state_res2["data"]["harnesses"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["kind"] == "codex")
            .unwrap();
        assert_eq!(codex2["version"], "2.0.1");
        assert_eq!(heavy.load(Ordering::SeqCst), 1);

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn api_state_caps_lists_paginates_history_with_fts_and_sse_emits_sync_resync_on_lag() {
        let (mut state, tmp) = test_app_state();
        // 使用较小缓冲验证 SSE Lagged 时会补发 sync_resync 事件，同时正常连接使用 1024 容量
        state.bus = EventBus::new(2);

        for i in 1..=120 {
            let cid = format!("u-{i:03}");
            let sk = format!("dm:{cid}");
            state
                .store
                .ensure_session(&sk, ChatType::Dm, &cid, &format!("用户{i:03}"), TrustTier::Owner)
                .unwrap();
            state
                .store
                .upsert_contact_manual(&cid, "user", &format!("通讯录{i:03}"), None)
                .unwrap();
            let content = if i == 1 {
                "最早第一条：请排查高用量锁卡顿与历史召回".to_string()
            } else {
                format!("常规分页消息 {i:03}")
            };
            state
                .store
                .insert_message(
                    &format!("msg-srv-{i:03}"),
                    "wecom",
                    ChatType::Dm,
                    &cid,
                    &sk,
                    &cid,
                    &format!("通讯录{i:03}"),
                    "in",
                    &content,
                    true,
                )
                .unwrap();
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. /api/state 返回受控分页首屏切片与精确总数/游标
        let st_res: Value = client
            .get(format!("{base}/api/state"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st_res["status_code"], 0);
        assert_eq!(st_res["data"]["sessions"].as_array().unwrap().len(), 50);
        assert_eq!(st_res["data"]["sessions_total"], 120);
        assert_eq!(st_res["data"]["sessions_has_more"], true);
        assert_eq!(st_res["data"]["contacts"].as_array().unwrap().len(), 100);
        assert_eq!(st_res["data"]["contacts_total"], 120);
        assert_eq!(st_res["data"]["contacts_has_more"], true);
        assert_eq!(st_res["data"]["recent_messages"].as_array().unwrap().len(), 60);
        assert_eq!(st_res["data"]["messages_total"], 120);
        assert_eq!(st_res["data"]["messages_has_more"], true);
        let before_id = st_res["data"]["messages_next_before_id"].as_i64().unwrap();

        // 2. 向前翻页 & FTS 全文检索第 1 条古老消息均精确命中
        let page2: Value = client
            .get(format!("{base}/api/sessions/messages?limit=60&before_id={before_id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(page2["data"]["items"].as_array().unwrap().len(), 60);
        assert_eq!(page2["data"]["has_more"], false);
        assert_eq!(page2["data"]["items"][0]["msg_uid"], "msg-srv-001");

        let fts_hit: Value = client
            .get(format!("{base}/api/sessions/messages"))
            .query(&[("q", "高用量 锁")])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(fts_hit["data"]["total"], 1);
        assert_eq!(fts_hit["data"]["items"][0]["msg_uid"], "msg-srv-001");

        let sess_p2: Value = client
            .get(format!("{base}/api/sessions?limit=50&offset=100"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(sess_p2["data"]["items"].as_array().unwrap().len(), 20);
        assert_eq!(sess_p2["data"]["has_more"], false);

        // /api/contacts?contact_id=... 精确查回超过第 100 位的老联系人详情及备注，绝不遗漏
        let _ = state.store.upsert_contact_manual("u-001", "user", "第一位老同学", Some("老长备注内容"));
        let contact_exact: Value = client
            .get(format!("{base}/api/contacts?contact_id=u-001"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(contact_exact["data"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(contact_exact["data"]["items"][0]["note"], "老长备注内容");

        // 3. SSE 客户端慢消费引发 Broadcast Lagged 时，主动下发 sync_resync 补偿事件
        let mut resp = client.get(format!("{base}/api/events")).send().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        for n in 0..8 {
            state.bus.publish("message_created", &json!({ "seq": n }));
        }
        let body_text = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            let mut acc = String::new();
            while let Ok(Some(chunk)) = resp.chunk().await {
                acc.push_str(&String::from_utf8_lossy(&chunk));
                if acc.contains("sync_resync") {
                    break;
                }
            }
            acc
        })
        .await
        .unwrap();
        assert!(body_text.contains("sync_resync"), "expected sync_resync SSE event, got: {body_text}");

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn messages_calendar_day_pagination_search_context_jump_and_bot_filter_work_end_to_end() {
        let (state, tmp) = test_app_state();
        let mut settings = state.store.load_settings();
        settings.bots = vec![
            BotProfile {
                id: "bot-haro".into(),
                name: "哈罗".into(),
                channel: haro_core::ChannelKind::WeCom,
                enabled: true,
                app_id: "id1".into(),
                secret: "sec1".into(),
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
            },
            BotProfile {
                id: "bot-ops".into(),
                name: "运维助手".into(),
                channel: haro_core::ChannelKind::WeCom,
                enabled: true,
                app_id: "id2".into(),
                secret: "sec2".into(),
                owner_user_ids: vec!["mafty".into()],
                orchestrator_harness: haro_core::HarnessKind::Codex,
                orchestrator_model: None,
                orchestrator_reasoning_effort: None,
                workspace_root: String::new(),
                orchestrator_workspace: "/tmp".into(),
                default_worker_harness: haro_core::HarnessKind::Codex,
                default_worker_model: None,
                default_worker_reasoning_effort: None,
                tasks_workspace_root: "/tmp".into(),
                repositories_root: String::new(),
                routing_rules: vec![],
                channels: vec![],
                channels_initialized: false,
                permission_groups: vec![],
            },
        ];
        state.store.save_settings(&settings).unwrap();
        state
            .store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();
        state
            .store
            .ensure_session("group:ops", ChatType::Group, "ops", "运维群", TrustTier::Internal)
            .unwrap();

        // 插入跨月数据：2026-11-28 (bot-haro)、2026-12-10 x 5 (bot-haro & bot-ops)
        let nov_ts = 1_795_833_600_000i64; // 2026-11-28 02:40 UTC -> 10:40 +08:00
        let dec_ts = 1_796_870_400_000i64; // 2026-12-10 02:40 UTC -> 10:40 +08:00
        let nov_msg = state
            .store
            .insert_message_full(
                "srv-nov-1",
                "wecom",
                "bot-haro",
                ChatType::Dm,
                "mafty",
                "dm:mafty",
                "mafty",
                "主人",
                "in",
                "上个月的核心归档检索锚点",
                true,
                "text",
                None,
                Some(nov_ts),
            )
            .unwrap();
        let mut mid_dec_id = 0i64;
        for i in 1..=9 {
            let bot = if i % 2 == 0 { "bot-ops" } else { "bot-haro" };
            let dir = if i % 2 == 0 { "out" } else { "in" };
            let m = state
                .store
                .insert_message_full(
                    &format!("srv-dec-{i}"),
                    "wecom",
                    bot,
                    ChatType::Group,
                    "ops",
                    "group:ops",
                    if dir == "out" { "digital_employee" } else { "u_ops" },
                    if dir == "out" { "运维助手" } else { "老王" },
                    dir,
                    &format!("十二月十日运维消息第 {i} 条 关键指标核查"),
                    false,
                    "text",
                    None,
                    Some(dec_ts + i * 1000),
                )
                .unwrap();
            if i == 5 {
                mid_dec_id = m.id;
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. /api/messages/calendar 返回按月天数、latest_date 与跨月上一有消息日
        let cal: Value = client
            .get(format!("{base}/api/messages/calendar?month=2026-12&tz_offset_minutes=480"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cal["status_code"], 0);
        assert_eq!(cal["data"]["latest_date"], "2026-12-10");
        assert_eq!(cal["data"]["prev_month_last_date"], "2026-11-28");
        assert_eq!(cal["data"]["days"][0]["date"], "2026-12-10");
        assert_eq!(cal["data"]["days"][0]["count"], 9);

        // 非法月份返回 400
        let bad_cal: Value = client
            .get(format!("{base}/api/messages/calendar?month=2026-99"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_cal["status_code"], 400);

        // 2. 按机器人筛选 bot-ops，仅命中 4 条偶数条且 bot_display_name 正确
        let cal_ops: Value = client
            .get(format!("{base}/api/messages/calendar?month=2026-12&tz_offset_minutes=480&bot_id=bot-ops"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cal_ops["data"]["days"][0]["count"], 4);
        assert_eq!(cal_ops["data"]["prev_month_last_date"], Value::Null);

        let ops_msgs: Value = client
            .get(format!("{base}/api/messages?date=2026-12-10&tz_offset_minutes=480&bot_id=bot-ops"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ops_msgs["data"]["total"], 4);
        assert_eq!(ops_msgs["data"]["items"][0]["bot_display_name"], "运维助手");

        // 3. 跨天 FTS5 全局搜索命中两条（11-28 与 12-10），并能 around_id 跳转上下文
        let search_res: Value = client
            .get(format!("{base}/api/messages?tz_offset_minutes=480"))
            .query(&[("q", "核心归档检索锚点")])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(search_res["data"]["total"], 1);
        assert_eq!(search_res["data"]["items"][0]["id"], nov_msg.id);
        assert_eq!(search_res["data"]["items"][0]["local_date"], "2026-11-28");

        let jump_res: Value = client
            .get(format!("{base}/api/messages?date=2026-12-10&tz_offset_minutes=480&around_id={mid_dec_id}&limit=4"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(jump_res["data"]["anchor_id"], mid_dec_id);
        assert_eq!(jump_res["data"]["has_more_older"], true);
        assert_eq!(jump_res["data"]["has_more_newer"], true);
        let jumped_ids: Vec<i64> = jump_res["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["id"].as_i64())
            .collect();
        assert!(jumped_ids.contains(&mid_dec_id));

        // 4. 开启急停免调外部 LLM CLI，测试模拟器可指定 bot_id 落库并持久化归属
        state.store.set_kill_switch(true).unwrap();
        let sim_res: Value = client
            .post(format!("{base}/api/simulator/send"))
            .json(&json!({
                "chat_type": "dm",
                "chat_id": "sim_ops_user",
                "chat_display_name": "测试运维",
                "sender_id": "sim_ops_user",
                "sender_name": "测试运维",
                "trust_tier": "internal",
                "content": "只查一下状态",
                "is_mentioned": true,
                "bot_id": "bot-ops"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(sim_res["status_code"], 0);
        let latest_sim = state.store.latest_session_bot_id("dm:sim_ops_user");
        assert_eq!(latest_sim.as_deref(), Some("bot-ops"));

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn save_bot_persists_repositories_root_and_exposes_effective_root() {
        let tmp = std::env::temp_dir().join(format!(
            "haro-srv-reporoot-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let state = AppState::bootstrap(tmp.clone()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        let saved: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({
                "id": "bot-wecom-main",
                "name": "哈罗",
                "channel": "wecom",
                "enabled": true,
                "app_id": "b1",
                "secret": "",
                "owner_user_ids": ["mafty"],
                "orchestrator_harness": "antigravity",
                "orchestrator_workspace": "/tmp",
                "default_worker_harness": "antigravity",
                "tasks_workspace_root": "/tmp",
                "repositories_root": "/tmp/custom-company-repos",
                "routing_rules": []
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(saved["status_code"], 0);
        assert_eq!(
            saved["data"]["settings"]["effective_repositories_root"],
            "/tmp/custom-company-repos"
        );
        assert_eq!(
            saved["data"]["settings"]["bots"][0]["repositories_root"],
            "/tmp/custom-company-repos"
        );

        let fetched: Value = client
            .get(format!("{base}/api/state"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            fetched["data"]["settings"]["repositories_root"],
            "/tmp/custom-company-repos"
        );
        assert_eq!(
            fetched["data"]["settings"]["effective_repositories_root"],
            "/tmp/custom-company-repos"
        );
        assert!(fetched["data"]["settings"]["default_repositories_root"].is_string());

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn save_bot_with_workspace_root_exposes_derived_effective_paths() {
        let tmp = std::env::temp_dir().join(format!(
            "haro-srv-wsroot-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let state = AppState::bootstrap(tmp.clone()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        let ws_root = tmp.join("haro-workspace");
        let saved: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({
                "id": "bot-wecom-main",
                "name": "哈罗",
                "channel": "wecom",
                "enabled": true,
                "app_id": "b1",
                "secret": "",
                "owner_user_ids": ["mafty"],
                "orchestrator_harness": "antigravity",
                "workspace_root": ws_root.to_string_lossy(),
                "orchestrator_workspace": "",
                "default_worker_harness": "antigravity",
                "tasks_workspace_root": "",
                "repositories_root": "",
                "routing_rules": []
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(saved["status_code"], 0);
        assert_eq!(
            saved["data"]["settings"]["effective_workspace_root"],
            ws_root.to_string_lossy().as_ref()
        );
        assert_eq!(
            saved["data"]["settings"]["effective_orchestrator_workspace"],
            ws_root.join("conversations/orchestrator").to_string_lossy().as_ref()
        );
        assert_eq!(
            saved["data"]["settings"]["effective_tasks_workspace_root"],
            ws_root.join("tasks").to_string_lossy().as_ref()
        );
        assert_eq!(
            saved["data"]["settings"]["effective_repositories_root"],
            ws_root.join("code-repos").to_string_lossy().as_ref()
        );
        assert_eq!(
            saved["data"]["settings"]["effective_personas_dir"],
            ws_root.join("conversations/personas").to_string_lossy().as_ref()
        );

        // /api/system/pick-directory 必须受本地访问令牌鉴权保护
        let unauth = client
            .post(format!("{base}/api/system/pick-directory"))
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn picker_helpers_sanitize_initial_dir_and_parse_osascript_output() {
        let tmp = std::env::temp_dir().join(format!(
            "haro-picker-helper-{}",
            Uuid::new_v4().simple()
        ));
        let existing = tmp.join("existing");
        std::fs::create_dir_all(&existing).unwrap();
        let nested_missing = existing.join("child-not-created-yet");

        let resolved = resolve_picker_initial_dir(
            Some(&nested_missing.to_string_lossy()),
            Some(&tmp.to_string_lossy()),
        )
        .unwrap();
        assert_eq!(resolved, std::fs::canonicalize(&existing).unwrap());

        let traversal = resolve_picker_initial_dir(
            Some("/tmp/../etc"),
            Some(&tmp.to_string_lossy()),
        )
        .unwrap();
        assert_eq!(traversal, std::fs::canonicalize(&tmp).unwrap());

        assert_eq!(
            parse_osascript_folder_result(true, "/Users/mafty/workspace/\n", "").unwrap(),
            Some("/Users/mafty/workspace".to_string())
        );
        assert_eq!(
            parse_osascript_folder_result(false, "", "execution error: User canceled. (-128)")
                .unwrap(),
            None
        );
        assert!(parse_osascript_folder_result(false, "", "permission denied").is_err());
        assert_eq!(picker_prompt_for_target(Some("tasks_workspace_root")), "选择后台任务目录");
        assert_eq!(picker_prompt_for_target(None), "选择工作空间总目录");

        // 确认 choose folder 位于 try 块之外（避免点取消时被 try 吞掉 -128 进而再弹一次选框）
        let end_try_pos = MACOS_PICK_DIR_APPLESCRIPT.find("end try").unwrap();
        let choose_pos = MACOS_PICK_DIR_APPLESCRIPT.find("choose folder").unwrap();
        assert!(
            choose_pos > end_try_pos,
            "choose folder must run after try block so Cancel (-128) is not swallowed"
        );
        #[cfg(target_os = "macos")]
        {
            let scpt = tmp.join("picker_syntax_check.scpt");
            let status = std::process::Command::new("osacompile")
                .arg("-o")
                .arg(&scpt)
                .arg("-e")
                .arg(MACOS_PICK_DIR_APPLESCRIPT)
                .status()
                .unwrap();
            assert!(status.success(), "osacompile failed for picker AppleScript");
        }

        // 并发弹窗非阻塞互斥锁：持锁期间拒绝二次拉起，释放后可立即恢复
        let guard = try_lock_directory_picker().expect("first picker lock should succeed");
        assert!(try_lock_directory_picker().is_none());
        drop(guard);
        assert!(try_lock_directory_picker().is_some());

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn bootstrap_vault_isolates_cache_syncs_config_and_blocks_sensitive_dirs() {
        let uniq = Uuid::new_v4().simple().to_string();
        let tmp = std::env::temp_dir().join(format!("haro-vault-srv-{uniq}"));
        let vault_root = tmp.join("haro");
        let vault = haro_core::VaultPaths::from_root(&vault_root);
        vault.ensure_layout().unwrap();

        let state = AppState::bootstrap(vault.data_dir()).unwrap();
        assert_eq!(state.vault_root.as_deref(), Some(vault.root()));
        assert_eq!(state.cache_dir, vault.cache_dir());
        assert_eq!(state.data_dir, vault.data_dir());
        assert!(vault.config_json_path().is_file());

        // 验证敏感子目录被拦（data / credentials / cache / .haro-vault.json），业务工作目录（tasks / conversations）放行
        let blocked = task_image_blocked_roots(&state);
        assert!(validate_open_workspace_dir(&vault.tasks_dir().to_string_lossy(), &blocked).is_ok());
        assert!(
            validate_open_workspace_dir(&vault.orchestrator_dir().to_string_lossy(), &blocked)
                .is_ok()
        );
        assert!(validate_open_workspace_dir(&vault.data_dir().to_string_lossy(), &blocked).is_err());
        assert!(
            validate_open_workspace_dir(&vault.credentials_dir().to_string_lossy(), &blocked)
                .is_err()
        );
        assert!(validate_open_workspace_dir(&vault.ssh_dir().to_string_lossy(), &blocked).is_err());
        assert!(validate_open_workspace_dir(&vault.cache_dir().to_string_lossy(), &blocked).is_err());

        // MCP Unix Socket 绑定在 cache/ 下且配置写入同步到 data/config.json 且无秘钥泄漏
        #[cfg(unix)]
        {
            let guard = spawn_mcp_unix_socket(&state).expect("vault mcp socket should bind");
            assert_eq!(guard.path, vault.unix_socket_path("haro-mcp.sock"));
            assert!(guard.path.exists());
            drop(guard);
        }

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn harnesses_bot_save_and_hub_spawn_support_model_and_effort_end_to_end() {
        use haro_core::{EffortOption, HarnessInfo, HarnessKind, ModelOption};
        use haro_harness::{Harness, TurnHooks, TurnRequest, TurnResult};

        struct MockCatalogHarness;

        #[async_trait::async_trait]
        impl Harness for MockCatalogHarness {
            fn kind(&self) -> HarnessKind {
                HarnessKind::Codex
            }
            async fn probe(&self) -> HarnessInfo {
                HarnessInfo {
                    kind: HarnessKind::Codex,
                    display_name: "Codex".into(),
                    available: true,
                    app_installed: true,
                    binary_path: Some("/usr/local/bin/codex".into()),
                    version: Some("0.177.4".into()),
                    capabilities: vec![],
                    models: vec![ModelOption {
                        id: "gpt-6.3-astra".into(),
                        label: "GPT-6.3 Astra".into(),
                        family: "gpt".into(),
                        description: "默认旗舰".into(),
                        is_default: true,
                        supported_efforts: vec![
                            EffortOption {
                                id: "medium".into(),
                                label: "中 (Medium)".into(),
                                description: String::new(),
                            },
                            EffortOption {
                                id: "xhigh".into(),
                                label: "超高 (xHigh)".into(),
                                description: String::new(),
                            },
                        ],
                        default_effort: Some("medium".into()),
                    }],
                    default_model: Some("gpt-6.3-astra".into()),
                    model_source: "live".into(),
                    models_live: true,
                    note: "live".into(),
                }
            }
            async fn run_turn(&self, req: TurnRequest, _hooks: TurnHooks) -> anyhow::Result<TurnResult> {
                Ok(TurnResult {
                    session_id: format!("codex:{}", uuid::Uuid::new_v4()),
                    reply_text: format!("ok model={:?} effort={:?}", req.model, req.reasoning_effort),
                    steps: 1,
                })
            }
        }

        let (mut state, tmp) = test_app_state();
        state.registry.register(Arc::new(MockCatalogHarness));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. /api/harnesses 返回完整模型目录与来源标记
        let harnesses_resp: Value = client
            .get(format!("{base}/api/harnesses"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(harnesses_resp["status_code"], 0, "{harnesses_resp}");
        let codex_info = harnesses_resp["data"]["harnesses"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["kind"] == "codex")
            .unwrap();
        assert_eq!(codex_info["models_live"].as_bool(), Some(true));
        assert_eq!(codex_info["default_model"].as_str(), Some("gpt-6.3-astra"));
        assert_eq!(
            codex_info["models"][0]["supported_efforts"].as_array().unwrap().len(),
            2
        );

        // 2. /api/bots/save 拦截非法自定义模型名，合法配置按机器人独立持久化
        let bad_bot = json!({
            "id": "bot-model-1",
            "name": "测试一",
            "channel": "wecom",
            "enabled": true,
            "app_id": "a1",
            "secret": "",
            "owner_user_ids": ["u1"],
            "orchestrator_harness": "codex",
            "orchestrator_model": "bad token!",
            "orchestrator_workspace": tmp.to_string_lossy(),
            "default_worker_harness": "claude_code",
            "tasks_workspace_root": tmp.to_string_lossy(),
            "routing_rules": []
        });
        let bad_resp: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&bad_bot)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_resp["status_code"], 400, "{bad_resp}");

        let good_bot_1 = json!({
            "id": "bot-model-1",
            "name": "研发机",
            "channel": "wecom",
            "enabled": true,
            "app_id": "a1",
            "secret": "",
            "owner_user_ids": ["u1"],
            "orchestrator_harness": "codex",
            "orchestrator_model": "gpt-6.3-astra",
            "orchestrator_reasoning_effort": "xhigh",
            "default_worker_harness": "claude_code",
            "default_worker_model": "sonnet",
            "default_worker_reasoning_effort": "high",
            "orchestrator_workspace": tmp.to_string_lossy(),
            "tasks_workspace_root": tmp.to_string_lossy(),
            "routing_rules": [{
                "id": "r-codex",
                "name": "重构规则",
                "keywords": ["重构", "架构"],
                "target_harness": "codex",
                "target_model": "gpt-5.4",
                "target_reasoning_effort": "high",
                "enabled": true
            }]
        });
        let good_bot_2 = json!({
            "id": "bot-model-2",
            "name": "运营机",
            "channel": "wecom",
            "enabled": true,
            "app_id": "a2",
            "secret": "",
            "owner_user_ids": ["u1"],
            "orchestrator_harness": "antigravity",
            "orchestrator_model": "flash",
            "orchestrator_reasoning_effort": "",
            "default_worker_harness": "antigravity",
            "default_worker_model": "pro",
            "orchestrator_workspace": tmp.to_string_lossy(),
            "tasks_workspace_root": tmp.to_string_lossy(),
            "routing_rules": []
        });
        for payload in [&good_bot_1, &good_bot_2] {
            let r: Value = client
                .post(format!("{base}/api/bots/save"))
                .header("x-haro-token", state.local_access_token.as_str())
                .json(payload)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(r["status_code"], 0, "{r}");
        }
        let saved_settings = state.store.load_settings();
        let b1 = saved_settings.bots.iter().find(|b| b.id == "bot-model-1").unwrap();
        let b2 = saved_settings.bots.iter().find(|b| b.id == "bot-model-2").unwrap();
        assert_eq!(b1.orchestrator_model.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(b1.routing_rules[0].target_model.as_deref(), Some("gpt-5.4"));
        assert_eq!(b2.orchestrator_model.as_deref(), Some("flash"));
        assert_eq!(b2.orchestrator_reasoning_effort, None);

        // 3. /api/hub/spawn-task 显式传参优先，同时同引擎省略参数时继承规则模型与思考档位
        state
            .store
            .ensure_session("dm:u1", ChatType::Dm, "u1", "主人", TrustTier::Owner)
            .unwrap();
        state.store.insert_message_for_bot(
            "m-u1",
            "wecom",
            "bot-model-1",
            ChatType::Dm,
            "u1",
            "dm:u1",
            "u1",
            "主人",
            "inbound",
            "准备派单",
            true,
        );

        let spawn_inherited: Value = client
            .post(format!("{base}/api/hub/spawn-task"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({
                "session_key": "dm:u1",
                "title": "重构模块",
                "prompt": "请帮我重构登录模块架构",
                "worker_engine": "codex",
                "classification": {
                    "action": "new_epic",
                    "theme_id": "theme-haro",
                    "title": "架构重构",
                    "goal": "重构测试",
                    "reason": "test"
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(spawn_inherited["status_code"], 0, "{spawn_inherited}");
        assert_eq!(spawn_inherited["data"]["worker_model"].as_str(), Some("gpt-5.4"));
        assert_eq!(
            spawn_inherited["data"]["worker_reasoning_effort"].as_str(),
            Some("high")
        );

        let spawn_override: Value = client
            .post(format!("{base}/api/hub/spawn-task"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({
                "session_key": "dm:u1",
                "title": "极速核查",
                "prompt": "请帮我重构登录模块架构",
                "worker_engine": "codex",
                "model": "gpt-6.3-astra",
                "reasoning_effort": "medium",
                "classification": {
                    "action": "new_epic",
                    "theme_id": "theme-haro",
                    "title": "极速核查",
                    "goal": "核查测试",
                    "reason": "test"
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(spawn_override["status_code"], 0, "{spawn_override}");
        assert_eq!(
            spawn_override["data"]["worker_model"].as_str(),
            Some("gpt-6.3-astra")
        );
        assert_eq!(
            spawn_override["data"]["worker_reasoning_effort"].as_str(),
            Some("medium")
        );

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn simulator_api_enforces_sim_prefix_and_save_bot_normalizes_empty_owners() {
        let tmp = std::env::temp_dir().join(format!(
            "haro-srv-clean-owners-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let state = AppState::bootstrap(tmp.clone()).unwrap();
        state.store.set_kill_switch(true).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. /api/simulator/send 必须拒绝非 sim_ 窗口 ID，防止污染真实企微会话
        let blocked: Value = client
            .post(format!("{base}/api/simulator/send"))
            .json(&json!({
                "chat_type": "dm",
                "chat_id": "wo7Vv_EXTERNAL_SPOOF",
                "chat_display_name": "外部客户",
                "sender_id": "sim_owner",
                "sender_name": "本地测试",
                "trust_tier": "owner",
                "content": "试探",
                "is_mentioned": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(blocked["status_code"], 400);
        assert!(state.store.get_session("dm:wo7Vv_EXTERNAL_SPOOF").is_none());

        // 2. 空 owner_user_ids 下，sim_ 联调私聊仍可按 owner 等级工作
        let allowed: Value = client
            .post(format!("{base}/api/simulator/send"))
            .json(&json!({
                "chat_type": "dm",
                "chat_id": "sim_local_test",
                "chat_display_name": "本地测试窗口",
                "sender_id": "",
                "sender_name": "本地测试",
                "trust_tier": "owner",
                "content": "联调消息",
                "is_mentioned": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(allowed["status_code"], 0);
        assert_eq!(
            state
                .store
                .get_session("dm:sim_local_test")
                .unwrap()
                .trust_tier,
            TrustTier::Owner
        );

        // 3. /api/bots/save 规范化并去重 owner_user_ids，清空后不再自动塞入占位假账号
        let saved: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({
                "id": "bot-wecom-main",
                "name": "哈罗",
                "channel": "wecom",
                "enabled": false,
                "app_id": "",
                "secret": "",
                "owner_user_ids": ["  wo7Vv_REAL_1  ", "", "wo7Vv_REAL_1"],
                "orchestrator_harness": "antigravity",
                "workspace_root": "",
                "orchestrator_workspace": "",
                "default_worker_harness": "codex",
                "tasks_workspace_root": "",
                "repositories_root": "",
                "routing_rules": []
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(saved["status_code"], 0);
        assert_eq!(
            saved["data"]["settings"]["owner_user_ids"],
            json!(["wo7Vv_REAL_1"])
        );

        let cleared: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&json!({
                "id": "bot-wecom-main",
                "name": "哈罗",
                "channel": "wecom",
                "enabled": false,
                "app_id": "",
                "secret": "",
                "owner_user_ids": [" ", ""],
                "orchestrator_harness": "antigravity",
                "workspace_root": "",
                "orchestrator_workspace": "",
                "default_worker_harness": "codex",
                "tasks_workspace_root": "",
                "repositories_root": "",
                "routing_rules": []
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cleared["status_code"], 0);
        assert_eq!(cleared["data"]["settings"]["owner_user_ids"], json!([]));

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn channels_permission_groups_api_and_all_mcp_tools_lease_guards_work_end_to_end() {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt;

        let (state, tmp) = test_app_state();
        let mut settings = state.store.load_settings();
        settings.ensure_bots();
        settings.bots[0].owner_user_ids = vec!["wo_boss_1".into()];
        settings.bots[0].channels.clear();
        settings.ensure_bots();
        state.store.save_settings(&settings).unwrap();

        // 创建真实私聊、真实群聊和本地联调假窗口（应被 channel-windows 自动过滤）
        state
            .store
            .ensure_session("dm:wo_boss_1", ChatType::Dm, "wo_boss_1", "老板", TrustTier::Owner)
            .unwrap();
        state
            .store
            .ensure_session("group:wr_ops_1", ChatType::Group, "wr_ops_1", "运维排查群", TrustTier::External)
            .unwrap();
        state
            .store
            .ensure_session("dm:sim_tester", ChatType::Dm, "sim_tester", "本地测试", TrustTier::Owner)
            .unwrap();
        state.store.insert_message_for_bot(
            "m-real-1",
            "wecom",
            "bot-wecom-main",
            ChatType::Dm,
            "wo_boss_1",
            "dm:wo_boss_1",
            "wo_boss_1",
            "老板",
            "in",
            "你好",
            true,
        );
        state.store.insert_message_for_bot(
            "m-real-2",
            "wecom",
            "bot-wecom-main",
            ChatType::Group,
            "wr_ops_1",
            "group:wr_ops_1",
            "wo_dev_2",
            "研发老张",
            "in",
            "@哈罗 查日志",
            true,
        );
        state.store.insert_message_for_bot(
            "m-sim-1",
            "simulator",
            "bot-wecom-main",
            ChatType::Dm,
            "sim_tester",
            "dm:sim_tester",
            "sim_tester",
            "本地测试",
            "in",
            "联调",
            true,
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. /api/bots/channel-windows 返回真实窗口并排除 sim_* 假窗口
        let win_res: Value = client
            .get(format!("{base}/api/bots/channel-windows?bot_id=bot-wecom-main&channel_id=ch_primary"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(win_res["status_code"], 0);
        let wins = win_res["data"]["windows"].as_array().unwrap();
        assert!(wins.iter().any(|w| w["session_key"] == "dm:wo_boss_1" && w["is_super_admin"] == true));
        assert!(wins.iter().any(|w| w["session_key"] == "group:wr_ops_1" && w["is_default_group"] == true));
        assert!(!wins.iter().any(|w| w["session_key"] == "dm:sim_tester"));

        // 2. /api/bots/save 拦截群聊绑定超级管理员（400）
        let mut bad_bot = state.store.load_settings().bots[0].clone();
        bad_bot.channels[0].window_configs.push(haro_core::ChannelWindowConfig {
            session_key: "group:wr_ops_1".into(),
            reply_mode: Some(ReplyMode::MentionOnly),
            permission_group_id: Some(haro_core::SUPER_ADMIN_GROUP_ID.into()),
        });
        let bad_save: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&bad_bot)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_save["status_code"], 400);

        // 3. 正常保存自定义权限组与群聊只读绑定，验证同步到 chat_sessions
        let mut good_bot = state.store.load_settings().bots[0].clone();
        good_bot.permission_groups.push(haro_core::BotPermissionGroup {
            id: "pg_ops_ro".into(),
            name: "运维只读组".into(),
            is_super_admin: false,
            allow_spawn_task: true,
            readonly_only: true,
            custom_rules: vec!["只能查日志，禁止改任何代码".into()],
            description: "只读查日志".into(),
        });
        good_bot.channels[0].window_configs.push(haro_core::ChannelWindowConfig {
            session_key: "group:wr_ops_1".into(),
            reply_mode: Some(ReplyMode::Silent),
            permission_group_id: Some("pg_ops_ro".into()),
        });
        let ok_save: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&good_bot)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ok_save["status_code"], 0);
        let synced_group = state.store.get_session("group:wr_ops_1").unwrap();
        assert_eq!(synced_group.reply_mode, ReplyMode::Silent);
        assert_eq!(synced_group.trust_tier, TrustTier::Internal);

        // 4. 所有特权/写操作 MCP 路由在无租约或跨窗口冒用租约时一律 403 拦截
        let mcp_router = build_mcp_router(state.clone());
        let leases = state.orchestrator.session_turn_leases();
        leases
            .lock()
            .unwrap()
            .entry("group:wr_ops_1".into())
            .or_default()
            .push(haro_hub::SessionTurnLease {
                spawned_tasks: Vec::new(),
                group_send_attempted: false,
                wecom_owner_input: None,
                token: "ttk-ops-only".into(),
                allow_owner_tools: false,
                allow_hub_tools: true,
                image_only: false,
                bot_id: None,
                is_desktop_only: false,
            });
        leases
            .lock()
            .unwrap()
            .entry("dm:wo_boss_1".into())
            .or_default()
            .push(haro_hub::SessionTurnLease {
                spawned_tasks: Vec::new(),
                group_send_attempted: false,
                wecom_owner_input: None,
                token: "otk-boss-only".into(),
                allow_owner_tools: true,
                allow_hub_tools: true,
                image_only: false,
                bot_id: None,
                is_desktop_only: false,
            });

        let cross_window_checks = [
            ("/api/hub/search-history", json!({"session_key": "dm:wo_boss_1", "query": "你好", "turn_token": "ttk-ops-only"})),
            ("/api/hub/record-lesson", json!({"session_key": "dm:wo_boss_1", "lesson": "以后统一大白话", "turn_token": "ttk-ops-only"})),
            ("/api/hub/set-contact-alias", json!({"session_key": "dm:wo_boss_1", "target": "wo_dev_2", "display_name": "老张", "turn_token": "ttk-ops-only"})),
            ("/api/hub/spawn-task", json!({"session_key": "dm:wo_boss_1", "title": "冒用派单", "prompt": "测试", "turn_token": "ttk-ops-only"})),
            ("/api/hub/subscribe-task", json!({"session_key": "dm:wo_boss_1", "task_id": "#1", "turn_token": "ttk-ops-only"})),
            ("/api/hub/steer-task", json!({"session_key": "dm:wo_boss_1", "task_id": "#1", "instruction": "改方向", "turn_token": "ttk-ops-only"})),
            ("/api/hub/cancel-task", json!({"session_key": "dm:wo_boss_1", "task_id": "#1", "turn_token": "ttk-ops-only"})),
            ("/api/hub/add-bulletin", json!({"session_key": "group:wr_ops_1", "summary": "无凭证黑板报"})),
            ("/api/hub/request-approval", json!({"session_key": "dm:wo_boss_1", "action_type": "deploy", "summary": "上线", "prompt": "上线", "turn_token": "ttk-ops-only"})),
            ("/api/hub/send-image", json!({"session_key": "dm:wo_boss_1", "image_path": "/tmp/a.png", "turn_token": "ttk-ops-only"})),
        ];
        for (path, payload) in cross_window_checks {
            let resp = mcp_router
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(path)
                        .header("content-type", "application/json")
                        .body(Body::from(payload.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.unwrap();
            let val: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(val["status_code"], 403, "expected 403 for {path}, got {val}");
        }

        // 5. 持合法主人租约调用 /api/hub/search-history 正常放行（200 / status_code=0）
        let valid_resp = mcp_router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/hub/search-history")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"session_key": "dm:wo_boss_1", "query": "你好", "turn_token": "otk-boss-only"}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let valid_bytes = axum::body::to_bytes(valid_resp.into_body(), 65536).await.unwrap();
        let valid_val: Value = serde_json::from_slice(&valid_bytes).unwrap();
        assert_eq!(valid_val["status_code"], 0, "expected 0 for valid owner lease, got {valid_val}");

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn chat_sessions_by_bot_continuous_stream_and_skill_delete_api() {
        let tmp = std::env::temp_dir().join(format!("wecom_chat_reorg_test_{}", uuid::Uuid::new_v4()));
        let state = AppState::bootstrap(tmp.clone()).unwrap();

        let mut settings = state.store.load_settings();
        settings.ensure_bots();
        settings.owner_user_ids = vec!["wo_owner_1".into()];
        let mut bot_main = settings.bots[0].clone();
        bot_main.id = "bot-main".into();
        bot_main.name = "办公助手".into();
        bot_main.owner_user_ids = vec!["wo_owner_1".into()];
        bot_main.channels.clear();
        bot_main.permission_groups.clear();
        bot_main.ensure_channels_and_permissions();

        let mut bot_lab = settings.bots[0].clone();
        bot_lab.id = "bot-lab".into();
        bot_lab.name = "研发值班".into();
        bot_lab.owner_user_ids = vec!["wo_owner_1".into()];
        bot_lab.channels.clear();
        bot_lab.permission_groups.clear();
        bot_lab.ensure_channels_and_permissions();

        settings.bots = vec![bot_main, bot_lab];
        state.store.save_settings(&settings).unwrap();

        state
            .store
            .ensure_session("dm:wo_owner_1", ChatType::Dm, "wo_owner_1", "主人", TrustTier::Owner)
            .unwrap();
        state
            .store
            .ensure_session("group:wr_team", ChatType::Group, "wr_team", "产品交付群", TrustTier::Internal)
            .unwrap();
        state
            .store
            .ensure_session("dm:sim_fake", ChatType::Dm, "sim_fake", "本地模拟", TrustTier::Owner)
            .unwrap();

        let day1 = 1_797_120_000_000i64; // 2026-12-13
        let day2 = 1_797_206_400_000i64; // 2026-12-14
        // 群聊时间更新，但主人私聊仍应置顶
        state
            .store
            .insert_message_full(
                "m-owner-1",
                "wecom",
                "bot-main",
                ChatType::Dm,
                "wo_owner_1",
                "dm:wo_owner_1",
                "wo_owner_1",
                "主人",
                "in",
                "前一天交代的任务进度如何",
                true,
                "text",
                None,
                Some(day1),
            )
            .unwrap();
        state
            .store
            .insert_message_full(
                "m-owner-2",
                "wecom",
                "bot-main",
                ChatType::Dm,
                "wo_owner_1",
                "dm:wo_owner_1",
                "digital_employee",
                "办公助手",
                "out",
                "已经全部收尾并验证通过",
                false,
                "text",
                None,
                Some(day2),
            )
            .unwrap();
        state
            .store
            .insert_message_full(
                "m-group-1",
                "wecom",
                "bot-main",
                ChatType::Group,
                "wr_team",
                "group:wr_team",
                "u_lin",
                "林工",
                "in",
                "本周发布清单已更新",
                false,
                "text",
                None,
                Some(day2 + 5_000),
            )
            .unwrap();
        state
            .store
            .insert_message_full(
                "m-sim-1",
                "simulator",
                "bot-main",
                ChatType::Dm,
                "sim_fake",
                "dm:sim_fake",
                "sim_fake",
                "本地测试",
                "in",
                "这是一条模拟器消息",
                true,
                "text",
                None,
                Some(day2 + 9_000),
            )
            .unwrap();

        let cand = state
            .store
            .create_skill_candidate(
                "cand-reorg-1",
                "demo-reorg-skill",
                None,
                "用于测试技能删除接口",
                "---\nname: demo-reorg-skill\ndescription: demo\n---\n\n## 步骤\n1. 测试\n",
            )
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. 按主机器人查询真实会话：排除 sim_fake，主人私聊排第一，群聊带摘要与发信人
        let main_sess: Value = client
            .get(format!(
                "{base}/api/sessions?bot_id=bot-main&exclude_simulator=true&include_virtual_owner=true"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(main_sess["status_code"], 0);
        let items = main_sess["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["session_key"], "dm:wo_owner_1");
        assert_eq!(items[0]["is_owner_dm"], true);
        assert_eq!(items[0]["can_desktop_chat"], true);
        assert_eq!(items[0]["last_message_preview"], "已经全部收尾并验证通过");
        assert_eq!(items[1]["session_key"], "group:wr_team");
        assert_eq!(items[1]["can_desktop_chat"], false);
        assert_eq!(items[1]["last_message_preview"], "本周发布清单已更新");

        // 2. 新建但尚无消息的机器人 bot-lab：自动合成置顶的虚拟主人私聊入口，绝不串入 bot-main 群聊
        let lab_sess: Value = client
            .get(format!(
                "{base}/api/sessions?bot_id=bot-lab&exclude_simulator=true&include_virtual_owner=true"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(lab_sess["status_code"], 0);
        let lab_items = lab_sess["data"]["items"].as_array().unwrap();
        assert_eq!(lab_items.len(), 1);
        assert_eq!(lab_items[0]["session_key"], "dm:wo_owner_1");
        assert_eq!(lab_items[0]["is_virtual"], true);
        assert_eq!(lab_items[0]["is_owner_dm"], true);

        // 3. 不传 date 拉取连续最新消息流：同时包含两天跨天对话，并验证正向 after 游标与排除 simulator 假消息
        let stream: Value = client
            .get(format!(
                "{base}/api/messages?bot_id=bot-main&session_key=dm:wo_owner_1&tz_offset_minutes=480"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(stream["status_code"], 0);
        let stream_items = stream["data"]["items"].as_array().unwrap();
        assert_eq!(stream_items.len(), 2);
        assert_eq!(stream["data"]["date"], Value::Null);

        // 连续流正向翻页（after_id + after_created_at）应精准返回后续消息而非丢失中间断层
        let first_id = stream_items[0]["id"].as_i64().unwrap();
        let first_ts = stream_items[0]["created_at"].as_i64().unwrap();
        let newer_stream: Value = client
            .get(format!(
                "{base}/api/messages?bot_id=bot-main&session_key=dm:wo_owner_1&after_id={first_id}&after_created_at={first_ts}&limit=1&tz_offset_minutes=480"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(newer_stream["status_code"], 0);
        let newer_items = newer_stream["data"]["items"].as_array().unwrap();
        assert_eq!(newer_items.len(), 1);
        assert_eq!(newer_items[0]["id"], stream_items[1]["id"]);
        assert_eq!(newer_stream["data"]["has_more_older"], true);
        assert_eq!(newer_stream["data"]["has_more_newer"], false);

        // 3b. POST /api/sessions/update 携带 bot_id 修改 reply_mode 时，应同步更新该机器人渠道 window_configs 且重载不回弹
        let upd_mode: Value = client
            .post(format!("{base}/api/sessions/update"))
            .json(&json!({
                "session_key": "group:wr_team",
                "bot_id": "bot-main",
                "reply_mode": "silent"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(upd_mode["status_code"], 0);
        let main_sess_after_mode: Value = client
            .get(format!(
                "{base}/api/sessions?bot_id=bot-main&exclude_simulator=true&include_virtual_owner=true"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let grp_after = main_sess_after_mode["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|it| it["session_key"] == "group:wr_team")
            .unwrap();
        assert_eq!(grp_after["reply_mode"], "silent");

        // 3c. 主机器人兼容历史空 bot_id 消息，且绝不串入子机器人 bot-lab 的消息（消息流 + 日历双校验）
        state
            .store
            .insert_message_full(
                "m-legacy-empty-bot",
                "wecom",
                "",
                ChatType::Dm,
                "wo_owner_1",
                "dm:wo_owner_1",
                "wo_owner_1",
                "主人",
                "in",
                "历史空bot_id消息兼容回归",
                true,
                "text",
                None,
                Some(day1 - 86_400_000), // 2026-12-12
            )
            .unwrap();
        let main_with_legacy: Value = client
            .get(format!(
                "{base}/api/messages?bot_id=bot-main&session_key=dm:wo_owner_1&tz_offset_minutes=480"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(main_with_legacy["data"]["total"], 3);
        let main_cal: Value = client
            .get(format!(
                "{base}/api/messages/calendar?bot_id=bot-main&session_key=dm:wo_owner_1&month=2026-12&tz_offset_minutes=480"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let main_cal_days = main_cal["data"]["days"].as_array().unwrap();
        assert!(main_cal_days.iter().any(|d| d["date"] == "2026-12-12"));

        // 3d. 虚拟主人私聊降权校验：若 bot-lab 尚未有消息，但 window_configs 已把 dm:wo_owner_1 降权为非超管，绝不合成虚拟主人入口
        let mut settings_demoted = state.store.load_settings();
        if let Some(lab) = settings_demoted.bots.iter_mut().find(|b| b.id == "bot-lab") {
            let non_admin_gid = lab
                .permission_groups
                .iter()
                .find(|g| !g.is_super_admin)
                .map(|g| g.id.clone())
                .unwrap();
            if let Some(ch) = lab.channels.first_mut() {
                ch.window_configs.retain(|w| w.session_key != "dm:wo_owner_1");
                ch.window_configs.push(haro_core::ChannelWindowConfig {
                    session_key: "dm:wo_owner_1".into(),
                    permission_group_id: Some(non_admin_gid),
                    reply_mode: Some(ReplyMode::Silent),
                });
            }
        }
        state.store.save_settings(&settings_demoted).unwrap();
        let lab_demoted: Value = client
            .get(format!(
                "{base}/api/sessions?bot_id=bot-lab&exclude_simulator=true&include_virtual_owner=true"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let lab_demoted_items = lab_demoted["data"]["items"].as_array().unwrap();
        // #94/#92 不变量：已降权的外部 dm:wo_owner_1 绝不合成为虚拟主人入口；
        // #111 新能力：每个机器人始终置顶专属本地桌面直聊会话 desktop_dm:bot-lab（与外部账号隔离）
        assert_eq!(lab_demoted_items.len(), 1);
        assert_eq!(lab_demoted_items[0]["session_key"], "desktop_dm:bot-lab");
        assert_eq!(lab_demoted_items[0]["channel"], "desktop");
        assert_eq!(lab_demoted_items[0]["can_desktop_chat"], true);
        assert!(lab_demoted_items
            .iter()
            .all(|it| it["session_key"] != "dm:wo_owner_1"));

        // 严格遵守 #92 撤权不变量：即使 chat_sessions.trust_tier 仍为 owner，在未授超管的机器人下绝不返回 is_owner_dm=true
        let mut settings_revoked = state.store.load_settings();
        if let Some(lab) = settings_revoked.bots.iter_mut().find(|b| b.id == "bot-lab") {
            lab.owner_user_ids.clear();
            for ch in &mut lab.channels {
                ch.window_configs.clear();
            }
        }
        state.store.save_settings(&settings_revoked).unwrap();
        state
            .store
            .insert_message_full(
                "m-lab-owner-revoked",
                "wecom",
                "bot-lab",
                ChatType::Dm,
                "wo_owner_1",
                "dm:wo_owner_1",
                "wo_owner_1",
                "主人",
                "in",
                "跨机器人非主人私聊测试",
                true,
                "text",
                None,
                Some(day2 + 12_000),
            )
            .unwrap();
        let lab_revoked: Value = client
            .get(format!(
                "{base}/api/sessions?bot_id=bot-lab&exclude_simulator=true&include_virtual_owner=true"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let lab_revoked_items = lab_revoked["data"]["items"].as_array().unwrap();
        assert_eq!(lab_revoked_items.len(), 2);
        assert_eq!(lab_revoked_items[0]["session_key"], "desktop_dm:bot-lab");
        assert_eq!(lab_revoked_items[0]["can_desktop_chat"], true);
        let revoked_ext = lab_revoked_items
            .iter()
            .find(|it| it["session_key"] == "dm:wo_owner_1")
            .expect("should keep external dm:wo_owner_1 as read-only non-owner");
        assert_eq!(revoked_ext["is_owner_dm"], false);
        assert_eq!(revoked_ext["can_desktop_chat"], false);

        let all_real: Value = client
            .get(format!(
                "{base}/api/messages?bot_id=bot-main&exclude_simulator=true&tz_offset_minutes=480"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        // 包含 2 条主人私聊 + 1 条群聊 + 1 条主机器人兼容的历史空 bot_id 消息，绝不含 simulator 或 bot-lab 消息
        assert_eq!(all_real["data"]["total"], 4);
        let all_real_items = all_real["data"]["items"].as_array().unwrap();
        assert!(all_real_items
            .iter()
            .all(|m| m["content"] != "跨机器人非主人私聊测试"));

        // 4. POST /api/skills/delete 删除技能记录成功，再次删除返回 404
        let del_ok: Value = client
            .post(format!("{base}/api/skills/delete"))
            .json(&json!({ "candidate_id": cand.candidate_id }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(del_ok["status_code"], 0);
        assert_eq!(del_ok["data"]["deleted"], true);

        let del_404: Value = client
            .post(format!("{base}/api/skills/delete"))
            .json(&json!({ "candidate_id": cand.candidate_id }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(del_404["status_code"], 404);

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn telegram_channel_api_masks_token_isolates_windows_and_validates_inputs() {
        let tmp = std::env::temp_dir().join(format!("wecom_tg_api_test_{}", uuid::Uuid::new_v4()));
        let state = AppState::bootstrap(tmp.clone()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. 给主机器人添加 Telegram 渠道（关闭 enabled 避免单测访问公网 Telegram API），验证保存、脱敏与代理字段
        let mut settings = state.store.load_settings();
        settings.ensure_bots();
        let mut bot = settings.bots[0].clone();
        let raw_token = "7123456789:AAHVerySecretTestToken_9876";
        bot.channels.push(haro_core::BotChannelConfig {
            id: "ch_tg_1".into(),
            name: "Telegram · 随身助手".into(),
            channel: haro_core::ChannelKind::Telegram,
            enabled: false,
            app_id: String::new(),
            secret: raw_token.into(),
            proxy_url: "socks5://127.0.0.1:1080".into(),
            bot_username: "@haro_tg_bot".into(),
            default_permission_group_id: haro_core::GUEST_GROUP_ID.into(),
            window_configs: vec![haro_core::ChannelWindowConfig {
                session_key: "dm:987654321".into(),
                reply_mode: Some(ReplyMode::Auto),
                permission_group_id: Some(haro_core::SUPER_ADMIN_GROUP_ID.into()),
            }],
        });

        let save_res: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&bot)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(save_res["status_code"], 0);
        let save_text = save_res.to_string();
        assert!(
            !save_text.contains(raw_token) && !save_text.contains("AAHVerySecretTestToken"),
            "接口响应严禁泄露明文 Telegram Bot Token"
        );
        let mask_key = format!("{}:ch_tg_1", bot.id);
        let mask_val = save_res["data"]["settings"]["channel_secret_masks"][&mask_key]
            .as_str()
            .unwrap_or("");
        assert!(mask_val.starts_with("712345") && mask_val.ends_with("9876"));

        // 2. 写入企微与 Telegram 真实会话及机器人回复，校验 channel-windows 与 sessions 互不串扰
        state
            .store
            .ensure_session("dm:wo_u1", ChatType::Dm, "wo_u1", "企微同事", TrustTier::Internal)
            .unwrap();
        state
            .store
            .insert_message_for_bot(
                "wc-in-1",
                "wecom",
                &bot.id,
                ChatType::Dm,
                "wo_u1",
                "dm:wo_u1",
                "wo_u1",
                "企微同事",
                "in",
                "企微你好",
                true,
            )
            .unwrap();
        state
            .store
            .insert_message_for_bot(
                "wc-out-1",
                "digital_employee",
                &bot.id,
                ChatType::Dm,
                "wo_u1",
                "dm:wo_u1",
                "digital_employee",
                &bot.name,
                "out",
                "企微收到",
                false,
            )
            .unwrap();

        state
            .store
            .ensure_session(
                "dm:tg_987654321",
                ChatType::Dm,
                "tg_987654321",
                "Mafty (@mafty_tg)",
                TrustTier::Owner,
            )
            .unwrap();
        state
            .store
            .insert_message_for_bot(
                "tg-in-1",
                "telegram",
                &bot.id,
                ChatType::Dm,
                "tg_987654321",
                "dm:tg_987654321",
                "tg_987654321",
                "Mafty (@mafty_tg)",
                "in",
                "Telegram 你好",
                true,
            )
            .unwrap();
        state
            .store
            .insert_message_for_bot(
                "tg-out-1",
                "digital_employee",
                &bot.id,
                ChatType::Dm,
                "tg_987654321",
                "dm:tg_987654321",
                "digital_employee",
                &bot.name,
                "out",
                "Telegram 收到",
                false,
            )
            .unwrap();

        let wecom_wins: Value = client
            .get(format!(
                "{base}/api/bots/channel-windows?bot_id={}&channel_id=ch_primary",
                bot.id
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let wc_list = wecom_wins["data"]["windows"].as_array().unwrap();
        assert!(wc_list.iter().any(|w| w["session_key"] == "dm:wo_u1"));
        assert!(
            wc_list.iter().all(|w| w["session_key"] != "dm:tg_987654321"),
            "企微窗口列表不得串入 Telegram 会话"
        );

        let tg_wins: Value = client
            .get(format!(
                "{base}/api/bots/channel-windows?bot_id={}&channel_id=ch_tg_1",
                bot.id
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let tg_list = tg_wins["data"]["windows"].as_array().unwrap();
        assert!(tg_list.iter().any(|w| w["session_key"] == "dm:tg_987654321" && w["is_super_admin"] == true));
        assert!(
            tg_list.iter().all(|w| w["session_key"] != "dm:wo_u1"),
            "Telegram 窗口列表不得串入企微会话"
        );

        // 3. /api/sessions 返回明确 channel 字段区分 telegram 与 wecom
        let sess_res: Value = client
            .get(format!(
                "{base}/api/sessions?bot_id={}&exclude_simulator=true",
                bot.id
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let sess_items = sess_res["data"]["items"].as_array().unwrap();
        let tg_sess = sess_items
            .iter()
            .find(|s| s["session_key"] == "dm:tg_987654321")
            .unwrap();
        let wc_sess = sess_items
            .iter()
            .find(|s| s["session_key"] == "dm:wo_u1")
            .unwrap();
        assert_eq!(tg_sess["channel"], "telegram");
        assert_eq!(wc_sess["channel"], "wecom");

        // 4. 非法代理与空 Token 校验返回 400
        let bad_verify: Value = client
            .post(format!("{base}/api/channels/telegram/verify"))
            .json(&json!({ "bot_token": "", "proxy_url": "" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_verify["status_code"], 400);

        let bad_proxy_verify: Value = client
            .post(format!("{base}/api/channels/telegram/verify"))
            .json(&json!({ "bot_token": "123:abc", "proxy_url": "ftp://bad:21" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_proxy_verify["status_code"], 400);

        // 5. 带认证凭据的代理地址在接口响应中脱敏，但未修改重新保存时保留原凭据
        let mut bot_with_auth_proxy = bot.clone();
        bot_with_auth_proxy.channels[1].proxy_url = "HTTP://alice:myproxypass@127.0.0.1:7890".into();
        let auth_save: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&bot_with_auth_proxy)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(auth_save["status_code"], 0);
        assert!(
            !auth_save.to_string().contains("myproxypass"),
            "接口响应严禁泄露代理密码"
        );
        // 模拟前端回传脱敏代理再次保存：后端应保留完整原始代理地址
        let mut resave_masked = bot_with_auth_proxy.clone();
        resave_masked.channels[1].secret.clear();
        resave_masked.channels[1].proxy_url = "http://***@127.0.0.1:7890".into();
        let auth_resave: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&resave_masked)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(auth_resave["status_code"], 0);
        let stored_after = state.store.load_settings();
        assert_eq!(
            stored_after.bots[0].channels[1].proxy_url,
            "http://alice:myproxypass@127.0.0.1:7890"
        );

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn zero_channel_local_bot_and_desktop_chat_send_api_security_and_isolation() {
        let (state, tmp) = test_app_state();
        let mut settings = state.store.load_settings();
        settings.ensure_bots();
        settings.bots[0].owner_user_ids = vec!["wo_boss".into()];
        settings.bots[0].channels[0].app_id = "aib_main".into();
        settings.bots[0].channels[0].secret = "sec_main_keep".into();
        settings.bots[0].channels[0].window_configs.push(haro_core::ChannelWindowConfig {
            session_key: "dm:wo_boss".into(),
            reply_mode: Some(ReplyMode::Auto),
            permission_group_id: Some(haro_core::SUPER_ADMIN_GROUP_ID.into()),
        });
        settings.bots[0].validate_and_normalize_channels_and_permissions().unwrap();
        settings.sync_runtime_from_primary_bot();
        state.store.save_settings(&settings).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");
        let token = state.local_access_token.as_str();

        // 1. 新建零外部渠道纯本地机器人，无需填写企微或 Telegram 凭证即可保存成功
        let local_payload = json!({
            "id": "",
            "name": "纯本地研发助手",
            "channel": "wecom",
            "enabled": true,
            "app_id": "",
            "secret": "",
            "owner_user_ids": [],
            "orchestrator_harness": "antigravity",
            "default_worker_harness": "codex",
            "workspace_root": tmp.to_string_lossy(),
            "routing_rules": [],
            "channels": [],
            "channels_initialized": true,
            "permission_groups": []
        });
        let save_res: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&local_payload)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(save_res["status_code"], 0, "零渠道机器人应直接保存成功: {save_res}");
        let local_bot_id = save_res["data"]["bot_id"].as_str().unwrap().to_string();
        let saved_settings = state.store.load_settings();
        let saved_local = saved_settings
            .bots
            .iter()
            .find(|b| b.id == local_bot_id)
            .unwrap();
        assert!(saved_local.channels.is_empty());
        assert!(saved_local.channels_initialized);

        // 2. /api/sessions?bot_id=<local_bot>&include_virtual_owner=true 自动置顶 desktop_dm:<bot_id>
        let sess_res: Value = client
            .get(format!(
                "{base}/api/sessions?bot_id={local_bot_id}&exclude_simulator=true&include_virtual_owner=true"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(sess_res["status_code"], 0);
        let items = sess_res["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        let expected_sk = format!("desktop_dm:{local_bot_id}");
        assert_eq!(items[0]["session_key"], expected_sk);
        assert_eq!(items[0]["is_owner_dm"], true);
        assert_eq!(items[0]["can_desktop_chat"], true);
        assert_eq!(items[0]["channel"], "desktop");

        // 3. POST /api/chat/send 安全边界校验：无 token 401、外域 Origin 403、无本地来源跨站 Sec-Fetch-Site 403
        let unauth_resp = client
            .post(format!("{base}/api/chat/send"))
            .json(&json!({ "bot_id": local_bot_id, "session_key": expected_sk, "content": "hi" }))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth_resp.status(), axum::http::StatusCode::UNAUTHORIZED);

        for evil_origin in [
            "https://evil.example",
            "http://localhost:8787.evil.com",
            "null",
        ] {
            let evil_origin_resp = client
                .post(format!("{base}/api/chat/send"))
                .header("x-haro-token", token)
                .header("origin", evil_origin)
                .header("sec-fetch-site", "cross-site")
                .json(&json!({ "bot_id": local_bot_id, "session_key": expected_sk, "content": "hi" }))
                .send()
                .await
                .unwrap();
            assert_eq!(
                evil_origin_resp.status(),
                axum::http::StatusCode::FORBIDDEN,
                "expected 403 for evil origin {evil_origin}"
            );
        }

        let cross_site_resp = client
            .post(format!("{base}/api/chat/send"))
            .header("x-haro-token", token)
            .header("sec-fetch-site", "cross-site")
            .json(&json!({ "bot_id": local_bot_id, "session_key": expected_sk, "content": "hi" }))
            .send()
            .await
            .unwrap();
        assert_eq!(cross_site_resp.status(), axum::http::StatusCode::FORBIDDEN);

        // 4. 严禁代发外部消息：群聊 / 非主人私聊 / 模拟窗口 / 其他机器人本地会话一律 403
        let forbidden_targets = [
            "group:wr_team",
            "dm:wo_colleague",
            "dm:sim_owner",
            "desktop_dm:bot-wecom-main",
        ];
        for bad_sk in forbidden_targets {
            let resp = client
                .post(format!("{base}/api/chat/send"))
                .header("x-haro-token", token)
                .header("origin", "tauri://localhost")
                .header("sec-fetch-site", "cross-site")
                .json(&json!({
                    "bot_id": local_bot_id,
                    "session_key": bad_sk,
                    "content": "越权测试"
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                axum::http::StatusCode::FORBIDDEN,
                "expected 403 for {bad_sk}"
            );
            let body: Value = resp.json().await.unwrap();
            assert_eq!(body["status_code"], 403);
        }

        // 5. 模拟真实 macOS / Windows Tauri WebView 请求头（Origin + Sec-Fetch-Site: cross-site + x-haro-token）
        // 发送纯本地机器人 desktop_dm:<bot_id> 与已有企微主机器人主人私聊 dm:<owner> 均应 200 正常放行
        let ok_resp = client
            .post(format!("{base}/api/chat/send"))
            .header("x-haro-token", token)
            .header("origin", "tauri://localhost")
            .header("sec-fetch-site", "cross-site")
            .json(&json!({
                "bot_id": local_bot_id,
                "session_key": expected_sk,
                "content": "你好，本地机器人",
                "client_msg_uid": "desk-idem-001"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(ok_resp.status(), axum::http::StatusCode::OK);
        let ok_body: Value = ok_resp.json().await.unwrap();
        assert_eq!(ok_body["status_code"], 0);
        assert_eq!(ok_body["data"]["session_key"], expected_sk);
        assert_eq!(ok_body["data"]["message"]["channel"], "desktop");
        assert_eq!(ok_body["data"]["message"]["direction"], "in");

        let main_bot = state.store.load_settings().bots[0].clone();
        let owner_uid = main_bot
            .owner_user_ids
            .first()
            .cloned()
            .unwrap_or_else(|| "wo_owner_test".to_string());
        let mut settings_with_owner = state.store.load_settings();
        if !settings_with_owner.owner_user_ids.iter().any(|u| u == &owner_uid) {
            settings_with_owner.owner_user_ids.push(owner_uid.clone());
        }
        if let Some(primary) = settings_with_owner.bots.first_mut() {
            if !primary.owner_user_ids.iter().any(|u| u == &owner_uid) {
                primary.owner_user_ids.push(owner_uid.clone());
            }
            if let Some(ch) = primary.channels.first_mut()
                && !ch.window_configs.iter().any(|w| w.session_key == format!("dm:{owner_uid}"))
            {
                ch.window_configs.push(haro_core::ChannelWindowConfig {
                    session_key: format!("dm:{owner_uid}"),
                    reply_mode: None,
                    permission_group_id: Some("super_admin".into()),
                });
            }
        }
        state.store.save_settings(&settings_with_owner).unwrap();

        let primary_ok_resp = client
            .post(format!("{base}/api/chat/send"))
            .header("x-haro-token", token)
            .header("origin", "https://tauri.localhost")
            .header("sec-fetch-site", "cross-site")
            .json(&json!({
                "bot_id": main_bot.id,
                "session_key": format!("dm:{owner_uid}"),
                "content": "主机器人桌面端直聊回归验证",
                "client_msg_uid": "desk-primary-001"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(primary_ok_resp.status(), axum::http::StatusCode::OK);
        let primary_ok_body: Value = primary_ok_resp.json().await.unwrap();
        assert_eq!(primary_ok_body["status_code"], 0);
        assert_eq!(primary_ok_body["data"]["session_key"], format!("dm:{owner_uid}"));
        assert_eq!(primary_ok_body["data"]["message"]["channel"], "desktop");

        let dup_body: Value = client
            .post(format!("{base}/api/chat/send"))
            .header("x-haro-token", token)
            .json(&json!({
                "bot_id": local_bot_id,
                "session_key": expected_sk,
                "content": "你好，本地机器人",
                "client_msg_uid": "desk-idem-001"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(dup_body["data"]["status"], "duplicate_ignored");

        // 6. 删除已有机器人最后一个外部渠道并保存时，不得回填旧 secret 或复活 ch_primary
        let mut stripped = state.store.load_settings().bots[0].clone();
        stripped.channels.clear();
        stripped.channels_initialized = true;
        stripped.app_id.clear();
        stripped.secret.clear();
        stripped.owner_user_ids.clear();
        let strip_res: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&stripped)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(strip_res["status_code"], 0);
        let reloaded_main = state
            .store
            .load_settings()
            .bots
            .into_iter()
            .find(|b| b.id == stripped.id)
            .unwrap();
        assert!(reloaded_main.channels.is_empty());
        assert!(reloaded_main.secret.is_empty());

        // 7. 应用内本地直聊窗口 desktop_dm:<bot_id> 禁止被设为静默观察
        let silent_local: Value = client
            .post(format!("{base}/api/sessions/update"))
            .json(&json!({
                "session_key": expected_sk,
                "reply_mode": "silent"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(silent_local["status_code"], 400);

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn first_run_zero_bot_state_and_creating_first_zero_channel_bot_works() {
        let tmp = std::env::temp_dir().join(format!("haro-first-run-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let state = AppState::bootstrap(tmp.clone()).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. 全新空库首次 GET /api/state 返回 0 个机器人，不自动注入幽灵 bot-wecom-main
        let state_res: Value = client
            .get(format!("{base}/api/state"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(state_res["status_code"], 0);
        let initial_bots = state_res["data"]["settings"]["bots"].as_array().unwrap();
        assert!(initial_bots.is_empty(), "全新空库应返回 0 个机器人: {initial_bots:?}");

        // 2. 通过引导提交流程创建第一个无渠道纯本地机器人，仅落盘这 1 个机器人
        let create_payload = json!({
            "id": "",
            "name": "哈罗助手",
            "channel": "wecom",
            "enabled": true,
            "app_id": "",
            "secret": "",
            "owner_user_ids": [],
            "orchestrator_harness": "antigravity",
            "orchestrator_model": "flash",
            "default_worker_harness": "antigravity",
            "default_worker_model": null,
            "workspace_root": tmp.to_string_lossy(),
            "routing_rules": [],
            "channels": [],
            "channels_initialized": true,
            "permission_groups": []
        });
        let save_res: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&create_payload)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(save_res["status_code"], 0, "首次创建无渠道机器人应成功: {save_res}");
        let created_bot_id = save_res["data"]["bot_id"].as_str().unwrap().to_string();
        let bots_after = save_res["data"]["settings"]["bots"].as_array().unwrap();
        assert_eq!(bots_after.len(), 1, "首次创建后应只有 1 个机器人，不得附带幽灵默认机器人");
        assert_eq!(bots_after[0]["id"], created_bot_id);
        assert_eq!(bots_after[0]["name"], "哈罗助手");
        assert!(bots_after[0]["channels"].as_array().unwrap().is_empty());
        assert_eq!(bots_after[0]["channels_initialized"], true);

        // 3. 创建完成后即可直接查询并置顶该机器人的本地直聊主人窗口
        let sess_res: Value = client
            .get(format!(
                "{base}/api/sessions?bot_id={created_bot_id}&exclude_simulator=true&include_virtual_owner=true"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(sess_res["status_code"], 0);
        let items = sess_res["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["session_key"], format!("desktop_dm:{created_bot_id}"));
        assert_eq!(items[0]["can_desktop_chat"], true);

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn legacy_user_with_existing_real_chat_without_saved_settings_keeps_default_bot() {
        let tmp = std::env::temp_dir().join(format!("haro-legacy-chat-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let state = AppState::bootstrap(tmp.clone()).unwrap();

        // 模拟老用户曾在旧版默认 bot-wecom-main 的 desktop_dm 中聊过天，但从未保存过 app_settings
        state
            .store
            .ensure_session(
                "desktop_dm:bot-wecom-main",
                ChatType::Dm,
                "desktop_owner:bot-wecom-main",
                "主人",
                TrustTier::Owner,
            )
            .unwrap();
        let loaded = state.store.load_settings();
        assert_eq!(loaded.bots.len(), 1);
        assert_eq!(loaded.bots[0].id, "bot-wecom-main");

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn task_resume_endpoint_enforces_local_auth_and_hub_tool_enforces_permissions() {
        use haro_core::HarnessKind;

        let tmp = std::env::temp_dir().join(format!("haro-srv-resume-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let ws = tmp.join("task-ws");
        std::fs::create_dir_all(&ws).unwrap();

        let state = AppState::bootstrap(tmp.clone()).unwrap();
        let mut settings = state.store.load_settings();
        settings.owner_user_ids = vec!["mafty".into()];
        settings.ensure_bots();
        state.store.save_settings(&settings).unwrap();

        state
            .store
            .ensure_session("dm:mafty", ChatType::Dm, "mafty", "主人", TrustTier::Owner)
            .unwrap();
        state
            .store
            .ensure_session("dm:guest1", ChatType::Dm, "guest1", "访客", TrustTier::External)
            .unwrap();

        // 创建一条已失败且有原会话 ID 的 owner_only 任务
        let created = state
            .store
            .create_task(
                "T-api-resume-1",
                "中断排查任务",
                "排查线上慢查询",
                "owner_only",
                HarnessKind::Codex,
                ws.to_str().unwrap(),
                "dm:mafty",
                "failed",
                "执行异常",
            )
            .unwrap();
        state
            .store
            .update_task(
                "T-api-resume-1",
                None,
                None,
                Some("上次异常中断"),
                Some("codex:sess-api-1"),
            )
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let app = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1. 无 x-haro-token 必须返回 401
        let unauth = client
            .post(format!("{base}/api/tasks/resume"))
            .json(&json!({ "task_id": created.short_ref() }))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        // 2. 非法外部 Origin 必须返回 403
        let bad_origin = client
            .post(format!("{base}/api/tasks/resume"))
            .header("x-haro-token", state.local_access_token.as_str())
            .header("origin", "https://evil.example")
            .json(&json!({ "task_id": created.short_ref() }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_origin.status(), reqwest::StatusCode::FORBIDDEN);

        // 3. 全局急停开启时返回 403 且保持原状态不动
        state.store.set_kill_switch(true).unwrap();
        let ks_res: Value = client
            .post(format!("{base}/api/tasks/resume"))
            .header("x-haro-token", state.local_access_token.as_str())
            .header("origin", "tauri://localhost")
            .header("sec-fetch-site", "cross-site")
            .json(&json!({ "task_id": created.short_ref() }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ks_res["status_code"], 403);
        state.store.set_kill_switch(false).unwrap();

        // 4. 访客调用 MCP /api/hub/resume-task 必须被权限校验拦截
        let guest_err = state
            .orchestrator
            .tool_resume_task("dm:guest1", &created.short_ref(), None)
            .unwrap_err();
        assert!(guest_err.to_string().contains("403:"));

        // 5. 合法 Tauri 桌面端请求（含补充说明）成功原地续跑，保留原 task_id、short_id 与 worker_session_id
        let ok_res: Value = client
            .post(format!("{base}/api/tasks/resume"))
            .header("x-haro-token", state.local_access_token.as_str())
            .header("origin", "tauri://localhost")
            .header("sec-fetch-site", "cross-site")
            .json(&json!({
                "task_id": created.short_ref(),
                "instruction": "重点核对索引命中率"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ok_res["status_code"], 0);
        assert_eq!(ok_res["data"]["resumed"], true);
        assert_eq!(ok_res["data"]["reused_session"], true);
        assert_eq!(ok_res["data"]["task_id"], "T-api-resume-1");
        assert_eq!(ok_res["data"]["short_id"], created.short_id);
        assert_eq!(ok_res["data"]["session_id"], "codex:sess-api-1");

        // 6. 取消该任务后验证非终态已完成任务不可续跑
        let _ = state
            .workers
            .cancel_task("T-api-resume-1", TrustTier::Owner)
            .await;
        state
            .store
            .update_task("T-api-resume-1", Some("done"), Some("执行完成"), Some("ok"), None)
            .unwrap();
        let done_res: Value = client
            .post(format!("{base}/api/tasks/resume"))
            .header("x-haro-token", state.local_access_token.as_str())
            .header("origin", "http://127.0.0.1:8787")
            .json(&json!({ "task_id": "T-api-resume-1" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(done_res["status_code"], 409);

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn api_save_bot_deletes_primary_wecom_without_resurrection_and_previews_kook_outbound_image() {
        let tmp = std::env::temp_dir().join(format!("haro-ch-del-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let state = AppState::bootstrap(tmp.clone()).unwrap();

        // 1. 构造含原主企微渠道 ch_primary + KOOK 渠道的机器人并落盘
        let mut settings = state.store.load_settings();
        settings.channels.wecom.enabled = true;
        settings.channels.wecom.bot_id = "aib_legacy_wecom".into();
        settings.channels.wecom.secret = "sec_legacy_wecom".into();
        settings.owner_user_ids = vec!["wo_legacy".into()];
        settings.ensure_bots();
        settings.bots[0].channels.push(haro_core::BotChannelConfig {
            id: "ch_kook_1".into(),
            name: "KOOK · 个人中枢".into(),
            channel: haro_core::ChannelKind::Kook,
            enabled: true,
            app_id: String::new(),
            secret: "1/kook-token==".into(),
            proxy_url: String::new(),
            bot_username: "Haro#8888".into(),
            default_permission_group_id: haro_core::GUEST_GROUP_ID.into(),
            window_configs: vec![haro_core::ChannelWindowConfig {
                session_key: "dm:kook_3597329697".into(),
                reply_mode: Some(ReplyMode::Auto),
                permission_group_id: Some(haro_core::SUPER_ADMIN_GROUP_ID.into()),
            }],
        });
        settings.bots[0]
            .validate_and_normalize_channels_and_permissions()
            .unwrap();
        settings.sync_runtime_from_primary_bot();
        state.store.save_settings(&settings).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let app = build_router(state.clone(), None);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 2. 通过 /api/bots/save 删除 ch_primary 企微渠道，仅保留 KOOK 渠道
        let mut payload = settings.bots[0].clone();
        payload.channels.retain(|c| c.id != haro_core::PRIMARY_CHANNEL_ID);
        payload.channels[0].secret.clear(); // 留空测试服务端自动保留 KOOK 已存密钥
        payload.channels_initialized = true;
        payload.sync_legacy_fields_from_channels();

        let save_res: Value = client
            .post(format!("{base}/api/bots/save"))
            .header("x-haro-token", state.local_access_token.as_str())
            .json(&payload)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(save_res["status_code"], 0);

        // 3. 重新打开 SQLite 验证重启后加载：企微渠道彻底消失且永不复活，KOOK 密钥完整保留
        let reopened = Store::open(&tmp.join("state.db")).unwrap();
        let reloaded = reopened.load_settings();
        let bot = &reloaded.bots[0];
        assert!(bot.channels_initialized);
        assert_eq!(bot.channels.len(), 1);
        assert_eq!(bot.channels[0].id, "ch_kook_1");
        assert_eq!(bot.channels[0].channel, haro_core::ChannelKind::Kook);
        assert_eq!(bot.channels[0].secret, "1/kook-token==");
        assert_eq!(bot.channel, haro_core::ChannelKind::Kook);
        assert!(bot.app_id.is_empty());
        assert!(!reloaded.channels.wecom.enabled);
        assert!(reloaded.channels.wecom.bot_id.is_empty());
        assert!(reloaded.channels.wecom.secret.is_empty());

        // 4. 测试桌面端出站图片消息（KOOK 窗口）经 /api/messages/image 正常返回图片字节，且历史旧卡片预览不泄露 JSON
        let img_dir = tmp.join("tasks/T-kook-img");
        std::fs::create_dir_all(&img_dir).unwrap();
        let img_file = img_dir.join("preview.png");
        // 最小合法 1x1 PNG（含完整签名、IHDR、IDAT、IEND）
        let png_bytes: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A,
            0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
            0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
            0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
            0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41,
            0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
            0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
            0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
            0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        std::fs::write(&img_file, png_bytes).unwrap();

        state
            .store
            .insert_message_with_media_for_bot(
                "img-kook-out-1",
                "digital_employee",
                &bot.id,
                ChatType::Dm,
                "kook_3597329697",
                "dm:kook_3597329697",
                "digital_employee",
                &bot.name,
                "out",
                "[图片] preview.png（0.1 KB）",
                false,
                "image",
                Some(&json!({
                    "file_name": "preview.png",
                    "image_path": img_file.to_string_lossy(),
                    "format": "png",
                    "mime": "image/png"
                })),
            )
            .unwrap();

        let img_resp = client
            .get(format!("{base}/api/messages/image?msg_uid=img-kook-out-1"))
            .send()
            .await
            .unwrap();
        assert_eq!(img_resp.status(), reqwest::StatusCode::OK);
        assert_eq!(
            img_resp.headers().get(reqwest::header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        assert_eq!(img_resp.bytes().await.unwrap().as_ref(), png_bytes);

        // 验证旧版 KOOK 卡片 JSON 在会话摘要中不再原样露出 JSON
        let legacy_card_msg = Message {
            id: 99,
            msg_uid: "kook-old-card-1".into(),
            channel: "kook".into(),
            bot_id: bot.id.clone(),
            chat_type: ChatType::Dm,
            chat_id: "kook_3597329697".into(),
            session_key: "dm:kook_3597329697".into(),
            sender_id: "kook_3597329697".into(),
            sender_name: "主人".into(),
            direction: "in".into(),
            content: r#"[{"type":"card","modules":[{"type":"container","elements":[{"type":"image","src":"https://img.kookapp.cn/assets/old.png"}]}]}]"#.into(),
            is_mentioned: true,
            created_at: 1798365000000,
            msg_type: "text".into(),
            media_meta: None,
        };
        assert_eq!(summarize_message_preview(&legacy_card_msg), "[图片]");

        server_handle.abort();
        let _ = std::fs::remove_dir_all(tmp);
    }
}
