//! The connections window: search, the list in the user's groups, item menu, delete
//! confirmation, and the selected connection on the right: read-only, or the
//! editable form. Connect goes to the window's owner as a
//! [`ConnectionsEvent`].

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::input::InputEvent;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::{Icon, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rt_core::{ConnectionConfig, ConnectionId, Endpoint, SecretRef, SshAuth, TlsMode};
use rt_service::SecretFor;

use crate::backend::PromptRequest;
use crate::components::confirm_dialog::ConfirmDialog;
use crate::components::form;
use crate::components::{
    ButtonKind, button, drafting_grid, empty_state, env_plate, error_banner, group_label,
};
use crate::model::connections::connection_form::ConnectionForm;
use crate::model::connections::connection_list::{self, Section};
use crate::shell::actions::*;
use crate::shell::fonts;
use crate::shell::theme::{Palette, Theme, color, metrics, radius, type_scale};
use crate::storage::secrets::Secrets;
use crate::storage::store::{Connections, Store};
use crate::views::connection_form::{FormEvent, FormView};

/// What the window asks its owner to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionsEvent {
    Connect(ConnectionId),
}

/// The window over the saved connections and the Keychain. A store or
/// Keychain that can't be opened is shown in the window, never fatal.
pub fn open_saved(window: &mut Window, cx: &mut App) -> Entity<ConnectionsWindow> {
    // The app's Store (main installs it; a test, its own).
    let store = cx.try_global::<Store>().cloned();
    let (conns, broken, mut error, unreadable) = match store.as_ref().map(Store::load_connections) {
        Some(Ok(loaded)) => (loaded.value, loaded.broken, None, None),
        // There but not readable: saving would replace what it holds.
        Some(Err(e)) => (Connections::default(), None, None, Some(format!("{e:#}"))),
        None => (
            Connections::default(),
            None,
            Some((
                "Connections can't be saved.",
                "HOME isn't set, so there is nowhere to save them.".to_string(),
            )),
            None,
        ),
    };
    let backend = cx.try_global::<crate::backend::Backend>();
    let secrets = backend.and_then(|b| b.secrets.clone());
    if let Some(e) = backend.and_then(|b| b.secrets_error.clone()) {
        error.get_or_insert(("The Keychain couldn't be opened.", e));
    }
    cx.new(|cx| {
        let mut this = ConnectionsWindow::new(conns, broken, store, secrets, window, cx);
        this.error = error;
        this.unreadable = unreadable;
        cx.subscribe_self(|this, ev: &ConnectionsEvent, cx| match ev {
            ConnectionsEvent::Connect(id) => {
                if let Some(cfg) = this.connections().get(*id).cloned() {
                    cx.defer(move |cx| crate::views::connect(cfg, cx));
                }
            }
        })
        .detach();
        this
    })
}

/// The banner's title when a change couldn't be saved.
const UNSAVED: &str = "Your change wasn't saved.";

pub struct ConnectionsWindow {
    conns: Connections,
    /// Where changes are saved; `None` keeps them in memory (snapshots).
    store: Option<Store>,
    secrets: Option<Arc<Secrets>>,
    /// The unreadable file moved aside at load.
    broken: Option<PathBuf>,
    /// The last save or Keychain failure, or why nothing can be saved:
    /// the banner's title and the cause.
    error: Option<(&'static str, String)>,
    /// Why connections.json, which is there, couldn't be read: nothing is
    /// saved over it.
    unreadable: Option<String>,
    home: Option<PathBuf>,
    search: Entity<InputState>,
    query: String,
    selected: Option<ConnectionId>,
    deleting: Option<ConnectionId>,
    focus: FocusHandle,
    sheet_focus: FocusHandle,
    /// The form being edited; the list is disabled meanwhile.
    editing: Option<(Entity<FormView>, Subscription)>,
    /// Secrets the service waits for ("ask every time"); the first is shown.
    asking: VecDeque<PromptRequest>,
    /// The prompt's field, and where focus was before it opened.
    prompt: Option<(Entity<InputState>, Option<FocusHandle>, Subscription)>,
    _search_events: Subscription,
}

impl EventEmitter<ConnectionsEvent> for ConnectionsWindow {}

impl ConnectionsWindow {
    pub fn new(
        conns: Connections,
        broken: Option<PathBuf>,
        store: Option<Store>,
        secrets: Option<Arc<Secrets>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search connections"));
        let _search_events =
            cx.subscribe_in(&search, window, |this, search, ev: &InputEvent, _, cx| {
                if let InputEvent::Change = ev {
                    this.query = search.read(cx).value().to_string();
                    this.keep_selection_visible();
                    cx.notify();
                }
            });
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut this = ConnectionsWindow {
            conns,
            store,
            secrets,
            broken,
            error: None,
            unreadable: None,
            home: std::env::var_os("HOME").map(PathBuf::from),
            search,
            query: String::new(),
            selected: None,
            deleting: None,
            focus,
            sheet_focus: cx.focus_handle(),
            editing: None,
            asking: VecDeque::new(),
            prompt: None,
            _search_events,
        };
        this.keep_selection_visible();
        this
    }

