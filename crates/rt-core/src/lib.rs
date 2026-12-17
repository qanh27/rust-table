//! Domain types shared by every rust-table crate. No I/O, no async.

pub mod access;
pub mod audit;
pub mod change;
pub mod config;
pub mod document;
pub mod error;
pub mod key;
pub mod plan;
pub mod schema;
pub mod server;
pub mod statement;
pub mod url;
pub mod value;

pub use access::{Access, Grant, Grantable, Grants, Policy, Privilege, Right, Role, Roles};
pub use audit::{AUDIT_STATEMENTS, AuditEntry, AuditOutcome, AuditSource, AuditStatement};
pub use change::{ChangeSet, EditRefused, NewRow, RowEdit};
pub use config::{
    ConnectionConfig, ConnectionId, Endpoint, EnvTag, MEMORY, MongoOptions, SafeMode, Secret,
    SecretRef, SshAuth, SshConfig, TlsConfig, TlsMode,
};
pub use document::{Bson, MongoCommand};
pub use error::{DbError, SshError};
pub use key::{
    Origin, ReadOnlyReason, ResultKey, RowKey, result_key, result_origins, result_table,
};
pub use plan::{JoinMethod, Plan, PlanStep, StepKind};
pub use schema::{
    CatalogData, CatalogRequest, Check, Column, ColumnMeta, ColumnOrigin, ColumnType, DbObject,
    Definition, EnumType, ForeignKey, IdColumn, Identity, Index, ObjectKind, ObjectRef, Relations,
    ResolvedOrigin, SCHEMA_MODEL_VERSION, SchemaModel, TableKeys, TableKind, TableRef, TableSchema,
    Trigger, TypeCategory, UniqueKey, ViewSource,
};
pub use server::{Engine, EngineInfo, Family, Product, ServerInfo, Version};
pub use statement::Statement;
pub use value::{CUT_KEEP, CUT_OVER, Value, thousands};
