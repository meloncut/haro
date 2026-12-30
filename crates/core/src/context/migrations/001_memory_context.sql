CREATE TABLE projects (
 id TEXT PRIMARY KEY, name TEXT NOT NULL, rev INTEGER NOT NULL DEFAULT 1,
 created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
);
CREATE TABLE project_repos (
 id TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects(id),
 path TEXT NOT NULL UNIQUE, rev INTEGER NOT NULL DEFAULT 1,
 created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
);
ALTER TABLE tasks ADD COLUMN project_id TEXT REFERENCES projects(id);
ALTER TABLE tasks ADD COLUMN checkpoint_json TEXT NOT NULL DEFAULT '{}';
ALTER TABLE tasks ADD COLUMN rev INTEGER NOT NULL DEFAULT 1;
ALTER TABLE tasks ADD COLUMN execution_mode TEXT CHECK(execution_mode IN ('read_only','normal','auto'));
CREATE TABLE memory_items (
 id TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects(id),
 repo_id TEXT REFERENCES project_repos(id), kind TEXT NOT NULL CHECK(kind IN ('fact','decision','contract','pref')),
 body TEXT NOT NULL, tags_json TEXT NOT NULL DEFAULT '[]', evidence_hash TEXT,
 supersedes_id TEXT REFERENCES memory_items(id), status TEXT NOT NULL DEFAULT 'candidate'
 CHECK(status IN ('candidate','active','rejected')), source_task_id TEXT REFERENCES tasks(task_id),
 rev INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
);
CREATE INDEX memory_project_status ON memory_items(project_id,status);
CREATE VIRTUAL TABLE memory_fts USING fts5(body,tags_json,content='memory_items',content_rowid='rowid',tokenize='trigram');
CREATE TRIGGER memory_fts_insert AFTER INSERT ON memory_items BEGIN
 INSERT INTO memory_fts(rowid,body,tags_json) VALUES(new.rowid,new.body,new.tags_json);
END;
CREATE TRIGGER memory_fts_delete AFTER DELETE ON memory_items BEGIN
 INSERT INTO memory_fts(memory_fts,rowid,body,tags_json) VALUES('delete',old.rowid,old.body,old.tags_json);
END;
CREATE TRIGGER memory_fts_update AFTER UPDATE OF body,tags_json ON memory_items BEGIN
 INSERT INTO memory_fts(memory_fts,rowid,body,tags_json) VALUES('delete',old.rowid,old.body,old.tags_json);
 INSERT INTO memory_fts(rowid,body,tags_json) VALUES(new.rowid,new.body,new.tags_json);
END;
CREATE TABLE context_ledger (
 id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT, session_key TEXT NOT NULL,
 turn_seq INTEGER NOT NULL, rules_hash TEXT NOT NULL, injected_memory_ids_json TEXT NOT NULL,
 decisions_json TEXT NOT NULL, total_tokens INTEGER NOT NULL, created_at INTEGER NOT NULL,
 UNIQUE(session_key,turn_seq)
);
CREATE INDEX ledger_session ON context_ledger(session_key,turn_seq DESC);
CREATE TRIGGER ledger_no_update BEFORE UPDATE ON context_ledger BEGIN SELECT RAISE(ABORT,'context ledger is append only'); END;
CREATE TRIGGER ledger_no_delete BEFORE DELETE ON context_ledger BEGIN SELECT RAISE(ABORT,'context ledger is append only'); END;
CREATE TABLE trusted_rule_files (path TEXT PRIMARY KEY, sha256 TEXT NOT NULL, trusted_at INTEGER NOT NULL);
CREATE TABLE context_sessions (
 session_key TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects(id),
 rules_hash TEXT NOT NULL, manifest_json TEXT NOT NULL, frozen_prefix TEXT NOT NULL,
 injected_json TEXT NOT NULL DEFAULT '[]', turn_seq INTEGER NOT NULL DEFAULT 0
);
