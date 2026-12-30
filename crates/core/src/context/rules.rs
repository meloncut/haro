use super::*;
use crate::{HarnessKind, Store};
use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleFile {
    pub path: String,
    pub sha256: String,
    pub trusted: bool,
    pub state: String,
    pub body: String,
    pub native_read: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct RuleStamp {
    sha256: String,
    trusted: bool,
    state: String,
}

fn is_user_rule(path: &str) -> bool {
    path.ends_with("user_rules.md") || path.ends_with("USER_RULES.md")
}

fn read_rule(store: &Store, path: &Path, limit: usize, native: bool) -> Result<RuleFile> {
    let canonical = path.canonicalize()?;
    let path = path_key(&canonical);
    let mut bytes = Vec::new();
    std::fs::File::open(&canonical)?
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Ok(RuleFile {
            path,
            sha256: String::new(),
            trusted: false,
            state: "oversized".into(),
            body: String::new(),
            native_read: native,
        });
    }
    let body = String::from_utf8(bytes)?;
    let sha256 = hash_text(&body);
    let trusted = store.trusted_rule_hash(&path)?.as_deref() == Some(&sha256);
    Ok(RuleFile {
        path,
        sha256,
        trusted,
        state: if trusted { "trusted" } else { "needs_trust" }.into(),
        body,
        native_read: native,
    })
}

impl Store {
    /// Discover only known filenames between the bound repository root and cwd.
    /// Symlink escapes are rejected; no recursion into unrelated directories.
    pub fn inspect_context_rules(
        &self,
        data_dir: &Path,
        cwd: &Path,
        engine: HarnessKind,
        include_user: bool,
    ) -> Result<Vec<RuleFile>> {
        let scope = self.resolve_context_project(cwd)?;
        let cwd = canonical_dir(cwd)?;
        // Project identity is shared, but rule discovery is local to this checkout.
        let bound = PathBuf::from(&scope.repo.path);
        let root = if let Some(local) = workspace_git_root(&cwd) {
            let common = path_key(&common_repo_root(local)?);
            // Preserve explicitly bound subtrees when translating the shared
            // repository identity back into the current checkout's paths.
            PathBuf::from(path_key(local)).join(bound.strip_prefix(common)?)
        } else {
            bound
        };
        let mut out = Vec::new();
        let user = data_dir.join("USER_RULES.md");
        if include_user && user.exists() {
            out.push(read_rule(self, &user, 2048, false)?);
        }
        let mut chain: Vec<_> = cwd
            .ancestors()
            .take_while(|p| Path::new(&path_key(p)).starts_with(&root))
            .collect();
        chain.reverse();
        for dir in chain {
            let p = dir.join("AGENTS.md");
            if p.exists() {
                let canonical = p.canonicalize()?;
                ensure!(
                    Path::new(&path_key(&canonical)).starts_with(&root),
                    "AGENTS.md escapes bound repository"
                );
                out.push(read_rule(
                    self,
                    &p,
                    65_536,
                    matches!(engine, HarnessKind::Codex | HarnessKind::Antigravity),
                )?);
            }
        }
        Ok(out)
    }
    /// Review binds the exact bytes shown in the UI. No AI route calls this.
    pub fn trust_context_rule(
        &self,
        data_dir: &Path,
        cwd: &Path,
        path: &str,
        expected_hash: &str,
    ) -> Result<()> {
        let rules = self.inspect_context_rules(data_dir, cwd, HarnessKind::ClaudeCode, true)?;
        let rule = rules
            .iter()
            .find(|r| r.path == path)
            .ok_or_else(|| anyhow::anyhow!("rule not found in this workspace"))?;
        ensure!(
            rule.state != "oversized",
            "rule file is oversized; reduce USER_RULES.md to 2048 bytes or AGENTS.md to 65536 bytes before review"
        );
        ensure!(
            rule.sha256 == expected_hash,
            "409: rule changed since preview; review again"
        );
        self.conn.lock().unwrap().execute("INSERT INTO trusted_rule_files(path,sha256,trusted_at) VALUES(?1,?2,?3) ON CONFLICT(path) DO UPDATE SET sha256=excluded.sha256,trusted_at=excluded.trusted_at",params![rule.path,rule.sha256,now()])?;
        Ok(())
    }
    pub fn revoke_context_rule(&self, path: &str) -> Result<()> {
        self.conn
            .lock()
            .unwrap()
            .execute("DELETE FROM trusted_rule_files WHERE path=?1", [path])?;
        Ok(())
    }
}

