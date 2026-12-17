//! Import CSV: the sheet's
//! choices, kept for the app session, and the words and rows it shows. No
//! GPUI here (the preview's grid data is plain data).

use std::path::PathBuf;

use rt_core::{Column, TableRef, Value};
use rt_service::formats::CsvOptions;
use rt_service::import::{Plan, Preview};
use serde::Deserialize;

use crate::components::data_grid::GridData;
use crate::model::grid::GridColumn;
use crate::model::text::thousands;
use crate::model::transfer::export::CsvChoice;

/// Rows per batch, with Transaction "Batches".
pub const BATCH: u64 = 1_000;

/// One choice on the sheet.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub enum Choice {
    Csv(CsvChoice),
    /// On error: Skip the row (else Stop).
    SkipBad(bool),
    /// Transaction: Batches (else One).
    Batches(bool),
}

/// The sheet's options.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    pub csv: CsvOptions,
    pub skip_bad: bool,
    pub batches: bool,
}

impl Draft {
    /// Whether the file must be read again (a CSV option changed).
    pub fn choose(&mut self, choice: &Choice) -> bool {
        match choice {
            Choice::Csv(c) => {
                c.apply(&mut self.csv);
                return true;
            }
            Choice::SkipBad(on) => self.skip_bad = *on,
            Choice::Batches(on) => self.batches = *on,
        }
        false
    }

    /// What the service runs: `None` while no column takes a value.
    pub fn plan(
        &self,
        table: &TableRef,
        columns: &[Column],
        mapping: &[Option<usize>],
        path: PathBuf,
    ) -> Option<Plan> {
        let (columns, sources): (Vec<Column>, Vec<usize>) = columns
            .iter()
            .zip(mapping)
            .filter(|(c, _)| !c.generated)
            .filter_map(|(c, m)| Some((c.clone(), (*m)?)))
            .unzip();
        (!columns.is_empty()).then(|| Plan {
            table: table.clone(),
            columns,
            sources,
            path,
            csv: self.csv.clone(),
            skip_bad: self.skip_bad,
            batch: self.batches.then_some(BATCH),
        })
    }
}

/// A file column in a mapping popup: "1 · id", or "1" with no header.
pub fn file_column(i: usize, name: &str, header: bool) -> String {
    if header {
        format!("{} · {name}", i + 1)
    } else {
        (i + 1).to_string()
    }
}

/// The line under the columns.
pub fn mapped_line(mapped: usize, columns: usize) -> String {
    let noun = if columns == 1 { "column" } else { "columns" };
    if mapped < columns {
        format!("{mapped} of {columns} {noun} from the file; the rest take their defaults.")
    } else {
        format!("{mapped} of {columns} {noun} from the file.")
    }
}

/// The line over an empty preview's grid, when the file has no rows.
pub fn empty_line(p: &Preview) -> Option<&'static str> {
    p.rows.is_empty().then_some("The file has no rows.")
}

/// The line under the preview when some rows don't fit.
pub fn misfit_line(p: &Preview) -> Option<String> {
    let (row, fields) = *p.misfits.first()?;
    let width = p.columns.len();
    let first = rt_service::import::misfit(row, fields, width);
    Some(match p.misfits.len() - 1 {
        0 => first,
        1 => format!("{first} 1 more row doesn't fit either."),
        n => format!("{first} {n} more rows don't fit either."),
    })
}

/// A file's size: "12 bytes", "820 KB", "1.2 MB".
pub fn size_text(bytes: u64) -> String {
    const K: f64 = 1000.0;
    let b = bytes as f64;
    if bytes < 1000 {
        format!("{bytes} bytes")
    } else if b < K * K {
        format!("{:.0} KB", b / K)
    } else if b < K * K * K {
        format!("{:.1} MB", b / (K * K))
    } else {
        format!("{:.1} GB", b / (K * K * K))
    }
}

/// The confirmation's `muted` line.
pub fn confirm_note(rows: u64, table: &str, batches: bool) -> String {
    let n = crate::model::text::rows_text(rows);
    let how = if batches {
        format!("batches of {}", thousands(BATCH))
    } else {
        "one transaction".to_string()
    };
    format!("× {n} into {table} · {how}")
}

/// The confirmation's `muted` line for documents into a collection.
pub fn documents_note(documents: u64, collection: &str) -> String {
    let n = crate::model::text::plural(documents, "document");
    let batch = thousands(rt_service::import::DOC_BATCH as u64);
    format!("× {n} into {collection} · {batch} a command, no transaction")
}

/// The failure notice's error line prefix and its last line: where it
/// stopped and what stays.
pub fn stopped(row: u64, kept: u64) -> (String, String) {
    let after = match kept {
        0 => "Nothing was imported.".to_string(),
        1 => "The 1 row before it stays.".to_string(),
        n => format!("The {} rows before it stay.", thousands(n)),
    };
    (format!("Row {}: ", thousands(row)), after)
}

/// What a COMMIT lost mid-import left: only
/// earlier batches are known to stay.
pub fn commit_unknown(kept: u64) -> Option<String> {
    match kept {
        0 => None,
        1 => Some("The 1 row of earlier batches stays.".into()),
        n => Some(format!(
            "The {} rows of earlier batches stay.",
            thousands(n)
        )),
    }
}

