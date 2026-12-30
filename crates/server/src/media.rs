//! Message media previews and attachment access control.
use super::tasks::task_image_blocked_roots;
use axum::extract::{Query, State};
use serde::{Deserialize};
use serde_json::Value;
use std::path::PathBuf;
use super::{AppState};
#[derive(Deserialize)]
pub(super) struct MessageImageQuery {
    msg_uid: String,
    #[serde(default)]
    index: Option<usize>,
}

pub(super) fn incoming_image_blocked_roots(st: &AppState) -> Vec<PathBuf> {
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

pub(super) async fn get_message_image(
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


pub(super) async fn get_message_attachment(State(st): State<AppState>, Query(q): Query<MessageImageQuery>) -> axum::response::Response {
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
