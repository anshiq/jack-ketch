use std::path::{Path, PathBuf};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use jiff::Timestamp;
use jk_logs::{Entry, InstanceRecord, Query, Sink, SinkError, Stream, StreamFilter};
use rusqlite::{Connection, OptionalExtension, params};

use crate::worker::{Batcher, Offer};

const QUEUE: usize = 4096;
const BATCH: usize = 500;
const FLUSH_EVERY: Duration = Duration::from_millis(200);
const QUERY_LIMIT: usize = 10_000;
const RETAIN_DELETE_ROWS: i64 = 100;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS entries(
  process_id TEXT NOT NULL,
  id         INTEGER NOT NULL,
  ts         INTEGER NOT NULL,
  stream     TEXT NOT NULL,
  line       TEXT NOT NULL,
  PRIMARY KEY(process_id, id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS instances(
  process_id  TEXT NOT NULL,
  instance_id TEXT NOT NULL,
  command     TEXT NOT NULL,
  workdir     TEXT NOT NULL,
  profile     TEXT NOT NULL,
  started_at  INTEGER NOT NULL,
  pid         INTEGER,
  exited_at   INTEGER,
  exit_code   INTEGER,
  PRIMARY KEY(process_id, instance_id)
) WITHOUT ROWID;
";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Retention {
    pub max_age: Option<Duration>,
    pub max_bytes: Option<u64>,
}

enum Item {
    Entry(String, Entry),
    Instance(InstanceRecord),
    Delete(String, SyncSender<Result<(), SinkError>>),
    Barrier(SyncSender<()>),
}

pub struct SqliteSink {
    path: PathBuf,
    reader: Mutex<Connection>,
    writer: Batcher<Item>,
    retention: Mutex<Retention>,
}

fn sink_error(context: &str, err: impl std::fmt::Display) -> SinkError {
    SinkError(format!("{context}: {err}"))
}

fn connect(path: &Path, fresh: bool) -> Result<Connection, SinkError> {
    let connection = Connection::open(path).map_err(|err| sink_error(&format!("open {}", path.display()), err))?;
    if fresh && let Err(err) = connection.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;") {
        tracing::warn!(%err, "logstore: enabling incremental auto_vacuum failed");
    }
    connection
        .execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=3000; PRAGMA foreign_keys=ON;")
        .map_err(|err| sink_error("configure", err))?;
    Ok(connection)
}

fn nanos(timestamp: Timestamp) -> i64 {
    i64::try_from(timestamp.as_nanosecond()).unwrap_or(i64::MAX)
}

fn timestamp(nanos: i64) -> Timestamp {
    Timestamp::from_nanosecond(i128::from(nanos)).unwrap_or(Timestamp::UNIX_EPOCH)
}

fn escape_like(value: &str) -> String {
    value.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

impl SqliteSink {
    pub fn open(path: impl AsRef<Path>) -> Result<Arc<Self>, SinkError> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| sink_error(&format!("mkdir {}", parent.display()), err))?;
        }
        let is_new = std::fs::metadata(&path).map_or(true, |meta| meta.len() == 0);
        let mut writer_connection = connect(&path, is_new)?;
        writer_connection.execute_batch(SCHEMA).map_err(|err| sink_error("create schema", err))?;
        migrate(&writer_connection)?;
        let reader = connect(&path, false)?;
        let writer = Batcher::spawn("jk-logstore", QUEUE, BATCH, FLUSH_EVERY, move |items| write(&mut writer_connection, items))
            .map_err(|err| sink_error("spawn writer", err))?;
        Ok(Arc::new(Self { path, reader: Mutex::new(reader), writer, retention: Mutex::new(Retention::default()) }))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn reader(&self) -> Result<MutexGuard<'_, Connection>, SinkError> {
        if self.writer.is_closed() {
            return Err(SinkError("sink closed".into()));
        }
        Ok(self.reader.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
    }

    pub fn flush(&self) {
        let (reply, done) = sync_channel(1);
        if self.writer.send(Item::Barrier(reply)) {
            let _ = done.recv();
        }
    }

    pub fn retain(&self, retention: Retention) -> Result<(), SinkError> {
        *self.retention.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = retention;
        let connection = self.reader()?;
        if let Some(age) = retention.max_age.filter(|age| !age.is_zero()) {
            let cutoff = Timestamp::now().as_nanosecond() - i128::try_from(age.as_nanos()).unwrap_or(i128::MAX);
            let cutoff = i64::try_from(cutoff).unwrap_or(i64::MIN);
            connection.execute("DELETE FROM entries WHERE ts < ?1", [cutoff]).map_err(|err| sink_error("retain age", err))?;
        }
        if let Some(budget) = retention.max_bytes.filter(|bytes| *bytes > 0) {
            while database_size(&connection)? > budget {
                let removed = connection
                    .execute(
                        "DELETE FROM entries WHERE (process_id, id) IN (SELECT process_id, id FROM entries ORDER BY ts ASC, id ASC LIMIT ?1)",
                        [RETAIN_DELETE_ROWS],
                    )
                    .map_err(|err| sink_error("retain size", err))?;
                if removed == 0 {
                    break;
                }
                vacuum(&connection);
            }
        }
        vacuum(&connection);
        if let Err(err) = connection.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)") {
            tracing::warn!(%err, "logstore: wal checkpoint failed");
        }
        Ok(())
    }

    pub fn start_janitor(self: &Arc<Self>, interval: Duration) -> Janitor {
        let (stop, stopped) = sync_channel::<()>(1);
        let sink: Weak<Self> = Arc::downgrade(self);
        let thread = std::thread::Builder::new()
            .name("jk-logstore-janitor".into())
            .spawn(move || {
                while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(interval) {
                    let Some(sink) = sink.upgrade() else { return };
                    let retention = *sink.retention.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Err(err) = sink.retain(retention) {
                        tracing::warn!(%err, "logstore janitor retain failed");
                    }
                }
            })
            .ok();
        Janitor { stop: Some(stop), thread }
    }
}

