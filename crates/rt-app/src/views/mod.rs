//! App views.

pub mod about;
pub mod audit;
pub mod connection_form;
pub mod connections;
pub mod schema_diff;
pub mod settings;
pub mod theme_demo;
pub mod widgets;
pub mod workspace;

use gpui_kit::*;

/// A window's root: the connections window, the main window, or a demo.
pub type OnFirstRender = Box<dyn FnOnce(&mut Window)>;

pub struct Main {
    pub view: AnyView,
    /// Runs once, at the first render (the offscreen snapshot hooks in here).
    pub on_first_render: Option<OnFirstRender>,
}

impl Render for Main {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(f) = self.on_first_render.take() {
            f(window);
        }
        // ⇥ / ⇧⇥: the window's tab order; a sheet keeps its own.
        let ring = crate::shell::theme::color(crate::shell::theme::Theme::get(cx).palette().focus);
        div()
            .id("window-root")
            .size_full()
            .relative()
            .key_context(crate::shell::actions::ROOT)
            // SQLite files dropped on any window open.
            .on_drop(|paths: &ExternalPaths, _, cx| open_files(paths.paths(), cx))
            .on_action(|_: &crate::shell::actions::FocusNext, window, cx| window.focus_next(cx))
            .on_action(|_: &crate::shell::actions::FocusPrevious, window, cx| window.focus_prev(cx))
            .child(self.view.clone())
            // Over the content, so the window's own grounds don't hide it.
            .child(
                div()
                    .id("drop-ring")
                    .absolute()
                    .inset_0()
                    .drag_over::<ExternalPaths>(move |s, _, _, _| s.border_2().border_color(ring)),
            )
    }
}

/// The app's two windows, found again by `connect` and `show_connections`.
#[derive(Default)]
struct Windows {
    /// The theme follows the system appearance (unset by `RT_APPEARANCE`).
    follow_system: bool,
    connections: Slot<connections::ConnectionsWindow>,
    settings: Slot<settings::SettingsWindow>,
    about: Slot<about::AboutWindow>,
    audit: Slot<audit::AuditWindow>,
    schema_diff: Slot<schema_diff::SchemaDiffWindow>,
    workspace: Slot<workspace::WorkspaceWindow>,
}

impl Global for Windows {}

/// Opens a window holding `view` (the native title bar hidden, traffic
/// lights inset).
pub fn open_window(
    title: &str,
    cx: &mut App,
    on_first_render: Option<OnFirstRender>,
    build: impl FnOnce(&mut Window, &mut App) -> AnyView,
) -> anyhow::Result<AnyWindowHandle> {
    open_window_sized(
        title,
        size(
            px(crate::shell::theme::metrics::WINDOW.0),
            px(crate::shell::theme::metrics::WINDOW.1),
        ),
        cx,
        on_first_render,
        build,
    )
}

/// As `open_window`, `window_size` big.
pub fn open_window_sized(
    title: &str,
    window_size: Size<Pixels>,
    cx: &mut App,
    on_first_render: Option<OnFirstRender>,
    build: impl FnOnce(&mut Window, &mut App) -> AnyView,
) -> anyhow::Result<AnyWindowHandle> {
    let bounds = Bounds::centered(None, window_size, cx);
    open_window_at(title, bounds, cx, on_first_render, build)
}

/// As `open_window`, at `bounds`.
fn open_window_at(
    title: &str,
    bounds: Bounds<Pixels>,
    cx: &mut App,
    on_first_render: Option<OnFirstRender>,
    build: impl FnOnce(&mut Window, &mut App) -> AnyView,
) -> anyhow::Result<AnyWindowHandle> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some(title.to_string().into()),
            appears_transparent: true,
            traffic_light_position: Some(point(
                px(crate::shell::theme::metrics::TRAFFIC_LIGHT_INSET),
                px(crate::shell::theme::metrics::TRAFFIC_LIGHT_INSET),
            )),
        }),
        ..Default::default()
    };
    let follow = cx.try_global::<Windows>().is_some_and(|w| w.follow_system);
    let handle = cx.open_window(options, |window, cx| {
        if follow {
            window
                .observe_window_appearance(|window, cx| {
                    let system = crate::shell::theme::Appearance::from_window(window.appearance());
                    let theme = crate::storage::settings::current(cx).theme;
                    crate::shell::theme::install(
                        crate::storage::settings::appearance(theme, system),
                        cx,
                    );
                    // Every window, not only the one that saw the change.
                    cx.refresh_windows();
                })
                .detach();
        }
        let view = build(window, cx);
        cx.new(|_| Main {
            view,
            on_first_render,
        })
    })?;
    Ok(handle.into())
}

