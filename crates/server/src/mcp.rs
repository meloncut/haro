//! Mcp HTTP handlers. API paths are registered in the composition root.
use super::catalog;
use axum::extract::{State};
use axum::{Json};
use serde::{Deserialize};
use serde_json::{Value};
use super::{AppState, err, map_tool_result};

#[derive(Deserialize)]
pub(super) struct HubSpawnReq {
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

pub(super) async fn hub_spawn_task(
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
pub(super) struct HubTaskRefReq {
    session_key: String,
    task_id: String,
    #[serde(default)]
    turn_token: Option<String>,
}

pub(super) async fn hub_subscribe_task(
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
pub(super) struct HubSteerReq {
    session_key: String,
    task_id: String,
    instruction: String,
    #[serde(default)]
    turn_token: Option<String>,
}

pub(super) async fn hub_steer_task(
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

pub(super) async fn hub_cancel_task(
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
pub(super) struct HubResumeReq {
    session_key: String,
    task_id: String,
    #[serde(default)]
    instruction: Option<String>,
    #[serde(default)]
    turn_token: Option<String>,
}

pub(super) async fn hub_resume_task(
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
pub(super) struct HubBulletinReq {
    session_key: String,
    summary: String,
    #[serde(default)]
    turn_token: Option<String>,
}

pub(super) async fn hub_add_bulletin(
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
pub(super) struct HubApprovalReq {
    session_key: String,
    action_type: String,
    summary: String,
    prompt: String,
    #[serde(default)]
    target_task_id: Option<String>,
    #[serde(default)]
    turn_token: Option<String>,
}

pub(super) async fn hub_request_approval(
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
pub(super) struct HubSearchReq {
    session_key: String,
    query: String,
    #[serde(default)]
    turn_token: Option<String>,
    #[serde(default)]
    owner_turn_token: Option<String>,
}

pub(super) async fn hub_search_history(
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
pub(super) struct HubLessonReq {
    session_key: String,
    lesson: String,
    #[serde(default)]
    turn_token: Option<String>,
    #[serde(default)]
    owner_turn_token: Option<String>,
}

pub(super) async fn hub_record_lesson(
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
pub(super) struct HubSendImageReq {
    session_key: String,
    image_path: String,
    #[serde(default)]
    caption: Option<String>,
    #[serde(default)]
    turn_token: Option<String>,
    #[serde(default)]
    owner_turn_token: Option<String>,
}

pub(super) async fn hub_list_groups(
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

pub(super) async fn hub_send_group_message(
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

pub(super) async fn hub_send_image(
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
pub(super) struct HubSetContactAliasReq {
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

pub(super) async fn hub_set_contact_alias(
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
