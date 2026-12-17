//! Row writers over `columns + rows → impl Write`. The clipboard
//! writes to a buffer, export streams to a file: same code. TSV, CSV,
//! JSON and SQL INSERTs; Markdown for the clipboard only. [`copy`] is
//! Copy As: the export writer's text.

use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use rt_core::{Column, ColumnMeta, TableRef, TypeCategory, Value};
use rt_sql::Dialect;
use rt_sql::write::{ValueMode, insert};

/// Tab-separated values as spreadsheets paste them: one line per row, `\n`
/// between lines and none after the last (a single copied cell pastes as
/// just its text). NULL is an empty field. A field holding a tab, a line
/// break or a leading `"` is quoted, with `"` doubled, so the row survives
/// a paste. Bytes are `0x` hex and a truncated value is its prefix and `…`,
/// as the grid shows them (`Value::grid_text`).
pub fn tsv<W, R>(
    out: &mut W,
    columns: &[ColumnMeta],
    header: bool,
    rows: impl IntoIterator<Item = R>,
) -> io::Result<()>
where
    W: Write,
    R: AsRef<[Value]>,
{
    let mut first = true;
    let mut line = |out: &mut W, fields: &mut dyn Iterator<Item = Option<&str>>| {
        if !std::mem::take(&mut first) {
            out.write_all(b"\n")?;
        }
        for (i, field) in fields.enumerate() {
            if i > 0 {
                out.write_all(b"\t")?;
            }
            tsv_field(out, field.unwrap_or(""))?;
        }
        Ok::<(), io::Error>(())
    };
    if header {
        line(out, &mut columns.iter().map(|c| Some(c.name.as_str())))?;
    }
    for row in rows {
        let texts: Vec<_> = row.as_ref().iter().map(Value::grid_text).collect();
        line(out, &mut texts.iter().map(|t| t.as_deref()))?;
    }
    Ok(())
}

/// CSV's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvOptions {
    pub delimiter: char,
    pub quote: char,
    /// A first line of column names.
    pub header: bool,
    pub null: NullAs,
}

impl Default for CsvOptions {
    fn default() -> Self {
        CsvOptions {
            delimiter: ',',
            quote: '"',
            header: true,
            null: NullAs::Empty,
        }
    }
}

/// How CSV writes NULL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NullAs {
    /// An empty field; an empty string is then always quoted (`""`), so
    /// the two read back apart.
    Empty,
    /// `\N`, as MySQL's `LOAD DATA` and Postgres's text `COPY` read it.
    BackslashN,
}

impl NullAs {
    fn token(self) -> &'static str {
        match self {
            NullAs::Empty => "",
            NullAs::BackslashN => "\\N",
        }
    }
}

/// The header line, when `opts.header`: the column names. Export calls it
/// once, then [`csv_rows`] for each batch.
fn csv_header(out: &mut impl Write, columns: &[ColumnMeta], opts: &CsvOptions) -> io::Result<()> {
    if !opts.header {
        return Ok(());
    }
    for (i, c) in columns.iter().enumerate() {
        if i > 0 {
            write!(out, "{}", opts.delimiter)?;
        }
        csv_field(out, Some(&c.name), opts)?;
    }
    out.write_all(b"\n")
}

/// Rows as CSV, each line ending in `\n`, quoted as Postgres's `COPY … CSV`
/// quotes them: a field holding the delimiter, the quote, a line break, or
/// reading as NULL or `\.` is quoted, quotes doubled. Values as the server
/// sends their text; bytes as `0x` hex (`Value::grid_text`).
fn csv_rows<W, R>(
    out: &mut W,
    opts: &CsvOptions,
    rows: impl IntoIterator<Item = R>,
) -> io::Result<()>
where
    W: Write,
    R: AsRef<[Value]>,
{
    for row in rows {
        for (i, v) in row.as_ref().iter().enumerate() {
            if i > 0 {
                write!(out, "{}", opts.delimiter)?;
            }
            csv_field(out, v.grid_text().as_deref(), opts)?;
        }
        out.write_all(b"\n")?;
    }
    Ok(())
}

