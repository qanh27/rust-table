//! Query history (M2-12; `DESIGN.md`, ⌘Y History): every statement run from
//! a SQL editor, and saved queries (M2-13; SQL editor → Saved queries),
//! kept in `history.sqlite` in the app's folder. App storage,
//! never a user database: the only `rusqlite` use outside `rt-driver`
//! (`docs/planning/03-architecture.md`, decided 2026-12-07).

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context as _;
use rt_core::ConnectionId;
use rusqlite::{Connection, params, params_from_iter};

pub const FILE: &str = "history.sqlite";
/// Rows kept; older ones are deleted as new ones come.
const KEEP: i64 = 10_000;
/// Rows a search returns, newest first.
pub const SHOWN: usize = 200;

/// One statement as it ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub connection: ConnectionId,
    /// The connection's name when it ran.
    pub connection_name: String,
    pub sql: String,
    pub started: SystemTime,
    pub duration: Duration,
    /// Rows returned (a write's affected rows when it returned none);
    /// `None` when it did neither (DDL: "Done"). Stored as -1 (2026-12-09).
    pub rows: Option<u64>,
    pub outcome: Outcome,
}

/// How a statement ended. Stored in the `failed` column: 0, 1, or 2 for a
/// cancel (2026-12-09; before, a cancel was stored as failed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Ran,
    Failed,
    Cancelled,
}

impl Outcome {
    fn stored(self) -> i64 {
        match self {
            Self::Ran => 0,
            Self::Failed => 1,
            Self::Cancelled => 2,
        }
    }

    fn from_stored(v: i64) -> Self {
        match v {
            0 => Self::Ran,
            2 => Self::Cancelled,
            _ => Self::Failed,
        }
    }
}

/// An entry as a search returns it, with its local time already written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub entry: Entry,
    /// "14:32" today, "2026-12-05 14:32" before (local time).
    pub when: String,
}

/// The open history. The running app installs one as a GPUI global; tests
/// open their own.
pub struct History {
    db: Connection,
}

impl gpui_kit::Global for History {}

