//! Why a grid can't be edited, in the words the read-only banner gives.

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

/// The banner's sentence when `user` may not change `table`'s rows.
pub fn no_privilege(table: &str, user: &str) -> String {
    format!(
        "You can't change rows in {table}: your user ({user}) has no UPDATE, INSERT or DELETE on it."
    )
}

/// The banner's sentence when `user` may change some of `table`'s columns
/// but not `locked`.
pub fn locked_columns(table: &str, user: &str, locked: &[&str]) -> String {
    format!(
        "Only some columns: your user ({user}) can't update {} in {table}.",
        locked.join(", ")
    )
}

/// A refused write in plain words: the server's `message`, what the user
/// holds on `table` (when read), and what to do.
pub fn denied(message: &str, table: &str, access: Option<&rt_core::Access>) -> String {
    let ask = format!("Ask for the privilege on {table}, or connect as another user.");
    let Some(a) = access else {
        return format!("{message}. {ask}");
    };
    let held: Vec<&str> = a
        .rights
        .iter()
        .filter(|r| r.allowed())
        .map(|r| r.privilege.name())
        .collect();
    let has = match held.as_slice() {
        [] => "no privileges".to_string(),
        held => format!("{} only", held.join(", ")),
    };
    format!(
        "{message}. Your user ({}) has {has} on {table}. {ask}",
        a.user
    )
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

    #[test]
    fn a_refusal_says_what_the_user_has() {
        use rt_core::{Access, Privilege, Right};
        let access = Access {
            user: "app_reader".into(),
            rights: Privilege::ALL
                .iter()
                .map(|&privilege| Right {
                    privilege,
                    how: (privilege == Privilege::Select).then(|| "granted to you".into()),
                    columns: None,
                })
                .collect(),
            policies: Vec::new(),
            unknown: None,
        };
        assert_eq!(
            denied(
                "permission denied for table orders",
                "orders",
                Some(&access)
            ),
            "permission denied for table orders. Your user (app_reader) has SELECT only on \
             orders. Ask for the privilege on orders, or connect as another user."
        );
    }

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