fn csv_field(out: &mut impl Write, field: Option<&str>, opts: &CsvOptions) -> io::Result<()> {
    let Some(text) = field else {
        return out.write_all(opts.null.token().as_bytes());
    };
    let quoted = text == opts.null.token()
        || text == "\\."
        || text.contains([opts.delimiter, opts.quote, '\n', '\r']);
    if !quoted {
        return out.write_all(text.as_bytes());
    }
    let q = opts.quote.to_string();
    write!(out, "{q}{}{q}", text.replace(&q, &format!("{q}{q}")))
}

/// Rows as a JSON array of objects, one object per line, keys the column
/// names. Numbers are the server's text, never through `f64`, when
/// it is a JSON number; NaN, Infinity and the like are strings. Booleans
/// are `true`/`false`; bytes are base64 strings; everything else (dates,
/// JSON columns, arrays…) is its text as a string. Whole, for the
/// clipboard; export writes the same pieces as rows arrive. Tests read it;
/// the app copies through [`copy`].
#[cfg(test)]
fn json<W, R>(
    out: &mut W,
    columns: &[ColumnMeta],
    rows: impl IntoIterator<Item = R>,
) -> io::Result<()>
where
    W: Write,
    R: AsRef<[Value]>,
{
    out.write_all(b"[")?;
    let mut any = false;
    for row in rows {
        json_row(out, columns, row.as_ref(), !any)?;
        any = true;
    }
    json_close(out, any)
}

/// One object, after a line break (and a comma unless `first`).
fn json_row(
    out: &mut impl Write,
    columns: &[ColumnMeta],
    row: &[Value],
    first: bool,
) -> io::Result<()> {
    out.write_all(if first { b"\n" } else { b",\n" })?;
    json_object(out, columns, row)
}

/// A whole document's row: its one value as relaxed Extended JSON.
fn whole_row(out: &mut impl Write, row: &[Value]) -> io::Result<()> {
    match row.first() {
        Some(v @ Value::Bson(_)) => json_value(out, TypeCategory::Other, v),
        _ => out.write_all(b"{}"),
    }
}

/// `{"name":value,…}`; a field missing from a document is left out.
fn json_object(out: &mut impl Write, columns: &[ColumnMeta], row: &[Value]) -> io::Result<()> {
    out.write_all(b"{")?;
    let mut any = false;
    for (c, v) in columns.iter().zip(row) {
        if *v == Value::Missing {
            continue;
        }
        if any {
            out.write_all(b",")?;
        }
        any = true;
        json_string(out, &c.name)?;
        out.write_all(b":")?;
        json_value(out, c.ty.category, v)?;
    }
    out.write_all(b"}")
}

fn json_close(out: &mut impl Write, any: bool) -> io::Result<()> {
    out.write_all(if any { b"\n]\n" } else { b"]\n" })
}

fn json_value(out: &mut impl Write, category: TypeCategory, v: &Value) -> io::Result<()> {
    match v {
        Value::Null => out.write_all(b"null"),
        Value::Bytes(b) => {
            out.write_all(b"\"")?;
            out.write_all(base64(b).as_bytes())?;
            out.write_all(b"\"")
        }
        Value::Text(t) => match category {
            TypeCategory::Numeric if is_json_number(t) => out.write_all(t.as_bytes()),
            TypeCategory::Bool => match rt_core::value::server_bool(t) {
                Some(true) => out.write_all(b"true"),
                Some(false) => out.write_all(b"false"),
                None => json_string(out, t),
            },
            _ => json_string(out, t),
        },
        Value::Truncated { .. } => json_string(out, &v.grid_text().unwrap_or_default()),
        // MongoDB's relaxed Extended JSON: plain numbers, `{"$oid": …}`.
        Value::Bson(b) => out.write_all(b.0.clone().into_relaxed_extjson().to_string().as_bytes()),
        Value::Missing => out.write_all(b"null"),
    }
}