/// The first window: `RT_VIEW` names a demo, otherwise the connections
/// window. `follow_system`: the theme follows the system appearance.
pub fn open_first(
    view: &str,
    follow_system: bool,
    on_first_render: Option<OnFirstRender>,
    cx: &mut App,
) -> anyhow::Result<()> {
    cx.set_global(Windows {
        follow_system,
        ..Default::default()
    });
    match view {
        "widgets" | "theme" => {
            let view = view.to_string();
            open_window("rust-table", cx, on_first_render, move |window, cx| {
                by_name(&view, window, cx)
            })?;
        }
        _ if restore_session(cx) => {}
        _ => open_connections(on_first_render, cx)?,
    }
    Ok(())
}

fn open_connections(on_first_render: Option<OnFirstRender>, cx: &mut App) -> anyhow::Result<()> {
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let handle = open_window("Connections", cx, on_first_render, {
        let slot = slot.clone();
        move |window, cx| {
            let w = connections::open_saved(window, cx);
            *slot.borrow_mut() = Some(w.downgrade());
            w.into()
        }
    })?;
    if let Some(w) = slot.borrow_mut().take() {
        cx.default_global::<Windows>().connections = Some((handle, w));
    }
    Ok(())
}

/// Puts `loaded` in use and follows later changes app-wide: the theme
/// (unless `RT_APPEARANCE` fixed it), the query timeout, every window
/// redrawn. Views read the rest where they use it.
pub fn install_settings(
    loaded: crate::storage::settings::Settings,
    broken: Option<std::path::PathBuf>,
    follow_system: bool,
    cx: &mut App,
) {
    cx.set_global(settings::Loaded { broken });
    cx.set_global(loaded);
    let apply = move |cx: &mut App| {
        let s = crate::storage::settings::current(cx).clone();
        if follow_system {
            let system = crate::shell::theme::Appearance::from_window(cx.window_appearance());
            let want = crate::storage::settings::appearance(s.theme, system);
            if crate::shell::theme::Theme::get(cx).appearance != want {
                crate::shell::theme::install(want, cx);
            }
        }
        if let Some(b) = cx.try_global::<crate::backend::Backend>() {
            b.service.set_query_timeout(s.timeout());
        }
        cx.refresh_windows();
    };
    apply(cx);
    cx.observe_global::<crate::storage::settings::Settings>(apply)
        .detach();
}

type Slot<V> = Option<(AnyWindowHandle, WeakEntity<V>)>;

/// The window a slot keeps, if it is still open and its view alive.
fn live<V: 'static>(kept: Slot<V>, cx: &App) -> Slot<V> {
    let (handle, view) = kept?;
    (view.upgrade().is_some() && cx.windows().contains(&handle)).then_some((handle, view))
}

/// A window there is one of: brought forward when open, else opened
/// `window_size` big with `build`'s view and kept in `slot`.
fn show_one<V: Render + 'static>(
    title: &str,
    window_size: Size<Pixels>,
    slot: fn(&mut Windows) -> &mut Slot<V>,
    build: fn(&mut Window, &mut Context<V>) -> V,
    cx: &mut App,
) {
    let kept = slot(cx.default_global::<Windows>()).clone();
    if let Some((handle, _)) = live(kept, cx) {
        let _ = handle.update(cx, |_, window, _| window.activate_window());
        return;
    }
    let made = std::rc::Rc::new(std::cell::RefCell::new(None));
    let opened = open_window_sized(title, window_size, cx, None, {
        let made = made.clone();
        move |window, cx| {
            let w = cx.new(|cx| build(window, cx));
            *made.borrow_mut() = Some(w.downgrade());
            w.into()
        }
    });
    match (opened, made.borrow_mut().take()) {
        (Ok(handle), Some(w)) => *slot(cx.default_global::<Windows>()) = Some((handle, w)),
        (Err(e), _) => tracing::error!("failed to open the {title} window: {e:#}"),
        _ => {}
    }
}