impl History {
    /// Opens (or makes) `dir/history.sqlite`.
    pub fn open(dir: &Path) -> anyhow::Result<History> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join(FILE);
        let db = Connection::open(&path).with_context(|| format!("opening {}", path.display()))?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS history (
                 id INTEGER PRIMARY KEY,
                 connection TEXT NOT NULL,
                 connection_name TEXT NOT NULL,
                 sql TEXT NOT NULL,
                 started_ms INTEGER NOT NULL,
                 duration_us INTEGER NOT NULL,
                 rows INTEGER NOT NULL,
                 failed INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS saved (
                 connection TEXT NOT NULL,
                 name TEXT NOT NULL,
                 sql TEXT NOT NULL,
                 PRIMARY KEY (connection, name)
             );",
        )
        .with_context(|| format!("preparing {}", path.display()))?;
        Ok(History { db })
    }

    pub fn add(&self, e: &Entry) -> anyhow::Result<()> {
        let ms = |t: SystemTime| t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let n = |v: u128| i64::try_from(v).unwrap_or(i64::MAX);
        self.db.execute(
            "INSERT INTO history
                 (connection, connection_name, sql, started_ms, duration_us, rows, failed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                e.connection.0.to_string(),
                e.connection_name,
                e.sql,
                n(ms(e.started)),
                n(e.duration.as_micros()),
                e.rows.map_or(-1, |r| n(u128::from(r))),
                e.outcome.stored(),
            ],
        )?;
        let last = self.db.last_insert_rowid();
        self.db
            .execute("DELETE FROM history WHERE id <= ?1", [last - KEEP])?;
        Ok(())
    }

    /// The newest entries (up to [`SHOWN`]) where every word of `text`
    /// appears in the statement or the connection's name, case ignored.
    pub fn search(&self, text: &str) -> anyhow::Result<Vec<Found>> {
        let words: Vec<String> = text
            .split_whitespace()
            .map(|w| format!("%{}%", escape_like(w)))
            .collect();
        // Placeholders only; the words are bound.
        let mut sql = String::from(
            "SELECT connection, connection_name, sql, started_ms, duration_us, rows, failed,
                 CASE WHEN date(started_ms / 1000, 'unixepoch', 'localtime') = date('now', 'localtime')
                      THEN strftime('%H:%M', started_ms / 1000, 'unixepoch', 'localtime')
                      ELSE strftime('%Y-%m-%d %H:%M', started_ms / 1000, 'unixepoch', 'localtime')
                 END
             FROM history WHERE 1 = 1",
        );
        for i in 1..=words.len() {
            sql.push_str(&format!(
                " AND (sql LIKE ?{i} ESCAPE '\\' OR connection_name LIKE ?{i} ESCAPE '\\')"
            ));
        }
        sql.push_str(&format!(" ORDER BY id DESC LIMIT {SHOWN}"));
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(words.iter()), |r| {
            let id: String = r.get(0)?;
            let ms: i64 = r.get(3)?;
            let us: i64 = r.get(4)?;
            let rows: i64 = r.get(5)?;
            let outcome: i64 = r.get(6)?;
            Ok((id, r.get(1)?, r.get(2)?, ms, us, rows, outcome, r.get(7)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, connection_name, sql, ms, us, rows, outcome, when) = row?;
            // Transparent over its UUID: the text is the id.
            let Ok(connection) =
                serde_json::from_value::<ConnectionId>(serde_json::Value::String(id))
            else {
                continue;
            };
            let positive = |v: i64| u64::try_from(v).unwrap_or(0);
            out.push(Found {
                entry: Entry {
                    connection,
                    connection_name,
                    sql,
                    started: UNIX_EPOCH + Duration::from_millis(positive(ms)),
                    duration: Duration::from_micros(positive(us)),
                    rows: u64::try_from(rows).ok(),
                    outcome: Outcome::from_stored(outcome),
                },
                when,
            });
        }
        Ok(out)
    }
}

impl History {
    /// Keeps `sql` as the connection's saved query `name` (replacing one of
    /// that name).
    pub fn save_query(
        &self,
        connection: ConnectionId,
        name: &str,
        sql: &str,
    ) -> anyhow::Result<()> {
        self.db.execute(
            "INSERT INTO saved (connection, name, sql) VALUES (?1, ?2, ?3)
             ON CONFLICT (connection, name) DO UPDATE SET sql = excluded.sql",
            params![connection.0.to_string(), name, sql],
        )?;
        Ok(())
    }

