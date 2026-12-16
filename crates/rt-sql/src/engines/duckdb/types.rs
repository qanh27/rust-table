use rt_core::TypeCategory;

use crate::engines::base_name;

/// Category of a DuckDB type name as `duckdb_columns().data_type` and the
/// driver spell it: `DECIMAL(12,2)`, `INTEGER[]`, `ENUM('a', 'b')`,
/// `STRUCT(a INTEGER)`, `TIMESTAMP WITH TIME ZONE`. A list or fixed-size
/// array is `Array`; structs, maps and unions are `Other`.
pub fn type_category(engine_name: &str) -> TypeCategory {
    let trimmed = engine_name.trim();
    if trimmed.ends_with(']') {
        return TypeCategory::Array;
    }
    match base_name(trimmed).as_str() {
        "tinyint" | "smallint" | "integer" | "int" | "int1" | "int2" | "int4" | "int8"
        | "bigint" | "hugeint" | "int128" | "utinyint" | "usmallint" | "uinteger" | "ubigint"
        | "uhugeint" | "decimal" | "numeric" | "float" | "float4" | "real" | "double"
        | "float8" | "bignum" | "varint" | "long" | "short" | "signed" => TypeCategory::Numeric,
        "varchar" | "text" | "string" | "char" | "bpchar" | "nvarchar" => TypeCategory::Text,
        "boolean" | "bool" | "logical" => TypeCategory::Bool,
        "date"
        | "time"
        | "timetz"
        | "time with time zone"
        | "timestamp"
        | "datetime"
        | "timestamp_s"
        | "timestamp_ms"
        | "timestamp_ns"
        | "timestamp_us"
        | "timestamptz"
        | "timestamp with time zone" => TypeCategory::DateTime,
        "json" => TypeCategory::Json,
        "blob" | "bytea" | "binary" | "varbinary" => TypeCategory::Binary,
        "uuid" => TypeCategory::Uuid,
        "enum" => TypeCategory::Enum,
        "geometry" => TypeCategory::Geometry,
        _ => TypeCategory::Other,
    }
}

/// The labels of an `ENUM('a', 'it''s')` type name, in order; none for
/// any other type.
pub fn enum_labels(engine_name: &str) -> Vec<String> {
    let name = engine_name.trim();
    let Some(body) = name
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case("enum("))
        .and_then(|_| name[5..].strip_suffix(')'))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\'' {
            continue;
        }
        let mut label = String::new();
        while let Some(c) = chars.next() {
            if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    label.push('\'');
                } else {
                    break;
                }
            } else {
                label.push(c);
            }
        }
        out.push(label);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories() {
        for (name, cat) in [
            ("INTEGER", TypeCategory::Numeric),
            ("DECIMAL(12,2)", TypeCategory::Numeric),
            ("DOUBLE", TypeCategory::Numeric),
            ("VARCHAR", TypeCategory::Text),
            ("TIMESTAMP WITH TIME ZONE", TypeCategory::DateTime),
            ("TIMESTAMP_NS", TypeCategory::DateTime),
            ("INTEGER[]", TypeCategory::Array),
            ("VARCHAR[3]", TypeCategory::Array),
            ("STRUCT(a INTEGER[])", TypeCategory::Other),
            ("MAP(VARCHAR, INTEGER)", TypeCategory::Other),
            ("ENUM('a', 'b')", TypeCategory::Enum),
            ("BLOB", TypeCategory::Binary),
            ("UUID", TypeCategory::Uuid),
            ("JSON", TypeCategory::Json),
            ("INTERVAL", TypeCategory::Other),
        ] {
            assert_eq!(type_category(name), cat, "{name}");
        }
    }

    #[test]
    fn labels() {
        assert_eq!(
            enum_labels("ENUM('it''s', 'a,b', 'x)y')"),
            ["it's", "a,b", "x)y"]
        );
        assert!(enum_labels("INTEGER").is_empty());
    }
}
