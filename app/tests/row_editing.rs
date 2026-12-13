//! Row editing and Review & apply against the dev Postgres in
//! `dev/compose.yaml`, driven through the real window. Every test here is
//! live: it runs when `KRUST_LIVE=1`. Each test works on a scratch table of
//! its own and drops it, so the seed tables stay as seeded.

mod common;

use common::{LIVE_WAIT, Scratch, cell, cell_id, label};
use gpui_kit::{AnyWindowHandle, AppContext as _, TestAppContext, test::TestWindowExt as _};

/// `id serial`, `name text NOT NULL`, `note text`, `qty integer NOT NULL
/// DEFAULT 0`, with the rows (1, alpha, first, 1), (2, beta, NULL, 2) and
/// (3, gamma, third, 3).
fn items(prefix: &str) -> Scratch {
    Scratch::create(
        prefix,
        "id serial PRIMARY KEY, name text NOT NULL, note text, qty integer NOT NULL DEFAULT 0",
        "INSERT INTO {table} (name, note, qty) VALUES \
         ('alpha', 'first', 1), ('beta', NULL, 2), ('gamma', 'third', 3)",
    )
}

/// Table columns of `items`; column 0 is the row number.
const NAME: usize = 2;
const NOTE: usize = 3;

fn text(value: &str) -> Option<String> {
    Some(value.to_string())
}

/// Runs one step in the window, then lets the app settle, so events that a
/// step emits reach their subscribers before the next step.
fn step(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    act: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App),
) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        act(window, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
}

/// Opens the inline editor on a cell, replaces its text, and presses Enter.
fn type_into(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    row: usize,
    col: usize,
    value: &str,
) {
    step(cx, window, |window, cx| {
        window.double_click(cell_id(row, col), cx)
    });
    step(cx, window, |window, cx| {
        assert!(
            window.try_find("cell-editor").is_some(),
            "the editor opened"
        );
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
        window.input(value, cx);
        window.press("enter", cx);
    });
}

fn changed(window: &mut gpui_kit::Window, row: usize, col: usize) -> bool {
    window
        .within(cell_id(row, col))
        .try_find("changed")
        .is_some()
}

fn has(window: &mut gpui_kit::Window, row: usize, col: usize, id: &'static str) -> bool {
    window.within(cell_id(row, col)).try_find(id).is_some()
}

/// Opens Review & apply, applies, and waits for the dialog to close.
fn review_and_apply(cx: &mut TestAppContext, window: AnyWindowHandle) {
    step(cx, window, |window, cx| window.click("review-open", cx));
    step(cx, window, |window, cx| {
        assert!(window.try_find("review-dialog").is_some());
        window.click("review-apply", cx);
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("review-dialog").is_none() && window.try_find("pending-count").is_none()
    });
}

#[gpui_kit::test]
fn cell_edits_stage_null_and_empty_text_apart_then_apply(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items("p6_cells");
    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table(cx, dir.path(), &scratch.name);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count") == "3 rows"
    });

    // Escape leaves the cell as it was.
    step(cx, window, |window, cx| {
        window.double_click(cell_id(0, NAME), cx)
    });
    step(cx, window, |window, cx| {
        window.input("zzz", cx);
        window.press("escape", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert!(
            window.try_find("cell-editor").is_none(),
            "Escape closes the editor"
        );
        assert_eq!(cell(window, 0, NAME).as_deref(), Some("alpha"));
        assert!(!changed(window, 0, NAME));
        assert!(window.try_find("pending-count").is_none());
    })
    .unwrap();

    // A NULL cell opened and closed with Enter stays NULL, not empty text.
    step(cx, window, |window, cx| {
        window.double_click(cell_id(1, NOTE), cx)
    });
    step(cx, window, |window, cx| window.press("enter", cx));
    cx.update_window(window, |_, window, _| {
        assert!(has(window, 1, NOTE, "null"));
        assert!(window.try_find("pending-count").is_none());
    })
    .unwrap();

    // Row 1: a new name, and NULL in its note through the editor's NULL.
    type_into(cx, window, 0, NAME, "alpha renamed");
    step(cx, window, |window, cx| {
        window.double_click(cell_id(0, NOTE), cx)
    });
    step(cx, window, |window, cx| window.click("cell-set-null", cx));
    // Row 3: its note becomes the empty string.
    type_into(cx, window, 2, NOTE, "");
    cx.update_window(window, |_, window, _| {
        assert_eq!(cell(window, 0, NAME).as_deref(), Some("alpha renamed"));
        assert!(changed(window, 0, NAME));
        assert!(has(window, 0, NOTE, "null") && changed(window, 0, NOTE));
        assert_eq!(cell(window, 2, NOTE).as_deref(), Some(""));
        assert!(!has(window, 2, NOTE, "null") && changed(window, 2, NOTE));
        assert!(!changed(window, 1, NAME));
        assert_eq!(label(window, "pending-count"), "2 changes");
    })
    .unwrap();

    review_and_apply(cx, window);
    assert_eq!(
        scratch.rows("id, name, note", "id"),
        [
            [text("1"), text("alpha renamed"), None],
            [text("2"), text("beta"), None],
            [text("3"), text("gamma"), text("")],
        ]
    );
    // The grid reads the rows again, without markers.
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 0, NAME).as_deref() == Some("alpha renamed") && !changed(window, 0, NAME)
    });
}
