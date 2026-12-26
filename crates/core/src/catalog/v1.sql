CREATE TABLE themes (
 theme_id TEXT PRIMARY KEY NOT NULL,
 name TEXT NOT NULL CHECK(length(trim(name)) BETWEEN 1 AND 80),
 summary TEXT NOT NULL DEFAULT '' CHECK(length(summary)<=400),
 color TEXT NOT NULL DEFAULT '#0f9d76',
 sort_order REAL NOT NULL DEFAULT 0,
 visibility TEXT NOT NULL DEFAULT 'owner_only' CHECK(visibility IN ('owner_only','internal','public')),
 archived_at INTEGER,
 version INTEGER NOT NULL DEFAULT 1,
 created_at INTEGER NOT NULL,
 updated_at INTEGER NOT NULL
);
CREATE INDEX idx_themes_order ON themes(archived_at,sort_order,theme_id);
CREATE TABLE epics (
 epic_id TEXT PRIMARY KEY NOT NULL,
 theme_id TEXT NOT NULL REFERENCES themes(theme_id),
 title TEXT NOT NULL CHECK(length(trim(title)) BETWEEN 1 AND 100),
 goal TEXT NOT NULL DEFAULT '' CHECK(length(goal)<=1000),
 summary TEXT NOT NULL DEFAULT '' CHECK(length(summary)<=1200),
 status TEXT NOT NULL DEFAULT 'open' CHECK(status IN ('open','completed','archived','merged')),
 visibility TEXT NOT NULL DEFAULT 'owner_only' CHECK(visibility IN ('owner_only','internal','public')),
 merged_into TEXT REFERENCES epics(epic_id),
 archived_at INTEGER,
 sort_order REAL NOT NULL DEFAULT 0,
 version INTEGER NOT NULL DEFAULT 1,
 created_at INTEGER NOT NULL,
 updated_at INTEGER NOT NULL,
 CHECK(merged_into IS NULL OR merged_into<>epic_id),
 CHECK((status='merged')=(merged_into IS NOT NULL)),
 CHECK((status='archived')=(archived_at IS NOT NULL))
);
CREATE INDEX idx_epics_theme_state ON epics(theme_id,status,sort_order,epic_id);
CREATE INDEX idx_epics_recent ON epics(status,updated_at DESC,epic_id);
ALTER TABLE tasks ADD COLUMN epic_id TEXT REFERENCES epics(epic_id);
ALTER TABLE tasks ADD COLUMN assignment_source TEXT NOT NULL DEFAULT 'legacy'
 CHECK(assignment_source IN ('legacy','dispatch','backfill','result_review','manual'));
ALTER TABLE tasks ADD COLUMN assignment_confidence REAL
 CHECK(assignment_confidence IS NULL OR assignment_confidence BETWEEN 0 AND 1);
ALTER TABLE tasks ADD COLUMN assignment_locked INTEGER NOT NULL DEFAULT 0
 CHECK(assignment_locked IN (0,1));
