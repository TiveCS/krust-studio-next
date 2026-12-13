// A release build on Windows opens no console window next to the app.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use gpui_kit::TaskExt as _;
use krust_core::connections::ConnectionStore;

fn main() {
    gpui_kit::application()
        // Every lucide icon, so a connection can use any of them.
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx| {
            app::init(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let state = app::AppState::new(ConnectionStore::open_default(), cx);
            app::check_for_update(&state, cx);
            app::open_main_window(state, cx).detach_and_log_err(cx);
        });
}
