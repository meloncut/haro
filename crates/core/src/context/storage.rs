use super::{MEMORY_MAX_BODY_BYTES, new_id, now, redact, redact_json};
use crate::Store;
use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub rev: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectRepo {
    pub id: String,
    pub project_id: String,
    pub path: String,
    pub rev: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectScope {
    pub project: Project,
    pub repo: ProjectRepo,
}

pub(crate) fn canonical_dir(path: &Path) -> Result<PathBuf> {
    let p = path.canonicalize()?;
    ensure!(p.is_dir(), "workspace must be a directory");
    Ok(p)
}
pub(crate) fn path_key(path: &Path) -> String {
    let s = path.to_string_lossy().into_owned();
    if cfg!(windows) { s.to_lowercase() } else { s }
}

pub(crate) fn workspace_git_root(cwd: &Path) -> Option<&Path> {
    cwd.ancestors().find(|p| p.join(".git").exists())
}

/// Linked worktrees share .git via gitdir + commondir. Submodules and separate
/// git directories without commondir keep their existing independent identity.
pub(crate) fn common_repo_root(root: &Path) -> Result<PathBuf> {
    let marker = root.join(".git");
    if marker.is_file() {
        let text = std::fs::read_to_string(&marker)?;
        if let Some(gitdir) = text.trim().strip_prefix("gitdir:") {
            let gitdir = root.join(gitdir.trim()).canonicalize()?;
            let common = gitdir.join("commondir");
            if common.is_file() {
                let relative = std::fs::read_to_string(common)?;
                let common = gitdir.join(relative.trim()).canonicalize()?;
                if common.file_name().is_some_and(|name| name == ".git") {
                    return canonical_dir(common.parent().expect(".git has parent"));
                }
            }
        }
    }
    Ok(root.to_path_buf())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryProposal {
    pub project_id: String,
    pub repo_id: Option<String>,
    pub kind: String,
    pub body: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub evidence_hash: Option<String>,
    pub supersedes_id: Option<String>,
    pub source_task_id: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryItem {
    pub id: String,
    pub project_id: String,
    pub repo_id: Option<String>,
    pub kind: String,
    pub body: String,
    pub tags_json: String,
    pub evidence_hash: Option<String>,
    pub supersedes_id: Option<String>,
    pub status: String,
    pub source_task_id: Option<String>,
    pub rev: i64,
    pub created_at: i64,
    pub updated_at: i64,
}
pub(crate) const MEMORY_COLUMNS: &str = "m.id,m.project_id,m.repo_id,m.kind,m.body,m.tags_json,m.evidence_hash,m.supersedes_id,m.status,m.source_task_id,m.rev,m.created_at,m.updated_at";
pub(crate) fn memory_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryItem> {
    Ok(MemoryItem {
        id: r.get(0)?,
        project_id: r.get(1)?,
        repo_id: r.get(2)?,
        kind: r.get(3)?,
        body: r.get(4)?,
        tags_json: r.get(5)?,
        evidence_hash: r.get(6)?,
        supersedes_id: r.get(7)?,
        status: r.get(8)?,
        source_task_id: r.get(9)?,
        rev: r.get(10)?,
        created_at: r.get(11)?,
        updated_at: r.get(12)?,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskContext {
    pub project_id: Option<String>,
    pub checkpoint_json: String,
    pub execution_mode: Option<String>,
    pub rev: i64,
}

impl Store {
    pub fn context_projects(&self) -> Result<Vec<Project>> {
        Ok(self
            .conn
            .lock()
            .unwrap()
            .prepare("SELECT id,name,rev FROM projects ORDER BY name,id")?
            .query_map([], |r| {
                Ok(Project {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    rev: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn create_context_project(&self, name: &str) -> Result<Project> {
        ensure!(
            !name.trim().is_empty() && name.len() <= 256,
            "invalid project name"
        );
        let p = Project {
            id: new_id(),
            name: redact(name.trim()),
            rev: 1,
        };
        self.conn.lock().unwrap().execute(
            "INSERT INTO projects(id,name,created_at,updated_at) VALUES(?1,?2,?3,?3)",
            params![p.id, p.name, now()],
        )?;
        Ok(p)
    }
    pub fn context_repos(&self, project_id: &str) -> Result<Vec<ProjectRepo>> {
        Ok(self.conn.lock().unwrap().prepare("SELECT id,project_id,path,rev FROM project_repos WHERE project_id=?1 ORDER BY path")?.query_map([project_id],|r|Ok(ProjectRepo{id:r.get(0)?,project_id:r.get(1)?,path:r.get(2)?,rev:r.get(3)?}))?.collect::<rusqlite::Result<_>>()?)
    }
    pub fn attach_context_repo(&self, project_id: &str, path: &Path) -> Result<ProjectRepo> {
        let path = path_key(&canonical_dir(path)?);
        let r = ProjectRepo {
            id: new_id(),
            project_id: project_id.into(),
            path,
            rev: 1,
        };
        self.conn.lock().unwrap().execute("INSERT INTO project_repos(id,project_id,path,created_at,updated_at) VALUES(?1,?2,?3,?4,?4)",params![r.id,r.project_id,r.path,now()])?;
        Ok(r)
    }
    /// Longest component-prefix match; sibling directories never share a project implicitly.
    /// Linked Git worktrees resolve to the common repository's project.
    /// File-system probing happens outside the database lock; only the final insert is transactional.
    pub fn resolve_context_project(&self, cwd: &Path) -> Result<ProjectScope> {
        let cwd = canonical_dir(cwd)?;
        let local_root = workspace_git_root(&cwd);
        let common_root = local_root.map(common_repo_root).transpose()?;
        let key = if let (Some(local), Some(common)) = (local_root, &common_root) {
            path_key(&common.join(cwd.strip_prefix(local)?))
        } else {
            path_key(&cwd)
        };
        // A nested git repository gets its own project unless explicitly bound.
        let git_root = common_root.as_deref().map(path_key);
        let find_bound = |conn: &rusqlite::Connection| -> Result<Option<ProjectScope>> {
            let repos=conn.prepare("SELECT r.id,r.project_id,r.path,r.rev,p.name,p.rev FROM project_repos r JOIN projects p ON p.id=r.project_id ORDER BY length(r.path) DESC,r.path")?
                .query_map([], |r| Ok((ProjectRepo{id:r.get(0)?,project_id:r.get(1)?,path:r.get(2)?,rev:r.get(3)?},r.get::<_,String>(4)?,r.get::<_,i64>(5)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            for (repo, name, rev) in repos {
                if Path::new(&key).starts_with(&repo.path)
                    && git_root
                        .as_ref()
                        .is_none_or(|g| !Path::new(g).starts_with(&repo.path) || g == &repo.path)
                {
                    let project = Project {
                        id: repo.project_id.clone(),
                        name,
                        rev,
                    };
                    return Ok(Some(ProjectScope { project, repo }));
                }
            }
            Ok(None)
        };
        let theme_candidates = {
            let conn = self.conn.lock().unwrap();
            if let Some(scope) = find_bound(&conn)? {
                return Ok(scope);
            }
            conn.prepare("SELECT DISTINCT p.id,p.name,p.rev,h.name,t.workspace_path FROM context_theme_projects l JOIN projects p ON p.id=l.project_id JOIN themes h ON h.theme_id=l.theme_id LEFT JOIN epics e ON e.theme_id=h.theme_id LEFT JOIN tasks t ON t.epic_id=e.epic_id AND t.visibility='owner_only' WHERE h.archived_at IS NULL AND NOT EXISTS(SELECT 1 FROM project_repos r WHERE r.project_id=p.id)")?
                .query_map([], |r| Ok((Project{id:r.get(0)?,name:r.get(1)?,rev:r.get(2)?}, r.get::<_,String>(3)?,r.get::<_,Option<String>>(4)?)))?.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let root = git_root.clone().unwrap_or_else(|| key.clone());
        let name = Path::new(&root)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Workspace".into());
        let mut reusable = std::collections::BTreeMap::new();
        for (p, theme, workspace) in theme_candidates {
            let task_root_matches = workspace.and_then(|w| canonical_dir(Path::new(&w)).ok())
                .and_then(|w| workspace_git_root(&w).and_then(|r| common_repo_root(r).ok()))
                .is_some_and(|r| path_key(&r) == root);
            if super::routing::mentions(&theme, &name) || task_root_matches { reusable.insert(p.id.clone(), p); }
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Another turn may have bound this folder while we probed the file system.
        if let Some(scope) = find_bound(&tx)? {
            return Ok(scope);
        }
        let mut reuse = reusable.len() == 1;
        if reuse {
            let id = reusable.keys().next().unwrap();
            reuse = tx.query_row("SELECT NOT EXISTS(SELECT 1 FROM project_repos WHERE project_id=?1) AND EXISTS(SELECT 1 FROM projects WHERE id=?1)", [id], |r| r.get::<_, bool>(0))?;
        }
        let project = if reuse { reusable.into_values().next().unwrap() } else { Project {
            id: new_id(),
            name: redact(&name),
            rev: 1,
        }};
        let repo = ProjectRepo {
            id: new_id(),
            project_id: project.id.clone(),
            path: root,
            rev: 1,
        };
        if !reuse { tx.execute(
            "INSERT INTO projects(id,name,created_at,updated_at) VALUES(?1,?2,?3,?3)",
            params![project.id, project.name, now()],
        )?; }
        tx.execute("INSERT INTO project_repos(id,project_id,path,created_at,updated_at) VALUES(?1,?2,?3,?4,?4)",params![repo.id,repo.project_id,repo.path,now()])?;
        tx.commit()?;
        Ok(ProjectScope { project, repo })
    }
    pub fn propose_memory(&self, p: &MemoryProposal) -> Result<MemoryItem> {
        ensure!(
            !p.body.trim().is_empty() && p.body.len() <= MEMORY_MAX_BODY_BYTES,
            "memory body must be 1..16384 bytes"
        );
        ensure!(
            p.tags.len() <= 32
                && p.tags
                    .iter()
                    .all(|t| !t.trim().is_empty() && t.len() <= 256),
            "invalid memory tags"
        );
        ensure!(
            ["fact", "decision", "contract", "pref"].contains(&p.kind.as_str()),
            "invalid memory kind"
        );
        if let Some(hash) = &p.evidence_hash {
            ensure!(
                hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                "evidence_hash must be SHA-256"
            );
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(repo) = &p.repo_id {
            ensure!(
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM project_repos WHERE id=?1 AND project_id=?2)",
                    params![repo, p.project_id],
                    |r| r.get::<_, bool>(0)
                )?,
                "repo belongs to a different project"
            );
        }
        if let Some(task) = &p.source_task_id {
            ensure!(
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM tasks WHERE task_id=?1 AND project_id=?2)",
                    params![task, p.project_id],
                    |r| r.get::<_, bool>(0)
                )?,
                "source task is not bound to this project"
            );
        }
        if let Some(old) = &p.supersedes_id {
            ensure!(tx.query_row("SELECT EXISTS(SELECT 1 FROM memory_items WHERE id=?1 AND project_id=?2 AND status='active')",params![old,p.project_id],|r|r.get::<_,bool>(0))?, "superseded memory is not active in this project");
        }
        let id = new_id();
        let body = redact(p.body.trim());
        ensure!(
            body.len() <= MEMORY_MAX_BODY_BYTES,
            "redacted memory body exceeds 16384 UTF-8 bytes; split into smaller memories"
        );
        let tags = serde_json::to_string(&p.tags.iter().map(|t| redact(t)).collect::<Vec<_>>())?;
        tx.execute("INSERT INTO memory_items(id,project_id,repo_id,kind,body,tags_json,evidence_hash,supersedes_id,status,source_task_id,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'candidate',?9,?10,?10)",params![id,p.project_id,p.repo_id,p.kind,body,tags,p.evidence_hash,p.supersedes_id,p.source_task_id,now()])?;
        let item = tx.query_row(
            &format!("SELECT {MEMORY_COLUMNS} FROM memory_items m WHERE m.id=?1"),
            [id],
            memory_row,
        )?;
        tx.commit()?;
        Ok(item)
    }
    pub fn list_context_memories(
        &self,
        project_id: &str,
        status: Option<&str>,
    ) -> Result<Vec<MemoryItem>> {
        Ok(self.conn.lock().unwrap().prepare(&format!("SELECT {MEMORY_COLUMNS} FROM memory_items m WHERE m.project_id=?1 AND (?2 IS NULL OR m.status=?2) ORDER BY m.created_at DESC,m.id"))?.query_map(params![project_id,status],memory_row)?.collect::<rusqlite::Result<_>>()?)
    }
    /// True only while this exact `id:rev` is still an active memory in any project.
    pub fn context_memory_key_active(&self, key: &str) -> Result<bool> {
        let Some((id, rev)) = key.rsplit_once(':') else {
            return Ok(false);
        };
        let Ok(rev) = rev.parse::<i64>() else {
            return Ok(false);
        };
        Ok(self.conn.lock().unwrap().query_row(
            "SELECT EXISTS(SELECT 1 FROM memory_items WHERE id=?1 AND rev=?2 AND status='active')",
            params![id, rev],
            |r| r.get::<_, bool>(0),
        )?)
    }
    /// Shared CAS path for desktop review and owner-confirmed conversation review.
    pub fn review_context_memory(
        &self,
        id: &str,
        expected_rev: i64,
        accept: bool,
        supersedes_rev: Option<i64>,
    ) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let item = tx.query_row(
            &format!("SELECT {MEMORY_COLUMNS} FROM memory_items m WHERE m.id=?1"),
            [id],
            memory_row,
        )?;
        ensure!(
            item.status == "candidate" && item.rev == expected_rev,
            "409: memory changed; reload before review"
        );
        if accept && let Some(old) = &item.supersedes_id {
            ensure!(tx.execute("UPDATE memory_items SET status='rejected',rev=rev+1,updated_at=?1 WHERE id=?2 AND project_id=?3 AND status='active' AND rev=?4",params![now(),old,item.project_id,supersedes_rev])?==1,"409: superseded memory changed; reload both originals");
        }
        tx.execute(
            "UPDATE memory_items SET status=?1,rev=rev+1,updated_at=?2 WHERE id=?3 AND rev=?4",
            params![
                if accept { "active" } else { "rejected" },
                now(),
                id,
                expected_rev
            ],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn task_context(&self, task_id: &str) -> Result<TaskContext> {
        Ok(self.conn.lock().unwrap().query_row(
            "SELECT project_id,checkpoint_json,execution_mode,rev FROM tasks WHERE task_id=?1",
            [task_id],
            |r| {
                Ok(TaskContext {
                    project_id: r.get(0)?,
                    checkpoint_json: r.get(1)?,
                    execution_mode: r.get(2)?,
                    rev: r.get(3)?,
                })
            },
        )?)
    }
    pub fn bind_task_context_project(&self, task_id: &str, project_id: &str) -> Result<()> {
        let n=self.conn.lock().unwrap().execute("UPDATE tasks SET project_id=?1,rev=rev+CASE WHEN project_id IS NULL THEN 1 ELSE 0 END WHERE task_id=?2 AND (project_id IS NULL OR project_id=?1)",params![project_id,task_id])?;
        ensure!(n == 1, "task project binding conflicts with workspace");
        Ok(())
    }
    pub fn save_task_checkpoint(
        &self,
        task_id: &str,
        expected_rev: i64,
        checkpoint: &Value,
    ) -> Result<()> {
        ensure!(checkpoint.is_object(), "checkpoint must be a JSON object");
        let text = serde_json::to_string(&redact_json(checkpoint))?;
        ensure!(text.len() <= 32_768, "checkpoint exceeds 32KB");
        let n = self.conn.lock().unwrap().execute(
            "UPDATE tasks SET checkpoint_json=?1,rev=rev+1 WHERE task_id=?2 AND rev=?3",
            params![text, task_id, expected_rev],
        )?;
        ensure!(n == 1, "409: task changed; reload checkpoint");
        Ok(())
    }
    pub fn set_task_execution_mode(
        &self,
        task_id: &str,
        expected_rev: i64,
        mode: &str,
    ) -> Result<()> {
        ensure!(
            ["read_only", "normal", "auto"].contains(&mode),
            "unsupported execution mode"
        );
        let n=self.conn.lock().unwrap().execute("UPDATE tasks SET execution_mode=?1,rev=rev+1 WHERE task_id=?2 AND rev=?3 AND status NOT IN ('running','queued')",params![mode,task_id,expected_rev])?;
        ensure!(
            n == 1,
            "409: task must be stopped and unchanged before changing its execution mode"
        );
        Ok(())
    }
    pub fn trusted_rule_hash(&self, path: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT sha256 FROM trusted_rule_files WHERE path=?1",
                [path],
                |r| r.get(0),
            )
            .optional()?)
    }
}
