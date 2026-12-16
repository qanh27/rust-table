//! The Users & roles view without GPUI: who belongs to what, what each
//! role holds and through which role, and who can do what on a table.

use std::collections::BTreeSet;

use rt_core::{Grant, Grantable, Grants, Role, Roles, TableRef};

/// The roles `name` holds the privileges of: itself, then each role it
/// belongs to, through roles that inherit (Postgres `NOINHERIT` stops
/// there). Each with the role it came through (`None` for itself and
/// direct membership).
pub fn held(roles: &Roles, name: &str) -> Vec<(String, Option<String>)> {
    let find = |n: &str| roles.roles.iter().find(|r| r.name == n);
    let mut out = vec![(name.to_string(), None)];
    let mut seen: BTreeSet<String> = BTreeSet::from([name.to_string()]);
    let mut at = 0;
    while at < out.len() {
        let (current, _) = out[at].clone();
        at += 1;
        let Some(role) = find(&current) else { continue };
        // A role that doesn't inherit doesn't hold its own roles'
        // privileges, and passes none of theirs on.
        if !role.inherits {
            continue;
        }
        for parent in &role.member_of {
            if seen.insert(parent.clone()) {
                let via = if current == name {
                    None
                } else {
                    Some(current.clone())
                };
                out.push((parent.clone(), via));
            }
        }
    }
    out
}

/// The roles that belong to `name` directly.
pub fn members(roles: &Roles, name: &str) -> Vec<String> {
    roles
        .roles
        .iter()
        .filter(|r| r.member_of.iter().any(|m| m == name))
        .map(|r| r.name.clone())
        .collect()
}

/// The grants `name` holds: to it, to a role it holds (with that role),
/// and to PUBLIC.
pub fn grants_of<'a>(
    roles: Option<&Roles>,
    grants: &'a Grants,
    name: &str,
) -> Vec<(&'a Grant, Option<String>)> {
    let held = roles.map_or_else(|| vec![(name.to_string(), None)], |r| held(r, name));
    grants
        .grants
        .iter()
        .filter_map(|g| {
            if g.grantee == name {
                return Some((g, None));
            }
            if g.grantee == "PUBLIC" {
                return Some((g, Some("PUBLIC".to_string())));
            }
            held.iter()
                .skip(1)
                .find(|(r, _)| *r == g.grantee)
                .map(|(r, _)| (g, Some(r.clone())))
        })
        .collect()
}

/// `a` and `b` name the same table; a missing database or schema on
/// either side matches any.
fn same_table(a: &TableRef, b: &TableRef) -> bool {
    let part = |x: &Option<String>, y: &Option<String>| x.is_none() || y.is_none() || x == y;
    a.name == b.name && part(&a.schema, &b.schema) && part(&a.database, &b.database)
}

/// Whether `g` is the privilege `p` (`SELECT`, …) on `table`, or a
/// grant that covers it (ALL, a database- or server-wide grant). MySQL's
/// `DROP` is what `TRUNCATE` needs.
fn covers(g: &Grant, table: &TableRef, p: &str) -> Option<String> {
    let named = g.privilege == p
        || g.privilege.starts_with("ALL")
        || (p == "TRUNCATE" && g.privilege == "DROP");
    if !named {
        return None;
    }
    match &g.on {
        Grantable::Table(t) if same_table(t, table) => Some("on the table".into()),
        Grantable::Column(t, c) if same_table(t, table) => Some(format!("on column {c}")),
        Grantable::Database(d) if table.database.as_ref().is_none_or(|t| t == d) => {
            // Postgres database grants are CONNECT, CREATE and TEMP only.
            (table.schema.is_none()).then(|| format!("on database {d}"))
        }
        Grantable::Server => Some("on every database".into()),
        _ => None,
    }
}

/// Who can `privilege` (`SELECT`, `UPDATE`, …) on `table`: each user or
/// role, and how, direct grants first. Members of a role that has it
/// have it through that role; superusers have everything.
pub fn who_can(
    roles: Option<&Roles>,
    grants: &Grants,
    table: &TableRef,
    privilege: &str,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let add = |name: &str, how: String, out: &mut Vec<(String, String)>| {
        if !out.iter().any(|(n, _)| n == name) {
            out.push((name.to_string(), how));
        }
    };
    let direct: Vec<(String, String)> = grants
        .grants
        .iter()
        .filter_map(|g| covers(g, table, privilege).map(|how| (g.grantee.clone(), how)))
        .collect();
    for (grantee, how) in &direct {
        let name = if grantee == "PUBLIC" {
            "everyone (PUBLIC)"
        } else {
            grantee
        };
        add(name, format!("granted {how}"), &mut out);
    }
    if let Some(roles) = roles {
        for r in &roles.roles {
            for (grantee, how) in &direct {
                if held(roles, &r.name)
                    .iter()
                    .skip(1)
                    .any(|(h, _)| h == grantee)
                {
                    add(&r.name, format!("through role {grantee}, {how}"), &mut out);
                }
            }
        }
        for r in roles.roles.iter().filter(|r| r.superuser) {
            add(&r.name, "superuser".into(), &mut out);
        }
    }
    out
}

