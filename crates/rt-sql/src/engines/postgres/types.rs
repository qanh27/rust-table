use rt_core::TypeCategory;

use crate::engines::base_name;

/// Category of a Postgres type name, in either spelling: the catalog's
/// `format_type` (`timestamp with time zone`, `integer[]`) or the wire type's
/// short name (`timestamptz`, `_int4`). Enums and domains have user names, so
/// they come back `Other` here; the driver and catalog mark enums from the
/// type's kind (`pg_type.typtype = 'e'`).
pub fn type_category(engine_name: &str) -> TypeCategory {
    let trimmed = engine_name.trim();
    if trimmed.ends_with(']') || trimmed.starts_with('_') {
        return TypeCategory::Array;
    }
    match base_name(trimmed).as_str() {
        "smallint" | "int2" | "integer" | "int" | "int4" | "bigint" | "int8" | "numeric"
        | "decimal" | "real" | "float4" | "double precision" | "float8" | "money" | "oid"
        | "smallserial" | "serial" | "bigserial" | "serial2" | "serial4" | "serial8" => {
            TypeCategory::Numeric
        }
        "text" | "character varying" | "varchar" | "character" | "char" | "bpchar" | "name"
        | "citext" | "xml" => TypeCategory::Text,
        "boolean" | "bool" => TypeCategory::Bool,
        "date"
        | "time"
        | "timetz"
        | "time without time zone"
        | "time with time zone"
        | "timestamp"
        | "timestamptz"
        | "timestamp without time zone"
        | "timestamp with time zone" => TypeCategory::DateTime,
        "json" | "jsonb" => TypeCategory::Json,
        "bytea" => TypeCategory::Binary,
        "uuid" => TypeCategory::Uuid,
        "point" | "line" | "lseg" | "box" | "path" | "polygon" | "circle" | "geometry"
        | "geography" => TypeCategory::Geometry,
        _ => TypeCategory::Other,
    }
}