/// RFC 8259's number: `-? (0 | [1-9][0-9]*) (. [0-9]+)? ([eE] [+-]? [0-9]+)?`.
pub fn is_json_number(t: &str) -> bool {
    let b = t.as_bytes();
    let mut i = usize::from(b.first() == Some(&b'-'));
    let digits = |i: &mut usize| {
        let start = *i;
        while b.get(*i).is_some_and(u8::is_ascii_digit) {
            *i += 1;
        }
        *i > start
    };
    match b.get(i) {
        Some(b'0') => i += 1,
        Some(b'1'..=b'9') => {
            digits(&mut i);
        }
        _ => return false,
    }
    if b.get(i) == Some(&b'.') {
        i += 1;
        if !digits(&mut i) {
            return false;
        }
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if !digits(&mut i) {
            return false;
        }
    }
    i == b.len()
}

/// A JSON string, escaped as `serde_json` escapes it.
fn json_string(out: &mut impl Write, s: &str) -> io::Result<()> {
    out.write_all(b"\"")?;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        let escape: Option<&[u8]> = match c {
            '"' => Some(b"\\\""),
            '\\' => Some(b"\\\\"),
            '\n' => Some(b"\\n"),
            '\r' => Some(b"\\r"),
            '\t' => Some(b"\\t"),
            '\u{8}' => Some(b"\\b"),
            '\u{c}' => Some(b"\\f"),
            c if c < ' ' => None,
            _ => continue,
        };
        out.write_all(&s.as_bytes()[start..i])?;
        match escape {
            Some(e) => out.write_all(e)?,
            None => write!(out, "\\u{:04x}", c as u32)?,
        }
        start = i + c.len_utf8();
    }
    out.write_all(&s.as_bytes()[start..])?;
    out.write_all(b"\"")
}

/// Standard base64 with padding (RFC 4648).
fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                s.push(char::from(ABC[(n >> (18 - 6 * i)) as usize & 63]));
            } else {
                s.push('=');
            }
        }
    }
    s
}

/// Rows as a Markdown table (Copy As only): a header row of the
/// names, `---` (`---:` under a number column), then a line per row. NULL
/// is `_NULL_`; `|` is escaped, a line break is `<br>`; bytes are `0x` hex
/// and a truncated value its prefix and `…` (`Value::grid_text`).
pub fn markdown<W, R>(
    out: &mut W,
    columns: &[ColumnMeta],
    rows: impl IntoIterator<Item = R>,
) -> io::Result<()>
where
    W: Write,
    R: AsRef<[Value]>,
{
    let line = |out: &mut W, cells: &mut dyn Iterator<Item = String>| -> io::Result<()> {
        out.write_all(b"|")?;
        for c in cells {
            write!(out, " {c} |")?;
        }
        out.write_all(b"\n")
    };
    line(out, &mut columns.iter().map(|c| md_cell(&c.name)))?;
    line(
        out,
        &mut columns.iter().map(|c| {
            match c.ty.category {
                TypeCategory::Numeric => "---:",
                _ => "---",
            }
            .to_string()
        }),
    )?;
    for row in rows {
        line(
            out,
            &mut row.as_ref().iter().map(|v| match v.grid_text() {
                None => "_NULL_".to_string(),
                Some(t) => md_cell(&t),
            }),
        )?;
    }
    Ok(())
}

fn md_cell(text: &str) -> String {
    text.replace('|', "\\|")
        .replace("\r\n", "<br>")
        .replace(['\n', '\r'], "<br>")
}

/// A writer into a shared buffer: the clipboard's file.
#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl Write for Buffer {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("buffer poisoned"))?
            .extend_from_slice(b);
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Copy As: `rows` of `columns` as an export to `format` writes
/// them, the same text, whole. `insert` (the dialect and the table's
/// columns) is needed for `Format::Insert`, and only there.
pub fn copy(
    format: Format,
    columns: Arc<[ColumnMeta]>,
    rows: &[Vec<Value>],
    insert: Option<(Dialect, Vec<Column>)>,
) -> io::Result<String> {
    let buf = Buffer::default();
    let plan = insert.map(|(d, known)| InsertPlan {
        d,
        known,
        ddl: None,
        after: Vec::new(),
    });
    let mut e = Export::new(Box::new(buf.clone()), format, plan, false);
    e.start()?;
    e.columns(columns)?;
    e.rows(rows)?;
    e.finish()?;
    let bytes = std::mem::take(
        &mut *buf
            .0
            .lock()
            .map_err(|_| io::Error::other("buffer poisoned"))?,
    );
    String::from_utf8(bytes).map_err(io::Error::other)
}

