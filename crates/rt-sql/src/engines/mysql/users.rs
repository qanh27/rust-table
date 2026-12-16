//! MySQL and MariaDB accounts, roles and grants. Your rights on a table
//! come from `SHOW GRANTS`, parsed here; everyone's from
//! `information_schema.*_PRIVILEGES`, which show only your own rows
//! without SELECT on `mysql.user`. Accounts and roles need that SELECT.

use rt_core::{
    Access, DbError, Grant, Grantable, Grants, Privilege, Right, Role, Roles, TableRef, Value,
};

use crate::catalog::{Sql, Users, opt_text, text, unexpected};
use crate::dialect::Dialect;

pub(crate) static MYSQL: Users = Users {
    access,
    parse_access,
    roles: roles_mysql,
    parse_roles,
    grants,
    parse_grants,
};

pub(crate) static MARIADB: Users = Users {
    access,
    parse_access,
    roles: roles_mariadb,
    parse_roles,
    grants,
    parse_grants,
};

/// The current account and database, then its grants.
fn access(_: &Dialect, table: &TableRef) -> Vec<Sql> {
    vec![
        Sql::new(
            "SELECT CURRENT_USER(), COALESCE(?, DATABASE())",
            vec![table.database.as_deref().map_or(Value::Null, Value::text)],
        ),
        Sql::new("SHOW GRANTS", Vec::new()),
    ]
}

/// One line of `SHOW GRANTS`, what this needs of it.
#[derive(Debug, PartialEq)]
enum Line {
    /// `GRANT <privileges> ON <object> TO <grantee>`.
    Privileges {
        privileges: Vec<(String, Option<Vec<String>>)>,
        on: On,
        grantee: String,
    },
    /// `GRANT <roles> TO <grantee>`.
    Roles(Vec<String>),
}

#[derive(Debug, PartialEq)]
enum On {
    Server,
    /// A database name, which may be a `LIKE` pattern.
    Database(String),
    Table(String, String),
    /// A routine, a proxy: nothing a table's rights depend on.
    Other,
}

/// `s` split at top level (outside quotes, backticks and parentheses) on
/// `sep`; `sep` is matched case-blind.
fn split_top<'a>(s: &'a str, sep: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let (mut depth, mut quote, mut start) = (0usize, None::<char>, 0);
    let upper = s.to_ascii_uppercase();
    let sep = sep.to_ascii_uppercase();
    let mut i = 0;
    while i < s.len() {
        let c = s[i..].chars().next().unwrap_or(' ');
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                '`' | '\'' | '"' => quote = Some(c),
                '(' => depth += 1,
                ')' => depth = depth.saturating_sub(1),
                _ if depth == 0 && upper[i..].starts_with(&sep) => {
                    out.push(&s[start..i]);
                    i += sep.len();
                    start = i;
                    continue;
                }
                _ => {}
            },
        }
        i += c.len_utf8();
    }
    out.push(&s[start..]);
    out
}

/// `` `a``b` `` → ``a`b``, `'x'` → `x`; `%` and bare names as they are.
fn unquote(s: &str) -> String {
    let s = s.trim();
    for q in ['`', '\'', '"'] {
        if s.len() >= 2 && s.starts_with(q) && s.ends_with(q) {
            let doubled: String = [q, q].iter().collect();
            return s[1..s.len() - 1].replace(&doubled, &q.to_string());
        }
    }
    s.to_string()
}

/// `` `app`@`%` `` → `app@%`; a MariaDB role (no host) → `app`.
pub fn account(s: &str) -> String {
    let parts = split_top(s.trim(), "@");
    match parts.as_slice() {
        [user, host] if !unquote(host).is_empty() => format!("{}@{}", unquote(user), unquote(host)),
        [user, ..] => unquote(user),
        [] => String::new(),
    }
}