    /// Fills the search field (snapshots; typing does the same).
    pub fn set_search(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
        self.query = text.to_string();
        self.keep_selection_visible();
    }

    pub fn select(&mut self, id: Option<ConnectionId>) {
        self.selected = id;
    }

    pub fn connections(&self) -> &Connections {
        &self.conns
    }

    pub fn selected(&self) -> Option<ConnectionId> {
        self.selected
    }

    /// The connection the delete sheet asks about, while it is open.
    pub fn deleting(&self) -> Option<ConnectionId> {
        self.deleting
    }

    fn sections(&self) -> Vec<Section> {
        connection_list::sections(&self.conns, &self.query)
    }

    /// The selection stays if still listed; otherwise the first match.
    /// Selects `id`, clearing a search that would hide it (just saved or
    /// duplicated: the list shows what the right pane does).
    fn select_shown(&mut self, id: ConnectionId, window: &mut Window, cx: &mut Context<Self>) {
        let listed = self.sections().iter().any(|s| s.ids.contains(&id));
        if !listed {
            self.set_search("", window, cx);
        }
        self.selected = Some(id);
    }

    fn keep_selection_visible(&mut self) {
        let sections = self.sections();
        let listed = |id| sections.iter().any(|s| s.ids.contains(&id));
        if !self.selected.is_some_and(listed) {
            self.selected = connection_list::step(&sections, None, 0);
        }
    }

    fn selected_cfg(&self) -> Option<&ConnectionConfig> {
        self.selected.and_then(|id| self.conns.get(id))
    }

    fn save(&mut self) {
        let Some(store) = &self.store else { return };
        if self.unreadable.is_some() {
            self.error = Some((
                UNSAVED,
                "connections.json couldn't be read, so saving would replace it.".into(),
            ));
            return;
        }
        self.error = store
            .save_connections(&self.conns)
            .err()
            .map(|e| (UNSAVED, format!("{e:#}")));
    }

    /// A deleted connection's column layouts leave `state.json` too.
    fn forget_layouts(&mut self, id: rt_core::ConnectionId) {
        let Some(store) = &self.store else { return };
        let forgot = store.load_state().and_then(|loaded| {
            let mut state = loaded.value;
            state.forget_connection(id);
            store.save_state(&state)
        });
        if let Err(e) = forgot {
            self.error = Some((UNSAVED, format!("{e:#}")));
        }
    }

    fn keychain(&mut self, result: Result<(), rt_core::DbError>) {
        if let Err(e) = result {
            self.error = Some((UNSAVED, e.to_string()));
        }
    }

    // Actions.

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        self.selected = connection_list::step(&self.sections(), self.selected, 1);
        cx.notify();
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        self.selected = connection_list::step(&self.sections(), self.selected, -1);
        cx.notify();
    }

    fn connect(&mut self, _: &Connect, _: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        if let Some(id) = self.selected {
            cx.emit(ConnectionsEvent::Connect(id));
        }
    }

    fn edit(&mut self, _: &EditConnection, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        if let Some(cfg) = self.selected_cfg() {
            let form = ConnectionForm::from_config(cfg);
            self.open_form(form, true, window, cx);
        }
    }

    fn new_connection(&mut self, _: &NewConnection, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        let defaults = crate::storage::settings::current(cx).safe_mode;
        self.open_form(ConnectionForm::with_defaults(defaults), false, window, cx);
    }

