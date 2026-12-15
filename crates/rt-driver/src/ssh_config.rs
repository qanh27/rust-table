//! The subset of `~/.ssh/config` a tunnel uses (M1-33): `Host` blocks with
//! `*`, `?` and `!` patterns, and `HostName` (`%h` is the alias), `User`,
//! `Port`, `IdentityFile` (`~` is home; every one counts) and `ProxyJump`.
//! As in OpenSSH, the first value found for a keyword wins. `Match` blocks
//! and other keywords are skipped; `Include` isn't followed.

use std::path::{Path, PathBuf};

/// What the config says about one host alias.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HostEntry {
    pub hostname: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_files: Vec<PathBuf>,
    /// `[user@]host[:port]` hops, first to last; `none` gives an empty list.
    pub proxy_jump: Vec<String>,
}

pub(crate) fn resolve(config: &str, alias: &str, home: Option<&Path>) -> HostEntry {
    let mut entry = HostEntry::default();
    let mut jump_seen = false;
    // Lines before the first Host apply to every host.
    let mut active = true;
    for line in config.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (keyword, value) = split(line);
        let keyword = keyword.to_ascii_lowercase();
        match keyword.as_str() {
            "host" => {
                active = matches(value, alias);
                continue;
            }
            "match" => {
                active = false;
                continue;
            }
            _ if !active => continue,
            _ => {}
        }
        let value = unquote(value);
        match keyword.as_str() {
            "hostname" if entry.hostname.is_none() => {
                entry.hostname = Some(value.replace("%h", alias).replace("%%", "%"));
            }
            "user" if entry.user.is_none() => entry.user = Some(value.to_string()),
            "port" if entry.port.is_none() => entry.port = value.parse().ok(),
            "identityfile" => entry.identity_files.push(expand(value, home)),
            "proxyjump" if !jump_seen => {
                jump_seen = true;
                if !value.eq_ignore_ascii_case("none") {
                    entry.proxy_jump = value
                        .split(',')
                        .map(|h| h.trim().to_string())
                        .filter(|h| !h.is_empty())
                        .collect();
                }
            }
            _ => {}
        }
    }
    entry
}

/// `keyword value` or `keyword=value`.
fn split(line: &str) -> (&str, &str) {
    let end = line
        .find(|c: char| c.is_whitespace() || c == '=')
        .unwrap_or(line.len());
    let rest = line[end..].trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim();
    (&line[..end], rest)
}

fn unquote(v: &str) -> &str {
    v.strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(v)
}

fn expand(path: &str, home: Option<&Path>) -> PathBuf {
    match (path.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(path),
    }
}

/// A `Host` line: matches when any pattern matches and no `!pattern` does.
fn matches(patterns: &str, alias: &str) -> bool {
    let mut any = false;
    for p in patterns.split_whitespace() {
        let p = unquote(p);
        if let Some(negated) = p.strip_prefix('!') {
            if glob(negated, alias) {
                return false;
            }
        } else if glob(p, alias) {
            any = true;
        }
    }
    any
}

/// `*` any run, `?` one character; host names compare case-insensitively.
fn glob(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// `[user@]host[:port]` from a ProxyJump list.
pub(crate) fn parse_jump(spec: &str) -> (Option<String>, String, Option<u16>) {
    let (user, rest) = match spec.rsplit_once('@') {
        Some((u, r)) => (Some(u.to_string()), r),
        None => (None, spec),
    };
    // `[::1]:22` or `host:22`; a bare IPv6 address has no port.
    if let Some(inner) = rest.strip_prefix('[')
        && let Some((host, port)) = inner.split_once(']')
    {
        return (
            user,
            host.to_string(),
            port.strip_prefix(':').and_then(|p| p.parse().ok()),
        );
    }
    match rest.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => (user, host.to_string(), port.parse().ok()),
        _ => (user, rest.to_string(), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "\
# comment
IdentityFile ~/.ssh/global
Host bastion
  HostName bastion.example.com
  User ops
  Port 2200
  IdentityFile ~/.ssh/bastion
Host db-* !db-skip
  HostName %h.internal
  ProxyJump bastion,me@hop2:2022
  User=dbadmin
Host *
  User fallback
  Port 22
Match host foo
  User never
Host \"quoted\"
  HostName \"q.example.com\"
";

    #[test]
    fn first_value_wins_and_identity_files_add_up() {
        let home = Path::new("/Users/me");
        let e = resolve(CONFIG, "bastion", Some(home));
        assert_eq!(e.hostname.as_deref(), Some("bastion.example.com"));
        assert_eq!(e.user.as_deref(), Some("ops"));
        assert_eq!(e.port, Some(2200));
        assert_eq!(
            e.identity_files,
            [home.join(".ssh/global"), home.join(".ssh/bastion")]
        );
        assert!(e.proxy_jump.is_empty());
    }

    #[test]
    fn patterns_tokens_and_jumps() {
        let e = resolve(CONFIG, "db-main", None);
        assert_eq!(e.hostname.as_deref(), Some("db-main.internal"));
        assert_eq!(e.user.as_deref(), Some("dbadmin"));
        assert_eq!(e.port, Some(22));
        assert_eq!(e.proxy_jump, ["bastion", "me@hop2:2022"]);
        // Negated: only `Host *` applies.
        let e = resolve(CONFIG, "db-skip", None);
        assert_eq!(e.hostname, None);
        assert_eq!(e.user.as_deref(), Some("fallback"));
        // Match blocks are skipped; quotes are removed.
        assert_eq!(
            resolve(CONFIG, "foo", None).user.as_deref(),
            Some("fallback")
        );
        assert_eq!(
            resolve(CONFIG, "quoted", None).hostname.as_deref(),
            Some("q.example.com")
        );
        assert_eq!(
            resolve("Host a\nProxyJump none\nHost *\nProxyJump b", "a", None).proxy_jump,
            Vec::<String>::new()
        );
    }

    #[test]
    fn globs() {
        assert!(glob("*", "anything"));
        assert!(glob("db-?", "DB-1"));
        assert!(!glob("db-?", "db-12"));
        assert!(glob("*.example.*", "a.example.com"));
        assert!(!glob("*.example.com", "example.com"));
    }

    #[test]
    fn jump_specs() {
        assert_eq!(parse_jump("bastion"), (None, "bastion".into(), None));
        assert_eq!(
            parse_jump("me@hop:2022"),
            (Some("me".into()), "hop".into(), Some(2022))
        );
        assert_eq!(parse_jump("[::1]:22"), (None, "::1".into(), Some(22)));
        assert_eq!(parse_jump("::1"), (None, "::1".into(), None));
    }
}
