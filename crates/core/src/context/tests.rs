use super::*;
use crate::{HarnessKind, Store};
use rusqlite::Connection;
use std::collections::HashSet;
use std::path::PathBuf;

struct Fixture {
    store: Store,
    root: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("haro-context-{}", new_id()));
        std::fs::create_dir_all(root.join("repo")).unwrap();
        Self {
            store: Store::open(&root.join("state.db")).unwrap(),
            root,
        }
    }
    fn project(&self) -> String {
        self.store
            .resolve_context_project(&self.root.join("repo"))
            .unwrap()
            .project
            .id
    }
    fn propose(&self, project: &str, body: &str, tags: &[&str]) -> MemoryItem {
        self.store
            .propose_memory(&MemoryProposal {
                project_id: project.into(),
                repo_id: None,
                kind: "fact".into(),
                body: body.into(),
                tags: tags.iter().map(|s| s.to_string()).collect(),
                evidence_hash: None,
                supersedes_id: None,
                source_task_id: None,
            })
            .unwrap()
    }
    fn active(&self, project: &str, body: &str, tags: &[&str]) -> String {
        let m = self.propose(project, body, tags);
        self.store
            .review_context_memory(&m.id, 1, true, None)
            .unwrap();
        m.id
    }
    fn plan(&self, resumed: bool) -> ContextPlan {
        self.store
            .prepare_context(ContextInput {
                session_key: "session",
                task_id: None,
                cwd: &self.root.join("repo"),
                data_dir: &self.root,
                engine: HarnessKind::ClaudeCode,
                system_prompt: "SYSTEM",
                legacy_memory: "LEGACY",
                include_user_rules: true,
                query: "src/cache.rs",
                has_engine_session: resumed,
            })
            .unwrap()
    }
}

#[test]
fn five_redlines_project_and_candidate_isolation() {
    let f = Fixture::new();
    let a = f.project();
    let b = f.store.create_context_project("B").unwrap().id;
    let aid = f.active(&a, "src/cache.rs cache contract", &["cache"]);
    f.active(&b, "src/cache.rs cache contract", &["cache"]);
    f.propose(&a, "src/cache.rs poisoned candidate", &["cache"]);
    let rejected = f.propose(&a, "src/cache.rs rejected", &["cache"]);
    f.store
        .review_context_memory(&rejected.id, 1, false, None)
        .unwrap();
    let got = f
        .store
        .retrieve_context_memories(&a, "src/cache.rs", &HashSet::new())
        .unwrap();
    assert_eq!(
        got.items.iter().map(|m| &m.id).collect::<Vec<_>>(),
        vec![&aid]
    );
    assert_eq!(got.decisions.len(), 1);
    assert!(
        f.store
            .retrieve_context_memories("nonexistent", "cache", &HashSet::new())
            .unwrap()
            .items
            .is_empty()
    );
}

#[test]
fn bilingual_gold_replay_15_queries() {
    let f = Fixture::new();
    let p = f.project();
    let cache = f.active(
        &p,
        "缓存失效规则见 src/cache.rs，invalidate_cache clears cached entries.",
        &["缓存失效", "invalidate_cache", "src/cache.rs"],
    );
    let error = f.active(
        &p,
        "E1042 indicates an expired session lease.",
        &["E1042", "会话过期"],
    );
    let gateway = f.active(
        &p,
        "Gateway streaming uses proxy_buffering off for SSE connections.",
        &["SSE", "网关流式"],
    );
    let db = f.active(
        &p,
        "数据库迁移必须保持旧数据，SQLite migrations preserve existing rows.",
        &["数据库迁移", "SQLite", "数据库"],
    );
    let cases = [
        ("src/cache.rs", Some(&cache)),
        ("invalidate_cache", Some(&cache)),
        ("缓存失效", Some(&cache)),
        ("请检查 E1042", Some(&error)),
        ("会话过期", Some(&error)),
        ("expired session lease", Some(&error)),
        ("SSE", Some(&gateway)),
        ("网关流式", Some(&gateway)),
        ("proxy_buffering", Some(&gateway)),
        ("数据库迁移", Some(&db)),
        ("必须保持旧数据", Some(&db)),
        ("数据库", Some(&db)),
        ("你好谢谢", None),
        ("继续", None),
        ("What is the weather tomorrow?", None),
    ];
    for (q, expected) in cases {
        let got = f
            .store
            .retrieve_context_memories(&p, q, &HashSet::new())
            .unwrap();
        assert_eq!(
            got.items.first().map(|m| &m.id),
            expected,
            "gold query: {q}; decisions={:?}",
            got.decisions
        );
        if expected.is_none() {
            assert!(got.items.is_empty());
        }
    }
}

