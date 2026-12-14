use crate::common;

use gpui_kit::{AppContext as _, base::test_support::texts, component::ActiveTheme as _};

#[gpui_kit::test]
fn main_window_paints_the_core_version_in_the_dark_theme(cx: &mut gpui_kit::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());

    cx.update_window(fixture.window, |_, window, cx| {
        window.draw(cx).clear(cx);
        let painted = texts(window);
        assert!(
            painted
                .iter()
                .any(|text| text.visible() && text.text().contains(krust_core::VERSION)),
            "version {} was not painted: {painted:?}",
            krust_core::VERSION,
        );
    })
    .unwrap();
    cx.update(|cx| {
        assert!(cx.theme().is_dark());
        assert_eq!(
            cx.theme().background,
            gpui_kit::rgb(0x07080A).into(),
            "the Krust background"
        );
    });
}
