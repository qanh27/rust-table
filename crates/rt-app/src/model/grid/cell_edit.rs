//! The cell editor's rules without GPUI (starting an edit, staging, not a
//! number, multi-line values, date and time, JSON, binary): which editor a
//! cell gets and the value an edit stages into the tab's `ChangeSet`.

use std::path::Path;

use jiff::ToSpan as _;
use jiff::civil::Date;
use rt_core::{Column, TypeCategory, Value};
use rt_sql::Dialect;

/// How a cell is edited.
#[derive(Debug, Clone, PartialEq)]
pub enum Editor {
    /// Typed: in the cell, or in the box under it when the value holds a
    /// line break (always, for JSON).
    Typed(Kind),
    /// Picked from a menu below the cell (bool, enum).
    Menu(Vec<Choice>),
    /// Binary: the value's size, then Load from File… and, when the
    /// column takes NULL, Set NULL.
    Binary { size: String, nullable: bool },
}

/// What typed text must be before it stages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Plain,
    /// Trimmed and checked to be a number.
    Number,
    /// Trimmed; `calendar` when the column holds a date, `date_only` when
    /// it holds nothing else (a picked day then has no time).
    Date {
        calendar: bool,
        date_only: bool,
    },
    /// Checked to be JSON, staged exactly as typed.
    Json,
    /// A document's field, written back as its type (`$type`'s name, as
    /// `rt_core::document::edit_type` gives it): typed text is read as
    /// that type.
    Field(&'static str),
}

impl Kind {
    /// Edited in the box under the cell, whatever its text: JSON, and a
    /// field holding a document or an array.
    pub fn boxed(self) -> bool {
        matches!(self, Kind::Json | Kind::Field("object" | "array"))
    }
}

/// One line of an editor's menu.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub label: String,
    /// What picking it stages.
    pub value: Value,
    /// The cell's value now: marked with a check.
    pub current: bool,
    /// Set NULL, after the separator.
    pub null: bool,
}

/// The editor for `value` (what the cell shows: a staged edit, else
/// `loaded`) in `column`, or `None` where editing doesn't start: a
/// generated column, a value cut for the grid, bytes outside a binary
/// column, arrays and geometry. Without a dialect the column is a
/// document's field (`field_editor`).
pub fn editor(
    d: Option<&Dialect>,
    column: &Column,
    value: &Value,
    loaded: &Value,
) -> Option<Editor> {
    let Some(d) = d else {
        return field_editor(column, value, loaded);
    };
    let binary = column.ty.category == TypeCategory::Binary;
    if column.generated
        || matches!(value, Value::Truncated { .. })
        || (matches!(value, Value::Bytes(_)) && !binary)
    {
        return None;
    }
    let null = column.nullable.then(|| Choice {
        label: "Set NULL".into(),
        value: Value::Null,
        current: *value == Value::Null,
        null: true,
    });
    match column.ty.category {
        TypeCategory::Text | TypeCategory::Uuid | TypeCategory::Other => {
            Some(Editor::Typed(Kind::Plain))
        }
        TypeCategory::Numeric => Some(Editor::Typed(Kind::Number)),
        TypeCategory::DateTime => {
            let base = rt_sql::engines::base_name(&column.ty.engine_name);
            Some(Editor::Typed(Kind::Date {
                calendar: base.contains("date") || base.starts_with("timestamp"),
                date_only: base == "date",
            }))
        }
        TypeCategory::Json => Some(Editor::Typed(Kind::Json)),
        TypeCategory::Binary => Some(Editor::Binary {
            size: size_text(d.binary_len(value)),
            nullable: column.nullable,
        }),
        TypeCategory::Bool => {
            let now = value.as_text().and_then(rt_core::value::server_bool);
            let was = loaded.as_text().and_then(rt_core::value::server_bool);
            let choice = |b: bool| Choice {
                label: b.to_string(),
                // The loaded spelling when it was `b`, so picking it undoes
                // the edit rather than staging `true` over `t`.
                value: if was == Some(b) {
                    loaded.clone()
                } else {
                    Value::text(d.bool_text(b))
                },
                current: now == Some(b),
                null: false,
            };
            Some(Editor::Menu(
                [choice(true), choice(false)]
                    .into_iter()
                    .chain(null)
                    .collect(),
            ))
        }
        TypeCategory::Enum => Some(Editor::Menu(
            column
                .enum_labels
                .iter()
                .map(|l| Choice {
                    label: l.clone(),
                    value: Value::text(l),
                    current: value.as_text() == Some(l.as_str()),
                    null: false,
                })
                .chain(null)
                .collect(),
        )),
        TypeCategory::Array | TypeCategory::Geometry => None,
    }
}