    /// Opens the editable form (snapshots; Edit and New do the same).
    pub fn start_editing(&mut self, new: bool, window: &mut Window, cx: &mut Context<Self>) {
        if new {
            self.new_connection(&NewConnection, window, cx);
        } else {
            self.edit(&EditConnection, window, cx);
        }
    }

    /// The error banner's title, while one shows (tests).
    pub fn error_title(&self) -> Option<&str> {
        self.error.as_ref().map(|(title, _)| *title)
    }

    pub fn form_view(&self) -> Option<Entity<FormView>> {
        self.editing.as_ref().map(|(f, _)| f.clone())
    }

    fn open_form(
        &mut self,
        form: ConnectionForm,
        existing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Not under the delete sheet: confirming it would delete what is
        // being edited, and Save would then bring it back.
        if self.deleting.is_some() {
            return;
        }
        let view = cx.new(|cx| FormView::new(form, existing, window, cx));
        let sub = cx.subscribe_in(&view, window, Self::on_form);
        self.editing = Some((view, sub));
        cx.notify();
    }

    fn on_form(
        &mut self,
        _: &Entity<FormView>,
        ev: &FormEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let FormEvent::Saved { saved, connect } = ev {
            let id = saved.config.id;
            self.conns.upsert(saved.config.clone());
            if let Some(secrets) = self.secrets.clone() {
                if let Some(pw) = &saved.password {
                    self.keychain(secrets.save(id, SecretFor::Database, pw));
                }
                if let Some(pw) = &saved.ssh_password {
                    self.keychain(secrets.save(id, SecretFor::Ssh, pw));
                }
                // A login no longer kept in the Keychain leaves no item there.
                let ssh = saved.config.ssh.as_ref().map(|s| s.secret);
                for (which, kept) in [
                    (SecretFor::Database, Some(saved.config.secret)),
                    (SecretFor::Ssh, ssh),
                ] {
                    if kept != Some(SecretRef::Keychain) {
                        self.keychain(secrets.remove(id, which));
                    }
                }
                // A secret saved before stays the right one only for the
                // same login; asked ones are dropped either way.
                secrets.forget(id);
            }
            self.save();
            let cfg = saved.config.clone();
            cx.defer(move |cx| crate::views::profile_saved(cfg, cx));
            self.select_shown(id, window, cx);
            if *connect {
                cx.emit(ConnectionsEvent::Connect(id));
            }
        }
        self.editing = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn duplicate(&mut self, _: &DuplicateConnection, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        let Some(from) = self.selected else { return };
        let Some(to) = self.conns.duplicate(from) else {
            return;
        };
        if let Some(secrets) = self.secrets.clone() {
            self.keychain(secrets.copy(from, to));
        }
        self.save();
        self.select_shown(to, window, cx);
        cx.notify();
    }

    fn copy_url(&mut self, _: &CopyConnectionUrl, _: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        if let Some(cfg) = self.selected_cfg() {
            cx.write_to_clipboard(ClipboardItem::new_string(connection_list::copy_url(cfg)));
        }
    }

    fn ask_delete(&mut self, _: &DeleteConnection, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        if self.selected.is_some() {
            self.deleting = self.selected;
            self.sheet_focus.focus(window, cx);
            cx.notify();
        }
    }

    /// Selects the connection and opens its form (Edit connection from the
    /// main window).
    pub fn edit_connection(
        &mut self,
        id: ConnectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editing.is_some() || self.conns.get(id).is_none() {
            return;
        }
        self.selected = Some(id);
        self.start_editing(false, window, cx);
    }

    /// Opens the delete confirmation for the selection (snapshots).
    pub fn request_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_delete(&DeleteConnection, window, cx);
    }

    /// Queues a secret the service waits for; the first is shown
    /// (`views::route_prompts` brings the window forward first).
    pub fn ask(&mut self, request: PromptRequest, window: &mut Window, cx: &mut Context<Self>) {
        self.asking.push_back(request);
        self.show_prompt(window, cx);
    }

