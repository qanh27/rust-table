//! Export: the sheet's choices, kept for the
//! app session, and the exports and imports running or ended, per
//! connection, that the title block's EXPORT and IMPORT cells show. No
//! GPUI here.

use std::path::PathBuf;

use rt_core::{ConnectionId, TableRef};
use rt_service::formats::{CsvOptions, Format, InsertOptions, NullAs};
use rt_service::{ConnectionHandle, JobId};
use serde::Deserialize;

/// The sheet's format segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Kind {
    Csv,
    Json,
    /// One JSON object per line.
    JsonLines,
    Sql,
}

impl Kind {
    pub fn extension(self) -> &'static str {
        match self {
            Kind::Csv => "csv",
            Kind::Json => "json",
            Kind::JsonLines => "jsonl",
            Kind::Sql => "sql",
        }
    }
}

/// Rows per INSERT statement: the export sheet's first value, and Copy
/// As SQL INSERT's.
pub const INSERT_BATCH: usize = 100;

/// Copy As's formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum CopyFormat {
    Csv,
    Json,
    Markdown,
    Insert,
}

/// One choice on the sheet (a segment or a checkbox).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub enum Choice {
    Kind(Kind),
    Csv(CsvChoice),
    ToggleCreateTable,
}

/// A CSV option, on the export and the import sheets alike.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub enum CsvChoice {
    Delimiter(char),
    Quote(char),
    /// NULL as `\N` (else empty).
    BackslashN(bool),
    ToggleHeader,
}

impl CsvChoice {
    pub fn apply(&self, csv: &mut CsvOptions) {
        match self {
            CsvChoice::Delimiter(c) => csv.delimiter = *c,
            CsvChoice::Quote(c) => csv.quote = *c,
            CsvChoice::BackslashN(on) => {
                csv.null = if *on {
                    NullAs::BackslashN
                } else {
                    NullAs::Empty
                };
            }
            CsvChoice::ToggleHeader => csv.header = !csv.header,
        }
    }
}

/// Rows per INSERT: 1 to this.
pub const MAX_BATCH: usize = 10_000;

/// The sheet's choices. `batch` is the field's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub kind: Kind,
    pub csv: CsvOptions,
    pub batch: String,
    pub create_table: bool,
}

impl Default for Draft {
    fn default() -> Self {
        Draft {
            kind: Kind::Csv,
            csv: CsvOptions::default(),
            batch: INSERT_BATCH.to_string(),
            create_table: false,
        }
    }
}

impl Draft {
    pub fn choose(&mut self, choice: &Choice) {
        match choice {
            Choice::Kind(k) => self.kind = *k,
            Choice::Csv(c) => c.apply(&mut self.csv),
            Choice::ToggleCreateTable => self.create_table = !self.create_table,
        }
    }

    /// Rows per INSERT, when the field holds a whole number in range.
    pub fn batch(&self) -> Option<usize> {
        self.batch
            .trim()
            .parse()
            .ok()
            .filter(|n| (1..=MAX_BATCH).contains(n))
    }

    /// What the service writes; `None` when it can't be exported as chosen
    /// (SQL without a table, or rows per INSERT not a number in range).
    pub fn format(&self, table: Option<&TableRef>) -> Option<Format> {
        Some(match self.kind {
            Kind::Csv => Format::Csv(self.csv.clone()),
            Kind::Json => Format::Json,
            Kind::JsonLines => Format::JsonLines,
            Kind::Sql => Format::Insert(InsertOptions {
                table: table?.clone(),
                batch: self.batch()?,
                create_table: self.create_table,
            }),
        })
    }

