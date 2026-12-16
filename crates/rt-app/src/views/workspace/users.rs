//! The Users & roles tab: the server's users and roles on the left; the
//! selected one's membership, privileges and row policies on the right;
//! and "Who can … on a table". Read only.

use super::*;
use crate::model::users;
use std::sync::Arc;

/// The most privilege lines a role's panel shows (an owner holds every
/// table's).
const PRIVILEGES_SHOWN: usize = 500;

/// The privileges "Who can" answers for.
const WHO_CAN: [&str; 5] = ["SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE"];

pub(super) struct UsersView {
    /// `None` while it loads; an error when the user may not read them
    /// (MySQL without SELECT on `mysql.user`).
    roles: Option<Result<Arc<rt_core::Roles>, DbError>>,
    grants: Option<Result<Arc<rt_core::Grants>, DbError>>,
    selected: Option<String>,
    /// The table "Who can" is about, as typed (`schema.name` or `name`).
    table: Entity<InputState>,
    _table_events: Subscription,
}

impl WorkspaceWindow {
    fn users_key(&self) -> Option<(ConnectionId, String)> {
        let c = self.ws.current()?;
        let t = c.current_tab()?;
        (c.is_connected() && t.kind == ObjectKind::Users)
            .then(|| c.listed_database())
            .flatten()
            .map(|db| (c.cfg.id, db))
    }

    pub(super) fn users_view(&self) -> Option<&UsersView> {
        self.users.get(&self.users_key()?)
    }

    fn users_view_mut(&mut self) -> Option<&mut UsersView> {
        let key = self.users_key()?;
        self.users.get_mut(&key)
    }

    /// Overview ▸ Users & Roles: the connection's Users & roles tab.
    pub(super) fn open_users(
        &mut self,
        _: &OpenUsers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_users = self
            .ws
            .current()
            .and_then(|c| c.dialect())
            .is_some_and(|d| d.has_users());
        if !has_users {
            return;
        }
        self.ws
            .open_tab(ObjectTab::new(ObjectKind::Users, None, "Users & roles"));
        self.ensure_users(window, cx);
        cx.notify();
    }

    /// The Structure tab's Who Can: the Users & roles tab, asked about
    /// the table shown.
    pub(super) fn who_can_on_table(
        &mut self,
        _: &WhoCanOnTable,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(table) = self.ws.current().and_then(|c| {
            c.current_tab()
                .filter(|t| matches!(t.kind, ObjectKind::Table | ObjectKind::View))
                .map(|t| c.table_ref(t))
        }) else {
            return;
        };
        self.open_users(&OpenUsers, window, cx);
        let text = match &table.schema {
            Some(s) => format!("{s}.{}", table.name),
            None => table.name.clone(),
        };
        self.users_table(&text, window, cx);
    }