pub struct Janitor {
    stop: Option<SyncSender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Janitor {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.try_send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Sink for SqliteSink {
    fn append(&self, process_id: &str, entry: &Entry) {
        if let Offer::Full = self.writer.offer(Item::Entry(process_id.to_owned(), entry.clone()))
            && self.writer.dropped() == 1
        {
            tracing::warn!("logstore: dropping entries; queue full");
        }
    }

    fn query(&self, process_id: &str, query: &Query) -> Result<Vec<Entry>, SinkError> {
        let connection = self.reader()?;
        let (first, second) = match query.stream {
            StreamFilter::Stdout => ("stdout", "stdout"),
            StreamFilter::Stderr => ("stderr", "stderr"),
            StreamFilter::All => ("stdout", "stderr"),
        };
        let pattern = query.contains.as_deref().filter(|needle| !needle.is_empty()).map(|needle| format!("%{}%", escape_like(needle)));
        let before = query.before_id.map_or(0, |id| i64::try_from(id).unwrap_or(i64::MAX));
        let limit = i64::try_from(if query.lines == 0 { QUERY_LIMIT } else { query.lines }).unwrap_or(i64::MAX);
        let mut statement = connection
            .prepare_cached(
                "SELECT id, ts, stream, line FROM entries
                  WHERE process_id = ?1 AND stream IN (?2, ?3)
                    AND (?4 IS NULL OR line LIKE ?4 ESCAPE '\\')
                    AND (?5 = 0 OR id < ?5)
                  ORDER BY id DESC LIMIT ?6",
            )
            .map_err(|err| sink_error("query", err))?;
        let rows = statement
            .query_map(params![process_id, first, second, pattern, before, limit], |row| {
                let stream: String = row.get(2)?;
                Ok(Entry {
                    id: u64::try_from(row.get::<_, i64>(0)?).unwrap_or(0),
                    timestamp: timestamp(row.get(1)?),
                    stream: if stream == "stderr" { Stream::Stderr } else { Stream::Stdout },
                    line: row.get(3)?,
                })
            })
            .map_err(|err| sink_error("query", err))?;
        let mut entries = rows.collect::<Result<Vec<_>, _>>().map_err(|err| sink_error("scan", err))?;
        entries.reverse();
        Ok(entries)
    }

    fn delete_process(&self, process_id: &str) -> Result<(), SinkError> {
        let (reply, result) = sync_channel(1);
        if !self.writer.send(Item::Delete(process_id.to_owned(), reply)) {
            return Err(SinkError("sink closed".into()));
        }
        result.recv().map_err(|_| SinkError("sink closed".into()))?
    }

    fn record_instance(&self, record: &InstanceRecord) -> Result<(), SinkError> {
        if self.writer.is_closed() {
            return Err(SinkError("sink closed".into()));
        }
        self.writer.offer(Item::Instance(record.clone()));
        Ok(())
    }

    fn close(&self) -> Result<(), SinkError> {
        self.writer.close();
        Ok(())
    }

    fn open_instances(&self) -> Result<Vec<InstanceRecord>, SinkError> {
        let connection = self.reader()?;
        let mut statement = connection
            .prepare(
                "SELECT process_id, instance_id, command, workdir, profile, started_at, COALESCE(pid, 0)
                   FROM instances WHERE exited_at IS NULL ORDER BY started_at",
            )
            .map_err(|err| sink_error("open instances", err))?;
        let rows = statement
            .query_map([], |row| {
                let pid: i64 = row.get(6)?;
                Ok(InstanceRecord {
                    process_id: row.get(0)?,
                    instance_id: row.get(1)?,
                    command: row.get(2)?,
                    workdir: row.get(3)?,
                    profile: row.get(4)?,
                    started_at: timestamp(row.get(5)?),
                    pid: u32::try_from(pid).ok().filter(|pid| *pid > 0),
                    exited_at: None,
                    exit_code: None,
                })
            })
            .map_err(|err| sink_error("open instances", err))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|err| sink_error("scan instance", err))
    }

    fn dropped(&self) -> u64 {
        self.writer.dropped()
    }
}

fn migrate(connection: &Connection) -> Result<(), SinkError> {
    let has_pid = connection
        .prepare("SELECT 1 FROM pragma_table_info('instances') WHERE name = 'pid'")
        .and_then(|mut statement| statement.query_row([], |_| Ok(())).optional())
        .map_err(|err| sink_error("inspect instances", err))?
        .is_some();
    if !has_pid {
        connection.execute_batch("ALTER TABLE instances ADD COLUMN pid INTEGER").map_err(|err| sink_error("add instances.pid", err))?;
    }
    Ok(())
}

fn write(connection: &mut Connection, items: Vec<Item>) {
    let mut pending: Vec<Item> = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Item::Delete(process_id, reply) => {
                commit(connection, std::mem::take(&mut pending));
                let _ = reply.send(delete_now(connection, &process_id));
            }
            Item::Barrier(reply) => {
                commit(connection, std::mem::take(&mut pending));
                let _ = reply.send(());
            }
            other => pending.push(other),
        }
    }
    commit(connection, pending);
}

