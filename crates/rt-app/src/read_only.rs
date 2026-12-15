//! Why a grid can't be edited (`DESIGN.md`, Read-only reasons and
//! Read-only banner, M3-13), in the words the banner gives.

use rt_core::{ConnectionConfig, ReadOnlyReason};
use rt_service::safety::{self, Decision, Gated};

/// Whether the safety gate refuses every revision on `cfg` (safe mode Read
/// only): then no grid of it is editable.
pub fn refused(cfg: &ConnectionConfig) -> bool {
    safety::decide(Gated::Commit, cfg.safe_mode, cfg.env) == Decision::Refuse
}

/// The banner's sentence under safe mode Read only.
pub fn safe_mode(connection: &str) -> String {
    format!("{connection} is in Read only safe mode, so nothing can be changed here.")
}

/// The banner's sentence for `why`, about `table` whose row key is `key`.
pub fn reason(why: ReadOnlyReason, table: &str, key: &[String]) -> String {
    match why {
        ReadOnlyReason::NoKey => {
            format!("{table} has no primary key or unique key, so a row can't be told apart.")
        }
        ReadOnlyReason::NullableUniqueOnly => {
            format!("{table}'s only unique keys allow NULL, so two rows can match.")
        }
        ReadOnlyReason::View => format!("{table} is a view."),
        ReadOnlyReason::MaterializedView => format!("{table} is a materialized view."),
        ReadOnlyReason::Expression => "A column here isn't a table column.".into(),
        ReadOnlyReason::Join => "These rows come from more than one table.".into(),
        ReadOnlyReason::SetOperation => "These rows are combined from several queries.".into(),
        ReadOnlyReason::Derived => "These rows come from a subquery or WITH.".into(),
        ReadOnlyReason::RepeatedColumn => "A column appears twice.".into(),
        ReadOnlyReason::KeyNotSelected => {
            format!("Add {} to the query to edit {table}.", key.join(", "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each reason's sentence, word for word.
    #[test]
    fn every_reason_as_designed() {
        let key = ["id".to_string(), "line".to_string()];
        for (why, want) in [
            (
                ReadOnlyReason::NoKey,
                "orders has no primary key or unique key, so a row can't be told apart.",
            ),
            (
                ReadOnlyReason::NullableUniqueOnly,
                "orders's only unique keys allow NULL, so two rows can match.",
            ),
            (ReadOnlyReason::View, "orders is a view."),
            (
                ReadOnlyReason::MaterializedView,
                "orders is a materialized view.",
            ),
            (
                ReadOnlyReason::Expression,
                "A column here isn't a table column.",
            ),
            (
                ReadOnlyReason::Join,
                "These rows come from more than one table.",
            ),
            (
                ReadOnlyReason::SetOperation,
                "These rows are combined from several queries.",
            ),
            (
                ReadOnlyReason::Derived,
                "These rows come from a subquery or WITH.",
            ),
            (ReadOnlyReason::RepeatedColumn, "A column appears twice."),
            (
                ReadOnlyReason::KeyNotSelected,
                "Add id, line to the query to edit orders.",
            ),
        ] {
            assert_eq!(reason(why, "orders", &key), want, "{why:?}");
        }
        assert_eq!(
            safe_mode("fleet"),
            "fleet is in Read only safe mode, so nothing can be changed here."
        );
    }
}
