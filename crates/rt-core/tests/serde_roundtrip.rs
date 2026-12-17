//! Every rt-core type survives a JSON round trip unchanged.

// Test helpers outside #[test] fns: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fmt::Debug;
use std::path::PathBuf;

use rt_core::*;
use serde::Serialize;
use serde::de::DeserializeOwned;

fn round_trip<T: Serialize + DeserializeOwned + PartialEq + Debug>(value: T) {
    let json = serde_json::to_string(&value).unwrap();
    let back: T = serde_json::from_str(&json).unwrap();
    assert_eq!(back, value, "via {json}");
}

fn ty(name: &str, category: TypeCategory) -> ColumnType {
    ColumnType {
        engine_name: name.into(),
        category,
    }
}

fn orders() -> TableSchema {
    TableSchema {
        table: TableRef::in_schema("public", "orders"),
        kind: TableKind::Table,
        columns: vec![
            Column {
                name: "order_id".into(),
                ty: ty("int8", TypeCategory::Numeric),
                nullable: false,
                default: Some("nextval('orders_order_id_seq'::regclass)".into()),
                identity: Some(Identity::Always),
                generated: false,
                comment: None,
                enum_labels: Vec::new(),
            },
            Column {
                name: "total".into(),
                ty: ty("numeric(12,2)", TypeCategory::Numeric),
                nullable: true,
                default: None,
                identity: None,
                generated: false,
                comment: Some("incl. GST".into()),
                enum_labels: Vec::new(),
            },
        ],
        primary_key: Some(vec!["order_id".into()]),
        primary_key_name: None,
        unique_keys: vec![UniqueKey {
            name: Some("orders_ref_key".into()),
            columns: vec!["ref".into()],
        }],
        indexes: vec![Index {
            name: "orders_open_idx".into(),
            columns: vec!["lower(status)".into()],
            key: None,
            unique: false,
            method: Some("btree".into()),
            predicate: Some("shipped_at IS NULL".into()),
        }],
        foreign_keys: vec![ForeignKey {
            name: Some("orders_customer_fk".into()),
            columns: vec!["customer_id".into()],
            references: TableRef::in_schema("public", "customers"),
            referenced_columns: vec!["customer_id".into()],
            on_update: None,
            on_delete: Some("CASCADE".into()),
        }],
        checks: vec![Check {
            name: Some("total_positive".into()),
            expression: "total >= 0".into(),
        }],
        exclusions: vec![],
        comment: Some("Orders \"quoted\" é 東京".into()),
        triggers: vec![],
    }
}

#[test]
fn schema_types() {
    round_trip(orders());
    for kind in [
        TableKind::Table,
        TableKind::View,
        TableKind::MaterializedView,
    ] {
        round_trip(kind);
    }
    round_trip(DbObject {
        schema: Some("public".into()),
        name: "orders_touch".into(),
        kind: ObjectKind::Trigger,
        table: Some("orders".into()),
        estimated_rows: None,
    });
    round_trip(DbObject {
        schema: None,
        name: "orders".into(),
        kind: ObjectKind::Table,
        table: None,
        estimated_rows: Some(1_200),
    });
    for kind in [
        ObjectKind::Table,
        ObjectKind::View,
        ObjectKind::MaterializedView,
        ObjectKind::Function,
        ObjectKind::Procedure,
        ObjectKind::Trigger,
    ] {
        round_trip(kind);
    }
    round_trip(ColumnMeta {
        name: "total".into(),
        ty: ty("numeric", TypeCategory::Numeric),
        origin: Some(ColumnOrigin::PgAttribute {
            table_oid: 16_384,
            attnum: 3,
        }),
        nullable: None,
    });
    round_trip(ColumnMeta {
        name: "name".into(),
        ty: ty("VARCHAR", TypeCategory::Text),
        origin: Some(ColumnOrigin::Named {
            table: TableRef {
                database: Some("shop".into()),
                schema: None,
                name: "customers".into(),
            },
            column: "name".into(),
        }),
        nullable: Some(false),
    });
    round_trip(ColumnMeta {
        name: "count(*)".into(),
        ty: ty("int8", TypeCategory::Numeric),
        origin: None,
        nullable: None,
    });
    for category in [
        TypeCategory::Numeric,
        TypeCategory::Text,
        TypeCategory::Bool,
        TypeCategory::DateTime,
        TypeCategory::Json,
        TypeCategory::Binary,
        TypeCategory::Uuid,
        TypeCategory::Array,
        TypeCategory::Enum,
        TypeCategory::Geometry,
        TypeCategory::Other,
    ] {
        round_trip(category);
    }
}

#[test]
fn values() {
    round_trip(Value::Null);
    round_trip(Value::text("1284.50"));
    round_trip(Value::text(""));
    round_trip(Value::text("tab\tnewline\n\"quote\" 東京"));
    round_trip(Value::Bytes(vec![0u8, 1, 255].into()));
    round_trip(Value::Truncated {
        prefix: "{\"long\": ".into(),
        total_len: 10_000_000,
    });
}

