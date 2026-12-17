//! Offscreen snapshots of views in both themes: a headless
//! app with the platform's text system and GPUI's Metal headless renderer,
//! so they need no display and run in CI. `RT_SNAPSHOTS=<dir>` writes
//! `<name>-film.png` and `<name>-print.png`.
//!
//! `harness = false`: the Mac platform must be created on the main thread,
//! and libtest runs tests on threads of its own.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::platform::{current_headless_renderer, current_platform};
use gpui_kit::{AnyView, App, AppContext as _, HeadlessAppContext, Render, Size, Window, px, size};

use rt_app::model::connections::connection_form::Field;
use rt_app::shell::theme::{self, Appearance};
use rt_app::storage::store::{Connections, Store};
use rt_app::views::connections::ConnectionsWindow;
use rt_app::{shell::fonts, views};
use rt_core::{
    ConnectionConfig, ConnectionId, Endpoint, Engine, EnvTag, SafeMode, SecretRef, SshAuth,
    SshConfig, TlsConfig, TlsMode,
};

#[path = "snapshots/audit.rs"]
mod audit;
#[path = "snapshots/connections.rs"]
mod connections;
#[path = "snapshots/documents.rs"]
mod documents;
#[path = "snapshots/edits.rs"]
mod edits;
#[path = "snapshots/grid.rs"]
mod grid;
#[path = "snapshots/overview.rs"]
mod overview;
#[path = "snapshots/schema_diff.rs"]
mod schema_diff;
#[path = "snapshots/sql.rs"]
mod sql;
#[path = "snapshots/transfer.rs"]
mod transfer;
#[path = "snapshots/users.rs"]
mod users;
#[path = "snapshots/workspace.rs"]
mod workspace;

use audit::audit_flow;
use connections::{
    connections_flow, form_flow, open_files_flow, session_flow, settings_flow, test_flow,
    unreadable_flow,
};
use documents::documents_flow;
use edits::{confirm_flow, edit_flow, transaction_flow};
use grid::{grid_flow, paging_flow};
use overview::overview_flow;
use schema_diff::schema_diff_flow;
use sql::{run_flow, sql_editor_flow};
use transfer::{export_flow, import_flow};
use users::users_flow;
use workspace::{keyboard_flow, menus_check, switch_flow, workspace_flow};

fn headless(appearance: Appearance) -> HeadlessAppContext {
    let mut cx = HeadlessAppContext::with_platform(
        current_platform(true).text_system(),
        Arc::new(rt_app::shell::assets::AppAssets),
        current_headless_renderer,
    );
    cx.update(|cx| {
        gpui_kit::init(cx);
        fonts::load(cx).unwrap();
        theme::install(appearance, cx);
        rt_app::shell::actions::bind_keys(cx);
    });
    cx
}

/// Renders `build`'s view at `window` size in both themes; returns the PNG
/// paths (none unless `RT_SNAPSHOTS` is set, but the views always render).
fn both_themes<V: Render + 'static>(
    name: &str,
    window: Size<gpui_kit::Pixels>,
    build: impl Fn(&mut Window, &mut App) -> gpui_kit::Entity<V>,
) -> Vec<PathBuf> {
    let dir = std::env::var_os("RT_SNAPSHOTS").map(PathBuf::from);
    let mut written = Vec::new();
    for (appearance, suffix) in [(Appearance::Film, "film"), (Appearance::Print, "print")] {
        let mut cx = headless(appearance);
        let handle = cx
            .open_window(window, |window, cx| {
                let view: AnyView = build(window, cx).into();
                cx.new(|_| views::Main {
                    view,
                    on_first_render: None,
                })
            })
            .unwrap();
        cx.run_until_parked();
        // Draw, let async work (highlighting, focus) land, draw again.
        for _ in 0..3 {
            cx.update_window(handle.into(), |_, window, _| window.refresh())
                .unwrap();
            cx.run_until_parked();
        }
        let image = cx.capture_screenshot(handle.into()).unwrap();
        assert!(image.width() > 0 && image.height() > 0);
        if let Some(dir) = &dir {
            std::fs::create_dir_all(dir).unwrap();
            let path = dir.join(format!("{name}-{suffix}.png"));
            image.save(&path).unwrap();
            written.push(path);
        }
    }
    written
}

/// Sample connections.
fn sample() -> Connections {
    let conn = |name: &str, group: &str, env, engine, endpoint| ConnectionConfig {
        id: ConnectionId::new(),
        name: name.into(),
        group: Some(group.into()),
        engine,
        env,
        safe_mode: SafeMode::Off,
        endpoint,
        user: Some("andy_ro".into()),
        database: Some("fleet".into()),
        secret: SecretRef::Keychain,
        tls: TlsConfig::default(),
        ssh: None,
        startup_sql: None,
        keep_audit_values: false,
        deny_file_access: false,
        mongo: Default::default(),
    };
    let tcp = |host: &str, port| Endpoint::Tcp {
        host: host.into(),
        port,
    };
    let mut orders = conn(
        "fleet-orders",
        "Fleet",
        EnvTag::Production,
        Engine::Postgres,
        tcp("pg-primary.fleet.internal", 5432),
    );
    orders.safe_mode = SafeMode::ConfirmWrites;
    orders.tls = TlsConfig {
        mode: TlsMode::VerifyFull,
        ca_file: Some("~/.certs/fleet-ca.pem".into()),
        ..Default::default()
    };
    orders.ssh = Some(SshConfig {
        host: "bastion.fleet.internal".into(),
        port: 22,
        user: "andy".into(),
        auth: SshAuth::Agent,
        secret: SecretRef::None,
        use_system_ssh: false,
    });
    let mut c = Connections::default();
    c.upsert(orders);
    c.upsert(conn(
        "billing",
        "Fleet",
        EnvTag::Production,
        Engine::MySql,
        tcp("db-billing-1.internal", 3306),
    ));
    c.upsert(conn(
        "fleet-orders",
        "Staging",
        EnvTag::Staging,
        Engine::Postgres,
        tcp("stg-pg.fleet.internal", 5432),
    ));
    c.upsert(conn(
        "fleet_dev",
        "Local",
        EnvTag::Local,
        Engine::Postgres,
        tcp("localhost", 5432),
    ));
    let mut lite = conn(
        "analytics.sqlite",
        "Local",
        EnvTag::Development,
        Engine::Sqlite,
        Endpoint::File("/Users/me/data/analytics.sqlite".into()),
    );
    lite.user = None;
    lite.database = None;
    c.upsert(lite);
    c.upsert(conn(
        "wordpress",
        "Local",
        EnvTag::Testing,
        Engine::MySql,
        tcp("localhost", 3307),
    ));
    c
}

