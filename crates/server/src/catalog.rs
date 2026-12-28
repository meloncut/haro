use crate::{AppState, err, map_tool_result, ok};
use axum::{
    Extension, Json, Router,
    extract::{OriginalUri, Query, State},
    http::{HeaderMap, Request, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use haro_core::{ChatType, SpaceGovernanceSettings, TrustTier, catalog::CatalogQuery};

/// Marker attached only by the local Unix domain socket MCP listener (`0o600`).
#[derive(Clone, Copy, Debug)]
pub struct McpSocketTransport(pub bool);

fn is_valid_loopback_http_origin(origin: &str) -> bool {
    let Some(authority) = origin.strip_prefix("http://") else {
        return false;
    };
    if authority.is_empty()
        || authority.contains('/')
        || authority.contains('@')
        || authority.contains('?')
        || authority.contains('#')
    {
        return false;
    }
    let (host, port_opt) = if let Some(rest) = authority.strip_prefix("[::1]") {
        if rest.is_empty() {
            ("[::1]", None)
        } else if let Some(port) = rest.strip_prefix(':') {
            ("[::1]", Some(port))
        } else {
            return false;
        }
    } else if let Some((h, p)) = authority.split_once(':') {
        (h, Some(p))
    } else {
        (authority, None)
    };
    if !matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        return false;
    }
    match port_opt {
        None => true,
        Some(p) => !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok_and(|n| n > 0),
    }
}

pub(crate) fn is_trusted_local_origin(raw: &str) -> bool {
    let origin = raw.trim();
    if origin.is_empty() {
        return false;
    }
    let lower = origin.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "tauri://localhost" | "http://tauri.localhost" | "https://tauri.localhost"
    ) || is_valid_loopback_http_origin(&lower)
}

fn extract_origin_from_referer(referer: &str) -> Option<&str> {
    let trimmed = referer.trim();
    let scheme_idx = trimmed.find("://")?;
    let after_scheme = &trimmed[scheme_idx + 3..];
    let end_offset = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let origin = &trimmed[..scheme_idx + 3 + end_offset];
    (!origin.is_empty()).then_some(origin)
}

