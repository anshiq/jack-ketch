use rusqlite::{OptionalExtension, Row, params, params_from_iter};

use crate::{Change, Context, Result, Store, blank, now, ulid};

const WORKSPACE_COLUMNS: &str =
    "id, project_id, path, dev, ino, git_common_dir, git_worktree, branch_hint, confirmed, created_at, last_seen_at, missing_since";
const PROJECT_COLUMNS: &str = "id, name, created_at, updated_at, last_used_at, config_mode, active_rev, deleted_at";
const LIVE_PROJECT: &str = "project_id IN (SELECT id FROM projects WHERE deleted_at IS NULL)";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_used_at: Option<i64>,
    pub config_mode: String,
    pub active_rev: Option<i64>,
    pub deleted_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    pub id: String,
    pub project_id: String,
    pub path: String,
    pub dev: u64,
    pub ino: u64,
    pub git_common_dir: Option<String>,
    pub git_worktree: bool,
    pub branch_hint: Option<String>,
    pub confirmed: bool,
    pub created_at: i64,
    pub last_seen_at: Option<i64>,
    pub missing_since: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewWorkspace<'a> {
    pub project_id: &'a str,
    pub path: &'a str,
    pub dev: u64,
    pub ino: u64,
    pub git_common_dir: Option<&'a str>,
    pub git_worktree: bool,
    pub branch_hint: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Fingerprint {
    pub kind: String,
    pub value: String,
    pub weak: bool,
}

fn workspace(row: &Row<'_>) -> rusqlite::Result<Workspace> {
    Ok(Workspace {
        id: row.get(0)?,
        project_id: row.get(1)?,
        path: row.get(2)?,
        dev: row.get::<_, Option<i64>>(3)?.unwrap_or(0).cast_unsigned(),
        ino: row.get::<_, Option<i64>>(4)?.unwrap_or(0).cast_unsigned(),
        git_common_dir: row.get(5)?,
        git_worktree: row.get::<_, Option<i64>>(6)?.is_some_and(|flag| flag != 0),
        branch_hint: row.get(7)?,
        confirmed: row.get::<_, Option<i64>>(8)?.is_none_or(|flag| flag != 0),
        created_at: row.get::<_, Option<i64>>(9)?.unwrap_or(0),
        last_seen_at: row.get(10)?,
        missing_since: row.get(11)?,
    })
}

fn project(row: &Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        created_at: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
        updated_at: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
        last_used_at: row.get(4)?,
        config_mode: row.get(5)?,
        active_rev: row.get(6)?,
        deleted_at: row.get(7)?,
    })
}

impl Store {
    pub fn create_project(&self, name: &str) -> Result<Project> {
        let id = format!("proj_{}", ulid());
        let name = if name.is_empty() { id.clone() } else { name.to_owned() };
        let now = now();
        self.db()
            .execute(
                "INSERT INTO projects (id, name, created_at, updated_at, last_used_at, config_mode) VALUES (?1, ?2, ?3, ?3, ?3, 'import')",
                params![id, name, now],
            )
            .context("create project")?;
        Ok(Project {
            id,
            name,
            created_at: now,
            updated_at: now,
            last_used_at: Some(now),
            config_mode: "import".into(),
            active_rev: None,
            deleted_at: None,
        })
    }

    pub fn project(&self, id: &str) -> Result<Option<Project>> {
        self.db()
            .query_row(&format!("SELECT {PROJECT_COLUMNS} FROM projects WHERE id = ?1"), [id], project)
            .optional()
            .context("get project")
    }

    pub fn project_by_name(&self, name: &str) -> Result<Option<Project>> {
        self.db()
            .query_row(&format!("SELECT {PROJECT_COLUMNS} FROM projects WHERE name = ?1 AND deleted_at IS NULL"), [name], project)
            .optional()
            .context("get project by name")
    }

    pub fn projects(&self) -> Result<Vec<Project>> {
        let db = self.db();
        let mut statement =
            db.prepare(&format!("SELECT {PROJECT_COLUMNS} FROM projects WHERE deleted_at IS NULL")).context("list projects")?;
        statement.query_map([], project).context("list projects")?.collect::<rusqlite::Result<_>>().context("list projects")
    }

