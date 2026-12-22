use rusqlite::types::Value;
use rusqlite::{Row, params, params_from_iter};

use crate::{Change, Context, Result, Store, blank, now};

const EVENT_COLUMNS: &str = "id, ts, type, project_id, workspace_id, process_id, instance_id, session_id, payload_json";
const AUDIT_COLUMNS: &str = "id, ts, session_id, harness, project_id, workspace_id, action, args_json, result, duration_ms";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventRow {
    pub id: i64,
    pub ts: i64,
    pub kind: String,
    pub project_id: Option<String>,
    pub workspace_id: Option<String>,
    pub process_id: Option<String>,
    pub instance_id: Option<String>,
    pub session_id: Option<String>,
    pub payload: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewEvent<'a> {
    pub ts: i64,
    pub kind: &'a str,
    pub project_id: Option<&'a str>,
    pub workspace_id: Option<&'a str>,
    pub process_id: Option<&'a str>,
    pub instance_id: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub payload: Option<&'a str>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventQuery {
    pub workspace_id: Option<String>,
    pub process_id: Option<String>,
    pub since: i64,
    pub before: Option<i64>,
    pub kinds: Vec<String>,
    pub limit: usize,
    pub descending: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuditRow {
    pub id: i64,
    pub ts: i64,
    pub session_id: Option<String>,
    pub harness: Option<String>,
    pub project_id: Option<String>,
    pub workspace_id: Option<String>,
    pub action: String,
    pub args: Option<String>,
    pub result: String,
    pub duration_ms: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewAudit<'a> {
    pub session_id: Option<&'a str>,
    pub harness: Option<&'a str>,
    pub project_id: Option<&'a str>,
    pub workspace_id: Option<&'a str>,
    pub action: &'a str,
    pub args: Option<&'a str>,
    pub result: &'a str,
    pub duration_ms: i64,
}

fn event(row: &Row<'_>) -> rusqlite::Result<EventRow> {
    Ok(EventRow {
        id: row.get(0)?,
        ts: row.get(1)?,
        kind: row.get(2)?,
        project_id: row.get(3)?,
        workspace_id: row.get(4)?,
        process_id: row.get(5)?,
        instance_id: row.get(6)?,
        session_id: row.get(7)?,
        payload: row.get(8)?,
    })
}

fn audit(row: &Row<'_>) -> rusqlite::Result<AuditRow> {
    Ok(AuditRow {
        id: row.get(0)?,
        ts: row.get(1)?,
        session_id: row.get(2)?,
        harness: row.get(3)?,
        project_id: row.get(4)?,
        workspace_id: row.get(5)?,
        action: row.get(6)?,
        args: row.get(7)?,
        result: row.get(8)?,
        duration_ms: row.get(9)?,
    })
}

fn owned(value: Option<&str>) -> Option<String> {
    blank(value).map(str::to_owned)
}

impl Store {
    pub fn append_event(&self, new: &NewEvent<'_>) -> Result<i64> {
        let id = {
            let db = self.db();
            db.execute(
                "INSERT INTO events (ts, type, project_id, workspace_id, process_id, instance_id, session_id, payload_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    new.ts,
                    new.kind,
                    blank(new.project_id),
                    blank(new.workspace_id),
                    blank(new.process_id),
                    blank(new.instance_id),
                    blank(new.session_id),
                    blank(new.payload)
                ],
            )
            .context("append event")?;
            db.last_insert_rowid()
        };
        self.publish(Change::Event(EventRow {
            id,
            ts: new.ts,
            kind: new.kind.to_owned(),
            project_id: owned(new.project_id),
            workspace_id: owned(new.workspace_id),
            process_id: owned(new.process_id),
            instance_id: owned(new.instance_id),
            session_id: owned(new.session_id),
            payload: owned(new.payload),
        }));
        Ok(id)
    }

    pub fn query_events(&self, query: &EventQuery) -> Result<Vec<EventRow>> {
        let limit = if query.limit == 0 { 100 } else { query.limit.min(2000) };
        let mut sql = format!("SELECT {EVENT_COLUMNS} FROM events WHERE id > ?");
        let mut args = vec![Value::from(query.since)];
        if let Some(before) = query.before.filter(|before| *before > 0) {
            sql.push_str(" AND id < ?");
            args.push(Value::from(before));
        }
        if let Some(workspace) = query.workspace_id.as_deref().filter(|value| !value.is_empty()) {
            sql.push_str(" AND workspace_id = ?");
            args.push(Value::from(workspace.to_owned()));
        }
        if let Some(process) = query.process_id.as_deref().filter(|value| !value.is_empty()) {
            sql.push_str(" AND process_id = ?");
            args.push(Value::from(process.to_owned()));
        }
        if !query.kinds.is_empty() {
            sql.push_str(&format!(" AND type IN ({})", vec!["?"; query.kinds.len()].join(",")));
            args.extend(query.kinds.iter().cloned().map(Value::from));
        }
        sql.push_str(if query.descending { " ORDER BY id DESC LIMIT ?" } else { " ORDER BY id ASC LIMIT ?" });
        args.push(Value::from(i64::try_from(limit).unwrap_or(2000)));
        let db = self.db();
        let mut statement = db.prepare(&sql).context("query events")?;
        statement.query_map(params_from_iter(args), event).context("query events")?.collect::<rusqlite::Result<_>>().context("query events")
    }

    pub fn latest_event_id(&self) -> Result<i64> {
        self.db().query_row("SELECT COALESCE(MAX(id), 0) FROM events", [], |row| row.get(0)).context("latest event")
    }

    pub fn prune_events(&self, before_nanos: i64) -> Result<usize> {
        self.db().execute("DELETE FROM events WHERE ts < ?1", [before_nanos]).context("prune events")
    }

    pub fn append_audit(&self, new: &NewAudit<'_>) -> Result<i64> {
        let ts = now();
        let id = {
            let db = self.db();
            db.execute(
                "INSERT INTO audit (ts, session_id, harness, project_id, workspace_id, action, args_json, result, duration_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    ts,
                    blank(new.session_id),
                    blank(new.harness),
                    blank(new.project_id),
                    blank(new.workspace_id),
                    new.action,
                    blank(new.args),
                    new.result,
                    new.duration_ms
                ],
            )
            .context("append audit")?;
            db.last_insert_rowid()
        };
        self.publish(Change::Audit(AuditRow {
            id,
            ts,
            session_id: owned(new.session_id),
            harness: owned(new.harness),
            project_id: owned(new.project_id),
            workspace_id: owned(new.workspace_id),
            action: new.action.to_owned(),
            args: owned(new.args),
            result: new.result.to_owned(),
            duration_ms: Some(new.duration_ms),
        }));
        Ok(id)
    }

    pub fn audit(&self, workspace_id: Option<&str>, limit: usize) -> Result<Vec<AuditRow>> {
        let limit = if limit == 0 || limit > 500 { 100 } else { limit };
        let db = self.db();
        let mut statement = db
            .prepare(&format!("SELECT {AUDIT_COLUMNS} FROM audit WHERE (?1 IS NULL OR workspace_id = ?1) ORDER BY id DESC LIMIT ?2"))
            .context("list audit")?;
        statement
            .query_map(params![blank(workspace_id), i64::try_from(limit).unwrap_or(100)], audit)
            .context("list audit")?
            .collect::<rusqlite::Result<_>>()
            .context("list audit")
    }

    pub fn audit_after(&self, workspace_id: Option<&str>, after: i64, limit: usize) -> Result<Vec<AuditRow>> {
        let limit = if limit == 0 || limit > 1000 { 500 } else { limit };
        let db = self.db();
        let mut statement = db
            .prepare(&format!(
                "SELECT {AUDIT_COLUMNS} FROM audit WHERE id > ?1 AND (?2 IS NULL OR workspace_id = ?2) ORDER BY id ASC LIMIT ?3"
            ))
            .context("list audit")?;
        statement
            .query_map(params![after, blank(workspace_id), i64::try_from(limit).unwrap_or(500)], audit)
            .context("list audit")?
            .collect::<rusqlite::Result<_>>()
            .context("list audit")
    }

    pub fn latest_audit_id(&self) -> Result<i64> {
        self.db().query_row("SELECT COALESCE(MAX(id), 0) FROM audit", [], |row| row.get(0)).context("latest audit")
    }

    pub fn prune_audit(&self, before_seconds: i64) -> Result<usize> {
        self.db().execute("DELETE FROM audit WHERE ts < ?1", [before_seconds]).context("prune audit")
    }
}