/// The preview grid: the columns that take a value, headed as the
/// table's, with the values that would go in.
pub fn preview_grid(
    p: &Preview,
    columns: &[Column],
    mapping: &[Option<usize>],
    csv: &CsvOptions,
) -> GridData {
    let taken: Vec<(&Column, usize)> = columns
        .iter()
        .zip(mapping)
        .filter_map(|(c, m)| Some((c, (*m)?)))
        .collect();
    GridData {
        columns: taken
            .iter()
            .map(|(c, _)| GridColumn::typed(&c.name, &c.ty, false))
            .collect(),
        rows: p
            .rows
            .iter()
            .map(|row| {
                taken
                    .iter()
                    .map(|(_, i)| {
                        row.get(*i)
                            .and_then(|f| f.value(csv.null))
                            .map_or(Value::Null, Value::text)
                    })
                    .collect()
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use rt_core::{ColumnType, TypeCategory};
    use rt_service::import::Field;

    use super::*;

    fn col(name: &str, generated: bool) -> Column {
        Column {
            name: name.into(),
            ty: ColumnType {
                engine_name: "INT".into(),
                category: TypeCategory::Numeric,
            },
            nullable: true,
            default: None,
            identity: None,
            generated,
            comment: None,
            enum_labels: Vec::new(),
        }
    }

    fn field(text: &str, quoted: bool) -> Field {
        Field {
            text: text.into(),
            quoted,
        }
    }

    #[test]
    fn plan_takes_mapped_columns_only() {
        let mut d = Draft::default();
        let t = TableRef::new("orders");
        let columns = [col("id", false), col("total", true), col("note", false)];
        let path = PathBuf::from("/tmp/o.csv");
        assert_eq!(
            d.plan(&t, &columns, &[None, None, None], path.clone()),
            None
        );
        // A generated column's mapping is never used.
        let p = d.plan(&t, &columns, &[Some(2), Some(0), Some(1)], path.clone());
        let p = p.unwrap();
        assert_eq!(
            p.columns
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["id", "note"]
        );
        assert_eq!(p.sources, [2, 1]);
        assert_eq!((p.skip_bad, p.batch), (false, None));
        assert!(!d.choose(&Choice::SkipBad(true)));
        assert!(!d.choose(&Choice::Batches(true)));
        assert!(d.choose(&Choice::Csv(CsvChoice::Delimiter(';'))));
        let p = d.plan(&t, &columns, &[Some(0), None, None], path).unwrap();
        assert_eq!(
            (p.skip_bad, p.batch, p.csv.delimiter),
            (true, Some(BATCH), ';')
        );
    }

    #[test]
    fn words() {
        assert_eq!(file_column(0, "id", true), "1 · id");
        assert_eq!(file_column(1, "x", false), "2");
        assert_eq!(
            mapped_line(3, 4),
            "3 of 4 columns from the file; the rest take their defaults."
        );
        assert_eq!(mapped_line(1, 1), "1 of 1 column from the file.");
        assert_eq!(size_text(12), "12 bytes");
        assert_eq!(size_text(820_400), "820 KB");
        assert_eq!(size_text(1_204_000), "1.2 MB");
        assert_eq!(
            confirm_note(12_000, "orders", false),
            "× 12,000 rows into orders · one transaction"
        );
        assert_eq!(
            confirm_note(1, "orders", true),
            "× 1 row into orders · batches of 1,000"
        );
        assert_eq!(
            stopped(9_001, 0),
            (
                "Row 9,001: ".to_string(),
                "Nothing was imported.".to_string()
            )
        );
        assert_eq!(stopped(9_001, 9_000).1, "The 9,000 rows before it stay.");
        assert_eq!(commit_unknown(0), None);
        assert_eq!(
            commit_unknown(1).as_deref(),
            Some("The 1 row of earlier batches stays.")
        );
        assert_eq!(
            commit_unknown(9_000).as_deref(),
            Some("The 9,000 rows of earlier batches stay.")
        );
        let mut p = Preview {
            columns: vec!["id".into(), "name".into()],
            rows: vec![],
            misfits: vec![(7, 5)],
        };
        assert_eq!(
            misfit_line(&p).as_deref(),
            Some("Row 7 has 5 fields; the first row has 2.")
        );
        p.misfits.extend([(9, 1), (12, 3)]);
        assert_eq!(
            misfit_line(&p).as_deref(),
            Some("Row 7 has 5 fields; the first row has 2. 2 more rows don't fit either.")
        );
    }

    #[test]
    fn preview_shows_what_goes_in() {
        let p = Preview {
            columns: vec!["name".into(), "id".into()],
            rows: vec![
                vec![field("", false), field("1", false)],
                vec![field("", true), field("2", false)],
            ],
            misfits: vec![],
        };
        let columns = [col("id", false), col("name", false), col("note", false)];
        let g = preview_grid(
            &p,
            &columns,
            &[Some(1), Some(0), None],
            &CsvOptions::default(),
        );
        assert_eq!(
            g.columns
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["id", "name"]
        );
        assert_eq!(g.columns[0].hint, "int");
        assert_eq!(
            g.rows,
            [
                vec![Value::text("1"), Value::Null],
                vec![Value::text("2"), Value::text("")],
            ]
        );
    }
}
