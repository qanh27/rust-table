//! The catalog of a MongoDB server: its databases, a database's
//! collections and views, and a collection's fields, found in a sample of
//! [`SAMPLE`](crate::SAMPLE) documents (MongoDB keeps no list of them). A
//! field's type is the one type its sampled values have, else "mixed"; it
//! may be absent ("nullable") when some sampled document lacks it or holds
//! null. Fields come in the order they first appear in a document.
//!
//! The Structure tab reads a collection's indexes with the fields, and as
//! its "DDL" the shell calls that would make it again: `createCollection`
//! with its options (the validator among them) or `createView`, then a
//! `createIndex` for each index but `_id`'s.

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
                on(database, doc! { "listIndexes": t.name.clone() }),
            ]
        }
        // The collections first; each one's sample follows ([`then`]).
        CatalogRequest::Relations { database } | CatalogRequest::IdColumns { database } => {
            vec![on(
                database,
                doc! { "listCollections": 1, "authorizedCollections": true },
            )]
        }
        CatalogRequest::Definition(o) => vec![
            on(
                &o.database,
                doc! {
                    "listCollections": 1,
                    "filter": { "name": o.name.clone() },
                    "authorizedCollections": true,
                },
            ),
            on(&o.database, doc! { "listIndexes": o.name.clone() }),
        ],
        CatalogRequest::Ddl(t) => {
            let database = &crate::browse::database(t)?;
            vec![
                on(
                    database,
                    doc! {
                        "listCollections": 1,
                        "filter": { "name": t.name.clone() },
                        "authorizedCollections": true,
                    },
                ),
                on(database, doc! { "listIndexes": t.name.clone() }),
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

/// `value` as the shell prints it.
fn shell(value: bson::Bson) -> String {
    rt_core::document::Bson(value).shell()
}

/// `db.<name>`, or `db.getCollection("…")` for a name the shell can't
/// take after `db.`.
fn collection(name: &str) -> String {
    if crate::shell::is_name(name) {
        format!("db.{name}")
    } else {
        format!("db.getCollection({})", shell(name.into()))
    }
}

/// The shell calls that make `name` again: from its `listCollections`
/// entry and its `listIndexes` documents.
fn shell_ddl(name: &str, entry: &Document, indexes: &[Document]) -> String {
    let options = entry.get_document("options").cloned().unwrap_or_default();
    let quoted = shell(name.into());
    let mut out = if entry.get_str("type") == Ok("view") {
        let on = options.get_str("viewOn").unwrap_or_default();
        let pipeline = options
            .get("pipeline")
            .cloned()
            .unwrap_or(bson::Bson::Array(Vec::new()));
        format!(
            "db.createView({quoted}, {}, {})",
            shell(on.into()),
            shell(pipeline)
        )
    } else if options.is_empty() {
        format!("db.createCollection({quoted})")
    } else {
        format!(
            "db.createCollection({quoted}, {})",
            shell(bson::Bson::Document(options))
        )
    };
    out.push('\n');
    for i in indexes {
        if i.get_str("name") == Ok("_id_") {
            continue;
        }
        let Ok(key) = i.get_document("key") else {
            continue;
        };
        let mut rest = i.clone();
        for k in ["v", "key", "ns"] {
            rest.remove(k);
        }
        out.push_str(&format!(
            "{}.createIndex({}, {})\n",
            collection(name),
            shell(bson::Bson::Document(key.clone())),
            shell(bson::Bson::Document(rest))
        ));
    }
    out
}

/// One `listIndexes` document as an index: each key part as `field 1`,
/// `field -1`, `field text`…; `key` names the fields when every part is
/// ascending or descending; the method is the special kind (`text`,
/// `2dsphere`, `hashed`), a TTL or sparse; the predicate the partial
/// filter.
fn index(i: &Document) -> Option<rt_core::Index> {
    let key = i.get_document("key").ok()?;
    let mut special = None;
    let mut plain = true;
    let columns = key
        .iter()
        .map(|(field, v)| {
            let part = match v {
                bson::Bson::String(s) => {
                    special = Some(s.clone());
                    plain = false;
                    s.clone()
                }
                v => number(v).map_or_else(|| shell(v.clone()), |n| n.to_string()),
            };
            format!("{field} {part}")
        })
        .collect();
    let mut method: Vec<String> = special.into_iter().collect();
    if let Some(seconds) = i.get("expireAfterSeconds").and_then(number) {
        method.push(format!("TTL {seconds}s"));
    }
    if i.get_bool("sparse") == Ok(true) {
        method.push("sparse".into());
    }
    Some(rt_core::Index {
        name: i.get_str("name").ok()?.to_string(),
        columns,
        key: plain.then(|| key.keys().cloned().collect()),
        unique: i.get_bool("unique") == Ok(true) || i.get_str("name") == Ok("_id_"),
        method: (!method.is_empty()).then(|| method.join(", ")),
        predicate: i
            .get_document("partialFilterExpression")
            .ok()
            .map(|p| shell(bson::Bson::Document(p.clone()))),
    })
}

/// What a request the catalog doesn't read asks for, in words.
fn unread(request: &CatalogRequest) -> &'static str {
    match request {
        CatalogRequest::Origins(_) => "column origins",
        CatalogRequest::Access(_) => "table privileges",
        CatalogRequest::Roles => "roles here",
        CatalogRequest::Grants { .. } => "grants",
        CatalogRequest::Schema { .. } => "schema to compare",
        CatalogRequest::Databases
        | CatalogRequest::Objects { .. }
        | CatalogRequest::Table(_)
        | CatalogRequest::Ddl(_)
        | CatalogRequest::Relations { .. }
        | CatalogRequest::IdColumns { .. }
        | CatalogRequest::Definition(_) => "such catalog",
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

/// Most collections sampled for the overview's inferred links.
pub const MAP_SAMPLED: usize = 200;

/// Commands that follow [`queries`]' once their documents are in (`first`,
/// in order): for the overview, each collection's sample of fields, at
/// most [`MAP_SAMPLED`] of them. Their documents go to [`parse`] after
/// the first ones.
pub fn then(request: &CatalogRequest, first: &[Vec<Document>]) -> Vec<MongoCommand> {
    let CatalogRequest::IdColumns { database } = request else {
        return Vec::new();
    };
    first
        .first()
        .into_iter()
        .flatten()
        .filter_map(collection_name)
        .take(MAP_SAMPLED)
        .map(|name| MongoCommand {
            database: database.clone(),
            command: fields(&name),
        })
        .collect()
}

/// A `listCollections` entry's name when it is a collection of the
/// user's (not a view, not `system.*`).
fn collection_name(entry: &Document) -> Option<String> {
    let name = entry.get_str("name").ok()?;
    (entry.get_str("type") != Ok("view") && !name.starts_with("system.")).then(|| name.to_string())
}

/// A command whose failure leaves its list empty rather than failing the
/// read: `listIndexes`, which a view refuses.
pub fn tolerated(command: &MongoCommand) -> bool {
    command.name() == "listIndexes"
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
            let indexes = results
                .get(3)
                .into_iter()
                .flatten()
                .filter_map(index)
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
                indexes,
                foreign_keys: Vec::new(),
                checks: Vec::new(),
                exclusions: Vec::new(),
                comment: None,
                triggers: Vec::new(),
            }))
        }
        CatalogRequest::Relations { database } => {
            let entries = result(0)?;
            let at = |name: &str| rt_core::TableRef {
                database: Some(database.clone()),
                schema: None,
                name: name.to_string(),
            };
            let mut tables = Vec::new();
            let mut views = Vec::new();
            for e in entries {
                let Ok(name) = e.get_str("name") else {
                    continue;
                };
                if name.starts_with("system.") {
                    continue;
                }
                if e.get_str("type") == Ok("view") {
                    let on = e
                        .get_document("options")
                        .ok()
                        .and_then(|o| o.get_str("viewOn").ok());
                    views.push(rt_core::ViewSource {
                        view: at(name),
                        tables: on.into_iter().map(at).collect(),
                    });
                } else {
                    let mut keys = rt_core::TableKeys::new(at(name));
                    keys.primary_key = Some(vec!["_id".to_string()]);
                    keys.indexed = vec![vec!["_id".to_string()]];
                    tables.push(keys);
                }
            }
            CatalogData::Relations(Arc::new(rt_core::Relations { tables, views }))
        }
        // `_id` and each field named as an id (`customer_id`,
        // `customerId`), with its sampled type: what the overview's
        // inferred links compare.
        CatalogRequest::IdColumns { database } => {
            let names: Vec<String> = result(0)?
                .iter()
                .filter_map(collection_name)
                .take(MAP_SAMPLED)
                .collect();
            let mut columns = Vec::new();
            for (i, name) in names.iter().enumerate() {
                for f in results.get(i + 1).into_iter().flatten() {
                    let Ok(field) = f.get_str("_id") else {
                        continue;
                    };
                    if !field.to_lowercase().ends_with("id") {
                        continue;
                    }
                    let types: Vec<&str> = f
                        .get_array("types")
                        .map(|t| t.iter().filter_map(|t| t.as_str()).collect())
                        .unwrap_or_default();
                    columns.push(rt_core::IdColumn {
                        table: rt_core::TableRef {
                            database: Some(database.clone()),
                            schema: None,
                            name: name.clone(),
                        },
                        column: field.to_string(),
                        ty: rt_core::document::field_type(types)
                            .engine_name
                            .to_lowercase(),
                    });
                }
            }
            CatalogData::IdColumns(columns)
        }
        CatalogRequest::Definition(o) => {
            let Some(entry) = result(0)?.first() else {
                return Err(DbError::other(format!("there is no collection {}", o.name)));
            };
            let indexes = results.get(1).map_or(&[][..], Vec::as_slice);
            CatalogData::Definition(Some(shell_ddl(&o.name, entry, indexes)))
        }
        CatalogRequest::Ddl(t) => {
            let Some(entry) = result(0)?.first() else {
                return Err(DbError::other(format!("there is no collection {}", t.name)));
            };
            let indexes = results.get(1).map_or(&[][..], Vec::as_slice);
            CatalogData::Ddl(Some(shell_ddl(&t.name, entry, indexes)))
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
    // How often it is there, and its types when it has several.
    let mut comment = match sampled {
        0 => String::new(),
        n if seen >= n => "in every document".to_string(),
        n => format!("in {}%", (seen * 100 / n).max(1)),
    };
    if types.len() > 1 {
        comment.push_str(&format!(" · {}", types.join(", ")));
    }
    Some(Column {
        nullable: seen < sampled || types.contains(&"null"),
        ty: rt_core::document::field_type(types),
        name,
        default: None,
        identity: None,
        generated: false,
        comment: (!comment.is_empty()).then_some(comment),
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
        assert_eq!(commands.len(), 4);
        assert!(tolerated(&commands[3]));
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
            vec![
                doc! { "v": 2, "key": { "_id": 1 }, "name": "_id_" },
                doc! { "v": 2, "key": { "name": 1, "age": -1 }, "name": "name_1_age_-1", "unique": true },
                doc! { "v": 2, "key": { "bio": "text" }, "name": "bio_text", "partialFilterExpression": { "age": { "$gt": 18 } } },
            ],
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
        let comments: Vec<Option<&str>> = s.columns.iter().map(|c| c.comment.as_deref()).collect();
        assert_eq!(
            comments,
            [
                Some("in every document"),
                Some("in every document"),
                Some("in every document · int, null"),
                Some("in 33% · string, int"),
            ]
        );
        let ix: Vec<(&str, String, bool, Option<&str>)> = s
            .indexes
            .iter()
            .map(|i| {
                (
                    i.name.as_str(),
                    i.columns.join(", "),
                    i.unique,
                    i.method.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            ix,
            [
                ("_id_", "_id 1".to_string(), true, None),
                ("name_1_age_-1", "name 1, age -1".to_string(), true, None),
                ("bio_text", "bio text".to_string(), false, Some("text")),
            ]
        );
        assert_eq!(
            s.indexes[1].key,
            Some(vec!["name".to_string(), "age".to_string()])
        );
        assert_eq!(
            s.indexes[2].predicate.as_deref(),
            Some("{ age: { $gt: 18 } }")
        );
        assert_eq!(s.primary_key, Some(vec!["_id".to_string()]));
        assert_eq!(s.kind, TableKind::Table);
        assert!(queries(&CatalogRequest::Roles).is_err());
    }

    #[test]
    fn ddl_is_the_shell_calls_that_make_it() {
        let t = TableRef {
            database: Some("shop".into()),
            schema: None,
            name: "my people".into(),
        };
        let entry = doc! {
            "name": "my people", "type": "collection",
            "options": { "validator": { "$jsonSchema": { "required": ["name"] } }, "validationLevel": "strict" },
        };
        let indexes = vec![
            doc! { "v": 2, "key": { "_id": 1 }, "name": "_id_" },
            doc! { "v": 2, "key": { "name": 1 }, "name": "name_1", "unique": true },
        ];
        let CatalogData::Ddl(Some(text)) =
            parse(&CatalogRequest::Ddl(t), &[vec![entry], indexes]).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            text,
            "db.createCollection(\"my people\", { validator: { $jsonSchema: { required: [\"name\"] } }, validationLevel: \"strict\" })\n\
             db.getCollection(\"my people\").createIndex({ name: 1 }, { name: \"name_1\", unique: true })\n"
        );
        let view = doc! { "name": "adults", "type": "view", "options": { "viewOn": "people", "pipeline": [{ "$match": { "age": { "$gte": 18 } } }] } };
        assert_eq!(
            shell_ddl("adults", &view, &[]),
            "db.createView(\"adults\", \"people\", [{ $match: { age: { $gte: 18 } } }])\n"
        );
    }
}
