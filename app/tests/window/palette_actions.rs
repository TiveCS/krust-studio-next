//! The quick open palette and the keys that open it.

use std::time::Duration;

use gpui_kit::{
    AnyWindowHandle, AppContext as _, Focusable as _, TestAppContext, test::TestWindowExt as _,
};

use crate::{common, sql_editor::open_connected_query_tab};

const WAIT: Duration = Duration::from_secs(2);

#[cfg(target_os = "macos")]
const CTRL_P: &str = "cmd-p";
#[cfg(not(target_os = "macos"))]
const CTRL_P: &str = "ctrl-p";

/// Opens the palette with `Ctrl P` and types `query`.
fn open_palette(cx: &mut TestAppContext, window: AnyWindowHandle, query: &str) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.press(CTRL_P, cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("quick-open-input").is_some()
    });
    if !query.is_empty() {
        cx.update_window(window, |_, window, cx| window.input(query, cx))
            .unwrap();
    }
}

#[gpui_kit::test]
fn ctrl_p_works_after_the_tab_with_the_keyboard_closes(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let (fixture, editor) = open_connected_query_tab(cx, dir.path(), common::Store::Postgres);
    let window = fixture.window;
    cx.update_window(window, |_, window, cx| {
        let input = editor.read(cx).editor().read(cx).focus_handle(cx);
        assert!(input.is_focused(window), "a new query has the keyboard");
        window.click("tab-close:Query 1", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("tab:Query 1").is_none()
    });

    open_palette(cx, window, "");
}
