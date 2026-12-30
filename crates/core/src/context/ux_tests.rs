use super::*;
use crate::{HarnessKind, Store};
use std::path::PathBuf;

struct Fixture {
    store: Store,
    root: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("haro-ux-{}", new_id()));
        std::fs::create_dir_all(&root).unwrap();
        Self {
            store: Store::open(&root.join("test.db")).unwrap(),
            root,
        }
    }
    fn plan(&self, query: &str, resumed: bool) -> ContextPlan {
        self.store
            .prepare_conversation_context(ContextInput {
                session_key: "owner",
                task_id: None,
                cwd: &self.root,
                data_dir: &self.root,
                engine: HarnessKind::ClaudeCode,
                system_prompt: "system",
                legacy_memory: "legacy",
                include_user_rules: true,
                query,
                has_engine_session: resumed,
            })
            .unwrap()
    }
    fn theme(&self, id: &str, name: &str) {
        self.store
            .conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO themes(theme_id,name,created_at,updated_at) VALUES(?1,?2,0,0)",
                rusqlite::params![id, name],
            )
            .unwrap();
    }
}

#[test]
fn owner_topic_switch_a_b_chat_and_ambiguity_never_share_memories() {
    let f = Fixture::new();
    let a = f.store.create_context_project("星野空间").unwrap();
    let b = f.store.create_context_project("沙海之间").unwrap();
    f.store
        .add_context_memory(&a.id, "星野空间缓存必须隔离")
        .unwrap();
    f.store
        .add_context_memory(&b.id, "沙海之间缓存使用独立目录")
        .unwrap();
    let first = f.plan("星野空间缓存", false);
    assert_eq!(first.project_id, Some(a.id.clone()));
    assert!(first.dynamic.contains("星野空间缓存必须隔离"));
    assert!(!first.dynamic.contains("沙海之间"));
    f.store.commit_context(&first).unwrap();
    let second = f.plan("沙海之间缓存", true);
    assert!(second.refresh);
    assert_eq!(second.project_id, Some(b.id));
    assert!(second.dynamic.contains("沙海之间缓存使用独立目录"));
    assert!(!second.apply("user", true).contains("星野空间"));
    f.store.commit_context(&second).unwrap();
    let chat = f.plan("你好，今天心情不错", true);
    assert!(chat.refresh);
    assert!(chat.project_id.is_none());
    assert_eq!(chat.decisions["memories"], serde_json::json!([]));
    assert!(!chat.prefix.contains("Project"));
    f.store.commit_context(&chat).unwrap();
    let both = f.plan("星野空间和沙海之间都要看看", true);
    assert!(both.project_id.is_none());
    assert!(both.dynamic.is_empty());
}

#[test]
fn routing_boundaries_aliases_and_epic_clues_are_conservative() {
    let f = Fixture::new();
    let p = f.store.create_context_project("Haro").unwrap();
    f.theme("theme-test-haro", "Haro 应用研发");
    f.store.conn.lock().unwrap().execute("INSERT INTO epics(epic_id,theme_id,title,created_at,updated_at) VALUES('epic-test','theme-test-haro','无感记忆交互',0,0)",[]).unwrap();
    assert_eq!(
        f.store
            .infer_context_project("修改 Haro 的记忆")
            .unwrap()
            .unwrap()
            .id,
        p.id
    );
    assert_eq!(
        f.store
            .infer_context_project("继续无感记忆交互")
            .unwrap()
            .unwrap()
            .id,
        p.id
    );
    assert!(
        f.store
            .infer_context_project("HaroX unrelated")
            .unwrap()
            .is_none()
    );
    assert!(
        f.store
            .infer_context_project("记忆今天很好")
            .unwrap()
            .is_none()
    );
    f.store.sync_context_themes().unwrap();
    assert_eq!(
        f.store
            .context_projects()
            .unwrap()
            .iter()
            .filter(|p| p.name.contains("Haro"))
            .count(),
        1
    );
}

