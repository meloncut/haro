use crate::{ArchiveSyncService, WorkerPool, worker_pool::{expand_tilde, normalize_path_for_compare}};
use anyhow::{Context, Result};
use chrono::Utc;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{info, warn};
use haro_core::{AppSettings, EventBus, Store, Task};

/// 通用的可再生构建/依赖缓存目录名称（纯通用生命周期治理，不注入任何语言特定环境变量）。
const REPRODUCIBLE_CACHE_DIRS: &[&str] = &[
    "target",
    "build",
    "baseline-build",
    "node_modules",
    ".next",
    ".turbo",
    ".parcel-cache",
    "__pycache__",
    ".pytest_cache",
];

const PROTECTED_ARTIFACT_ROOTS: &[&str] = &[".git", "backups", "evidence", "delivery"];
const DIR_SIZE_CACHE_TTL: Duration = Duration::from_secs(300);
const DIR_SIZE_CACHE_MAX_ENTRIES: usize = 512;

type DirSizeCache = HashMap<PathBuf, (u128, u64, Instant)>;

struct Inner {
    store: Arc<Store>,
    workers: WorkerPool,
    archive_sync: ArchiveSyncService,
    bus: EventBus,
    data_dir: PathBuf,
    started: AtomicBool,
    run_lock: tokio::sync::Mutex<()>,
    dir_size_cache: Mutex<DirSizeCache>,
}

/// 通用任务生命周期空间治理服务：
/// 负责可再生构建缓存清理、旧备份滚动保留、已继承冗余 worktree 清理与可选超期自动归档。
#[derive(Clone)]
pub struct SpaceGovernanceService {
    inner: Arc<Inner>,
}

#[derive(Debug, Clone, serde::Serialize)]
struct GovernanceActionItem {
    action_kind: String,
    task_id: Option<String>,
    target_path: String,
    freed_bytes: u64,
    status: String,
    detail: String,
}

#[derive(Debug, Default)]
struct GovernanceRunReport {
    freed_bytes: u64,
    cleaned_items: Vec<GovernanceActionItem>,
    skipped_items: Vec<GovernanceActionItem>,
    archived_task_ids: Vec<String>,
}