/// ⌘,: the Settings window, brought forward or opened.
pub fn show_settings(cx: &mut App) {
    show_one(
        "Settings",
        settings::window_size(),
        |w| &mut w.settings,
        settings::SettingsWindow::new,
        cx,
    );
}

/// Window › Audit Log, brought forward or opened; with `connection`, its
/// entries only, else every connection's. Read again either way.
pub fn show_audit(connection: Option<(rt_core::ConnectionId, String)>, cx: &mut App) {
    show_one(
        "Audit Log",
        audit::window_size(),
        |w| &mut w.audit,
        audit::AuditWindow::new,
        cx,
    );
    let kept = cx.try_global::<Windows>().and_then(|w| w.audit.clone());
    if let Some((_, view)) = live(kept, cx)
        && let Some(view) = view.upgrade()
    {
        view.update(cx, |w, cx| w.show_connection(connection, cx));
    }
}

/// File › Schema Diff…, brought forward or opened; with `source`, that
/// side chosen.
pub fn show_schema_diff(source: Option<crate::model::schema_diff::Side>, cx: &mut App) {
    show_one(
        "Schema Diff",
        schema_diff::window_size(),
        |w| &mut w.schema_diff,
        schema_diff::SchemaDiffWindow::new,
        cx,
    );
    let kept = cx
        .try_global::<Windows>()
        .and_then(|w| w.schema_diff.clone());
    if let (Some((_, view)), Some(side)) = (live(kept, cx), source)
        && let Some(view) = view.upgrade()
    {
        view.update(cx, |w, cx| w.choose(0, side, cx));
    }
}

/// The main window's connected connections, as schema diff sides: each
/// one's listed database and schema.
pub fn diff_sides(cx: &App) -> Vec<crate::model::schema_diff::Side> {
    let kept = cx.try_global::<Windows>().and_then(|w| w.workspace.clone());
    let Some((_, ws)) = live(kept, cx) else {
        return Vec::new();
    };
    ws.upgrade()
        .map(|ws| ws.read(cx).diff_sides())
        .unwrap_or_default()
}

/// Connection `id`'s handle in the main window, while it is connected.
pub fn connection_handle(
    id: rt_core::ConnectionId,
    cx: &App,
) -> Option<rt_service::ConnectionHandle> {
    let kept = cx.try_global::<Windows>().and_then(|w| w.workspace.clone());
    let (_, ws) = live(kept, cx)?;
    ws.upgrade()?.read(cx).connected_handle(id)
}

/// `text` in a new SQL tab of the main window's connection `id`, brought
/// forward; false when that connection isn't open there.
pub fn open_sql_on(id: rt_core::ConnectionId, name: &str, text: &str, cx: &mut App) -> bool {
    let kept = cx.try_global::<Windows>().and_then(|w| w.workspace.clone());
    let Some((handle, ws)) = live(kept, cx) else {
        return false;
    };
    let Some(ws) = ws.upgrade() else { return false };
    handle
        .update(cx, |_, window, cx| {
            let opened = ws.update(cx, |ws, cx| ws.open_sql_on(id, name, text, window, cx));
            if opened {
                window.activate_window();
            }
            opened
        })
        .unwrap_or(false)
}

/// rust-table › About rust-table, brought forward or opened.
pub fn show_about(cx: &mut App) {
    show_one(
        "About rust-table",
        about::window_size(),
        |w| &mut w.about,
        about::AboutWindow::new,
        cx,
    );
}

/// ⇧⌘O: the connections window, brought forward or opened again.
pub fn show_connections(cx: &mut App) {
    let kept = cx
        .try_global::<Windows>()
        .and_then(|w| w.connections.clone());
    match live(kept, cx) {
        Some((handle, _)) => {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
        }
        None => {
            if let Err(e) = open_connections(None, cx) {
                tracing::error!("failed to open the connections window: {e:#}");
            }
        }
    }
}

