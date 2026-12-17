//! The catalog of a MongoDB server: its databases, a database's
//! collections and views, and a collection's fields, found in a sample of
//! [`SAMPLE`](crate::SAMPLE) documents (MongoDB keeps no list of them). A
//! field's type is the one type its sampled values have, else "mixed"; it
//! may be absent ("nullable") when some sampled document lacks it or holds
//! null. Fields come in the order they first appear in a document.

use std::sync::Arc;

use bson::{Document, doc};
use rt_core::{
    CatalogData, CatalogRequest, Column, DbError, DbObject, MongoCommand, ObjectKind, TableKind,
    TableSchema,
};

/// The commands `request` takes, in order; their documents go to
/// [`parse`] as one list each.
pub fn queries(request: &CatalogRequest) -> Result<Vec<MongoCommand>, DbError> {
    let on = |database: &str, command: Document| MongoCommand {
        database: database.to_string(),
        command,
    };
    Ok(match request {
        CatalogRequest::Databases => vec![on(
            "admin",
            doc! { "listDatabases": 1, "nameOnly": true, "authorizedDatabases": true },
        )],
        CatalogRequest::Objects { database } => vec![on(
            database,
            doc! { "listCollections": 1, "nameOnly": true, "authorizedCollections": true },
        )],
        CatalogRequest::Table(t) => {
            let database = &crate::browse::database(t)?;
            vec![
                on(
                    database,
                    doc! {
                        "listCollections": 1,
                        "filter": { "name": t.name.clone() },
                        "nameOnly": true,
                        "authorizedCollections": true,
                    },
                ),
                on(database, fields(&t.name)),
                on(database, doc! { "count": t.name.clone() }),
            ]
        }
        other => {
            return Err(DbError::other(format!(
                "MongoDB has no {} to read",
                unread(other)
            )));
        }
    })
}

/// What a request the catalog doesn't read asks for, in words.
fn unread(request: &CatalogRequest) -> &'static str {
    match request {
        CatalogRequest::Ddl(_) => "CREATE text",
        CatalogRequest::Origins(_) => "column origins",
        CatalogRequest::Relations { .. } => "foreign keys",
        CatalogRequest::Definition(_) => "definitions",
        CatalogRequest::IdColumns { .. } => "id columns",
        CatalogRequest::Access(_) => "table privileges",
        CatalogRequest::Roles => "roles here",
        CatalogRequest::Grants { .. } => "grants",
        CatalogRequest::Schema { .. } => "schema to compare",
        CatalogRequest::Databases | CatalogRequest::Objects { .. } | CatalogRequest::Table(_) => {
            "such catalog"
        }
    }
}

/// A sample's fields: one document per field, `{_id: name, types, seen,
/// at}`, in the order they first appear.
fn fields(collection: &str) -> Document {
    doc! {
        "aggregate": collection,
        "pipeline": [
            { "$sample": { "size": crate::SAMPLE } },
            { "$project": { "_id": 0, "f": { "$objectToArray": "$$ROOT" } } },
            { "$unwind": { "path": "$f", "includeArrayIndex": "i" } },
            { "$group": {
                "_id": "$f.k",
                "types": { "$addToSet": { "$type": "$f.v" } },
                "seen": { "$sum": 1 },
                "at": { "$min": "$i" },
            } },
            { "$sort": { "at": 1, "_id": 1 } },
        ],
        "cursor": {},
    }
}

/// `results`: each command's documents, in [`queries`]' order.
pub fn parse(request: &CatalogRequest, results: &[Vec<Document>]) -> Result<CatalogData, DbError> {
    let result = |i: usize| {
        results
            .get(i)
            .ok_or_else(|| DbError::other("a catalog command gave no result"))
    };
    Ok(match request {
        CatalogRequest::Databases => {
            let mut names: Vec<String> = result(0)?
                .first()
                .and_then(|reply| reply.get_array("databases").ok())
                .into_iter()
                .flatten()
                .filter_map(|d| d.as_document()?.get_str("name").ok().map(str::to_string))
                .collect();
            names.sort();
            CatalogData::Databases(names)
        }
        CatalogRequest::Objects { .. } => {
            let mut objects: Vec<DbObject> = result(0)?
                .iter()
                .filter_map(|c| {
                    let name = c.get_str("name").ok()?;
                    // The server's own (`system.views`, `system.profile`).
                    if name.starts_with("system.") {
                        return None;
                    }
                    Some(DbObject {
                        schema: None,
                        name: name.to_string(),
                        kind: if c.get_str("type") == Ok("view") {
                            ObjectKind::View
                        } else {
                            ObjectKind::Table
                        },
                        table: None,
                        estimated_rows: None,
                    })
                })
                .collect();
            objects.sort_by(|a, b| a.name.cmp(&b.name));
            CatalogData::Objects(objects)
        }
        CatalogRequest::Table(t) => {
            let Some(entry) = result(0)?.first() else {
                return Err(DbError::other(format!("there is no collection {}", t.name)));
            };
            let view = entry.get_str("type") == Ok("view");
            let total = result(2)?
                .first()
                .and_then(|reply| number(reply.get("n")?))
                .unwrap_or(0);
            let sampled = total.min(crate::SAMPLE);
            let columns = result(1)?
                .iter()
                .filter_map(|f| column(f, sampled))
                .collect();
            CatalogData::Table(Arc::new(TableSchema {
                table: t.clone(),
                kind: if view {
                    TableKind::View
                } else {
                    TableKind::Table
                },
                columns,
                primary_key: (!view).then(|| vec!["_id".to_string()]),
                primary_key_name: None,
                unique_keys: Vec::new(),
                indexes: Vec::new(),
                foreign_keys: Vec::new(),
                checks: Vec::new(),
                exclusions: Vec::new(),
                comment: None,
                triggers: Vec::new(),
            }))
        }
        other => {
            return Err(DbError::other(format!(
                "MongoDB has no {} to read",
                unread(other)
            )));
        }
    })
}

