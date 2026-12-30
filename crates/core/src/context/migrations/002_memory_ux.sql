-- An unscoped owner conversation must not invent a project.
ALTER TABLE context_sessions RENAME TO context_sessions_v1;
CREATE TABLE context_sessions (
 session_key TEXT PRIMARY KEY, project_id TEXT REFERENCES projects(id),
 rules_hash TEXT NOT NULL, manifest_json TEXT NOT NULL, frozen_prefix TEXT NOT NULL,
 injected_json TEXT NOT NULL DEFAULT '[]', turn_seq INTEGER NOT NULL DEFAULT 0
);
INSERT INTO context_sessions SELECT * FROM context_sessions_v1;
DROP TABLE context_sessions_v1;
CREATE TABLE context_theme_projects (
 theme_id TEXT PRIMARY KEY REFERENCES themes(theme_id),
 project_id TEXT NOT NULL REFERENCES projects(id)
);
CREATE TABLE context_review_offers (
 session_key TEXT NOT NULL,
 memory_id TEXT NOT NULL REFERENCES memory_items(id),
 expected_rev INTEGER NOT NULL, supersedes_rev INTEGER, offered_at INTEGER NOT NULL,
 eligible INTEGER NOT NULL DEFAULT 1,
 PRIMARY KEY(session_key,memory_id)
);
