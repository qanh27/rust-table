//! A collection browsed as the grid reads a table: one page, how many
//! documents the filters let through, one field of one document whole,
//! and every document (an export). A collection's row key is `_id`.

use bson::{Bson, Document, doc};
use rt_core::{DbError, MongoCommand, TableRef};
use rt_sql::browse::SortKey;
use rt_sql::filter::Filters;

/// The database a collection is in, which the app always names.
pub(crate) fn database(c: &TableRef) -> Result<String, DbError> {
    c.database
        .clone()
        .ok_or_else(|| DbError::other(format!("collection {} has no database", c.name)))
}

/// `sort`, then `_id` ascending unless `sort` names it, so pages don't
/// overlap.
fn order(sort: &[SortKey]) -> Document {
    let mut d = Document::new();
    for k in sort {
        d.insert(k.column.clone(), if k.descending { -1_i32 } else { 1 });
    }
    if !d.contains_key("_id") {
        d.insert("_id", 1_i32);
    }
    d
}

fn find(c: &TableRef, filters: &Filters, sort: &[SortKey]) -> Result<Document, DbError> {
    Ok(doc! {
        "find": c.name.clone(),
        "filter": crate::filter::query(filters)?,
        "sort": order(sort),
    })
}

/// `limit` documents after `offset`.
pub fn page(
    c: &TableRef,
    filters: &Filters,
    sort: &[SortKey],
    limit: u64,
    offset: u64,
) -> Result<MongoCommand, DbError> {
    let mut command = find(c, filters, sort)?;
    command.insert("skip", clamp(offset));
    command.insert("limit", clamp(limit));
    Ok(MongoCommand {
        database: database(c)?,
        command,
    })
}

/// Every document `filters` lets through, in order.
pub fn rows(c: &TableRef, filters: &Filters, sort: &[SortKey]) -> Result<MongoCommand, DbError> {
    Ok(MongoCommand {
        database: database(c)?,
        command: find(c, filters, sort)?,
    })
}

/// The one field of [`whole`]'s rows: the document itself.
pub const WHOLE: &str = "document";

/// As [`rows`], each document whole as the one field [`WHOLE`] (an
/// export as JSON: every field, however late it first appears).
pub fn whole(c: &TableRef, filters: &Filters, sort: &[SortKey]) -> Result<MongoCommand, DbError> {
    let find = find(c, filters, sort)?;
    let mut pipeline =
        vec![doc! { "$match": find.get_document("filter").cloned().unwrap_or_default() }];
    if let Ok(s) = find.get_document("sort")
        && !s.is_empty()
    {
        pipeline.push(doc! { "$sort": s.clone() });
    }
    pipeline.push(doc! { "$project": { "_id": 0_i32, WHOLE: "$$ROOT" } });
    Ok(MongoCommand {
        database: database(c)?,
        command: doc! { "aggregate": c.name.clone(), "pipeline": pipeline, "cursor": {} },
    })
}

/// How many documents `filters` lets through: one row, `n` first.
pub fn count(c: &TableRef, filters: &Filters) -> Result<MongoCommand, DbError> {
    Ok(MongoCommand {
        database: database(c)?,
        command: doc! { "count": c.name.clone(), "query": crate::filter::query(filters)? },
    })
}

/// `field` of the document whose `_id` is `id`, whole: one row, one column
/// (none when the document lacks it).
pub fn value(c: &TableRef, field: &str, id: Bson) -> Result<MongoCommand, DbError> {
    let mut projection = doc! { field: 1_i32 };
    if field != "_id" {
        projection.insert("_id", 0_i32);
    }
    Ok(MongoCommand {
        database: database(c)?,
        command: doc! {
            "find": c.name.clone(),
            "filter": { "_id": id },
            "projection": projection,
            "limit": 1_i64,
        },
    })
}

fn clamp(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn people() -> TableRef {
        TableRef {
            database: Some("shop".into()),
            schema: None,
            name: "people".into(),
        }
    }

    #[test]
    fn a_page_is_ordered_then_by_id() {
        let sort = [SortKey {
            column: "born".into(),
            descending: true,
        }];
        let c = page(&people(), &Filters::default(), &sort, 100, 200).unwrap();
        assert_eq!(c.database, "shop");
        assert_eq!(
            c.command,
            doc! {
                "find": "people", "filter": {}, "sort": { "born": -1, "_id": 1 },
                "skip": 200_i64, "limit": 100_i64,
            }
        );
        assert_eq!(
            c.text(),
            "use shop; db.runCommand({ find: \"people\", filter: {}, sort: { born: -1, _id: 1 }, \
             skip: 200, limit: 100 })"
        );
    }

    #[test]
    fn count_and_value() {
        let mut t = people();
        let c = count(&t, &Filters::default()).unwrap();
        assert_eq!(c.database, "shop");
        t.database = None;
        assert!(count(&t, &Filters::default()).is_err());
        assert_eq!(c.command, doc! { "count": "people", "query": {} });
        let v = value(&people(), "bio", Bson::Int32(4)).unwrap();
        assert_eq!(
            v.command,
            doc! {
                "find": "people", "filter": { "_id": 4 },
                "projection": { "bio": 1, "_id": 0 }, "limit": 1_i64,
            }
        );
    }
}