#[test]
fn short_query_skips_fts_and_limits_deduplicate() {
    let f = Fixture::new();
    let p = f.project();
    let id = f.active(&p, "ID lookup uses deterministic keys", &["ID"]);
    assert_eq!(
        f.store
            .retrieve_context_memories(&p, "ID", &HashSet::new())
            .unwrap()
            .items
            .len(),
        1
    );
    assert!(
        f.store
            .retrieve_context_memories(&p, "I", &HashSet::new())
            .unwrap()
            .items
            .is_empty()
    );
    let dedup = HashSet::from([format!("{id}:2")]);
    assert!(
        f.store
            .retrieve_context_memories(&p, "ID", &dedup)
            .unwrap()
            .items
            .is_empty()
    );
    for i in 0..12 {
        f.active(&p, &format!("budget {i}"), &["budget"]);
    }
    let r = f
        .store
        .retrieve_context_memories(&p, "budget", &HashSet::new())
        .unwrap();
    assert!(r.items.len() <= 8 && r.total_tokens <= 1200);
    assert!(
        r.decisions
            .iter()
            .any(|d| d.reason == "item_limit" || d.reason == "token_budget")
    );
}

#[test]
fn rule_changes_refresh_retrust_and_native_reads_do_not_duplicate() {
    let f = Fixture::new();
    std::fs::write(f.root.join("USER_RULES.md"), "USER ONE").unwrap();
    std::fs::write(f.root.join("repo/AGENTS.md"), "AGENT ONE").unwrap();
    let p = f.plan(false);
    assert!(!p.prefix.contains("AGENT ONE"));
    assert!(!p.prefix.contains("LEGACY"));
    f.store.commit_context(&p).unwrap();
    let rules = f
        .store
        .inspect_context_rules(&f.root, &f.root.join("repo"), HarnessKind::ClaudeCode, true)
        .unwrap();
    for r in &rules {
        f.store
            .trust_context_rule(&f.root, &f.root.join("repo"), &r.path, &r.sha256)
            .unwrap();
    }
    let p = f.plan(true);
    assert!(p.refresh);
    assert!(p.prefix.contains("AGENT ONE"));
    assert!(p.prefix.find("SYSTEM") < p.prefix.find("USER ONE"));
    assert!(p.prefix.find("USER ONE") < p.prefix.find("[Project"));
    f.store.commit_context(&p).unwrap();
    assert!(!f.plan(true).refresh);
    std::fs::write(f.root.join("USER_RULES.md"), "USER TWO").unwrap();
    let p = f.plan(true);
    assert!(p.refresh);
    assert!(!p.prefix.contains("USER ONE"));
    assert!(!p.prefix.contains("USER TWO"));
    f.store.commit_context(&p).unwrap();
    std::fs::write(f.root.join("repo/AGENTS.md"), "AGENT TWO").unwrap();
    let p = f.plan(true);
    assert!(p.refresh);
    assert!(!p.prefix.contains("AGENT ONE"));
    assert!(
        f.store
            .trust_context_rule(
                &f.root,
                &f.root.join("repo"),
                &rules[1].path,
                &rules[1].sha256
            )
            .is_err()
    );
    let rules = f
        .store
        .inspect_context_rules(&f.root, &f.root.join("repo"), HarnessKind::Codex, true)
        .unwrap();
    for r in &rules {
        f.store
            .trust_context_rule(&f.root, &f.root.join("repo"), &r.path, &r.sha256)
            .unwrap();
    }
    let native = f
        .store
        .prepare_context(ContextInput {
            session_key: "native",
            task_id: None,
            cwd: &f.root.join("repo"),
            data_dir: &f.root,
            engine: HarnessKind::Codex,
            system_prompt: "SYSTEM",
            legacy_memory: "",
            include_user_rules: true,
            query: "",
            has_engine_session: false,
        })
        .unwrap();
    assert!(!native.prefix.contains("AGENT TWO"));
    assert!(
        native
            .decisions
            .to_string()
            .contains("native_read_audited_no_body_injected")
    );
}