    pub fn rename_project(&self, id: &str, name: &str) -> Result<()> {
        self.db()
            .execute("UPDATE projects SET name = ?1, updated_at = ?2 WHERE id = ?3", params![name, now(), id])
            .context("rename project")?;
        Ok(())
    }

    pub fn forget_project(&self, id: &str) -> Result<()> {
        self.db().execute("UPDATE projects SET deleted_at = ?1 WHERE id = ?2", params![now(), id]).context("forget project")?;
        Ok(())
    }

    pub fn touch_project(&self, id: &str) -> Result<()> {
        self.db()
            .execute("UPDATE projects SET last_used_at = ?1, updated_at = ?1 WHERE id = ?2", params![now(), id])
            .context("touch project")?;
        Ok(())
    }

    pub fn create_workspace(&self, new: &NewWorkspace<'_>) -> Result<Workspace> {
        let id = format!("ws_{}", ulid());
        let now = now();
        let db = self.db();
        db.execute(
            "UPDATE workspaces SET path = path || '#stale:' || id WHERE path = ?1
               AND (missing_since IS NOT NULL OR project_id IN (SELECT id FROM projects WHERE deleted_at IS NOT NULL))",
            [new.path],
        )
        .context("retire stale workspace")?;
        db.execute(
            "INSERT INTO workspaces (id, project_id, path, dev, ino, git_common_dir, git_worktree, branch_hint, confirmed, created_at, last_seen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9, ?9)",
            params![
                id,
                new.project_id,
                new.path,
                new.dev.cast_signed(),
                new.ino.cast_signed(),
                blank(new.git_common_dir),
                i64::from(new.git_worktree),
                blank(new.branch_hint),
                now
            ],
        )
        .context("create workspace")?;
        Ok(Workspace {
            id,
            project_id: new.project_id.to_owned(),
            path: new.path.to_owned(),
            dev: new.dev,
            ino: new.ino,
            git_common_dir: blank(new.git_common_dir).map(str::to_owned),
            git_worktree: new.git_worktree,
            branch_hint: blank(new.branch_hint).map(str::to_owned),
            confirmed: true,
            created_at: now,
            last_seen_at: Some(now),
            missing_since: None,
        })
    }

    pub fn workspace(&self, id: &str) -> Result<Option<Workspace>> {
        self.db()
            .query_row(&format!("SELECT {WORKSPACE_COLUMNS} FROM workspaces WHERE id = ?1"), [id], workspace)
            .optional()
            .context("get workspace")
    }

    pub fn workspace_at_path(&self, path: &str) -> Result<Option<Workspace>> {
        self.db()
            .query_row(
                &format!("SELECT {WORKSPACE_COLUMNS} FROM workspaces WHERE path = ?1 AND missing_since IS NULL AND {LIVE_PROJECT}"),
                [path],
                workspace,
            )
            .optional()
            .context("resolve workspace")
    }

    pub fn workspace_by_dev_ino(&self, dev: u64, ino: u64) -> Result<Option<Workspace>> {
        self.db()
            .query_row(
                &format!("SELECT {WORKSPACE_COLUMNS} FROM workspaces WHERE dev = ?1 AND ino = ?2 AND missing_since IS NULL AND {LIVE_PROJECT} LIMIT 1"),
                params![dev.cast_signed(), ino.cast_signed()],
                workspace,
            )
            .optional()
            .context("find workspace by dev/ino")
    }

    pub fn workspaces_by_git_common(&self, common: &str) -> Result<Vec<Workspace>> {
        if common.is_empty() {
            return Ok(Vec::new());
        }
        self.workspaces_where(&format!("git_common_dir = ?1 AND missing_since IS NULL AND {LIVE_PROJECT}"), [common])
    }

    pub fn workspaces(&self, project_id: &str) -> Result<Vec<Workspace>> {
        self.workspaces_where("project_id = ?1 AND missing_since IS NULL", [project_id])
    }

    pub fn missing_workspace_ids(&self) -> Result<Vec<String>> {
        let db = self.db();
        let mut statement = db.prepare("SELECT id FROM workspaces WHERE missing_since IS NOT NULL").context("gc")?;
        statement.query_map([], |row| row.get(0)).context("gc")?.collect::<rusqlite::Result<_>>().context("gc")
    }

