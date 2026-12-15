//! A table tab's pages (M1-21; `DESIGN.md`, Grid → Pager). No GPUI.

pub use rt_sql::browse::PAGE_SIZE;

use crate::text::thousands;

/// The table's row count: the exact one, once asked for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Count {
    #[default]
    Unknown,
    Counting,
    Known(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pager {
    /// Rows a page (Settings → Rows per page).
    pub size: u64,
    /// From 0.
    pub page: u64,
    /// The catalog's estimate, shown until counted.
    pub estimate: Option<u64>,
    pub count: Count,
    /// Rows on the page shown; `None` before the first page arrives.
    pub rows: Option<usize>,
}

impl Default for Pager {
    fn default() -> Self {
        Pager {
            size: PAGE_SIZE,
            page: 0,
            estimate: None,
            count: Count::Unknown,
            rows: None,
        }
    }
}

/// The first row of page `page`: saturating, never wrapping round.
pub fn offset(page: u64, size: u64) -> u64 {
    page.saturating_mul(size)
}

impl Pager {
    pub fn new(estimate: Option<u64>, size: u64) -> Pager {
        Pager {
            estimate,
            size,
            ..Pager::default()
        }
    }

    pub fn offset(&self) -> u64 {
        offset(self.page, self.size)
    }

    /// How many pages, once the count is known (an empty table has one).
    pub fn pages(&self) -> Option<u64> {
        match self.count {
            Count::Known(n) => Some(n.div_ceil(self.size).max(1)),
            _ => None,
        }
    }

    pub fn can_previous(&self) -> bool {
        self.page > 0
    }

    /// A short page is the last; so is the last page of a known count.
    pub fn can_next(&self) -> bool {
        let full = self.rows.is_some_and(|r| r as u64 == self.size);
        full && self.pages().is_none_or(|n| self.page + 1 < n)
    }

    /// A page the user typed (from 1), as an index within the known pages.
    pub fn jump(&self, typed: &str) -> Option<u64> {
        let n: u64 = typed.trim().parse().ok()?;
        let page = n.checked_sub(1)?;
        // The offset is bound as a signed 64-bit number: a page past that
        // is none (review 2026-12-08), not an overflow.
        if page > Self::LAST_PAGE / self.size.max(1) {
            return None;
        }
        Some(self.pages().map_or(page, |pages| page.min(pages - 1)))
    }

    const LAST_PAGE: u64 = i64::MAX as u64;

    /// "Rows 301 to 600 of about 48,210".
    pub fn text(&self) -> String {
        let Some(rows) = self.rows else {
            return String::new();
        };
        // On any page: a later page emptied since says so too, not "Rows
        // 301 to 300" (review 2026-12-08).
        if rows == 0 {
            return "No rows".into();
        }
        let first = self.offset() + 1;
        let last = self.offset() + rows as u64;
        let of = match (self.count, self.estimate) {
            (Count::Known(n), _) => format!(" of {}", thousands(n)),
            // A stale estimate below what is shown says nothing.
            (_, Some(e)) if e >= last => format!(" of about {}", thousands(e)),
            _ => String::new(),
        };
        format!("Rows {} to {}{of}", thousands(first), thousands(last))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_buttons() {
        let mut p = Pager::new(Some(48_210), PAGE_SIZE);
        assert_eq!(p.text(), "", "nothing before the first page");
        assert!(!p.can_previous() && !p.can_next());
        p.rows = Some(300);
        assert_eq!(p.text(), "Rows 1 to 300 of about 48,210");
        assert!(p.can_next() && !p.can_previous());
        p.page = 1;
        assert_eq!(p.text(), "Rows 301 to 600 of about 48,210");
        p.count = Count::Known(1_234_567);
        assert_eq!(p.text(), "Rows 301 to 600 of 1,234,567");
        assert_eq!(p.pages(), Some(4116));
        p.count = Count::Known(600);
        assert!(!p.can_next(), "the last page of a known count");
        p.count = Count::Unknown;
        p.estimate = Some(10);
        assert_eq!(p.text(), "Rows 301 to 600", "a stale estimate is left out");
        p.rows = Some(12);
        assert!(!p.can_next(), "a short page is the last");
        p.rows = Some(0);
        assert_eq!(p.text(), "No rows", "a later page emptied since");
        p.page = 0;
        assert_eq!(p.text(), "No rows");
        use crate::text::plural;
        assert_eq!(plural(1, "line"), "1 line");
        assert_eq!(plural(0, "row"), "0 rows");
        assert_eq!(plural(1_200, "statement"), "1,200 statements");
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
    }

    #[test]
    fn jumping() {
        let mut p = Pager::new(None, PAGE_SIZE);
        assert_eq!(p.jump(" 3 "), Some(2));
        assert_eq!(p.jump("0"), None);
        assert_eq!(p.jump("x"), None);
        assert_eq!(p.jump("99999999999999999"), None, "past any offset");
        p.count = Count::Known(301);
        assert_eq!(p.jump("9"), Some(1), "kept within the known pages");
        p.count = Count::Known(0);
        assert_eq!(p.jump("2"), Some(0));
    }
}