impl SpaceGovernanceService {
    pub fn new(
        store: Arc<Store>,
        workers: WorkerPool,
        archive_sync: ArchiveSyncService,
        bus: EventBus,
        data_dir: PathBuf,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                store,
                workers,
                archive_sync,
                bus,
                data_dir,
                started: AtomicBool::new(false),
                run_lock: tokio::sync::Mutex::new(()),
                dir_size_cache: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// 启动后台定时治理与结单后延迟检查。
    pub fn start(&self) {
        if self.inner.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let service = self.clone();
        tokio::spawn(async move {
            // 等待系统启动与其它自检完成后再做首次温和巡检
            tokio::time::sleep(Duration::from_secs(15)).await;
            let init_cfg = service.inner.store.load_settings().maintenance.normalized();
            if (init_cfg.auto_prune_enabled || init_cfg.auto_archive_enabled)
                && let Err(e) = service.run_now("startup", true, false).await
            {
                warn!("启动空间治理巡检失败：{e}");
            }

            let mut events = service.inner.bus.subscribe();
            let mut periodic = tokio::time::interval(Duration::from_secs(3600));
            periodic.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            periodic.tick().await;

            let mut pending_post_task = false;
            let mut post_task_deadline = tokio::time::Instant::now();

            loop {
                tokio::select! {
                    _ = periodic.tick() => {
                        let cfg = service.inner.store.load_settings().maintenance.normalized();
                        if (cfg.auto_prune_enabled || cfg.auto_archive_enabled)
                            && let Err(e) = service.run_now("scheduled", true, false).await
                        {
                            warn!("定时空间治理失败：{e}");
                        }
                    }
                    _ = tokio::time::sleep_until(post_task_deadline), if pending_post_task => {
                        pending_post_task = false;
                        let cfg = service.inner.store.load_settings().maintenance.normalized();
                        if (cfg.auto_prune_enabled || cfg.auto_archive_enabled)
                            && let Err(e) = service.run_now("post_task", true, false).await
                        {
                            warn!("结单后延迟空间检查失败：{e}");
                        }
                    }
                    ev = events.recv() => {
                        match ev {
                            Ok(event)
                                if event.event_type == "task_updated"
                                    && matches!(
                                        event.payload["status"].as_str(),
                                        Some("done" | "failed" | "cancelled")
                                    ) =>
                            {
                                pending_post_task = true;
                                post_task_deadline = tokio::time::Instant::now() + Duration::from_secs(12);
                            }
                            Ok(_) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                            Err(_) => break,
                        }
                    }
                }
            }
        });
    }

    /// 获取当前磁盘占用、可安全释放估算、策略配置与最近清理审计日志。
    pub async fn status(&self) -> Result<Value> {
        let store = self.inner.store.clone();
        let workers = self.inner.workers.clone();
        let data_dir = self.inner.data_dir.clone();
        let cache_mutex = self.inner.clone();

        tokio::task::spawn_blocking(move || {
            let settings = store.load_settings();
            let maint = settings.maintenance.clone().normalized();
            let tasks_root = PathBuf::from(settings.effective_tasks_workspace_root(None));

            let mut cache_snapshot = cache_mutex.dir_size_cache.lock().unwrap().clone();
            let mut pass_sizes: HashMap<PathBuf, u64> = HashMap::new();
            let tasks_root_bytes = if tasks_root.is_dir() {
                measure_workspace_root_cached(&tasks_root, &mut cache_snapshot, &mut pass_sizes)
            } else {
                0
            };

            let mut backups_bytes = 0u64;
            let data_backups = data_dir.join("backups");
            if data_backups.is_dir() {
                backups_bytes = backups_bytes.saturating_add(cached_dir_size(
                    &data_backups,
                    &mut cache_snapshot,
                    &mut pass_sizes,
                ));
            }
            if tasks_root.is_dir()
                && let Ok(entries) = std::fs::read_dir(&tasks_root)
            {
                for entry in entries.flatten() {
                    let b = entry.path().join("backups");
                    if b.is_dir() && !is_symlink(&b) {
                        backups_bytes = backups_bytes.saturating_add(cached_dir_size(
                            &b,
                            &mut cache_snapshot,
                            &mut pass_sizes,
                        ));
                    }
                }
            }

            let all_tasks = store.list_all_tasks_for_maintenance();
            let active_ids = workers.active_task_ids();
            let preview_now = execute_governance_pass(
                &settings,
                &data_dir,
                &workers.hub_repo_root(),
                &all_tasks,
                &active_ids,
                false,
                true,
                "preview",
                Utc::now().timestamp_millis(),
                &mut cache_snapshot,
                &mut pass_sizes,
            );
            *cache_mutex.dir_size_cache.lock().unwrap() = cache_snapshot;
            let summary = store.load_maintenance_summary();
            let recent_logs = store.list_maintenance_logs(20);

            Ok(json!({
                "settings": maint,
                "disk_usage": {
                    "tasks_root_path": tasks_root.to_string_lossy(),
                    "tasks_root_bytes": tasks_root_bytes,
                    "backups_bytes": backups_bytes,
                    "reclaimable_bytes_est": preview_now.freed_bytes,
                    "reclaimable_items_count": preview_now.cleaned_items.len(),
                    "preview_cleaned": preview_now.cleaned_items,
                    "preview_skipped": preview_now.skipped_items,
                },
                "stats": summary,
                "recent_logs": recent_logs,
            }))
        })
        .await
        .context("读取空间治理状态失败")?
    }

    /// 执行一次空间治理（`respect_grace = true` 用于后台定时；手动「立即安全瘦身」传 `false`）。
    pub async fn run_now(&self, trigger: &str, respect_grace: bool, dry_run: bool) -> Result<Value> {
        self.run_at_ms(trigger, respect_grace, dry_run, Utc::now().timestamp_millis())
            .await
    }

    async fn run_at_ms(
        &self,
        trigger: &str,
        respect_grace: bool,
        dry_run: bool,
        now_ms: i64,
    ) -> Result<Value> {
        let _guard = self.inner.run_lock.lock().await;
        let store = self.inner.store.clone();
        let workers = self.inner.workers.clone();
        let data_dir = self.inner.data_dir.clone();
        let trigger_owned = trigger.to_string();
        let cache_holder = self.inner.clone();

        let (settings, mut report) = tokio::task::spawn_blocking(move || {
            let settings = store.load_settings();
            let maint_cfg = settings.maintenance.clone().normalized();
            let should_prune = matches!(trigger_owned.as_str(), "manual" | "preview")
                || maint_cfg.auto_prune_enabled;
            let report = if should_prune {
                let all_tasks = store.list_all_tasks_for_maintenance();
                let active_ids = workers.active_task_ids();
                let mut cache_snapshot = cache_holder.dir_size_cache.lock().unwrap().clone();
                let mut pass_sizes = HashMap::new();
                let report = execute_governance_pass(
                    &settings,
                    &data_dir,
                    &workers.hub_repo_root(),
                    &all_tasks,
                    &active_ids,
                    respect_grace,
                    dry_run,
                    &trigger_owned,
                    now_ms,
                    &mut cache_snapshot,
                    &mut pass_sizes,
                );
                if !dry_run {
                    if !report.cleaned_items.is_empty() {
                        cache_snapshot.clear();
                    }
                    let record_skipped = trigger_owned == "manual";
                    for item in &report.cleaned_items {
                        let _ = store.record_maintenance_log(
                            &trigger_owned,
                            &item.action_kind,
                            item.task_id.as_deref(),
                            &item.target_path,
                            item.freed_bytes,
                            &item.status,
                            &item.detail,
                        );
                    }
                    for item in &report.skipped_items {
                        if record_skipped || item.status == "failed" {
                            let _ = store.record_maintenance_log(
                                &trigger_owned,
                                &item.action_kind,
                                item.task_id.as_deref(),
                                &item.target_path,
                                item.freed_bytes,
                                &item.status,
                                &item.detail,
                            );
                        }
                    }
                    if let Ok((del_ev, trimmed_ex)) =
                        store.prune_cold_records(maint_cfg.auto_archive_after_days.max(30), now_ms)
                        && (del_ev > 0 || trimmed_ex > 0)
                    {
                        let _ = store.record_maintenance_log(
                            &trigger_owned,
                            "cold_record_prune",
                            None,
                            "state.db",
                            0,
                            "cleaned",
                            &format!("清理超期历史组织事件 {del_ev} 条、瘦身失效资源大摘录 {trimmed_ex} 条（核心任务与史诗摘要永久保留）"),
                        );
                        let _ = store.checkpoint_wal_if_large(1024 * 1024);
                    }
                }
                *cache_holder.dir_size_cache.lock().unwrap() = cache_snapshot;
                report
            } else {
                GovernanceRunReport::default()
            };
            (settings, report)
        })
        .await
        .context("执行空间治理任务失败")?;

        let maint = settings.maintenance.clone().normalized();
        if !dry_run && maint.auto_archive_enabled {
            let cutoff_ms = now_ms
                - (maint.auto_archive_after_days.clamp(1, 3650) as i64) * 86_400_000;
            let active_ids = self.inner.workers.active_task_ids();
            let candidates = self
                .inner
                .store
                .list_auto_archive_candidates(cutoff_ms, &active_ids);
            for task in candidates {
                let req_id = format!("auto-archive:{}:{}", task.task_id, task.updated_at);
                match self.inner.store.queue_task_archive(&task.task_id, true, &req_id) {
                    Ok(_) => {
                        report.archived_task_ids.push(task.task_id.clone());
                        if let Some(updated) = self.inner.store.get_task(&task.task_id) {
                            self.inner.bus.publish("task_updated", &updated);
                        }
                        let _ = self.inner.store.record_maintenance_log(
                            trigger,
                            "auto_archive",
                            Some(&task.task_id),
                            &task.workspace_path,
                            0,
                            "archived",
                            &format!("任务完结已满 {} 天，已自动归档并入队同步独立会话", maint.auto_archive_after_days),
                        );
                    }
                    Err(e) => {
                        let _ = self.inner.store.record_maintenance_log(
                            trigger,
                            "auto_archive",
                            Some(&task.task_id),
                            &task.workspace_path,
                            0,
                            "skipped",
                            &format!("自动归档跳过：{e}"),
                        );
                    }
                }
            }
            if !report.archived_task_ids.is_empty() {
                self.inner.archive_sync.wake();
            }
        }

        if !dry_run {
            let mut prev = self.inner.store.load_maintenance_summary();
            let prev_total = prev["total_freed_bytes"].as_u64().unwrap_or(0);
            let did_work = report.freed_bytes > 0
                || !report.cleaned_items.is_empty()
                || !report.archived_task_ids.is_empty();
            let summary_text = format!(
                "释放 {}（清理 {} 项，跳过 {} 项，自动归档 {} 项）",
                format_bytes(report.freed_bytes),
                report.cleaned_items.len(),
                report.skipped_items.len(),
                report.archived_task_ids.len()
            );
            let next_summary = if trigger == "manual" || did_work || prev["last_run_at"].is_null() {
                json!({
                    "last_run_at": now_ms,
                    "last_checked_at": now_ms,
                    "last_trigger": trigger,
                    "last_freed_bytes": report.freed_bytes,
                    "total_freed_bytes": prev_total.saturating_add(report.freed_bytes),
                    "last_summary": summary_text,
                })
            } else {
                if let Some(obj) = prev.as_object_mut() {
                    obj.insert("last_checked_at".into(), json!(now_ms));
                }
                prev
            };
            let _ = self.inner.store.save_maintenance_summary(&next_summary);
            self.inner.bus.publish(
                "maintenance_updated",
                &json!({
                    "trigger": trigger,
                    "freed_bytes": report.freed_bytes,
                    "cleaned_count": report.cleaned_items.len(),
                    "archived_count": report.archived_task_ids.len(),
                }),
            );
            info!("空间治理完成 trigger={trigger}: {summary_text}");
        }

        Ok(json!({
            "trigger": trigger,
            "dry_run": dry_run,
            "freed_bytes": report.freed_bytes,
            "cleaned_items": report.cleaned_items,
            "skipped_items": report.skipped_items,
            "archived_task_ids": report.archived_task_ids,
        }))
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_governance_pass(
    settings: &AppSettings,
    data_dir: &Path,
    hub_repo_root: &Path,
    all_tasks: &[Task],
    active_runtime_ids: &[String],
    respect_grace: bool,
    dry_run: bool,
    _trigger: &str,
    now_ms: i64,
    size_cache: &mut DirSizeCache,
    pass_sizes: &mut HashMap<PathBuf, u64>,
) -> GovernanceRunReport {
    let mut report = GovernanceRunReport::default();
    let cfg = settings.maintenance.clone().normalized();
    let grace_ms = (cfg.prune_grace_hours as i64).saturating_mul(3_600_000);
    let mut git_repo_safe_cache: HashMap<PathBuf, std::result::Result<(), String>> = HashMap::new();

    // 1. 收集绝对禁止碰触的活跃任务与核心系统目录。
    let active_set: HashSet<&str> = active_runtime_ids.iter().map(String::as_str).collect();
    let mut active_ws_roots: Vec<PathBuf> = Vec::new();
    for t in all_tasks {
        let is_active = matches!(
            t.status.as_str(),
            "queued" | "running" | "waiting_approval"
        ) || active_set.contains(t.task_id.as_str());
        if is_active {
            let expanded = expand_tilde(&t.workspace_path);
            if !expanded.is_empty() {
                active_ws_roots.push(normalize_path_for_compare(Path::new(&expanded)));
            }
        }
    }

    let tasks_root_raw = settings.effective_tasks_workspace_root(None);
    let tasks_root = if tasks_root_raw.is_empty() {
        None
    } else {
        Some(normalize_path_for_compare(Path::new(&tasks_root_raw)))
    };

    let mut protected_non_task_roots: Vec<PathBuf> = vec![
        normalize_path_for_compare(data_dir),
        normalize_path_for_compare(hub_repo_root),
    ];
    if let Some(vault) = haro_core::VaultPaths::detect_from_data_dir(data_dir).or_else(|| {
        tasks_root
            .as_ref()
            .and_then(|tr| tr.parent())
            .filter(|parent| haro_core::VaultPaths::is_vault_root(parent))
            .map(haro_core::VaultPaths::from_root)
    }) {
        for protected in [
            vault.data_dir(),
            vault.conversations_dir(),
            vault.orchestrator_dir(),
            vault.personas_dir(),
            vault.code_repos_dir(),
            vault.skills_dir(),
            vault.credentials_dir(),
            vault.ssh_dir(),
            vault.cache_dir(),
        ] {
            protected_non_task_roots.push(normalize_path_for_compare(&protected));
        }
    }
    for raw in [
        settings.effective_orchestrator_workspace(None),
        settings.effective_personas_dir(None),
        settings.effective_skills_install_root(),
    ] {
        if !raw.is_empty() {
            protected_non_task_roots.push(normalize_path_for_compare(Path::new(&raw)));
        }
    }
    for bot in &settings.bots {
        let ex = settings.effective_orchestrator_workspace(Some(bot));
        if !ex.is_empty() {
            protected_non_task_roots.push(normalize_path_for_compare(Path::new(&ex)));
        }
    }
    protected_non_task_roots.extend(active_ws_roots.iter().cloned());

    // 2. 滚动淘汰 data_dir/backups（仅保留最近 backup_keep_count 份，绝不删其它数据文件）。
    let global_backups = data_dir.join("backups");
    if global_backups.is_dir() && !is_symlink(&global_backups) {
        rotate_backup_dir(
            &global_backups,
            cfg.backup_keep_count,
            None,
            dry_run,
            &mut report,
            size_cache,
            pass_sizes,
        );
    }

    // 3. 逐个扫描 tasks_workspace_root 下孤立任务目录（非活跃、非共享仓、过缓冲期、有终态任务关联）。
    let Some(ref t_root) = tasks_root else {
        return report;
    };
    if !t_root.is_dir() {
        return report;
    }

    let Ok(entries) = std::fs::read_dir(t_root) else {
        return report;
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && !is_symlink(p))
        .collect();
    dirs.sort();

    for dir in dirs {
        let dir_norm = normalize_path_for_compare(&dir);
        if dir_norm == *t_root {
            continue;
        }
        // 严禁触碰任何与活跃任务或系统核心目录重叠的目录
        if protected_non_task_roots
            .iter()
            .any(|p| dir_norm == *p || dir_norm.starts_with(p) || p.starts_with(&dir_norm))
        {
            report.skipped_items.push(GovernanceActionItem {
                action_kind: "workspace_guard".into(),
                task_id: None,
                target_path: dir.to_string_lossy().to_string(),
                freed_bytes: 0,
                status: "skipped".into(),
                detail: "活跃任务或受保护工作区占用中，跳过清理".into(),
            });
            continue;
        }

        // 查找引用此目录的任务记录
        let matched_tasks: Vec<&Task> = all_tasks
            .iter()
            .filter(|t| {
                let ex = expand_tilde(&t.workspace_path);
                if ex.is_empty() {
                    return false;
                }
                let ws_n = normalize_path_for_compare(Path::new(&ex));
                ws_n == dir_norm || ws_n.starts_with(&dir_norm)
            })
            .collect();

        if matched_tasks.is_empty() {
            continue;
        }

        if matched_tasks.iter().any(|t| {
            matches!(
                t.status.as_str(),
                "queued" | "running" | "waiting_approval"
            ) || active_set.contains(t.task_id.as_str())
        }) {
            continue;
        }

        let latest_task = matched_tasks.iter().max_by_key(|t| t.updated_at).unwrap();
        let latest_updated_at = latest_task.updated_at;
        let rep_task_id = Some(latest_task.task_id.clone());

        if respect_grace && grace_ms > 0 && now_ms.saturating_sub(latest_updated_at) < grace_ms {
            report.skipped_items.push(GovernanceActionItem {
                action_kind: "grace_guard".into(),
                task_id: rep_task_id,
                target_path: dir.to_string_lossy().to_string(),
                freed_bytes: 0,
                status: "skipped".into(),
                detail: format!("仍在结单 {} 小时缓冲期内", cfg.prune_grace_hours),
            });
            continue;
        }

        // 3a. 清理可再生构建与依赖缓存目录（target/、build/、baseline-build/、node_modules/、.next/ 等）。
        let mut cache_candidates = Vec::new();
        collect_cache_dirs(&dir, &dir, 0, 4, &mut cache_candidates);
        let mut removed_paths: Vec<PathBuf> = Vec::new();

        for cache_dir in cache_candidates {
            if let Some(git_root) = find_enclosing_git_root(&cache_dir, &dir) {
                match check_git_workspace_safe_to_prune(&git_root, Some(&cache_dir)) {
                    Ok(()) => {}
                    Err(reason) => {
                        report.skipped_items.push(GovernanceActionItem {
                            action_kind: "build_cache".into(),
                            task_id: rep_task_id.clone(),
                            target_path: cache_dir.to_string_lossy().to_string(),
                            freed_bytes: 0,
                            status: "skipped".into(),
                            detail: reason,
                        });
                        continue;
                    }
                }
            }
            let bytes = cached_dir_size(&cache_dir, size_cache, pass_sizes);
            if bytes == 0 {
                continue;
            }
            if dry_run {
                report.freed_bytes = report.freed_bytes.saturating_add(bytes);
                report.cleaned_items.push(GovernanceActionItem {
                    action_kind: "build_cache".into(),
                    task_id: rep_task_id.clone(),
                    target_path: cache_dir.to_string_lossy().to_string(),
                    freed_bytes: bytes,
                    status: "cleaned".into(),
                    detail: "可安全释放的构建/依赖缓存目录".into(),
                });
                removed_paths.push(cache_dir);
            } else {
                match std::fs::remove_dir_all(&cache_dir) {
                    Ok(()) => {
                        invalidate_size_cache(size_cache, pass_sizes, &cache_dir);
                        report.freed_bytes = report.freed_bytes.saturating_add(bytes);
                        report.cleaned_items.push(GovernanceActionItem {
                            action_kind: "build_cache".into(),
                            task_id: rep_task_id.clone(),
                            target_path: cache_dir.to_string_lossy().to_string(),
                            freed_bytes: bytes,
                            status: "cleaned".into(),
                            detail: "已清理可再生构建/依赖缓存目录（保留 .md/.png 与代码记录）".into(),
                        });
                        removed_paths.push(cache_dir);
                    }
                    Err(e) => {
                        report.skipped_items.push(GovernanceActionItem {
                            action_kind: "build_cache".into(),
                            task_id: rep_task_id.clone(),
                            target_path: cache_dir.to_string_lossy().to_string(),
                            freed_bytes: 0,
                            status: "failed".into(),
                            detail: format!("删除缓存目录失败：{e}"),
                        });
                    }
                }
            }
        }

        // 3b. 任务目录内 backups/ 滚动保留最近 N 份。
        let task_backups = dir.join("backups");
        if task_backups.is_dir() && !is_symlink(&task_backups) {
            rotate_backup_dir(
                &task_backups,
                cfg.backup_keep_count,
                rep_task_id.as_deref(),
                dry_run,
                &mut report,
                size_cache,
                pass_sizes,
            );
        }

        // 3c. 仅当已合入/已被更晚分支继承且工作区干净时，清理冗余 linked git worktree 检出目录（保留 Git 对象与分支安全）。
        if cfg.prune_merged_worktrees {
            let wt_candidates = collect_linked_worktree_candidates(&dir);
            for wt_dir in wt_candidates {
                let safety = git_repo_safe_cache
                    .entry(wt_dir.clone())
                    .or_insert_with(|| check_git_workspace_safe_to_prune(&wt_dir, None))
                    .clone();
                match safety {
                    Ok(()) => {
                        let Some(main_repo) = resolve_linked_worktree_main_repo(&wt_dir) else {
                            continue;
                        };
                        let wt_norm = normalize_path_for_compare(&wt_dir);
                        let main_norm = normalize_path_for_compare(&main_repo);
                        if wt_norm == main_norm || !wt_norm.starts_with(&dir_norm) {
                            continue;
                        }
                        if !dry_run {
                            invalidate_size_cache(size_cache, pass_sizes, &wt_dir);
                        }
                        let raw_bytes = if dry_run {
                            cached_dir_size(&wt_dir, size_cache, pass_sizes)
                        } else {
                            dir_size_no_symlinks(&wt_dir)
                        };
                        let already_counted: u64 = removed_paths
                            .iter()
                            .filter(|p| p.starts_with(&wt_dir))
                            .map(|p| {
                                if dry_run {
                                    cached_dir_size(p, size_cache, pass_sizes)
                                } else {
                                    0
                                }
                            })
                            .sum();
                        let bytes = raw_bytes.saturating_sub(already_counted);

                        if dry_run {
                            report.freed_bytes = report.freed_bytes.saturating_add(bytes);
                            report.cleaned_items.push(GovernanceActionItem {
                                action_kind: "worktree_prune".into(),
                                task_id: rep_task_id.clone(),
                                target_path: wt_dir.to_string_lossy().to_string(),
                                freed_bytes: bytes,
                                status: "cleaned".into(),
                                detail: "冗余已继承 worktree 检出目录（主仓分支与 Git 对象完整保留）".into(),
                            });
                        } else {
                            let out = git_command(&main_repo)
                                .arg("worktree")
                                .arg("remove")
                                .arg(&wt_dir)
                                .output();
                            match out {
                                Ok(res) if res.status.success() => {
                                    invalidate_size_cache(size_cache, pass_sizes, &wt_dir);
                                    report.freed_bytes = report.freed_bytes.saturating_add(bytes);
                                    report.cleaned_items.push(GovernanceActionItem {
                                        action_kind: "worktree_prune".into(),
                                        task_id: rep_task_id.clone(),
                                        target_path: wt_dir.to_string_lossy().to_string(),
                                        freed_bytes: bytes,
                                        status: "cleaned".into(),
                                        detail: "已安全移除冗余 worktree 检出目录（主仓分支与 Git 对象保留）".into(),
                                    });
                                }
                                Ok(res) => {
                                    let msg = String::from_utf8_lossy(&res.stderr).trim().to_string();
                                    report.skipped_items.push(GovernanceActionItem {
                                        action_kind: "worktree_prune".into(),
                                        task_id: rep_task_id.clone(),
                                        target_path: wt_dir.to_string_lossy().to_string(),
                                        freed_bytes: 0,
                                        status: "skipped".into(),
                                        detail: if msg.is_empty() {
                                            "git worktree remove 拒绝清理（可能含未跟踪文件）".into()
                                        } else {
                                            format!("保留 worktree：{msg}")
                                        },
                                    });
                                }
                                Err(e) => {
                                    report.skipped_items.push(GovernanceActionItem {
                                        action_kind: "worktree_prune".into(),
                                        task_id: rep_task_id.clone(),
                                        target_path: wt_dir.to_string_lossy().to_string(),
                                        freed_bytes: 0,
                                        status: "failed".into(),
                                        detail: format!("执行 git worktree remove 失败：{e}"),
                                    });
                                }
                            }
                        }
                    }
                    Err(reason) => {
                        report.skipped_items.push(GovernanceActionItem {
                            action_kind: "worktree_prune".into(),
                            task_id: rep_task_id.clone(),
                            target_path: wt_dir.to_string_lossy().to_string(),
                            freed_bytes: 0,
                            status: "skipped".into(),
                            detail: reason,
                        });
                    }
                }
            }
        }
    }

    report
}

fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

fn invalidate_size_cache(
    size_cache: &mut DirSizeCache,
    pass_sizes: &mut HashMap<PathBuf, u64>,
    affected_path: &Path,
) {
    size_cache.retain(|k, _| !affected_path.starts_with(k) && !k.starts_with(affected_path));
    pass_sizes.retain(|k, _| !affected_path.starts_with(k) && !k.starts_with(affected_path));
}

fn dir_mtime_ns(path: &Path) -> Option<(u128, bool)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let mtime_ns = modified.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    let is_cold = SystemTime::now()
        .duration_since(modified)
        .map(|d| d >= Duration::from_secs(120))
        .unwrap_or(false);
    Some((mtime_ns, is_cold))
}

fn cached_dir_size(
    path: &Path,
    size_cache: &mut DirSizeCache,
    pass_sizes: &mut HashMap<PathBuf, u64>,
) -> u64 {
    if let Some(&bytes) = pass_sizes.get(path) {
        return bytes;
    }
    let mtime_info = dir_mtime_ns(path);
    if let Some((mtime_ns, true)) = mtime_info
        && let Some((cached_mtime, cached_bytes, cached_at)) = size_cache.get(path)
        && *cached_mtime == mtime_ns
        && cached_at.elapsed() <= DIR_SIZE_CACHE_TTL
    {
        pass_sizes.insert(path.to_path_buf(), *cached_bytes);
        return *cached_bytes;
    }
    let bytes = dir_size_no_symlinks(path);
    pass_sizes.insert(path.to_path_buf(), bytes);
    if let Some((mtime_ns, true)) = mtime_info {
        if size_cache.len() >= DIR_SIZE_CACHE_MAX_ENTRIES {
            let now = Instant::now();
            size_cache.retain(|_, (_, _, ts)| now.saturating_duration_since(*ts) <= DIR_SIZE_CACHE_TTL);
            if size_cache.len() >= DIR_SIZE_CACHE_MAX_ENTRIES
                && let Some(oldest) = size_cache
                    .iter()
                    .min_by_key(|(_, (_, _, ts))| *ts)
                    .map(|(k, _)| k.clone())
            {
                size_cache.remove(&oldest);
            }
        }
        size_cache.insert(path.to_path_buf(), (mtime_ns, bytes, Instant::now()));
    }
    bytes
}

fn measure_workspace_root_cached(
    tasks_root: &Path,
    size_cache: &mut DirSizeCache,
    pass_sizes: &mut HashMap<PathBuf, u64>,
) -> u64 {
    let Ok(entries) = std::fs::read_dir(tasks_root) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if is_symlink(&p) {
            continue;
        }
        total = total.saturating_add(cached_dir_size(&p, size_cache, pass_sizes));
    }
    total
}

fn dir_size_no_symlinks(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        total = total.saturating_add(dir_size_no_symlinks(&entry.path()));
    }
    total
}