fn connections(
    conns: Connections,
    broken: Option<PathBuf>,
    then: fn(&mut ConnectionsWindow, &mut Window, &mut gpui_kit::Context<ConnectionsWindow>),
) -> impl Fn(&mut Window, &mut App) -> gpui_kit::Entity<ConnectionsWindow> {
    move |window, cx| {
        let (conns, broken) = (conns.clone(), broken.clone());
        cx.new(|cx| {
            let mut w = ConnectionsWindow::new(conns, broken, None, None, window, cx);
            then(&mut w, window, cx);
            w
        })
    }
}

const WINDOW: (f32, f32) = (1100., 700.);

type Shot = fn() -> Vec<PathBuf>;

/// Runs the app until `done` holds (the service answers from its own
/// threads), for at most 20 s.
fn wait_for(
    cx: &mut HeadlessAppContext,
    what: &str,
    done: &dyn Fn(&mut HeadlessAppContext) -> bool,
) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(
            std::time::Instant::now() < until,
            "timed out waiting for {what}"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// A 700-row table paged through the real app on SQLite, and on
/// Postgres 17 and MySQL 8.4 when their URLs are set: first page in key
/// order, next, jump, the exact count, previous.
/// JSON text without the whitespace between tokens.
fn squeeze(json: &str) -> String {
    let (mut out, mut quoted, mut escaped) = (String::new(), false, false);
    for c in json.chars() {
        if quoted {
            quoted = escaped || c != '"';
            escaped = !escaped && c == '\\';
        } else if c == '"' {
            quoted = true;
        } else if c.is_whitespace() {
            continue;
        }
        out.push(c);
    }
    out
}

/// The window as it is now, saved to `RT_SNAPSHOTS/{name}.png` when set.
fn shot(
    cx: &mut HeadlessAppContext,
    handle: gpui_kit::AnyWindowHandle,
    name: &str,
) -> Option<PathBuf> {
    for _ in 0..3 {
        cx.update_window(handle, |_, window, _| window.refresh())
            .unwrap();
        cx.run_until_parked();
    }
    let image = cx.capture_screenshot(handle).unwrap();
    let dir = PathBuf::from(std::env::var_os("RT_SNAPSHOTS")?);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{name}.png"));
    image.save(&path).unwrap();
    Some(path)
}

/// A file SQLite connection in `dir` (made empty), then Postgres 17 and
/// MySQL 8.4 where their `RT_TEST_*` URLs are set, each with its password;
/// all copies of the sample Production profile with `mode`.
fn flow_configs(
    dir: &std::path::Path,
    flow: &str,
    mode: SafeMode,
) -> Vec<(ConnectionConfig, Option<String>)> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    let file = dir.join("p.sqlite");
    std::fs::write(&file, b"").unwrap();
    let mut configs = Vec::new();
    let mut lite = sample().connections[0].clone();
    lite.engine = Engine::Sqlite;
    lite.endpoint = Endpoint::File(file);
    lite.user = None;
    lite.database = None;
    lite.secret = SecretRef::None;
    lite.ssh = None;
    lite.safe_mode = mode;
    configs.push((lite, None));
    for (engine, var) in [
        (Engine::Postgres, "RT_TEST_PG17"),
        (Engine::MySql, "RT_TEST_MYSQL84"),
    ] {
        let Some(url) = rt_testutil::url(var) else {
            println!("{flow}: {var} unset, skipping {}", engine.info().name);
            continue;
        };
        let (user, host, port, password) = url_parts(&url);
        let mut cfg = sample().connections[0].clone();
        cfg.engine = engine;
        cfg.endpoint = Endpoint::Tcp { host, port };
        cfg.user = Some(user);
        cfg.database = (engine == Engine::Postgres).then(|| "postgres".to_string());
        cfg.tls = TlsConfig::default();
        cfg.ssh = None;
        cfg.secret = SecretRef::AskEveryTime;
        cfg.safe_mode = mode;
        configs.push((cfg, Some(password)));
    }
    configs
}

