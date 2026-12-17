//! CSV import: reading a file as the
//! export writes it, its preview, and which file column goes in each
//! table column. The import job reads with the same reader.

use std::fmt;
use std::io::{self, BufRead};

use rt_core::Column;

use crate::formats::{CsvOptions, NullAs};

/// One field as read: its text, and whether it was quoted (a quoted
/// empty field is an empty string, never NULL).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub text: String,
    pub quoted: bool,
}

impl Field {
    /// The value it stands for: `None` is NULL. With [`NullAs::Empty`] an
    /// unquoted empty field is NULL; with [`NullAs::BackslashN`], an
    /// unquoted `\N`.
    pub fn value(&self, null: NullAs) -> Option<&str> {
        let is_null = !self.quoted
            && match null {
                NullAs::Empty => self.text.is_empty(),
                NullAs::BackslashN => self.text == "\\N",
            };
        (!is_null).then_some(self.text.as_str())
    }
}

/// Why a file can't be read as CSV.
#[derive(Debug)]
pub enum ReadError {
    /// Not UTF-8 at this byte (counted from 0, the byte-order mark
    /// included).
    NotUtf8 {
        byte: u64,
    },
    /// A quoted field runs to the end of the file; it starts in this row.
    Unclosed {
        row: u64,
    },
    Io(io::Error),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::NotUtf8 { byte } => {
                write!(f, "It isn't UTF-8 text (byte {}).", thousands(*byte))
            }
            ReadError::Unclosed { row } => {
                write!(f, "A quote isn't closed (from row {}).", thousands(*row))
            }
            ReadError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl From<io::Error> for ReadError {
    fn from(e: io::Error) -> Self {
        ReadError::Io(e)
    }
}

pub use rt_core::thousands;

/// Reads CSV records one at a time: fields split by the delimiter, quoted
/// fields may hold delimiters, line breaks and doubled quotes; a record
/// ends at LF or CRLF (or a lone CR). A UTF-8 byte-order mark at the start
/// is dropped; lines with nothing on them are skipped.
pub struct CsvReader<R> {
    input: R,
    delimiter: u8,
    quote: u8,
    /// Bytes consumed.
    offset: u64,
    /// Records read, the one being read counted once it starts.
    row: u64,
    /// Fields in the first record: with one, a blank line is a record
    /// (a NULL, as export writes it), not a gap.
    width: Option<usize>,
}

impl<R: BufRead> CsvReader<R> {
    /// Fails on a delimiter or quote that isn't one ASCII character.
    pub fn new(input: R, opts: &CsvOptions) -> io::Result<Self> {
        let ascii = |c: char| {
            u8::try_from(c)
                .ok()
                .filter(u8::is_ascii)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not one ASCII byte"))
        };
        let mut r = CsvReader {
            input,
            delimiter: ascii(opts.delimiter)?,
            quote: ascii(opts.quote)?,
            offset: 0,
            row: 0,
            width: None,
        };
        if r.input.fill_buf()?.starts_with(b"\xEF\xBB\xBF") {
            r.input.consume(3);
            r.offset = 3;
        }
        Ok(r)
    }

    /// The number of the record [`record`](Self::record) returned last,
    /// from 1.
    pub fn row(&self) -> u64 {
        self.row
    }

    fn peek(&mut self) -> io::Result<Option<u8>> {
        Ok(self.input.fill_buf()?.first().copied())
    }

    fn byte(&mut self) -> io::Result<Option<u8>> {
        let b = self.peek()?;
        if b.is_some() {
            self.input.consume(1);
            self.offset += 1;
        }
        Ok(b)
    }

    /// The next record, or `None` at the end of the file.
    pub fn record(&mut self) -> Result<Option<Vec<Field>>, ReadError> {
        loop {
            let Some(fields) = self.raw_record()? else {
                return Ok(None);
            };
            let blank = matches!(fields.as_slice(), [f] if f.text.is_empty() && !f.quoted);
            if !blank || self.width == Some(1) {
                self.width.get_or_insert(fields.len());
                self.row += 1;
                return Ok(Some(fields));
            }
        }
    }