pub(crate) async fn authorize(
    State(st): State<AppState>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let valid = req
        .headers()
        .get("x-haro-token")
        .and_then(|h| h.to_str().ok())
        .is_some_and(|v| v == st.local_access_token.as_str());
    if !valid {
        tracing::warn!(
            method = %req.method(),
            path = %req.uri().path(),
            "拒绝受保护本地接口：缺少或无效的 x-haro-token"
        );
        return (
            StatusCode::UNAUTHORIZED,
            err(401, "本地安全校验未通过，请在 Haro 桌面应用内使用或重新打开应用"),
        )
            .into_response();
    }

    let raw_origin_header = req.headers().get("origin");
    let has_trusted_origin = match raw_origin_header {
        Some(raw) => {
            let Some(origin) = raw.to_str().ok().map(str::trim).filter(|s| !s.is_empty()) else {
                tracing::warn!(
                    method = %req.method(),
                    path = %req.uri().path(),
                    "拒绝受保护本地接口：Origin 请求头为空或格式非法"
                );
                return (
                    StatusCode::FORBIDDEN,
                    err(403, "请求来源未通过本地安全校验"),
                )
                    .into_response();
            };
            if !is_trusted_local_origin(origin) {
                tracing::warn!(
                    method = %req.method(),
                    path = %req.uri().path(),
                    origin = %origin,
                    "拒绝受保护本地接口：Origin 不在本地受信任白名单内"
                );
                return (
                    StatusCode::FORBIDDEN,
                    err(403, "请求来源未通过本地安全校验"),
                )
                    .into_response();
            }
            true
        }
        None => false,
    };

    if let Some(fetch_site) = req
        .headers()
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        && fetch_site.trim().eq_ignore_ascii_case("cross-site")
    {
        // macOS/Windows Tauri WebView 从 tauri://localhost 或 http(s)://tauri.localhost 访问
        // http://127.0.0.1:<port> 时，现代浏览器引擎会自动附带 Sec-Fetch-Site: cross-site。
        // 只要同时通过了有效 x-haro-token 且 Origin（或无 Origin 时的 Referer）属于受信任本地桌面来源，予以放行；
        // 其余未携带受信任本地来源的 cross-site 请求一律硬拦 403。
        let trusted_referer = !has_trusted_origin
            && raw_origin_header.is_none()
            && req
                .headers()
                .get(header::REFERER)
                .and_then(|v| v.to_str().ok())
                .and_then(extract_origin_from_referer)
                .is_some_and(is_trusted_local_origin);
        if !has_trusted_origin && !trusted_referer {
            tracing::warn!(
                method = %req.method(),
                path = %req.uri().path(),
                sec_fetch_site = %fetch_site,
                "拒绝受保护本地接口：cross-site 请求未携带受信任的本地桌面来源"
            );
            return (
                StatusCode::FORBIDDEN,
                err(403, "当前跨站请求被本地安全策略拦截"),
            )
                .into_response();
        }
    }

    next.run(req).await
}
pub fn router(st: AppState) -> Router<AppState> {
    let mut r = Router::new()
        .route("/api/get-epic-board", get(board))
        .route("/api/get-epic-timeline", get(timeline))
        .route("/api/get-epic-resource", get(resource))
        .route("/api/get-epic-resource-image", get(resource_image))
        .route("/api/get-engine-session", get(session))
        .route("/api/get-engine-session-history", get(session_history))
        .route("/api/open-engine-session", post(open_session))
        .route("/api/get-epic-task", get(task))
        .route("/api/preview-epic-merge", post(preview_merge))
        .route("/api/preview-epic-archive", post(preview_archive))
        .route("/api/preview-catalog-backfill", post(preview_backfill))
        .route("/api/archive-engine-session", post(archive_session))
        .route("/api/unarchive-engine-session", post(archive_session))
        .route("/api/archive-sync-status", get(archive_sync_status))
        .route("/api/verify-archive-adapter", post(verify_archive_adapter))
        .route("/api/disable-archive-adapter", post(disable_archive_adapter))
        .route("/api/maintenance/status", get(maintenance_status))
        .route("/api/maintenance/settings", post(save_maintenance_settings))
        .route("/api/maintenance/prune", post(run_maintenance_prune));
    for name in [
        "create-theme",
        "update-theme",
        "create-epic",
        "update-epic",
        "move-epic",
        "assign-task-epic",
        "merge-epics",
        "archive-epic",
        "reopen-epic",
        "apply-catalog-backfill",
    ] {
        r = r.route(&format!("/api/{name}"), post(command));
    }
    r.route_layer(middleware::from_fn_with_state(st, authorize))
}
async fn board(State(st): State<AppState>, Query(q): Query<CatalogQuery>) -> Json<Value> {
    st.archive_sync.request_reconcile();
    map_tool_result(st.store.catalog_board(TrustTier::Owner, &q))
}
#[derive(Deserialize)]
struct Timeline {
    epic_id: String,
    include_archived: Option<bool>,
    kinds: Option<String>,
    order: Option<String>,
    last_id: Option<String>,
    page_size: Option<usize>,
}
async fn timeline(State(st): State<AppState>, Query(q): Query<Timeline>) -> Json<Value> {
    map_tool_result(st.store.epic_timeline_ordered(
        TrustTier::Owner,
        &q.epic_id,
        q.include_archived.unwrap_or(true),
        q.kinds.as_deref().unwrap_or("task"),
        q.last_id.as_deref(),
        q.page_size.unwrap_or(50),
        q.order.as_deref(),
    ))
}
#[derive(Deserialize)]
struct Resource {
    resource_id: String,
}
async fn resource(State(st): State<AppState>, Query(q): Query<Resource>) -> Json<Value> {
    let store = st.store.clone();
    let rid = q.resource_id;
    match tokio::task::spawn_blocking(move || store.catalog_resource(TrustTier::Owner, &rid))
        .await
    {
        Ok(res) => map_tool_result(res),
        Err(e) => err(500, format!("读取资料失败: {e}")),
    }
}
async fn resource_image(State(st): State<AppState>, Query(q): Query<Resource>) -> Response {
    let store = st.store.clone();
    let blocked = crate::task_image_blocked_roots(&st);
    let rid = q.resource_id;
    let loaded = tokio::task::spawn_blocking(move || -> anyhow::Result<haro_channels::ValidatedImage> {
        let path = store.catalog_resource_image_path(TrustTier::Owner, &rid)?;
        haro_channels::validate_image_path_and_load(&path.to_string_lossy(), &blocked)
    })
    .await;
    match loaded {
        Ok(Ok(img)) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, img.mime_type)],
            img.bytes,
        )
            .into_response(),
        Ok(Err(e)) => {
            let msg = e.to_string();
            let status = if msg.starts_with("403:") {
                StatusCode::FORBIDDEN
            } else if msg.starts_with("400:") {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::NOT_FOUND
            };
            (
                status,
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                msg.into_bytes(),
            )
                .into_response()
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            b"image load failed".to_vec(),
        )
            .into_response(),
    }
}
#[derive(Deserialize)]
struct Session {
    session_uid: String,
    last_id: Option<i64>,
    epic_id: Option<String>,
}
async fn session(State(st): State<AppState>, Query(q): Query<Session>) -> Json<Value> {
    map_tool_result(st.store.engine_session_segments(
        TrustTier::Owner,
        &q.session_uid,
        q.last_id.unwrap_or(0),
        q.epic_id.as_deref(),
    ))
}
async fn command(
    State(st): State<AppState>,
    OriginalUri(uri): OriginalUri,
    Json(args): Json<Value>,
) -> Json<Value> {
    let action = uri.path().trim_start_matches("/api/");
    match st.store.catalog_command(TrustTier::Owner, action, &args) {
        Ok(result) => {
            let kind = match action {
                "create-theme" | "update-theme" => "theme_updated",
                "assign-task-epic" => "task_assignment_updated",
                "apply-catalog-backfill" => "catalog_backfill_updated",
                _ => "epic_updated",
            };
            st.bus.publish(kind,&json!({"id":result["epic_id"].as_str().or_else(||result["theme_id"].as_str()).or_else(||result["task_id"].as_str()),"version":result["version"],"changed_fields":[action]}));
            st.archive_sync.wake();
            ok(result)
        }
        Err(e) => map_tool_result(Err(e)),
    }
}
async fn preview_merge(State(st): State<AppState>, Json(q): Json<Value>) -> Json<Value> {
    map_tool_result(st.store.preview_epic_merge(
        TrustTier::Owner,
        q["source_id"].as_str().unwrap_or(""),
        q["target_id"].as_str().unwrap_or(""),
    ))
}
async fn preview_archive(State(st): State<AppState>, Json(q): Json<Value>) -> Json<Value> {
    map_tool_result(
        st.store
            .preview_epic_archive(TrustTier::Owner, q["epic_id"].as_str().unwrap_or("")),
    )
}
async fn preview_backfill(State(st): State<AppState>) -> Json<Value> {
    map_tool_result(st.store.catalog_preview())
}
async fn archive_session(
    State(st): State<AppState>,
    OriginalUri(uri): OriginalUri,
    Json(q): Json<Value>,
) -> Json<Value> {
    let result = st.store.queue_session_archive(
        TrustTier::Owner,
        q["session_uid"].as_str().unwrap_or(""),
        uri.path() == "/api/archive-engine-session",
        q["request_id"].as_str().unwrap_or(""),
        q["expected_version"].as_i64().unwrap_or(-1),
    );
    st.archive_sync.wake();
    map_tool_result(result)
}
#[derive(Deserialize)]
struct SessionHistoryQuery {
    session_uid: String,
    cursor: Option<usize>,
    limit: Option<usize>,
}
async fn session_history(
    State(st): State<AppState>,
    Query(q): Query<SessionHistoryQuery>,
) -> Json<Value> {
    let store = st.store.clone();
    let uid = q.session_uid;
    let cursor = q.cursor.unwrap_or(0);
    let limit = q.limit.unwrap_or(50);
    match tokio::task::spawn_blocking(move || {
        store.engine_session_history(TrustTier::Owner, &uid, cursor, limit)
    })
    .await
    {
        Ok(res) => map_tool_result(res),
        Err(e) => err(500, format!("读取完整历史记录失败: {e}")),
    }
}
#[derive(Deserialize)]
struct OpenSessionReq {
    session_uid: String,
    #[serde(default)]
    dry_run: bool,
}
async fn open_session(
    State(st): State<AppState>,
    Json(req): Json<OpenSessionReq>,
) -> Json<Value> {
    let info = match st
        .store
        .engine_session_launch_info(TrustTier::Owner, &req.session_uid)
    {
        Ok(v) => v,
        Err(e) => return map_tool_result(Err(e)),
    };
    let engine = info["engine"].as_str().unwrap_or("").to_string();
    let sid = info["engine_session_id"].as_str().unwrap_or("").to_string();
    let workspace = info["workspace_path"].as_str().unwrap_or("").to_string();
    let archive_state = info["archive_state"].as_str().unwrap_or("unknown").to_string();
    let valid_uuid = uuid::Uuid::parse_str(&sid).is_ok();
    let ws_dir = Path::new(&workspace).is_dir().then(|| workspace.clone());

    let (client_name, deep_link, cli_hint, launch_method, opened, guide) =
        match engine.as_str() {
            "codex" => {
                let link = valid_uuid.then(|| format!("codex://threads/{sid}"));
                let cli = valid_uuid.then(|| {
                    if archive_state == "archived" {
                        format!("codex unarchive {sid} && codex resume {sid}")
                    } else {
                        format!("codex resume {sid}")
                    }
                });
                let app_ready = link.is_some() && Path::new("/Applications/ChatGPT.app").exists();
                let mut launched = false;
                if !req.dry_run
                    && app_ready
                    && let Some(ref url) = link
                {
                    let mut cmd = tokio::process::Command::new("open");
                    cmd.arg(url).kill_on_drop(true);
                    launched = tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        cmd.status(),
                    )
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .is_some_and(|s| s.success());
                }
                let method = if (launched || (req.dry_run && app_ready)) && valid_uuid {
                    "codex_deep_link"
                } else {
                    "guide_only"
                };
                let note = if archive_state == "archived" {
                    format!(
                        "该 Codex 会话当前处于已归档状态，可在 Codex 侧边栏切换 Archived threads 查看，或直接在右侧「关联会话完整只读记录」免取消归档浏览原文（会话编号：{sid}）。"
                    )
                } else if launched || (req.dry_run && app_ready) {
                    format!("已尝试通过深度链接定位 Codex 会话（会话编号：{sid}）。")
                } else {
                    format!("未检测到 ChatGPT.app 或未能自动打开深度链接，可在终端运行下方恢复命令或直接在右侧「关联会话完整只读记录」只读查看（会话编号：{sid}）。")
                };
                ("Codex (ChatGPT)", link, cli, method, launched, note)
            }
            "antigravity" => {
                #[cfg(target_os = "windows")]
                let win_exe = std::env::var("LOCALAPPDATA")
                    .ok()
                    .into_iter()
                    .flat_map(|la| {
                        [
                            std::path::PathBuf::from(&la)
                                .join("Programs\\antigravity\\Antigravity.exe"),
                            std::path::PathBuf::from(&la)
                                .join("Programs\\Antigravity\\Antigravity.exe"),
                        ]
                    })
                    .chain(std::iter::once(std::path::PathBuf::from(
                        "C:\\Program Files\\Antigravity\\Antigravity.exe",
                    )))
                    .find(|p| p.is_file());
                #[cfg(target_os = "windows")]
                let app_ready = win_exe.is_some();
                #[cfg(not(target_os = "windows"))]
                let app_ready = Path::new("/Applications/Antigravity.app").exists();

                let mut launched = false;
                if !req.dry_run && app_ready {
                    #[cfg(target_os = "windows")]
                    if let Some(ref exe) = win_exe {
                        let mut cmd = tokio::process::Command::new(exe);
                        if let Some(ref dir) = ws_dir {
                            cmd.arg(dir);
                        }
                        launched = cmd.spawn().is_ok();
                    }
                    #[cfg(not(target_os = "windows"))]
                    {
                        let mut cmd = tokio::process::Command::new("open");
                        cmd.arg("-a").arg("Antigravity");
                        if let Some(ref dir) = ws_dir {
                            cmd.arg(dir);
                        }
                        cmd.kill_on_drop(true);
                        launched = tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            cmd.status(),
                        )
                        .await
                        .ok()
                        .and_then(|r| r.ok())
                        .is_some_and(|s| s.success());
                    }
                }
                let method = if launched || (req.dry_run && app_ready) {
                    "antigravity_workspace"
                } else {
                    "guide_only"
                };
                let guide = if launched {
                    format!(
                        "已唤醒 Antigravity 客户端（受客户端协议限制，暂不支持外部 URL 直达单条历史对话）。请在左侧 History 中搜索会话编号 {sid}；若仅浏览原文可直接查看右侧会话详情区。"
                    )
                } else if req.dry_run && app_ready {
                    format!(
                        "可唤醒 Antigravity 客户端定位工作区；请在左侧 History 中搜索会话编号 {sid}，或直接在右侧会话详情区免拆浏览。"
                    )
                } else {
                    format!(
                        "暂未检测到 /Applications/Antigravity.app 或自动唤醒未成功；可手动打开 Antigravity 并在左侧 History 搜索会话编号 {sid}，或直接在右侧会话详情区查看。"
                    )
                };
                (
                    "Antigravity",
                    None,
                    valid_uuid.then(|| sid.clone()),
                    method,
                    launched,
                    guide,
                )
            }
            _ => (
                "未知客户端",
                None,
                None,
                "guide_only",
                false,
                "当前执行引擎暂不支持从看板直达原客户端，请在右侧「关联会话完整只读记录」查看或前往任务工作目录。"
                    .to_string(),
            ),
        };

    ok(json!({
        "opened": opened,
        "launch_method": launch_method,
        "client_name": client_name,
        "engine": engine,
        "engine_session_id": sid,
        "archive_state": archive_state,
        "workspace_path": ws_dir,
        "deep_link": deep_link,
        "cli_hint": cli_hint,
        "guide": guide,
    }))
}
async fn archive_sync_status(State(st): State<AppState>) -> Json<Value> {
    map_tool_result(st.store.archive_sync_status())
}
#[derive(Deserialize)]
struct VerifyAdapterReq {
    engine: String,
    test_session_id: Option<String>,
}
async fn verify_archive_adapter(
    State(st): State<AppState>,
    Json(req): Json<VerifyAdapterReq>,
) -> Json<Value> {
    map_tool_result(
        st.archive_sync
            .verify_adapter(&req.engine, req.test_session_id.as_deref())
            .await,
    )
}
#[derive(Deserialize)]
struct DisableAdapterReq {
    engine: String,
    reason: Option<String>,
}
async fn disable_archive_adapter(
    State(st): State<AppState>,
    Json(req): Json<DisableAdapterReq>,
) -> Json<Value> {
    let reason = req
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("主人手动暂停对话自动同步");
    let res = st
        .store
        .set_archive_adapter_status(&req.engine, "disabled", reason);
    if res.is_ok() {
        st.bus.publish(
            "archive_adapter_status_updated",
            &json!({"engine": req.engine, "status": "disabled"}),
        );
    }
    map_tool_result(res)
}
async fn maintenance_status(State(st): State<AppState>) -> Json<Value> {
    map_tool_result(st.maintenance.status().await)
}
async fn save_maintenance_settings(
    State(st): State<AppState>,
    Json(incoming): Json<SpaceGovernanceSettings>,
) -> Json<Value> {
    let mut settings = st.store.load_settings();
    settings.maintenance = incoming.normalized();
    if let Err(e) = st.store.save_settings(&settings) {
        return err(500, format!("保存空间清理设置失败: {e}"));
    }
    st.bus.publish("settings_updated", &json!({ "maintenance": true }));
    st.bus.publish("maintenance_updated", &json!({ "settings_saved": true }));
    ok(json!({ "maintenance": settings.maintenance }))
}
#[derive(Deserialize)]
struct PruneReq {
    #[serde(default)]
    dry_run: bool,
}
async fn run_maintenance_prune(
    State(st): State<AppState>,
    body: Option<Json<PruneReq>>,
) -> Json<Value> {
    let dry_run = body.map(|b| b.dry_run).unwrap_or(false);
    map_tool_result(st.maintenance.run_now("manual", false, dry_run).await)
}
fn owner(st: &AppState, q: &Value) -> bool {
    q["session_key"]
        .as_str()
        .and_then(|k| st.store.get_session(k))
        .is_some_and(|s| s.trust_tier == TrustTier::Owner)
}
/// Unified MCP tool authorization across all 12 `wecom-hub` tools:
/// - Desktop WebView / explicit local host calls may use `local_access_token`
/// - Codex orchestrator turns use scoped `codex_owner_token` + active session lease
/// - Antigravity shared `wecom-hub-mcp` uses `0o600` Unix socket + active per-turn `turn_token` lease bound strictly to `session_key`.
pub(super) fn authorize_hub_tool(
    st: &AppState,
    headers: &HeaderMap,
    sock_ext: Option<&McpSocketTransport>,
    session_key: &str,
    body_turn_token: Option<&str>,
    require_owner: bool,
    is_send_image: bool,
) -> bool {
    let header_tok = headers.get("x-haro-token").and_then(|v| v.to_str().ok());
    if header_tok == Some(st.local_access_token.as_str()) {
        return true;
    }

    let Some(sess) = st.store.get_session(session_key.trim()) else {
        return false;
    };
    if require_owner {
        if sess.chat_type != ChatType::Dm || st.orchestrator.is_in_relay(&sess.session_key) {
            return false;
        }
        let settings = st.store.load_settings();
        let bot = haro_core::desktop_dm_bot_id(&sess.session_key)
            .map(str::to_string)
            .or_else(|| st.store.latest_session_bot_id(&sess.session_key))
            .and_then(|bid| settings.bots.iter().find(|b| b.id == bid).cloned())
            .unwrap_or_else(|| settings.primary_bot_profile());
        let perm = st.orchestrator.resolve_session_permission(&bot, &sess, None);
        if !perm.is_super_admin {
            return false;
        }
    }

    let turn_token = body_turn_token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            headers
                .get("x-haro-turn-token")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });

    if header_tok == Some(st.codex_owner_token.as_str()) {
        // 严禁在缺少 turn_token 时放行，防止多 Codex 总管并发下跨窗口冒用主人租约
        let Some(tok) = turn_token else {
            return false;
        };
        return haro_hub::verify_session_turn_lease(
            &st.orchestrator.session_turn_leases(),
            &sess.session_key,
            Some(tok),
            require_owner,
            is_send_image,
        ) || (require_owner
            && haro_hub::verify_owner_turn_lease(
                &st.orchestrator.owner_turn_leases(),
                &sess.session_key,
                Some(tok),
            ));
    }

    let is_windows_bridge = {
        #[cfg(windows)]
        {
            headers
                .get("x-haro-mcp-bridge")
                .and_then(|v| v.to_str().ok())
                == Some(st.mcp_bridge_token.as_str())
        }
        #[cfg(not(windows))]
        {
            false
        }
    };

    if sock_ext.is_some_and(|e| e.0) || is_windows_bridge {
        return haro_hub::verify_session_turn_lease(
            &st.orchestrator.session_turn_leases(),
            &sess.session_key,
            turn_token,
            require_owner,
            is_send_image,
        ) || (require_owner
            && haro_hub::verify_owner_turn_lease(
                &st.orchestrator.owner_turn_leases(),
                &sess.session_key,
                turn_token,
            ));
    }

    false
}

