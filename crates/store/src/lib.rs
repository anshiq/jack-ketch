mod activity;
mod config;
mod credentials;
mod ids;
mod processes;
mod projects;
mod schema;
mod sessions;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension};
use tokio::sync::broadcast;

pub use activity::{AuditRow, EventQuery, EventRow, NewAudit, NewEvent};
pub use config::{ConfigRevision, ConfigSync, NewRevision, StoredConfig};
pub use credentials::CredentialRow;
pub use ids::ulid;
pub use processes::{InstanceRow, NewProcess, ProcessRow};
pub use projects::{Fingerprint, NewWorkspace, Project, Workspace};
pub use sessions::SessionRow;

const CHANGE_CAPACITY: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("state.db {context}: {source}")]
    Sqlite {
        context: &'static str,
        #[source]
        source: rusqlite::Error,
    },
    #[error("{0} not found")]
    NotFound(&'static str),
    #[error("{0}")]
    Conflict(String),
    #[error("state.db {context}: {message}")]
    Io { context: &'static str, message: String },
}

pub type Result<T> = std::result::Result<T, StoreError>;

pub(crate) trait Context<T> {
    fn context(self, context: &'static str) -> Result<T>;
}

impl<T> Context<T> for rusqlite::Result<T> {
    fn context(self, context: &'static str) -> Result<T> {
        self.map_err(|source| StoreError::Sqlite { context, source })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Event(EventRow),
    Audit(AuditRow),
    Project { project_id: String },
    Proposal { project_id: String },
    Session { session_id: String, closed: bool },
}

pub struct Store {
    path: PathBuf,
    connection: Mutex<Connection>,
    changes: broadcast::Sender<Change>,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            create_private_dir(parent)?;
        }
        let mut connection = Connection::open(&path).context("open")?;
        connection
            .execute_batch("PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")
            .context("configure")?;
        migrate(&mut connection)?;
        Ok(Self { path, connection: Mutex::new(connection), changes: broadcast::Sender::new(CHANGE_CAPACITY) })
    }

    pub fn open_in_memory() -> Result<Self> {
        let mut connection = Connection::open_in_memory().context("open")?;
        connection.execute_batch("PRAGMA foreign_keys=ON;").context("configure")?;
        migrate(&mut connection)?;
        Ok(Self { path: PathBuf::new(), connection: Mutex::new(connection), changes: broadcast::Sender::new(CHANGE_CAPACITY) })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn db(&self) -> MutexGuard<'_, Connection> {
        self.connection.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn watch(&self) -> broadcast::Receiver<Change> {
        self.changes.subscribe()
    }

    pub(crate) fn publish(&self, change: Change) {
        let _ = self.changes.send(change);
    }

    pub fn schema_version(&self) -> Result<i64> {
        self.db().query_row("SELECT COALESCE(MAX(version), 0) FROM schema_migrations", [], |row| row.get(0)).context("schema version")
    }

    pub fn backup_to(&self, destination: impl AsRef<Path>) -> Result<()> {
        let destination = destination.as_ref();
        if let Some(parent) = destination.parent() {
            create_private_dir(parent)?;
        }
        let target = destination.to_str().ok_or(StoreError::Io { context: "backup", message: "path is not valid UTF-8".into() })?;
        self.db().execute("VACUUM INTO ?1", [target]).context("backup")?;
        Ok(())
    }

    pub fn checkpoint(&self) -> Result<()> {
        self.db().query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).optional().context("checkpoint")?;
        Ok(())
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        self.db().query_row("SELECT value_json FROM settings WHERE key=?1", [key], |row| row.get(0)).optional().context("get setting")
    }

    pub fn set_setting(&self, key: &str, value_json: &str) -> Result<()> {
        self.db()
            .execute(
                "INSERT INTO settings (key, value_json, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json, updated_at=excluded.updated_at",
                rusqlite::params![key, value_json, now()],
            )
            .context("set setting")?;
        Ok(())
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = self.checkpoint();
    }
}

fn migrate(connection: &mut Connection) -> Result<()> {
    connection
        .execute_batch("CREATE TABLE IF NOT EXISTS schema_migrations (version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL)")
        .context("create migrations table")?;
    let tx = connection.transaction().context("begin migrations")?;
    let current: i64 =
        tx.query_row("SELECT COALESCE(MAX(version), 0) FROM schema_migrations", [], |row| row.get(0)).context("read version")?;
    for version in current + 1..=schema::LATEST {
        tx.execute_batch(schema::migration(version)).context("apply migration")?;
        tx.execute("INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)", [version, now()]).context("record migration")?;
    }
    tx.commit().context("commit migrations")
}

fn create_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|err| StoreError::Io { context: "create directory", message: err.to_string() })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

pub(crate) fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

pub(crate) fn blank(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty())
}