    fn raw_record(&mut self) -> Result<Option<Vec<Field>>, ReadError> {
        let mut fields = Vec::new();
        let mut buf = Vec::new();
        // Where `buf` starts in the file, for a UTF-8 error's byte.
        let mut start = self.offset;
        let (mut quoted, mut in_quotes, mut any) = (false, false, false);
        let push = |fields: &mut Vec<Field>, buf: &mut Vec<u8>, quoted: bool, start: u64| {
            let text = String::from_utf8(std::mem::take(buf)).map_err(|e| ReadError::NotUtf8 {
                byte: start + e.utf8_error().valid_up_to() as u64,
            })?;
            fields.push(Field { text, quoted });
            Ok::<_, ReadError>(())
        };
        loop {
            let Some(b) = self.byte()? else {
                if in_quotes {
                    return Err(ReadError::Unclosed { row: self.row + 1 });
                }
                if !any {
                    return Ok(None);
                }
                push(&mut fields, &mut buf, quoted, start)?;
                return Ok(Some(fields));
            };
            any = true;
            if in_quotes {
                if b == self.quote {
                    if self.peek()? == Some(self.quote) {
                        self.byte()?;
                        buf.push(b);
                    } else {
                        in_quotes = false;
                    }
                } else {
                    buf.push(b);
                }
            } else if b == self.quote && buf.is_empty() && !quoted {
                in_quotes = true;
                quoted = true;
                start = self.offset;
            } else if b == self.delimiter {
                push(&mut fields, &mut buf, quoted, start)?;
                quoted = false;
                start = self.offset;
            } else if b == b'\n' || b == b'\r' {
                if b == b'\r' && self.peek()? == Some(b'\n') {
                    self.byte()?;
                }
                push(&mut fields, &mut buf, quoted, start)?;
                return Ok(Some(fields));
            } else {
                buf.push(b);
            }
        }
    }
}

/// Rows shown before the import.
pub const PREVIEW_ROWS: usize = 100;

/// The sheet's preview of a file: its column names, its first rows, and
/// the rows among them that don't have the first row's field count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    /// The header row's names, or "1", "2"… without one.
    pub columns: Vec<String>,
    /// Up to [`PREVIEW_ROWS`] rows that fit, header not included.
    pub rows: Vec<Vec<Field>>,
    /// Rows that don't fit: their number in the file (from 1, the header
    /// row counted) and their field count.
    pub misfits: Vec<(u64, usize)>,
}

/// Reads the first [`PREVIEW_ROWS`] rows after the header (if any).
pub fn preview(input: impl BufRead, opts: &CsvOptions) -> Result<Preview, ReadError> {
    let mut r = CsvReader::new(input, opts)?;
    let mut p = Preview {
        columns: Vec::new(),
        rows: Vec::new(),
        misfits: Vec::new(),
    };
    let mut width = None;
    if opts.header
        && let Some(first) = r.record()?
    {
        width = Some(first.len());
        p.columns = first.into_iter().map(|f| f.text).collect();
    }
    while p.rows.len() + p.misfits.len() < PREVIEW_ROWS {
        let Some(row) = r.record()? else { break };
        let width = *width.get_or_insert(row.len());
        if row.len() == width {
            p.rows.push(row);
        } else {
            p.misfits.push((r.row(), row.len()));
        }
    }
    if !opts.header {
        p.columns = (1..=width.unwrap_or(0)).map(|i| i.to_string()).collect();
    }
    Ok(p)
}

/// Which file column goes in each of `table`'s columns (`None`: it takes
/// its default). With a header, a column takes the file column of its
/// name, case ignored; without one, the column in its position. A
/// generated column never takes one.
pub fn auto_map(table: &[Column], file: &[String], header: bool) -> Vec<Option<usize>> {
    table
        .iter()
        .enumerate()
        .map(|(i, c)| {
            if c.generated {
                None
            } else if header {
                file.iter().position(|f| f.eq_ignore_ascii_case(&c.name))
            } else {
                (i < file.len()).then_some(i)
            }
        })
        .collect()
}

/// What `Job::Import` inserts: into `table`'s `columns`, each from the
/// file column in `sources` (same order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub table: rt_core::TableRef,
    /// The table's columns that take a value (never a generated one).
    pub columns: Vec<Column>,
    pub sources: Vec<usize>,
    pub path: std::path::PathBuf,
    pub csv: CsvOptions,
    /// A bad row (the server refuses it, or its field count differs from
    /// the first row's) is left out; otherwise it stops the import.
    pub skip_bad: bool,
    /// Commit every this many rows; `None`: all in one transaction.
    pub batch: Option<u64>,
}

