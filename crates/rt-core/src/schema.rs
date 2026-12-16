//! The schema model: what the catalog parsers in `rt-sql` produce and what the
//! UI, the row-key rules and the SQL builders read. Names are as the server
//! spells them (unquoted); quoting happens only in `rt-sql::quote`.

use serde::{Deserialize, Serialize};

/// A column's type: the server's own name, plus the category every editor,
/// filter and alignment rule reads. Filled from `rt-sql`'s `types.rs`, the
/// single source for type mapping.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ColumnType {
    /// As the server names it, e.g. `timestamptz`, `decimal(65,30)`, `TEXT`.
    pub engine_name: String,
    pub category: TypeCategory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TypeCategory {
    Numeric,
    Text,
    Bool,
    DateTime,
    Json,
    Binary,
    Uuid,
    Array,
    Enum,
    Geometry,
    Other,
}

/// Where a result column came from, when the server says. The service uses it
/// to decide whether a query result is editable.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnOrigin {
    /// MySQL and SQLite report the table and column by name.
    Named { table: TableRef, column: String },
    /// Postgres reports the table's OID and the column's attribute number; the
    /// service resolves them with the schema cache.
    PgAttribute { table_oid: u32, attnum: i16 },
}

/// A result column, as a driver describes it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ColumnMeta {
    pub name: String,
    pub ty: ColumnType,
    /// `None` for computed columns, or when the driver can't tell.
    pub origin: Option<ColumnOrigin>,
    /// `None` when the driver can't tell (most result sets).
    pub nullable: Option<bool>,
}

/// A table or view. `database` is the MySQL database or SQLite attached
/// database; `schema` is the Postgres schema.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TableRef {
    pub database: Option<String>,
    pub schema: Option<String>,
    pub name: String,
}

impl TableRef {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            database: None,
            schema: None,
            name: name.into(),
        }
    }

    pub fn in_schema(schema: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            database: None,
            schema: Some(schema.into()),
            name: name.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableKind {
    Table,
    View,
    MaterializedView,
}

/// One entry in a database's object list (the sidebar).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbObject {
    /// The schema it is in (Postgres); `None` where databases have no schemas.
    pub schema: Option<String>,
    pub name: String,
    pub kind: ObjectKind,
    /// The table a trigger belongs to.
    pub table: Option<String>,
    /// The server's cheap row estimate for tables and materialized views
    /// (Postgres `reltuples`, MySQL `TABLE_ROWS`); `None` when it has none.
    pub estimated_rows: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    Table,
    View,
    MaterializedView,
    Function,
    Procedure,
    Trigger,
}

/// What to read from the catalog.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CatalogRequest {
    /// Databases (SQLite: attached databases, `main` first).
    Databases,
    /// The objects of one database: the sidebar list.
    Objects { database: String },
    /// One table's structure.
    Table(TableRef),
    /// The server's own `CREATE` text for a table or view (the Structure
    /// view's DDL tab), read only when asked: MySQL's `SHOW CREATE` needs
    /// privileges that browsing doesn't.
    Ddl(TableRef),
    /// Where Postgres result columns come from: the tables (by OID) of
    /// their `ColumnOrigin::PgAttribute`s, resolved to names.
    Origins(Vec<u32>),
    /// How the tables of one database connect (the overview's map): every
    /// table's keys and indexed column lists, and the tables each view
    /// reads. Set-based reads, never one per table.
    Relations { database: String },
    /// The text of one view, trigger, function or procedure.
    Definition(ObjectRef),
    /// Columns of `database` whose names end in `id`, with their types:
    /// what inferred links are matched from.
    IdColumns { database: String },
    /// What the connected user may do on one table.
    Access(TableRef),
    /// The server's users and roles. MySQL needs SELECT on `mysql.user`.
    Roles,
    /// The grants and row-level policies on one database's objects, as
    /// many as the user may read.
    Grants { database: String },
    /// Everything schema diff compares in one database (and, on Postgres,
    /// one schema): every table's structure, the text of every view,
    /// function, procedure and trigger, and Postgres enum types. Set-based
    /// reads, one per kind, never one per table.
    Schema {
        database: String,
        schema: Option<String>,
    },
}

/// A view, trigger, function or procedure, named for its definition.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectRef {
    /// The MySQL database or SQLite attached database; Postgres reads the
    /// session's own.
    pub database: String,
    pub schema: Option<String>,
    pub name: String,
    pub kind: ObjectKind,
    /// The table a trigger belongs to (Postgres names triggers per table).
    pub table: Option<String>,
}

/// How a database's tables connect (`CatalogRequest::Relations`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Relations {
    /// Every table, by name, with its keys (none for a table without).
    pub tables: Vec<TableKeys>,
    /// Every view (and materialized view), by name.
    pub views: Vec<ViewSource>,
}

