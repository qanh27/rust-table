//! Postgres roles, grants and row-level security: your rights on a table
//! from `has_*_privilege` and the table's ACL, everyone's from
//! `aclexplode` over the catalog's ACLs. Every role may read these.

use rt_core::{
    Access, DbError, Grant, Grantable, Grants, Policy, Privilege, Right, Role, Roles, TableRef,
    Value,
};

use crate::catalog::{Rows, Sql, Users, no_such_table, opt_text, text, unexpected};
use crate::dialect::Dialect;

pub(crate) static USERS: Users = Users {
    access,
    parse_access,
    roles,
    parse_roles,
    grants,
    parse_grants,
};

fn named(table: &TableRef) -> Vec<Value> {
    vec![
        Value::text(table.schema.as_deref().unwrap_or("public")),
        Value::text(&table.name),
    ]
}

/// `pg_policy` rows as `Policy` columns: 0–1 schema and table, then name,
/// command, permissive, roles (one a line), USING, WITH CHECK.
const POLICY: &str = "SELECT n.nspname, c.relname, p.polname, \
    CASE p.polcmd WHEN 'r' THEN 'SELECT' WHEN 'a' THEN 'INSERT' WHEN 'w' THEN 'UPDATE' \
    WHEN 'd' THEN 'DELETE' ELSE 'ALL' END, p.polpermissive::text, \
    (SELECT string_agg(CASE WHEN x = 0 THEN 'PUBLIC' ELSE pg_get_userbyid(x)::text END, \
      E'\\n' ORDER BY x) FROM unnest(p.polroles) x), \
    pg_get_expr(p.polqual, p.polrelid), pg_get_expr(p.polwithcheck, p.polrelid) \
    FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid \
    JOIN pg_namespace n ON n.oid = c.relnamespace";

/// The user's rights, one row per privilege in `Privilege::ALL` order: 0
/// user, 1 allowed on some column or the table, 2 how (`NULL` when only
/// through column grants), 3 the columns held when not the whole table.
/// Then the policies that apply to the user.
fn access(_: &Dialect, table: &TableRef) -> Vec<Sql> {
    let rights = "SELECT r.rolname::text, \
        (CASE WHEN p.priv IN ('SELECT', 'INSERT', 'UPDATE', 'REFERENCES') \
          THEN has_any_column_privilege(c.oid, p.priv) \
          ELSE has_table_privilege(c.oid, p.priv) END)::text, \
        CASE WHEN r.rolsuper THEN 'superuser' \
          WHEN c.relowner = r.oid THEN 'owner' \
          ELSE (SELECT CASE WHEN a.grantee = r.oid THEN 'granted to you' \
              WHEN a.grantee = 0 THEN 'granted to PUBLIC' \
              ELSE 'through role ' || pg_get_userbyid(a.grantee) END \
            FROM aclexplode(COALESCE(c.relacl, acldefault('r', c.relowner))) a \
            WHERE a.privilege_type = p.priv AND (a.grantee IN (0, r.oid) \
              OR pg_has_role(r.oid, a.grantee, 'USAGE')) \
            ORDER BY a.grantee = r.oid DESC, a.grantee = 0 DESC LIMIT 1) END, \
        CASE WHEN p.priv IN ('SELECT', 'INSERT', 'UPDATE', 'REFERENCES') \
          AND NOT has_table_privilege(c.oid, p.priv) \
          THEN (SELECT string_agg(t.attname, E'\\n' ORDER BY t.attnum) FROM pg_attribute t \
            WHERE t.attrelid = c.oid AND t.attnum > 0 AND NOT t.attisdropped \
              AND has_column_privilege(c.oid, t.attnum, p.priv)) END \
        FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
        CROSS JOIN pg_roles r \
        CROSS JOIN (VALUES (1, 'SELECT'), (2, 'INSERT'), (3, 'UPDATE'), (4, 'DELETE'), \
          (5, 'TRUNCATE'), (6, 'REFERENCES'), (7, 'TRIGGER')) p(o, priv) \
        WHERE n.nspname = $1::text AND c.relname = $2::text AND r.rolname = current_user \
        ORDER BY p.o";
    let policies = format!(
        "{POLICY} WHERE n.nspname = $1::text AND c.relname = $2::text AND c.relrowsecurity \
         AND (0 = ANY (p.polroles) OR EXISTS (SELECT 1 FROM unnest(p.polroles) x \
           WHERE x <> 0 AND pg_has_role(current_user, x, 'USAGE'))) \
         ORDER BY p.polname"
    );
    vec![
        Sql::new(rights, named(table)),
        Sql::new(policies, named(table)),
    ]
}

