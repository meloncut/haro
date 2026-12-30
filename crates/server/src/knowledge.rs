//! Knowledge HTTP handlers. API paths are registered in the composition root.
use axum::extract::{State};
use axum::{Json};
use serde::{Deserialize};
use serde_json::{json, Value};
use uuid::{Uuid};
use haro_core::{ChatType, InboundMessage, TrustTier};
use super::{AppState, ok, err, map_tool_result};

#[derive(Deserialize)]
pub(super) struct ApprovalReviewReq {
    approval_id: String,
}

pub(super) async fn review_approval(
    State(st): State<AppState>,
    Json(req): Json<ApprovalReviewReq>,
) -> Json<Value> {
    map_tool_result(st.orchestrator.desktop_review(&req.approval_id))
}

#[derive(Deserialize)]
pub(super) struct ApprovalDecideReq {
    approval_id: String,
    code: String,
    approve: bool,
}

pub(super) async fn decide_approval(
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
pub(super) struct SkillUpdateReq {
    candidate_id: String,
    skill_name: String,
    markdown_content: String,
    #[serde(default)]
    reason: Option<String>,
}

pub(super) async fn update_skill(State(st): State<AppState>, Json(req): Json<SkillUpdateReq>) -> Json<Value> {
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
pub(super) struct SkillDecideReq {
    candidate_id: String,
    approve: bool,
    #[serde(default)]
    skill_name: Option<String>,
    #[serde(default)]
    markdown_content: Option<String>,
}

pub(super) async fn decide_skill(State(st): State<AppState>, Json(req): Json<SkillDecideReq>) -> Json<Value> {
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
pub(super) struct SkillDeleteReq {
    candidate_id: String,
}

pub(super) async fn delete_skill(State(st): State<AppState>, Json(req): Json<SkillDeleteReq>) -> Json<Value> {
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
pub(super) struct MemoryReq {
    content: String,
}

pub(super) async fn save_memory(State(st): State<AppState>, Json(req): Json<MemoryReq>) -> Json<Value> {
    if let Err(e) = st.memory.write_raw(&req.content) {
        return err(500, e.to_string());
    }
    let warnings = st.memory.unrecognized_headings(&req.content);
    st.bus
        .publish("memory_updated", &json!({ "manual": true, "warnings": warnings }));
    ok(json!({ "saved": true, "warnings": warnings }))
}

#[derive(Deserialize)]
pub(super) struct BulletinCreateReq {
    summary: String,
}

pub(super) async fn create_bulletin(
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
pub(super) struct BulletinDeleteReq {
    bulletin_id: i64,
}

pub(super) async fn delete_bulletin(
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
pub(super) struct SimulatorReq {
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

pub(super) async fn send_simulator(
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