impl Plan {
    /// The row's values for `columns`: `None` when a source is past its
    /// end.
    /// A binary column's `0x` hex (as export writes bytes) goes in as
    /// those bytes, other text as its own bytes; any other column's text
    /// as text.
    /// `loose`: the engine keeps any value in any column
    /// (`Dialect::loose_affinity`), so there text that isn't hex stays text.
    pub(crate) fn values(&self, row: &[Field], loose: bool) -> Option<Vec<rt_core::Value>> {
        self.sources
            .iter()
            .zip(&self.columns)
            .map(|(&i, c)| {
                let text = row.get(i)?.value(self.csv.null);
                // A binary column takes bytes (hex decoded, else the text's
                // own), so every row's INSERT is the one the confirmation
                // shows. SQLite binds every kind alike,
                // and keeps text in a BLOB column as text.
                Some(match text {
                    None => rt_core::Value::Null,
                    Some(t) if c.ty.category == rt_core::TypeCategory::Binary => match unhex(t) {
                        Some(b) => rt_core::Value::Bytes(b.into()),
                        None if loose => rt_core::Value::text(t),
                        None => rt_core::Value::Bytes(t.as_bytes().to_vec().into()),
                    },
                    Some(t) => rt_core::Value::text(t),
                })
            })
            .collect()
    }

    pub(crate) fn open(&self) -> Result<CsvReader<io::BufReader<std::fs::File>>, ReadError> {
        let file = std::fs::File::open(&self.path)?;
        Ok(CsvReader::new(io::BufReader::new(file), &self.csv)?)
    }

    /// The rows after the header: what the confirmation counts.
    pub(crate) fn count(&self) -> Result<u64, ReadError> {
        let mut r = self.open()?;
        let mut n = 0u64;
        while r.record()?.is_some() {
            n += 1;
        }
        Ok(if self.csv.header {
            n.saturating_sub(1)
        } else {
            n
        })
    }
}

use rt_core::value::unhex;

/// The INSERT each row runs, with placeholders for its values: what the
/// confirmation shows.
pub(crate) fn template(d: &rt_sql::Dialect, plan: &Plan) -> Result<String, rt_core::DbError> {
    let columns: Vec<&Column> = plan.columns.iter().collect();
    // Each value of the kind the rows bind (`Plan::values`).
    let row = columns
        .iter()
        .map(|c| match c.ty.category {
            rt_core::TypeCategory::Binary => rt_core::Value::Bytes(Vec::new().into()),
            _ => rt_core::Value::text(""),
        })
        .collect();
    rt_sql::write::insert(
        d,
        &plan.table,
        &columns,
        &[row],
        rt_sql::write::ValueMode::Params,
    )
    .map(|sql| sql.text)
    .map_err(|e| rt_core::DbError::other(e.to_string()))
}

