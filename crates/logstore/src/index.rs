use std::path::Path;

use jk_logs::{SinkError, Stream};
use rusqlite::{Connection, OpenFlags, params_from_iter, types::Value};

const DEFAULT_ROWS: usize = 200;
const MAX_ROWS: usize = 1000;

#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    pub process_id: String,
    pub instance_id: String,
    pub seq: u64,
    pub timestamp_nanos: i64,
    pub stream: Stream,
    pub line: String,
}

pub struct LegacyIndex {
    connection: Connection,
}

impl LegacyIndex {
    pub fn open(path: &Path) -> Result<Option<Self>, SinkError> {
        if !path.is_file() {
            return Ok(None);
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI;
        let connection =
            Connection::open_with_flags(path, flags).map_err(|err| SinkError(format!("open index {}: {err}", path.display())))?;
        connection.busy_timeout(std::time::Duration::from_secs(5)).map_err(|err| SinkError(format!("index busy timeout: {err}")))?;
        Ok(Some(Self { connection }))
    }

    pub fn search(&self, fts_query: &str, processes: &[String], max_rows: usize) -> Result<(Vec<SearchHit>, bool), SinkError> {
        let limit = if max_rows == 0 || max_rows > MAX_ROWS { DEFAULT_ROWS } else { max_rows };
        let mut sql = String::from(
            "SELECT l.process_id, l.instance_id, l.seq, l.ts, l.stream, l.line
               FROM lines_fts f JOIN lines l ON l.rowid = f.rowid
              WHERE lines_fts MATCH ?",
        );
        let mut args = vec![Value::from(fts_query.to_owned())];
        push_processes(&mut sql, &mut args, "l.process_id", processes);
        sql.push_str(" ORDER BY rank LIMIT ?");
        args.push(Value::from(i64::try_from(limit + 1).unwrap_or(i64::MAX)));
        self.run(&sql, &args, limit).or_else(|_| self.like_search(fts_query, processes, limit))
    }

    fn like_search(&self, query: &str, processes: &[String], limit: usize) -> Result<(Vec<SearchHit>, bool), SinkError> {
        let mut sql = String::from("SELECT process_id, instance_id, seq, ts, stream, line FROM lines WHERE line LIKE ?");
        let mut args = vec![Value::from(format!("%{query}%"))];
        push_processes(&mut sql, &mut args, "process_id", processes);
        sql.push_str(" ORDER BY ts DESC LIMIT ?");
        args.push(Value::from(i64::try_from(limit + 1).unwrap_or(i64::MAX)));
        self.run(&sql, &args, limit)
    }

    fn run(&self, sql: &str, args: &[Value], limit: usize) -> Result<(Vec<SearchHit>, bool), SinkError> {
        let mut statement = self.connection.prepare(sql).map_err(|err| SinkError(format!("index search: {err}")))?;
        let rows = statement
            .query_map(params_from_iter(args.iter()), |row| {
                Ok(SearchHit {
                    process_id: row.get(0)?,
                    instance_id: row.get(1)?,
                    seq: u64::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
                    timestamp_nanos: row.get(3)?,
                    stream: if row.get::<_, i64>(4)? == 2 { Stream::Stderr } else { Stream::Stdout },
                    line: row.get(5)?,
                })
            })
            .map_err(|err| SinkError(format!("index search: {err}")))?;
        let mut hits = rows.collect::<Result<Vec<_>, _>>().map_err(|err| SinkError(format!("index search: {err}")))?;
        let truncated = hits.len() > limit;
        hits.truncate(limit);
        Ok((hits, truncated))
    }
}

fn push_processes(sql: &mut String, args: &mut Vec<Value>, column: &str, processes: &[String]) {
    if processes.is_empty() {
        return;
    }
    sql.push_str(&format!(" AND {column} IN ({})", vec!["?"; processes.len()].join(",")));
    args.extend(processes.iter().cloned().map(Value::from));
}

#[cfg(test)]
mod tests {
    use super::*;
    use jk_logs::fts_query;

    const LEGACY_SCHEMA: &str = "
CREATE TABLE lines (rowid INTEGER PRIMARY KEY, process_id TEXT NOT NULL, instance_id TEXT NOT NULL, seq INTEGER NOT NULL,
  ts INTEGER NOT NULL, stream INTEGER NOT NULL, level INTEGER, seg_file INTEGER NOT NULL DEFAULT 0,
  seg_off INTEGER NOT NULL DEFAULT 0, line TEXT NOT NULL);
CREATE VIRTUAL TABLE lines_fts USING fts5(line, content='lines', content_rowid='rowid', tokenize='unicode61 remove_diacritics 2');
CREATE TRIGGER lines_ai AFTER INSERT ON lines BEGIN INSERT INTO lines_fts(rowid, line) VALUES (new.rowid, new.line); END;
";

    fn fixture(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("jk-legacy-index-{}-{name}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let connection = Connection::open(&path).expect("create fixture");
        connection.execute_batch(LEGACY_SCHEMA).expect("fts5 available");
        let rows =
            [("p1", 1, 2, "connection refused on port 5432"), ("p1", 2, 1, "server started"), ("p2", 1, 1, "connection reset by peer")];
        for (process, seq, stream, line) in rows {
            connection
                .execute(
                    "INSERT INTO lines(process_id, instance_id, seq, ts, stream, line) VALUES (?1, 'run_1', ?2, ?2, ?3, ?4)",
                    rusqlite::params![process, seq, stream, line],
                )
                .expect("insert");
        }
        path
    }

    #[test]
    fn missing_index_is_not_an_error() {
        assert!(LegacyIndex::open(Path::new("/definitely/missing/index.db")).expect("ok").is_none());
    }

    #[test]
    fn full_text_search_with_process_filter() {
        let path = fixture("fts");
        let index = LegacyIndex::open(&path).expect("opens").expect("exists");
        let (hits, truncated) = index.search(&fts_query("connection"), &[], 10).expect("search");
        assert_eq!(hits.len(), 2);
        assert!(!truncated);
        let (only_p1, _) = index.search(&fts_query("connection"), &["p1".into()], 10).expect("search");
        assert_eq!(only_p1.len(), 1);
        assert_eq!(only_p1[0].stream, Stream::Stderr);
        let (limited, truncated) = index.search(&fts_query("connection"), &[], 1).expect("search");
        assert_eq!(limited.len(), 1);
        assert!(truncated);
        drop(index);
        std::fs::remove_file(path).expect("cleanup");
    }

    #[test]
    fn syntax_errors_fall_back_to_like() {
        let path = fixture("like");
        let index = LegacyIndex::open(&path).expect("opens").expect("exists");
        let (hits, _) = index.search("port 5432\"", &[], 10).expect("falls back");
        assert!(hits.is_empty());
        let (hits, _) = index.search("refused on", &[], 10).expect("search");
        assert_eq!(hits.len(), 1);
        drop(index);
        std::fs::remove_file(path).expect("cleanup");
    }
}