    fn workspaces_where(&self, filter: &str, args: impl rusqlite::Params) -> Result<Vec<Workspace>> {
        let db = self.db();
        let mut statement = db.prepare(&format!("SELECT {WORKSPACE_COLUMNS} FROM workspaces WHERE {filter}")).context("list workspaces")?;
        statement.query_map(args, workspace).context("list workspaces")?.collect::<rusqlite::Result<_>>().context("list workspaces")
    }

    pub fn touch_workspace(&self, id: &str) -> Result<()> {
        self.db().execute("UPDATE workspaces SET last_seen_at = ?1 WHERE id = ?2", params![now(), id]).context("touch workspace")?;
        Ok(())
    }

    pub fn update_workspace_path(&self, id: &str, path: &str, dev: u64, ino: u64, git_common_dir: Option<&str>) -> Result<()> {
        self.db()
            .execute(
                "UPDATE workspaces SET path = ?1, dev = ?2, ino = ?3, git_common_dir = ?4, last_seen_at = ?5, missing_since = NULL WHERE id = ?6",
                params![path, dev.cast_signed(), ino.cast_signed(), blank(git_common_dir), now(), id],
            )
            .context("update workspace path")?;
        Ok(())
    }

    pub fn mark_workspace_missing(&self, id: &str) -> Result<()> {
        self.db()
            .execute("UPDATE workspaces SET missing_since = ?1 WHERE id = ?2 AND missing_since IS NULL", params![now(), id])
            .context("mark workspace missing")?;
        Ok(())
    }

    pub fn add_fingerprint(&self, project_id: &str, kind: &str, value: &str, weak: bool) -> Result<()> {
        self.db()
            .execute(
                "INSERT OR REPLACE INTO project_fingerprints (project_id, kind, value, weak) VALUES (?1, ?2, ?3, ?4)",
                params![project_id, kind, value, weak],
            )
            .context("add fingerprint")?;
        Ok(())
    }

    pub fn projects_by_fingerprints(&self, fingerprints: &[Fingerprint]) -> Result<Vec<Project>> {
        let values = |kind: &str| -> Vec<&str> { fingerprints.iter().filter(|f| f.kind == kind).map(|f| f.value.as_str()).collect() };
        let roots = values("root_commit");
        let remotes = values("remote");
        let root_projects = self.projects_with("root_commit", &roots)?;
        let remote_projects = self.projects_with("remote", &remotes)?;
        let mut matched: Vec<String> = if roots.is_empty() {
            remote_projects.clone()
        } else {
            let mut kept = Vec::new();
            for id in root_projects {
                if remotes.is_empty() || remote_projects.contains(&id) || !self.has_remote(&id)? {
                    kept.push(id);
                }
            }
            kept
        };
        matched.sort();
        matched.dedup();
        let mut out = Vec::new();
        for id in matched {
            if let Some(found) = self.project(&id)?.filter(|project| project.deleted_at.is_none()) {
                out.push(found);
            }
        }
        Ok(out)
    }

    fn projects_with(&self, kind: &str, values: &[&str]) -> Result<Vec<String>> {
        if values.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = vec!["?"; values.len()].join(",");
        let sql = format!("SELECT DISTINCT project_id FROM project_fingerprints WHERE kind = ? AND value IN ({placeholders})");
        let db = self.db();
        let mut statement = db.prepare(&sql).context("match fingerprints")?;
        let args = std::iter::once(kind).chain(values.iter().copied());
        statement
            .query_map(params_from_iter(args), |row| row.get(0))
            .context("match fingerprints")?
            .collect::<rusqlite::Result<_>>()
            .context("match fingerprints")
    }

    fn has_remote(&self, project_id: &str) -> Result<bool> {
        let count: i64 = self
            .db()
            .query_row("SELECT COUNT(*) FROM project_fingerprints WHERE project_id = ?1 AND kind = 'remote'", [project_id], |row| {
                row.get(0)
            })
            .context("count remotes")?;
        Ok(count > 0)
    }

    pub(crate) fn project_changed(&self, project_id: &str) {
        self.publish(Change::Project { project_id: project_id.to_owned() });
    }
}
