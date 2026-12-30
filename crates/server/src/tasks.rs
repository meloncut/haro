//! Tasks HTTP handlers. API paths are registered in the composition root.
use anyhow::{Result};
use axum::extract::{Query, State};
use axum::{Json};
use serde::{Deserialize};
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};
use uuid::{Uuid};
use haro_core::{AppSettings, Task, TrustTier};
use haro_hub::{collect_task_image_paths};
use super::{AppState, ok, err, map_tool_result};

#[derive(Deserialize)]
pub(super) struct TaskIdReq {
    task_id: String,
}

pub(super) async fn cancel_task(State(st): State<AppState>, Json(req): Json<TaskIdReq>) -> Json<Value> {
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
pub(super) struct TaskResumeReq {
    task_id: String,
    #[serde(default)]
    instruction: Option<String>,
}

pub(super) async fn resume_task(State(st): State<AppState>, Json(req): Json<TaskResumeReq>) -> Json<Value> {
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
pub(super) struct TaskBoardMoveReq {
    task_id: String,
    action: String,
    #[serde(default)]
    target_order: Option<f64>,
    #[serde(default)]
    target_column: Option<String>,
}

pub(super) fn task_board_column(task: &Task) -> &'static str {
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

pub(super) async fn board_move_task(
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
pub(super) struct TaskRenameReq {
    task_id: String,
    title: String,
}

pub(super) async fn rename_task(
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
pub(super) struct TaskSteerReq {
    task_id: String,
    instruction: String,
}

pub(super) async fn steer_task(State(st): State<AppState>, Json(req): Json<TaskSteerReq>) -> Json<Value> {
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
pub(super) struct TaskImagesQuery {
    task_id: String,
}

#[derive(Deserialize)]
pub(super) struct TaskImageQuery {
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

pub(super) fn load_validated_task_images(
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

pub(super) async fn list_task_images(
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

pub(super) async fn get_task_image(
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

pub(super) fn validate_open_workspace_dir(raw_path: &str, blocked_roots: &[PathBuf]) -> Result<PathBuf> {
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

pub(super) async fn open_task_workspace(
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