    /// The save panel's suggested name: `name` without characters a file
    /// name can't hold, then the format's extension.
    pub fn file_name(&self, name: &str) -> String {
        let base: String = name
            .chars()
            .map(|c| {
                if matches!(c, '/' | ':' | '\0') {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        let base = base.trim();
        let base = if base.is_empty() { "export" } else { base };
        format!("{base}.{}", self.kind.extension())
    }
}

/// The sheet's `muted` line: the connection and what is exported.
pub fn scope(connection: &str, what: &Scope) -> String {
    let what = match what {
        Scope::Table {
            filters: 0,
            sorted_by: None,
        } => "all rows".to_string(),
        Scope::Table { filters, sorted_by } => {
            let mut parts = Vec::new();
            match filters {
                0 => {}
                1 => parts.push("1 filter".to_string()),
                n => parts.push(format!("{n} filters")),
            }
            if let Some(c) = sorted_by {
                parts.push(format!("sorted by {c}"));
            }
            parts.join(" · ")
        }
        Scope::Result => "the statement, run again".to_string(),
    };
    format!("{connection} · {what}")
}

/// What an export reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// A table: its filters and first sort column, as the tab shows them.
    Table {
        filters: usize,
        sorted_by: Option<String>,
    },
    /// A result's statement.
    Result,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Running,
    Done,
    Cancelled,
}

/// Which cell an entry is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    Export,
    Import,
}

/// One export or import the title block can show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exporting {
    pub way: Way,
    pub connection: ConnectionId,
    /// The service's connection, to cancel with it.
    pub handle: ConnectionHandle,
    pub job: JobId,
    pub path: PathBuf,
    pub rows: u64,
    pub state: State,
    /// An import's rows left out (skipping bad rows).
    pub skipped: u64,
    /// A cancelled import's rows committed before it (batches).
    pub kept: u64,
}

impl Exporting {
    pub fn file(&self) -> String {
        self.path
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// "1 row", "120,400 rows".
    pub fn rows_text(&self) -> String {
        crate::model::text::rows_text(self.rows)
    }

    /// The EXPORT or IMPORT cell's text.
    pub fn text(&self) -> String {
        let rows = self.rows_text();
        match (self.way, self.state) {
            (_, State::Running) => format!("{} · {rows}", self.file()),
            (Way::Export, State::Done) => format!("{} · {rows} · done", self.file()),
            (Way::Export, State::Cancelled) => "Export cancelled · no file written".into(),
            (Way::Import, State::Done) => {
                let skipped = match self.skipped {
                    0 => String::new(),
                    n => format!(" · {} skipped", crate::model::text::thousands(n)),
                };
                format!("{} · {rows} imported{skipped}", self.file())
            }
            (Way::Import, State::Cancelled) => match self.kept {
                0 => "Import cancelled · nothing changed".into(),
                1 => "Import cancelled · 1 row stays".into(),
                n => format!(
                    "Import cancelled · {} rows stay",
                    crate::model::text::thousands(n)
                ),
            },
        }
    }
}

/// Every connection's exports and imports: running ones in the order
/// started, ended ones in the order they ended.
#[derive(Debug, Default)]
pub struct Exports(Vec<Exporting>);

impl Exports {
    /// A new export or import of `connection`: its ended ones the same
    /// way go (the cell shows this one now).
    pub fn start(
        &mut self,
        way: Way,
        connection: ConnectionId,
        handle: ConnectionHandle,
        job: JobId,
        path: PathBuf,
    ) {
        self.dismiss(way, connection);
        self.0.push(Exporting {
            way,
            connection,
            handle,
            job,
            path,
            rows: 0,
            state: State::Running,
            skipped: 0,
            kept: 0,
        });
    }

    /// An import's outcome counts, before it ends.
    pub fn counts(&mut self, job: JobId, skipped: u64, kept: u64) {
        if let Some(e) = self.0.iter_mut().find(|e| e.job == job) {
            e.skipped = skipped;
            e.kept = kept;
        }
    }

    pub fn progress(&mut self, job: JobId, rows: u64) {
        if let Some(e) = self.0.iter_mut().find(|e| e.job == job) {
            e.rows = rows;
        }
    }