    /// Shows the first waiting request, if no prompt is open.
    fn show_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt.is_some() || self.asking.is_empty() {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).masked(true));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                this.answer(true, window, cx);
            }
        });
        let before = window.focused(cx);
        input.update(cx, |s, cx| s.focus(window, cx));
        self.prompt = Some((input, before, sub));
        cx.notify();
    }

    /// Answers the shown prompt: what was typed, or nothing (cancelled).
    fn answer(&mut self, give: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(request), Some((input, before, _))) =
            (self.asking.pop_front(), self.prompt.take())
        else {
            return;
        };
        let typed = input.read(cx).value().to_string();
        request.answer(give.then(|| rt_core::Secret::new(typed)));
        match before {
            Some(f) => f.focus(window, cx),
            None => self.focus.focus(window, cx),
        }
        self.show_prompt(window, cx);
        cx.notify();
    }

    /// The shown prompt's connection and secret (tests).
    pub fn asking(&self) -> Option<(&ConnectionConfig, SecretFor)> {
        self.asking.front().map(|r| (&r.cfg, r.which))
    }

    /// Types into the shown prompt and presses ↵ (tests).
    pub fn answer_prompt(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((input, ..)) = &self.prompt {
            input.update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
        }
        self.answer(true, window, cx);
    }

    fn confirm_delete(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt.is_some() {
            self.answer(true, window, cx);
            return;
        }
        let Some(id) = self.deleting.take() else {
            return;
        };
        let next = connection_list::step(&self.sections(), Some(id), 1)
            .filter(|&n| n != id)
            .or_else(|| connection_list::step(&self.sections(), Some(id), -1));
        self.conns.remove(id);
        if let Some(secrets) = self.secrets.clone() {
            self.keychain(secrets.delete(id));
        }
        self.selected = next.filter(|&n| n != id);
        self.save();
        self.forget_layouts(id);
        if let Some(h) = cx.try_global::<crate::storage::history::History>()
            && let Err(e) = h.forget_connection(id)
        {
            tracing::warn!("the deleted connection's history stays: {e:#}");
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt.is_some() {
            self.answer(false, window, cx);
            return;
        }
        self.deleting = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn move_to_group(&mut self, action: &MoveToGroup, _: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        if let Some(id) = self.selected
            && self.conns.move_to_group(id, action.group.clone())
        {
            self.save();
            cx.notify();
        }
    }

    fn new_group(&mut self, _: &NewGroup, _: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        let Some(id) = self.selected else { return };
        let name = (1..)
            .map(|n| {
                if n == 1 {
                    "New group".to_string()
                } else {
                    format!("New group {n}")
                }
            })
            .find(|n| !self.conns.groups.contains(n))
            .unwrap_or_default();
        self.conns.move_to_group(id, Some(name));
        self.save();
        cx.notify();
    }

    fn focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| s.focus(window, cx));
    }

    fn clear_search(&mut self, _: &ClearSearch, window: &mut Window, cx: &mut Context<Self>) {
        self.set_search("", window, cx);
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn reveal_broken(&mut self, _: &RevealBrokenFile, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = &self.broken {
            cx.reveal_path(path);
        }
    }

    // Drawing.

    fn title_bar(&self, p: &Palette) -> impl IntoElement {
        div()
            .flex_none()
            .h(px(metrics::TITLE_BAR))
            .flex()
            .items_end()
            .pl(px(metrics::TRAFFIC_LIGHTS))
            .bg(color(p.chrome))
            .border_b_1()
            .border_color(color(p.rule))
            .child(
                div()
                    .h(px(metrics::TAB_ACTIVE))
                    .mb(px(-1.))
                    .px(px(metrics::SPACE[4]))
                    .flex()
                    .items_center()
                    .bg(color(p.ground))
                    .border_1()
                    .border_b_0()
                    .border_color(color(p.rule))
                    .rounded_t(radius())
                    .font(fonts::ui(FontWeight::SEMIBOLD))
                    .child("Connections"),
            )
    }

    fn toolbar(&self, p: &Palette) -> impl IntoElement {
        div()
            .flex_none()
            .h(px(metrics::TOOLBAR))
            .flex()
            .items_center()
            .gap(px(metrics::SPACE[1]))
            .px(px(metrics::SPACE[4]))
            .bg(color(p.ground))
            .border_b_1()
            .border_color(color(p.rule))
            .child(
                form::field(p)
                    .w(px(metrics::CONNECTION_SEARCH))
                    .child(
                        Icon::new(IconName::Search)
                            .size_3p5()
                            .text_color(color(p.muted)),
                    )
                    .child(
                        Input::new(&self.search)
                            .appearance(false)
                            .with_size(Size::XSmall),
                    ),
            )
            .child(div().flex_1())
            .child(button(
                "new",
                "New connection",
                Some(IconName::Plus),
                ButtonKind::Primary,
                Box::new(NewConnection),
                p,
            ))
    }

    fn banners(&self, p: &Palette) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if let Some(path) = &self.broken {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            out.push(
                error_banner(
                    "Your saved connections couldn't be read.",
                    format!("The file was kept as {name}; the list starts empty."),
                    p,
                )
                .child(button(
                    "reveal",
                    "Show in Finder",
                    None,
                    ButtonKind::Normal,
                    Box::new(RevealBrokenFile),
                    p,
                ))
                .into_any_element(),
            );
        }
        if let Some(why) = &self.unreadable {
            out.push(
                error_banner("Your saved connections couldn't be read.", why.clone(), p)
                    .into_any_element(),
            );
        }
        if let Some((title, err)) = &self.error {
            out.push(error_banner(*title, err.clone(), p).into_any_element());
        }
        out
    }

    fn list(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let sections = self.sections();
        let mut list = div()
            .id("connection-list")
            .flex_none()
            .w(px(metrics::CONNECTION_LIST))
            .h_full()
            .overflow_y_scroll()
            .bg(color(p.side))
            .border_r_1()
            .border_color(color(p.rule));
        if self.conns.connections.is_empty() {
            return list.child(
                div().pt(px(metrics::LIST_NOTE_TOP)).child(
                    empty_state(
                        "No connections yet",
                        "Add one for PostgreSQL, MySQL, MariaDB or SQLite.",
                        p,
                    )
                    .child(div().mt(px(metrics::SPACE[4])).child(button(
                        "first",
                        "New connection",
                        Some(IconName::Plus),
                        ButtonKind::Primary,
                        Box::new(NewConnection),
                        p,
                    ))),
                ),
            );
        }
        if sections.is_empty() {
            return list.child(
                div().pt(px(metrics::LIST_NOTE_TOP)).child(
                    empty_state(
                        format!("No connections match “{}”", self.query.trim()),
                        "Search looks at names, hosts, databases and groups.",
                        p,
                    )
                    .child(div().mt(px(metrics::SPACE[4])).child(button(
                        "clear",
                        "Clear search",
                        None,
                        ButtonKind::Normal,
                        Box::new(ClearSearch),
                        p,
                    ))),
                ),
            );
        }
        let groups = self.conns.groups.clone();
        for section in sections {
            list = list.child(group_label(&section.label, Some(section.ids.len()), p));
            for id in section.ids {
                let Some(cfg) = self.conns.get(id) else {
                    continue;
                };
                list = list.child(self.item(cfg, groups.clone(), p, cx));
            }
        }
        list
    }

    fn item(
        &self,
        cfg: &ConnectionConfig,
        groups: Vec<String>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = cfg.id;
        let selected = self.selected == Some(id);
        let focus = self.focus.clone();
        let err = p.err;
        div()
            .id(SharedString::from(format!("conn-{}", id.0)))
            .flex()
            .items_center()
            .gap(px(metrics::SPACE[3]))
            .px(px(metrics::SPACE[5]))
            .py(px(metrics::SPACE[2]))
            .border_b_1()
            .border_color(color(p.hair))
            .when(selected, |d| d.bg(color(p.sel)))
            .when(!selected, |d| d.hover(|s| s.bg(color(p.raised))))
            .child(env_plate(cfg.env, p))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .font(fonts::ui(FontWeight::BOLD))
                            .truncate()
                            .child(cfg.name.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(type_scale::META))
                            .text_color(color(p.faint))
                            .truncate()
                            .child(connection_list::where_line(cfg, self.home.as_deref())),
                    ),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _, window, cx| {
                    this.selected = Some(id);
                    this.focus.focus(window, cx);
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                this.selected = Some(id);
                this.focus.focus(window, cx);
                if ev.click_count() >= 2 {
                    cx.emit(ConnectionsEvent::Connect(id));
                }
                cx.notify();
            }))
            .context_menu(move |menu, window, cx| {
                let groups = groups.clone();
                menu.action_context(focus.clone())
                    .menu("Connect", Box::new(Connect))
                    .menu("Edit", Box::new(EditConnection))
                    .menu("Duplicate", Box::new(DuplicateConnection))
                    .menu("Copy as URL", Box::new(CopyConnectionUrl))
                    .separator()
                    .submenu("Move to group", window, cx, move |mut sub, _, _| {
                        for g in &groups {
                            sub = sub.menu(
                                g.clone(),
                                Box::new(MoveToGroup {
                                    group: Some(g.clone()),
                                }),
                            );
                        }
                        if !groups.is_empty() {
                            sub = sub.separator();
                        }
                        sub.menu("No group", Box::new(MoveToGroup { group: None }))
                            .menu("New group…", Box::new(NewGroup))
                    })
                    .separator()
                    .menu_element(Box::new(DeleteConnection), move |_, _| {
                        div().text_color(color(err)).child("Delete…")
                    })
            })
    }

    /// The selected connection on the drafting grid: the form's layout.
    fn detail(&self, p: &Palette, grid_line: Rgba) -> impl IntoElement {
        let pane = div()
            .relative()
            .flex_1()
            .h_full()
            .overflow_hidden()
            .bg(color(p.panel))
            .child(drafting_grid(grid_line));
        let Some(cfg) = self.selected_cfg() else {
            return pane;
        };
        let mut main: Vec<(&str, AnyElement)> = vec![
            ("Engine", text(cfg.engine.info().name)),
            ("Environment", env_plate(cfg.env, p).into_any_element()),
        ];
        match &cfg.endpoint {
            Endpoint::Tcp { host, port } => {
                main.push(("Host", text(host.clone())));
                main.push(("Port", text(port.to_string())));
            }
            Endpoint::Socket(path) => main.push(("Socket", text(path.display().to_string()))),
            Endpoint::File(path) => main.push(("File", text(path.display().to_string()))),
        }
        if cfg.engine.info().default_port.is_some() {
            main.push(("User", text(cfg.user.clone().unwrap_or_default())));
            main.push(("Database", text(cfg.database.clone().unwrap_or_default())));
        }
        main.push((
            "Safe mode",
            text(connection_list::safe_mode_label(cfg.safe_mode)),
        ));
        main.push(("Group", text(cfg.group.clone().unwrap_or_default())));
        let mut form = div()
            .relative()
            .px(px(metrics::PANE_X))
            .py(px(metrics::PANE_Y))
            .child(
                div()
                    .font(fonts::ui(FontWeight::BOLD))
                    .text_size(px(type_scale::SHEET_TITLE))
                    .mb(px(metrics::SPACE[5]))
                    .child(cfg.name.clone()),
            )
            .child(field_grid(main, p));
        if cfg.tls.mode != TlsMode::Disable && cfg.engine.info().default_port.is_some() {
            let mut tls = vec![("Mode", text(cfg.tls.mode.name()))];
            if let Some(ca) = &cfg.tls.ca_file {
                tls.push(("CA certificate", text(ca.display().to_string())));
            }
            form = form
                .child(form::section("TLS", IconName::ShieldCheck, p))
                .child(field_grid(tls, p));
        }
        if let Some(ssh) = &cfg.ssh {
            let auth = match &ssh.auth {
                SshAuth::Password => "Password".to_string(),
                SshAuth::Key { path } => format!("Key file {}", path.display()),
                SshAuth::Agent => "ssh-agent".to_string(),
            };
            form = form
                .child(form::section("SSH tunnel", IconName::KeyRound, p))
                .child(field_grid(
                    vec![
                        ("SSH host", text(ssh.host.clone())),
                        ("Port", text(ssh.port.to_string())),
                        ("SSH user", text(ssh.user.clone())),
                        ("Auth", text(auth)),
                    ],
                    p,
                ));
        }
        form = form.child(
            div()
                .flex()
                .justify_end()
                .gap(px(metrics::SPACE[3]))
                .mt(px(metrics::SPACE[6]))
                .child(button(
                    "edit",
                    "Edit",
                    None,
                    ButtonKind::Normal,
                    Box::new(EditConnection),
                    p,
                ))
                .child(button(
                    "connect",
                    "Connect",
                    None,
                    ButtonKind::Primary,
                    Box::new(Connect),
                    p,
                )),
        );
        pane.child(form)
    }
}