/// Dual-verified MCP authorization for privileged owner tools (`wecom_find_epics`,
/// `wecom_get_epic_context`, and `wecom_spawn_task` with `classification`).
pub(super) fn authorize_owner_mcp(
    st: &AppState,
    headers: &HeaderMap,
    sock_ext: Option<&McpSocketTransport>,
    session_key: &str,
    body_turn_token: Option<&str>,
) -> bool {
    authorize_hub_tool(st, headers, sock_ext, session_key, body_turn_token, true, false)
}
pub(super) async fn find(
    State(st): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<McpSocketTransport>>,
    Json(q): Json<Value>,
) -> Json<Value> {
    let sk = q["session_key"].as_str().unwrap_or("");
    let body_turn = q["turn_token"]
        .as_str()
        .or_else(|| q["owner_turn_token"].as_str());
    if !authorize_owner_mcp(&st, &headers, ext.as_ref().map(|e| &e.0), sk, body_turn)
        || !owner(&st, &q)
    {
        return err(403, "缺少合法的主人总管授权或故事检索仅限主人私聊窗口");
    }
    map_tool_result(st.store.catalog_board(
        TrustTier::Owner,
        &CatalogQuery {
            q: q["query"].as_str().unwrap_or("").into(),
            include_archived: true,
            ..Default::default()
        },
    ))
}
pub(super) async fn context(
    State(st): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<McpSocketTransport>>,
    Json(q): Json<Value>,
) -> Json<Value> {
    let sk = q["session_key"].as_str().unwrap_or("");
    let body_turn = q["turn_token"]
        .as_str()
        .or_else(|| q["owner_turn_token"].as_str());
    if !authorize_owner_mcp(&st, &headers, ext.as_ref().map(|e| &e.0), sk, body_turn)
        || !owner(&st, &q)
    {
        return err(403, "缺少合法的主人总管授权或故事上下文仅限主人私聊窗口");
    }
    map_tool_result(st.store.epic_context(
        TrustTier::Owner,
        q["epic_id"].as_str().unwrap_or(""),
        q["budget"].as_u64().unwrap_or(6500) as usize,
    ))
}