/// An export's file format (`Job::Export`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Format {
    Csv(CsvOptions),
    Json,
    /// One JSON object per line.
    JsonLines,
    Insert(InsertOptions),
}

/// SQL INSERTs into `table`: `batch` rows per statement, the
/// values as literals (`rt_sql::write::insert`, `ValueMode::Literals`), so
/// the file runs on its own. With `create_table`, the table's `CREATE`
/// comes first: Postgres's as `rt_sql::ddl` writes it, MySQL's and
/// SQLite's the server's own. Generated columns are left out (the server
/// computes them again).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertOptions {
    pub table: TableRef,
    pub batch: usize,
    pub create_table: bool,
}

/// What INSERTs need beyond the options, read by the export job.
pub(crate) struct InsertPlan {
    pub d: Dialect,
    /// The table's own columns, matched to the result's by name.
    pub known: Vec<Column>,
    /// The `CREATE` text, written first.
    pub ddl: Option<String>,
    /// Statements written after the last row (`rt_sql::ddl::sequence_resets`).
    pub after: Vec<String>,
}

/// INSERT statements for `rows` of `columns`, `batch` rows each, each
/// ending in `;` and a line break.
fn inserts(
    out: &mut impl Write,
    d: &Dialect,
    table: &TableRef,
    columns: &[&Column],
    rows: &[Vec<Value>],
    batch: usize,
) -> io::Result<()> {
    for chunk in rows.chunks(batch.max(1)) {
        let sql = insert(d, table, columns, chunk, ValueMode::Literals)
            .map_err(|e| io::Error::other(e.to_string()))?;
        out.write_all(sql.text.as_bytes())?;
        out.write_all(b";\n")?;
    }
    Ok(())
}

/// A result column as a table column: the table's own if it has one of
/// that name, else one made from what the result says.
fn table_column(known: &[Column], meta: &ColumnMeta) -> Column {
    known
        .iter()
        .find(|c| c.name == meta.name)
        .cloned()
        .unwrap_or(Column {
            name: meta.name.clone(),
            ty: meta.ty.clone(),
            nullable: meta.nullable.unwrap_or(true),
            default: None,
            identity: None,
            generated: false,
            comment: None,
            enum_labels: Vec::new(),
        })
}

/// One export in progress: the first result's columns and rows, written
/// as they arrive, so memory stays flat however many rows there are.
/// Later results of the statement are skipped.
pub(crate) struct Export {
    out: Box<dyn Write + Send>,
    format: Format,
    columns: Option<Arc<[ColumnMeta]>>,
    insert: Option<Inserting>,
    /// The first result ended: the rest are skipped.
    done: bool,
    /// Each row's one value is a whole document (`rt_nosql::browse::whole`),
    /// written as it is in JSON and JSON Lines.
    whole: bool,
    pub rows: u64,
}

/// An INSERT export's state: rows wait until a batch is full.
struct Inserting {
    plan: InsertPlan,
    /// The result's columns as table columns, generated ones left out.
    columns: Vec<Column>,
    /// Which of the result's values are kept.
    keep: Vec<bool>,
    pending: Vec<Vec<Value>>,
}

impl Export {
    /// `plan` is needed for `Format::Insert`, and only there.
    pub fn new(
        out: Box<dyn Write + Send>,
        format: Format,
        plan: Option<InsertPlan>,
        whole: bool,
    ) -> Export {
        Export {
            out,
            format,
            whole,
            columns: None,
            insert: plan.map(|plan| Inserting {
                plan,
                columns: Vec::new(),
                keep: Vec::new(),
                pending: Vec::new(),
            }),
            done: false,
            rows: 0,
        }
    }

    /// The dialect's opening line (`Dialect::dump_frame`) and the CREATE
    /// text (`InsertOptions::create_table`), before any row.
    pub fn start(&mut self) -> io::Result<()> {
        if let Some((open, _)) = self.insert.as_ref().and_then(|i| i.plan.d.dump_frame) {
            self.out.write_all(open.as_bytes())?;
            self.out.write_all(b"\n\n")?;
        }
        if let Some(ddl) = self.insert.as_ref().and_then(|i| i.plan.ddl.as_deref()) {
            self.out.write_all(ddl.trim_end().as_bytes())?;
            if !ddl.trim_end().ends_with(';') {
                self.out.write_all(b";")?;
            }
            self.out.write_all(b"\n\n")?;
        }
        Ok(())
    }