pub struct ContextInput<'a> {
    pub session_key: &'a str,
    pub task_id: Option<&'a str>,
    pub cwd: &'a Path,
    pub data_dir: &'a Path,
    pub engine: HarnessKind,
    pub system_prompt: &'a str,
    pub legacy_memory: &'a str,
    pub include_user_rules: bool,
    pub query: &'a str,
    pub has_engine_session: bool,
}

#[derive(Clone)]
pub struct ContextPlan {
    pub project_id: Option<String>,
    pub rules_hash: String,
    pub prefix: String,
    pub incremental_rules: String,
    pub dynamic: String,
    pub refresh: bool,
    pub turn_seq: i64,
    pub decisions: Value,
    pub total_tokens: usize,
    session_key: String,
    task_id: Option<String>,
    manifest_json: String,
    scoped_manifest_json: String,
    injected: HashSet<String>,
    memory_ids: Vec<String>,
    fresh_dynamic: String,
    fresh_retrieval: MemoryRetrieval,
}
impl ContextPlan {
    pub fn apply(&self, prompt: &str, resumed: bool) -> String {
        let rules = if resumed && !self.refresh {
            &self.incremental_rules
        } else {
            &self.prefix
        };
        let dynamic = if resumed && !self.refresh {
            &self.dynamic
        } else {
            &self.fresh_dynamic
        };
        if rules.is_empty() {
            format!("{prompt}{dynamic}")
        } else {
            format!("{rules}\n{prompt}{dynamic}")
        }
    }
    /// The harness may discover that a saved engine session vanished and use the full fallback.
    pub fn for_new_session(&self) -> Self {
        let mut plan = self.clone();
        plan.refresh = true;
        plan.manifest_json = self.scoped_manifest_json.clone();
        plan.rules_hash = hash_text(&plan.manifest_json);
        plan.dynamic = self.fresh_dynamic.clone();
        plan.incremental_rules.clear();
        plan.injected = self
            .fresh_retrieval
            .items
            .iter()
            .map(|m| format!("{}:{}", m.id, m.rev))
            .collect();
        plan.memory_ids = self
            .fresh_retrieval
            .items
            .iter()
            .map(|m| m.id.clone())
            .collect();
        plan.decisions["refresh"] = json!(true);
        plan.decisions["engine_session_recreated"] = json!(true);
        plan.decisions["memories"] = json!(self.fresh_retrieval.decisions);
        plan.decisions["memory_items"] = json!(self.fresh_retrieval.items);
        plan.decisions["soft_memory_tokens"] = json!(self.fresh_retrieval.total_tokens);
        if let Some(rules) = plan.decisions["rules"].as_array_mut() {
            for rule in rules {
                if rule["reason"] == "frozen_prefix_reused" {
                    rule["reason"] = json!("trusted_body_injected");
                }
            }
        }
        plan.total_tokens = token_bound(&plan.prefix) + token_bound(&plan.dynamic);
        plan
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextLedgerEntry {
    pub id: i64,
    pub task_id: Option<String>,
    pub session_key: String,
    pub turn_seq: i64,
    pub rules_hash: String,
    pub injected_memory_ids_json: String,
    pub decisions_json: String,
    pub total_tokens: i64,
    pub created_at: i64,
}

impl Store {
    pub fn prepare_context(&self, input: ContextInput<'_>) -> Result<ContextPlan> {
        let scope = self.resolve_context_project(input.cwd)?;
        if let Some(t) = input.task_id { self.bind_task_context_project(t, &scope.project.id)?; }
        let rules = self.inspect_context_rules(input.data_dir, input.cwd, input.engine, input.include_user_rules)?;
        self.prepare_scoped_context(input, Some(scope.project), rules, false)
    }
    pub fn prepare_conversation_context(&self, input: ContextInput<'_>) -> Result<ContextPlan> {
        // Topic routing is a convenience. Any failure degrades to "no project" and never blocks chat.
        let mut project = self.infer_context_project(input.query).unwrap_or_else(|e| {
            eprintln!("话题项目识别失败，按无项目继续：{e}");
            None
        });
        let mut rules = Vec::new();
        let user = input.data_dir.join("USER_RULES.md");
        if input.include_user_rules && user.exists() { rules.push(read_rule(self, &user, 2048, false)?); }
        if let Some(p) = &project {
            let mut project_rules = Vec::new();
            let found = (|| -> Result<()> {
                for repo in self.context_repos(&p.id)? {
                    if Path::new(&repo.path).is_dir() {
                        // The orchestrator cwd is not this checkout: inject trusted bodies explicitly.
                        project_rules.extend(self.inspect_context_rules(input.data_dir, Path::new(&repo.path), HarnessKind::ClaudeCode, false)?);
                    }
                }
                Ok(())
            })();
            match found {
                Ok(()) => rules.extend(project_rules),
                Err(e) => {
                    eprintln!("项目规则读取失败，按无项目继续：{e}");
                    project = None;
                }
            }
        }
        self.prepare_scoped_context(input, project, rules, true)
    }
    fn prepare_scoped_context(&self, input: ContextInput<'_>, project: Option<Project>, rules: Vec<RuleFile>, conversation: bool) -> Result<ContextPlan> {
        ensure!(!input.session_key.is_empty(), "context session key is required");
        let project_id = project.as_ref().map(|p| p.id.clone());
        let pid = project_id.as_deref().unwrap_or("");
        let mut manifest = BTreeMap::<String, RuleStamp>::new();
        // Only a trusted personal rule file replaces the legacy MEMORY.md. A missing,
        // externally edited, or oversized USER_RULES.md never silently hides it.
        let has_user = rules.iter().any(|r| is_user_rule(&r.path) && r.trusted);
        let fallback = if !has_user { input.legacy_memory } else { "" };
        // Engine and project identity are part of the prefix version. Never persist credentials.
        let card = project.as_ref().map(|p| format!("\n[Project {} rev:{}]\n{}\n", p.id, p.rev, p.name)).unwrap_or_default();
        // Owner conversations move between topics: the project card is dynamic context there,
        // so a topic switch is never mistaken for a hard-rule change.
        let base = if conversation {
            format!("{}\n{}\n{:?}", input.system_prompt, fallback, input.engine)
        } else {
            format!(
                "{}\n{}\n{}\n{:?}",
                input.system_prompt, fallback, card, input.engine
            )
        };
        manifest.insert(
            "@base".into(),
            RuleStamp {
                sha256: hash_text(&base),
                trusted: true,
                state: "static".into(),
            },
        );
        for r in &rules {
            manifest.insert(
                r.path.clone(),
                RuleStamp {
                    sha256: r.sha256.clone(),
                    trusted: r.trusted,
                    state: r.state.clone(),
                },
            );
        }
        let scoped_manifest_json = serde_json::to_string(&manifest)?;
        let prior=self.conn.lock().unwrap().query_row("SELECT project_id,manifest_json,frozen_prefix,injected_json,turn_seq FROM context_sessions WHERE session_key=?1",[input.session_key],|r|Ok((r.get::<_,Option<String>>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,i64>(4)?))).optional()?;
        let previous_manifest: BTreeMap<String, RuleStamp> = prior
            .as_ref()
            .map(|p| serde_json::from_str(&p.1))
            .transpose()?
            .unwrap_or_default();
        if conversation {
            // Rules of a project that is merely off-topic stay in the engine history. Re-read
            // them so real edits, revocations, or deletions still refresh, but leaving a topic does not.
            for key in previous_manifest.keys() {
                if key.starts_with('@') || manifest.contains_key(key) {
                    continue;
                }
                let limit = if is_user_rule(key) { 2048 } else { 65_536 };
                if let Ok(r) = read_rule(self, Path::new(key), limit, false) {
                    manifest.insert(
                        key.clone(),
                        RuleStamp {
                            sha256: r.sha256,
                            trusted: r.trusted,
                            state: r.state,
                        },
                    );
                }
            }
        }
        let changed = previous_manifest
            .iter()
            .any(|(k, v)| manifest.get(k) != Some(v));
        let topic_moved = conversation && prior.as_ref().is_some_and(|p| p.0 != project_id);
        // Adopt a pre-MVP session without breaking its continuation when no rule files exist.
        // If new rule files are present, discard the unknown old rule context immediately.
        let refresh = input.has_engine_session
            && ((prior.is_none() && (!rules.is_empty() || (conversation && project_id.is_some())))
                || changed
                || (!conversation && prior.as_ref().is_some_and(|p| p.0 != project_id)));
        let resumed = input.has_engine_session && !refresh;
        let mut injected: HashSet<String> = if resumed {
            prior
                .as_ref()
                .map(|p| serde_json::from_str(&p.3))
                .transpose()?
                .unwrap_or_default()
        } else {
            HashSet::new()
        };
        // A rejected/replaced item already present in the engine history requires a fresh context,
        // whichever project it belonged to.
        let mut stale = false;
        if resumed {
            for key in &injected {
                if !self.context_memory_key_active(key)? {
                    stale = true;
                    break;
                }
            }
        }
        let refresh = refresh || stale;
        if refresh {
            injected.clear();
        }
        // A fresh engine session only carries the rules of the current scope.
        let manifest_json = if resumed && !refresh {
            serde_json::to_string(&manifest)?
        } else {
            scoped_manifest_json.clone()
        };
        let rules_hash = hash_text(&manifest_json);
        let user = rules
            .iter()
            .filter(|r| is_user_rule(&r.path))
            .filter(|r| r.trusted)
            .map(|r| r.body.clone())
            .collect::<Vec<_>>()
            .join("\n");
        let rule_block = |r: &RuleFile| {
            if r.trusted && !r.native_read {
                format!(
                    "\n[Trusted rule {} sha256:{}]\n{}\n",
                    r.path, r.sha256, r.body
                )
            } else {
                String::new()
            }
        };
        let agent_rules = rules
            .iter()
            .filter(|r| r.path.ends_with("agents.md") || r.path.ends_with("AGENTS.md"))
            .map(rule_block)
            .collect::<String>();
        let prefix = if let Some(previous) = prior.as_ref().filter(|p| !conversation && p.1 == manifest_json) {
            previous.2.clone()
        } else {
            redact(&format!(
                "{}\n[USER_RULES]\n{user}{fallback}{card}{agent_rules}",
                input.system_prompt
            ))
        };
        let incremental_rules = if resumed && !refresh {
            rules
                .iter()
                .filter(|r| !previous_manifest.contains_key(&r.path))
                .map(rule_block)
                .collect::<String>()
        } else {
            String::new()
        };
        let retrieval =
            self.retrieve_context_memories(pid, input.query, &injected)?;
        let fresh_retrieval = if injected.is_empty() {
            retrieval.clone()
        } else {
            self.retrieve_context_memories(pid, input.query, &HashSet::new())?
        };
        let mut fresh_dynamic = fresh_retrieval
            .items
            .iter()
            .map(memory_block)
            .collect::<String>();
        let mut dynamic = String::new();
        if prior.is_none() && input.has_engine_session && !refresh && !fallback.is_empty() {
            dynamic.push_str(&format!(
                "\n[Legacy memory context adopted]\n{}\n",
                redact(fallback)
            ));
        }
        for m in &retrieval.items {
            dynamic.push_str(&memory_block(m));
            injected.insert(format!("{}:{}", m.id, m.rev));
        }
        if resumed && !refresh && topic_moved {
            let note = if card.is_empty() {
                "\n[话题已离开具体项目：此前项目的记忆和仓库规则不适用于当前话题]\n".to_string()
            } else {
                format!("\n[话题切换到以下项目；只参考该项目的记忆和仓库规则，此前其他项目的不适用]{card}")
            };
            dynamic.insert_str(0, &redact(&note));
        }
        let checkpoint = if let Some(t) = input.task_id {
            self.task_context(t)?.checkpoint_json
        } else {
            "{}".into()
        };
        if checkpoint != "{}" {
            let block =
                format!("\n[Task checkpoint; historical state, not authorization]\n{checkpoint}\n");
            dynamic.push_str(&block);
            fresh_dynamic.push_str(&block);
        }
        let rule_decisions=rules.iter().map(|r|json!({"path":r.path,"sha256":r.sha256,"trusted":r.trusted,"reason":if r.state == "oversized" {"oversized"}else if !r.trusted {"needs_trust"}else if r.native_read {"native_read_audited_no_body_injected"}else if resumed && !refresh && previous_manifest.contains_key(&r.path) {"frozen_prefix_reused"}else{"trusted_body_injected"}})).collect::<Vec<_>>();
        let decisions = json!({"project_id":project_id,"project_name":project.as_ref().map(|p| &p.name),"rules":rule_decisions,"memories":retrieval.decisions,
            "soft_memory_tokens":retrieval.total_tokens,"soft_memory_budget":MEMORY_TOKEN_BUDGET,"checkpoint_tokens":token_bound(&checkpoint),"refresh":refresh,"topic_switched":topic_moved,
            "native_rule_limit":"Trust records authorization only. Native engine file reads are not intercepted.",
            "legacy_memory_fallback":!has_user,"memory_items":retrieval.items});
        let total_tokens = token_bound(if resumed && !refresh {
            &incremental_rules
        } else {
            &prefix
        }) + token_bound(&dynamic);
        Ok(ContextPlan {
            project_id,
            rules_hash,
            prefix,
            incremental_rules,
            dynamic,
            refresh,
            turn_seq: prior.as_ref().map_or(1, |p| p.4 + 1),
            decisions,
            total_tokens,
            session_key: input.session_key.into(),
            task_id: input.task_id.map(str::to_string),
            manifest_json,
            scoped_manifest_json,
            injected,
            memory_ids: retrieval.items.iter().map(|m| m.id.clone()).collect(),
            fresh_dynamic,
            fresh_retrieval,
        })
    }
    /// Called after the engine accepted/completed the turn; failed dispatches do not consume dedup state.
    pub fn commit_context(&self, plan: &ContextPlan) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(turn_seq),0) FROM context_ledger WHERE session_key=?1",
            [&plan.session_key],
            |r| r.get(0),
        )?;
        ensure!(
            seq + 1 == plan.turn_seq,
            "409: concurrent context turn; rebuild context"
        );
        tx.execute("INSERT INTO context_ledger(task_id,session_key,turn_seq,rules_hash,injected_memory_ids_json,decisions_json,total_tokens,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",params![plan.task_id,plan.session_key,plan.turn_seq,plan.rules_hash,serde_json::to_string(&plan.memory_ids)?,serde_json::to_string(&redact_json(&plan.decisions))?,plan.total_tokens,now()])?;
        tx.execute("INSERT INTO context_sessions(session_key,project_id,rules_hash,manifest_json,frozen_prefix,injected_json,turn_seq) VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(session_key) DO UPDATE SET project_id=excluded.project_id,rules_hash=excluded.rules_hash,manifest_json=excluded.manifest_json,frozen_prefix=excluded.frozen_prefix,injected_json=excluded.injected_json,turn_seq=excluded.turn_seq",params![plan.session_key,plan.project_id,plan.rules_hash,plan.manifest_json,plan.prefix,serde_json::to_string(&plan.injected)?,plan.turn_seq])?;
        tx.commit()?;
        Ok(())
    }
    pub fn context_ledger(
        &self,
        session_key: Option<&str>,
        task_id: Option<&str>,
        before_id: Option<i64>,
        limit: usize,
    ) -> Result<Vec<ContextLedgerEntry>> {
        Ok(self.conn.lock().unwrap().prepare("SELECT id,task_id,session_key,turn_seq,rules_hash,injected_memory_ids_json,decisions_json,total_tokens,created_at FROM context_ledger WHERE (?1 IS NULL OR session_key=?1) AND (?2 IS NULL OR task_id=?2) AND (?3 IS NULL OR id<?3) ORDER BY id DESC LIMIT ?4")?.query_map(params![session_key,task_id,before_id,limit.clamp(1,100)],|r|Ok(ContextLedgerEntry{id:r.get(0)?,task_id:r.get(1)?,session_key:r.get(2)?,turn_seq:r.get(3)?,rules_hash:r.get(4)?,injected_memory_ids_json:r.get(5)?,decisions_json:r.get(6)?,total_tokens:r.get(7)?,created_at:r.get(8)?}))?.collect::<rusqlite::Result<_>>()?)
    }
}