/// One table's keys and what is indexed, for the overview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableKeys {
    pub table: TableRef,
    pub primary_key: Option<Vec<String>>,
    pub unique_keys: Vec<UniqueKey>,
    pub foreign_keys: Vec<ForeignKey>,
    /// Columns of the keys above that allow NULL.
    pub nullable: Vec<String>,
    /// Each index's leading plain columns, in order (an expression part
    /// ends the list): whether a foreign key's columns are indexed.
    pub indexed: Vec<Vec<String>>,
}

impl TableKeys {
    pub fn new(table: TableRef) -> Self {
        Self {
            table,
            primary_key: None,
            unique_keys: Vec::new(),
            foreign_keys: Vec::new(),
            nullable: Vec::new(),
            indexed: Vec::new(),
        }
    }

    /// Whether some index (or key) starts with `columns`, in any order.
    pub fn is_indexed(&self, columns: &[String]) -> bool {
        let starts = |list: &[String]| {
            list.len() >= columns.len() && columns.iter().all(|c| list[..columns.len()].contains(c))
        };
        self.primary_key.as_deref().is_some_and(starts)
            || self.unique_keys.iter().any(|k| starts(&k.columns))
            || self.indexed.iter().any(|i| starts(i))
    }

    /// Whether `columns` are exactly the primary key or a unique key: a
    /// foreign key on them makes a one-to-one link.
    pub fn is_unique(&self, columns: &[String]) -> bool {
        let same = |list: &[String]| {
            list.len() == columns.len() && columns.iter().all(|c| list.contains(c))
        };
        self.primary_key.as_deref().is_some_and(same)
            || self.unique_keys.iter().any(|k| same(&k.columns))
    }
}

/// The tables and views a view reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewSource {
    pub view: TableRef,
    /// By name. Where it is read from the view's SQL (MySQL, MariaDB,
    /// SQLite) it may name a CTE or an object of another database too: a
    /// reader keeps the ones it knows.
    pub tables: Vec<TableRef>,
}

/// A column of `CatalogRequest::IdColumns`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdColumn {
    pub table: TableRef,
    pub column: String,
    /// The server's type name, lower case, without size (`int`, `bigint`,
    /// `uuid`): what an inferred link compares.
    pub ty: String,
}

/// A Postgres result column's origin by name (`CatalogRequest::Origins`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedOrigin {
    pub table_oid: u32,
    pub attnum: i16,
    pub table: TableRef,
    pub column: String,
}

/// What the catalog answered, one variant per [`CatalogRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogData {
    Databases(Vec<String>),
    Objects(Vec<DbObject>),
    /// Shared: the cache and every event that carries it hold the same one.
    Table(std::sync::Arc<TableSchema>),
    Origins(Vec<ResolvedOrigin>),
    /// `None` where rt-sql writes the text itself (a Postgres table:
    /// `rt_sql::ddl::create_table`).
    Ddl(Option<String>),
    /// Shared, as `Table` is: the map and the review sheet read the same one.
    Relations(std::sync::Arc<Relations>),
    /// `None` when the server keeps it from this user (MySQL shows a
    /// routine's text only to its definer or with privileges).
    Definition(Option<String>),
    IdColumns(Vec<IdColumn>),
    Access(std::sync::Arc<crate::Access>),
    Roles(std::sync::Arc<crate::Roles>),
    Grants(std::sync::Arc<crate::Grants>),
    Schema(std::sync::Arc<SchemaModel>),
}

/// One database's (or Postgres schema's) objects as schema diff compares
/// them; also what a snapshot file holds, as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SchemaModel {
    /// The snapshot format; [`SCHEMA_MODEL_VERSION`] when written.
    #[serde(default)]
    pub version: u32,
    /// The engine's name (`EngineInfo::name`): models of different engines
    /// aren't compared.
    pub engine: String,
    /// "PostgreSQL 17.2", for the script's header.
    #[serde(default)]
    pub server: String,
    /// When it was read, in milliseconds since 1970.
    #[serde(default)]
    pub taken_ms: i64,
    pub database: String,
    #[serde(default)]
    pub schema: Option<String>,
    /// Tables only, by name.
    pub tables: Vec<TableSchema>,
    /// The server's own `CREATE` of each table, by name, where the engine
    /// keeps it (SQLite): the script copies it rather than writing one.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub table_sql: std::collections::BTreeMap<String, String>,
    /// Views and materialized views, functions, procedures and triggers,
    /// by kind and name.
    pub definitions: Vec<Definition>,
    /// Postgres enum types, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enums: Vec<EnumType>,
}

