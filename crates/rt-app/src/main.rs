//! rust-table desktop app entry point.

use gpui_kit::*;

use rt_app::shell::theme::{self, Appearance};
use rt_app::shell::{actions, fonts};
use rt_app::views;

fn main() {
    // The log goes to stderr and to ~/Library/Logs (About shows where);
    // info and above unless RUST_LOG says otherwise.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let file = rt_app::storage::store::log_file().map(|f| rt_app::storage::store::open_log(&f));
    let logged = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false);
    match file {
        Some(Ok(f)) => {
            use tracing_subscriber::fmt::writer::MakeWriterExt as _;
            logged
                .with_writer(std::io::stderr.and(std::sync::Mutex::new(f)))
                .init();
        }
        other => {
            logged.init();
            if let Some(Err(e)) = other {
                tracing::warn!("the log file couldn't be opened: {e}");
            }
        }
    }
    rt_app::shell::crash::install(rt_app::storage::store::log_file());
    tracing::info!("rust-table {} starting", env!("CARGO_PKG_VERSION"));
    // Files opened from Finder or the Dock arrive as file URLs,
    // off the app context (and before it, at launch); they are opened on
    // it once it runs.
    let (opened, urls) = async_channel::unbounded::<Vec<String>>();
    let app = application().with_assets(rt_app::shell::assets::AppAssets);
    app.on_open_urls(move |u| {
        let _ = opened.try_send(u);
    });
    app.run(move |cx| {
        gpui_kit::init(cx);
        // RT_APPEARANCE=film|print fixes the theme (snapshots); otherwise it
        // follows the system appearance, live.
        let fixed = match std::env::var("RT_APPEARANCE").as_deref() {
            Ok("film") => Some(Appearance::Film),
            Ok("print") => Some(Appearance::Print),
            _ => None,
        };
        let store = rt_app::storage::store::app_dir().map(rt_app::storage::store::Store::new);
        let (settings, broken) = match store.as_ref().map(|s| s.load_settings()) {
            Some(Ok(l)) => (l.value, l.broken),
            Some(Err(err)) => {
                tracing::error!("settings are unavailable: {err:#}");
                Default::default()
            }
            None => Default::default(),
        };
        let system = Appearance::from_window(cx.window_appearance());
        theme::install(
            fixed.unwrap_or_else(|| rt_app::storage::settings::appearance(settings.theme, system)),
            cx,
        );
        if let Err(err) = fonts::load(cx) {
            tracing::error!("failed to load bundled fonts: {err:#}");
        }
        actions::bind_keys(cx);
        if let Some(dir) = rt_app::storage::store::app_dir() {
            match rt_app::storage::history::History::open(&dir) {
                Ok(h) => {
                    let s = &settings;
                    if let Err(err) = h.prune_audit(s.audit_days, s.audit_mb) {
                        tracing::warn!("pruning the audit log failed: {err:#}");
                    }
                    cx.set_global(h)
                }
                Err(err) => tracing::error!("query history is unavailable: {err:#}"),
            }
            cx.set_global(rt_app::storage::store::Store::new(dir));
        }
        let drivers = rt_app::storage::store::app_dir()
            .map(|dir| rt_service::Drivers::for_app(&dir))
            .unwrap_or_default();
        if let Err(err) = rt_app::backend::Backend::install(cx, drivers, |prompt| {
            rt_app::storage::secrets::Secrets::keychain(rt_app::storage::secrets::SERVICE, prompt)
        }) {
            tracing::error!("failed to start the session service: {err}");
        }
        // After the service: the query timeout goes to it, and its
        // password prompts to the connections window.
        views::install_settings(settings, broken, fixed.is_none(), cx);
        views::route_prompts(cx);
        rt_app::shell::menus::install(cx);
        cx.spawn(async move |cx| {
            while let Ok(u) = urls.recv().await {
                let paths: Vec<std::path::PathBuf> = u
                    .iter()
                    .filter_map(|u| u.strip_prefix("file://"))
                    .map(rt_app::model::connections::connection_list::file_url_path)
                    .collect();
                cx.update(|cx| views::open_files(&paths, cx));
            }
        })
        .detach();
        #[cfg_attr(not(feature = "snapshot"), allow(unused_mut))]
        let mut on_first_render: Option<views::OnFirstRender> = None;
        #[cfg(feature = "snapshot")]
        if let Ok(path) = std::env::var("RT_SNAPSHOT") {
            on_first_render = Some(Box::new(move |window| {
                rt_app::shell::snapshot::save_and_quit(window, path)
            }));
        }
        let view = std::env::var("RT_VIEW").unwrap_or_default();
        if let Err(err) = views::open_first(&view, fixed.is_none(), on_first_render, cx) {
            tracing::error!("failed to open window: {err:#}");
            cx.quit();
        }
        cx.activate(true);
        // AppKit's first-key setup, paid now rather than on the user's
        // first key (rt_app::shell::warm): once the window has had time to be key.
        cx.spawn(async |cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            cx.update(|_| rt_app::shell::warm::first_key());
        })
        .detach();
    });
}