#[test]
fn incremental_subdirectory_rules_and_revocation() {
    let f = Fixture::new();
    let p = f.plan(false);
    f.store.commit_context(&p).unwrap();
    std::fs::create_dir_all(f.root.join("repo/sub")).unwrap();
    std::fs::write(f.root.join("repo/sub/AGENTS.md"), "SUB RULE").unwrap();
    let rules = f
        .store
        .inspect_context_rules(
            &f.root,
            &f.root.join("repo/sub"),
            HarnessKind::ClaudeCode,
            true,
        )
        .unwrap();
    f.store
        .trust_context_rule(
            &f.root,
            &f.root.join("repo/sub"),
            &rules[0].path,
            &rules[0].sha256,
        )
        .unwrap();
    let p = f
        .store
        .prepare_context(ContextInput {
            session_key: "session",
            task_id: None,
            cwd: &f.root.join("repo/sub"),
            data_dir: &f.root,
            engine: HarnessKind::ClaudeCode,
            system_prompt: "SYSTEM",
            legacy_memory: "LEGACY",
            include_user_rules: true,
            query: "",
            has_engine_session: true,
        })
        .unwrap();
    assert!(!p.refresh);
    assert!(p.incremental_rules.contains("SUB RULE"));
    f.store.commit_context(&p).unwrap();
    f.store.revoke_context_rule(&rules[0].path).unwrap();
    let p = f.plan(true);
    assert!(p.refresh);
}

#[test]
fn secrets_redacted_before_storage_and_indexing() {
    let f = Fixture::new();
    let p = f.project();
    let secret = "sk-examplevalue ghp_examplevalue Bearer accessvalue api_key=somevalue token:othervalue secret='privatevalue' -----BEGIN PRIVATE KEY-----\nverysecret\n-----END PRIVATE KEY-----";
    let m = f.propose(&p, secret, &["sk-tagvalue"]);
    for raw in [
        "examplevalue",
        "accessvalue",
        "somevalue",
        "othervalue",
        "privatevalue",
        "verysecret",
        "tagvalue",
    ] {
        assert!(!m.body.contains(raw));
        assert!(!m.tags_json.contains(raw));
    }
    let cleaned = redact_json(
        &serde_json::json!({"token":"hidden", "nested":{"API_KEY":"hidden"}, "notes":"Bearer another"}),
    );
    assert!(!cleaned.to_string().contains("hidden"));
    assert!(!cleaned.to_string().contains("another"));
    let conn = f.store.conn.lock().unwrap();
    let hits: i64 = conn
        .query_row(
            "SELECT count(*) FROM memory_fts WHERE memory_fts MATCH 'examplevalue'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(hits, 0);
}

#[test]
fn migration_is_atomic_sequential_and_future_versions_fail() {
    let mut c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE tasks(task_id TEXT PRIMARY KEY,title TEXT); INSERT INTO tasks VALUES('old','preserve');").unwrap();
    migrate(&mut c).unwrap();
    migrate(&mut c).unwrap();
    let row: (String, i64, String) = c
        .query_row(
            "SELECT title,rev,checkpoint_json FROM tasks WHERE task_id='old'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(row, ("preserve".into(), 1, "{}".into()));
    c.execute("INSERT INTO context_schema_versions VALUES(999,0)", [])
        .unwrap();
    assert!(check_schema_version(&c).is_err());
    let mut bad = Connection::open_in_memory().unwrap();
    bad.execute_batch("CREATE TABLE tasks(task_id TEXT); CREATE TABLE memory_items(id TEXT);")
        .unwrap();
    assert!(migrate(&mut bad).is_err());
    let exists: bool = bad
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='projects')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!exists);
}