fn flag(row: &[Value], i: usize, what: &str) -> Result<bool, DbError> {
    Ok(text(row, i, what)? == "true")
}

fn lines(row: &[Value], i: usize, what: &str) -> Result<Vec<String>, DbError> {
    Ok(opt_text(row, i, what)?
        .map(|t| t.lines().map(str::to_string).collect())
        .unwrap_or_default())
}

fn parse_policies(rows: &Rows) -> Result<Vec<Policy>, DbError> {
    rows.iter()
        .map(|r| {
            Ok(Policy {
                table: TableRef {
                    database: None,
                    schema: Some(text(r, 0, "policy schema")?.to_string()),
                    name: text(r, 1, "policy table")?.to_string(),
                },
                name: text(r, 2, "policy name")?.to_string(),
                command: text(r, 3, "policy command")?.to_string(),
                permissive: flag(r, 4, "policy permissive")?,
                roles: lines(r, 5, "policy roles")?,
                using: opt_text(r, 6, "policy using")?.map(str::to_string),
                check: opt_text(r, 7, "policy check")?.map(str::to_string),
            })
        })
        .collect()
}

fn parse_access(
    _: &Dialect,
    table: &TableRef,
    results: &[Vec<Vec<Value>>],
) -> Result<Access, DbError> {
    let [rights, policies] = results else {
        return Err(unexpected("access result count"));
    };
    let Some(first) = rights.first() else {
        return Err(no_such_table(table));
    };
    let rights = rights
        .iter()
        .zip(Privilege::ALL)
        .map(|(r, privilege)| {
            let allowed = flag(r, 1, "right allowed")?;
            let columns = opt_text(r, 3, "right columns")?
                .map(|c| c.lines().map(str::to_string).collect::<Vec<_>>());
            let how = match (allowed, opt_text(r, 2, "right how")?) {
                (false, _) => None,
                (true, Some(how)) => Some(how.to_string()),
                (true, None) => Some("on some columns".to_string()),
            };
            Ok(Right {
                privilege,
                how,
                columns: columns.filter(|_| allowed),
            })
        })
        .collect::<Result<Vec<_>, DbError>>()?;
    Ok(Access {
        user: text(first, 0, "user")?.to_string(),
        rights,
        policies: parse_policies(policies)?,
        unknown: None,
    })
}

/// Every role but the built-in `pg_*` ones, then who belongs to what.
fn roles() -> Vec<Sql> {
    vec![
        Sql::new(
            "SELECT rolname::text, rolcanlogin::text, rolsuper::text, rolinherit::text, \
             rolvaliduntil::text FROM pg_roles WHERE rolname !~ '^pg_' ORDER BY rolname",
            Vec::new(),
        ),
        Sql::new(
            "SELECT m.rolname::text, r.rolname::text FROM pg_auth_members a \
             JOIN pg_roles m ON m.oid = a.member JOIN pg_roles r ON r.oid = a.roleid \
             ORDER BY 1, 2",
            Vec::new(),
        ),
    ]
}

fn parse_roles(results: &[Vec<Vec<Value>>]) -> Result<Roles, DbError> {
    let [roles, members] = results else {
        return Err(unexpected("roles result count"));
    };
    let roles = roles
        .iter()
        .map(|r| {
            let name = text(r, 0, "role name")?;
            Ok(Role {
                name: name.to_string(),
                can_login: flag(r, 1, "role can login")?,
                superuser: flag(r, 2, "role superuser")?,
                inherits: flag(r, 3, "role inherits")?,
                locked: false,
                valid_until: opt_text(r, 4, "role valid until")?.map(str::to_string),
                member_of: members
                    .iter()
                    .filter(|m| matches!(m.first(), Some(Value::Text(t)) if &**t == name))
                    .map(|m| text(m, 1, "membership role").map(str::to_string))
                    .collect::<Result<_, _>>()?,
            })
        })
        .collect::<Result<_, DbError>>()?;
    Ok(Roles { roles })
}

