pub(crate) const LATEST: i64 = 5;

pub(crate) fn migration(version: i64) -> &'static str {
    match version {
        1 => INITIAL,
        2 => PROJECT_CONFIGS,
        3 => DEDUPE_EVENTS,
        4 => CREDENTIAL_PROFILES,
        5 => FOLD_WORKSPACE_PROJECT_CONFIGS,
        _ => "",
    }
}

const INITIAL: &str = "
CREATE TABLE IF NOT EXISTS schema_migrations (version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS projects (
  id            TEXT PRIMARY KEY,
  name          TEXT NOT NULL,
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL,
  last_used_at  INTEGER,
  config_mode   TEXT NOT NULL DEFAULT 'import',
  active_rev    INTEGER,
  deleted_at    INTEGER
);
CREATE TABLE IF NOT EXISTS project_fingerprints (
  project_id  TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  kind        TEXT NOT NULL,
  value       TEXT NOT NULL,
  weak        INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (project_id, kind, value)
);
CREATE INDEX IF NOT EXISTS fp_lookup ON project_fingerprints(kind, value);
CREATE TABLE IF NOT EXISTS workspaces (
  id              TEXT PRIMARY KEY,
  project_id      TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  path            TEXT NOT NULL UNIQUE,
  dev             INTEGER,
  ino             INTEGER,
  git_common_dir  TEXT,
  git_worktree    INTEGER NOT NULL DEFAULT 0,
  branch_hint     TEXT,
  confirmed       INTEGER NOT NULL DEFAULT 1,
  created_at      INTEGER NOT NULL,
  last_seen_at    INTEGER,
  missing_since   INTEGER
);
CREATE INDEX IF NOT EXISTS ws_devino ON workspaces(dev, ino);
CREATE INDEX IF NOT EXISTS ws_gitcommon ON workspaces(git_common_dir);
CREATE TABLE IF NOT EXISTS config_revisions (
  id           INTEGER PRIMARY KEY,
  project_id   TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  layer        TEXT NOT NULL,
  content      TEXT NOT NULL,
  sha256       TEXT NOT NULL,
  valid        INTEGER NOT NULL,
  errors_json  TEXT,
  source       TEXT NOT NULL,
  session_id   TEXT,
  message      TEXT,
  created_at   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS rev_proj ON config_revisions(project_id, layer, id DESC);
DROP TABLE IF EXISTS repo_trust;
CREATE TABLE IF NOT EXISTS sessions (
  id           TEXT PRIMARY KEY,
  kind         TEXT NOT NULL,
  harness      TEXT,
  harness_version TEXT,
  client_pid   INTEGER,
  workspace_id TEXT REFERENCES workspaces(id) ON DELETE SET NULL,
  started_at   INTEGER NOT NULL,
  last_seen_at INTEGER NOT NULL,
  closed_at    INTEGER
);
CREATE TABLE IF NOT EXISTS processes (
  id                 TEXT PRIMARY KEY,
  workspace_id       TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  app                TEXT,
  spec_json          TEXT NOT NULL,
  profile            TEXT,
  lifetime           TEXT NOT NULL DEFAULT 'persistent',
  restart_policy     TEXT NOT NULL,
  started_by_session TEXT REFERENCES sessions(id) ON DELETE SET NULL,
  config_rev         INTEGER,
  created_at         INTEGER NOT NULL,
  removed_at         INTEGER
);
CREATE INDEX IF NOT EXISTS proc_ws ON processes(workspace_id, removed_at);
CREATE TABLE IF NOT EXISTS instances (
  id           TEXT PRIMARY KEY,
  process_id   TEXT NOT NULL REFERENCES processes(id) ON DELETE CASCADE,
  pid          INTEGER,
  pgid         INTEGER,
  cgroup       TEXT,
  status       TEXT NOT NULL,
  started_at   INTEGER NOT NULL,
  ready_at     INTEGER,
  exited_at    INTEGER,
  exit_code    INTEGER,
  exit_signal  TEXT,
  oom_killed   INTEGER,
  exit_reason  TEXT
);
CREATE INDEX IF NOT EXISTS inst_proc ON instances(process_id, started_at DESC);
CREATE INDEX IF NOT EXISTS inst_live ON instances(status) WHERE exited_at IS NULL;
CREATE TABLE IF NOT EXISTS events (
  id           INTEGER PRIMARY KEY,
  ts           INTEGER NOT NULL,
  type         TEXT NOT NULL,
  project_id   TEXT,
  workspace_id TEXT,
  process_id   TEXT,
  instance_id  TEXT,
  session_id   TEXT,
  payload_json TEXT
);
CREATE INDEX IF NOT EXISTS ev_ws ON events(workspace_id, id);
CREATE INDEX IF NOT EXISTS ev_proc ON events(process_id, id);
CREATE TABLE IF NOT EXISTS audit (
  id           INTEGER PRIMARY KEY,
  ts           INTEGER NOT NULL,
  session_id   TEXT,
  harness      TEXT,
  project_id   TEXT,
  workspace_id TEXT,
  action       TEXT NOT NULL,
  args_json    TEXT,
  result       TEXT NOT NULL,
  duration_ms  INTEGER
);
CREATE INDEX IF NOT EXISTS audit_ws_ts ON audit(workspace_id, ts DESC);
CREATE TABLE IF NOT EXISTS integrations (
  harness      TEXT NOT NULL,
  scope        TEXT NOT NULL,
  kind         TEXT NOT NULL,
  path         TEXT NOT NULL,
  version      TEXT,
  installed_at INTEGER NOT NULL,
  PRIMARY KEY (harness, scope, kind)
);
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value_json TEXT NOT NULL, updated_at INTEGER NOT NULL);
";

const PROJECT_CONFIGS: &str = "
CREATE TABLE IF NOT EXISTS project_configs (
  project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  layer TEXT NOT NULL,
  workspace_id TEXT NOT NULL DEFAULT '',
  content TEXT NOT NULL,
  sha256 TEXT NOT NULL,
  active_rev INTEGER,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (project_id, layer, workspace_id)
);
CREATE TABLE IF NOT EXISTS project_config_sync (
  project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
  run_signature TEXT NOT NULL DEFAULT '',
  auto_apps_json TEXT NOT NULL DEFAULT '{}',
  proposal_json TEXT,
  proposal_created_at INTEGER,
  updated_at INTEGER NOT NULL
);
DROP TABLE IF EXISTS repo_trust;
";

const DEDUPE_EVENTS: &str = "
CREATE INDEX IF NOT EXISTS ev_ts_type ON events(ts, type);
DELETE FROM events WHERE id IN (
  SELECT e.id FROM events e
  WHERE EXISTS (
    SELECT 1 FROM events o
    WHERE o.ts = e.ts AND o.type = e.type
      AND COALESCE(o.process_id, '') = COALESCE(e.process_id, '')
      AND COALESCE(o.instance_id, '') = COALESCE(e.instance_id, '')
      AND o.id <> e.id
      AND (
        (o.workspace_id IS NOT NULL AND e.workspace_id IS NULL)
        OR ((o.workspace_id IS NULL) = (e.workspace_id IS NULL) AND o.id < e.id)
      )
  )
);
";

const CREDENTIAL_PROFILES: &str = "
CREATE TABLE IF NOT EXISTS credential_profiles (
  id             TEXT PRIMARY KEY,
  project_id     TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  name           TEXT NOT NULL,
  description    TEXT NOT NULL DEFAULT '',
  environment    TEXT NOT NULL DEFAULT '',
  is_default     INTEGER NOT NULL DEFAULT 0,
  apps_json      TEXT NOT NULL DEFAULT '[]',
  fields_json    TEXT NOT NULL DEFAULT '[]',
  recipe_json    TEXT NOT NULL DEFAULT '',
  jar_json       TEXT NOT NULL DEFAULT '',
  capture_jar    INTEGER NOT NULL DEFAULT 1,
  created_at     INTEGER NOT NULL,
  updated_at     INTEGER NOT NULL,
  last_used_at   INTEGER,
  last_refresh_at INTEGER,
  last_error     TEXT NOT NULL DEFAULT '',
  UNIQUE (project_id, name)
);
CREATE INDEX IF NOT EXISTS cred_project ON credential_profiles(project_id);
";

const FOLD_WORKSPACE_PROJECT_CONFIGS: &str = "
INSERT INTO project_configs (project_id, layer, workspace_id, content, sha256, active_rev, updated_at)
SELECT c.project_id, 'project', '', c.content, c.sha256, c.active_rev, c.updated_at
FROM project_configs c
WHERE c.layer = 'project' AND c.workspace_id <> ''
  AND c.rowid = (
    SELECT c2.rowid FROM project_configs c2
    WHERE c2.project_id = c.project_id AND c2.layer = 'project' AND c2.workspace_id <> ''
    ORDER BY COALESCE(c2.active_rev, 0) DESC, c2.updated_at DESC, c2.rowid DESC
    LIMIT 1
  )
ON CONFLICT(project_id, layer, workspace_id) DO UPDATE SET
  content = excluded.content,
  sha256 = excluded.sha256,
  active_rev = excluded.active_rev,
  updated_at = excluded.updated_at
WHERE COALESCE(excluded.active_rev, 0) >= COALESCE(project_configs.active_rev, 0);

DELETE FROM project_configs WHERE layer = 'project' AND workspace_id <> '';
";