CREATE INDEX idx_tasks_epic_updated ON tasks(epic_id,updated_at DESC,task_id);
CREATE TABLE engine_sessions (
 session_uid TEXT PRIMARY KEY NOT NULL,
 engine TEXT NOT NULL CHECK(engine IN ('antigravity','codex','claude_code')),
 engine_session_id TEXT NOT NULL,
 role TEXT NOT NULL CHECK(role IN ('worker','orchestrator')),
 task_id TEXT REFERENCES tasks(task_id),
 chat_session_key TEXT REFERENCES chat_sessions(session_key),
 title TEXT NOT NULL DEFAULT '',
 summary TEXT NOT NULL DEFAULT '' CHECK(length(summary)<=1600),
 visibility TEXT NOT NULL DEFAULT 'owner_only' CHECK(visibility IN ('owner_only','internal','public')),
 archive_state TEXT NOT NULL DEFAULT 'unknown' CHECK(archive_state IN ('active','archived','unknown')),
 last_confirmed_state TEXT CHECK(last_confirmed_state IS NULL OR last_confirmed_state IN ('active','archived')),
 archived_at INTEGER,
 sync_version INTEGER NOT NULL DEFAULT 0,
 last_seen_at INTEGER,
 source TEXT NOT NULL CHECK(source IN ('task_binding','chat_binding','verified_history')),
 created_at INTEGER NOT NULL,
 updated_at INTEGER NOT NULL,
 UNIQUE(engine,engine_session_id)
);
CREATE INDEX idx_engine_sessions_task ON engine_sessions(task_id,created_at,session_uid);
CREATE INDEX idx_engine_sessions_chat ON engine_sessions(chat_session_key,created_at,session_uid);
CREATE INDEX idx_engine_sessions_archive ON engine_sessions(engine,archive_state,session_uid);
CREATE INDEX idx_engine_sessions_state_seen ON engine_sessions(archive_state,last_seen_at,updated_at);
CREATE TABLE epic_session_links (
 epic_id TEXT NOT NULL REFERENCES epics(epic_id),
 session_uid TEXT NOT NULL REFERENCES engine_sessions(session_uid),
 segment_key TEXT NOT NULL DEFAULT 'whole',
 first_message_id INTEGER REFERENCES messages(id),
 last_message_id INTEGER REFERENCES messages(id),
 source TEXT NOT NULL CHECK(source IN ('task','message_segment','verified_history','manual')),
 summary TEXT NOT NULL DEFAULT '' CHECK(length(summary)<=1200),
 created_at INTEGER NOT NULL,
 PRIMARY KEY(epic_id,session_uid,segment_key),
 CHECK((first_message_id IS NULL)=(last_message_id IS NULL)),
 CHECK(first_message_id IS NULL OR first_message_id<=last_message_id)
);
CREATE INDEX idx_epic_links_session ON epic_session_links(session_uid,epic_id);
CREATE TABLE epic_resources (
 resource_id TEXT PRIMARY KEY NOT NULL,
 epic_id TEXT NOT NULL REFERENCES epics(epic_id),
 task_id TEXT REFERENCES tasks(task_id),
 kind TEXT NOT NULL CHECK(kind IN ('artifact','workspace')),
 title TEXT NOT NULL,
 locator TEXT NOT NULL,
 repo_root TEXT,
 branch TEXT,
 commit_sha TEXT,
 resource_state TEXT NOT NULL DEFAULT 'unknown' CHECK(resource_state IN ('active','merged','unknown','missing')),
 summary TEXT NOT NULL DEFAULT '' CHECK(length(summary)<=1600),
 excerpt TEXT NOT NULL DEFAULT '' CHECK(length(excerpt)<=16000),
 content_sha TEXT,
 last_verified_at INTEGER,
 created_at INTEGER NOT NULL,
 updated_at INTEGER NOT NULL,
 UNIQUE(epic_id,kind,locator)
);
CREATE INDEX idx_resources_task ON epic_resources(task_id,resource_id);
CREATE INDEX idx_resources_epic ON epic_resources(epic_id,kind,updated_at DESC,resource_id);
CREATE TABLE organization_events (
 event_id INTEGER PRIMARY KEY AUTOINCREMENT,
 request_id TEXT NOT NULL,
 event_type TEXT NOT NULL,
 object_kind TEXT NOT NULL CHECK(object_kind IN ('theme','epic','task','engine_session','migration')),
 object_id TEXT NOT NULL,
 origin TEXT NOT NULL CHECK(origin IN ('user','dispatch','result_review','client_watch','reconcile','migration')),
 state TEXT NOT NULL DEFAULT 'applied' CHECK(state IN ('pending','applied','failed','blocked','cancelled')),
 payload_json TEXT NOT NULL DEFAULT '{}' CHECK(json_valid(payload_json)),
 expected_version INTEGER,
 attempts INTEGER NOT NULL DEFAULT 0,
 next_retry_at INTEGER,
 created_at INTEGER NOT NULL,
 updated_at INTEGER NOT NULL,
 UNIQUE(request_id,event_type,object_kind,object_id)
);
CREATE INDEX idx_org_events_retry ON organization_events(state,next_retry_at,event_id);
CREATE INDEX idx_org_events_object ON organization_events(object_kind,object_id,event_id DESC);
