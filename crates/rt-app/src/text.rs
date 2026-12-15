//! Short text for one line: chips, revision lines, history and log rows,
//! and counts ("1,200 rows").
//! Plain functions, no GPUI (review 2026-12-15: the revision model took
//! these from the filter bar, and the workspace cut statements its own way).

/// A chip's value is cut to this many characters.
pub const SHOWN: usize = 30;

/// `v` cut to `most` characters, with "…" when anything was left out.
pub fn cut(v: &str, most: usize) -> String {
    // Stops at `most`: never counts a long value through.
    match v.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", &v[..at]),
        None => v.to_string(),
    }
}

/// `v` cut to [`SHOWN`] characters.
pub fn short(v: &str) -> String {
    cut(v, SHOWN)
}

/// 48210 → "48,210" (the service's, as its messages count rows).
pub use rt_service::import::thousands;

/// "1 line", "1,200 lines": a count and its noun, which takes an s.
pub fn plural(n: u64, noun: &str) -> String {
    format!("{} {noun}{}", thousands(n), if n == 1 { "" } else { "s" })
}

/// "1 row", "120,400 rows".
pub fn rows_text(n: u64) -> String {
    plural(n, "row")
}

/// A statement on one line: runs of whitespace as one space, cut to 79
/// characters.
pub fn one_line(sql: &str) -> String {
    cut(&sql.split_whitespace().collect::<Vec<_>>().join(" "), 79)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_to_one_line() {
        assert_eq!(
            one_line("SELECT *\n  FROM\t\"public\".\"orders\"  "),
            "SELECT * FROM \"public\".\"orders\""
        );
        let long = format!("SELECT {}", "x, ".repeat(40));
        let short = one_line(&long);
        assert_eq!(short.chars().count(), 80);
        assert!(short.ends_with('…'));
        assert_eq!(cut("abcdé", 4), "abcd…");
        assert_eq!(cut("abcd", 4), "abcd");
    }
}