/// "Row 7 has 5 fields; the first row has 4."
pub fn misfit(row: u64, fields: usize, width: usize) -> String {
    let noun = if fields == 1 { "field" } else { "fields" };
    format!(
        "Row {} has {fields} {noun}; the first row has {width}.",
        thousands(row)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_is_bytes() {
        assert_eq!(unhex("0x00Ff"), Some(vec![0, 255]));
        assert_eq!(unhex("0x"), Some(vec![]));
        assert_eq!(unhex(r"\x01fe"), Some(vec![1, 254]));
        for not in ["00ff", "0x0", "0xzz", "0x+1", "x00"] {
            assert_eq!(unhex(not), None, "{not}");
        }
    }

    fn read(text: &[u8], opts: &CsvOptions) -> Result<Vec<Vec<Field>>, ReadError> {
        let mut r = CsvReader::new(text, opts)?;
        let mut rows = Vec::new();
        while let Some(row) = r.record()? {
            rows.push(row);
        }
        Ok(rows)
    }

    fn values(rows: &[Vec<Field>], null: NullAs) -> Vec<Vec<Option<&str>>> {
        rows.iter()
            .map(|r| r.iter().map(|f| f.value(null)).collect())
            .collect()
    }

    #[test]
    fn quoting_line_ends_and_null() {
        let opts = CsvOptions::default();
        let text = b"\xEF\xBB\xBFid,name,note\r\n1,\"a, \"\"b\"\"\",\"two\r\nlines\"\r\n2,,\"\"\r\n\r\n3,x,\\N\n";
        let rows = read(text, &opts).unwrap();
        assert_eq!(
            values(&rows, NullAs::Empty),
            [
                vec![Some("id"), Some("name"), Some("note")],
                vec![Some("1"), Some("a, \"b\""), Some("two\r\nlines")],
                vec![Some("2"), None, Some("")],
                vec![Some("3"), Some("x"), Some("\\N")],
            ]
        );
        assert_eq!(
            values(&rows[2..], NullAs::BackslashN),
            [
                vec![Some("2"), Some(""), Some("")],
                vec![Some("3"), Some("x"), None],
            ]
        );
        // A quoted \N is the text.
        let rows = read(b"\"\\N\"", &opts).unwrap();
        assert_eq!(values(&rows, NullAs::BackslashN), [vec![Some("\\N")]]);
        // Other delimiters and quotes; no line end at the end; a lone CR.
        let semi = CsvOptions {
            delimiter: ';',
            quote: '\'',
            ..CsvOptions::default()
        };
        let rows = read(b"'a;b';'it''s'\r1;\"", &semi).unwrap();
        assert_eq!(
            values(&rows, NullAs::Empty),
            [vec![Some("a;b"), Some("it's")], vec![Some("1"), Some("\"")]]
        );
        let tab = CsvOptions {
            delimiter: '\t',
            ..CsvOptions::default()
        };
        assert_eq!(read(b"a\tb", &tab).unwrap()[0].len(), 2);
        assert!(read(b"", &opts).unwrap().is_empty());
        // One column: a blank line is a NULL, as export writes one; a blank
        // line before the first record is still a gap.
        let rows = read(b"\nname\na\n\nb\n\n", &opts).unwrap();
        assert_eq!(
            values(&rows, NullAs::Empty),
            [
                vec![Some("name")],
                vec![Some("a")],
                vec![None],
                vec![Some("b")],
                vec![None],
            ]
        );
    }

    #[test]
    fn what_cant_be_read() {
        let opts = CsvOptions::default();
        match read(b"id\n1\n\"open\nstill", &opts) {
            Err(ReadError::Unclosed { row: 3 }) => {}
            other => panic!("{other:?}"),
        }
        match read(b"\xEF\xBB\xBFid,ab\xFFc\n", &opts) {
            Err(e @ ReadError::NotUtf8 { byte: 8 }) => {
                assert_eq!(e.to_string(), "It isn't UTF-8 text (byte 8).")
            }
            other => panic!("{other:?}"),
        }
        // Inside quotes too, counted from where its text starts.
        assert!(matches!(
            read(b"x,\"\xFF\"", &opts),
            Err(ReadError::NotUtf8 { byte: 3 })
        ));
        let wide = CsvOptions {
            delimiter: 'é',
            ..CsvOptions::default()
        };
        assert!(matches!(read(b"a", &wide), Err(ReadError::Io(_))));
        assert_eq!(thousands(1_204), "1,204");
        assert_eq!(
            ReadError::Unclosed { row: 12 }.to_string(),
            "A quote isn't closed (from row 12)."
        );
    }

    #[test]
    fn preview_and_misfits() {
        let mut text = String::from("ID,Name\n1,a\n2,b,extra\n3\n4,d\n");
        let opts = CsvOptions::default();
        let p = preview(text.as_bytes(), &opts).unwrap();
        assert_eq!(p.columns, ["ID", "Name"]);
        assert_eq!(p.rows.len(), 2);
        assert_eq!(p.misfits, [(3, 3), (4, 1)]);
        // Without a header: the first row sets the width; names are
        // positions.
        let no_header = CsvOptions {
            header: false,
            ..CsvOptions::default()
        };
        let p = preview(text.as_bytes(), &no_header).unwrap();
        assert_eq!(p.columns, ["1", "2"]);
        assert_eq!(p.rows.len(), 3);
        // At most PREVIEW_ROWS rows, misfits counted among them.
        for i in 0..200 {
            text.push_str(&format!("{i},x\n"));
        }
        let p = preview(text.as_bytes(), &opts).unwrap();
        assert_eq!(p.rows.len() + p.misfits.len(), PREVIEW_ROWS);
        let p = preview(&b""[..], &opts).unwrap();
        assert!(p.columns.is_empty() && p.rows.is_empty());
    }

    #[test]
    fn columns_map_by_name_or_position() {
        let col = |name: &str, generated| Column {
            name: name.into(),
            ty: rt_core::ColumnType {
                engine_name: "text".into(),
                category: rt_core::TypeCategory::Text,
            },
            nullable: true,
            default: None,
            identity: None,
            generated,
            comment: None,
            enum_labels: Vec::new(),
        };
        let table = [
            col("id", false),
            col("name", false),
            col("total", true),
            col("note", false),
        ];
        let file: Vec<String> = ["NAME", "Id", "total"].map(String::from).into();
        assert_eq!(
            auto_map(&table, &file, true),
            [Some(1), Some(0), None, None]
        );
        assert_eq!(
            auto_map(&table, &file, false),
            [Some(0), Some(1), None, None]
        );
    }

    /// The INSERT the confirmation shows is the one
    /// every row runs, hex or not in a binary column, on every engine.
    #[test]
    fn the_template_is_what_each_row_runs() {
        use rt_core::{Product, ServerInfo, TypeCategory, Version};
        let col = |name: &str, engine: &str, category| Column {
            name: name.into(),
            ty: rt_core::ColumnType {
                engine_name: engine.into(),
                category,
            },
            nullable: true,
            default: None,
            identity: None,
            generated: false,
            comment: None,
            enum_labels: Vec::new(),
        };
        for product in [
            Product::Postgres,
            Product::MySql,
            Product::Sqlite,
            Product::DuckDb,
        ] {
            let d = rt_sql::Dialect::for_server(&ServerInfo {
                product,
                version: Version::new(16, 0, 0),
            })
            .unwrap();
            let plan = Plan {
                table: rt_core::TableRef::new("t"),
                columns: vec![
                    col("data", "bytea", TypeCategory::Binary),
                    col("name", "text", TypeCategory::Text),
                ],
                sources: vec![0, 1],
                path: "t.csv".into(),
                csv: CsvOptions::default(),
                skip_bad: false,
                batch: None,
            };
            let shown = template(&d, &plan).unwrap();
            let text = "0x01ff,a\nplain,b\n\\x00,c\n";
            let mut r = CsvReader::new(text.as_bytes(), &plan.csv).unwrap();
            while let Some(row) = r.record().unwrap() {
                let values = plan.values(&row, d.loose_affinity).unwrap();
                let columns: Vec<&Column> = plan.columns.iter().collect();
                let sql = rt_sql::write::insert(
                    &d,
                    &plan.table,
                    &columns,
                    &[values],
                    rt_sql::write::ValueMode::Params,
                )
                .unwrap();
                assert_eq!(sql.text, shown, "{product:?} {row:?}");
            }
        }
    }
}

/// Documents from a file into a MongoDB collection (`Job::ImportDocuments`):
/// JSON Lines (`.jsonl`, `.ndjson`), a JSON array (`.json`), or CSV with a
/// header row (any other name). JSON is read as relaxed or canonical
/// Extended JSON (`{"$oid": …}`, `{"$date": …}`), as the export writes it.
/// A CSV field's type is inferred, as `mongoimport` does: whole numbers
/// as int (long past 32 bits), other numbers as double, `true`/`false` as
/// bool, others as strings; an empty field is left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocPlan {
    pub collection: rt_core::TableRef,
    pub path: std::path::PathBuf,
}

