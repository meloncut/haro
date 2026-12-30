//! Owner desktop review/read APIs and candidate-only MCP ingestion.
use crate::{AppState, catalog, err, map_tool_result, ok};
use axum::{
    Extension, Json, Router,
    extract::{Query, State},
    http::HeaderMap,
    routing::{get, post},
};
use haro_core::{
    HarnessKind,
    context::{MemoryProposal, redact},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

pub(crate) fn router(st: AppState) -> Router<AppState> {
    Router::new()
        .route("/api/context/projects", get(projects).post(create_project))
        .route("/api/context/resolve", post(resolve))
        .route("/api/context/repos", get(repos).post(attach_repo))
        .route(
            "/api/context/user-rules",
            get(user_rules).post(save_user_rules),
        )
        .route("/api/context/memories", get(memories).post(add_memory))
        .route("/api/context/memories/edit", post(edit_memory))
        .route("/api/context/memories/delete", post(delete_memory))
        .route("/api/context/propose", post(propose))
        .route("/api/context/review", post(review))
        .route("/api/context/rules", get(rules))
        .route("/api/context/trust", post(trust))
        .route("/api/context/revoke", post(revoke))
        .route("/api/context/ledger", get(ledger))
        .route(
            "/api/context/checkpoint",
            get(checkpoint).post(save_checkpoint),
        )
        .route("/api/context/execution-mode", post(execution_mode))
        .route_layer(axum::middleware::from_fn_with_state(st, catalog::authorize))
}
async fn projects(State(st): State<AppState>) -> Json<Value> {
    map_tool_result((|| -> anyhow::Result<Value> {
        // A routing backfill problem must not hide the owner's memories.
        if let Err(e) = st.store.sync_context_themes() {
            tracing::warn!("话题项目同步失败，展示现有项目：{e}");
        }
        let projects = st.store.context_project_summaries()?;
        Ok(json!({"projects":projects}))
    })())
}
#[derive(Deserialize)]
struct ProjectName {
    name: String,
}
async fn create_project(State(st): State<AppState>, Json(q): Json<ProjectName>) -> Json<Value> {
    map_tool_result(
        st.store
            .create_context_project(&q.name)
            .map(|v| json!({"project":v})),
    )
}
#[derive(Deserialize)]
struct Cwd {
    cwd: String,
}
async fn resolve(State(st): State<AppState>, Json(q): Json<Cwd>) -> Json<Value> {
    map_tool_result(
        st.store
            .resolve_context_project(Path::new(&q.cwd))
            .map(|v| json!(v)),
    )
}
#[derive(Deserialize)]
struct ProjectQuery {
    project_id: String,
    status: Option<String>,
}
async fn repos(State(st): State<AppState>, Query(q): Query<ProjectQuery>) -> Json<Value> {
    map_tool_result(
        st.store
            .context_repos(&q.project_id)
            .map(|v| json!({"repos":v})),
    )
}
#[derive(Deserialize)]
struct Attach {
    project_id: String,
    path: String,
}
async fn attach_repo(State(st): State<AppState>, Json(q): Json<Attach>) -> Json<Value> {
    map_tool_result(
        st.store
            .attach_context_repo(&q.project_id, Path::new(&q.path))
            .map(|v| json!({"repo":v})),
    )
}
async fn memories(State(st): State<AppState>, Query(q): Query<ProjectQuery>) -> Json<Value> {
    map_tool_result(st.store.list_context_memories(&q.project_id,q.status.as_deref()).map(|items| {
        let sources=items.iter().filter_map(|m|m.source_task_id.as_ref()).filter_map(|id|st.store.get_task(id)).map(|t|json!({"task_id":t.task_id,"short_id":t.short_id,"title":redact(&t.title)})).collect::<Vec<_>>();
        json!({"items":items,"sources":sources})
    }))
}
async fn propose(State(st): State<AppState>, Json(q): Json<MemoryProposal>) -> Json<Value> {
    map_tool_result(st.store.propose_memory(&q).map(|v| json!({"item":v})))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    id: String,
    expected_rev: i64,
    accept: bool,
    supersedes_rev: Option<i64>,
}
async fn review(State(st): State<AppState>, Json(q): Json<Review>) -> Json<Value> {
    map_tool_result(
        st.store
            .review_context_memory(&q.id, q.expected_rev, q.accept, q.supersedes_rev)
            .map(|_| json!({"reviewed":true})),
    )
}
async fn rules(State(st): State<AppState>, Query(q): Query<Cwd>) -> Json<Value> {
    map_tool_result(st.store.inspect_context_rules(&st.data_dir,Path::new(&q.cwd),HarnessKind::ClaudeCode,true).map(|mut v| {
        for r in &mut v {r.body=redact(&r.body);}
        json!({"rules":v,"notice":"显示原文中的敏感值已脱敏；确认绑定完整文件哈希。信任仅记录授权，不能拦截引擎自行读取。"})
    }))
}
#[derive(Deserialize)]
struct Trust {
    cwd: String,
    path: String,
    sha256: String,
}
async fn trust(State(st): State<AppState>, Json(q): Json<Trust>) -> Json<Value> {
    map_tool_result(
        st.store
            .trust_context_rule(&st.data_dir, Path::new(&q.cwd), &q.path, &q.sha256)
            .map(|_| json!({"trusted":true})),
    )
}
#[derive(Deserialize)]
struct Revoke {
    path: String,
}
async fn revoke(State(st): State<AppState>, Json(q): Json<Revoke>) -> Json<Value> {
    map_tool_result(
        st.store
            .revoke_context_rule(&q.path)
            .map(|_| json!({"revoked":true})),
    )
}
#[derive(Deserialize)]
struct LedgerQuery {
    session_key: Option<String>,
    task_id: Option<String>,
    before_id: Option<i64>,
    limit: Option<usize>,
}
async fn ledger(State(st): State<AppState>, Query(q): Query<LedgerQuery>) -> Json<Value> {
    map_tool_result(
        st.store
            .context_ledger(
                q.session_key.as_deref(),
                q.task_id.as_deref(),
                q.before_id,
                q.limit.unwrap_or(30),
            )
            .map(|v| json!({"items":v})),
    )
}
#[derive(Deserialize)]
struct TaskId {
    task_id: String,
}
async fn checkpoint(State(st): State<AppState>, Query(q): Query<TaskId>) -> Json<Value> {
    map_tool_result(st.store.task_context(&q.task_id).map(|v| json!(v)))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    task_id: String,
    expected_rev: i64,
    checkpoint: Value,
}
async fn save_checkpoint(State(st): State<AppState>, Json(q): Json<Checkpoint>) -> Json<Value> {
    map_tool_result(
        st.store
            .save_task_checkpoint(&q.task_id, q.expected_rev, &q.checkpoint)
            .map(|_| json!({"saved":true})),
    )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mode {
    task_id: String,
    expected_rev: i64,
    mode: haro_harness::ExecutionMode,
}
async fn execution_mode(State(st): State<AppState>, Json(q): Json<Mode>) -> Json<Value> {
    let Some(task) = st.store.get_task(&q.task_id) else {
        return err(404, "task not found");
    };
    if let Err(e) = haro_harness::execution_mode::validate_mode(
        task.worker_engine,
        q.mode,
        task.readonly_sandbox,
    ) {
        return err(400, e.to_string());
    }
    let mode = serde_json::to_value(q.mode).unwrap();
    map_tool_result(
        st.store
            .set_task_execution_mode(&q.task_id, q.expected_rev, mode.as_str().unwrap())
            .map(|_| json!({"saved":true})),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HubProposal {
    session_key: String,
    task_id: String,
    kind: String,
    body: String,
    #[serde(default)]
    tags: Vec<String>,
    evidence_hash: Option<String>,
    supersedes_id: Option<String>,
    turn_token: Option<String>,
    owner_turn_token: Option<String>,
}
pub(crate) async fn hub_propose(
    State(st): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<catalog::McpSocketTransport>>,
    Json(q): Json<HubProposal>,
) -> Json<Value> {
    let tok = q
        .turn_token
        .as_deref()
        .or(q.owner_turn_token.as_deref())
        .or_else(|| {
            headers
                .get("x-haro-turn-token")
                .and_then(|v| v.to_str().ok())
        });
    let owner = catalog::authorize_hub_tool(
        &st,
        &headers,
        ext.as_ref().map(|v| &v.0),
        &q.session_key,
        tok,
        true,
        false,
    );
    let worker = catalog::authorize_hub_tool(
        &st,
        &headers,
        ext.as_ref().map(|v| &v.0),
        &q.session_key,
        tok,
        false,
        true,
    ) && st
        .orchestrator
        .session_turn_leases()
        .lock()
        .unwrap()
        .get(&q.session_key)
        .is_some_and(|ls| {
            ls.iter().any(|l| {
                Some(l.token.as_str()) == tok && l.memory_task_id.as_deref() == Some(&q.task_id)
            })
        });
    if !owner && !worker {
        return err(403, "缺少本轮主人或当前任务的记忆提案凭证");
    }
    let Some(task) = st.store.get_task(&q.task_id) else {
        return err(404, "task not found");
    };
    if task.visibility != "owner_only" || (!owner && task.created_by_session != q.session_key) {
        return err(
            403,
            "memory proposals are restricted to the owner's bound task",
        );
    }
    let scope = match st
        .store
        .resolve_context_project(Path::new(&task.workspace_path))
    {
        Ok(s) => s,
        Err(e) => return err(400, e.to_string()),
    };
    if let Err(e) = st
        .store
        .bind_task_context_project(&task.task_id, &scope.project.id)
    {
        return err(409, e.to_string());
    }
    let proposal = MemoryProposal {
        project_id: scope.project.id,
        repo_id: Some(scope.repo.id),
        kind: q.kind,
        body: q.body,
        tags: q.tags,
        evidence_hash: q.evidence_hash,
        supersedes_id: q.supersedes_id,
        source_task_id: Some(task.task_id),
    };
    match st.store.propose_memory(&proposal) {
        Ok(item) => ok(json!({"item":item,"review_required":true})),
        Err(e) => err(400, e.to_string()),
    }
}

#[cfg(test)]
mod tests;

async fn user_rules(State(st): State<AppState>) -> Json<Value> {
    map_tool_result(st.store.user_rules(&st.data_dir))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserRulesEdit {
    body: String,
    expected_hash: String,
}
async fn save_user_rules(State(st): State<AppState>, Json(q): Json<UserRulesEdit>) -> Json<Value> {
    map_tool_result(
        st.store
            .save_user_rules(&st.data_dir, &q.body, &q.expected_hash),
    )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManualMemory {
    project_id: String,
    body: String,
}
async fn add_memory(State(st): State<AppState>, Json(q): Json<ManualMemory>) -> Json<Value> {
    map_tool_result(
        st.store
            .add_context_memory(&q.project_id, &q.body)
            .map(|item| json!({"item":item})),
    )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryEdit {
    id: String,
    expected_rev: i64,
    body: String,
}
async fn edit_memory(State(st): State<AppState>, Json(q): Json<MemoryEdit>) -> Json<Value> {
    map_tool_result(
        st.store
            .edit_context_memory(&q.id, q.expected_rev, Some(&q.body))
            .map(|_| json!({"saved":true})),
    )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryDelete {
    id: String,
    expected_rev: i64,
}
async fn delete_memory(State(st): State<AppState>, Json(q): Json<MemoryDelete>) -> Json<Value> {
    map_tool_result(
        st.store
            .edit_context_memory(&q.id, q.expected_rev, None)
            .map(|_| json!({"deleted":true})),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HubReview {
    session_key: String,
    owner_turn_token: String,
    id: String,
    expected_rev: i64,
    accept: bool,
    supersedes_rev: Option<i64>,
}
pub(crate) async fn hub_review(
    State(st): State<AppState>,
    headers: HeaderMap,
    ext: Option<Extension<catalog::McpSocketTransport>>,
    Json(q): Json<HubReview>,
) -> Json<Value> {
    // The generic desktop bypass is deliberately insufficient for this MCP operation.
    let owner_dm = st.store.get_session(&q.session_key).is_some_and(|s| {
        s.chat_type == haro_core::ChatType::Dm && s.trust_tier == haro_core::TrustTier::Owner
    });
    let live_owner = haro_hub::verify_session_turn_lease(
        &st.orchestrator.session_turn_leases(),
        &q.session_key,
        Some(&q.owner_turn_token),
        true,
        false,
    ) || haro_hub::verify_owner_turn_lease(
        &st.orchestrator.owner_turn_leases(),
        &q.session_key,
        Some(&q.owner_turn_token),
    );
    if !owner_dm
        || !live_owner
        || st.orchestrator.is_in_relay(&q.session_key)
        || !catalog::authorize_hub_tool(
            &st,
            &headers,
            ext.as_ref().map(|e| &e.0),
            &q.session_key,
            Some(&q.owner_turn_token),
            true,
            false,
        )
    {
        return err(403, "仅限主人私聊使用本轮主人凭证确认记忆");
    }
    // The decision must come from a card shown in this bot/session and from the owner's own
    // words in this turn. A valid owner token alone never lets the AI approve on its own.
    let turn = st
        .orchestrator
        .session_turn_leases()
        .lock()
        .unwrap()
        .get(q.session_key.trim())
        .and_then(|items| {
            items
                .iter()
                .find(|l| {
                    l.token == q.owner_turn_token.trim() && l.allow_owner_tools && !l.image_only
                })
                .map(|l| (l.bot_id.clone(), l.owner_turn_text.clone()))
        });
    let Some((Some(bot_id), Some(owner_text))) = turn else {
        return err(403, "只能确认本轮已展示给主人、且主人明确表态的记忆");
    };
    map_tool_result(
        st.store
            .review_shown_memory(
                &format!("bot:{bot_id}:{}", q.session_key.trim()),
                &owner_text,
                &q.id,
                q.expected_rev,
                q.accept,
                q.supersedes_rev,
            )
            .map(|_| json!({"reviewed":true})),
    )
}
