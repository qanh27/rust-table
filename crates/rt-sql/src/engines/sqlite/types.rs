use rt_core::TypeCategory;

/// Category of a SQLite declared type, which can be any text. Names the UI can
/// say more about (BOOLEAN, DATE, JSON) come first; the rest follow SQLite's
/// own affinity rules (https://sqlite.org/datatype3.html, 3.1), in its order.
pub fn type_category(declared: &str) -> TypeCategory {
    let t = declared.trim().to_uppercase();
    if t.is_empty() || t == "ANY" {
        return TypeCategory::Other;
    }
    if t.contains("BOOL") {
        return TypeCategory::Bool;
    }
    if t.contains("JSON") {
        return TypeCategory::Json;
    }
    if t.contains("UUID") || t.contains("GUID") {
        return TypeCategory::Uuid;
    }
    if t.contains("DATE") || t.contains("TIME") {
        return TypeCategory::DateTime;
    }
    if t.contains("INT") {
        return TypeCategory::Numeric;
    }
    if t.contains("CHAR") || t.contains("CLOB") || t.contains("TEXT") {
        return TypeCategory::Text;
    }
    if t.contains("BLOB") {
        return TypeCategory::Binary;
    }
    // REAL, FLOA, DOUB, and everything else has NUMERIC affinity.
    TypeCategory::Numeric
}