/// Documents per `insert` command.
pub const DOC_BATCH: usize = 500;

/// A document file's format, from its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocFormat {
    JsonLines,
    Json,
    Csv,
}

impl DocFormat {
    pub fn of(path: &std::path::Path) -> DocFormat {
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "jsonl" | "ndjson" => DocFormat::JsonLines,
            "json" => DocFormat::Json,
            _ => DocFormat::Csv,
        }
    }
}

/// Reads a [`DocPlan`]'s documents in order.
pub(crate) struct DocReader {
    inner: DocSource,
    /// The documents read so far.
    pub read: u64,
}

enum DocSource {
    Lines {
        lines: io::Lines<io::BufReader<std::fs::File>>,
        line: u64,
    },
    Array(std::vec::IntoIter<serde_json::Value>),
    Csv {
        reader: CsvReader<io::BufReader<std::fs::File>>,
        names: Vec<String>,
    },
}

impl DocPlan {
    pub(crate) fn open(&self) -> Result<DocReader, String> {
        let file = std::fs::File::open(&self.path).map_err(|e| e.to_string())?;
        let input = io::BufReader::new(file);
        let inner = match DocFormat::of(&self.path) {
            DocFormat::JsonLines => DocSource::Lines {
                lines: input.lines(),
                line: 0,
            },
            DocFormat::Json => {
                let all: serde_json::Value =
                    serde_json::from_reader(input).map_err(|e| format!("It isn't JSON: {e}."))?;
                match all {
                    serde_json::Value::Array(items) => DocSource::Array(items.into_iter()),
                    one @ serde_json::Value::Object(_) => DocSource::Array(vec![one].into_iter()),
                    _ => return Err("It isn't a JSON array of documents.".into()),
                }
            }
            DocFormat::Csv => {
                let mut reader = CsvReader::new(input, &CsvOptions::default())
                    .map_err(|e| ReadError::from(e).to_string())?;
                let names = reader
                    .record()
                    .map_err(|e| e.to_string())?
                    .unwrap_or_default()
                    .into_iter()
                    .map(|f| f.text)
                    .collect();
                DocSource::Csv { reader, names }
            }
        };
        Ok(DocReader { inner, read: 0 })
    }

