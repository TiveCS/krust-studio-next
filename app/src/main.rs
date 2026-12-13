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
            app::open_main_window(state, cx).detach_and_log_err(cx);
        });
}
