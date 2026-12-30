//! Conservative topic routing. Historical fuzzy catalog matches are clues, not authority.
use super::*;
use crate::Store;
use anyhow::Result;
use rusqlite::params;
use std::collections::BTreeSet;
use std::path::Path;

pub(super) fn mentions(text: &str, name: &str) -> bool {
    let text = text.to_lowercase();
    let name = name.trim().to_lowercase();
    if name.chars().count() < 2 {
        return false;
    }
    text.match_indices(&name).any(|(i, _)| {
        let boundary = |c: Option<char>| c.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
        (!name.starts_with(|c: char| c.is_ascii_alphanumeric())
            || boundary(text[..i].chars().next_back()))
            && (!name.ends_with(|c: char| c.is_ascii_alphanumeric())
                || boundary(text[i + name.len()..].chars().next()))
    })
}

/// A full re-sync is forced at least this often even if the cheap signature looks unchanged
/// (catches renames that do not change row counts).
const THEME_SYNC_MAX_AGE_MS: i64 = 5 * 60 * 1000;

impl Store {
    fn theme_sync_signature(&self) -> Result<String> {
        Ok(self.conn.lock().unwrap().query_row(
            "SELECT (SELECT count(*)||'.'||coalesce(max(updated_at),0) FROM themes)||'|'||(SELECT count(*)||'.'||coalesce(max(updated_at),0) FROM epics)||'|'||(SELECT count(*) FROM tasks WHERE visibility='owner_only')||'.'||(SELECT count(*) FROM tasks WHERE project_id IS NOT NULL)||'|'||(SELECT count(*)||'.'||coalesce(max(updated_at),0) FROM projects)||'|'||(SELECT count(*) FROM project_repos)||'|'||(SELECT count(*) FROM context_theme_projects)",
            [],
            |r| r.get(0),
        )?)
    }

