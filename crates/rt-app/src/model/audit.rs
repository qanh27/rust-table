//! The Audit Log window without GPUI: its filters, each entry as a list
//! row and as details, and the export as JSON lines or CSV.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use rt_core::{AuditEntry, AuditOutcome, AuditSource, ColumnMeta, ColumnType, TypeCategory, Value};
use serde::Deserialize;

use crate::storage::audit::Filter;

/// How far back the list goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
pub enum Period {
    #[default]
    All,
    Day,
    Week,
    Month,
}

impl Period {
    pub const ALL: [Period; 4] = [Period::All, Period::Day, Period::Week, Period::Month];

    pub fn label(self) -> &'static str {
        match self {
            Period::All => "All time",
            Period::Day => "24 hours",
            Period::Week => "7 days",
            Period::Month => "30 days",
        }
    }

    pub fn since(self, now: SystemTime) -> Option<SystemTime> {
        let days = match self {
            Period::All => return None,
            Period::Day => 1,
            Period::Week => 7,
            Period::Month => 30,
        };
        now.checked_sub(Duration::from_secs(days * 86_400))
    }
}

/// The outcomes the list filters by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Outcome {
    Committed,
    InTransaction,
    Failed,
    Cancelled,
}

impl Outcome {
    pub const ALL: [Outcome; 4] = [
        Outcome::Committed,
        Outcome::InTransaction,
        Outcome::Failed,
        Outcome::Cancelled,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Outcome::Committed => "Committed",
            Outcome::InTransaction => "In a transaction",
            Outcome::Failed => "Failed",
            Outcome::Cancelled => "Cancelled",
        }
    }

    /// `AuditOutcome::key`.
    pub fn key(self) -> &'static str {
        match self {
            Outcome::Committed => "committed",
            Outcome::InTransaction => "in_transaction",
            Outcome::Failed => "failed",
            Outcome::Cancelled => "cancelled",
        }
    }
}

/// A segment of the window's filter bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Choice {
    Source(Option<AuditSource>),
    Outcome(Option<Outcome>),
    Period(Period),
    /// Every connection again (the window opened on one).
    AllConnections,
}

/// The window's filters: the stored ones and the period they come from.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filters {
    pub stored: Filter,
    pub outcome: Option<Outcome>,
    pub period: Period,
    /// The connection's name, when filtered to one.
    pub connection_name: Option<String>,
}

impl Filters {
    pub fn apply(&mut self, c: Choice, now: SystemTime) {
        match c {
            Choice::Source(s) => self.stored.source = s,
            Choice::Outcome(o) => {
                self.outcome = o;
                self.stored.outcome = o.map(Outcome::key);
            }
            Choice::Period(p) => {
                self.period = p;
                self.stored.since = p.since(now);
            }
            Choice::AllConnections => {
                self.stored.connection = None;
                self.connection_name = None;
            }
        }
    }
}

/// An entry as a list row: its time, what it changed, and how it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub when: String,
    /// "Revision on orders", "SQL editor".
    pub what: String,
    /// "fleet · production · shop".
    pub place: String,
    /// "3 rows", "Failed", …
    pub result: String,
    pub failed: bool,
}