pub(super) fn text(s: impl Into<SharedString>) -> AnyElement {
    div().truncate().child(s.into()).into_any_element()
}

/// Read-only rows: each value in a field box.
fn field_grid(pairs: Vec<(&str, AnyElement)>, p: &Palette) -> impl IntoElement {
    form::grid(
        pairs
            .into_iter()
            .map(|(label, value)| form::Cell::new(label.to_string(), form::field(p).child(value)))
            .collect(),
        p,
    )
}

impl Focusable for ConnectionsWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ConnectionsWindow {
    /// The password prompt.
    fn prompt_sheet(&self, p: &Palette) -> Option<ConfirmDialog> {
        let request = self.asking.front()?;
        let (input, ..) = self.prompt.as_ref()?;
        let cfg = &request.cfg;
        let what = match request.which {
            SecretFor::Database => "Password",
            SecretFor::Ssh => match cfg.ssh.as_ref().map(|s| &s.auth) {
                Some(SshAuth::Key { .. }) => "Key passphrase",
                _ => "SSH password",
            },
        };
        Some(ConfirmDialog::new(
            format!("{what} for {}", cfg.name).into(),
            format!(
                "{} · {}",
                connection_list::env_label(cfg.env),
                connection_list::where_line(cfg, self.home.as_deref())
            )
            .into(),
            form::field(p)
                .child(Input::new(input).appearance(false).with_size(Size::XSmall))
                .into_any_element(),
            "Connect".into(),
        ))
    }
}