    /// How many documents the file holds: what the confirmation counts.
    pub(crate) fn count(&self) -> Result<u64, String> {
        let mut r = self.open()?;
        while r.next()?.is_some() {}
        Ok(r.read)
    }
}

impl DocReader {
    /// The next document; an error names where in the file it is.
    pub(crate) fn next(&mut self) -> Result<Option<bson::Document>, String> {
        let doc = match &mut self.inner {
            DocSource::Lines { lines, line } => loop {
                let Some(text) = lines.next() else {
                    return Ok(None);
                };
                *line += 1;
                let text = text.map_err(|e| e.to_string())?;
                if text.trim().is_empty() {
                    continue;
                }
                let value: serde_json::Value = serde_json::from_str(&text)
                    .map_err(|e| format!("Line {} isn't JSON: {e}.", thousands(*line)))?;
                break document(value)
                    .ok_or_else(|| format!("Line {} isn't a document.", thousands(*line)))?;
            },
            DocSource::Array(items) => {
                let Some(value) = items.next() else {
                    return Ok(None);
                };
                let at = self.read + 1;
                document(value)
                    .ok_or_else(|| format!("Item {} isn't a document.", thousands(at)))?
            }
            DocSource::Csv { reader, names } => {
                let Some(row) = reader.record().map_err(|e| e.to_string())? else {
                    return Ok(None);
                };
                let mut d = bson::Document::new();
                for (name, field) in names.iter().zip(&row) {
                    if let Some(v) = typed_field(field) {
                        d.insert(name.clone(), v);
                    }
                }
                d
            }
        };
        self.read += 1;
        Ok(Some(doc))
    }
}

/// A JSON value as a document, Extended JSON read as its types.
fn document(value: serde_json::Value) -> Option<bson::Document> {
    match bson::Bson::try_from(value).ok()? {
        bson::Bson::Document(d) => Some(d),
        _ => None,
    }
}

/// A CSV field's value with its inferred type; `None`: left out.
fn typed_field(f: &Field) -> Option<bson::Bson> {
    let t = f.text.as_str();
    if t.is_empty() {
        return None;
    }
    if f.quoted {
        return Some(bson::Bson::String(t.to_string()));
    }
    Some(match t {
        "true" => bson::Bson::Boolean(true),
        "false" => bson::Bson::Boolean(false),
        _ if crate::formats::is_json_number(t) => match t.parse::<i64>() {
            Ok(n) => i32::try_from(n).map_or(bson::Bson::Int64(n), bson::Bson::Int32),
            Err(_) => t
                .parse::<f64>()
                .map_or_else(|_| bson::Bson::String(t.to_string()), bson::Bson::Double),
        },
        _ => bson::Bson::String(t.to_string()),
    })
}