#[derive(Deserialize)]
struct TaskQuery {
    task_id: String,
}
async fn task(State(st): State<AppState>, Query(q): Query<TaskQuery>) -> Json<Value> {
    map_tool_result(st.store.task_detail_for_board(TrustTier::Owner, &q.task_id))
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;
    fn app() -> AppState {
        let path = std::env::temp_dir().join(format!("haro-catalog-api-{}", uuid::Uuid::new_v4()));
        AppState::bootstrap(path).unwrap()
    }
    async fn call(
        st: &AppState,
        path: &str,
        body: Option<Value>,
        token: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder()
            .uri(path)
            .method(if body.is_some() { "POST" } else { "GET" })
            .header("content-type", "application/json");
        if let Some(token) = token {
            builder = builder.header("x-haro-token", token);
        }
        let response = crate::build_router(st.clone(), None)
            .oneshot(
                builder
                    .body(
                        body.map(|v| Body::from(v.to_string()))
                            .unwrap_or_else(Body::empty),
                    )
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 2_000_000).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
    #[tokio::test]
    async fn catalog_endpoints_require_host_authorization_and_new_themes_stay_selectable() {
        let st = app();
        assert_eq!(
            call(&st, "/api/get-epic-board", None, None).await.0,
            StatusCode::UNAUTHORIZED
        );
        let token = st.local_access_token.as_str();
        let (_, created) = call(
            &st,
            "/api/create-theme",
            Some(json!({"request_id":"new-theme","name":"新的工作方向"})),
            Some(token),
        )
        .await;
        assert_eq!(created["status_code"], 0);
        let (_, board) = call(&st, "/api/get-epic-board", None, Some(token)).await;
        assert!(
            board["data"]["themes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["theme_id"] == created["data"]["theme_id"])
        );
        let (_, denied) = call(
            &st,
            "/api/hub/get-epic-context",
            Some(json!({"session_key":"unknown","epic_id":"epic-visual-board"})),
            Some(token),
        )
        .await;
        assert_eq!(denied["status_code"], 403);
    }
    #[tokio::test]
    async fn edits_are_idempotent_and_stale_versions_rejected() {
        let st = app();
        let token = st.local_access_token.as_str();
        let req = json!({"request_id":"rename","epic_id":"epic-visual-board","expected_version":1,"title":"确定品牌目标"});
        let (_, first) = call(&st, "/api/update-epic", Some(req.clone()), Some(token)).await;
        assert_eq!(first["status_code"], 0);
        let (_, repeat) = call(&st, "/api/update-epic", Some(req), Some(token)).await;
        assert_eq!(first, repeat);
        let (_,stale)=call(&st,"/api/update-epic",Some(json!({"request_id":"other","epic_id":"epic-visual-board","expected_version":1,"title":"旧页面修改"})),Some(token)).await;
        assert_eq!(stale["status_code"], 409);
        let _ = std::fs::remove_dir_all(&st.data_dir);
    }

    #[tokio::test]
    async fn timeline_supports_ascending_order_and_task_endpoint_returns_rich_details() {
        let st = app();
        let token = st.local_access_token.as_str();
        st.store
            .create_task(
                "T-first",
                "最早任务",
                "第一件事",
                "owner_only",
                haro_core::HarnessKind::Antigravity,
                "/tmp",
                "dm:owner",
                "done",
                "完成第一件事",
            )
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        st.store
            .create_task(
                "T-second",
                "较新任务",
                "第二件事",
                "owner_only",
                haro_core::HarnessKind::Codex,
                "/tmp",
                "dm:owner",
                "done",
                "完成第二件事",
            )
            .unwrap();
        st.store.update_task(
            "T-second",
            Some("done"),
            Some("执行完成"),
            Some("完成第二件事"),
            Some("codex:01a264c2-26d8-7b10-b277-cb9efdc8d97e"),
        );
        st.store.catalog_register_sessions().unwrap();
        let t1 = st.store.get_task("T-first").unwrap();
        let t2 = st.store.get_task("T-second").unwrap();
        call(
            &st,
            "/api/assign-task-epic",
            Some(json!({"request_id":"a1","task_id":"T-first","epic_id":"epic-visual-board","expected_updated_at":t1.updated_at})),
            Some(token),
        )
        .await;
        call(
            &st,
            "/api/assign-task-epic",
            Some(json!({"request_id":"a2","task_id":"T-second","epic_id":"epic-visual-board","expected_updated_at":t2.updated_at})),
            Some(token),
        )
        .await;

        let (_, tl) = call(
            &st,
            "/api/get-epic-timeline?epic_id=epic-visual-board&order=asc&kinds=task",
            None,
            Some(token),
        )
        .await;
        assert_eq!(tl["status_code"], 0);
        let items = tl["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["id"], "T-first");
        assert_eq!(items[1]["id"], "T-second");

        let (_, detail) = call(&st, "/api/get-epic-task?task_id=T-second", None, Some(token)).await;
        assert_eq!(detail["status_code"], 0);
        assert_eq!(detail["data"]["result_summary"], "完成第二件事");
        assert_eq!(detail["data"]["sessions"].as_array().unwrap().len(), 1);
        assert!(detail["data"]["resources"].is_array());
        let _ = std::fs::remove_dir_all(&st.data_dir);
    }

    #[tokio::test]
    async fn owner_mcp_auth_supports_local_socket_and_codex_while_isolating_admin_and_untrusted_calls() {
        let st = app();
        let mut cfg = st.store.load_settings();
        cfg.owner_user_ids = vec!["owner".into()];
        cfg.bots.clear();
        cfg.ensure_bots();
        st.store.save_settings(&cfg).unwrap();
        st.store
            .ensure_session("dm:owner", ChatType::Dm, "owner", "主人", TrustTier::Owner)
            .unwrap();
        st.store
            .ensure_session("dm:ext", ChatType::Dm, "ext", "客户", TrustTier::External)
            .unwrap();

        // 1. Over TCP without any token, privileged /api/hub/find-epics is rejected cleanly (403).
        let (_, denied_tcp) = call(
            &st,
            "/api/hub/find-epics",
            Some(json!({"session_key":"dm:owner","query":"看板"})),
            None,
        )
        .await;
        assert_eq!(denied_tcp["status_code"], 403);

        // 2. Desktop token still works on admin and hub APIs, while codex_owner_token CANNOT hit admin APIs.
        assert_eq!(
            call(&st, "/api/archive-sync-status", None, Some(st.codex_owner_token.as_str()))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        let (_, sync_status) = call(
            &st,
            "/api/archive-sync-status",
            None,
            Some(st.local_access_token.as_str()),
        )
        .await;
        assert_eq!(sync_status["status_code"], 0);

        // 3. Codex owner token works ONLY while an active owner turn lease exists for dm:owner.
        let (_, codex_no_lease) = call(
            &st,
            "/api/hub/find-epics",
            Some(json!({"session_key":"dm:owner","query":"看板"})),
            Some(st.codex_owner_token.as_str()),
        )
        .await;
        assert_eq!(codex_no_lease["status_code"], 403);

        st.orchestrator
            .owner_turn_leases()
            .lock()
            .unwrap()
            .entry("dm:owner".into())
            .or_default()
            .insert("otk-active-lease-1".into());

        // Codex token without turn_token must be rejected even when owner lease exists (prevents cross-window spoofing)
        let (_, codex_missing_turn_tok) = call(
            &st,
            "/api/hub/find-epics",
            Some(json!({"session_key":"dm:owner","query":"看板"})),
            Some(st.codex_owner_token.as_str()),
        )
        .await;
        assert_eq!(codex_missing_turn_tok["status_code"], 403);

        // Codex token WITH matching per-turn token succeeds
        let (_, codex_ok) = call(
            &st,
            "/api/hub/find-epics",
            Some(json!({"session_key":"dm:owner","query":"看板","owner_turn_token":"otk-active-lease-1"})),
            Some(st.codex_owner_token.as_str()),
        )
        .await;
        assert_eq!(codex_ok["status_code"], 0);

        // External session cannot exploit active owner token or lease even with active turn present.
        let (_, ext_denied) = call(
            &st,
            "/api/hub/find-epics",
            Some(json!({"session_key":"dm:ext","query":"看板","owner_turn_token":"otk-active-lease-1"})),
            Some(st.codex_owner_token.as_str()),
        )
        .await;
        assert_eq!(ext_denied["status_code"], 403);

        // 4. Local MCP Unix socket router grants owner calls with valid active lease and excludes /api/get-epic-board.
        let mcp_router = crate::build_mcp_router(st.clone());
        let sock_req_ok = mcp_router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/hub/find-epics")
                    .method("POST")
                    .header("content-type", "application/json")
                    .header("x-haro-turn-token", "otk-active-lease-1")
                    .body(Body::from(
                        json!({"session_key":"dm:owner","query":"看板"}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let ok_json: Value = serde_json::from_slice(
            &to_bytes(sock_req_ok.into_body(), 2_000_000).await.unwrap(),
        )
        .unwrap();
        assert_eq!(ok_json["status_code"], 0);

        // Wrong or missing turn token on socket is rejected.
        let sock_req_bad = mcp_router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/hub/get-epic-context")
                    .method("POST")
                    .header("content-type", "application/json")
                    .header("x-haro-turn-token", "otk-wrong")
                    .body(Body::from(
                        json!({"session_key":"dm:owner","epic_id":"epic-visual-board"}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let bad_json: Value = serde_json::from_slice(
            &to_bytes(sock_req_bad.into_body(), 2_000_000).await.unwrap(),
        )
        .unwrap();
        assert_eq!(bad_json["status_code"], 403);

        // Socket router does not expose desktop admin endpoints.
        let admin_on_sock = mcp_router
            .oneshot(
                Request::builder()
                    .uri("/api/get-epic-board")
                    .method("GET")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(admin_on_sock.status(), StatusCode::NOT_FOUND);

        // 5. History & dry-run open session endpoints work under desktop authorization.
        st.store
            .create_task(
                "T-hist-api",
                "历史测试",
                "查",
                "owner_only",
                haro_core::HarnessKind::Codex,
                "/tmp",
                "dm:owner",
                "done",
                "done",
            )
            .unwrap();
        st.store.update_task(
            "T-hist-api",
            None,
            None,
            None,
            Some("codex:01a264c2-26d8-7b10-b277-cb9efdc8d97e"),
        );
        st.store.catalog_register_sessions().unwrap();
        let (_, hist) = call(
            &st,
            "/api/get-engine-session-history?session_uid=codex:01a264c2-26d8-7b10-b277-cb9efdc8d97e",
            None,
            Some(st.local_access_token.as_str()),
        )
        .await;
        assert_eq!(hist["status_code"], 0);
        let (_, opened) = call(
            &st,
            "/api/open-engine-session",
            Some(json!({"session_uid":"codex:01a264c2-26d8-7b10-b277-cb9efdc8d97e","dry_run":true})),
            Some(st.local_access_token.as_str()),
        )
        .await;
        assert_eq!(opened["status_code"], 0);
        assert_eq!(opened["data"]["launch_method"], if Path::new("/Applications/ChatGPT.app").exists() {"codex_deep_link"} else {"guide_only"});

        let _ = std::fs::remove_dir_all(&st.data_dir);
    }

    #[tokio::test]
    async fn timeline_defaults_to_desc_task_and_resource_image_requires_auth() {
        let st = app();
        let token = st.local_access_token.as_str();
        let ws_old = st.data_dir.join("ws-old");
        let ws = st.data_dir.join("ws-img");
        std::fs::create_dir_all(&ws_old).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let img_path = ws.join("shot.png");
        let png_1x1: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        std::fs::write(&img_path, png_1x1).unwrap();

        st.store
            .create_task(
                "T-old",
                "较早任务",
                "first",
                "owner_only",
                haro_core::HarnessKind::Antigravity,
                ws_old.to_str().unwrap(),
                "dm:owner",
                "done",
                "ok",
            )
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        st.store
            .create_task(
                "T-new",
                "最新任务",
                "second",
                "owner_only",
                haro_core::HarnessKind::Antigravity,
                ws.to_str().unwrap(),
                "dm:owner",
                "running",
                "",
            )
            .unwrap();
        for tid in ["T-old", "T-new"] {
            let t = st.store.get_task(tid).unwrap();
            call(
                &st,
                "/api/assign-task-epic",
                Some(json!({
                    "request_id": format!("a-{tid}"),
                    "task_id": tid,
                    "epic_id": "epic-visual-board",
                    "expected_updated_at": t.updated_at
                })),
                Some(token),
            )
            .await;
        }
        st.store.catalog_index_resources().unwrap();

        // Default query (no order, no kinds) returns `task` nodes in `desc` order.
        let (_, tl) = call(
            &st,
            "/api/get-epic-timeline?epic_id=epic-visual-board",
            None,
            Some(token),
        )
        .await;
        assert_eq!(tl["status_code"], 0);
        assert_eq!(tl["data"]["meta"]["order"], "desc");
        assert_eq!(tl["data"]["meta"]["kinds"], "task");
        let items = tl["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["id"], "T-new");
        assert_eq!(items[1]["id"], "T-old");

        // `resource` tab includes the indexed png, and `/api/get-epic-resource-image` requires auth.
        let (_, res_tl) = call(
            &st,
            "/api/get-epic-timeline?epic_id=epic-visual-board&kinds=resource",
            None,
            Some(token),
        )
        .await;
        let res_items = res_tl["data"]["items"].as_array().unwrap();
        let img_item = res_items.iter().find(|r| r["title"] == "shot.png").unwrap();
        let rid = img_item["id"].as_str().unwrap();

        assert_eq!(
            call(
                &st,
                &format!("/api/get-epic-resource-image?resource_id={rid}"),
                None,
                None
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        let img_resp = crate::build_router(st.clone(), None)
            .oneshot(
                Request::builder()
                    .uri(format!("/api/get-epic-resource-image?resource_id={rid}"))
                    .method("GET")
                    .header("x-haro-token", token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(img_resp.status(), StatusCode::OK);
        let body_bytes = to_bytes(img_resp.into_body(), 1_000_000).await.unwrap();
        assert_eq!(&body_bytes[..8], &png_1x1[..8]);

        let _ = std::fs::remove_dir_all(&st.data_dir);
    }

    #[tokio::test]
    async fn maintenance_endpoints_require_auth_and_update_settings_and_prune_safely() {
        let st = app();
        let token = st.local_access_token.as_str();
        assert_eq!(
            call(&st, "/api/maintenance/status", None, None).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(&st, "/api/maintenance/prune", Some(json!({})), None)
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );

        let (_, saved) = call(
            &st,
            "/api/maintenance/settings",
            Some(json!({
                "auto_prune_enabled": true,
                "prune_grace_hours": 12,
                "backup_keep_count": 2,
                "prune_merged_worktrees": true,
                "auto_archive_enabled": true,
                "auto_archive_after_days": 14
            })),
            Some(token),
        )
        .await;
        assert_eq!(saved["status_code"], 0);
        assert_eq!(saved["data"]["maintenance"]["prune_grace_hours"], 12);
        assert_eq!(saved["data"]["maintenance"]["auto_archive_enabled"], true);
        assert_eq!(saved["data"]["maintenance"]["auto_archive_after_days"], 14);

        let (_, status) = call(&st, "/api/maintenance/status", None, Some(token)).await;
        assert_eq!(status["status_code"], 0);
        assert_eq!(status["data"]["settings"]["backup_keep_count"], 2);

        let (_, pruned) = call(
            &st,
            "/api/maintenance/prune",
            Some(json!({ "dry_run": true })),
            Some(token),
        )
        .await;
        assert_eq!(pruned["status_code"], 0);
        assert_eq!(pruned["data"]["dry_run"], true);

        let _ = std::fs::remove_dir_all(&st.data_dir);
    }

    #[tokio::test]
    async fn epic_board_has_no_placeholder_inbox_and_foundation_holds_40_to_42() {
        let st = app();
        let token = st.local_access_token.clone();
        st.store
            .create_task_classified(
                "T-20261211-001-f247",
                "排查长期高用量卡顿与异常隐患",
                "p",
                "owner_only",
                haro_core::HarnessKind::Antigravity,
                "/tmp/40",
                "dm:owner",
                "done",
                "",
                None,
                None,
                None,
            )
            .unwrap();
        st.store
            .create_task_classified(
                "T-20261211-002-481a",
                "优化后端防卡顿与增量读取稳态",
                "p",
                "owner_only",
                haro_core::HarnessKind::Antigravity,
                "/tmp/41",
                "dm:owner",
                "done",
                "",
                None,
                None,
                None,
            )
            .unwrap();
        st.store
            .create_task_classified(
                "T-20261212-001-5ef3",
                "优化前端分页检索并清理占位史诗",
                "p",
                "owner_only",
                haro_core::HarnessKind::Antigravity,
                "/tmp/42",
                "dm:owner",
                "running",
                "",
                None,
                None,
                None,
            )
            .unwrap();
        st.store
            .create_task_classified(
                "T-unmatched-misc",
                "明天安排团建餐厅订座",
                "p",
                "owner_only",
                haro_core::HarnessKind::Antigravity,
                "/tmp/misc",
                "dm:owner",
                "queued",
                "",
                None,
                None,
                None,
            )
            .unwrap();

        let (code, board) = call(
            &st,
            "/api/get-epic-board?include_archived=true",
            None,
            Some(&token),
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        let epics = board["data"]["epics"].as_array().unwrap();
        assert!(
            epics.iter().all(|e| {
                let id = e["epic_id"].as_str().unwrap_or("");
                let title = e["title"].as_str().unwrap_or("");
                title != "待自动细分"
                    && title != "待整理任务"
                    && title != "日常协作与杂项"
                    && !id.starts_with("epic-general-")
                    && !id.starts_with("epic-inbox-")
            }),
            "staging/placeholder epics must never appear in board"
        );
        let foundation = epics
            .iter()
            .find(|e| e["epic_id"] == "epic-foundation")
            .expect("epic-foundation exists");
        assert!(foundation["total"].as_i64().unwrap_or(0) >= 3);
        for tid in [
            "T-20261211-001-f247",
            "T-20261211-002-481a",
            "T-20261212-001-5ef3",
        ] {
            assert_eq!(
                st.store.task_epic(tid).unwrap()["epic_id"],
                "epic-foundation"
            );
        }
        let misc_epic = st.store.task_epic("T-unmatched-misc").unwrap();
        let misc_epic_id = misc_epic["epic_id"].as_str().unwrap_or("");
        assert!(
            misc_epic_id.starts_with("epic-auto-"),
            "unmatched task should create meaningful auto epic directly, got {misc_epic:?}"
        );
        let misc_epic_row = epics
            .iter()
            .find(|e| e["epic_id"] == misc_epic_id)
            .expect("auto epic present in board");
        assert!(
            misc_epic_row["title"]
                .as_str()
                .unwrap_or("")
                .contains("团建餐厅订座"),
            "auto epic title should reflect real task content: {misc_epic_row:?}"
        );

        let _ = std::fs::remove_dir_all(&st.data_dir);
    }

    #[test]
    fn trusted_local_origin_accepts_tauri_and_loopback_and_rejects_spoofs() {
        for ok_origin in [
            "tauri://localhost",
            "TAURI://localhost",
            "http://tauri.localhost",
            "https://tauri.localhost",
            "http://127.0.0.1:8787",
            "http://127.0.0.1",
            "http://localhost:8787",
            "http://localhost",
            "http://[::1]:8787",
            "http://[::1]",
        ] {
            assert!(
                is_trusted_local_origin(ok_origin),
                "expected trusted local origin: {ok_origin}"
            );
        }
        for bad_origin in [
            "",
            "null",
            "https://evil.example",
            "http://localhost:8787.evil.com",
            "http://127.0.0.1:8787/path",
            "http://127.0.0.1@evil.com",
            "http://127.0.0.1:0",
            "http://127.0.0.1:99999",
            "http://tauri.localhost.evil.com",
            "https://localhost:8787",
            "file://",
        ] {
            assert!(
                !is_trusted_local_origin(bad_origin),
                "expected rejected origin: {bad_origin}"
            );
        }
        assert_eq!(
            extract_origin_from_referer("tauri://localhost/index.html#messages"),
            Some("tauri://localhost")
        );
        assert_eq!(
            extract_origin_from_referer("https://evil.example/a/b"),
            Some("https://evil.example")
        );
    }

    #[tokio::test]
    async fn authorize_allows_tauri_webview_cross_site_and_blocks_untrusted_cross_site() {
        use axum::body::Body;
        use tower::ServiceExt;

        let st = app();
        let token = st.local_access_token.as_str().to_string();
        let router = crate::build_router(st.clone(), None);

        // 1. 真实 macOS / Windows Tauri WebView 请求同时携带 Origin + Sec-Fetch-Site: cross-site + 合法 token 必须放行
        for origin in [
            "tauri://localhost",
            "http://tauri.localhost",
            "https://tauri.localhost",
            "http://localhost:5173",
        ] {
            let req = axum::http::Request::builder()
                .method("GET")
                .uri("/api/get-epic-board")
                .header("x-haro-token", &token)
                .header("origin", origin)
                .header("sec-fetch-site", "cross-site")
                .body(Body::empty())
                .unwrap();
            let resp = router.clone().oneshot(req).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "Tauri/local origin {origin} with Sec-Fetch-Site: cross-site should be allowed"
            );
        }

        // 2. 无 Origin 但携带合法 Tauri Referer + cross-site 放行
        let referer_req = axum::http::Request::builder()
            .method("GET")
            .uri("/api/get-epic-board")
            .header("x-haro-token", &token)
            .header("referer", "tauri://localhost/index.html")
            .header("sec-fetch-site", "cross-site")
            .body(Body::empty())
            .unwrap();
        let referer_resp = router.clone().oneshot(referer_req).await.unwrap();
        assert_eq!(referer_resp.status(), StatusCode::OK);

        // 3. 恶意跨站请求一律 403（无来源 cross-site / 空 Origin / 外域 Origin / 畸形前缀 / 恶意 Origin + 伪造 Referer）
        for (origin, referer, fetch_site) in [
            (None, None, Some("cross-site")),
            (Some(""), None, None),
            (Some(""), Some("tauri://localhost/index.html"), Some("cross-site")),
            (Some("https://evil.example"), None, Some("cross-site")),
            (Some("http://localhost:8787.evil.com"), None, Some("cross-site")),
            (Some("null"), None, Some("cross-site")),
            (
                Some("https://evil.example"),
                Some("tauri://localhost/index.html"),
                Some("cross-site"),
            ),
            (None, Some("https://evil.example/page"), Some("cross-site")),
        ] {
            let mut builder = axum::http::Request::builder()
                .method("GET")
                .uri("/api/get-epic-board")
                .header("x-haro-token", &token);
            if let Some(o) = origin {
                builder = builder.header("origin", o);
            }
            if let Some(r) = referer {
                builder = builder.header("referer", r);
            }
            if let Some(fs) = fetch_site {
                builder = builder.header("sec-fetch-site", fs);
            }
            let resp = router
                .clone()
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "expected 403 for origin={origin:?}, referer={referer:?}, fetch_site={fetch_site:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&st.data_dir);
    }
}
