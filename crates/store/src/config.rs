use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};

use crate::{Change, Context, Result, Store, blank, now};

const REVISION_COLUMNS: &str = "id, project_id, layer, content, sha256, valid, errors_json, source, session_id, message, created_at";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigRevision {
    pub id: i64,
    pub project_id: String,
    pub layer: String,
    pub content: String,
    pub sha256: String,
    pub valid: bool,
    pub errors: Option<String>,
    pub source: String,
    pub session_id: Option<String>,
    pub message: Option<String>,
    pub created_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewRevision<'a> {
    pub project_id: &'a str,
    pub layer: &'a str,
    pub content: &'a str,
    pub sha256: &'a str,
    pub valid: bool,
    pub errors: Option<&'a str>,
    pub source: &'a str,
    pub session_id: Option<&'a str>,
    pub message: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredConfig {
    pub content: String,
    pub active_rev: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigSync {
    pub project_id: String,
    pub run_signature: String,
    pub auto_apps_json: String,
    pub proposal_json: Option<String>,
    pub proposal_created_at: Option<i64>,
    pub updated_at: Option<i64>,
}

fn revision(row: &Row<'_>) -> rusqlite::Result<ConfigRevision> {
    Ok(ConfigRevision {
        id: row.get(0)?,
        project_id: row.get(1)?,
        layer: row.get(2)?,
        content: row.get(3)?,
        sha256: row.get(4)?,
        valid: row.get::<_, i64>(5)? != 0,
        errors: row.get(6)?,
        source: row.get(7)?,
        session_id: row.get(8)?,
        message: row.get(9)?,
        created_at: row.get(10)?,
    })
}

fn insert_revision(connection: &Connection, new: &NewRevision<'_>, layer: &str, created_at: i64) -> rusqlite::Result<i64> {
    connection.execute(
        "INSERT INTO config_revisions (project_id, layer, content, sha256, valid, errors_json, source, session_id, message, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            new.project_id,
            layer,
            new.content,
            new.sha256,
            i64::from(new.valid),
            blank(new.errors),
            new.source,
            blank(new.session_id),
            blank(new.message),
            created_at
        ],
    )?;
    Ok(connection.last_insert_rowid())
}

impl Store {
    pub fn add_revision(&self, new: &NewRevision<'_>) -> Result<i64> {
        let id = insert_revision(&self.db(), new, new.layer, now()).context("add revision")?;
        self.project_changed(new.project_id);
        Ok(id)
    }

    pub fn revisions(&self, project_id: &str, layer: Option<&str>, limit: usize) -> Result<Vec<ConfigRevision>> {
        let limit = if limit == 0 { 50 } else { limit };
        let mut sql = format!("SELECT {REVISION_COLUMNS} FROM config_revisions WHERE project_id = ?");
        let mut args = vec![Value::from(project_id.to_owned())];
        if let Some(layer) = blank(layer) {
            sql.push_str(" AND layer = ?");
            args.push(Value::from(layer.to_owned()));
        }
        sql.push_str(" ORDER BY id DESC LIMIT ?");
        args.push(Value::from(i64::try_from(limit).unwrap_or(50)));
        let db = self.db();
        let mut statement = db.prepare(&sql).context("list revisions")?;
        statement
            .query_map(params_from_iter(args), revision)
            .context("list revisions")?
            .collect::<rusqlite::Result<_>>()
            .context("list revisions")
    }

    pub fn revision(&self, id: i64) -> Result<Option<ConfigRevision>> {
        self.db()
            .query_row(&format!("SELECT {REVISION_COLUMNS} FROM config_revisions WHERE id = ?1"), [id], revision)
            .optional()
            .context("get revision")
    }

    pub fn set_active_revision(&self, project_id: &str, rev: i64) -> Result<()> {
        self.db()
            .execute("UPDATE projects SET active_rev = ?1, updated_at = ?2 WHERE id = ?3", params![rev, now(), project_id])
            .context("set active revision")?;
        Ok(())
    }

    pub fn config(&self, project_id: &str, layer: &str, workspace_id: &str) -> Result<Option<StoredConfig>> {
        self.db()
            .query_row(
                "SELECT content, active_rev FROM project_configs WHERE project_id = ?1 AND layer = ?2 AND workspace_id = ?3",
                params![project_id, layer, workspace_id],
                |row| Ok(StoredConfig { content: row.get(0)?, active_rev: row.get(1)? }),
            )
            .optional()
            .context("get config")
    }

    pub fn put_config(&self, new: &NewRevision<'_>, workspace_id: &str) -> Result<i64> {
        let (layer, workspace_id) = if new.layer == "workspace" { ("workspace", workspace_id) } else { ("project", "") };
        let now = now();
        let rev = {
            let mut db = self.db();
            let tx = db.transaction().context("put config")?;
            let rev = insert_revision(&tx, new, layer, now).context("put config revision")?;
            tx.execute(
                "INSERT INTO project_configs (project_id, layer, workspace_id, content, sha256, active_rev, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(project_id, layer, workspace_id) DO UPDATE SET
                   content = excluded.content, sha256 = excluded.sha256, active_rev = excluded.active_rev, updated_at = excluded.updated_at",
                params![new.project_id, layer, workspace_id, new.content, new.sha256, rev, now],
            )
            .context("put config content")?;
            tx.execute("UPDATE projects SET active_rev = ?1, updated_at = ?2 WHERE id = ?3", params![rev, now, new.project_id])
                .context("put config active")?;
            tx.commit().context("put config commit")?;
            rev
        };
        self.project_changed(new.project_id);
        Ok(rev)
    }

    pub fn config_sync(&self, project_id: &str) -> Result<ConfigSync> {
        let found = self
            .db()
            .query_row(
                "SELECT run_signature, auto_apps_json, proposal_json, proposal_created_at, updated_at FROM project_config_sync WHERE project_id = ?1",
                [project_id],
                |row| {
                    Ok(ConfigSync {
                        project_id: project_id.to_owned(),
                        run_signature: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                        auto_apps_json: row.get::<_, Option<String>>(1)?.filter(|json| !json.is_empty()).unwrap_or_else(|| "{}".into()),
                        proposal_json: row.get(2)?,
                        proposal_created_at: row.get(3)?,
                        updated_at: row.get(4)?,
                    })
                },
            )
            .optional()
            .context("get config sync")?;
        Ok(found.unwrap_or_else(|| ConfigSync {
            project_id: project_id.to_owned(),
            run_signature: String::new(),
            auto_apps_json: "{}".into(),
            proposal_json: None,
            proposal_created_at: None,
            updated_at: None,
        }))
    }

    pub fn put_config_sync(&self, project_id: &str, run_signature: &str, auto_apps_json: &str) -> Result<()> {
        let auto_apps_json = if auto_apps_json.is_empty() { "{}" } else { auto_apps_json };
        self.db()
            .execute(
                "INSERT INTO project_config_sync (project_id, run_signature, auto_apps_json, updated_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(project_id) DO UPDATE SET run_signature = excluded.run_signature, auto_apps_json = excluded.auto_apps_json, updated_at = excluded.updated_at",
                params![project_id, run_signature, auto_apps_json, now()],
            )
            .context("put config sync")?;
        Ok(())
    }

    pub fn set_proposal(&self, project_id: &str, proposal_json: &str) -> Result<()> {
        self.db()
            .execute(
                "INSERT INTO project_config_sync (project_id, run_signature, auto_apps_json, proposal_json, proposal_created_at, updated_at)
                 VALUES (?1, '', '{}', ?2, ?3, ?3)
                 ON CONFLICT(project_id) DO UPDATE SET proposal_json = excluded.proposal_json,
                   proposal_created_at = excluded.proposal_created_at, updated_at = excluded.updated_at",
                params![project_id, proposal_json, now()],
            )
            .context("set proposal")?;
        self.publish(Change::Proposal { project_id: project_id.to_owned() });
        Ok(())
    }

    pub fn clear_proposal(&self, project_id: &str) -> Result<()> {
        self.db()
            .execute(
                "UPDATE project_config_sync SET proposal_json = NULL, proposal_created_at = NULL, updated_at = ?1 WHERE project_id = ?2",
                params![now(), project_id],
            )
            .context("clear proposal")?;
        self.publish(Change::Proposal { project_id: project_id.to_owned() });
        Ok(())
    }
}
