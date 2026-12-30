//! Contacts HTTP handlers. API paths are registered in the composition root.
use axum::extract::{State};
use axum::{Json};
use serde::{Deserialize};
use serde_json::{json, Value};
use haro_core::{resolve_session_display_name, resolve_user_display_name, TrustTier};
use super::{AppState, ok, err, map_tool_result};

#[derive(Deserialize)]
pub(super) struct ContactUpdateReq {
    contact_id: String,
    #[serde(default)]
    kind: Option<String>,
    display_name: String,
    #[serde(default)]
    note: Option<String>,
}

pub(super) async fn update_contact(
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
pub(super) struct ContactSyncReq {
    #[serde(default)]
    force: bool,
}

pub(super) async fn sync_contacts(
    State(st): State<AppState>,
    body: Option<Json<ContactSyncReq>>,
) -> Json<Value> {
    let force = body.map(|b| b.force).unwrap_or(false);
    map_tool_result(st.orchestrator.sync_contacts_from_wecom(force).await)
}