impl Render for ConnectionsWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *Theme::get(cx);
        let p = theme.palette();
        let deleting = self.deleting.and_then(|id| self.conns.get(id)).map(|cfg| ConfirmDialog {
            destructive: true,
            ..ConfirmDialog::new(
                format!("Delete {}?", cfg.name).into(),
                format!(
                "{} · {}",
                connection_list::env_label(cfg.env),
                connection_list::where_line(cfg, self.home.as_deref())
            )
            .into(),
                "The connection and its saved passwords are removed from this Mac. Tabs already open stay open until you close them.".into_any_element(),
                "Delete".into(),
            )
        });
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(color(p.ground))
            .font(fonts::ui(FontWeight::NORMAL))
            .text_size(px(type_scale::BODY))
            .text_color(color(p.ink))
            .track_focus(&self.focus)
            .on_any_mouse_down(super::blank_click_keeps_focus(&self.focus))
            .key_context(CONNECTION_LIST)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::connect))
            .on_action(cx.listener(Self::edit))
            .on_action(cx.listener(Self::new_connection))
            .on_action(cx.listener(Self::duplicate))
            .on_action(cx.listener(Self::copy_url))
            .on_action(cx.listener(Self::ask_delete))
            .on_action(cx.listener(Self::confirm_delete))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::move_to_group))
            .on_action(cx.listener(Self::new_group))
            .on_action(cx.listener(Self::focus_search))
            .on_action(cx.listener(Self::clear_search))
            .on_action(cx.listener(Self::reveal_broken))
            .child(self.title_bar(p))
            .child(self.toolbar(p))
            .children(self.banners(p))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(
                        div()
                            .relative()
                            .h_full()
                            .flex_none()
                            .child(self.list(p, cx))
                            .when(self.editing.is_some(), |d| {
                                d.opacity(0.45)
                                    .child(div().id("list-disabled").absolute().inset_0().occlude())
                            }),
                    )
                    .child(match &self.editing {
                        Some((form, _)) => div()
                            .relative()
                            .flex_1()
                            .h_full()
                            .overflow_hidden()
                            .bg(color(p.panel))
                            .child(drafting_grid(theme.grid_line()))
                            .child(form.clone())
                            .into_any_element(),
                        None => self.detail(p, theme.grid_line()).into_any_element(),
                    }),
            )
            .when_some(deleting, |d, dialog| {
                d.child(dialog.render(&self.sheet_focus, p))
            })
            .when_some(self.prompt_sheet(p), |d, dialog| {
                d.child(dialog.render(&self.sheet_focus, p))
            })
    }
}