/// One field of the sample, as a column.
fn column(field: &Document, sampled: i64) -> Option<Column> {
    let name = field.get_str("_id").ok()?.to_string();
    let types: Vec<&str> = field
        .get_array("types")
        .ok()?
        .iter()
        .filter_map(|t| t.as_str())
        .collect();
    let seen = field.get("seen").and_then(number).unwrap_or(0);
    Some(Column {
        nullable: seen < sampled || types.contains(&"null"),
        ty: rt_core::document::field_type(types),
        name,
        default: None,
        identity: None,
        generated: false,
        comment: None,
        enum_labels: Vec::new(),
    })
}

fn number(v: &bson::Bson) -> Option<i64> {
    match v {
        bson::Bson::Int32(n) => Some(i64::from(*n)),
        bson::Bson::Int64(n) => Some(*n),
        bson::Bson::Double(x) => Some(*x as i64),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rt_core::TableRef;

    #[test]
    fn databases_and_collections() {
        let reply = doc! { "databases": [ { "name": "shop" }, { "name": "admin" } ], "ok": 1 };
        assert_eq!(
            parse(&CatalogRequest::Databases, &[vec![reply]]).unwrap(),
            CatalogData::Databases(vec!["admin".into(), "shop".into()])
        );
        let request = CatalogRequest::Objects {
            database: "shop".into(),
        };
        let docs = vec![
            doc! { "name": "orders", "type": "collection" },
            doc! { "name": "system.views", "type": "collection" },
            doc! { "name": "big_orders", "type": "view" },
        ];
        let CatalogData::Objects(objects) = parse(&request, &[docs]).unwrap() else {
            panic!()
        };
        let named: Vec<(&str, ObjectKind)> =
            objects.iter().map(|o| (o.name.as_str(), o.kind)).collect();
        assert_eq!(
            named,
            [
                ("big_orders", ObjectKind::View),
                ("orders", ObjectKind::Table)
            ]
        );
    }

    #[test]
    fn a_collection_is_its_sampled_fields() {
        let t = TableRef {
            database: Some("shop".into()),
            schema: None,
            name: "people".into(),
        };
        let request = CatalogRequest::Table(t.clone());
        let commands = queries(&request).unwrap();
        assert_eq!(commands.len(), 3);
        assert!(commands.iter().all(|c| c.database == "shop"));
        let results = [
            vec![doc! { "name": "people", "type": "collection" }],
            vec![
                doc! { "_id": "_id", "types": ["objectId"], "seen": 3, "at": 0_i64 },
                doc! { "_id": "name", "types": ["string"], "seen": 3, "at": 1_i64 },
                doc! { "_id": "age", "types": ["int", "null"], "seen": 3, "at": 2_i64 },
                doc! { "_id": "tag", "types": ["string", "int"], "seen": 1, "at": 3_i64 },
            ],
            vec![doc! { "n": 3, "ok": 1.0 }],
        ];
        let CatalogData::Table(s) = parse(&request, &results).unwrap() else {
            panic!()
        };
        let cols: Vec<(&str, &str, bool)> = s
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.ty.engine_name.as_str(), c.nullable))
            .collect();
        assert_eq!(
            cols,
            [
                ("_id", "objectId", false),
                ("name", "string", false),
                ("age", "int", true),
                ("tag", "mixed", true),
            ]
        );
        assert_eq!(s.primary_key, Some(vec!["_id".to_string()]));
        assert_eq!(s.kind, TableKind::Table);
        assert!(queries(&CatalogRequest::Roles).is_err());
    }
}
