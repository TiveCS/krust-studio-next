//! The krust desktop app: GPUI views over `krust_core`.

pub mod connections;
pub mod palette;
pub mod redis;
pub mod sessions;
pub mod settings;
pub mod shell;
pub mod sql_editor;
pub mod table_browser;
mod theme;

use gpui_kit::component::TitleBar;
use gpui_kit::*;
use krust_core::{
    connections::{ConnectionStore, StoreError},
    ssh::KnownHosts,
    update::{Release, Version, latest_release},
};

use crate::{connections::Connections, sessions::Sessions, shell::Shell};

/// Initializes gpui-kit with the Krust dark theme. krust has no light mode.
pub fn init(cx: &mut App) {
    gpui_kit::init(cx);
    theme::install(cx);
    shell::init(cx);
    palette::init(cx);
    table_browser::init(cx);
    sql_editor::init(cx);
}

/// State that every window shares: the saved connections, open sessions, the
/// `known_hosts` file used for SSH host-key verification, and a newer krust
/// release when there is one.
#[derive(Clone)]
pub struct AppState {
    pub connections: Entity<Connections>,
    pub sessions: Entity<Sessions>,
    pub known_hosts: Option<KnownHosts>,
    /// A release newer than this build, set by [`check_for_update`].
    pub update: Entity<Option<Release>>,
}

impl AppState {
    /// `store` is the opened connection store, or the error that kept it from
    /// opening. The app opens either way and shows the error.
    pub fn new(store: Result<ConnectionStore, StoreError>, cx: &mut App) -> Self {
        Self {
            connections: cx.new(|_| Connections::new(store)),
            sessions: cx.new(|_| Sessions::default()),
            known_hosts: KnownHosts::default_path(),
            update: cx.new(|_| None),
        }
    }

    /// Creates shared state backed by a specific `known_hosts` file, so tests
    /// stay isolated from `~/.ssh/known_hosts`.
    pub fn with_known_hosts(
        store: Result<ConnectionStore, StoreError>,
        known_hosts: KnownHosts,
        cx: &mut App,
    ) -> Self {
        Self {
            connections: cx.new(|_| Connections::new(store)),
            sessions: cx.new(|_| Sessions::default()),
            known_hosts: Some(known_hosts),
            update: cx.new(|_| None),
        }
    }
}

/// Asks `url`, a GitHub `releases/latest` API URL, once for the newest krust
/// release and keeps it in `state.update` when it is newer than this build.
/// Offline, no release yet, a rate limit or any other failure leaves `update`
/// empty, so nothing shows.
pub fn check_for_update(state: &AppState, url: &'static str, cx: &mut App) {
    let update = state.update.clone();
    cx.spawn(async move |cx| {
        let Ok(release) = latest_release(url).await else {
            return;
        };
        if release.version > Version::current() {
            update.update(cx, |update, cx| {
                *update = Some(release);
                cx.notify();
            });
        }
    })
    .detach();
}

/// Opens the main window. The task resolves once the window is open.
pub fn open_main_window(
    state: AppState,
    cx: &mut App,
) -> Task<Result<(AnyWindowHandle, Entity<Shell>)>> {
    let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("krust".into()),
            ..TitleBar::title_bar_options()
        }),
        window_min_size: Some(size(px(960.), px(600.))),
        ..TitleBar::window_options()
    };
    gpui_kit::open_window(options, cx, |window, cx| {
        cx.new(|cx| Shell::new(state, window, cx))
    })
}