/// Keys typed into the focused element: "cmd-enter", "shift-s", "space".
fn press(cx: &mut HeadlessAppContext, handle: gpui_kit::AnyWindowHandle, keys: &[&str]) {
    for k in keys {
        // `parse` takes a `&'static str`.
        let k: &'static str = Box::leak(k.to_string().into_boxed_str());
        let k = gpui_kit::Keystroke::parse(k).unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.refresh();
            window.dispatch_keystroke(k, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }
}

/// The grid alone on its ground.
struct GridShot {
    table: gpui_kit::Entity<
        gpui_kit::component::table::TableState<rt_app::components::data_grid::DataGrid>,
    >,
    /// The grid's width, when not the window's.
    width: Option<f32>,
}

impl Render for GridShot {
    fn render(
        &mut self,
        _: &mut Window,
        cx: &mut gpui_kit::Context<Self>,
    ) -> impl gpui_kit::IntoElement {
        use gpui_kit::prelude::FluentBuilder as _;
        use gpui_kit::{ParentElement as _, Styled as _};
        let p = theme::Theme::get(cx).palette();
        gpui_kit::div()
            .size_full()
            .bg(theme::color(p.panel))
            .text_color(theme::color(p.ink))
            .font(fonts::ui(gpui_kit::FontWeight::NORMAL))
            .text_size(px(theme::type_scale::BODY))
            .child(
                gpui_kit::div()
                    .h_full()
                    .map(|d| match self.width {
                        Some(w) => d.w(px(w)),
                        None => d.w_full(),
                    })
                    .child(rt_app::components::data_grid::grid(&self.table)),
            )
    }
}

/// An orders page: a key, numbers, NULL beside empty text, line breaks and
/// tabs, binary, a cut value.
/// `orders_page`'s columns with their types (the filter bar's columns).
fn pg_dialect() -> rt_sql::Dialect {
    rt_sql::Dialect::for_server(&rt_core::ServerInfo {
        product: rt_core::Product::Postgres,
        version: rt_core::Version::new(17, 2, 0),
    })
    .unwrap()
}

/// `orders` as the catalog reads it: a key, a foreign key, an index, a
/// check and a trigger.
fn orders_schema() -> rt_core::TableSchema {
    use rt_core::*;
    let column = |(name, ty): (String, ColumnType)| Column {
        nullable: !["id", "customer", "status", "total"].contains(&name.as_str()),
        default: match name.as_str() {
            "status" => Some("'new'::order_status".into()),
            "total" => Some("0".into()),
            _ => None,
        },
        identity: (name == "id").then_some(Identity::ByDefault),
        generated: false,
        comment: (name == "notes").then(|| "Driver instructions".into()),
        enum_labels: if name == "status" {
            ["pending", "paid", "shipped", "cancelled"]
                .map(String::from)
                .to_vec()
        } else {
            Vec::new()
        },
        name,
        ty,
    };
    TableSchema {
        table: TableRef::in_schema("public", "orders"),
        kind: TableKind::Table,
        columns: orders_types().into_iter().map(column).collect(),
        primary_key: Some(vec!["id".into()]),
        primary_key_name: None,
        unique_keys: vec![],
        indexes: vec![Index {
            name: "orders_shipped_at_idx".into(),
            columns: vec!["shipped_at DESC".into()],
            key: None,
            unique: false,
            method: Some("btree".into()),
            predicate: Some("shipped_at IS NOT NULL".into()),
        }],
        foreign_keys: vec![ForeignKey {
            name: Some("orders_customer_fkey".into()),
            columns: vec!["customer".into()],
            references: TableRef::in_schema("public", "customers"),
            referenced_columns: vec!["name".into()],
            on_update: Some("CASCADE".into()),
            on_delete: None,
        }],
        checks: vec![Check {
            name: Some("orders_total_check".into()),
            expression: "total >= 0::numeric".into(),
        }],
        exclusions: vec![],
        comment: None,
        triggers: vec![Trigger {
            name: "orders_touch".into(),
            timing: "BEFORE".into(),
            events: vec!["UPDATE".into()],
        }],
    }
}

fn orders_types() -> Vec<(String, rt_core::ColumnType)> {
    use rt_core::TypeCategory::*;
    [
        ("id", "int8", Numeric),
        ("customer", "text", Text),
        ("status", "order_status", Enum),
        ("total", "numeric(12,2)", Numeric),
        ("shipped_at", "timestamptz", DateTime),
        ("notes", "text", Text),
    ]
    .into_iter()
    .map(|(n, t, category)| {
        (
            n.to_string(),
            rt_core::ColumnType {
                engine_name: t.into(),
                category,
            },
        )
    })
    .collect()
}

fn orders_page(n: usize) -> rt_app::components::data_grid::GridData {
    use rt_core::{ColumnMeta, ColumnType, TypeCategory, Value};
    let col = |name: &str, ty: &str, category, key| {
        rt_app::model::grid::GridColumn::from_meta(
            &ColumnMeta {
                name: name.into(),
                ty: ColumnType {
                    engine_name: ty.into(),
                    category,
                },
                origin: None,
                nullable: None,
            },
            key,
        )
    };
    let columns = vec![
        col("id", "int8", TypeCategory::Numeric, true),
        col("customer", "text", TypeCategory::Text, false),
        col("status", "order_status", TypeCategory::Enum, false),
        col("total", "numeric(12,2)", TypeCategory::Numeric, false),
        col("shipped_at", "timestamptz", TypeCategory::DateTime, false),
        col("notes", "text", TypeCategory::Text, false),
        col("label", "bytea", TypeCategory::Binary, false),
    ];
    let t = Value::text;
    let customers = [
        "Harbour Freight Co",
        "Ngata Logistics",
        "Southern Cross Haulage",
        "Kea Couriers",
    ];
    let statuses = ["paid", "shipped", "pending", "cancelled"];
    let rows = (0..n)
        .map(|i| {
            vec![
                t(&(10_480 + i).to_string()),
                t(customers[i % 4]),
                t(statuses[i % 4]),
                t(&format!("{}.{:02}", 120 + i * 37, (i * 13) % 100)),
                if i % 4 == 2 {
                    Value::Null
                } else {
                    t(&format!(
                        "2026-12-{:02} 09:{:02}:00+13",
                        1 + i % 6,
                        (i * 7) % 60
                    ))
                },
                match i % 5 {
                    0 => t(""),
                    1 => t("Leave at depot\nGate code 4412"),
                    2 => Value::Null,
                    3 => t("Fragile\tstack ≤ 3"),
                    _ => Value::Truncated {
                        prefix:
                            "Customer asked to combine with the next delivery and to call ahead"
                                .into(),
                        total_len: 4000,
                    },
                },
                Value::Bytes(std::sync::Arc::from(&[0xDE, 0xAD, 0xBE, 0xEF, i as u8][..])),
            ]
        })
        .collect();
    rt_app::components::data_grid::GridData { columns, rows }
}

/// A fleet database's objects, as the catalog lists them.
fn fleet_objects() -> Vec<rt_core::DbObject> {
    use rt_core::ObjectKind::*;
    let o = |schema: &str, name: &str, kind, table: Option<&str>| rt_core::DbObject {
        schema: Some(schema.into()),
        name: name.into(),
        kind,
        table: table.map(str::to_string),
        estimated_rows: None,
    };
    let mut all = vec![
        o("public", "orders_by_depot_lines", MaterializedView, None),
        o("public", "late_shipments", View, None),
        o("public", "touch_updated_at", Function, None),
        o("public", "close_route", Procedure, None),
        o("public", "orders_touch", Trigger, Some("orders")),
        o("audit", "order_log", Table, None),
    ];
    for t in [
        "customers",
        "depots",
        "drivers",
        "invoices",
        "order_lines",
        "orders",
        "orders_archive_lines",
        "routes",
        "shipments",
        "stops",
        "vehicles",
    ] {
        all.push(o("public", t, Table, None));
    }
    all
}

/// The main window's workspace view.
fn workspace_view(
    cx: &mut HeadlessAppContext,
    handle: gpui_kit::AnyWindowHandle,
) -> gpui_kit::Entity<rt_app::views::workspace::WorkspaceWindow> {
    cx.update_window(handle, |root, _, cx| {
        let main: gpui_kit::Entity<views::Main> = root.downcast().unwrap();
        main.read(cx).view.clone().downcast().unwrap()
    })
    .unwrap()
}

/// `(user, host, port, password)` of a test URL.
fn url_parts(url: &str) -> (String, String, u16, String) {
    let (_, rest) = url.split_once("://").unwrap();
    let (login, addr) = rest.split_once('@').unwrap();
    let (user, password) = login.split_once(':').unwrap();
    let addr = addr.split('/').next().unwrap();
    let (host, port) = addr.rsplit_once(':').unwrap();
    (
        user.into(),
        host.into(),
        port.parse().unwrap(),
        password.into(),
    )
}

fn main() {
    let shots: [(&str, Shot); 34] = [
        ("session-flow", session_flow),
        ("open-files-flow", open_files_flow),
        ("keyboard-flow", keyboard_flow),
        ("menus", menus_check),
        ("workspace-flow", workspace_flow),
        ("settings-flow", settings_flow),
        ("export-flow", export_flow),
        ("import-flow", import_flow),
        ("edit-flow", edit_flow),
        ("switch-flow", switch_flow),
        ("grid-flow", grid_flow),
        ("paging-flow", paging_flow),
        ("confirm-flow", confirm_flow),
        ("transaction-flow", transaction_flow),
        ("sql-editor-flow", sql_editor_flow),
        ("run-flow", run_flow),
        ("overview-flow", overview_flow),
        ("users-flow", users_flow),
        ("audit-flow", audit_flow),
        ("schema-diff-flow", schema_diff_flow),
        ("documents-flow", documents_flow),
        ("grid", || {
            let short = gpui_kit::size(px(WINDOW.0), px(520.));
            both_themes("grid", short, |window, cx| {
                let table = rt_app::components::data_grid::DataGrid::state(
                    orders_page(24),
                    Default::default(),
                    None,
                    window,
                    cx,
                );
                // A range of cells (active at the bottom right).
                table.update(cx, |t, _| {
                    let s = t.delegate_mut().selection_mut();
                    s.click_cell(rt_app::model::grid::Pos { row: 1, col: 1 }, false);
                    s.click_cell(rt_app::model::grid::Pos { row: 3, col: 3 }, true);
                });
                // Two sort keys, so each arrow shows its position.
                let by = |column: &str, descending| rt_sql::browse::SortKey {
                    column: column.into(),
                    descending,
                };
                rt_app::components::data_grid::set_sort(
                    &table,
                    vec![by("status", false), by("total", true)],
                    cx,
                );
                cx.new(|_| GridShot { table, width: None })
            })
        }),
        ("workspace", || {
            use rt_app::model::workspace::{Activity, Loaded, ObjectKind, State};
            use rt_app::views::workspace::WorkspaceWindow;
            let size = size(px(WINDOW.0), px(WINDOW.1));
            let pg = || rt_core::ServerInfo {
                product: rt_core::Product::Postgres,
                version: rt_core::Version {
                    major: 16,
                    minor: 4,
                    patch: 0,
                },
            };
            let conns = sample().connections;
            let (prod, staging, local, lite) = (
                conns[0].clone(),
                conns[2].clone(),
                conns[3].clone(),
                conns[4].clone(),
            );
            let connected = move |n| State::Connected {
                handle: rt_service::ConnectionHandle(n),
                server: pg(),
            };
            both_themes("workspace", size, move |window, cx| {
                let (prod, staging, local, lite) =
                    (prod.clone(), staging.clone(), local.clone(), lite.clone());
                cx.new(|cx| {
                    let mut w = WorkspaceWindow::new(window, cx);
                    for (i, c) in [staging, local, lite].into_iter().enumerate() {
                        w.insert(c, connected(i as u64 + 2), cx);
                    }
                    // The chrome is production's only while it's shown.
                    assert!(!w.production_shown());
                    w.insert(prod, connected(1), cx);
                    assert!(w.production_shown());
                    w.open_object(ObjectKind::Table, Some("public".into()), "customers", cx);
                    w.open_object(ObjectKind::Table, Some("public".into()), "orders", cx);
                    w.open_object(
                        ObjectKind::View,
                        Some("public".into()),
                        "late_shipments",
                        cx,
                    );
                    w.open_object(ObjectKind::Table, Some("public".into()), "orders", cx);
                    w.set_catalog(Loaded::Ready(fleet_objects()), cx);
                    w.select_object("orders", cx);
                    w.set_activity(
                        Activity::Running {
                            job: rt_service::JobId(1),
                            sql: "SELECT * FROM \"public\".\"orders\" LIMIT 300".into(),
                            phase: rt_app::model::workspace::Phase::Running {
                                since: std::time::Instant::now(),
                            },
                        },
                        cx,
                    );
                    w
                })
            });
            // The filter bar editing two filters, the same applied as
            // chips with a sort, and a filter nothing matches.
            for (name, state) in [
                ("workspace-filters", 0),
                ("workspace-filtered", 1),
                ("workspace-no-match", 2),
                // Raw SQL refusing two statements, then a condition
                // applied as its chip.
                ("workspace-raw-refused", 3),
                ("workspace-raw-filtered", 4),
                // A raw condition nothing matches.
                ("workspace-raw-no-match", 5),
            ] {
                let prod = sample().connections[0].clone();
                both_themes(name, size, move |window, cx| {
                    let prod = prod.clone();
                    cx.new(|cx| {
                        let mut w = WorkspaceWindow::new(window, cx);
                        w.insert(prod, connected(1), cx);
                        w.set_catalog(Loaded::Ready(fleet_objects()), cx);
                        w.open_object(ObjectKind::Table, Some("public".into()), "orders", cx);
                        w.select_object("orders", cx);
                        let pager = |rows| rt_app::model::grid::pager::Pager {
                            size: rt_app::model::grid::pager::PAGE_SIZE,
                            page: 0,
                            estimate: None,
                            count: rt_app::model::grid::pager::Count::Unknown,
                            rows: Some(rows),
                        };
                        let total = rt_sql::browse::SortKey {
                            column: "total".into(),
                            descending: true,
                        };
                        w.show_rows(
                            orders_page(24),
                            pager(24),
                            vec![total.clone()],
                            orders_types(),
                            window,
                            cx,
                        );
                        let bar = w.filter_bar(window, cx).unwrap();
                        bar.update(cx, |b, cx| {
                            use rt_sql::filter::Op;
                            b.open_editor(window, cx);
                            b.set_column(0, 2, cx);
                            b.set_op(0, Op::In, cx);
                            b.set_values(0, &["paid, shipped"], window, cx);
                            let l = b.add_line(window, cx);
                            b.set_column(l, 3, cx);
                            b.set_op(l, Op::Between, cx);
                            b.set_values(l, &["100", "500"], window, cx);
                            if state == 2 {
                                b.set_values(l, &["100000", "200000"], window, cx);
                            }
                            b.apply(cx);
                            if state >= 3 {
                                b.toggle_raw(window, cx);
                                let text = if state == 3 {
                                    "status = 'paid'; DELETE FROM orders"
                                } else if state == 5 {
                                    "total > 100000 AND status IN ('paid', 'shipped', 'pending')"
                                } else {
                                    "total > 100 AND status IN ('paid', 'shipped')"
                                };
                                let f = b.raw_field(window, cx);
                                f.update(cx, |f, cx| f.set_value(text, window, cx));
                                b.apply(cx);
                            }
                            if state == 1 || state == 2 || state >= 4 {
                                b.close_editor(cx);
                                b.set_sorted(Some("Sorted by total ↓".into()));
                            }
                        });
                        if state == 2 || state == 5 {
                            let empty = rt_app::components::data_grid::GridData {
                                columns: orders_page(0).columns,
                                rows: Vec::new(),
                            };
                            w.show_rows(empty, pager(0), vec![total], orders_types(), window, cx);
                        }
                        w
                    })
                });
            }
            // A table's page with its pager.
            let conns = sample().connections;
            let prod = conns[0].clone();
            both_themes("workspace-table", size, move |window, cx| {
                let prod = prod.clone();
                cx.new(|cx| {
                    let mut w = WorkspaceWindow::new(window, cx);
                    w.insert(prod, connected(1), cx);
                    w.set_catalog(Loaded::Ready(fleet_objects()), cx);
                    w.open_object(ObjectKind::Table, Some("public".into()), "orders", cx);
                    w.select_object("orders", cx);
                    let pager = rt_app::model::grid::pager::Pager {
                        size: rt_app::model::grid::pager::PAGE_SIZE,
                        page: 1,
                        estimate: Some(48_210),
                        count: rt_app::model::grid::pager::Count::Unknown,
                        rows: Some(300),
                    };
                    let id = rt_sql::browse::SortKey {
                        column: "id".into(),
                        descending: false,
                    };
                    w.show_rows(orders_page(24), pager, vec![id], orders_types(), window, cx);
                    w.set_activity(
                        Activity::Done {
                            sql: "SELECT * FROM \"public\".\"orders\" ORDER BY \"id\" LIMIT 300 OFFSET 300".into(),
                            took: std::time::Duration::from_millis(41),
                        },
                        cx,
                    );
                    w
                })
            });
            // The row detail panel on the third row, then the cell
            // viewer on a JSON value and on a binary one.
            for (name, viewer) in [
                ("workspace-row-detail", None),
                ("cell-viewer-json", Some(5)),
                ("cell-viewer-binary", Some(6)),
                ("cell-viewer-cut", Some(4)),
            ] {
                let prod = sample().connections[0].clone();
                both_themes(name, size, move |window, cx| {
                    let prod = prod.clone();
                    cx.new(|cx| {
                        let mut w = WorkspaceWindow::new(window, cx);
                        w.insert(prod, connected(1), cx);
                        w.set_catalog(Loaded::Ready(fleet_objects()), cx);
                        w.open_object(ObjectKind::Table, Some("public".into()), "orders", cx);
                        w.select_object("orders", cx);
                        let mut data = orders_page(24);
                        data.rows[2][5] = rt_core::Value::text(
                            r#"{"leave_at":"depot 4","attempts":[{"at":"2026-12-02T09:07:00+13:00","ok":false},{"at":"2026-12-03T10:15:00+13:00","ok":true}],"weight_kg":12.500,"weight_kg":12.75,"ref":90071992547409931}"#,
                        );
                        if name == "cell-viewer-cut" {
                            // A 5 MB delivery note, cut for the grid.
                            let line = "Deliver to the loading dock at the rear of the depot; ring the bell twice and wait for the forklift. ";
                            data.columns[4].name = "instructions".into();
                            data.columns[4].hint = "text".into();
                            data.columns[4].align = rt_app::model::grid::Align::Left;
                            data.rows[2][4] = rt_core::Value::Truncated {
                                prefix: line.repeat(40).into(),
                                total_len: 5_242_880,
                            };
                        }
                        let pager = rt_app::model::grid::pager::Pager {
                            size: rt_app::model::grid::pager::PAGE_SIZE,
                            page: 0,
                            estimate: Some(48_210),
                            count: rt_app::model::grid::pager::Count::Unknown,
                            rows: Some(24),
                        };
                        w.show_rows(data, pager, Vec::new(), orders_types(), window, cx);
                        w.set_not_null(&["id", "customer", "status", "total"]);
                        w.set_row_detail(true, Some((2, 1)), cx);
                        if let Some(column) = viewer {
                            w.open_viewer(2, column, window, cx);
                        }
                        w
                    })
                });
            }
            // The Structure view of `orders`, and of a small table
            // (its DDL in view).
            for name in ["workspace-structure", "workspace-structure-ddl"] {
                let prod = sample().connections[0].clone();
                // The small table's shot is taller, to show the DDL whole.
                let tall = if name == "workspace-structure" {
                    size
                } else {
                    gpui_kit::size(px(WINDOW.0), px(WINDOW.1 + 280.))
                };
                both_themes(name, tall, move |window, cx| {
                    let prod = prod.clone();
                    cx.new(|cx| {
                        let mut w = WorkspaceWindow::new(window, cx);
                        w.insert(prod, connected(1), cx);
                        w.set_catalog(Loaded::Ready(fleet_objects()), cx);
                        w.open_object(ObjectKind::Table, Some("public".into()), "orders", cx);
                        w.select_object("orders", cx);
                        w.set_structure(true, cx);
                        let mut schema = orders_schema();
                        if name == "workspace-structure-ddl" {
                            schema.columns.truncate(3);
                            schema.indexes.clear();
                            schema.foreign_keys.clear();
                            schema.checks.clear();
                            schema.triggers.clear();
                            schema.primary_key = None;
                        }
                        let ddl = rt_sql::ddl::text(&pg_dialect(), &schema, None);
                        w.show_structure(&schema, Some(ddl), window, cx);
                        w
                    })
                });
            }
            // An empty table, a page that failed, a function's tab.
            for name in [
                "workspace-empty-table",
                "workspace-page-failed",
                "workspace-function",
                // A table whose first page is being read.
                "workspace-loading-table",
            ] {
                let prod = sample().connections[0].clone();
                both_themes(name, size, move |window, cx| {
                    let prod = prod.clone();
                    cx.new(|cx| {
                        let mut w = WorkspaceWindow::new(window, cx);
                        w.insert(prod, connected(1), cx);
                        w.set_catalog(Loaded::Ready(fleet_objects()), cx);
                        match name {
                            "workspace-function" => {
                                w.open_object(
                                    ObjectKind::Function,
                                    Some("public".into()),
                                    "close_route",
                                    cx,
                                );
                                w.select_object("close_route", cx);
                            }
                            _ => {
                                w.open_object(
                                    ObjectKind::Table,
                                    Some("public".into()),
                                    "depots",
                                    cx,
                                );
                                w.select_object("depots", cx);
                            }
                        }
                        if name == "workspace-empty-table" {
                            let mut data = orders_page(0);
                            data.rows.clear();
                            let pager = rt_app::model::grid::pager::Pager {
                                size: rt_app::model::grid::pager::PAGE_SIZE,
                                page: 0,
                                estimate: Some(0),
                                count: rt_app::model::grid::pager::Count::Unknown,
                                rows: Some(0),
                            };
                            w.show_rows(data, pager, Vec::new(), orders_types(), window, cx);
                        } else if name == "workspace-loading-table" {
                            w.page_loading(window, cx);
                        } else if name == "workspace-page-failed" {
                            let e = rt_core::DbError::Permission(
                                "permission denied for table t".into(),
                            );
                            w.fail_page(e, window, cx);
                        }
                        w
                    })
                });
            }
            let conns = sample().connections;
            let prod = conns[0].clone();
            both_themes("workspace-connecting", size, move |window, cx| {
                let prod = prod.clone();
                cx.new(|cx| {
                    let mut w = WorkspaceWindow::new(window, cx);
                    w.insert(
                        prod,
                        State::Connecting {
                            handle: rt_service::ConnectionHandle(1),
                            job: rt_service::JobId(1),
                        },
                        cx,
                    );
                    w
                })
            });
            let prod = conns[0].clone();
            both_themes("workspace-failed", size, move |window, cx| {
                let prod = prod.clone();
                cx.new(|cx| {
                    let mut w = WorkspaceWindow::new(window, cx);
                    w.insert(prod, State::Failed(rt_core::DbError::Auth), cx);
                    w
                })
            });
            let prod = sample().connections[0].clone();
            both_themes("workspace-failed-host", size, move |window, cx| {
                let prod = prod.clone();
                cx.new(|cx| {
                    let mut w = WorkspaceWindow::new(window, cx);
                    let e = rt_core::DbError::Connect("Connection refused (os error 61)".into());
                    w.insert(prod, State::Failed(e), cx);
                    w
                })
            });
            // The sidebar's states, in a short window.
            let short = gpui_kit::size(px(WINDOW.0), px(520.));
            let sidebar = |name: &str, loaded: fn() -> Loaded, filter: &'static str| {
                let prod = sample().connections[0].clone();
                both_themes(name, short, move |window, cx| {
                    let prod = prod.clone();
                    cx.new(|cx| {
                        let mut w = WorkspaceWindow::new(window, cx);
                        w.insert(prod, connected(1), cx);
                        w.set_catalog(loaded(), cx);
                        w.set_filter(filter, window, cx);
                        w.select_object("order_lines", cx);
                        w
                    })
                })
            };
            // The picker.
            let pick = |name: &str, open: bool, filter: &'static str| {
                let prod = sample().connections[0].clone();
                both_themes(name, short, move |window, cx| {
                    let prod = prod.clone();
                    cx.new(|cx| {
                        let mut w = WorkspaceWindow::new(window, cx);
                        w.insert(prod, connected(1), cx);
                        w.set_catalog(Loaded::Ready(fleet_objects()), cx);
                        w.set_databases(&["fleet", "fleet_archive", "postgres"], cx);
                        w.open_picker_named(open, window, cx);
                        w.picker_filter(filter, window, cx);
                        w
                    })
                })
            };
            pick("picker-switch", false, "");
            pick("picker-open", true, "ordl");
            pick("picker-none", true, "zzq");
            // ⌘Y over a few statements, two connections, one failed.
            let prod = sample().connections[0].clone();
            both_themes("picker-history", short, move |window, cx| {
                let prod = prod.clone();
                let dir =
                    std::env::temp_dir().join(format!("rt-history-shot-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                let h = rt_app::storage::history::History::open(&dir).unwrap();
                let now = std::time::SystemTime::now();
                for (name, sql, ms, rows, failed) in [
                    ("fleet-local", "SELECT 1", 1, 1, false),
                    (
                        "fleet-orders",
                        "SELECT id, customer, total FROM orders WHERE status = 'paid' ORDER BY total DESC",
                        14,
                        212,
                        false,
                    ),
                    (
                        "fleet-orders",
                        "UPDATE orders SET status = 'shipped' WHERE id = 10481",
                        6,
                        1,
                        false,
                    ),
                    ("fleet-orders", "SELECT * FROM order_line", 2, 0, true),
                    (
                        "fleet-orders",
                        "SELECT d.name, count(*) FROM depots d\n  JOIN routes r ON r.depot_id = d.id\n GROUP BY d.name",
                        1240,
                        9,
                        false,
                    ),
                ] {
                    h.add(&rt_app::storage::history::Entry {
                        connection: prod.id,
                        connection_name: name.into(),
                        sql: sql.into(),
                        started: now,
                        duration: std::time::Duration::from_millis(ms),
                        rows: Some(rows),
                        outcome: if failed {
                            rt_app::storage::history::Outcome::Failed
                        } else {
                            rt_app::storage::history::Outcome::Ran
                        },
                    })
                    .unwrap();
                }
                cx.set_global(h);
                cx.new(|cx| {
                    let mut w = WorkspaceWindow::new(window, cx);
                    w.insert(prod, connected(1), cx);
                    w.set_catalog(Loaded::Ready(fleet_objects()), cx);
                    w.open_history(window, cx);
                    w
                })
            });
            sidebar(
                "sidebar-filtered",
                || Loaded::Ready(fleet_objects()),
                "ordl",
            );
            sidebar("sidebar-no-match", || Loaded::Ready(fleet_objects()), "zzq");
            sidebar("sidebar-loading", || Loaded::Loading, "");
            sidebar("sidebar-empty", || Loaded::Ready(Vec::new()), "");
            sidebar(
                "sidebar-failed",
                || {
                    Loaded::Failed(rt_core::DbError::Other {
                        position: None,
                        code: Some("42501".into()),
                        message: "permission denied for schema public".into(),
                    })
                },
                "",
            )
        }),
        ("test-flow", test_flow),
        ("connection-test", || {
            let size = size(px(WINDOW.0), px(WINDOW.1));
            // Tall enough to show the note beside the form's buttons.
            let tall = gpui_kit::size(px(WINDOW.0), px(1400.));
            both_themes(
                "connection-test",
                tall,
                connections(sample(), None, |w, window, cx| {
                    w.start_editing(false, window, cx);
                    let server = rt_core::ServerInfo {
                        product: rt_core::Product::Postgres,
                        version: rt_core::Version {
                            major: 16,
                            minor: 4,
                            patch: 0,
                        },
                    };
                    let took = std::time::Duration::from_millis(182);
                    w.form_view().unwrap().update(cx, |f, cx| {
                        f.finish_test(Ok((server, took, true)), window, cx)
                    });
                }),
            );
            both_themes(
                "connection-test-failed",
                tall,
                connections(sample(), None, |w, window, cx| {
                    w.start_editing(false, window, cx);
                    let e = rt_core::DbError::Connect("Connection refused (os error 61)".into());
                    w.form_view()
                        .unwrap()
                        .update(cx, |f, cx| f.finish_test(Err(e), window, cx));
                }),
            );
            both_themes(
                "connection-trust",
                size,
                connections(sample(), None, |w, window, cx| {
                    w.start_editing(false, window, cx);
                    let e = rt_core::DbError::Ssh(rt_core::SshError::UnknownHost {
                        host: "bastion.fleet.internal".into(),
                        port: 22,
                        fingerprint: "SHA256:pRvQ3n0bS2gk1Zt9yJw6c5m8vE4hX7aLq2uT1oN0rFs".into(),
                        key: "ssh-ed25519 AAAA".into(),
                    });
                    w.form_view()
                        .unwrap()
                        .update(cx, |f, cx| f.finish_test(Err(e), window, cx));
                }),
            );
            both_themes(
                "connection-prompt",
                size,
                connections(sample(), None, |w, window, cx| {
                    let cfg = w.connections().connections[0].clone();
                    let (request, _) =
                        rt_app::backend::PromptRequest::new(cfg, rt_service::SecretFor::Database);
                    w.ask(request, window, cx);
                }),
            )
        }),
        ("form-flow", form_flow),
        ("unreadable-flow", unreadable_flow),
        ("connections-flow", connections_flow),
        ("widgets", || {
            both_themes("widgets", size(px(760.), px(520.)), |window, cx| {
                cx.new(|cx| views::widgets::Widgets::new(window, cx))
            })
        }),
        ("about", || {
            both_themes("about", views::about::window_size(), |window, cx| {
                cx.new(|cx| views::about::AboutWindow::new(window, cx))
            })
        }),
        ("connections", || {
            both_themes(
                "connections",
                size(px(WINDOW.0), px(WINDOW.1)),
                connections(sample(), None, |_, _, _| {}),
            )
        }),
        ("connections-delete", || {
            both_themes(
                "connections-delete",
                size(px(WINDOW.0), px(WINDOW.1)),
                connections(sample(), None, |w, window, cx| w.request_delete(window, cx)),
            )
        }),
        ("connection-form", || {
            both_themes(
                "connection-form",
                size(px(WINDOW.0), px(WINDOW.1)),
                connections(sample(), None, |w, window, cx| {
                    w.start_editing(true, window, cx);
                    let form = w.form_view().unwrap();
                    form.update(cx, |f, cx| {
                        f.paste_url(
                            "postgres://app:s3cret@pg.internal:6432/orders?sslmode=require",
                            window,
                            cx,
                        );
                        f.type_text(Field::Port, "643200", window, cx);
                        f.press_save(window, cx);
                    });
                }),
            );
            both_themes(
                "connection-form-edit",
                size(px(WINDOW.0), px(WINDOW.1)),
                connections(sample(), None, |w, window, cx| {
                    let mut c = w.connections().clone();
                    let id = c.connections[0].id;
                    let mut cfg = c.get(id).unwrap().clone();
                    if let Some(ssh) = cfg.ssh.as_mut() {
                        ssh.auth = SshAuth::Key {
                            path: "/Users/me/.ssh/id_ed25519".into(),
                        };
                        ssh.secret = SecretRef::Keychain;
                    }
                    c.upsert(cfg);
                    *w = ConnectionsWindow::new(c, None, None, None, window, cx);
                    w.start_editing(false, window, cx);
                }),
            )
        }),
        ("connections-empty", || {
            let broken = PathBuf::from(
                "/Users/me/Library/Application Support/rust-table/connections.json.broken",
            );
            both_themes(
                "connections-empty",
                size(px(WINDOW.0), px(WINDOW.1)),
                connections(Connections::default(), Some(broken), |_, _, _| {}),
            );
            both_themes(
                "connections-nomatch",
                size(px(WINDOW.0), px(WINDOW.1)),
                connections(sample(), None, |w, window, cx| {
                    w.set_search("orders-eu", window, cx)
                }),
            )
        }),
    ];
    let filter = std::env::args().nth(1).filter(|a| !a.starts_with('-'));
    for (name, shoot) in shots {
        if filter.as_deref().is_some_and(|f| !name.contains(f)) {
            continue;
        }
        let written = shoot();
        println!("snapshot {name}: ok {written:?}");
    }
}