/// A document's field: typed as its loaded value's type (else the
/// field's sampled one, else a string), `true` and `false` from a menu.
/// Binary, timestamps and other types typed text can't stand for aren't
/// edited.
fn field_editor(column: &Column, value: &Value, loaded: &Value) -> Option<Editor> {
    if matches!(value, Value::Truncated { .. }) {
        return None;
    }
    let ty = rt_core::document::edit_type(loaded, &column.ty)?;
    if ty != "bool" {
        return Some(Editor::Typed(Kind::Field(ty)));
    }
    let now = value.grid_text();
    let choice = |b: bool| Choice {
        label: b.to_string(),
        value: Value::bson(rt_core::document::bson::Bson::Boolean(b)),
        current: now.as_deref() == Some(if b { "true" } else { "false" }),
        null: false,
    };
    let null = Choice {
        label: "Set NULL".into(),
        value: Value::Null,
        current: *value == Value::Null,
        null: true,
    };
    Some(Editor::Menu(vec![choice(true), choice(false), null]))
}

/// The text a typed editor opens with: the value, or nothing for NULL;
/// a document's value as `rt_core::document::edit_text` gives it.
pub fn opening_text(value: &Value) -> String {
    match value {
        Value::Bson(_) | Value::Missing => rt_core::document::edit_text(value),
        v => v.as_text().unwrap_or_default().to_string(),
    }
}

/// Whether `text` edits in the box under the cell (a line break in it).
pub fn multi_line(text: &str) -> bool {
    text.contains(['\n', '\r'])
}

/// Typed text that can't be staged; the editor stays open and says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invalid {
    NotANumber,
    /// Not a value of a document field's type: what it isn't ("Not an
    /// ObjectId: 24 hex digits").
    NotA(&'static str),
    /// Where reading it stopped, counting from 1.
    NotJson {
        line: usize,
        column: usize,
    },
}

impl Invalid {
    /// The tag under the editor.
    pub fn message(&self) -> String {
        match self {
            Invalid::NotANumber => "Not a number".into(),
            Invalid::NotA(what) => (*what).into(),
            Invalid::NotJson { line, column } => format!("Not JSON: line {line}, column {column}"),
        }
    }
}

/// What a typed edit stages: nothing when the text is what the editor
/// opened with (so an untouched NULL stays NULL), else the text as typed
/// (numbers and dates trimmed, numbers and JSON checked).
pub fn typed(kind: Kind, before: &Value, text: &str) -> Result<Option<Value>, Invalid> {
    if text == opening_text(before) {
        return Ok(None);
    }
    match kind {
        Kind::Plain => Ok(Some(Value::text(text))),
        // Trimmed back to what it was (`5` → ` 5`): nothing to stage.
        Kind::Number | Kind::Date { .. } if text.trim() == opening_text(before) => Ok(None),
        Kind::Number => {
            let t = text.trim();
            if !is_number(t) {
                return Err(Invalid::NotANumber);
            }
            Ok(Some(Value::text(t)))
        }
        Kind::Date { .. } => Ok(Some(Value::text(text.trim()))),
        Kind::Field(ty) => rt_core::document::typed(ty, text)
            .map(Some)
            .map_err(Invalid::NotA),
        Kind::Json => {
            // `IgnoredAny` reads the syntax without converting numbers, so
            // `1e400` and 30-digit integers pass, as the servers take them.
            serde_json::from_str::<serde::de::IgnoredAny>(text).map_err(|e| Invalid::NotJson {
                line: e.line(),
                column: e.column(),
            })?;
            Ok(Some(Value::text(text)))
        }
    }
}

/// A decimal number as SQL reads one (`-1`, `+2.5`, `.5`, `1e-3`), or a
/// float's special values (`NaN`, `Infinity`, `-Infinity`); the server
/// still checks it fits the column.
fn is_number(t: &str) -> bool {
    let unsigned = t.strip_prefix(['-', '+']).unwrap_or(t);
    if ["nan", "infinity", "inf"].contains(&unsigned.to_ascii_lowercase().as_str()) {
        return true;
    }
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(i) => (&unsigned[..i], Some(&unsigned[i + 1..])),
        None => (unsigned, None),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let mantissa_ok =
        digits(whole) && digits(fraction) && !(whole.is_empty() && fraction.is_empty());
    let exponent_ok = exponent.is_none_or(|e| {
        let e = e.strip_prefix(['-', '+']).unwrap_or(e);
        !e.is_empty() && digits(e)
    });
    mantissa_ok && exponent_ok
}

