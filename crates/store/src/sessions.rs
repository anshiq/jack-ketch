use rusqlite::params;

use crate::{Change, Context, Result, Store, blank, now};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRow {
    pub id: String,
    pub kind: String,
    pub harness: Option<String>,
    pub client_pid: Option<i64>,
    pub workspace_id: Option<String>,
    pub started_at: i64,
    pub last_seen_at: i64,
}

impl Store {
    pub fn create_session(
        &self,
        id: &str,
        kind: &str,
        harness: Option<&str>,
        client_pid: Option<i64>,
        workspace_id: Option<&str>,
    ) -> Result<()> {
        self.db()
            .execute(
                "INSERT INTO sessions (id, kind, harness, client_pid, workspace_id, started_at, last_seen_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![id, kind, harness, client_pid, blank(workspace_id), now()],
            )
            .context("create session")?;
        self.session_changed(id, false);
        Ok(())
    }

    pub fn heartbeat_session(&self, id: &str) -> Result<()> {
        self.db()
            .execute("UPDATE sessions SET last_seen_at = ?1 WHERE id = ?2 AND closed_at IS NULL", params![now(), id])
            .context("heartbeat session")?;
        self.session_changed(id, false);
        Ok(())
    }

    pub fn close_session(&self, id: &str) -> Result<()> {
        self.db().execute("UPDATE sessions SET closed_at = ?1 WHERE id = ?2", params![now(), id]).context("close session")?;
        self.session_changed(id, true);
        Ok(())
    }

    pub fn update_session(&self, id: &str, harness: Option<&str>, harness_version: Option<&str>, workspace_id: Option<&str>) -> Result<()> {
        self.db()
            .execute(
                "UPDATE sessions SET harness = ?1, harness_version = ?2, workspace_id = ?3 WHERE id = ?4",
                params![blank(harness), blank(harness_version), blank(workspace_id), id],
            )
            .context("update session")?;
        self.session_changed(id, false);
        Ok(())
    }

    pub fn open_sessions(&self, workspace_id: Option<&str>) -> Result<Vec<SessionRow>> {
        let db = self.db();
        let mut statement = db
            .prepare(
                "SELECT id, kind, harness, client_pid, workspace_id, started_at, last_seen_at FROM sessions
                  WHERE closed_at IS NULL AND (?1 IS NULL OR workspace_id = ?1) ORDER BY started_at DESC",
            )
            .context("list sessions")?;
        statement
            .query_map([blank(workspace_id)], |row| {
                Ok(SessionRow {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    harness: row.get(2)?,
                    client_pid: row.get(3)?,
                    workspace_id: row.get(4)?,
                    started_at: row.get(5)?,
                    last_seen_at: row.get(6)?,
                })
            })
            .context("list sessions")?
            .collect::<rusqlite::Result<_>>()
            .context("list sessions")
    }

    fn session_changed(&self, id: &str, closed: bool) {
        self.publish(Change::Session { session_id: id.to_owned(), closed });
    }
}