#[test]
fn review_revision_and_transactional_supersession() {
    let f = Fixture::new();
    let p = f.project();
    let old = f.active(&p, "old cache", &["cache"]);
    let mut proposal = MemoryProposal {
        project_id: p.clone(),
        repo_id: None,
        kind: "decision".into(),
        body: "new cache".into(),
        tags: vec!["cache".into()],
        evidence_hash: None,
        supersedes_id: Some(old.clone()),
        source_task_id: None,
    };
    let candidate = f.store.propose_memory(&proposal).unwrap();
    assert!(
        f.store
            .review_context_memory(&candidate.id, 1, true, Some(1))
            .is_err()
    );
    assert_eq!(
        f.store.list_context_memories(&p, Some("active")).unwrap()[0].id,
        old
    );
    f.store
        .review_context_memory(&candidate.id, 1, true, Some(2))
        .unwrap();
    assert!(
        f.store
            .review_context_memory(&candidate.id, 1, true, Some(2))
            .is_err()
    );
    assert_eq!(
        f.store.list_context_memories(&p, Some("active")).unwrap()[0].id,
        candidate.id
    );
    proposal.project_id = f.store.create_context_project("other").unwrap().id;
    assert!(f.store.propose_memory(&proposal).is_err());
}

#[test]
fn ledger_append_only_and_project_auto_assignment() {
    let f = Fixture::new();
    let p = f.project();
    std::fs::create_dir_all(f.root.join("repo/sub")).unwrap();
    assert_eq!(
        p,
        f.store
            .resolve_context_project(&f.root.join("repo/sub"))
            .unwrap()
            .project
            .id
    );
    std::fs::create_dir_all(f.root.join("repo-sibling")).unwrap();
    assert_ne!(
        p,
        f.store
            .resolve_context_project(&f.root.join("repo-sibling"))
            .unwrap()
            .project
            .id
    );
    let plan = f.plan(false);
    f.store.commit_context(&plan).unwrap();
    assert!(f.store.commit_context(&plan).is_err());
    let conn = f.store.conn.lock().unwrap();
    assert!(conn.execute("DELETE FROM context_ledger", []).is_err());
    assert!(
        conn.execute("UPDATE context_ledger SET total_tokens=0", [])
            .is_err()
    );
}

#[test]
fn recreated_engine_session_reinjects_memory_and_updates_ledger() {
    let f = Fixture::new();
    let p = f.project();
    f.active(&p, "src/cache.rs stores cache", &["src/cache.rs"]);
    let first = f.plan(false);
    f.store.commit_context(&first).unwrap();
    let resumed = f.plan(true);
    assert!(!resumed.apply("continue", true).contains("stores cache"));
    assert!(
        resumed
            .apply("full bootstrap", false)
            .contains("stores cache")
    );
    let fresh = resumed.for_new_session();
    f.store.commit_context(&fresh).unwrap();
    let rows = f
        .store
        .context_ledger(Some("session"), None, None, 10)
        .unwrap();
    let d: serde_json::Value = serde_json::from_str(&rows[0].decisions_json).unwrap();
    assert_eq!(d["engine_session_recreated"], true);
    assert_eq!(d["memory_items"].as_array().unwrap().len(), 1);
}

#[test]
fn replacing_injected_memory_invalidates_old_context() {
    let f = Fixture::new();
    let p = f.project();
    let old = f.active(&p, "src/cache.rs old contract", &["src/cache.rs"]);
    f.store.commit_context(&f.plan(false)).unwrap();
    let m = f
        .store
        .propose_memory(&MemoryProposal {
            project_id: p,
            repo_id: None,
            kind: "contract".into(),
            body: "src/cache.rs new contract".into(),
            tags: vec!["src/cache.rs".into()],
            evidence_hash: None,
            supersedes_id: Some(old),
            source_task_id: None,
        })
        .unwrap();
    f.store
        .review_context_memory(&m.id, 1, true, Some(2))
        .unwrap();
    let p = f.plan(true);
    assert!(p.refresh);
    assert!(p.apply("task", true).contains("new contract"));
    assert!(!p.apply("task", true).contains("old contract"));
}

#[test]
fn user_rules_size_limit_is_bytes_and_missing_rules_fall_back() {
    let f = Fixture::new();
    assert!(f.plan(false).prefix.contains("LEGACY"));
    std::fs::write(f.root.join("USER_RULES.md"), "界".repeat(683)).unwrap();
    assert!(
        f.store
            .inspect_context_rules(&f.root, &f.root.join("repo"), HarnessKind::Codex, true)
            .unwrap_err()
            .to_string()
            .contains("2048")
    );
}