    pub fn columns(&mut self, columns: Arc<[ColumnMeta]>) -> io::Result<()> {
        if self.done || self.columns.is_some() {
            return Ok(());
        }
        match &self.format {
            Format::Csv(opts) => csv_header(&mut self.out, &columns, opts)?,
            Format::Json => self.out.write_all(b"[")?,
            Format::JsonLines => {}
            Format::Insert(_) => {
                let i = self.insert.as_mut().ok_or_else(no_plan)?;
                let all: Vec<Column> = columns
                    .iter()
                    .map(|c| table_column(&i.plan.known, c))
                    .collect();
                i.keep = all.iter().map(|c| !c.generated).collect();
                i.columns = all.into_iter().filter(|c| !c.generated).collect();
            }
        }
        self.columns = Some(columns);
        Ok(())
    }

    /// Whether the rows were written (they belong to the first result).
    pub fn rows(&mut self, batch: &[Vec<Value>]) -> io::Result<bool> {
        let Some(columns) = self.columns.as_ref().filter(|_| !self.done) else {
            return Ok(false);
        };
        match &self.format {
            Format::Csv(opts) => csv_rows(&mut self.out, opts, batch)?,
            Format::Json => {
                for (i, row) in batch.iter().enumerate() {
                    let first = self.rows == 0 && i == 0;
                    if self.whole {
                        self.out.write_all(if first { b"\n" } else { b",\n" })?;
                        whole_row(&mut self.out, row)?;
                    } else {
                        json_row(&mut self.out, columns, row, first)?;
                    }
                }
            }
            Format::JsonLines => {
                for row in batch {
                    if self.whole {
                        whole_row(&mut self.out, row)?;
                    } else {
                        json_object(&mut self.out, columns, row)?;
                    }
                    self.out.write_all(b"\n")?;
                }
            }
            Format::Insert(opts) => {
                let i = self.insert.as_mut().ok_or_else(no_plan)?;
                for row in batch {
                    let kept = row.iter().zip(&i.keep).filter(|(_, k)| **k);
                    i.pending.push(kept.map(|(v, _)| v.clone()).collect());
                    if i.pending.len() >= opts.batch.max(1) {
                        i.flush(&mut self.out, opts)?;
                    }
                }
            }
        }
        self.rows += batch.len() as u64;
        Ok(true)
    }

    pub fn result_done(&mut self) {
        if self.columns.is_some() {
            self.done = true;
        }
    }

    pub fn finish(mut self) -> io::Result<()> {
        if let (Format::Insert(opts), Some(i)) = (&self.format, self.insert.as_mut()) {
            i.flush(&mut self.out, opts)?;
            if !i.plan.after.is_empty() {
                self.out.write_all(b"\n")?;
                for st in &i.plan.after {
                    self.out.write_all(st.as_bytes())?;
                    self.out.write_all(b";\n")?;
                }
            }
            if let Some((_, close)) = i.plan.d.dump_frame {
                self.out.write_all(b"\n")?;
                self.out.write_all(close.as_bytes())?;
                self.out.write_all(b"\n")?;
            }
        }
        if self.format == Format::Json {
            // No result at all is an empty array too.
            if self.columns.is_none() {
                self.out.write_all(b"[")?;
            }
            json_close(&mut self.out, self.rows > 0)?;
        }
        self.out.flush()
    }
}

impl Inserting {
    fn flush(&mut self, out: &mut impl Write, opts: &InsertOptions) -> io::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let columns: Vec<&Column> = self.columns.iter().collect();
        inserts(
            out,
            &self.plan.d,
            &opts.table,
            &columns,
            &self.pending,
            opts.batch,
        )?;
        self.pending.clear();
        Ok(())
    }
}

fn no_plan() -> io::Error {
    io::Error::other("an INSERT export needs the table's columns")
}

