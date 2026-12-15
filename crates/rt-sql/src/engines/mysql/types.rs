use rt_core::TypeCategory;

use crate::engines::base_name;

/// An `enum('a','it''s')` column type's labels, in order; empty for any
/// other type. The server writes a label as a string literal: a quote
/// doubled, a backslash and control characters escaped with `\`.
pub fn enum_labels(engine_name: &str) -> Vec<String> {
    let t = engine_name.trim();
    let Some(body) = t
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case("enum("))
        .and_then(|_| t[5..].strip_suffix(')'))
    else {
        return Vec::new();
    };
    let mut labels = Vec::new();
    let mut chars = body.chars().peekable();
    while chars.next() == Some('\'') {
        let mut label = String::new();
        while let Some(c) = chars.next() {
            match c {
                '\'' if chars.peek() == Some(&'\'') => {
                    chars.next();
                    label.push('\'');
                }
                '\'' => break,
                '\\' => label.push(match chars.next() {
                    Some('0') => '\0',
                    Some('n') => '\n',
                    Some('r') => '\r',
                    Some('t') => '\t',
                    Some('Z') => '\u{1a}',
                    Some(other) => other,
                    None => break,
                }),
                c => label.push(c),
            }
        }
        labels.push(label);
        // The comma between labels.
        if chars.next() != Some(',') {
            break;
        }
    }
    labels
}

/// Category of a MySQL/MariaDB column type as `information_schema.COLUMNS.COLUMN_TYPE`
/// spells it (`int unsigned`, `decimal(65,30)`, `enum('a','b')`, `tinyint(1)`).
/// MariaDB's JSON is `longtext` with a `json_valid` check; the catalog marks it.
pub fn type_category(engine_name: &str) -> TypeCategory {
    let lower = engine_name.trim().to_lowercase();
    if lower.starts_with("tinyint(1)") {
        return TypeCategory::Bool;
    }
    let base = base_name(&lower);
    let first = base.split_whitespace().next().unwrap_or("");
    match first {
        "bool" | "boolean" => TypeCategory::Bool,
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "decimal" | "dec"
        | "numeric" | "fixed" | "float" | "double" | "real" | "year" => TypeCategory::Numeric,
        "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "national"
        | "nchar" | "nvarchar" => TypeCategory::Text,
        "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" => {
            TypeCategory::Binary
        }
        "enum" => TypeCategory::Enum,
        "date" | "time" | "datetime" | "timestamp" => TypeCategory::DateTime,
        "json" => TypeCategory::Json,
        "uuid" => TypeCategory::Uuid,
        "geometry" | "point" | "linestring" | "polygon" | "multipoint" | "multilinestring"
        | "multipolygon" | "geometrycollection" => TypeCategory::Geometry,
        _ => TypeCategory::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enum_labels_from_column_type() {
        assert_eq!(
            enum_labels("enum('sad','ok','happy')"),
            ["sad", "ok", "happy"]
        );
        assert_eq!(
            enum_labels("ENUM('it''s','a,b','c\\\\d','',' sp',')','tab\\t')"),
            ["it's", "a,b", "c\\d", "", " sp", ")", "tab\t"]
        );
        assert!(enum_labels("set('a','b')").is_empty());
        assert!(enum_labels("varchar(10)").is_empty());
        assert!(enum_labels("enum(").is_empty());
    }
}