type MainWindow = (AnyWindowHandle, WeakEntity<workspace::WorkspaceWindow>);

/// Opens the main window, at `bounds` or centred.
fn main_window(bounds: Option<Bounds<Pixels>>, cx: &mut App) -> Option<MainWindow> {
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let build = {
        let slot = slot.clone();
        move |window: &mut Window, cx: &mut App| {
            let w = cx.new(|cx| workspace::WorkspaceWindow::new(window, cx));
            cx.subscribe(&w, |_, ev: &workspace::WorkspaceEvent, cx| match ev {
                workspace::WorkspaceEvent::Edit(id) => {
                    let id = *id;
                    cx.defer(move |cx| edit_connection(id, cx));
                }
            })
            .detach();
            *slot.borrow_mut() = Some(w.downgrade());
            AnyView::from(w)
        }
    };
    let opened = match bounds {
        Some(b) => open_window_at("rust-table", b, cx, None, build),
        None => open_window("rust-table", cx, None, build),
    };
    let (Ok(handle), Some(w)) = (opened, slot.borrow_mut().take()) else {
        tracing::error!("failed to open the main window");
        return None;
    };
    cx.default_global::<Windows>().workspace = Some((handle, w.clone()));
    Some((handle, w))
}

/// Reopens the main window as it was left;
/// `false` with nothing to reopen.
fn restore_session(cx: &mut App) -> bool {
    let Some(store) = cx.try_global::<crate::storage::store::Store>().cloned() else {
        return false;
    };
    let Ok(state) = store.load_state() else {
        return false;
    };
    // Read only: a broken file stays for the connections window to report.
    let saved = store.peek_connections().connections;
    let session = state.value.session;
    let open: Vec<_> = session
        .open
        .iter()
        .filter_map(|s| {
            let cfg = saved.iter().find(|c| c.id == s.id)?;
            match &cfg.endpoint {
                rt_core::Endpoint::File(f) if !f.exists() => None,
                _ => Some((cfg.clone(), s.clone())),
            }
        })
        .collect();
    if open.is_empty() {
        return false;
    }
    let current = session
        .current
        .and_then(|i| session.open.get(i))
        .map(|s| s.id);
    // Not where no display is any more: centred instead.
    let bounds = session
        .bounds
        .map(|[x, y, w, h]| Bounds::new(point(px(x), px(y)), size(px(w), px(h))))
        .filter(|b| {
            b.size.width >= px(crate::shell::theme::metrics::WINDOW_MIN.0)
                && b.size.height >= px(crate::shell::theme::metrics::WINDOW_MIN.1)
                && cx.displays().iter().any(|d| d.bounds().intersects(b))
        });
    let Some((handle, ws)) = main_window(bounds, cx) else {
        return false;
    };
    let _ = handle.update(cx, |_, window, cx| {
        if let Some(ws) = ws.upgrade() {
            ws.update(cx, |ws, cx| {
                for (cfg, saved) in open {
                    ws.restore(cfg, saved, window, cx);
                }
                if let Some(id) = current {
                    ws.show_connection(id, cx);
                }
            });
        }
    });
    true
}

/// Opens each SQLite file in `paths` as a connection; other files
/// are ignored.
pub fn open_files(paths: &[std::path::PathBuf], cx: &mut App) {
    let saved = cx
        .try_global::<crate::storage::store::Store>()
        .map(|s| s.peek_connections())
        .unwrap_or_default();
    let safe = crate::storage::settings::current(cx).safe_mode.local;
    for path in paths {
        if crate::model::connections::connection_list::is_sqlite_file(path) {
            connect(
                crate::model::connections::connection_list::for_file(path, &saved, safe),
                cx,
            );
        }
    }
}