/// `aclexplode` rows: 0 kind, 1 schema, 2 name, 3 column, 4 privilege, 5
/// grantee, 6 grantable. A missing ACL is the owner's default one.
fn grants(_: &Dialect, _database: &str) -> Vec<Sql> {
    const GRANTEE: &str = "CASE WHEN a.grantee = 0 THEN 'PUBLIC' \
        ELSE pg_get_userbyid(a.grantee)::text END, a.is_grantable::text";
    const USER_SCHEMA: &str = "n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'";
    let grants = format!(
        "SELECT 'table', n.nspname::text, c.relname::text, NULL::text, a.privilege_type, {GRANTEE} \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace, \
         aclexplode(COALESCE(c.relacl, acldefault('r', c.relowner))) a \
         WHERE c.relkind IN ('r', 'v', 'm', 'p', 'f') AND {USER_SCHEMA} \
         UNION ALL \
         SELECT 'column', n.nspname::text, c.relname::text, t.attname::text, a.privilege_type, \
         {GRANTEE} FROM pg_attribute t JOIN pg_class c ON c.oid = t.attrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace, aclexplode(t.attacl) a \
         WHERE t.attacl IS NOT NULL AND NOT t.attisdropped AND {USER_SCHEMA} \
         UNION ALL \
         SELECT 'schema', n.nspname::text, NULL, NULL, a.privilege_type, {GRANTEE} \
         FROM pg_namespace n, aclexplode(COALESCE(n.nspacl, acldefault('n', n.nspowner))) a \
         WHERE {USER_SCHEMA} \
         UNION ALL \
         SELECT 'database', NULL, d.datname::text, NULL, a.privilege_type, {GRANTEE} \
         FROM pg_database d, aclexplode(COALESCE(d.datacl, acldefault('d', d.datdba))) a \
         WHERE d.datname = current_database() \
         UNION ALL \
         SELECT 'routine', n.nspname::text, p.proname::text, NULL, a.privilege_type, {GRANTEE} \
         FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace, \
         aclexplode(COALESCE(p.proacl, acldefault('f', p.proowner))) a WHERE {USER_SCHEMA} \
         ORDER BY 1, 2, 3, 4, 5, 6"
    );
    vec![
        Sql::new(grants, Vec::new()),
        Sql::new(
            format!("{POLICY} WHERE n.nspname !~ '^pg_' ORDER BY 1, 2, 3"),
            Vec::new(),
        ),
    ]
}

fn parse_grants(_: &Dialect, _: &str, results: &[Vec<Vec<Value>>]) -> Result<Grants, DbError> {
    let [grants, policies] = results else {
        return Err(unexpected("grants result count"));
    };
    let grants = grants
        .iter()
        .map(|r| {
            let schema = opt_text(r, 1, "grant schema")?;
            let name = opt_text(r, 2, "grant name")?;
            let table = || -> Result<TableRef, DbError> {
                Ok(TableRef {
                    database: None,
                    schema: schema.map(str::to_string),
                    name: name.ok_or_else(|| unexpected("grant table"))?.to_string(),
                })
            };
            let on = match text(r, 0, "grant kind")? {
                "table" => Grantable::Table(table()?),
                "column" => Grantable::Column(table()?, text(r, 3, "grant column")?.to_string()),
                "schema" => Grantable::Schema(schema.unwrap_or_default().to_string()),
                "database" => Grantable::Database(name.unwrap_or_default().to_string()),
                "routine" => Grantable::Routine(format!(
                    "{}.{}",
                    schema.unwrap_or_default(),
                    name.unwrap_or_default()
                )),
                _ => return Err(unexpected("grant kind")),
            };
            Ok(Grant {
                on,
                privilege: text(r, 4, "grant privilege")?.to_string(),
                grantee: text(r, 5, "grantee")?.to_string(),
                grantable: flag(r, 6, "grant grantable")?,
            })
        })
        .collect::<Result<_, DbError>>()?;
    Ok(Grants {
        grants,
        policies: parse_policies(policies)?,
    })
}