fn parse_line(line: &str) -> Option<Line> {
    let rest = line.trim().strip_prefix("GRANT ")?;
    // What follows TO is the grantee, then options (MariaDB prints a
    // password hash there): only the grantee is kept.
    let mut parts = split_top(rest, " TO ");
    if parts.len() < 2 {
        return None;
    }
    let after = parts.pop()?;
    let before = parts.join(" TO ");
    let grantee = account(split_top(after, " ").first()?);
    let on = split_top(&before, " ON ");
    let Some(object) = on.get(1) else {
        let roles = split_top(&before, ",").into_iter().map(account).collect();
        return Some(Line::Roles(roles));
    };
    let privileges = split_top(on[0], ",")
        .into_iter()
        .map(|p| {
            let p = p.trim();
            match p.find('(') {
                Some(open) => {
                    let columns = p[open + 1..p.rfind(')').unwrap_or(p.len())]
                        .split(',')
                        .map(unquote)
                        .collect();
                    (p[..open].trim().to_ascii_uppercase(), Some(columns))
                }
                None => (p.to_ascii_uppercase(), None),
            }
        })
        .collect();
    let object = object.trim();
    let on = if object.contains('@') || object.contains(' ') {
        On::Other
    } else {
        match split_top(object, ".").as_slice() {
            [db, t] if db.trim() == "*" && t.trim() == "*" => On::Server,
            [db, t] if t.trim() == "*" => On::Database(unquote(db)),
            [db, t] => On::Table(unquote(db), unquote(t)),
            _ => On::Other,
        }
    };
    Some(Line::Privileges {
        privileges,
        on,
        grantee,
    })
}

