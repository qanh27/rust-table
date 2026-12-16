//! Who may do what: the connected user's rights on one table, and the
//! server's users, roles and grants. Read only: nothing here changes a
//! grant.

use crate::TableRef;

/// A privilege on a table, as Postgres and MySQL both name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Privilege {
    Select,
    Insert,
    Update,
    Delete,
    Truncate,
    References,
    Trigger,
}

impl Privilege {
    pub const ALL: [Privilege; 7] = [
        Privilege::Select,
        Privilege::Insert,
        Privilege::Update,
        Privilege::Delete,
        Privilege::Truncate,
        Privilege::References,
        Privilege::Trigger,
    ];

    /// `SELECT`, `UPDATE`, …
    pub fn name(self) -> &'static str {
        match self {
            Privilege::Select => "SELECT",
            Privilege::Insert => "INSERT",
            Privilege::Update => "UPDATE",
            Privilege::Delete => "DELETE",
            Privilege::Truncate => "TRUNCATE",
            Privilege::References => "REFERENCES",
            Privilege::Trigger => "TRIGGER",
        }
    }

    /// From a server's name for it, any case. MySQL's `DROP` stands for
    /// truncate (its `TRUNCATE TABLE` needs it).
    pub fn parse(name: &str) -> Option<Privilege> {
        Some(match name.trim().to_ascii_uppercase().as_str() {
            "SELECT" => Privilege::Select,
            "INSERT" => Privilege::Insert,
            "UPDATE" => Privilege::Update,
            "DELETE" => Privilege::Delete,
            "TRUNCATE" => Privilege::Truncate,
            "REFERENCES" => Privilege::References,
            "TRIGGER" => Privilege::Trigger,
            _ => return None,
        })
    }
}

/// One privilege of the connected user on a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Right {
    pub privilege: Privilege,
    /// How it is held ("granted to you", "through role app_writer",
    /// "owner"); `None` when it isn't.
    pub how: Option<String>,
    /// Held on these columns only (column grants), when not on the table.
    pub columns: Option<Vec<String>>,
}

impl Right {
    pub fn allowed(&self) -> bool {
        self.how.is_some()
    }
}

/// What the connected user may do on one table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    /// The user as the server names it (`app` or `app@%`).
    pub user: String,
    /// One per [`Privilege::ALL`], in that order.
    pub rights: Vec<Right>,
    /// Row-level security policies that apply to the user (Postgres).
    pub policies: Vec<Policy>,
    /// What couldn't be read, said plainly (MySQL roles' grants).
    pub unknown: Option<String>,
}

impl Access {
    pub fn right(&self, p: Privilege) -> Option<&Right> {
        self.rights.iter().find(|r| r.privilege == p)
    }

    pub fn allows(&self, p: Privilege) -> bool {
        self.right(p).is_some_and(Right::allowed)
    }

    /// Whether `column` may be updated: on the table, or by a column grant.
    pub fn may_update(&self, column: &str) -> bool {
        self.right(Privilege::Update).is_some_and(|r| {
            r.allowed()
                && r.columns
                    .as_ref()
                    .is_none_or(|c| c.iter().any(|c| c == column))
        })
    }

    /// Whether rows can change at all: an edit, insert or delete.
    pub fn may_change(&self) -> bool {
        [Privilege::Update, Privilege::Insert, Privilege::Delete]
            .iter()
            .any(|p| self.allows(*p))
    }
}

/// A row-level security policy (Postgres).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub table: TableRef,
    pub name: String,
    /// `ALL`, `SELECT`, `INSERT`, `UPDATE` or `DELETE`.
    pub command: String,
    /// Permissive policies are OR-ed, restrictive ones AND-ed.
    pub permissive: bool,
    /// The roles it names; `PUBLIC` for everyone.
    pub roles: Vec<String>,
    /// The `USING` condition: which rows are seen or changed.
    pub using: Option<String>,
    /// The `WITH CHECK` condition: which rows may be written.
    pub check: Option<String>,
}

/// What a grant is on.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Grantable {
    /// Every database (MySQL `*.*`).
    Server,
    Database(String),
    /// A Postgres schema (`USAGE`, `CREATE`).
    Schema(String),
    Table(TableRef),
    Column(TableRef, String),
    /// A function or procedure, by its name.
    Routine(String),
}

/// One grant: `privilege` on `on` to `grantee`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub on: Grantable,
    /// As the server names it, upper case: `SELECT`, `USAGE`, `EXECUTE`.
    pub privilege: String,
    /// A user or role; `PUBLIC` for everyone.
    pub grantee: String,
    /// It may be granted on (`WITH GRANT OPTION`).
    pub grantable: bool,
}

/// A user or role (Postgres has only roles; MySQL roles are accounts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Role {
    pub name: String,
    pub can_login: bool,
    pub superuser: bool,
    /// Holds the privileges of the roles it belongs to without `SET ROLE`.
    pub inherits: bool,
    pub locked: bool,
    /// When its password stops working, as the server prints it.
    pub valid_until: Option<String>,
    /// The roles it belongs to.
    pub member_of: Vec<String>,
}

/// The server's users and roles (`CatalogRequest::Roles`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Roles {
    pub roles: Vec<Role>,
}

/// The grants and policies on one database's objects
/// (`CatalogRequest::Grants`): as many as the user may read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Grants {
    pub grants: Vec<Grant>,
    pub policies: Vec<Policy>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_grants_limit_updates() {
        let access = Access {
            user: "app".into(),
            rights: vec![
                Right {
                    privilege: Privilege::Select,
                    how: Some("granted to you".into()),
                    columns: None,
                },
                Right {
                    privilege: Privilege::Update,
                    how: Some("granted to you".into()),
                    columns: Some(vec!["status".into()]),
                },
            ],
            policies: Vec::new(),
            unknown: None,
        };
        assert!(access.may_update("status") && !access.may_update("total"));
        assert!(access.may_change() && !access.allows(Privilege::Delete));
        assert_eq!(Privilege::parse(" update"), Some(Privilege::Update));
    }
}