#[test]
fn theme_only_project_is_reused_when_folder_is_added() {
    let f = Fixture::new();
    f.theme("theme-game", "沙海之间");
    let p = f
        .store
        .infer_context_project("沙海之间的美术")
        .unwrap()
        .unwrap();
    let repo = f.root.join("沙海之间");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let scope = f.store.resolve_context_project(&repo).unwrap();
    assert_eq!(scope.project.id, p.id);
    assert_eq!(
        f.store
            .infer_context_project("沙海之间")
            .unwrap()
            .unwrap()
            .id,
        p.id
    );
}

#[test]
fn user_rules_save_limits_cas_trust_and_external_change_detection() {
    let f = Fixture::new();
    f.store
        .save_user_rules(&f.root, "先说结论。", &hash_text(""))
        .unwrap();
    let plan = f.plan("你好", false);
    assert!(plan.prefix.contains("先说结论。"));
    assert!(!plan.prefix.contains("legacy"));
    f.store.commit_context(&plan).unwrap();
    assert!(
        f.store
            .save_user_rules(&f.root, "stale", &hash_text(""))
            .is_err()
    );
    assert!(
        f.store
            .save_user_rules(&f.root, &"中".repeat(683), &hash_text("先说结论。"))
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(f.root.join("USER_RULES.md")).unwrap(),
        "先说结论。"
    );
    std::fs::write(f.root.join("USER_RULES.md"), "external edit").unwrap();
    let changed = f.plan("你好", true);
    assert!(changed.refresh);
    assert!(!changed.prefix.contains("external edit"));
    assert_eq!(f.store.user_rules(&f.root).unwrap()["trusted"], false);
    let saved = f
        .store
        .save_user_rules(&f.root, "external edit", &hash_text("external edit"))
        .unwrap();
    assert_eq!(
        saved["trusted"], true,
        "unchanged text can be explicitly re-trusted after an external edit"
    );
}

#[test]
fn human_memory_crud_redacts_and_invalidates_old_context() {
    let f = Fixture::new();
    let p = f.store.create_context_project("Haro").unwrap();
    let m = f
        .store
        .add_context_memory(&p.id, "Haro api_key=private-abc")
        .unwrap();
    assert_eq!(m.status, "active");
    assert!(!m.body.contains("private-abc"));
    let first = f.plan("Haro", false);
    f.store.commit_context(&first).unwrap();
    f.store
        .edit_context_memory(&m.id, 1, Some("Haro revised cache"))
        .unwrap();
    assert!(f.store.edit_context_memory(&m.id, 1, None).is_err());
    assert!(f.plan("Haro", true).refresh);
    f.store.edit_context_memory(&m.id, 2, None).unwrap();
    assert!(
        f.store
            .retrieve_context_memories(&p.id, "Haro", &Default::default())
            .unwrap()
            .items
            .is_empty()
    );
}

