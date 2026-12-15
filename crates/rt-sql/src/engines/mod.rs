//! One folder per engine: its dialect data, its type map, and (from M1-06) its
//! catalog queries and parsers. Only `Dialect::for_server` picks between them.

pub mod mysql;
pub mod postgres;
pub mod sqlite;

/// A type name without its modifiers, lower-case: `"NUMERIC(12, 2)"` →
/// `"numeric"`, `"TIMESTAMP(3) WITH TIME ZONE"` → `"timestamp with time
/// zone"`. Every bracketed group goes; array brackets stay. The one reader
/// of type names (the app kept a second, 2026-12-15).
pub fn base_name(engine_name: &str) -> String {
    let mut out = String::with_capacity(engine_name.len());
    let mut depth = 0usize;
    for c in engine_name.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.extend(c.to_lowercase()),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}