    /// The connection's saved queries, by name.
    pub fn saved_queries(&self, connection: ConnectionId) -> anyhow::Result<Vec<SavedQuery>> {
        let mut stmt = self
            .db
            .prepare("SELECT name, sql FROM saved WHERE connection = ?1 ORDER BY name")?;
        let rows = stmt.query_map([connection.0.to_string()], |r| {
            Ok(SavedQuery {
                name: r.get(0)?,
                sql: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn is_saved(&self, connection: ConnectionId, name: &str) -> anyhow::Result<bool> {
        let n: i64 = self.db.query_row(
            "SELECT COUNT(*) FROM saved WHERE connection = ?1 AND name = ?2",
            params![connection.0.to_string(), name],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// Renames a saved query. False (and nothing changes) when another one
    /// has `to`.
    pub fn rename_query(
        &self,
        connection: ConnectionId,
        from: &str,
        to: &str,
    ) -> anyhow::Result<bool> {
        if from == to {
            return Ok(true);
        }
        if self.is_saved(connection, to)? {
            return Ok(false);
        }
        self.db.execute(
            "UPDATE saved SET name = ?3 WHERE connection = ?1 AND name = ?2",
            params![connection.0.to_string(), from, to],
        )?;
        Ok(true)
    }

    /// A deleted connection's history and saved queries: statement text
    /// can hold secrets, so none outlives it (review 2026-12-08).
    pub fn forget_connection(&self, connection: ConnectionId) -> anyhow::Result<()> {
        let id = connection.0.to_string();
        self.db
            .execute("DELETE FROM history WHERE connection = ?1", params![id])?;
        self.db
            .execute("DELETE FROM saved WHERE connection = ?1", params![id])?;
        Ok(())
    }

    pub fn delete_query(&self, connection: ConnectionId, name: &str) -> anyhow::Result<()> {
        self.db.execute(
            "DELETE FROM saved WHERE connection = ?1 AND name = ?2",
            params![connection.0.to_string(), name],
        )?;
        Ok(())
    }
}

/// A saved query: its full name ("reports/Monthly totals") and text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedQuery {
    pub name: String,
    pub sql: String,
}

impl SavedQuery {
    /// "reports/Monthly totals": ("reports", "Monthly totals"); no "/": no
    /// folder.
    pub fn folder_and_name(&self) -> (Option<&str>, &str) {
        match self.name.rsplit_once('/') {
            Some((folder, name)) => (Some(folder), name),
            None => (None, &self.name),
        }
    }
}

/// `%`, `_` and the escape itself taken literally.
fn escape_like(w: &str) -> String {
    let mut out = String::with_capacity(w.len());
    for c in w.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("rt-history-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn entry(connection: ConnectionId, name: &str, sql: &str) -> Entry {
        Entry {
            connection,
            connection_name: name.into(),
            sql: sql.into(),
            started: SystemTime::now(),
            duration: Duration::from_millis(3),
            rows: Some(2),
            outcome: Outcome::Ran,
        }
    }

    fn sqls(found: &[Found]) -> Vec<&str> {
        found.iter().map(|f| f.entry.sql.as_str()).collect()
    }

    /// History survives a restart; search finds by text and by connection,
    /// every word, newest first, `%` and `_` literally.
    #[test]
    fn survives_reopening_and_finds_by_text_and_connection() {
        let d = dir("search");
        let (prod, local) = (ConnectionId::new(), ConnectionId::new());
        {
            let h = History::open(&d).unwrap();
            h.add(&entry(prod, "fleet-orders", "SELECT * FROM orders"))
                .unwrap();
            h.add(&entry(
                local,
                "scratch",
                "SELECT * FROM users WHERE name LIKE 'a%'",
            ))
            .unwrap();
            let mut failed = entry(prod, "fleet-orders", "DELETE FROM users_old");
            failed.outcome = Outcome::Failed;
            h.add(&failed).unwrap();
            let mut ddl = entry(local, "scratch", "CREATE TABLE t (a int)");
            ddl.rows = None;
            h.add(&ddl).unwrap();
            let mut cancelled = entry(local, "scratch", "SELECT pg_sleep(10)");
            cancelled.outcome = Outcome::Cancelled;
            h.add(&cancelled).unwrap();
        }
        let h = History::open(&d).unwrap();
        let all = h.search("").unwrap();
        // A cancel reads back as one, not as a failure.
        assert_eq!(all[0].entry.outcome, Outcome::Cancelled);
        // A statement that counted nothing reads back as such ("Done").
        assert_eq!(all[1].entry.sql, "CREATE TABLE t (a int)");
        assert_eq!(all[1].entry.rows, None);
        let all = &all[2..];
        assert_eq!(
            sqls(all),
            [
                "DELETE FROM users_old",
                "SELECT * FROM users WHERE name LIKE 'a%'",
                "SELECT * FROM orders",
            ]
        );
        let first = &all[2];
        assert_eq!(first.entry.connection, prod);
        assert_eq!(first.entry.duration, Duration::from_millis(3));
        assert_eq!(first.entry.rows, Some(2));
        assert_eq!(all[0].entry.outcome, Outcome::Failed);
        assert_eq!(first.when.len(), "14:32".len(), "today: the time only");

        assert_eq!(
            sqls(&h.search("* ORDERS").unwrap()),
            ["SELECT * FROM orders"]
        );
        assert_eq!(
            sqls(&h.search("fleet").unwrap()),
            ["DELETE FROM users_old", "SELECT * FROM orders"]
        );
        assert_eq!(
            sqls(&h.search("fleet users").unwrap()),
            ["DELETE FROM users_old"]
        );
        assert_eq!(
            sqls(&h.search("a%").unwrap()),
            ["SELECT * FROM users WHERE name LIKE 'a%'"]
        );
        assert_eq!(
            sqls(&h.search("users_").unwrap()),
            ["DELETE FROM users_old"]
        );
        assert!(h.search("nothing-like-it").unwrap().is_empty());
    }

    /// M2-13: save, update, rename (not onto another), delete; per
    /// connection; kept across reopening.
    #[test]
    fn saved_queries_save_rename_delete() {
        let d = dir("saved");
        let (a, b) = (ConnectionId::new(), ConnectionId::new());
        {
            let h = History::open(&d).unwrap();
            h.save_query(a, "reports/Monthly totals", "SELECT 1")
                .unwrap();
            h.save_query(a, "reports/Monthly totals", "SELECT 2")
                .unwrap();
            h.save_query(a, "Active users", "SELECT 3").unwrap();
            h.save_query(b, "Other", "SELECT 4").unwrap();
        }
        let h = History::open(&d).unwrap();
        let names = |h: &History| -> Vec<(String, String)> {
            h.saved_queries(a)
                .unwrap()
                .into_iter()
                .map(|q| (q.name, q.sql))
                .collect()
        };
        assert_eq!(
            names(&h),
            [
                ("Active users".to_string(), "SELECT 3".to_string()),
                ("reports/Monthly totals".to_string(), "SELECT 2".to_string()),
            ]
        );
        let q = &h.saved_queries(a).unwrap()[1];
        assert_eq!(q.folder_and_name(), (Some("reports"), "Monthly totals"));
        assert!(
            !h.rename_query(a, "Active users", "reports/Monthly totals")
                .unwrap()
        );
        assert!(h.rename_query(a, "Active users", "Users").unwrap());
        assert!(h.is_saved(a, "Users").unwrap() && !h.is_saved(a, "Active users").unwrap());
        h.delete_query(a, "Users").unwrap();
        assert_eq!(names(&h).len(), 1);
        assert_eq!(h.saved_queries(b).unwrap().len(), 1, "per connection");
    }

    #[test]
    fn keeps_the_newest() {
        let d = dir("keep");
        let h = History::open(&d).unwrap();
        let id = ConnectionId::new();
        h.db.execute_batch("BEGIN").unwrap();
        for n in 0..KEEP + 5 {
            h.add(&entry(id, "c", &format!("SELECT {n}"))).unwrap();
        }
        h.db.execute_batch("COMMIT").unwrap();
        let count: i64 =
            h.db.query_row("SELECT COUNT(*) FROM history", [], |r| r.get(0))
                .unwrap();
        assert_eq!(count, KEEP);
        assert_eq!(
            h.search("").unwrap()[0].entry.sql,
            format!("SELECT {}", KEEP + 4)
        );
    }

    /// Review 2026-12-08: deleting a connection takes its history and
    /// saved queries with it, and only its own.
    #[test]
    fn a_deleted_connection_leaves_nothing() {
        let d = dir("forget");
        let (gone, kept) = (ConnectionId::new(), ConnectionId::new());
        let h = History::open(&d).unwrap();
        h.add(&entry(gone, "old", "SELECT 'secret'")).unwrap();
        h.add(&entry(kept, "new", "SELECT 1")).unwrap();
        h.save_query(gone, "q", "SELECT 'secret'").unwrap();
        h.save_query(kept, "q", "SELECT 1").unwrap();
        h.forget_connection(gone).unwrap();
        assert_eq!(sqls(&h.search("").unwrap()), ["SELECT 1"]);
        assert!(h.saved_queries(gone).unwrap().is_empty());
        assert_eq!(h.saved_queries(kept).unwrap().len(), 1);
    }
}