/// Connect: the main window (opened if needed) gets the connection's tab.
pub fn connect(cfg: rt_core::ConnectionConfig, cx: &mut App) {
    let kept = cx.try_global::<Windows>().and_then(|w| w.workspace.clone());
    let (handle, ws) = match live(kept, cx) {
        Some(found) => found,
        None => match main_window(None, cx) {
            Some(opened) => opened,
            None => return,
        },
    };
    let _ = handle.update(cx, |_, window, cx| {
        window.activate_window();
        if let Some(ws) = ws.upgrade() {
            ws.update(cx, |ws, cx| ws.connect(cfg, window, cx));
        }
    });
}

/// A profile saved in the connections window: the main window's
/// connection that uses it takes the change.
pub fn profile_saved(cfg: rt_core::ConnectionConfig, cx: &mut App) {
    let kept = cx.try_global::<Windows>().and_then(|w| w.workspace.clone());
    if let Some((handle, ws)) = live(kept, cx) {
        let _ = handle.update(cx, |_, window, cx| {
            if let Some(ws) = ws.upgrade() {
                ws.update(cx, |ws, cx| ws.profile_saved(cfg, window, cx));
            }
        });
    }
}

/// ⌘N from any window: the connections window, brought forward or opened,
/// with a new connection's form.
pub fn new_connection(cx: &mut App) {
    in_connections(cx, |w, window, cx| w.start_editing(true, window, cx));
}

/// Edit connection (after a failed connect): the connections window with
/// that connection's form open.
fn edit_connection(id: rt_core::ConnectionId, cx: &mut App) {
    in_connections(cx, move |w, window, cx| w.edit_connection(id, window, cx));
}

/// Runs `f` on the connections window, brought forward or opened first.
fn in_connections(
    cx: &mut App,
    f: impl FnOnce(
        &mut connections::ConnectionsWindow,
        &mut Window,
        &mut Context<connections::ConnectionsWindow>,
    ),
) {
    show_connections(cx);
    let Some((handle, w)) = cx
        .try_global::<Windows>()
        .and_then(|w| w.connections.clone())
    else {
        return;
    };
    let _ = handle.update(cx, |_, window, cx| {
        if let Some(w) = w.upgrade() {
            w.update(cx, |w, cx| f(w, window, cx));
        }
    });
}

/// For a window's root, which takes the focus when nothing in it has it:
/// a click on blank space (nothing there takes the focus itself) leaves
/// the focus where it is, as on macOS, rather than moving it from the
/// grid or the editor to the root. GPUI
/// runs the root's own focus-on-click after this, and skips it here.
pub(crate) fn blank_click_keeps_focus(
    root: &FocusHandle,
) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    let root = root.clone();
    move |_, window, cx| {
        if root.contains_focused(window, cx) && !root.is_focused(window) {
            window.prevent_default();
        }
    }
}

/// Shows each secret the service asks for in the connections window,
/// brought forward or opened first (DESIGN "Password prompt"): a connect
/// from a workspace, or a restored session's, must not wait on a sheet in
/// a window that is hidden or not open. A request that can't be shown is
/// dropped, which answers "no password given".
pub fn route_prompts(cx: &mut App) {
    let Some(prompts) = cx
        .try_global::<crate::backend::Backend>()
        .map(crate::backend::Backend::prompts)
    else {
        return;
    };
    cx.spawn(async move |cx| {
        while let Ok(request) = prompts.recv().await {
            cx.update(|cx| in_connections(cx, move |w, window, cx| w.ask(request, window, cx)));
        }
    })
    .detach();
}

/// Makes `w`, in `handle`, the connections window (tests build their own).
pub fn keep_connections(
    handle: AnyWindowHandle,
    w: &Entity<connections::ConnectionsWindow>,
    cx: &mut App,
) {
    cx.default_global::<Windows>().connections = Some((handle, w.downgrade()));
}

/// `RT_VIEW`: `theme`, `widgets`; anything else is the connections window.
pub fn by_name(name: &str, window: &mut Window, cx: &mut App) -> AnyView {
    match name {
        "widgets" => cx.new(|cx| widgets::Widgets::new(window, cx)).into(),
        "theme" => cx.new(|_| theme_demo::ThemeDemo).into(),
        _ => connections::open_saved(window, cx).into(),
    }
}