/// The binary menu's first line: "NULL", "empty", "1 byte", "1,204 bytes".
pub fn size_text(len: Option<u64>) -> String {
    match len {
        None => "NULL".into(),
        Some(0) => "empty".into(),
        Some(1) => "1 byte".into(),
        Some(n) => format!("{} bytes", crate::model::text::thousands(n)),
    }
}

/// The largest file Load from File… reads.
pub const MAX_FILE_BYTES: u64 = 64 << 20;

/// Why a file wasn't loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileRefused {
    TooBig,
    Unreadable,
}

impl FileRefused {
    pub fn message(&self) -> &'static str {
        match self {
            FileRefused::TooBig => "File is over 64 MB",
            FileRefused::Unreadable => "Couldn't read the file",
        }
    }
}

/// The file's bytes, to stage into a binary cell. Blocking: run it off
/// the UI thread.
pub fn read_file(path: &Path) -> Result<Value, FileRefused> {
    let len = std::fs::metadata(path)
        .map_err(|_| FileRefused::Unreadable)?
        .len();
    if len > MAX_FILE_BYTES {
        return Err(FileRefused::TooBig);
    }
    let bytes = std::fs::read(path).map_err(|_| FileRefused::Unreadable)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(FileRefused::TooBig);
    }
    Ok(Value::Bytes(bytes.into()))
}

/// The first `YYYY-MM-DD` in `text` that is a real day (not inside a
/// longer run of digits), and where it is.
pub fn date_in(text: &str) -> Option<(Date, std::ops::Range<usize>)> {
    let b = text.as_bytes();
    let digit = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    let number = |r: std::ops::Range<usize>| text.get(r)?.parse::<i16>().ok();
    (0..b.len().saturating_sub(9)).find_map(|i| {
        let shape = (i..i + 10).all(|j| {
            if j == i + 4 || j == i + 7 {
                b[j] == b'-'
            } else {
                digit(j)
            }
        });
        if !shape || (i > 0 && digit(i - 1)) || digit(i + 10) {
            return None;
        }
        let day = Date::new(
            number(i..i + 4)?,
            i8::try_from(number(i + 5..i + 7)?).ok()?,
            i8::try_from(number(i + 8..i + 10)?).ok()?,
        )
        .ok()?;
        Some((day, i..i + 10))
    })
}

/// `text` with its date replaced by `day`, the time and zone typed after
/// it kept; text with no date becomes the day (`date_only`) or the day at
/// midnight.
pub fn with_day(text: &str, day: Date, date_only: bool) -> String {
    let day_text = day.to_string();
    match date_in(text) {
        Some((_, at)) => format!("{}{day_text}{}", &text[..at.start], &text[at.end..]),
        None if date_only => day_text,
        None => format!("{day_text} 00:00:00"),
    }
}

/// The six weeks the calendar shows for `day`'s month, Monday first.
pub fn weeks(day: Date) -> Vec<Date> {
    let first = day.first_of_month();
    let back = i64::from(first.weekday().to_monday_zero_offset());
    let start = first.checked_add((-back).days()).unwrap_or(first);
    (0..42)
        .map_while(|n: i64| start.checked_add(n.days()).ok())
        .collect()
}

/// A calendar key: a day (←→), a week (↑↓) or a month (⇞⇟) from `day`.
pub fn step(day: Date, days: i64, months: i64) -> Date {
    day.checked_add(days.days().months(months)).unwrap_or(day)
}

/// The calendar's header: "December 2026".
pub fn month_title(day: Date) -> String {
    day.strftime("%B %Y").to_string()
}

