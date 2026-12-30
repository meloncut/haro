pub mod archive_sync;
pub use archive_sync::ArchiveSyncService;
pub mod catalog_classifier;
pub mod evolution;
mod context;
#[cfg(test)]
mod context_tests;
pub mod maintenance;
pub use maintenance::SpaceGovernanceService;
pub mod orchestrator;
pub mod privacy;
pub mod worker_pool;

pub use catalog_classifier::{
    CatalogClassifier, CatalogClassifyRequest, HeuristicOnlyCatalogClassifier,
    LocalCliCatalogClassifier,
};
pub use evolution::{
    DistillOutput, DistillRequest, EvolutionEngine, HeuristicOnlyDistiller, LocalCliDistiller,
    RecordLessonOutcome, SkillDistiller,
};
pub use orchestrator::{
    collect_task_image_paths, derive_friendly_title, verify_owner_turn_lease,
    verify_session_turn_lease, Orchestrator, OwnerTurnLeases, SessionTurnLease, SessionTurnLeases,
};
pub use worker_pool::{
    BootRecoveryReport, ManualResumeOutcome, TaskCompletionInfo, WorkerPool,
};

pub(crate) fn resolve_antigravity_project_id(
    explicit_id: &str,
    candidate_workspaces: &[String],
    fallback_project_names: &[&str],
    projects_dir_override: Option<&std::path::Path>,
) -> Option<String> {
    let explicit = explicit_id.trim();
    if !explicit.is_empty() {
        return Some(explicit.to_string());
    }
    for raw_ws in candidate_workspaces {
        let trimmed = raw_ws.trim();
        if trimmed.is_empty() {
            continue;
        }
        let ws_path = std::path::Path::new(trimmed);
        let by_path = match projects_dir_override {
            Some(dir) => haro_harness::antigravity::resolve_project_id_for_path_in(dir, ws_path),
            None => haro_harness::antigravity::resolve_project_id_for_path(ws_path),
        };
        if by_path.is_some() {
            return by_path;
        }
    }
    match projects_dir_override {
        Some(dir) => haro_harness::antigravity::resolve_project_id_by_names_in(
            dir,
            fallback_project_names,
        ),
        None => haro_harness::antigravity::resolve_project_id_by_names(fallback_project_names),
    }
}

#[cfg(test)]
mod tests;