fn collect_cache_dirs(
    ws_root: &Path,
    cur: &Path,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<PathBuf>,
) {
    if depth > max_depth || is_symlink(cur) || !cur.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(cur) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    children.sort();
    for child in children {
        if is_symlink(&child) || !child.is_dir() {
            continue;
        }
        let Some(name) = child.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if PROTECTED_ARTIFACT_ROOTS.contains(&name) {
            continue;
        }
        if REPRODUCIBLE_CACHE_DIRS.contains(&name) {
            if child != ws_root {
                out.push(child);
            }
            continue;
        }
        collect_cache_dirs(ws_root, &child, depth + 1, max_depth, out);
    }
}

fn find_enclosing_git_root(cache_dir: &Path, stop_at: &Path) -> Option<PathBuf> {
    let mut cur = cache_dir.parent()?;
    while cur.starts_with(stop_at) {
        if cur.join(".git").exists() {
            return Some(cur.to_path_buf());
        }
        if cur == stop_at {
            break;
        }
        cur = cur.parent()?;
    }
    None
}

fn collect_linked_worktree_candidates(ws_root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let wt_parent = ws_root.join("worktrees");
    if wt_parent.is_dir() && !is_symlink(&wt_parent)
        && let Ok(entries) = std::fs::read_dir(&wt_parent)
    {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() && !is_symlink(&p) && p.join(".git").is_file() {
                out.push(p);
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(ws_root) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.file_name().and_then(|s| s.to_str()) == Some("worktrees") {
                continue;
            }
            if p.is_dir() && !is_symlink(&p) && p.join(".git").is_file() {
                out.push(p);
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn git_command(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.arg("-C").arg(dir);
    let ssh = haro_core::resolve_active_ssh_env();
    haro_core::apply_ssh_env_to_std_command(&mut cmd, ssh.as_ref());
    cmd
}

fn resolve_linked_worktree_main_repo(wt_dir: &Path) -> Option<PathBuf> {
    if !wt_dir.join(".git").is_file() {
        return None;
    }
    let out = git_command(wt_dir)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let common = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    common.parent().map(Path::to_path_buf)
}

/// 严格校验 Git 工作区是否可安全清理：
/// 1) 缓存目录本身未受 Git 跟踪；2) 工作区无任何未提交改动或未忽略文件；3) 当前 HEAD 提交已被主干或更新本地分支继承/合入。
fn check_git_workspace_safe_to_prune(
    git_root: &Path,
    cache_dir: Option<&Path>,
) -> std::result::Result<(), String> {
    if let Some(c_dir) = cache_dir
        && let Ok(rel) = c_dir.strip_prefix(git_root)
    {
        let tracked = git_command(git_root)
            .arg("ls-files")
            .arg("--")
            .arg(rel)
            .output()
            .map_err(|e| format!("检查 Git 跟踪状态失败：{e}"))?;
        if !tracked.status.success() || !String::from_utf8_lossy(&tracked.stdout).trim().is_empty() {
            return Err("目录受 Git 跟踪，禁止清理".into());
        }
    }

    let status = git_command(git_root)
        .args(["status", "--porcelain", "--untracked-files=normal"])
        .output()
        .map_err(|e| format!("检查工作区 Git 状态失败：{e}"))?;
    if !status.status.success() {
        return Err("无法核验 Git 工作区状态，出于安全跳过清理".into());
    }
    if !String::from_utf8_lossy(&status.stdout).trim().is_empty() {
        return Err("工作区存在未提交改动或未跟踪文件，跳过清理".into());
    }

    let head_out = git_command(git_root)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .map_err(|e| format!("读取当前 HEAD 提交失败：{e}"))?;
    if !head_out.status.success() {
        return Err("无法解析工作区 HEAD 提交，跳过清理".into());
    }
    let head_sha = String::from_utf8_lossy(&head_out.stdout).trim().to_string();

    let cur_branch_ref = git_command(git_root)
        .args(["symbolic-ref", "-q", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

    let refs_out = git_command(git_root)
        .args([
            "for-each-ref",
            "--format=%(refname)",
            "--contains",
            &head_sha,
            "refs/heads/",
            "refs/remotes/",
        ])
        .output()
        .map_err(|e| format!("核验提交继承关系失败：{e}"))?;
    if !refs_out.status.success() {
        return Err("核验提交继承关系失败，跳过清理".into());
    }

    let cur_short_branch = cur_branch_ref
        .as_deref()
        .and_then(|r| r.strip_prefix("refs/heads/"));
    let inherited = String::from_utf8_lossy(&refs_out.stdout)
        .lines()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .any(|r| {
            if cur_branch_ref.as_deref() == Some(r) {
                return false;
            }
            if matches!(r, "refs/heads/main" | "refs/heads/master")
                || r.ends_with("/main")
                || r.ends_with("/master")
            {
                return true;
            }
            if r.starts_with("refs/remotes/") {
                if let Some(cur_short) = cur_short_branch
                    && r.ends_with(&format!("/{cur_short}"))
                {
                    return false;
                }
                return true;
            }
            // 其他本地分支包含此提交且至少领先 1 个提交，或当前为 detached HEAD
            if cur_branch_ref.is_none() {
                return true;
            }
            git_command(git_root)
                .args(["rev-list", "--count", &format!("{head_sha}..{r}")])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok())
                .is_some_and(|n| n > 0)
        });

    if !inherited {
        return Err("本地提交尚未合入主干或被更新分支继承，保留工作区".into());
    }
    Ok(())
}

fn rotate_backup_dir(
    backup_dir: &Path,
    keep_count: usize,
    task_id: Option<&str>,
    dry_run: bool,
    report: &mut GovernanceRunReport,
    size_cache: &mut DirSizeCache,
    pass_sizes: &mut HashMap<PathBuf, u64>,
) {
    let keep = keep_count.clamp(1, 50);
    let Ok(entries) = std::fs::read_dir(backup_dir) else {
        return;
    };

    let mut groups: BTreeMap<String, (u128, Vec<PathBuf>)> = BTreeMap::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if is_symlink(&p) {
            continue;
        }
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let key = backup_group_key(name);
        let mtime_ns = entry_latest_mtime_ns(&p);
        let entry_slot = groups.entry(key).or_insert((0, Vec::new()));
        if mtime_ns > entry_slot.0 {
            entry_slot.0 = mtime_ns;
        }
        entry_slot.1.push(p);
    }

    if groups.len() <= keep {
        return;
    }

    let mut ordered: Vec<(String, u128, Vec<PathBuf>)> = groups
        .into_iter()
        .map(|(k, (ts, paths))| (k, ts, paths))
        .collect();
    ordered.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));

    for (_group_key, _ts, paths) in ordered.into_iter().skip(keep) {
        for path in paths {
            let bytes = dir_size_no_symlinks(&path);
            if dry_run {
                report.freed_bytes = report.freed_bytes.saturating_add(bytes);
                report.cleaned_items.push(GovernanceActionItem {
                    action_kind: "backup_rotate".into(),
                    task_id: task_id.map(str::to_string),
                    target_path: path.to_string_lossy().to_string(),
                    freed_bytes: bytes,
                    status: "cleaned".into(),
                    detail: format!("超出最近 {keep} 份保留策略的旧备份"),
                });
            } else {
                let res = if path.is_dir() {
                    std::fs::remove_dir_all(&path)
                } else {
                    std::fs::remove_file(&path)
                };
                match res {
                    Ok(()) => {
                        invalidate_size_cache(size_cache, pass_sizes, &path);
                        report.freed_bytes = report.freed_bytes.saturating_add(bytes);
                        report.cleaned_items.push(GovernanceActionItem {
                            action_kind: "backup_rotate".into(),
                            task_id: task_id.map(str::to_string),
                            target_path: path.to_string_lossy().to_string(),
                            freed_bytes: bytes,
                            status: "cleaned".into(),
                            detail: format!("已滚动清理超出最近 {keep} 份保留策略的旧备份"),
                        });
                    }
                    Err(e) => {
                        report.skipped_items.push(GovernanceActionItem {
                            action_kind: "backup_rotate".into(),
                            task_id: task_id.map(str::to_string),
                            target_path: path.to_string_lossy().to_string(),
                            freed_bytes: 0,
                            status: "failed".into(),
                            detail: format!("删除旧备份失败：{e}"),
                        });
                    }
                }
            }
        }
    }
}

/// 将 SQLite `-wal`/`-shm` 旁路文件及同时间戳快照文件归并到同一个备份逻辑单元中，防止拆散单次备份。
fn backup_group_key(name: &str) -> String {
    for suffix in ["-wal", "-shm"] {
        if let Some(base) = name.strip_suffix(suffix) {
            return backup_group_key(base);
        }
    }
    if let Some(ts) = extract_timestamp_tag(name) {
        return format!("ts:{ts}");
    }
    name.to_string()
}

fn extract_timestamp_tag(name: &str) -> Option<String> {
    let bytes = name.as_bytes();
    if bytes.len() < 15 {
        return None;
    }
    for i in 0..=bytes.len() - 15 {
        let slice = &bytes[i..i + 15];
        if slice[..8].iter().all(u8::is_ascii_digit)
            && slice[8] == b'-'
            && slice[9..].iter().all(u8::is_ascii_digit)
        {
            return String::from_utf8(slice.to_vec()).ok();
        }
    }
    None
}

fn entry_latest_mtime_ns(path: &Path) -> u128 {
    let mut latest = std::fs::symlink_metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    if path.is_dir()
        && let Ok(entries) = std::fs::read_dir(path)
    {
        for e in entries.take(200).flatten() {
            if let Ok(m) = e.metadata()
                && let Ok(t) = m.modified()
                && let Ok(d) = t.duration_since(UNIX_EPOCH)
            {
                latest = latest.max(d.as_nanos());
            }
        }
    }
    latest
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use haro_core::{HarnessKind, MemoryStore};
    use haro_harness::HarnessRegistry;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[tokio::test]
    async fn auto_prune_guards_active_dirty_unmerged_and_preserves_artifacts() {
        let now_ns = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!(
            "haro-maintenance-test-{}-{now_ns}",
            std::process::id()
        ));
        let data_dir = tmp.join("data");
        let tasks_root = tmp.join("tasks");
        let main_repo = tmp.join("repo");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&tasks_root).unwrap();
        std::fs::create_dir_all(&main_repo).unwrap();

        // Init clean base repo with `main`
        git(&main_repo, &["init", "-b", "main"]);
        git(&main_repo, &["config", "user.email", "test@haro.local"]);
        git(&main_repo, &["config", "user.name", "HaroTest"]);
        std::fs::write(main_repo.join(".gitignore"), "target/\nnode_modules/\n").unwrap();
        std::fs::write(main_repo.join("README.md"), "base\n").unwrap();
        git(&main_repo, &["add", ".gitignore", "README.md"]);
        git(&main_repo, &["commit", "-m", "init"]);

        // 1. Ended & merged/inherited task workspace: should clean target/ + node_modules/ + excess worktree + old backup, preserving .md/.png
        let ws_done_merged = tasks_root.join("T-done-merged");
        std::fs::create_dir_all(&ws_done_merged).unwrap();
        std::fs::write(ws_done_merged.join("report.md"), "# 报告\n").unwrap();
        std::fs::write(ws_done_merged.join("shot.png"), b"png-data").unwrap();
        let wt_merged = ws_done_merged.join("worktrees").join("repo");
        std::fs::create_dir_all(wt_merged.parent().unwrap()).unwrap();
        git(
            &main_repo,
            &["worktree", "add", "-b", "feature/merged-one", wt_merged.to_str().unwrap(), "main"],
        );
        std::fs::create_dir_all(wt_merged.join("target")).unwrap();
        std::fs::write(wt_merged.join("target/big.bin"), vec![1u8; 4096]).unwrap();
        std::fs::create_dir_all(ws_done_merged.join("node_modules")).unwrap();
        std::fs::write(ws_done_merged.join("node_modules/pkg.js"), vec![2u8; 2048]).unwrap();
        std::fs::create_dir_all(ws_done_merged.join("baseline-build")).unwrap();
        std::fs::write(ws_done_merged.join("baseline-build/out.bin"), vec![8u8; 1024]).unwrap();
        std::fs::create_dir_all(ws_done_merged.join(".next")).unwrap();
        std::fs::write(ws_done_merged.join(".next/cache.bin"), vec![9u8; 1024]).unwrap();

        // 2. Ended & dirty/unmerged workspace: MUST NEVER be cleaned
        let ws_dirty = tasks_root.join("T-done-dirty");
        let wt_dirty = ws_dirty.join("worktrees").join("repo");
        std::fs::create_dir_all(wt_dirty.parent().unwrap()).unwrap();
        git(
            &main_repo,
            &["worktree", "add", "-b", "feature/dirty-one", wt_dirty.to_str().unwrap(), "main"],
        );
        std::fs::write(wt_dirty.join("uncommitted.rs"), "fn dirty() {}\n").unwrap();
        std::fs::create_dir_all(wt_dirty.join("target")).unwrap();
        std::fs::write(wt_dirty.join("target/keep.bin"), vec![3u8; 4096]).unwrap();

        // 3. Ended & unmerged local commit workspace: MUST NEVER be cleaned
        let ws_unmerged = tasks_root.join("T-done-unmerged");
        let wt_unmerged = ws_unmerged.join("worktrees").join("repo");
        std::fs::create_dir_all(wt_unmerged.parent().unwrap()).unwrap();
        git(
            &main_repo,
            &["worktree", "add", "-b", "feature/unmerged-one", wt_unmerged.to_str().unwrap(), "main"],
        );
        std::fs::write(wt_unmerged.join("feat.txt"), "ahead\n").unwrap();
        git(&wt_unmerged, &["add", "feat.txt"]);
        git(&wt_unmerged, &["commit", "-m", "unmerged commit"]);
        std::fs::create_dir_all(wt_unmerged.join("target")).unwrap();
        std::fs::write(wt_unmerged.join("target/keep2.bin"), vec![4u8; 4096]).unwrap();

        // 4. Active running task workspace: MUST NEVER be touched
        let ws_active = tasks_root.join("T-active-running");
        std::fs::create_dir_all(ws_active.join("target")).unwrap();
        std::fs::write(ws_active.join("target/active.bin"), vec![5u8; 4096]).unwrap();
        std::fs::create_dir_all(ws_active.join("backups/b1")).unwrap();
        std::fs::create_dir_all(ws_active.join("backups/b2")).unwrap();
        std::fs::create_dir_all(ws_active.join("backups/b3")).unwrap();

        // 5. Global backups with 4 entries -> keep newest 2
        let g_backups = data_dir.join("backups");
        for (idx, name) in ["b1", "b2", "b3", "b4"].iter().enumerate() {
            let dir = g_backups.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("state.db.bak"), vec![idx as u8; 1024]).unwrap();
            std::thread::sleep(Duration::from_millis(15));
        }

        // Make a stacked child branch inheriting an older unmerged parent branch, and check auto-archive.
        let ws_parent = tasks_root.join("T-parent-stacked");
        let wt_parent = ws_parent.join("worktrees").join("repo");
        std::fs::create_dir_all(wt_parent.parent().unwrap()).unwrap();
        git(
            &main_repo,
            &["worktree", "add", "-b", "feature/parent", wt_parent.to_str().unwrap(), "main"],
        );
        std::fs::write(wt_parent.join("parent.txt"), "p\n").unwrap();
        git(&wt_parent, &["add", "parent.txt"]);
        git(&wt_parent, &["commit", "-m", "parent commit"]);
        std::fs::create_dir_all(wt_parent.join("target")).unwrap();
        std::fs::write(wt_parent.join("target/p.bin"), vec![6u8; 4096]).unwrap();

        let ws_child = tasks_root.join("T-child-stacked");
        let wt_child = ws_child.join("worktrees").join("repo");
        std::fs::create_dir_all(wt_child.parent().unwrap()).unwrap();
        git(
            &main_repo,
            &["worktree", "add", "-b", "feature/child", wt_child.to_str().unwrap(), "feature/parent"],
        );
        std::fs::write(wt_child.join("child.txt"), "c\n").unwrap();
        git(&wt_child, &["add", "child.txt"]);
        git(&wt_child, &["commit", "-m", "child commit"]);
        std::fs::create_dir_all(wt_child.join("target")).unwrap();
        std::fs::write(wt_child.join("target/c.bin"), vec![7u8; 4096]).unwrap();

        let store = Arc::new(Store::open(&data_dir.join("state.db")).unwrap());
        let mut settings = AppSettings {
            tasks_workspace_root: tasks_root.to_string_lossy().to_string(),
            orchestrator_workspace: main_repo.to_string_lossy().to_string(),
            skills_install_root: tmp.join("skills").to_string_lossy().to_string(),
            ..Default::default()
        };
        settings.maintenance.backup_keep_count = 2;
        settings.maintenance.prune_grace_hours = 24;
        settings.maintenance.auto_archive_enabled = true;
        settings.maintenance.auto_archive_after_days = 7;
        store.save_settings(&settings).unwrap();

        for (tid, title, ws, status) in [
            ("T-done-merged", "已合并任务", &ws_done_merged, "done"),
            ("T-done-dirty", "脏工作区任务", &ws_dirty, "done"),
            ("T-done-unmerged", "未合入任务", &ws_unmerged, "done"),
            ("T-parent-stacked", "被继承父任务", &ws_parent, "done"),
            ("T-child-stacked", "最新子任务", &ws_child, "done"),
            ("T-active-running", "活跃任务", &ws_active, "running"),
        ] {
            store
                .create_task(
                    tid,
                    title,
                    "p",
                    "owner_only",
                    HarnessKind::Antigravity,
                    ws.to_str().unwrap(),
                    "dm:owner",
                    status,
                    "ok",
                )
                .unwrap();
        }
        store.update_task(
            "T-done-merged",
            None,
            None,
            None,
            Some("agy:11111111-1111-4111-8111-111111111111"),
        );
        store
            .ensure_session(
                "dm:owner",
                haro_core::ChatType::Dm,
                "owner",
                "主人",
                haro_core::TrustTier::Owner,
            )
            .unwrap();
        store.update_session(
            "dm:owner",
            None,
            None,
            Some(Some("agy:22222222-2222-4222-8222-222222222222")),
        );
        store.catalog_register_sessions().unwrap();

        let memory = Arc::new(MemoryStore::new(data_dir.join("MEMORY.md"), tmp.join("skills")));
        let bus = EventBus::new(32);
        let registry = HarnessRegistry::with_defaults();
        let workers = WorkerPool::new(store.clone(), memory, registry.clone(), bus.clone());
        workers.set_hub_repo_root(&main_repo);
        let archive_sync = ArchiveSyncService::new(store.clone(), registry, workers.clone(), bus.clone());
        let svc = SpaceGovernanceService::new(store.clone(), workers, archive_sync, bus, data_dir.clone());

        // Grace-protected automatic run skips recent tasks (<24h), still rotates global backups
        let auto_res = svc.run_now("scheduled", true, false).await.unwrap();
        assert!(auto_res["freed_bytes"].as_u64().unwrap() >= 2048);
        assert!(wt_merged.join("target/big.bin").exists(), "recent task within 24h grace kept during scheduled pass");
        let kept_global: Vec<_> = std::fs::read_dir(&g_backups)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(kept_global.len(), 2);
        assert!(kept_global.contains(&"b3".to_string()));
        assert!(kept_global.contains(&"b4".to_string()));

        // Manual run (respect_grace=false) cleans merged/inherited target/ + node_modules/ + linked worktree
        let manual_res = svc.run_now("manual", false, false).await.unwrap();
        assert!(manual_res["freed_bytes"].as_u64().unwrap() >= 4096 + 2048 + 4096);
        assert!(!ws_done_merged.join("node_modules").exists());
        assert!(!ws_done_merged.join("baseline-build").exists());
        assert!(!ws_done_merged.join(".next").exists());
        assert!(!wt_merged.exists(), "merged linked worktree should be removed");
        assert!(!wt_parent.exists(), "stacked parent worktree inherited by feature/child should be cleaned");
        assert!(wt_child.join("target/c.bin").is_file(), "newest un-inherited feature/child must be preserved");
        // Preserves root .md and .png artifacts!
        assert!(ws_done_merged.join("report.md").is_file());
        assert!(ws_done_merged.join("shot.png").is_file());
        // Dirty, unmerged, and active workspaces are 100% untouched!
        assert!(wt_dirty.join("target/keep.bin").is_file());
        assert!(wt_dirty.join("uncommitted.rs").is_file());
        assert!(wt_unmerged.join("target/keep2.bin").is_file());
        assert!(wt_unmerged.join("feat.txt").is_file());
        assert!(ws_active.join("target/active.bin").is_file());
        assert_eq!(std::fs::read_dir(ws_active.join("backups")).unwrap().count(), 3);

        // When auto_prune_enabled is false and auto_archive_enabled is true, scheduled passes must NOT prune backups/caches
        // while still running auto-archive.
        std::fs::write(g_backups.join("b5"), vec![6u8; 1024]).unwrap();
        let mut split_settings = store.load_settings();
        split_settings.maintenance.auto_prune_enabled = false;
        split_settings.maintenance.auto_archive_enabled = true;
        store.save_settings(&split_settings).unwrap();

        let eight_days_later = Utc::now().timestamp_millis() + 8 * 86_400_000;
        let aged_res = svc.run_at_ms("scheduled", true, false, eight_days_later).await.unwrap();
        assert!(aged_res["cleaned_items"].as_array().unwrap().is_empty(), "auto_prune_enabled=false must skip pruning");
        assert_eq!(std::fs::read_dir(&g_backups).unwrap().count(), 3, "backups must remain unpruned when auto_prune_enabled=false");
        let archived_ids = aged_res["archived_task_ids"].as_array().unwrap();
        assert!(archived_ids.iter().any(|v| v == "T-done-merged"));
        assert!(!archived_ids.iter().any(|v| v == "T-active-running"));
        assert!(store.get_task("T-done-merged").unwrap().archived);
        assert!(!store.get_task("T-active-running").unwrap().archived);
        let orch_detail = store
            .engine_session_detail(haro_core::TrustTier::Owner, "antigravity:22222222-2222-4222-8222-222222222222")
            .unwrap();
        assert_ne!(orch_detail["archive_state"], "archived");

        // Audit logs & summary persisted
        let status = svc.status().await.unwrap();
        assert!(status["stats"]["total_freed_bytes"].as_u64().unwrap() > 0);
        assert!(!status["recent_logs"].as_array().unwrap().is_empty());

        // 目录大小缓存与冷数据清理联动：已失效事件会被安全裁剪且重复 status 调用命中缓存
        let old_ev_ts = Utc::now().timestamp_millis() - 45 * 86_400_000;
        {
            let conn = rusqlite::Connection::open(tmp.join("data/state.db")).unwrap();
            conn.execute(
                "INSERT INTO organization_events(request_id,event_type,object_kind,object_id,origin,state,payload_json,created_at,updated_at)
                 VALUES('maint-old-ev','task_assignment_updated','task','T-done-merged','dispatch','applied','{}',?1,?1)",
                rusqlite::params![old_ev_ts],
            )
            .unwrap();
        }
        let _ = svc.run_now("manual", false, false).await.unwrap();
        {
            let conn = rusqlite::Connection::open(tmp.join("data/state.db")).unwrap();
            let gone: bool = conn
                .query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM organization_events WHERE request_id='maint-old-ev')",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(gone, "manual governance pass must prune expired non-pending organization_events");
        }
        let status_cached = svc.status().await.unwrap();
        assert!(status_cached["disk_usage"]["tasks_root_bytes"].is_u64());

        // 预热冷目录缓存后，同一 worktree 内真实删除深层子缓存目录再删除 worktree，绝不重复计算 freed_bytes
        let nested_repo = tasks_root.join("T-nested-main/repo");
        std::fs::create_dir_all(&nested_repo).unwrap();
        git(&nested_repo, &["init", "-b", "master"]);
        git(&nested_repo, &["config", "user.email", "t@haro.local"]);
        git(&nested_repo, &["config", "user.name", "haro"]);
        std::fs::write(nested_repo.join(".gitignore"), "target/\n**/target/\n").unwrap();
        std::fs::write(nested_repo.join("README.md"), "ok\n").unwrap();
        git(&nested_repo, &["add", "."]);
        git(&nested_repo, &["commit", "-m", "init"]);

        let nested_wt = tasks_root.join("T-done-merged/worktrees/sub-wt");
        git(
            &nested_repo,
            &["worktree", "add", nested_wt.to_str().unwrap(), "-b", "feat/nested"],
        );
        // 合入 master 使 nested_wt 成为安全可清理的冗余 worktree
        git(&nested_wt, &["checkout", "-b", "feat/nested-merge"]);
        std::fs::write(nested_wt.join("done.txt"), "merged\n").unwrap();
        git(&nested_wt, &["add", "done.txt"]);
        git(&nested_wt, &["commit", "-m", "feat"]);
        git(&nested_repo, &["merge", "--no-ff", "feat/nested-merge", "-m", "merge"]);

        let deep_target = nested_wt.join("subpkg/target");
        std::fs::create_dir_all(&deep_target).unwrap();
        let deep_bytes = 256 * 1024usize;
        std::fs::write(deep_target.join("big.bin"), vec![7u8; deep_bytes]).unwrap();
        let st_warm = svc.status().await.unwrap();
        let preview_bytes = st_warm["disk_usage"]["reclaimable_bytes_est"].as_u64().unwrap();
        assert!(preview_bytes >= deep_bytes as u64);
        let prune_real = svc.run_now("manual", false, false).await.unwrap();
        let actual_bytes = prune_real["freed_bytes"].as_u64().unwrap();
        assert_eq!(
            actual_bytes, preview_bytes,
            "actual freed_bytes ({actual_bytes}) must match preview ({preview_bytes}) without double-counting nested caches"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