    /// The export ended: done or cancelled stays to be shown; a failure
    /// (`None`) goes, its notice says why.
    pub fn ended(&mut self, job: JobId, state: Option<State>) {
        match state {
            // Moved last: the cell shows the export that ended last.
            Some(state) => {
                if let Some(i) = self.0.iter().position(|e| e.job == job) {
                    let mut e = self.0.remove(i);
                    e.state = state;
                    self.0.push(e);
                }
            }
            None => self.0.retain(|e| e.job != job),
        }
    }

    /// The cell's close control: the connection's ended ones that way go.
    pub fn dismiss(&mut self, way: Way, connection: ConnectionId) {
        self.0
            .retain(|e| e.way != way || e.connection != connection || e.state == State::Running);
    }

    /// The jobs still running on `handle`, both ways (cancelled when it
    /// closes).
    pub fn running(&self, handle: ConnectionHandle) -> Vec<JobId> {
        self.0
            .iter()
            .filter(|e| e.handle == handle && e.state == State::Running)
            .map(|e| e.job)
            .collect()
    }

    /// What `way`'s cell shows for `connection`: the last one running
    /// started, or else the last ended one, and how many more are running.
    pub fn shown(&self, way: Way, connection: ConnectionId) -> Option<(&Exporting, usize)> {
        let mine: Vec<&Exporting> = self
            .0
            .iter()
            .filter(|e| e.way == way && e.connection == connection)
            .collect();
        let running = mine.iter().filter(|e| e.state == State::Running).count();
        let last = mine
            .iter()
            .rev()
            .find(|e| e.state == State::Running)
            .or_else(|| mine.last())?;
        Some((last, running.saturating_sub(1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_to_format() {
        let mut d = Draft::default();
        assert_eq!(d.format(None), Some(Format::Csv(CsvOptions::default())));
        d.choose(&Choice::Csv(CsvChoice::Delimiter(';')));
        d.choose(&Choice::Csv(CsvChoice::Quote('\'')));
        d.choose(&Choice::Csv(CsvChoice::BackslashN(true)));
        d.choose(&Choice::Csv(CsvChoice::ToggleHeader));
        assert_eq!(
            d.format(None),
            Some(Format::Csv(CsvOptions {
                delimiter: ';',
                quote: '\'',
                header: false,
                null: NullAs::BackslashN,
            }))
        );
        d.choose(&Choice::Kind(Kind::Json));
        assert_eq!(d.format(None), Some(Format::Json));
        d.choose(&Choice::Kind(Kind::JsonLines));
        assert_eq!(d.format(None), Some(Format::JsonLines));
        assert_eq!(d.file_name("people"), "people.jsonl");
        d.choose(&Choice::Kind(Kind::Json));
        assert_eq!(d.file_name("orders"), "orders.json");
        // SQL needs a table and a batch in range.
        d.choose(&Choice::Kind(Kind::Sql));
        assert_eq!(d.format(None), None);
        let t = TableRef::new("orders");
        d.choose(&Choice::ToggleCreateTable);
        assert_eq!(
            d.format(Some(&t)),
            Some(Format::Insert(InsertOptions {
                table: t.clone(),
                batch: 100,
                create_table: true,
            }))
        );
        for bad in ["0", "10001", "", "1.5", "ten"] {
            d.batch = bad.into();
            assert_eq!(d.format(Some(&t)), None, "{bad}");
        }
        d.batch = " 10000 ".into();
        assert_eq!(d.batch(), Some(10_000));
        assert_eq!(d.file_name("a/b: c"), "a_b_ c.sql");
        assert_eq!(d.file_name("  "), "export.sql");
    }

    #[test]
    fn scope_line() {
        let table = |filters, sorted_by: Option<&str>| Scope::Table {
            filters,
            sorted_by: sorted_by.map(str::to_string),
        };
        assert_eq!(scope("fleet", &table(0, None)), "fleet · all rows");
        assert_eq!(
            scope("fleet", &table(2, Some("created"))),
            "fleet · 2 filters · sorted by created"
        );
        assert_eq!(scope("fleet", &table(1, None)), "fleet · 1 filter");
        assert_eq!(
            scope("fleet", &table(0, Some("id"))),
            "fleet · sorted by id"
        );
        assert_eq!(
            scope("fleet", &Scope::Result),
            "fleet · the statement, run again"
        );
    }

    #[test]
    fn exports_shown() {
        let (a, b) = (ConnectionId::new(), ConnectionId::new());
        let mut x = Exports::default();
        assert_eq!(x.shown(Way::Export, a), None);
        let (ha, hb) = (ConnectionHandle(1), ConnectionHandle(2));
        x.start(
            Way::Export,
            a,
            ha,
            JobId(1),
            PathBuf::from("/tmp/orders.csv"),
        );
        x.start(
            Way::Export,
            b,
            hb,
            JobId(2),
            PathBuf::from("/tmp/other.csv"),
        );
        x.progress(JobId(1), 120_400);
        let (e, more) = x.shown(Way::Export, a).unwrap();
        assert_eq!((e.text().as_str(), more), ("orders.csv · 120,400 rows", 0));
        x.start(
            Way::Export,
            a,
            ha,
            JobId(3),
            PathBuf::from("/tmp/lines.json"),
        );
        x.progress(JobId(3), 1);
        let (e, more) = x.shown(Way::Export, a).unwrap();
        assert_eq!((e.text().as_str(), more), ("lines.json · 1 row", 1));
        assert_eq!(x.running(ha), vec![JobId(1), JobId(3)]);
        // The last running one is shown before one that ended.
        x.ended(JobId(3), Some(State::Done));
        let (e, more) = x.shown(Way::Export, a).unwrap();
        assert_eq!((e.text().as_str(), more), ("orders.csv · 120,400 rows", 0));
        x.ended(JobId(1), Some(State::Cancelled));
        let (e, _) = x.shown(Way::Export, a).unwrap();
        assert_eq!(e.text(), "Export cancelled · no file written");
        // A new export clears the ended ones; a failure leaves nothing.
        x.start(Way::Export, a, ha, JobId(4), PathBuf::from("/tmp/x.sql"));
        x.ended(JobId(4), None);
        assert_eq!(x.shown(Way::Export, a), None);
        x.ended(JobId(2), Some(State::Done));
        assert_eq!(
            x.shown(Way::Export, b).unwrap().0.text(),
            "other.csv · 0 rows · done"
        );
        x.dismiss(Way::Export, b);
        assert_eq!(x.shown(Way::Export, b), None);
        // Imports have a cell of their own, and their own words.
        x.start(Way::Import, b, hb, JobId(5), PathBuf::from("/tmp/in.csv"));
        assert_eq!(x.shown(Way::Export, b), None);
        x.progress(JobId(5), 12_000);
        x.counts(JobId(5), 3, 0);
        x.ended(JobId(5), Some(State::Done));
        let (e, _) = x.shown(Way::Import, b).unwrap();
        assert_eq!(e.text(), "in.csv · 12,000 rows imported · 3 skipped");
        x.start(Way::Import, b, hb, JobId(6), PathBuf::from("/tmp/in.csv"));
        x.counts(JobId(6), 0, 4_000);
        x.ended(JobId(6), Some(State::Cancelled));
        let (e, _) = x.shown(Way::Import, b).unwrap();
        assert_eq!(e.text(), "Import cancelled · 4,000 rows stay");
        x.counts(JobId(6), 0, 0);
        assert_eq!(
            x.shown(Way::Import, b).unwrap().0.text(),
            "Import cancelled · nothing changed"
        );
        assert_eq!(x.running(hb), Vec::<JobId>::new());
    }
}