fn commit(connection: &mut Connection, items: Vec<Item>) {
    if items.is_empty() {
        return;
    }
    let result = connection.transaction().and_then(|tx| {
        {
            let mut entry = tx.prepare_cached("INSERT OR IGNORE INTO entries(process_id,id,ts,stream,line) VALUES (?1,?2,?3,?4,?5)")?;
            let mut started = tx.prepare_cached(
                "INSERT OR IGNORE INTO instances(process_id,instance_id,command,workdir,profile,started_at,pid) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            )?;
            let mut exited = tx.prepare_cached(
                "INSERT INTO instances(process_id,instance_id,command,workdir,profile,started_at,pid,exited_at,exit_code)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
                 ON CONFLICT(process_id, instance_id) DO UPDATE SET exited_at=excluded.exited_at, exit_code=excluded.exit_code",
            )?;
            for item in &items {
                match item {
                    Item::Entry(process_id, e) => {
                        let id = i64::try_from(e.id).unwrap_or(i64::MAX);
                        entry.execute(params![process_id, id, nanos(e.timestamp), e.stream.as_str(), e.line])?;
                    }
                    Item::Instance(r) => {
                        let started_at = nanos(r.started_at);
                        match r.exited_at {
                            Some(exited_at) => exited.execute(params![
                                r.process_id,
                                r.instance_id,
                                r.command,
                                r.workdir,
                                r.profile,
                                started_at,
                                r.pid,
                                nanos(exited_at),
                                r.exit_code
                            ])?,
                            None => started.execute(params![r.process_id, r.instance_id, r.command, r.workdir, r.profile, started_at, r.pid])?,
                        };
                    }
                    Item::Delete(..) | Item::Barrier(_) => {}
                }
            }
        }
        tx.commit()
    });
    if let Err(err) = result {
        tracing::warn!(%err, items = items.len(), "logstore: flush failed");
    }
}

fn delete_now(connection: &mut Connection, process_id: &str) -> Result<(), SinkError> {
    let tx = connection.transaction().map_err(|err| sink_error("delete begin", err))?;
    tx.execute("DELETE FROM entries WHERE process_id = ?1", [process_id]).map_err(|err| sink_error("delete entries", err))?;
    tx.execute("DELETE FROM instances WHERE process_id = ?1", [process_id]).map_err(|err| sink_error("delete instances", err))?;
    tx.commit().map_err(|err| sink_error("delete commit", err))
}

fn database_size(connection: &Connection) -> Result<u64, SinkError> {
    let pragma = |name: &str| -> Result<i64, SinkError> {
        connection.query_row(&format!("PRAGMA {name}"), [], |row| row.get(0)).map_err(|err| sink_error(name, err))
    };
    let live_pages = pragma("page_count")? - pragma("freelist_count")?;
    Ok(u64::try_from(live_pages.saturating_mul(pragma("page_size")?)).unwrap_or(0))
}

fn vacuum(connection: &Connection) {
    let result = connection.prepare("PRAGMA incremental_vacuum").and_then(|mut statement| {
        let mut rows = statement.query([])?;
        while rows.next()?.is_some() {}
        Ok(())
    });
    if let Err(err) = result {
        tracing::warn!(%err, "logstore: incremental_vacuum failed");
    }
}
