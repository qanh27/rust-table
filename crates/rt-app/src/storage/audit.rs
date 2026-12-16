//! The audit log's storage: the `audit` table of `history.sqlite`, one row
//! per change the service recorded (`rt_core::AuditEntry`, as JSON), with
//! the columns its filters use. Written as changes end, read by the Audit
//! Log window, pruned by age and size.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rt_core::{AuditEntry, AuditSource, ConnectionId};
use rusqlite::{params, params_from_iter};

use super::history::{History, escape_like};

/// Entries a search returns, newest first.
pub const SHOWN: usize = 500;

/// What the window filters by; `None` and empty match everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub connection: Option<ConnectionId>,
    pub source: Option<AuditSource>,
    /// `AuditOutcome::key`.
    pub outcome: Option<&'static str>,
    /// Every word in the statements, the table, the connection's name or
    /// the database, case ignored.
    pub text: String,
    /// Entries started at or after this.
    pub since: Option<SystemTime>,
}

fn ms(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

pub(super) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS audit (
         id INTEGER PRIMARY KEY,
         started_ms INTEGER NOT NULL,
         connection TEXT NOT NULL,
         connection_name TEXT NOT NULL,
         env TEXT NOT NULL,
         database TEXT,
         table_name TEXT,
         source TEXT NOT NULL,
         outcome TEXT NOT NULL,
         text TEXT NOT NULL,
         entry TEXT NOT NULL
     );
     CREATE INDEX IF NOT EXISTS audit_started ON audit (started_ms);
     CREATE INDEX IF NOT EXISTS audit_connection ON audit (connection, started_ms);
     CREATE INDEX IF NOT EXISTS audit_table ON audit (table_name);";

impl History {
    pub fn add_audit(&self, e: &AuditEntry) -> anyhow::Result<()> {
        let text: Vec<&str> = e.statements.iter().map(|s| s.sql.as_str()).collect();
        let env = serde_json::to_value(e.env)?;
        self.db.execute(
            "INSERT INTO audit (started_ms, connection, connection_name, env, database,
                 table_name, source, outcome, text, entry)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                ms(e.started),
                e.connection.0.to_string(),
                e.connection_name,
                env.as_str().unwrap_or_default(),
                e.database,
                e.table.as_ref().map(|t| t.name.clone()),
                e.source.key(),
                e.outcome.key(),
                text.join("\n"),
                serde_json::to_string(e)?,
            ],
        )?;
        Ok(())
    }

    /// The newest entries matching `f` (up to [`SHOWN`]), with their ids.
    pub fn audit(&self, f: &Filter) -> anyhow::Result<Vec<(i64, AuditEntry)>> {
        let mut sql = String::from("SELECT id, entry FROM audit WHERE 1 = 1");
        // Placeholders only; every value is bound.
        let mut values: Vec<String> = Vec::new();
        let mut bind = |sql: &mut String, clause: &str, v: String| {
            values.push(v);
            sql.push_str(&clause.replace('?', &format!("?{}", values.len())));
        };
        if let Some(c) = f.connection {
            bind(&mut sql, " AND connection = ?", c.0.to_string());
        }
        if let Some(s) = f.source {
            bind(&mut sql, " AND source = ?", s.key().to_string());
        }
        if let Some(o) = f.outcome {
            bind(&mut sql, " AND outcome = ?", o.to_string());
        }
        if let Some(t) = f.since {
            bind(&mut sql, " AND started_ms >= ?", ms(t).to_string());
        }
        for w in f.text.split_whitespace() {
            let like = format!("%{}%", escape_like(w));
            bind(
                &mut sql,
                " AND (text LIKE ? ESCAPE '\\' OR IFNULL(table_name, '') LIKE ? ESCAPE '\\' \
                 OR connection_name LIKE ? ESCAPE '\\' OR IFNULL(database, '') LIKE ? ESCAPE '\\' \
                 OR env LIKE ? ESCAPE '\\')",
                like,
            );
        }
        sql.push_str(&format!(" ORDER BY started_ms DESC, id DESC LIMIT {SHOWN}"));
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(values.iter()), |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, json) = row?;
            // An entry a later version can't read is left out, not fatal.
            if let Ok(e) = serde_json::from_str(&json) {
                out.push((id, e));
            }
        }
        Ok(out)
    }

    /// Drops entries older than `days`, then the oldest until the rest
    /// hold at most `mb` megabytes. Returns how many went.
    pub fn prune_audit(&self, days: u64, mb: u64) -> anyhow::Result<usize> {
        let cutoff = SystemTime::now()
            .checked_sub(Duration::from_secs(days.saturating_mul(86_400)))
            .unwrap_or(UNIX_EPOCH);
        let mut gone = self
            .db
            .execute("DELETE FROM audit WHERE started_ms < ?1", [ms(cutoff)])?;
        let limit = i64::try_from(mb.saturating_mul(1 << 20)).unwrap_or(i64::MAX);
        // The newest rows whose sizes add up to the limit stay.
        gone += self.db.execute(
            "DELETE FROM audit WHERE id IN (
                 SELECT id FROM (
                     SELECT id, SUM(LENGTH(entry) + LENGTH(text)) OVER (
                         ORDER BY started_ms DESC, id DESC
                     ) AS running
                     FROM audit
                 ) WHERE running > ?1
             )",
            [limit],
        )?;
        Ok(gone)
    }
}