/// Today where the app runs: the calendar's "today" and where it opens on
/// text with no date.
pub fn today() -> Date {
    jiff::ZonedDateTime::now().date()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use rt_core::{ColumnType, Product, ServerInfo, Version};

    /// A SQL column's editor.
    fn editor(d: &Dialect, column: &Column, value: &Value, loaded: &Value) -> Option<Editor> {
        super::editor(Some(d), column, value, loaded)
    }

    use super::*;

    fn d(product: Product) -> Dialect {
        Dialect::for_server(&ServerInfo {
            product,
            version: Version::new(17, 0, 0),
        })
        .unwrap()
    }

    fn col_named(category: TypeCategory, engine_name: &str, nullable: bool) -> Column {
        Column {
            name: "c".into(),
            ty: ColumnType {
                engine_name: engine_name.into(),
                category,
            },
            nullable,
            default: None,
            identity: None,
            generated: false,
            comment: None,
            enum_labels: Vec::new(),
        }
    }

    fn col(category: TypeCategory, nullable: bool) -> Column {
        col_named(category, "t", nullable)
    }

    fn t(s: &str) -> Value {
        Value::text(s)
    }

    fn day(y: i16, m: i8, dd: i8) -> Date {
        Date::new(y, m, dd).unwrap()
    }

    fn menu(e: Option<Editor>) -> Vec<(String, Value, bool, bool)> {
        match e {
            Some(Editor::Menu(c)) => c
                .into_iter()
                .map(|c| (c.label, c.value, c.current, c.null))
                .collect(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn editors_per_category() {
        let pg = d(Product::Postgres);
        let typed = |category, v: &Value| editor(&pg, &col(category, true), v, v);
        assert_eq!(
            typed(TypeCategory::Text, &t("a")),
            Some(Editor::Typed(Kind::Plain))
        );
        assert_eq!(
            typed(TypeCategory::Uuid, &Value::Null),
            Some(Editor::Typed(Kind::Plain))
        );
        assert_eq!(
            typed(TypeCategory::Numeric, &t("1")),
            Some(Editor::Typed(Kind::Number))
        );
        assert_eq!(
            typed(TypeCategory::Json, &t("{}")),
            Some(Editor::Typed(Kind::Json))
        );
        for none in [TypeCategory::Array, TypeCategory::Geometry] {
            assert_eq!(typed(none, &t("x")), None, "{none:?}");
        }
        let cut = Value::Truncated {
            prefix: "ab".into(),
            total_len: 9,
        };
        assert_eq!(typed(TypeCategory::Text, &cut), None);
        assert_eq!(typed(TypeCategory::Binary, &cut), None);
        let bytes = Value::Bytes(vec![0xff].into());
        assert_eq!(typed(TypeCategory::Text, &bytes), None, "bytes in text");
        let mut generated = col(TypeCategory::Text, true);
        generated.generated = true;
        assert_eq!(editor(&pg, &generated, &t("a"), &t("a")), None);
    }

    #[test]
    fn dates_get_a_calendar_when_they_hold_a_day() {
        let pg = d(Product::Postgres);
        let kind = |name: &str| match editor(
            &pg,
            &col_named(TypeCategory::DateTime, name, true),
            &Value::Null,
            &Value::Null,
        ) {
            Some(Editor::Typed(Kind::Date {
                calendar,
                date_only,
            })) => (calendar, date_only),
            other => panic!("{name}: {other:?}"),
        };
        for (name, want) in [
            ("date", (true, true)),
            ("DATE", (true, true)),
            ("timestamp with time zone", (true, false)),
            ("timestamptz", (true, false)),
            ("TIMESTAMP(3)", (true, false)),
            ("datetime(6)", (true, false)),
            ("time", (false, false)),
            ("time with time zone", (false, false)),
            ("interval", (false, false)),
            ("year", (false, false)),
        ] {
            assert_eq!(kind(name), want, "{name}");
        }
    }

    #[test]
    fn binary_shows_its_size_per_engine() {
        let bin = col(TypeCategory::Binary, true);
        let size = |p, v: &Value| match editor(&d(p), &bin, v, v) {
            Some(Editor::Binary { size, nullable }) => {
                assert!(nullable);
                size
            }
            other => panic!("{other:?}"),
        };
        // Postgres prints bytea as `\x` hex.
        assert_eq!(size(Product::Postgres, &t("\\xde00ad")), "3 bytes");
        assert_eq!(size(Product::Postgres, &t("\\x")), "empty");
        // MySQL sends binary that reads as UTF-8 as text: its bytes count.
        assert_eq!(size(Product::MySql, &t("\\xab")), "4 bytes");
        assert_eq!(
            size(Product::Sqlite, &Value::Bytes(vec![1].into())),
            "1 byte"
        );
        assert_eq!(
            size(Product::Sqlite, &Value::Bytes(vec![0; 1204].into())),
            "1,204 bytes"
        );
        assert_eq!(size(Product::MariaDb, &Value::Null), "NULL");
        let not_null = col(TypeCategory::Binary, false);
        assert!(matches!(
            editor(&d(Product::Sqlite), &not_null, &Value::Null, &Value::Null),
            Some(Editor::Binary {
                nullable: false,
                ..
            })
        ));
    }

    #[test]
    fn files_load_as_bytes_up_to_the_limit() {
        let dir = std::env::temp_dir().join(format!("rt-cell-edit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("small.bin");
        std::fs::write(&small, [0u8, 0xff, 7]).unwrap();
        assert_eq!(
            read_file(&small),
            Ok(Value::Bytes(vec![0u8, 0xff, 7].into()))
        );
        let big = dir.join("big.bin");
        let f = std::fs::File::create(&big).unwrap();
        f.set_len(MAX_FILE_BYTES + 1).unwrap();
        assert_eq!(read_file(&big), Err(FileRefused::TooBig));
        assert_eq!(
            read_file(&dir.join("missing")),
            Err(FileRefused::Unreadable)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bool_menus_write_each_engines_spelling() {
        let bool_col = col(TypeCategory::Bool, true);
        // Postgres shows `t`: picking true stages nothing new; false is `false`.
        assert_eq!(
            menu(editor(&d(Product::Postgres), &bool_col, &t("t"), &t("t"))),
            [
                ("true".into(), t("t"), true, false),
                ("false".into(), t("false"), false, false),
                ("Set NULL".into(), Value::Null, false, true),
            ]
        );
        for p in [Product::MySql, Product::MariaDb, Product::Sqlite] {
            assert_eq!(
                menu(editor(
                    &d(p),
                    &col(TypeCategory::Bool, false),
                    &Value::Null,
                    &Value::Null
                )),
                [
                    ("true".into(), t("1"), false, false),
                    ("false".into(), t("0"), false, false),
                ],
                "{p:?}"
            );
        }
        assert_eq!(
            menu(editor(
                &d(Product::Sqlite),
                &bool_col,
                &Value::Null,
                &Value::Null
            ))[2],
            ("Set NULL".into(), Value::Null, true, true)
        );
        // Staged false over a loaded `t`: true is `t` again, undoing it.
        assert_eq!(
            menu(editor(
                &d(Product::Postgres),
                &bool_col,
                &t("false"),
                &t("t")
            ))[..2],
            [
                ("true".into(), t("t"), false, false),
                ("false".into(), t("false"), true, false),
            ]
        );
    }

    #[test]
    fn enum_menus_list_labels_in_order() {
        let mut e = col(TypeCategory::Enum, false);
        e.enum_labels = vec!["sad".into(), "ok".into(), "it's".into()];
        assert_eq!(
            menu(editor(&d(Product::MySql), &e, &t("ok"), &t("ok"))),
            [
                ("sad".into(), t("sad"), false, false),
                ("ok".into(), t("ok"), true, false),
                ("it's".into(), t("it's"), false, false),
            ]
        );
    }

    #[test]
    fn typed_edits_stage() {
        // Untouched: nothing, NULL included.
        assert_eq!(typed(Kind::Plain, &Value::Null, ""), Ok(None));
        assert_eq!(typed(Kind::Plain, &t("a"), "a"), Ok(None));
        // Text stages exactly what was typed, an emptied cell as ''.
        assert_eq!(typed(Kind::Plain, &t("a"), ""), Ok(Some(t(""))));
        assert_eq!(
            typed(Kind::Plain, &t("a"), " b\n c "),
            Ok(Some(t(" b\n c ")))
        );
        assert_eq!(typed(Kind::Plain, &Value::Null, "x"), Ok(Some(t("x"))));
        // Numbers: trimmed and checked.
        for ok in [
            "1",
            "-12",
            "+3.5",
            ".5",
            "5.",
            "1e9",
            "2.5E-3",
            "NaN",
            "-Infinity",
        ] {
            assert_eq!(
                typed(Kind::Number, &t("0"), &format!(" {ok} ")),
                Ok(Some(t(ok))),
                "{ok}"
            );
        }
        for bad in ["", "abc", "1.2.3", "1e", "e5", ".", "-", "1,5", "0x10", "١"] {
            assert_eq!(
                typed(Kind::Number, &t("0"), bad),
                Err(Invalid::NotANumber),
                "{bad:?}"
            );
        }
        // An untouched NULL number isn't checked.
        assert_eq!(typed(Kind::Number, &Value::Null, ""), Ok(None));
        // Only spaces added: nothing changed, nothing staged.
        assert_eq!(typed(Kind::Number, &t("5"), " 5 "), Ok(None));
        // Dates: trimmed, the server reads them.
        let date = Kind::Date {
            calendar: true,
            date_only: false,
        };
        assert_eq!(
            typed(date, &Value::Null, " 2026-12-07 09:30 "),
            Ok(Some(t("2026-12-07 09:30")))
        );
        assert_eq!(
            typed(date, &t("today"), "tomorrow"),
            Ok(Some(t("tomorrow")))
        );
    }

    #[test]
    fn json_is_checked_and_kept_as_typed() {
        let before = t("{}");
        for ok in [
            "{\"b\": 1, \"a\": [true, null]}",
            // As typed: spacing, key order and duplicates kept.
            "{ \"a\":1,\n  \"a\":2 }",
            // Numbers a float can't hold.
            "[1e400, 123456789012345678901234567890, -0.10000000000000000000001]",
            "\"just a string\"",
            "42",
            "null",
        ] {
            assert_eq!(typed(Kind::Json, &before, ok), Ok(Some(t(ok))), "{ok}");
        }
        assert_eq!(
            typed(Kind::Json, &before, "{\n  \"a\": 1,\n}"),
            Err(Invalid::NotJson { line: 3, column: 1 })
        );
        assert_eq!(
            typed(Kind::Json, &before, "{'a': 1}"),
            Err(Invalid::NotJson { line: 1, column: 2 })
        );
        assert!(typed(Kind::Json, &before, "").is_err());
        assert!(typed(Kind::Json, &before, "[1] [2]").is_err());
        // Deep nesting is the server's to refuse, not the editor's.
        let deep = format!("{}{}", "[".repeat(500), "]".repeat(500));
        assert!(typed(Kind::Json, &before, &deep).is_ok());
        assert_eq!(
            Invalid::NotJson { line: 3, column: 7 }.message(),
            "Not JSON: line 3, column 7"
        );
        // Untouched: nothing, even when it isn't JSON.
        assert_eq!(typed(Kind::Json, &t("{bad"), "{bad"), Ok(None));
    }

    #[test]
    fn picked_days_replace_the_date_only() {
        let d7 = day(2026, 12, 7);
        assert_eq!(
            date_in("2026-02-28 13:05:00+13"),
            Some((day(2026, 2, 28), 0..10))
        );
        assert_eq!(date_in("on 2026-02-30"), None, "not a day");
        assert_eq!(date_in("12026-01-01"), None, "inside more digits");
        assert_eq!(date_in("2026-1-1"), None);
        assert_eq!(
            with_day("2026-02-28 13:05:00.123+13", d7, false),
            "2026-12-07 13:05:00.123+13"
        );
        assert_eq!(with_day("2026-02-28", d7, true), "2026-12-07");
        assert_eq!(with_day("", d7, true), "2026-12-07");
        assert_eq!(with_day("", d7, false), "2026-12-07 00:00:00");
        assert_eq!(with_day("now", d7, false), "2026-12-07 00:00:00");
    }

    #[test]
    fn the_calendar_shows_six_weeks_from_monday() {
        // December 2026 starts on a Tuesday.
        let w = weeks(day(2026, 12, 19));
        assert_eq!(w.len(), 42);
        assert_eq!(w[0], day(2026, 11, 30));
        assert_eq!(w[1], day(2026, 12, 1));
        assert_eq!(w[41], day(2027, 1, 10));
        // A month starting on a Monday starts the grid.
        assert_eq!(weeks(day(2027, 2, 14))[0], day(2027, 2, 1));
        assert_eq!(step(day(2026, 12, 31), 1, 0), day(2027, 1, 1));
        assert_eq!(step(day(2026, 12, 7), -7, 0), day(2026, 11, 30));
        assert_eq!(step(day(2026, 1, 31), 0, 1), day(2026, 2, 28));
        assert_eq!(month_title(day(2026, 12, 7)), "December 2026");
    }

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(size_text(None), "NULL");
        assert_eq!(size_text(Some(0)), "empty");
        assert_eq!(size_text(Some(1)), "1 byte");
        assert_eq!(size_text(Some(2)), "2 bytes");
        assert_eq!(size_text(Some(1_048_576)), "1,048,576 bytes");
    }

    #[test]
    fn multi_line_values() {
        assert!(multi_line("a\nb") && multi_line("a\r") && !multi_line("a b"));
        assert_eq!(opening_text(&Value::Null), "");
        assert_eq!(opening_text(&t("x\ny")), "x\ny");
    }
}
