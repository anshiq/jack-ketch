use rusqlite::{OptionalExtension, Row, params};

use crate::{Context, Result, Store, blank, now, ulid};

const PROCESS_COLUMNS: &str = "id, workspace_id, app, spec_json, lifetime, restart_policy, started_by_session, config_rev, created_at";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessRow {
    pub id: String,
    pub workspace_id: String,
    pub app: Option<String>,
    pub spec_json: String,
    pub lifetime: String,
    pub restart_policy: String,
    pub started_by: Option<String>,
    pub config_rev: Option<i64>,
    pub created_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewProcess<'a> {
    pub id: &'a str,
    pub workspace_id: &'a str,
    pub app: Option<&'a str>,
    pub spec_json: &'a str,
    pub lifetime: Option<&'a str>,
    pub restart_policy: &'a str,
    pub started_by: Option<&'a str>,
    pub config_rev: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceRow {
    pub id: String,
    pub process_id: String,
    pub pid: Option<i64>,
    pub pgid: Option<i64>,
    pub status: String,
    pub started_at: i64,
}

fn process(row: &Row<'_>) -> rusqlite::Result<ProcessRow> {
    Ok(ProcessRow {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        app: row.get(2)?,
        spec_json: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
        lifetime: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
        restart_policy: row.get::<_, Option<String>>(5)?.unwrap_or_default(),
        started_by: row.get(6)?,
        config_rev: row.get(7)?,
        created_at: row.get(8)?,
    })
}

impl Store {
    pub fn create_process(&self, new: &NewProcess<'_>) -> Result<ProcessRow> {
        let lifetime = blank(new.lifetime).unwrap_or("persistent");
        let now = now();
        self.db()
            .execute(
                "INSERT INTO processes (id, workspace_id, app, spec_json, lifetime, restart_policy, started_by_session, config_rev, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![new.id, new.workspace_id, blank(new.app), new.spec_json, lifetime, new.restart_policy, blank(new.started_by), new.config_rev, now],
            )
            .context("create process")?;
        Ok(ProcessRow {
            id: new.id.to_owned(),
            workspace_id: new.workspace_id.to_owned(),
            app: blank(new.app).map(str::to_owned),
            spec_json: new.spec_json.to_owned(),
            lifetime: lifetime.to_owned(),
            restart_policy: new.restart_policy.to_owned(),
            started_by: blank(new.started_by).map(str::to_owned),
            config_rev: new.config_rev,
            created_at: now,
        })
    }

    pub fn update_process_origin(&self, id: &str, app: Option<&str>, spec_json: &str) -> Result<()> {
        self.db()
            .execute("UPDATE processes SET app = ?1, spec_json = ?2 WHERE id = ?3", params![blank(app), spec_json, id])
            .context("update process origin")?;
        Ok(())
    }

    pub fn remove_process(&self, id: &str) -> Result<()> {
        self.db().execute("UPDATE processes SET removed_at = ?1 WHERE id = ?2", params![now(), id]).context("remove process")?;
        Ok(())
    }

    pub fn process(&self, id: &str) -> Result<Option<ProcessRow>> {
        self.db()
            .query_row(&format!("SELECT {PROCESS_COLUMNS} FROM processes WHERE id = ?1 AND removed_at IS NULL"), [id], process)
            .optional()
            .context("get process")
    }

    pub fn processes(&self, workspace_id: &str) -> Result<Vec<ProcessRow>> {
        self.processes_where("workspace_id = ?1 AND removed_at IS NULL ORDER BY created_at DESC", workspace_id)
    }

    pub fn session_processes(&self, session_id: &str) -> Result<Vec<ProcessRow>> {
        self.processes_where("started_by_session = ?1 AND lifetime = 'session' AND removed_at IS NULL", session_id)
    }

    fn processes_where(&self, filter: &str, value: &str) -> Result<Vec<ProcessRow>> {
        let db = self.db();
        let mut statement = db.prepare(&format!("SELECT {PROCESS_COLUMNS} FROM processes WHERE {filter}")).context("list processes")?;
        statement.query_map([value], process).context("list processes")?.collect::<rusqlite::Result<_>>().context("list processes")
    }

    pub fn create_instance(&self, process_id: &str, pid: Option<i64>, pgid: Option<i64>, status: &str) -> Result<InstanceRow> {
        let id = format!("run_{}", ulid());
        let now = now();
        self.db()
            .execute(
                "INSERT INTO instances (id, process_id, pid, pgid, status, started_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![id, process_id, pid, pgid, status, now],
            )
            .context("create instance")?;
        Ok(InstanceRow { id, process_id: process_id.to_owned(), pid, pgid, status: status.to_owned(), started_at: now })
    }

    pub fn mark_instance_exited(&self, id: &str, reason: &str) -> Result<()> {
        self.db()
            .execute(
                "UPDATE instances SET exited_at = ?1, exit_reason = ?2,
                   status = CASE WHEN status IN ('starting','running','ready','orphaned') THEN 'exited' ELSE status END
                 WHERE id = ?3 AND exited_at IS NULL",
                params![now(), reason, id],
            )
            .context("mark instance exited")?;
        Ok(())
    }

    pub fn live_instances(&self) -> Result<Vec<InstanceRow>> {
        let db = self.db();
        let mut statement = db
            .prepare("SELECT id, process_id, pid, pgid, status, started_at FROM instances WHERE exited_at IS NULL ORDER BY started_at DESC")
            .context("live instances")?;
        statement
            .query_map([], |row| {
                Ok(InstanceRow {
                    id: row.get(0)?,
                    process_id: row.get(1)?,
                    pid: row.get(2)?,
                    pgid: row.get(3)?,
                    status: row.get(4)?,
                    started_at: row.get(5)?,
                })
            })
            .context("live instances")?
            .collect::<rusqlite::Result<_>>()
            .context("live instances")
    }
}
