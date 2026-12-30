use crate::context::prepare_turn;
use haro_core::{HarnessKind, MemoryStore, Store, TrustTier, context::MemoryProposal};
use haro_harness::{TurnRequest, TurnRole};
use std::collections::HashSet;

#[test]
fn actual_harness_boundary_injects_checkpoints_deduplicates_and_refreshes() {
    let root = std::env::temp_dir().join(format!("haro-boundary-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("repo")).unwrap();
    let store = Store::open(&root.join("state.db")).unwrap();
    let memory = MemoryStore::new(root.join("MEMORY.md"), root.join("skills"));
    let scope = store.resolve_context_project(&root.join("repo")).unwrap();
    store
        .create_task(
            "task",
            "context boundary",
            "src/cache.rs",
            "owner_only",
            HarnessKind::Codex,
            &root.join("repo").to_string_lossy(),
            "dm:owner",
            "done",
            "",
        )
        .unwrap();
    store
        .bind_task_context_project("task", &scope.project.id)
        .unwrap();
    let rev = store.task_context("task").unwrap().rev;
    store
        .save_task_checkpoint(
            "task",
            rev,
            &serde_json::json!({"step":"check migrations","token":"never-persist"}),
        )
        .unwrap();
    let item = store
        .propose_memory(&MemoryProposal {
            project_id: scope.project.id.clone(),
            repo_id: None,
            kind: "fact".into(),
            body: "src/cache.rs invalidates cache".into(),
            tags: vec!["src/cache.rs".into()],
            evidence_hash: None,
            supersedes_id: None,
            source_task_id: Some("task".into()),
        })
        .unwrap();
    store
        .review_context_memory(&item.id, 1, true, None)
        .unwrap();
    let req = || TurnRequest {
        execution_mode: None,
        existing_session_id: None,
        title: "task".into(),
        prompt: "current task".into(),
        new_session_prompt: Some("full bootstrap".into()),
        role: TurnRole::Worker,
        workspace_path: root.join("repo"),
        model: None,
        reasoning_effort: None,
        project_id: None,
        default_project: None,
        tags: vec![],
        readonly_sandbox: false,
        turn_token: None,
        hard_timeout_sec: None,
        idle_timeout_sec: None,
    };
    let mut first = req();
    let plan = prepare_turn(
        &store,
        &memory,
        &mut first,
        "worker:task",
        Some("task"),
        "src/cache.rs",
        TrustTier::Owner,
        HarnessKind::Codex,
    )
    .unwrap()
    .unwrap();
    assert!(first.prompt.contains("invalidates cache"));
    assert!(first.prompt.contains("check migrations"));
    assert!(!first.prompt.contains("never-persist"));
    store.commit_context(&plan).unwrap();
    let mut resumed = req();
    resumed.existing_session_id = Some("codex:previous".into());
    let plan = prepare_turn(
        &store,
        &memory,
        &mut resumed,
        "worker:task",
        Some("task"),
        "src/cache.rs",
        TrustTier::Owner,
        HarnessKind::Codex,
    )
    .unwrap()
    .unwrap();
    assert!(!resumed.prompt.contains("invalidates cache"));
    assert!(resumed.prompt.contains("check migrations"));
    assert!(!plan.refresh);
    store.commit_context(&plan).unwrap();
    std::fs::write(root.join("USER_RULES.md"), "human changed rules").unwrap();
    let mut resumed = req();
    resumed.existing_session_id = Some("codex:previous".into());
    let plan = prepare_turn(
        &store,
        &memory,
        &mut resumed,
        "worker:task",
        Some("task"),
        "src/cache.rs",
        TrustTier::Owner,
        HarnessKind::Codex,
    )
    .unwrap()
    .unwrap();
    // An unreviewed rule file changes nothing that is injected, so the session continues.
    assert!(!plan.refresh);
    assert!(!resumed.prompt.contains("human changed rules"));
    store.commit_context(&plan).unwrap();
    store
        .save_user_rules(
            &root,
            "human changed rules",
            &haro_core::context::hash_text("human changed rules"),
        )
        .unwrap();
    let mut resumed = req();
    resumed.existing_session_id = Some("codex:previous".into());
    let plan = prepare_turn(
        &store,
        &memory,
        &mut resumed,
        "worker:task",
        Some("task"),
        "src/cache.rs",
        TrustTier::Owner,
        HarnessKind::Codex,
    )
    .unwrap()
    .unwrap();
    assert!(plan.refresh, "trusting a hard rule rebuilds the engine context");
    assert!(resumed.existing_session_id.is_none());
    assert!(resumed.prompt.contains("full bootstrap"));
    assert!(resumed.prompt.contains("human changed rules"));
    let mut outsider = req();
    assert!(
        prepare_turn(
            &store,
            &memory,
            &mut outsider,
            "external",
            None,
            "src/cache.rs",
            TrustTier::External,
            HarnessKind::Codex
        )
        .unwrap()
        .is_none()
    );
    assert_eq!(outsider.prompt, "current task");
    assert_eq!(
        store
            .retrieve_context_memories(&scope.project.id, "src/cache.rs", &HashSet::new())
            .unwrap()
            .items
            .len(),
        1
    );
}