    /// The tab's state, made and loaded the first time it shows.
    pub(super) fn ensure_users(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.users_key() else { return };
        if self.users.contains_key(&key) {
            return;
        }
        let table = cx.new(|cx| InputState::new(window, cx).placeholder("Who can… on table"));
        let _table_events = cx.subscribe(&table, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });
        self.users.insert(
            key.clone(),
            UsersView {
                roles: None,
                grants: None,
                selected: None,
                table,
                _table_events,
            },
        );
        let Some(handle) = self
            .ws
            .find(key.0)
            .and_then(|i| self.ws.connections[i].handle())
        else {
            return;
        };
        let Some(b) = cx.try_global::<Backend>() else {
            return;
        };
        let roles = b.load(handle, CatalogRequest::Roles);
        let grants = b.load(
            handle,
            CatalogRequest::Grants {
                database: key.1.clone(),
            },
        );
        cx.spawn(async move |this, cx| {
            let roles = match catalog(&roles).await {
                Ok(CatalogData::Roles(r)) => Ok(r),
                Ok(_) => Err(DbError::ConnectionLost),
                Err(e) => Err(e),
            };
            let grants = match catalog(&grants).await {
                Ok(CatalogData::Grants(g)) => Ok(g),
                Ok(_) => Err(DbError::ConnectionLost),
                Err(e) => Err(e),
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(v) = this.users.get_mut(&key) {
                    v.roles = Some(roles);
                    v.grants = Some(grants);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The names the list shows: the roles, or, when they can't be read,
    /// every grantee the grants name.
    fn user_names(v: &UsersView) -> Vec<String> {
        match (&v.roles, &v.grants) {
            (Some(Ok(r)), _) => r.roles.iter().map(|r| r.name.clone()).collect(),
            (_, Some(Ok(g))) => {
                let mut names: Vec<String> = g
                    .grants
                    .iter()
                    .map(|g| g.grantee.clone())
                    .filter(|n| n != "PUBLIC")
                    .collect();
                names.sort();
                names.dedup();
                names
            }
            _ => Vec::new(),
        }
    }

    /// The list's names (tests).
    pub fn users_list(&self) -> Option<Vec<String>> {
        let v = self.users_view()?;
        v.grants.as_ref()?;
        Some(Self::user_names(v))
    }

    pub fn users_select(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Some(v) = self.users_view_mut() {
            v.selected = Some(name.to_string());
            cx.notify();
        }
    }

    /// Asks "Who can" about `text` (`schema.name` or `name`).
    pub fn users_table(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(v) = self.users_view() {
            let input = v.table.clone();
            input.update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
        }
        cx.notify();
    }

    /// "Who can" for the typed table: each privilege and who holds it,
    /// with how.
    pub fn users_who_can(&self, cx: &App) -> Vec<(&'static str, Vec<(String, String)>)> {
        let Some(v) = self.users_view() else {
            return Vec::new();
        };
        let Some(Ok(grants)) = &v.grants else {
            return Vec::new();
        };
        let typed = v.table.read(cx).value().trim().to_string();
        if typed.is_empty() {
            return Vec::new();
        }
        let table = match typed.split_once('.') {
            Some((s, n)) => rt_core::TableRef {
                database: None,
                schema: Some(s.to_string()),
                name: n.to_string(),
            },
            None => rt_core::TableRef::new(&typed),
        };
        let roles = match &v.roles {
            Some(Ok(r)) => Some(&**r),
            _ => None,
        };
        WHO_CAN
            .iter()
            .map(|p| (*p, users::who_can(roles, grants, &table, p)))
            .collect()
    }

    /// The selected role's panel as lines (tests).
    pub fn users_detail(&self) -> Vec<String> {
        let Some(v) = self.users_view() else {
            return Vec::new();
        };
        let (Some(name), Some(Ok(grants))) = (&v.selected, &v.grants) else {
            return Vec::new();
        };
        let roles = match &v.roles {
            Some(Ok(r)) => Some(&**r),
            _ => None,
        };
        let mut out = Vec::new();
        if let Some(r) = roles {
            out.extend(
                users::held(r, name)
                    .into_iter()
                    .skip(1)
                    .map(|(role, via)| match via {
                        Some(via) => format!("member of {role} (through {via})"),
                        None => format!("member of {role}"),
                    }),
            );
            out.extend(
                users::members(r, name)
                    .into_iter()
                    .map(|m| format!("member: {m}")),
            );
        }
        out.extend(
            users::grants_of(roles, grants, name)
                .into_iter()
                .map(|(g, via)| grant_line(g, via.as_deref())),
        );
        out.extend(
            grants
                .policies
                .iter()
                .filter(|p| p.roles.iter().any(|r| r == name || r == "PUBLIC"))
                .map(|p| format!("policy {} on {}", p.name, p.table.name)),
        );
        out
    }

    pub(super) fn users_body(
        &self,
        v: &UsersView,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let names = Self::user_names(v);
        let summary = match (&v.roles, &v.grants) {
            (None, _) | (_, None) => "Reading users and grants…".to_string(),
            (_, Some(Ok(g))) => format!(
                "{} · {}",
                crate::model::text::plural(names.len() as u64, "role"),
                crate::model::text::plural(g.grants.len() as u64, "grant")
            ),
            (_, Some(Err(_))) => String::new(),
        };
        let bar = div()
            .flex_none()
            .h(px(metrics::TOOLBAR))
            .flex()
            .items_center()
            .gap(px(metrics::SPACE[3]))
            .px(px(metrics::SPACE[4]))
            .border_b_1()
            .border_color(color(p.rule))
            .child(div().text_color(color(p.muted)).child(summary))
            .child(div().flex_1())
            .child(
                div().w(px(metrics::FILTER_COLUMN)).child(
                    form::field(p)
                        .child(
                            Icon::new(IconName::Search)
                                .size_3p5()
                                .text_color(color(p.muted)),
                        )
                        .child(
                            Input::new(&v.table)
                                .appearance(false)
                                .with_size(Size::XSmall),
                        ),
                ),
            );
        let muted = |t: String| div().text_color(color(p.muted)).child(t);
        let mut list = div()
            .id("users-list")
            .flex_none()
            .w(px(metrics::OBJECT_LIST))
            .h_full()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(color(p.rule))
            .py(px(metrics::SPACE[2]))
            .flex()
            .flex_col();
        if let Some(Err(e)) = &v.roles {
            // Never an empty list as if there were no users.
            list = list.child(
                div()
                    .px(px(metrics::SPACE[5]))
                    .pb(px(metrics::SPACE[2]))
                    .text_color(color(p.warn))
                    .child(match e {
                        DbError::Permission(_) => "Your user can't read other users (it needs \
                            SELECT on mysql.user). Shown: who the grants you can see name."
                            .to_string(),
                        e => format!("Users couldn't be read: {e}"),
                    }),
            );
        }
        let marks = |name: &str| -> String {
            match &v.roles {
                Some(Ok(r)) => r
                    .roles
                    .iter()
                    .find(|r| r.name == name)
                    .map(|r| users::marks(r).join(" · "))
                    .unwrap_or_default(),
                _ => String::new(),
            }
        };
        for (k, name) in names.iter().enumerate() {
            let on = v.selected.as_deref() == Some(name.as_str());
            let chosen = name.clone();
            list = list.child(
                div()
                    .id(("users-row", k))
                    .px(px(metrics::SPACE[5]))
                    .py(px(metrics::NUDGE))
                    .cursor_pointer()
                    .when(on, |d| d.bg(color(p.sel)).font(fonts::ui(FontWeight::BOLD)))
                    .hover(|s| s.bg(color(p.sel)))
                    .on_click(cx.listener(move |this, _, _, cx| this.users_select(&chosen, cx)))
                    .child(div().truncate().child(name.clone()))
                    .child(
                        div()
                            .text_color(color(p.faint))
                            .truncate()
                            .child(marks(name)),
                    ),
            );
        }
        let mut panel = div()
            .id("users-panel")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .p(px(metrics::SPACE[5]))
            .flex()
            .flex_col()
            .gap(px(metrics::SPACE[2]));
        let who = self.users_who_can(cx);
        if !who.is_empty() {
            panel = panel.child(
                div()
                    .font(fonts::ui(FontWeight::BOLD))
                    .text_size(px(type_scale::PANEL_TITLE))
                    .child(format!("Who can… on {}", v.table.read(cx).value())),
            );
            for (privilege, holders) in who {
                panel = panel.child(group_label(privilege, Some(holders.len()), p));
                if holders.is_empty() {
                    panel = panel.child(muted(
                        "No one but its owner, as far as these grants say.".into(),
                    ));
                }
                for (name, how) in holders {
                    panel = panel.child(
                        div()
                            .flex()
                            .gap(px(metrics::SPACE[2]))
                            .child(div().child(name))
                            .child(div().text_color(color(p.muted)).child(how)),
                    );
                }
            }
        } else if let Some(name) = &v.selected {
            panel = panel
                .child(
                    div()
                        .font(fonts::ui(FontWeight::BOLD))
                        .text_size(px(type_scale::PANEL_TITLE))
                        .child(name.clone()),
                )
                .child(muted(marks(name)));
            let detail = self.users_detail();
            let (members, rest): (Vec<_>, Vec<_>) =
                detail.into_iter().partition(|l| l.starts_with("member"));
            panel = panel.child(group_label("Membership", Some(members.len()), p));
            if members.is_empty() {
                panel = panel.child(muted("None".into()));
            }
            panel = panel.children(members.into_iter().map(|l| div().child(l)));
            panel = panel.child(group_label("Privileges and policies", Some(rest.len()), p));
            if rest.is_empty() {
                panel = panel.child(muted("None in this database.".into()));
            }
            let more = rest.len().saturating_sub(PRIVILEGES_SHOWN);
            panel = panel.children(
                rest.into_iter()
                    .take(PRIVILEGES_SHOWN)
                    .map(|l| div().child(l)),
            );
            if more > 0 {
                panel = panel.child(muted(format!("and {more} more")));
            }
        } else {
            panel = panel.child(muted(match &v.grants {
                Some(Err(e)) => format!("Grants couldn't be read: {e}"),
                _ => "Choose a user or role to see what it can do, or type a table to see who can \
                      use it."
                    .into(),
            }));
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(color(p.panel))
            .child(bar)
            .child(div().flex_1().min_h_0().flex().child(list).child(panel))
            .into_any_element()
    }
}

/// "SELECT on table public.orders, through role writer".
fn grant_line(g: &rt_core::Grant, via: Option<&str>) -> String {
    let mut s = format!("{} on {}", g.privilege, users::object(&g.on));
    match via {
        Some("PUBLIC") => s += ", granted to PUBLIC",
        Some(r) => s += &format!(", through role {r}"),
        None => {}
    }
    if g.grantable {
        s += " (can grant it on)";
    }
    s
}
