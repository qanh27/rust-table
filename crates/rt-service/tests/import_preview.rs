//! M4-05: the fixture CSVs (`tests/fixtures/csv`) preview and map as the
//! import sheet shows them.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::BufReader;
use std::path::PathBuf;

use rt_core::{Column, ColumnType, TypeCategory};
use rt_service::formats::{CsvOptions, NullAs};
use rt_service::import::{Preview, auto_map, preview};

fn fixture(name: &str, opts: &CsvOptions) -> Preview {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/csv")
        .join(name);
    let file = std::fs::File::open(&path).unwrap();
    preview(BufReader::new(file), opts).unwrap()
}

fn values(p: &Preview, null: NullAs) -> Vec<Vec<Option<String>>> {
    p.rows
        .iter()
        .map(|r| {
            r.iter()
                .map(|f| f.value(null).map(str::to_string))
                .collect()
        })
        .collect()
}

fn table() -> Vec<Column> {
    ["id", "name", "note"]
        .map(|name| Column {
            name: name.into(),
            ty: ColumnType {
                engine_name: "text".into(),
                category: TypeCategory::Text,
            },
            nullable: true,
            default: None,
            identity: None,
            generated: false,
            comment: None,
            enum_labels: Vec::new(),
        })
        .into()
}

fn s(v: &str) -> Option<String> {
    Some(v.to_string())
}

#[test]
fn fixtures_preview_and_map() {
    let opts = CsvOptions::default();
    // A byte-order mark and CRLF: the first name is "Id", not "\u{feff}Id".
    let p = fixture("bom_crlf.csv", &opts);
    assert_eq!(p.columns, ["Id", "Name", "Note"]);
    assert_eq!(
        values(&p, NullAs::Empty),
        [
            vec![s("1"), s("ann"), s("first")],
            vec![s("2"), s("bob"), s("second, with comma")],
        ]
    );
    assert_eq!(
        auto_map(&table(), &p.columns, true),
        [Some(0), Some(1), Some(2)]
    );
    assert!(p.misfits.is_empty());

    // Line breaks inside quotes stay as they are (CRLF too).
    let p = fixture("quoted_newlines.csv", &opts);
    assert_eq!(
        values(&p, NullAs::Empty),
        [
            vec![s("1"), s("ann"), s("line one\nline two")],
            vec![s("2"), s("bob \"the\" builder"), s("cr\r\nlf")],
        ]
    );

    // Empty is NULL, "" an empty string; with \N, only an unquoted \N is.
    let p = fixture("empty_vs_null.csv", &opts);
    assert_eq!(
        values(&p, NullAs::Empty),
        [
            vec![s("1"), None, s("")],
            vec![s("2"), s(""), None],
            vec![s("3"), s("\\N"), s("\\N")],
        ]
    );
    assert_eq!(
        values(&p, NullAs::BackslashN),
        [
            vec![s("1"), s(""), s("")],
            vec![s("2"), s(""), s("")],
            vec![s("3"), None, s("\\N")],
        ]
    );

    // No header, semicolons: columns by position.
    let semi = CsvOptions {
        delimiter: ';',
        header: false,
        ..CsvOptions::default()
    };
    let p = fixture("no_header_semicolon.csv", &semi);
    assert_eq!(p.columns, ["1", "2", "3"]);
    assert_eq!(
        values(&p, NullAs::Empty),
        [vec![s("1"), s("ann"), s("x")], vec![s("2"), s("bob"), None]]
    );
    assert_eq!(
        auto_map(&table(), &p.columns, false),
        [Some(0), Some(1), Some(2)]
    );
    // Read with the wrong delimiter: one column, nothing maps by name.
    let p = fixture("no_header_semicolon.csv", &CsvOptions::default());
    assert_eq!(p.columns, ["1;ann;x"]);
    assert_eq!(auto_map(&table(), &p.columns, true), [None, None, None]);
}