#[cfg(test)]
mod tests {
    use rt_core::{AuditOutcome, AuditStatement, EnvTag, SafeMode, TableRef};

    use super::*;

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("rt-audit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn entry(connection: ConnectionId, table: &str, sql: &str, ago_days: u64) -> AuditEntry {
        let at = SystemTime::now() - Duration::from_secs(ago_days * 86_400);
        AuditEntry {
            started: at,
            ended: at,
            connection,
            connection_name: "fleet".into(),
            env: EnvTag::Production,
            server: "PostgreSQL 17.2".into(),
            database: Some("fleet".into()),
            db_user: Some("app".into()),
            os_user: "me".into(),
            source: AuditSource::Revision,
            table: Some(TableRef::new(table)),
            statements: vec![AuditStatement {
                sql: sql.into(),
                affected: Some(1),
                error: None,
                values: None,
            }],
            more: 0,
            outcome: AuditOutcome::Committed,
            safe_mode: SafeMode::default(),
            confirmed: true,
            values_kept: false,
            undo: Vec::new(),
        }
    }

    #[test]
    fn stored_entries_filter_and_round_trip() {
        let d = dir("filter");
        let (a, b) = (ConnectionId::new(), ConnectionId::new());
        let h = History::open(&d).unwrap();
        let first = entry(a, "orders", "UPDATE \"orders\" SET x = $1 WHERE id = $2", 0);
        h.add_audit(&first).unwrap();
        let mut sql = entry(b, "lines", "DELETE FROM lines WHERE 100% = 1", 0);
        sql.source = AuditSource::Sql;
        sql.outcome = AuditOutcome::Failed("no".into());
        h.add_audit(&sql).unwrap();
        let all = h.audit(&Filter::default()).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].1, first, "it reads back as written");
        let only = |f: Filter| -> Vec<String> {
            h.audit(&f)
                .unwrap()
                .into_iter()
                .map(|(_, e)| e.table.unwrap().name)
                .collect()
        };
        let f = Filter {
            connection: Some(a),
            ..Filter::default()
        };
        assert_eq!(only(f), ["orders"]);
        let f = Filter {
            source: Some(AuditSource::Sql),
            outcome: Some("failed"),
            ..Filter::default()
        };
        assert_eq!(only(f), ["lines"]);
        let f = Filter {
            text: "100%".into(),
            ..Filter::default()
        };
        assert_eq!(only(f), ["lines"]);
        let f = Filter {
            text: "orders fleet".into(),
            ..Filter::default()
        };
        assert_eq!(only(f), ["orders"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn pruned_by_age_then_size() {
        let d = dir("prune");
        let h = History::open(&d).unwrap();
        let c = ConnectionId::new();
        h.add_audit(&entry(c, "old", "DELETE FROM old", 200))
            .unwrap();
        let big = "x".repeat(600_000);
        for (n, ago) in [("a", 3), ("b", 2), ("c", 1)] {
            h.add_audit(&entry(c, n, &big, ago)).unwrap();
        }
        assert_eq!(h.prune_audit(180, 10).unwrap(), 1, "the old one only");
        // Each is over 1 MB with its JSON: 3 MB keeps the newest two.
        assert_eq!(h.prune_audit(180, 3).unwrap(), 1);
        let left: Vec<String> = h
            .audit(&Filter::default())
            .unwrap()
            .into_iter()
            .map(|(_, e)| e.table.unwrap().name)
            .collect();
        assert_eq!(left, ["c", "b"]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