#[test]
fn server_types() {
    for engine in Engine::ALL {
        round_trip(engine);
    }
    for product in Product::ALL {
        round_trip(ServerInfo {
            product,
            version: Version::new(11, 4, 2),
        });
    }
}

#[test]
fn connection_config() {
    let pg = ConnectionConfig {
        id: ConnectionId::new(),
        name: "Prod orders".into(),
        group: Some("Clients".into()),
        engine: Engine::Postgres,
        env: EnvTag::Production,
        safe_mode: SafeMode::ConfirmWrites,
        endpoint: Endpoint::Tcp {
            host: "db.internal".into(),
            port: 5432,
        },
        user: Some("app".into()),
        database: Some("orders".into()),
        secret: SecretRef::Keychain,
        tls: TlsConfig {
            mode: TlsMode::VerifyFull,
            ca_file: Some(PathBuf::from("/etc/ssl/ca.pem")),
            client_cert: None,
            client_key: None,
        },
        ssh: Some(SshConfig {
            host: "bastion.example.com".into(),
            port: 22,
            user: "deploy".into(),
            auth: SshAuth::Key {
                path: PathBuf::from("~/.ssh/id_ed25519"),
            },
            secret: SecretRef::AskEveryTime,
            use_system_ssh: false,
        }),
        startup_sql: Some("SET statement_timeout = '30s'".into()),
        keep_audit_values: false,
        deny_file_access: false,
        mongo: Default::default(),
    };
    round_trip(pg.clone());
    round_trip(ConnectionConfig {
        id: ConnectionId::new(),
        engine: Engine::Sqlite,
        endpoint: Endpoint::File(PathBuf::from("/tmp/app.db")),
        secret: SecretRef::None,
        tls: TlsConfig::default(),
        ssh: None,
        ..pg.clone()
    });
    round_trip(Endpoint::Socket(PathBuf::from("/tmp")));
    for auth in [SshAuth::Password, SshAuth::Agent] {
        round_trip(auth);
    }
    for mode in [
        TlsMode::Disable,
        TlsMode::Prefer,
        TlsMode::Require,
        TlsMode::VerifyCa,
        TlsMode::VerifyFull,
    ] {
        round_trip(mode);
    }
    for tag in [
        EnvTag::Local,
        EnvTag::Development,
        EnvTag::Testing,
        EnvTag::Staging,
        EnvTag::Production,
    ] {
        round_trip(tag);
    }
    for mode in [SafeMode::Off, SafeMode::ConfirmWrites, SafeMode::ReadOnly] {
        round_trip(mode);
    }
    // The id is a bare UUID string in JSON, so connections.json stays readable.
    let json = serde_json::to_value(pg.id).unwrap();
    assert!(json.is_string(), "{json}");
}

#[test]
fn config_never_contains_a_password_field() {
    let json = serde_json::to_string(&ConnectionConfig {
        id: ConnectionId::new(),
        name: "x".into(),
        group: None,
        engine: Engine::MySql,
        env: EnvTag::Local,
        safe_mode: SafeMode::Off,
        endpoint: Endpoint::Tcp {
            host: "localhost".into(),
            port: 3306,
        },
        user: None,
        database: None,
        secret: SecretRef::Keychain,
        tls: TlsConfig::default(),
        ssh: None,
        startup_sql: None,
        keep_audit_values: false,
        deny_file_access: false,
        mongo: Default::default(),
    })
    .unwrap();
    assert!(!json.to_lowercase().contains("password"), "{json}");
}

#[test]
fn errors() {
    for e in [
        DbError::Connect("refused".into()),
        DbError::Auth,
        DbError::Tls("UnknownIssuer".into()),
        DbError::Ssh(SshError::Other("no route".into())),
        DbError::Ssh(SshError::UnknownHost {
            host: "bastion".into(),
            port: 22,
            fingerprint: "SHA256:abc".into(),
            key: "ssh-ed25519 AAAA".into(),
        }),
        DbError::Syntax {
            message: "near FORM".into(),
            code: Some("42601".into()),
            position: Some(15),
        },
        DbError::Constraint {
            message: "duplicate key".into(),
            constraint: Some("orders_pkey".into()),
        },
        DbError::Permission("permission denied for table t".into()),
        DbError::Cancelled,
        DbError::ConnectionLost,
        DbError::Timeout,
        DbError::ReadOnly("UPDATE".into()),
        DbError::Other {
            position: None,
            code: Some("XX000".into()),
            message: "internal".into(),
        },
    ] {
        round_trip(e);
    }
}

#[test]
fn secret_debug_hides_the_value() {
    let s = Secret::new("hunter2");
    assert_eq!(s.expose(), "hunter2");
    assert_eq!(format!("{s:?}"), "Secret(***)");
}