impl SchemaModel {
    /// The server it was read from, from `engine` and `server` ("MySQL
    /// 8.4.3"): what a snapshot file's SQL is written for.
    pub fn server_info(&self) -> Option<crate::ServerInfo> {
        let product = [
            crate::Product::Postgres,
            crate::Product::MySql,
            crate::Product::MariaDb,
            crate::Product::Sqlite,
        ]
        .into_iter()
        .find(|p| p.name() == self.engine)?;
        let version = self
            .server
            .strip_prefix(self.engine.as_str())
            .and_then(crate::Version::parse_leading)
            .unwrap_or(crate::Version::new(0, 0, 0));
        Some(crate::ServerInfo { product, version })
    }
}

/// The snapshot format this build writes and reads.
pub const SCHEMA_MODEL_VERSION: u32 = 1;

/// A view, routine or trigger and the statement that creates it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Definition {
    pub kind: ObjectKind,
    /// A Postgres function's name carries its argument types
    /// (`total(integer)`): overloads are different functions.
    pub name: String,
    /// A trigger's table.
    #[serde(default)]
    pub table: Option<String>,
    /// The `CREATE` statement, without a `;`; `None` when the server keeps
    /// it from this user.
    pub sql: Option<String>,
}

/// A Postgres enum type and its labels, in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumType {
    pub name: String,
    pub labels: Vec<String>,
}

/// One table's structure, from the catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableSchema {
    pub table: TableRef,
    pub kind: TableKind,
    pub columns: Vec<Column>,
    /// Column names in key order.
    pub primary_key: Option<Vec<String>>,
    /// The primary key constraint's name where the catalog gives one
    /// (Postgres, MySQL's `PRIMARY`; not SQLite).
    #[serde(default)]
    pub primary_key_name: Option<String>,
    pub unique_keys: Vec<UniqueKey>,
    pub indexes: Vec<Index>,
    pub foreign_keys: Vec<ForeignKey>,
    pub checks: Vec<Check>,
    /// Postgres `EXCLUDE` constraints: `expression` is the whole clause as
    /// the server prints it (`EXCLUDE USING gist (…)`).
    #[serde(default)]
    pub exclusions: Vec<Check>,
    pub comment: Option<String>,
    /// By name.
    #[serde(default)]
    pub triggers: Vec<Trigger>,
}

/// A trigger on a table, as the Structure view lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trigger {
    pub name: String,
    /// `BEFORE`, `AFTER` or `INSTEAD OF`.
    pub timing: String,
    /// `INSERT`, `UPDATE`, `DELETE`, `TRUNCATE`; Postgres allows several.
    pub events: Vec<String>,
}

impl TableSchema {
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|c| c.name == name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    pub ty: ColumnType,
    pub nullable: bool,
    /// The default expression as the server shows it, e.g. `now()`.
    pub default: Option<String>,
    /// An identity, auto-increment or rowid-alias column: the server fills it
    /// in when an insert leaves it out. (A serial is a plain `default`.)
    pub identity: Option<Identity>,
    /// Computed by the server; never written.
    pub generated: bool,
    pub comment: Option<String>,
    /// An enum column's labels in the type's order (the cell editor's
    /// menu); empty for any other column.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enum_labels: Vec<String>,
}

/// Whether an identity column also takes explicit values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Identity {
    /// Postgres `GENERATED ALWAYS AS IDENTITY`: explicit values need `OVERRIDING SYSTEM VALUE`.
    Always,
    /// Postgres `GENERATED BY DEFAULT AS IDENTITY`, MySQL `AUTO_INCREMENT`,
    /// SQLite's `INTEGER PRIMARY KEY`.
    ByDefault,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UniqueKey {
    pub name: Option<String>,
    pub columns: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Index {
    pub name: String,
    /// Each part as SQL, as the engine prints it: a quoted name or an
    /// expression, with its order (`"Code" DESC`).
    pub columns: Vec<String>,
    /// The plain column names, when every part is a plain column: what a
    /// row key can compare (`columns` holds SQL, so a
    /// unique index on `"Mixed Case"` or with DESC was never a key).
    #[serde(default)]
    pub key: Option<Vec<String>>,
    pub unique: bool,
    /// `btree`, `hash`, `gin`, … where the engine reports it.
    pub method: Option<String>,
    /// The `WHERE` of a partial index.
    pub predicate: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignKey {
    pub name: Option<String>,
    pub columns: Vec<String>,
    pub references: TableRef,
    pub referenced_columns: Vec<String>,
    /// `CASCADE`, `SET NULL`, … as the server reports it.
    pub on_update: Option<String>,
    pub on_delete: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub name: Option<String>,
    pub expression: String,
}