/// SQL `LIKE` with `%`, `_` and `\` escapes, case-blind: how MySQL
/// matches a database-level grant's name.
fn like(pattern: &str, s: &str) -> bool {
    fn go(p: &[char], s: &[char]) -> bool {
        match p.split_first() {
            None => s.is_empty(),
            Some(('%', rest)) => (0..=s.len()).any(|i| go(rest, &s[i..])),
            Some(('_', rest)) => !s.is_empty() && go(rest, &s[1..]),
            Some(('\\', rest)) if !rest.is_empty() => {
                !s.is_empty() && s[0].eq_ignore_ascii_case(&rest[0]) && go(&rest[1..], &s[1..])
            }
            Some((c, rest)) => !s.is_empty() && s[0].eq_ignore_ascii_case(c) && go(rest, &s[1..]),
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = s.chars().collect();
    go(&p, &s)
}

/// The privilege's name in MySQL's grants: `TRUNCATE TABLE` needs `DROP`.
fn mysql_name(p: Privilege) -> &'static str {
    match p {
        Privilege::Truncate => "DROP",
        p => p.name(),
    }
}

/// The user's rights on `table` from `SHOW GRANTS` `lines`, the account
/// being `user` and the table's database `database`.
pub fn evaluate(user: &str, database: &str, table: &str, lines: &[&str]) -> Access {
    let parsed: Vec<Line> = lines.iter().filter_map(|l| parse_line(l)).collect();
    let rights = Privilege::ALL
        .iter()
        .map(|&privilege| {
            let name = mysql_name(privilege);
            // (rank, how): a table grant beats a database one beats a
            // server-wide one, for saying how.
            let mut best: Option<(u8, String)> = None;
            let mut columns: Vec<String> = Vec::new();
            for l in &parsed {
                let Line::Privileges {
                    privileges,
                    on,
                    grantee,
                } = l
                else {
                    continue;
                };
                let rank = match on {
                    On::Table(d, t) if d.eq_ignore_ascii_case(database) && t == table => 0,
                    On::Database(d) if like(d, database) => 1,
                    On::Server => 2,
                    _ => continue,
                };
                let through = if grantee == user {
                    String::new()
                } else {
                    format!(" to role {grantee}")
                };
                for (p, cols) in privileges {
                    let all = p == "ALL" || p == "ALL PRIVILEGES";
                    if !all && p != name {
                        continue;
                    }
                    if let Some(cols) = cols {
                        columns.extend(cols.iter().cloned());
                        continue;
                    }
                    let how = match on {
                        On::Table(..) => format!(
                            "granted{}",
                            if through.is_empty() {
                                " to you".into()
                            } else {
                                through.clone()
                            }
                        ),
                        On::Database(d) => format!("granted on database {d}{through}"),
                        _ => format!("granted on every database{through}"),
                    };
                    if best.as_ref().is_none_or(|(r, _)| rank < *r) {
                        best = Some((rank, how));
                    }
                }
            }
            match best {
                Some((_, how)) => Right {
                    privilege,
                    how: Some(how),
                    columns: None,
                },
                None if !columns.is_empty() => Right {
                    privilege,
                    how: Some("on some columns".into()),
                    columns: Some(columns),
                },
                None => Right {
                    privilege,
                    how: None,
                    columns: None,
                },
            }
        })
        .collect();
    let roles: Vec<String> = parsed
        .iter()
        .filter_map(|l| match l {
            Line::Roles(r) => Some(r.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    Access {
        user: user.to_string(),
        rights,
        policies: Vec::new(),
        unknown: (!roles.is_empty()).then(|| {
            format!(
                "You also have the role{} {}: SHOW GRANTS doesn't list what an inactive role allows.",
                if roles.len() == 1 { "" } else { "s" },
                roles.join(", ")
            )
        }),
    }
}

fn parse_access(
    _: &Dialect,
    table: &TableRef,
    results: &[Vec<Vec<Value>>],
) -> Result<Access, DbError> {
    let [who, grants] = results else {
        return Err(unexpected("access result count"));
    };
    let first = who.first().ok_or_else(|| unexpected("current user"))?;
    let user = account(text(first, 0, "current user")?);
    let database = opt_text(first, 1, "current database")?.unwrap_or_default();
    let lines = grants
        .iter()
        .map(|r| text(r, 0, "grant"))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(evaluate(&user, database, &table.name, &lines))
}

/// 0 user, 1 host, 2 locked, 3 password expired, 4 superuser, 5 is a
/// role; then role edges: 0–1 the member, 2–3 the role.
fn roles_mysql() -> Vec<Sql> {
    vec![
        Sql::new(
            "SELECT User, Host, account_locked, password_expired, Super_priv, 'N' \
             FROM mysql.user ORDER BY User, Host",
            Vec::new(),
        ),
        Sql::new(
            "SELECT TO_USER, TO_HOST, FROM_USER, FROM_HOST FROM mysql.role_edges \
             ORDER BY 1, 2, 3, 4",
            Vec::new(),
        ),
    ]
}

fn roles_mariadb() -> Vec<Sql> {
    vec![
        Sql::new(
            "SELECT User, Host, 'N', password_expired, Super_priv, is_role \
             FROM mysql.user ORDER BY User, Host",
            Vec::new(),
        ),
        Sql::new(
            "SELECT User, Host, Role, '' FROM mysql.roles_mapping ORDER BY 1, 2, 3",
            Vec::new(),
        ),
    ]
}

/// `user@host`, or `user` for an empty host (a MariaDB role).
fn name(user: &str, host: &str) -> String {
    if host.is_empty() {
        user.to_string()
    } else {
        format!("{user}@{host}")
    }
}

fn parse_roles(results: &[Vec<Vec<Value>>]) -> Result<Roles, DbError> {
    let [users, edges] = results else {
        return Err(unexpected("roles result count"));
    };
    let yes = |r: &[Value], i: usize, what: &str| -> Result<bool, DbError> {
        Ok(opt_text(r, i, what)?.is_some_and(|v| v.eq_ignore_ascii_case("Y")))
    };
    let edges = edges
        .iter()
        .map(|r| {
            Ok((
                name(
                    text(r, 0, "member")?,
                    opt_text(r, 1, "member host")?.unwrap_or(""),
                ),
                name(
                    text(r, 2, "role")?,
                    opt_text(r, 3, "role host")?.unwrap_or(""),
                ),
            ))
        })
        .collect::<Result<Vec<_>, DbError>>()?;
    let roles = users
        .iter()
        .map(|r| {
            let n = name(text(r, 0, "user")?, opt_text(r, 1, "host")?.unwrap_or(""));
            let is_role = yes(r, 5, "is role")?;
            let locked = yes(r, 2, "locked")?;
            Ok(Role {
                can_login: !is_role && !locked,
                superuser: yes(r, 4, "superuser")?,
                inherits: true,
                locked,
                valid_until: yes(r, 3, "password expired")?.then(|| "expired".to_string()),
                member_of: edges
                    .iter()
                    .filter(|(m, _)| *m == n)
                    .map(|(_, role)| role.clone())
                    .collect(),
                name: n,
            })
        })
        .collect::<Result<_, DbError>>()?;
    Ok(Roles { roles })
}

/// `information_schema` privileges in or over `database` (bound; a
/// database grant's name is a `LIKE` pattern): 0 kind, 1 database, 2
/// table, 3 column, 4 privilege, 5 grantee (`'app'@'%'`), 6 grantable.
fn grants(_: &Dialect, database: &str) -> Vec<Sql> {
    let text = "SELECT 'server', NULL, NULL, NULL, PRIVILEGE_TYPE, GRANTEE, IS_GRANTABLE \
         FROM information_schema.USER_PRIVILEGES WHERE PRIVILEGE_TYPE <> 'USAGE' \
         UNION ALL \
         SELECT 'database', TABLE_SCHEMA, NULL, NULL, PRIVILEGE_TYPE, GRANTEE, IS_GRANTABLE \
         FROM information_schema.SCHEMA_PRIVILEGES WHERE ? LIKE TABLE_SCHEMA \
         UNION ALL \
         SELECT 'table', TABLE_SCHEMA, TABLE_NAME, NULL, PRIVILEGE_TYPE, GRANTEE, IS_GRANTABLE \
         FROM information_schema.TABLE_PRIVILEGES WHERE TABLE_SCHEMA = ? \
         UNION ALL \
         SELECT 'column', TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, PRIVILEGE_TYPE, GRANTEE, \
         IS_GRANTABLE FROM information_schema.COLUMN_PRIVILEGES WHERE TABLE_SCHEMA = ? \
         ORDER BY 1, 2, 3, 4, 5, 6";
    vec![Sql::new(
        text,
        vec![
            Value::text(database),
            Value::text(database),
            Value::text(database),
        ],
    )]
}

fn parse_grants(_: &Dialect, _: &str, results: &[Vec<Vec<Value>>]) -> Result<Grants, DbError> {
    let [rows] = results else {
        return Err(unexpected("grants result count"));
    };
    let grants = rows
        .iter()
        .map(|r| {
            let db = opt_text(r, 1, "grant database")?.unwrap_or_default();
            let table = || -> Result<TableRef, DbError> {
                Ok(TableRef {
                    database: Some(db.to_string()),
                    schema: None,
                    name: text(r, 2, "grant table")?.to_string(),
                })
            };
            let on = match text(r, 0, "grant kind")? {
                "server" => Grantable::Server,
                "database" => Grantable::Database(db.to_string()),
                "table" => Grantable::Table(table()?),
                "column" => Grantable::Column(table()?, text(r, 3, "grant column")?.to_string()),
                _ => return Err(unexpected("grant kind")),
            };
            Ok(Grant {
                on,
                privilege: text(r, 4, "grant privilege")?.to_ascii_uppercase(),
                grantee: account(text(r, 5, "grantee")?),
                grantable: opt_text(r, 6, "grant grantable")?.is_some_and(|g| g == "YES"),
            })
        })
        .collect::<Result<_, DbError>>()?;
    Ok(Grants {
        grants,
        policies: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grant_lines_parse() {
        assert_eq!(
            parse_line("GRANT SELECT, UPDATE (`status`, `qty`) ON `shop`.`orders` TO `app`@`%`"),
            Some(Line::Privileges {
                privileges: vec![
                    ("SELECT".into(), None),
                    ("UPDATE".into(), Some(vec!["status".into(), "qty".into()])),
                ],
                on: On::Table("shop".into(), "orders".into()),
                grantee: "app@%".into(),
            })
        );
        // MariaDB's password hash after the grantee is never kept.
        let l = parse_line(
            "GRANT ALL PRIVILEGES ON *.* TO `root`@`localhost` IDENTIFIED BY PASSWORD '*AB' WITH GRANT OPTION",
        );
        assert!(!format!("{l:?}").contains("*AB"));
        assert!(matches!(l, Some(Line::Privileges { on: On::Server, .. })));
        assert_eq!(
            parse_line("GRANT `reader`@`%`,`writer`@`%` TO `app`@`%`"),
            Some(Line::Roles(vec!["reader@%".into(), "writer@%".into()]))
        );
        assert!(matches!(
            parse_line("GRANT PROXY ON ``@`%` TO `root`@`localhost` WITH GRANT OPTION"),
            Some(Line::Privileges { on: On::Other, .. })
        ));
        assert_eq!(account("'r'"), "r");
    }

    #[test]
    fn rights_come_from_the_closest_grant() {
        let a = evaluate(
            "app@%",
            "shop",
            "orders",
            &[
                "GRANT USAGE ON *.* TO `app`@`%`",
                "GRANT SELECT ON `sh\\_p`.* TO `app`@`%`",
                "GRANT SELECT, DELETE ON `shop`.`orders` TO `app`@`%`",
                "GRANT UPDATE (`status`) ON `shop`.`orders` TO `app`@`%`",
                "GRANT `writer`@`%` TO `app`@`%`",
            ],
        );
        assert_eq!(
            a.right(Privilege::Select).unwrap().how.as_deref(),
            Some("granted to you")
        );
        assert!(a.may_update("status") && !a.may_update("total"));
        assert!(!a.allows(Privilege::Insert) && !a.allows(Privilege::Truncate));
        assert!(a.unknown.unwrap().contains("writer@%"));
        let a = evaluate(
            "app@%",
            "shop",
            "orders",
            &["GRANT ALL ON `sho%`.* TO `app`@`%`"],
        );
        assert_eq!(
            a.right(Privilege::Truncate).unwrap().how.as_deref(),
            Some("granted on database sho%")
        );
        assert!(!like("sh\\_p", "shop") && like("sh\\_p", "sh_p") && like("SHO%", "shop"));
    }
}