fn tsv_field(out: &mut impl Write, text: &str) -> io::Result<()> {
    if text.contains(['\t', '\n', '\r']) || text.starts_with('"') {
        out.write_all(b"\"")?;
        out.write_all(text.replace('"', "\"\"").as_bytes())?;
        out.write_all(b"\"")
    } else {
        out.write_all(text.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use rt_core::{ColumnType, TypeCategory};

    use super::*;

    fn render(header: bool, rows: &[Vec<Value>]) -> String {
        let columns: Vec<ColumnMeta> = ["id", "name", "note"]
            .iter()
            .map(|n| ColumnMeta {
                name: (*n).to_string(),
                ty: ColumnType {
                    engine_name: "text".into(),
                    category: TypeCategory::Text,
                },
                origin: None,
                nullable: None,
            })
            .collect();
        let mut out = Vec::new();
        tsv(&mut out, &columns, header, rows).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn values() {
        let rows = vec![
            vec![Value::text("1"), Value::text("Zoë 🦀 東京"), Value::Null],
            vec![Value::text("2"), Value::text(""), Value::text("a\tb")],
            vec![
                Value::text("3"),
                Value::text("line 1\nline 2"),
                Value::text("cr\r\nlf"),
            ],
            vec![
                Value::text("4"),
                Value::text("\"quoted\" start"),
                Value::text("mid \"q\""),
            ],
            vec![
                Value::text("5"),
                Value::Bytes(Arc::from(&[0xde, 0xad, 0x00][..])),
                Value::Truncated {
                    prefix: Arc::from("long"),
                    total_len: 9000,
                },
            ],
        ];
        insta::assert_snapshot!(render(true, &rows));
        // Without the header; one cell is just its text.
        insta::assert_snapshot!(render(false, &rows[..1]), @"1	Zoë 🦀 東京	");
        assert_eq!(render(false, &[vec![Value::text("x")]]), "x");
        // Insta normalises line endings: the carriage return checked exactly.
        assert_eq!(
            render(false, &[vec![Value::text("cr\r\nlf")]]),
            "\"cr\r\nlf\""
        );
        assert_eq!(render(false, &[]), "");
    }

    fn csv(opts: &CsvOptions, rows: &[Vec<Value>]) -> String {
        let columns: Vec<ColumnMeta> = ["id", "na,me"]
            .iter()
            .map(|n| ColumnMeta {
                name: (*n).to_string(),
                ty: ColumnType {
                    engine_name: "text".into(),
                    category: TypeCategory::Text,
                },
                origin: None,
                nullable: None,
            })
            .collect();
        let mut out = Vec::new();
        csv_header(&mut out, &columns, opts).unwrap();
        csv_rows(&mut out, opts, rows).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn column(name: &str, category: TypeCategory) -> ColumnMeta {
        ColumnMeta {
            name: name.into(),
            ty: ColumnType {
                engine_name: "x".into(),
                category,
            },
            origin: None,
            nullable: None,
        }
    }

    /// Every line parses and serialises back to itself with
    /// `serde_json` (`arbitrary_precision`, `preserve_order`); numbers keep
    /// every digit; non-JSON numbers are strings.
    #[test]
    fn json_round_trips() {
        use TypeCategory::*;
        let columns = [
            column("n", Numeric),
            column("b", Bool),
            column("t", Text),
            column("bin", Binary),
            column("when", DateTime),
        ];
        let forty = "1234567890123456789012345678901234567890.0000000001";
        let rows = vec![
            vec![
                Value::text(forty),
                Value::text("t"),
                Value::text("quote \" back \\ nl \n tab \t bell \u{7} Zoë 🦀"),
                Value::Bytes(Arc::from(&b"\x00\xff\x10"[..])),
                Value::text("2026-12-07 10:00:00+00"),
            ],
            vec![
                Value::text("NaN"),
                Value::text("0"),
                Value::text("</script>"),
                Value::Bytes(Arc::from(&b""[..])),
                Value::Null,
            ],
            vec![
                Value::text("-Infinity"),
                Value::text("maybe"),
                Value::Null,
                Value::Null,
                Value::Null,
            ],
            vec![
                Value::text("-0.5e-10"),
                Value::Null,
                Value::text(""),
                Value::Null,
                Value::Null,
            ],
        ];
        let mut out = Vec::new();
        json(&mut out, &columns, &rows).unwrap();
        let text = String::from_utf8(out).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed.as_array().map(Vec::len), Some(4));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!((lines[0], lines[5]), ("[", "]"));
        for line in &lines[1..5] {
            let object = line.strip_suffix(',').unwrap_or(line);
            let back: serde_json::Value = serde_json::from_str(object).unwrap();
            assert_eq!(serde_json::to_string(&back).unwrap(), object);
        }
        assert_eq!(parsed[0]["n"].to_string(), forty);
        assert_eq!(parsed[0]["b"], serde_json::json!(true));
        assert_eq!(parsed[0]["bin"], "AP8Q");
        assert_eq!(parsed[1]["n"], "NaN");
        assert_eq!(parsed[1]["b"], serde_json::json!(false));
        assert_eq!(parsed[1]["bin"], "");
        assert_eq!(parsed[2]["n"], "-Infinity");
        assert_eq!(parsed[2]["b"], "maybe");
        assert_eq!(parsed[3]["n"].to_string(), "-0.5e-10");
        assert_eq!(parsed[3]["t"], "");
        assert!(parsed[3]["when"].is_null());
        // No rows: an empty array.
        let mut out = Vec::new();
        json(&mut out, &columns, Vec::<Vec<Value>>::new()).unwrap();
        assert_eq!(out, b"[]\n");
    }

    #[test]
    fn json_numbers_and_base64() {
        for good in ["0", "-0", "12", "1.5", "1e9", "1E+9", "-2.5e-3"] {
            assert!(is_json_number(good), "{good}");
        }
        for bad in [
            "", "-", "01", "+1", ".5", "1.", "1e", "NaN", "Infinity", "1 ", "0x1F",
        ] {
            assert!(!is_json_number(bad), "{bad}");
        }
        for (plain, coded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(plain.as_bytes()), coded);
        }
    }

    /// An export writes its first result only.
    #[test]
    fn export_takes_the_first_result() {
        let buf = Buffer::default();
        let columns: Arc<[ColumnMeta]> = Arc::from(vec![ColumnMeta {
            name: "a".into(),
            ty: ColumnType {
                engine_name: "text".into(),
                category: TypeCategory::Text,
            },
            origin: None,
            nullable: None,
        }]);
        let mut e = Export::new(
            Box::new(buf.clone()),
            Format::Csv(CsvOptions::default()),
            None,
            false,
        );
        // Rows before any columns (a notice, a count) aren't a result.
        assert!(!e.rows(&[vec![Value::text("0")]]).unwrap());
        e.result_done();
        e.columns(columns.clone()).unwrap();
        assert!(
            e.rows(&[vec![Value::text("1")], vec![Value::text("2")]])
                .unwrap()
        );
        e.result_done();
        e.columns(columns).unwrap();
        assert!(!e.rows(&[vec![Value::text("3")]]).unwrap());
        assert_eq!(e.rows, 2);
        e.finish().unwrap();
        assert_eq!(buf.0.lock().unwrap().as_slice(), b"a\n1\n2\n");
    }

    /// JSON Lines: an object a line, a missing field left out; whole
    /// documents written as they are, in JSON Lines and in a JSON array.
    #[test]
    fn json_lines_and_whole_documents() {
        use rt_core::document::bson::{Bson, doc};
        let written =
            |format: Format, whole: bool, columns: Vec<ColumnMeta>, rows: &[Vec<Value>]| {
                let buf = Buffer::default();
                let mut e = Export::new(Box::new(buf.clone()), format, None, whole);
                e.start().unwrap();
                e.columns(Arc::from(columns)).unwrap();
                e.rows(rows).unwrap();
                e.finish().unwrap();
                String::from_utf8(buf.0.lock().unwrap().clone()).unwrap()
            };
        let fields = vec![
            column("id", TypeCategory::Numeric),
            column("name", TypeCategory::Text),
        ];
        let rows = [
            vec![Value::text("1"), Value::text("a")],
            vec![Value::text("2"), Value::Missing],
        ];
        assert_eq!(
            written(Format::JsonLines, false, fields, &rows),
            "{\"id\":1,\"name\":\"a\"}\n{\"id\":2}\n"
        );
        let docs = [
            vec![Value::bson(Bson::Document(
                doc! { "_id": 1, "tags": ["x"] },
            ))],
            vec![Value::bson(Bson::Document(doc! { "_id": 2, "late": true }))],
        ];
        let one = vec![column("document", TypeCategory::Json)];
        assert_eq!(
            written(Format::JsonLines, true, one.clone(), &docs),
            "{\"_id\":1,\"tags\":[\"x\"]}\n{\"_id\":2,\"late\":true}\n"
        );
        assert_eq!(
            written(Format::Json, true, one, &docs),
            "[\n{\"_id\":1,\"tags\":[\"x\"]},\n{\"_id\":2,\"late\":true}\n]\n"
        );
    }

    /// A Markdown table for a document.
    #[test]
    fn markdown_table() {
        let columns = [
            column("id", TypeCategory::Numeric),
            column("a|b", TypeCategory::Text),
        ];
        let rows = [
            vec![Value::text("1"), Value::text("x | y")],
            vec![Value::text("2"), Value::Null],
            vec![Value::text("3"), Value::text("two\r\nlines\nhere")],
            vec![Value::text("4"), Value::Bytes(Arc::from(&[0xde, 0xad][..]))],
        ];
        let mut out = Vec::new();
        markdown(&mut out, &columns, &rows).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "| id | a\\|b |\n| ---: | --- |\n| 1 | x \\| y |\n| 2 | _NULL_ |\n\
             | 3 | two<br>lines<br>here |\n| 4 | 0xDEAD |\n"
        );
    }

    /// Copy As is the export writer's text.
    #[test]
    fn copy_is_the_export_text() {
        let columns: Arc<[ColumnMeta]> = Arc::from(vec![
            column("id", TypeCategory::Numeric),
            column("name", TypeCategory::Text),
        ]);
        let rows = vec![
            vec![Value::text("1"), Value::text("a,b")],
            vec![Value::text("2"), Value::Null],
        ];
        let csv = Format::Csv(CsvOptions::default());
        assert_eq!(
            copy(csv, columns.clone(), &rows, None).unwrap(),
            "id,name\n1,\"a,b\"\n2,\n"
        );
        let mut json = Vec::new();
        super::json(&mut json, &columns, &rows).unwrap();
        assert_eq!(
            copy(Format::Json, columns.clone(), &rows, None)
                .unwrap()
                .as_bytes(),
            json.as_slice()
        );
        assert_eq!(copy(Format::Json, columns, &[], None).unwrap(), "[]\n");
    }

    /// Quoting as `COPY … CSV` does it; NULL apart from "".
    #[test]
    fn csv_quoting() {
        let rows = vec![
            vec![Value::text("1"), Value::Null],
            vec![Value::text("2"), Value::text("")],
            vec![Value::text("3"), Value::text("a,b")],
            vec![Value::text("4"), Value::text("say \"hi\"")],
            vec![Value::text("5"), Value::text("two\nlines")],
            vec![Value::text("6"), Value::text("cr\r")],
            vec![Value::text("7"), Value::text("\\.")],
            vec![Value::text("8"), Value::text("\\N")],
            vec![Value::text("9"), Value::Bytes(Arc::from(&[0xde, 0xad][..]))],
            vec![Value::text("10"), Value::text("Zoë 🦀 東京")],
        ];
        let opts = CsvOptions::default();
        assert_eq!(
            csv(&opts, &rows),
            "id,\"na,me\"\n1,\n2,\"\"\n3,\"a,b\"\n4,\"say \"\"hi\"\"\"\n5,\"two\nlines\"\n\
             6,\"cr\r\"\n7,\"\\.\"\n8,\\N\n9,0xDEAD\n10,Zoë 🦀 東京\n"
        );
        // \\N for NULL: an empty string needn't be quoted, a "\\N" must.
        let n = CsvOptions {
            delimiter: ';',
            quote: '\'',
            header: false,
            null: NullAs::BackslashN,
        };
        assert_eq!(csv(&n, &rows[..4]), "1;\\N\n2;\n3;a,b\n4;say \"hi\"\n");
        assert_eq!(csv(&n, &rows[7..8]), "8;'\\N'\n");
        assert_eq!(csv(&n, &[vec![Value::text("it's;")]]), "'it''s;'\n");
    }
}