/// A role's marks in the list: can log in, superuser, locked, and so on.
pub fn marks(r: &Role) -> Vec<String> {
    let mut out = Vec::new();
    if r.can_login {
        out.push("can log in".into());
    }
    if r.superuser {
        out.push("superuser".into());
    }
    if r.locked {
        out.push("locked".into());
    }
    if !r.inherits {
        out.push("no inherit".into());
    }
    if let Some(v) = &r.valid_until {
        out.push(if v == "expired" {
            "password expired".into()
        } else {
            format!("valid until {v}")
        });
    }
    out
}

/// What a grant is on, in words.
pub fn object(on: &Grantable) -> String {
    let table = |t: &TableRef| match &t.schema {
        Some(s) => format!("{s}.{}", t.name),
        None => t.name.clone(),
    };
    match on {
        Grantable::Server => "every database".into(),
        Grantable::Database(d) => format!("database {d}"),
        Grantable::Schema(s) => format!("schema {s}"),
        Grantable::Table(t) => format!("table {}", table(t)),
        Grantable::Column(t, c) => format!("column {}.{c}", table(t)),
        Grantable::Routine(r) => format!("routine {r}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(name: &str, member_of: &[&str]) -> Role {
        Role {
            name: name.into(),
            can_login: true,
            superuser: false,
            inherits: true,
            locked: false,
            valid_until: None,
            member_of: member_of.iter().map(|m| m.to_string()).collect(),
        }
    }

    fn grant(on: Grantable, privilege: &str, grantee: &str) -> Grant {
        Grant {
            on,
            privilege: privilege.into(),
            grantee: grantee.into(),
            grantable: false,
        }
    }

    fn orders() -> TableRef {
        TableRef {
            database: None,
            schema: Some("public".into()),
            name: "orders".into(),
        }
    }

    fn roles() -> Roles {
        let mut cut = role("cut", &["writer"]);
        cut.inherits = false;
        let mut admin = role("admin", &[]);
        admin.superuser = true;
        Roles {
            roles: vec![
                role("app", &["writer"]),
                role("writer", &["reader"]),
                role("reader", &[]),
                cut,
                admin,
            ],
        }
    }

    #[test]
    fn membership_is_followed_through_inheriting_roles() {
        let r = roles();
        assert_eq!(
            held(&r, "app"),
            [
                ("app".to_string(), None),
                ("writer".to_string(), None),
                ("reader".to_string(), Some("writer".to_string())),
            ]
        );
        assert_eq!(held(&r, "cut"), [("cut".to_string(), None)]);
        assert_eq!(members(&r, "writer"), ["app", "cut"]);
    }

    #[test]
    fn who_can_names_direct_grants_then_members_then_superusers() {
        let r = roles();
        let g = Grants {
            grants: vec![
                grant(Grantable::Table(orders()), "SELECT", "reader"),
                grant(
                    Grantable::Column(orders(), "status".into()),
                    "UPDATE",
                    "writer",
                ),
                grant(Grantable::Table(TableRef::new("other")), "SELECT", "app"),
            ],
            policies: Vec::new(),
        };
        let names = |p: &str| -> Vec<String> {
            who_can(Some(&r), &g, &orders(), p)
                .into_iter()
                .map(|(n, _)| n)
                .collect()
        };
        assert_eq!(names("SELECT"), ["reader", "app", "writer", "admin"]);
        assert_eq!(names("UPDATE"), ["writer", "app", "admin"]);
        let how = who_can(Some(&r), &g, &orders(), "UPDATE");
        assert_eq!(how[1].1, "through role writer, on column status");
        assert_eq!(names("DELETE"), ["admin"]);
        let mine = grants_of(Some(&r), &g, "app");
        assert_eq!(mine.len(), 3);
        assert_eq!(mine[0].1.as_deref(), Some("reader"));
    }

    #[test]
    fn mysql_database_grants_cover_their_tables() {
        let t = TableRef {
            database: Some("shop".into()),
            schema: None,
            name: "orders".into(),
        };
        let g = Grants {
            grants: vec![
                grant(Grantable::Database("shop".into()), "DELETE", "app@%"),
                grant(Grantable::Server, "DROP", "root@localhost"),
                grant(Grantable::Table(t.clone()), "SELECT", "PUBLIC"),
            ],
            policies: Vec::new(),
        };
        assert_eq!(who_can(None, &g, &t, "DELETE")[0].0, "app@%");
        assert_eq!(
            who_can(None, &g, &t, "TRUNCATE")[0].1,
            "granted on every database"
        );
        assert_eq!(who_can(None, &g, &t, "SELECT")[0].0, "everyone (PUBLIC)");
    }
}
