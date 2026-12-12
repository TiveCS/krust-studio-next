//! The krust desktop app: GPUI views over `krust_core`.

use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode, label::Label, v_flex};
use gpui_kit::*;

/// Initializes gpui-kit with the dark theme. krust has no light mode.
pub fn init(cx: &mut App) {
    gpui_kit::init(cx);
    Theme::change(ThemeMode::Dark, None, cx);
}

/// Opens the main window. The task resolves once the window is open.
pub fn open_main_window(cx: &mut App) -> Task<Result<(AnyWindowHandle, Entity<MainView>)>> {
    let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("krust".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| MainView))
}

pub struct MainView;

impl Render for MainView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_1()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                Label::new("krust")
                    .text_2xl()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                Label::new(format!("v{}", krust_core::VERSION))
                    .text_sm()
                    .text_color(theme.muted_foreground),
            )
    }
}