    /// Per-message entry point: skip the full scan when nothing routing-relevant changed recently.
    pub fn sync_context_themes_if_stale(&self) -> Result<()> {
        let sig = self.theme_sync_signature()?;
        if self
            .theme_sync
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|(s, at)| *s == sig && now() - at < THEME_SYNC_MAX_AGE_MS)
        {
            return Ok(());
        }
        self.sync_context_themes()
    }

    /// Backfill only unambiguous links. Conflicting task roots must never be merged.
    pub fn sync_context_themes(&self) -> Result<()> {
        let themes = self.conn.lock().unwrap().prepare(
            "SELECT theme_id,name FROM themes WHERE archived_at IS NULL AND visibility='owner_only'"
        )?.query_map([], |r| Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        for (tid, name) in themes {
            // One query per theme (projects can be created by earlier themes in this loop).
            let projects = self.conn.lock().unwrap().prepare(
                "SELECT p.id,p.name,r.path FROM projects p LEFT JOIN project_repos r ON r.project_id=p.id"
            )?.query_map([], |r| Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?, r.get::<_,Option<String>>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let mut ids = BTreeSet::new();
            for (id, pname, repo) in &projects {
                if mentions(&name, pname) || mentions(pname, &name) {
                    ids.insert(id.clone());
                }
                if repo.as_ref().is_some_and(|repo| {
                    Path::new(repo)
                        .file_name()
                        .is_some_and(|n| mentions(&name, &n.to_string_lossy()))
                }) {
                    ids.insert(id.clone());
                }
            }
            let tasks = self.conn.lock().unwrap().prepare(
                "SELECT DISTINCT t.task_id,t.project_id,t.workspace_path FROM tasks t JOIN epics e ON e.epic_id=t.epic_id WHERE e.theme_id=?1 AND t.visibility='owner_only'"
            )?.query_map([&tid], |r| Ok((r.get::<_,String>(0)?, r.get::<_,Option<String>>(1)?, r.get::<_,String>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            for (task_id, pid, workspace) in tasks {
                if let Some(pid) = pid {
                    ids.insert(pid);
                } else if let Ok(cwd) = canonical_dir(Path::new(&workspace)) {
                    // Ignore disposable task folders: only a real Git checkout is evidence.
                    if workspace_git_root(&cwd).is_some() {
                        match self.resolve_context_project(&cwd) {
                            Ok(scope) => {
                                // Remember the answer so later syncs skip this file-system probe.
                                let _ = self.bind_task_context_project(&task_id, &scope.project.id);
                                ids.insert(scope.project.id);
                            }
                            Err(e) => eprintln!("话题任务目录归属失败，已跳过：{e}"),
                        }
                    }
                }
            }
            let mut conn = self.conn.lock().unwrap();
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let existing: Option<String> = tx
                .query_row(
                    "SELECT project_id FROM context_theme_projects WHERE theme_id=?1",
                    [&tid],
                    |r| r.get(0),
                )
                .optional()?;
            if ids.is_empty() {
                if existing.is_none() {
                    let id = new_id();
                    tx.execute(
                        "INSERT INTO projects(id,name,created_at,updated_at) VALUES(?1,?2,?3,?3)",
                        params![id, redact(&name), now()],
                    )?;
                    tx.execute(
                        "INSERT INTO context_theme_projects VALUES(?1,?2)",
                        params![tid, id],
                    )?;
                }
            } else if ids.len() == 1 {
                let id = ids.first().unwrap();
                // Never silently reassign a previously established different project.
                if existing.as_ref().is_none_or(|old| old == id) {
                    tx.execute(
                        "INSERT OR IGNORE INTO context_theme_projects VALUES(?1,?2)",
                        params![tid, id],
                    )?;
                } else {
                    tx.execute(
                        "DELETE FROM context_theme_projects WHERE theme_id=?1",
                        [&tid],
                    )?;
                }
            } else {
                tx.execute(
                    "DELETE FROM context_theme_projects WHERE theme_id=?1",
                    [&tid],
                )?;
            }
            tx.commit()?;
        }
        let sig = self.theme_sync_signature()?;
        *self.theme_sync.lock().unwrap() = Some((sig, now()));
        Ok(())
    }

    pub fn infer_context_project(&self, query: &str) -> Result<Option<Project>> {
        self.sync_context_themes_if_stale()?;
        let projects = self.context_projects()?;
        let repos = self.conn.lock().unwrap().prepare("SELECT project_id,path FROM project_repos")?
            .query_map([], |r| Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let mut hits = BTreeSet::new();
        for p in &projects {
            if mentions(query, &p.name) {
                hits.insert(p.id.clone());
            }
        }
        for (pid, path) in repos {
            if Path::new(&path)
                .file_name()
                .is_some_and(|n| mentions(query, &n.to_string_lossy()))
            {
                hits.insert(pid);
            }
        }
        // Same themes/epics as the catalog; require a whole name or explicit task reference.
        // The catalog's shared-character ranking is deliberately insufficient for memory scope.
        let clues = self.conn.lock().unwrap().prepare(
            "SELECT l.project_id,h.name,e.title,t.short_id FROM context_theme_projects l JOIN themes h ON h.theme_id=l.theme_id LEFT JOIN epics e ON e.theme_id=h.theme_id AND e.status<>'merged' LEFT JOIN tasks t ON t.epic_id=e.epic_id AND t.visibility='owner_only' WHERE h.archived_at IS NULL AND h.visibility='owner_only'"
        )?.query_map([], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?,r.get::<_,Option<i64>>(3)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        for (pid, theme, epic, short) in clues {
            if mentions(query, &theme)
                || epic.is_some_and(|e| mentions(query, &e))
                || short.is_some_and(|s| mentions(query, &format!("#{s}")))
            {
                hits.insert(pid);
            }
        }
        Ok(if hits.len() == 1 {
            projects.into_iter().find(|p| hits.contains(&p.id))
        } else {
            None
        })
    }
}

use rusqlite::OptionalExtension;