/// `t` in `tz`, as "2026-12-16 14:32:05".
pub fn time_text(t: SystemTime, tz: &jiff::tz::TimeZone) -> String {
    jiff::Timestamp::try_from(t)
        .map(|t| {
            t.to_zoned_datetime(tz.clone())
                .strftime("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_default()
}

fn env_text(e: &AuditEntry) -> &'static str {
    match e.env {
        rt_core::EnvTag::Local => "local",
        rt_core::EnvTag::Development => "development",
        rt_core::EnvTag::Testing => "testing",
        rt_core::EnvTag::Staging => "staging",
        rt_core::EnvTag::Production => "production",
    }
}

pub fn row(e: &AuditEntry, tz: &jiff::tz::TimeZone) -> Row {
    let what = match &e.table {
        Some(t) => format!("{} on {}", e.source.label(), t.name),
        None => e.source.label().to_string(),
    };
    let mut place = vec![e.connection_name.clone(), env_text(e).to_string()];
    place.extend(e.database.clone());
    let failed = matches!(e.outcome, AuditOutcome::Failed(_));
    let result = match &e.outcome {
        AuditOutcome::Committed => crate::model::text::plural(e.rows(), "row"),
        o => o.label().to_string(),
    };
    Row {
        when: time_text(e.started, tz),
        what,
        place: place.join(" · "),
        result,
        failed,
    }
}

/// The details' header facts, label and value.
pub fn facts(e: &AuditEntry, tz: &jiff::tz::TimeZone) -> Vec<(&'static str, String)> {
    let took = e.ended.duration_since(e.started).unwrap_or_default();
    let mut out = vec![
        (
            "When",
            format!("{} ({} ms)", time_text(e.started, tz), took.as_millis()),
        ),
        (
            "Connection",
            format!("{} · {}", e.connection_name, env_text(e)),
        ),
        ("Server", e.server.clone()),
    ];
    if let Some(d) = &e.database {
        out.push(("Database", d.clone()));
    }
    out.push((
        "Users",
        format!(
            "{} on the database, {} on this Mac",
            e.db_user.as_deref().unwrap_or("default"),
            e.os_user
        ),
    ));
    out.push(("Source", e.source.label().to_string()));
    out.push((
        "Outcome",
        match &e.outcome {
            AuditOutcome::Failed(m) => format!("Failed: {m}"),
            o => o.label().to_string(),
        },
    ));
    out.push((
        "Safety",
        format!(
            "Safe mode {}; {}",
            crate::model::connections::connection_list::safe_mode_label(e.safe_mode),
            if e.confirmed {
                "confirmed before it ran"
            } else {
                "not asked to confirm"
            }
        ),
    ));
    out.push((
        "Values",
        if e.values_kept {
            "kept on this Mac".to_string()
        } else {
            "not kept (statements and row counts only)".to_string()
        },
    ));
    out
}

/// A statement's line under it: rows changed, its error, its values.
pub fn statement_note(s: &rt_core::AuditStatement) -> String {
    let mut parts = Vec::new();
    if let Some(n) = s.affected {
        parts.push(crate::model::text::plural(n, "row"));
    }
    if let Some(e) = &s.error {
        parts.push(e.clone());
    }
    if let Some(v) = &s.values {
        let shown: Vec<String> = v.iter().map(value_text).collect();
        parts.push(format!("values: {}", shown.join(", ")));
    }
    parts.join(" · ")
}

fn value_text(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Text(t) => format!("'{t}'"),
        Value::Bytes(b) => format!("{} bytes", b.len()),
        Value::Truncated { prefix, total_len } => format!("'{prefix}…' ({total_len} long)"),
        Value::Bson(b) => b.shell(),
        Value::Missing => crate::model::grid::MISSING.into(),
    }
}

/// Each entry as one line of JSON, newest first.
pub fn json_lines(entries: &[AuditEntry]) -> serde_json::Result<String> {
    let mut out = String::new();
    for e in entries {
        out.push_str(&serde_json::to_string(e)?);
        out.push('\n');
    }
    Ok(out)
}

/// Each entry as a CSV row: when, connection, environment, database,
/// table, source, outcome, rows, statements (one per line), values kept.
pub fn csv(entries: &[AuditEntry], tz: &jiff::tz::TimeZone) -> std::io::Result<String> {
    let names = [
        "started",
        "connection",
        "environment",
        "database",
        "table",
        "source",
        "outcome",
        "rows",
        "statements",
        "values_kept",
    ];
    let columns: Arc<[ColumnMeta]> = names
        .iter()
        .map(|n| ColumnMeta {
            name: (*n).into(),
            ty: ColumnType {
                engine_name: "text".into(),
                category: TypeCategory::Text,
            },
            origin: None,
            nullable: None,
        })
        .collect();
    let text = |s: &str| Value::text(s);
    let rows: Vec<Vec<Value>> = entries
        .iter()
        .map(|e| {
            let statements: Vec<&str> = e.statements.iter().map(|s| s.sql.as_str()).collect();
            vec![
                text(&time_text(e.started, tz)),
                text(&e.connection_name),
                text(env_text(e)),
                e.database.as_deref().map_or(Value::Null, text),
                e.table.as_ref().map_or(Value::Null, |t| text(&t.name)),
                text(e.source.key()),
                text(&match &e.outcome {
                    AuditOutcome::Failed(m) => format!("failed: {m}"),
                    o => o.key().to_string(),
                }),
                text(&e.rows().to_string()),
                text(&statements.join("\n")),
                text(if e.values_kept { "yes" } else { "no" }),
            ]
        })
        .collect();
    rt_service::formats::copy(
        rt_service::formats::Format::Csv(Default::default()),
        columns,
        &rows,
        None,
    )
}

#[cfg(test)]
mod tests {
    use rt_core::{AuditStatement, ConnectionId, EnvTag, SafeMode, TableRef};

    use super::*;

    fn entry() -> AuditEntry {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_765_000_000);
        AuditEntry {
            started: at,
            ended: at + Duration::from_millis(12),
            connection: ConnectionId::new(),
            connection_name: "fleet".into(),
            env: EnvTag::Production,
            server: "PostgreSQL 17.2".into(),
            database: Some("shop".into()),
            db_user: Some("app".into()),
            os_user: "me".into(),
            source: AuditSource::Revision,
            table: Some(TableRef::new("orders")),
            statements: vec![AuditStatement {
                sql: "UPDATE \"orders\" SET \"status\" = $1 WHERE \"id\" = $2".into(),
                affected: Some(2),
                error: None,
                values: Some(vec![Value::text("open"), Value::Null]),
            }],
            more: 0,
            outcome: AuditOutcome::Committed,
            safe_mode: SafeMode::default(),
            confirmed: true,
            values_kept: true,
            undo: Vec::new(),
        }
    }

    #[test]
    fn an_entry_as_a_row_and_details() {
        let utc = jiff::tz::TimeZone::UTC;
        let e = entry();
        assert_eq!(
            row(&e, &utc),
            Row {
                when: "2025-12-06 05:46:40".into(),
                what: "Revision on orders".into(),
                place: "fleet · production · shop".into(),
                result: "2 rows".into(),
                failed: false,
            }
        );
        assert_eq!(
            statement_note(&e.statements[0]),
            "2 rows · values: 'open', NULL"
        );
        let f = facts(&e, &utc);
        assert_eq!(f[0].1, "2025-12-06 05:46:40 (12 ms)");
        assert!(
            f.iter()
                .any(|(k, v)| *k == "Users" && v == "app on the database, me on this Mac")
        );
    }

    #[test]
    fn filters_follow_the_choices() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10 * 86_400);
        let mut f = Filters::default();
        f.apply(Choice::Outcome(Some(Outcome::Failed)), now);
        f.apply(Choice::Period(Period::Week), now);
        f.apply(Choice::Source(Some(AuditSource::Sql)), now);
        assert_eq!(f.stored.outcome, Some("failed"));
        assert_eq!(
            f.stored.since,
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(3 * 86_400))
        );
        assert_eq!(f.stored.source, Some(AuditSource::Sql));
    }

    #[test]
    fn exports_as_json_lines_and_csv() {
        let utc = jiff::tz::TimeZone::UTC;
        let e = entry();
        let lines = json_lines(&[e.clone(), e.clone()]).unwrap();
        assert_eq!(lines.lines().count(), 2);
        let back: AuditEntry = serde_json::from_str(lines.lines().next().unwrap()).unwrap();
        assert_eq!(back, e);
        let csv = csv(&[e], &utc).unwrap();
        assert!(csv.starts_with("started,connection,environment,"), "{csv}");
        assert!(csv.contains("\"UPDATE \"\"orders\"\""), "{csv}");
    }
}