#[test]
fn conversation_approval_uses_displayed_revision_and_disambiguates() {
    let f = Fixture::new();
    let p = f.store.create_context_project("Haro").unwrap();
    let proposal = |body: &str| {
        f.store
            .propose_memory(&MemoryProposal {
                project_id: p.id.clone(),
                repo_id: None,
                kind: "fact".into(),
                body: body.into(),
                tags: vec![],
                evidence_hash: None,
                supersedes_id: None,
                source_task_id: None,
            })
            .unwrap()
    };
    let a = proposal("first token=do-not-leak");
    let b = proposal("second");
    let card = f
        .store
        .offer_context_memories("owner", Some(&p.id), None)
        .unwrap();
    assert!(card.contains(&a.id[..8]));
    assert!(!card.contains("do-not-leak"));
    assert!(
        f.store
            .review_offered_memory_reply("another", "记住")
            .unwrap()
            .unwrap()
            .contains("没有找到")
    );
    assert!(
        f.store
            .review_offered_memory_reply("owner", "记住")
            .unwrap()
            .unwrap()
            .contains("多条")
    );
    assert!(
        f.store
            .review_offered_memory_reply("owner", "记住我喜欢简洁")
            .unwrap()
            .is_none()
    );
    f.store
        .review_offered_memory_reply("owner", &format!("记住 {}", &a.id[..8]))
        .unwrap();
    f.store
        .review_context_memory(&b.id, 1, false, None)
        .unwrap();
    assert!(
        f.store
            .review_offered_memory_reply("owner", "记住")
            .is_err()
    );
    assert_eq!(
        f.store
            .list_context_memories(&p.id, Some("active"))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn owner_review_tool_is_hidden_from_default_worker_schema() {
    let name = "haro_review_memory_candidate";
    assert!(!crate::mcp_schema::tools_schema().to_string().contains(name));
    assert!(
        crate::mcp_schema::tools_schema_for_owner(true)
            .to_string()
            .contains(name)
    );
    assert!(
        !crate::mcp_schema::tools_schema_for_owner(false)
            .to_string()
            .contains(name)
    );
    assert_eq!(
        crate::mcp_schema::endpoint_for("wecom_review_memory_candidate"),
        Some("/api/hub/review-memory-candidate")
    );
}

#[test]
fn unrelated_reply_invalidates_bare_approval_but_explicit_id_remains_reviewable() {
    let f = Fixture::new();
    let p = f.store.create_context_project("Haro").unwrap();
    let m = f
        .store
        .propose_memory(&MemoryProposal {
            project_id: p.id.clone(),
            repo_id: None,
            kind: "fact".into(),
            body: "Remember scoped facts".into(),
            tags: vec![],
            evidence_hash: None,
            supersedes_id: None,
            source_task_id: None,
        })
        .unwrap();
    f.store
        .offer_context_memories("owner", Some(&p.id), None)
        .unwrap();
    f.store.offer_context_memories("owner", None, None).unwrap();
    assert!(
        f.store
            .review_offered_memory_reply("owner", "记住")
            .unwrap()
            .unwrap()
            .contains("没有找到")
    );
    assert!(
        f.store
            .offer_context_memories("owner", Some(&p.id), None)
            .unwrap()
            .is_empty(),
        "do not nag about the same suggestion on every turn"
    );
    assert!(
        f.store
            .review_offered_memory_reply("owner", &format!("记住 {}", &m.id[..8]))
            .unwrap()
            .is_some()
    );
}

#[test]
fn v1_sessions_and_memories_survive_nullable_scope_migration() {
    let f = Fixture::new();
    let p = f.store.create_context_project("Haro").unwrap();
    f.store
        .add_context_memory(&p.id, "Haro original memory")
        .unwrap();
    let plan = f.plan("Haro", false);
    f.store.commit_context(&plan).unwrap();
    {
        let conn = f.store.conn.lock().unwrap();
        // Simulate the previous schema without touching any live application data.
        conn.execute_batch("DROP TABLE context_review_offers; DROP TABLE context_theme_projects; DELETE FROM context_schema_versions WHERE version=2; ALTER TABLE context_sessions RENAME TO temp_sessions; CREATE TABLE context_sessions(session_key TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES projects(id),rules_hash TEXT NOT NULL,manifest_json TEXT NOT NULL,frozen_prefix TEXT NOT NULL,injected_json TEXT NOT NULL DEFAULT '[]',turn_seq INTEGER NOT NULL DEFAULT 0); INSERT INTO context_sessions SELECT * FROM temp_sessions; DROP TABLE temp_sessions;").unwrap();
    }
    drop(f.store);
    let store = Store::open(&f.root.join("test.db")).unwrap();
    assert_eq!(
        store
            .list_context_memories(&p.id, Some("active"))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .context_ledger(Some("owner"), None, None, 10)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT project_id FROM context_sessions WHERE session_key='owner'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        p.id
    );
}
