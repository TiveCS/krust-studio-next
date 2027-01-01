//! Split panes and windows, the grid's bulk edits and the Structure tab used
//! together: no pending edit is lost or applied twice, and the keys go to the
//! place the user is in.

use std::path::Path;

use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, Entity, MouseButton, SharedString, TestAppContext,
    VisualTestContext, Window,
    test::{TestEventExt as _, TestWindowExt as _},
};

use app::table_browser::TableBrowser;

use crate::{
    common::{self, Fixture, LIVE_WAIT, Scratch, Store, cell_id, label, live, settle},
    panes::{menu, step, strips, tab_id},
    structure::{self, DropTable, items, open_structure},
    structure_cells::on_both_stores,
    windows::popped_one,
};

/// Presses and releases the mouse on `target` with a frame between the two,
/// as a hand does. A press alone moves the keyboard.
fn click(cx: &mut TestAppContext, window: AnyWindowHandle, pane: &str, target: ElementId) {
    let mut at = None;
    step(cx, window, |window, cx| {
        let pane = pane_of(window, pane);
        let target = window.within(pane).find(target).bounds().center();
        at = Some(target);
        window.pointer_down(target, MouseButton::Left, cx);
    });
    step(cx, window, |window, cx| {
        window.pointer_up(at.expect("the press ran"), MouseButton::Left, cx)
    });
}

/// The pane with the tab of `table` on its strip.
fn pane_of(window: &Window, table: &str) -> ElementId {
    let tab = window.find(tab_id(table));
    let is_pane =
        |id: &&ElementId| matches!(id, ElementId::NamedInteger(name, _) if name == "pane");
    let pane = tab.path().iter().find(is_pane);
    pane.expect("the tab is in a pane").clone()
}

fn double_click(cx: &mut TestAppContext, window: AnyWindowHandle, pane: &str, target: ElementId) {
    step(cx, window, |window, cx| {
        let pane = pane_of(window, pane);
        window.within(pane).double_click(target, cx)
    });
}

fn path_of(table: &Scratch) -> String {
    format!("public.{}", table.name)
}

/// Opens `table`. Only the window in front hears that the keyboard moved.
fn open(cx: &mut TestAppContext, dir: &Path, table: &str) -> Fixture {
    let fixture = common::open_table_fixture(cx, dir, Store::Postgres, table, false);
    step(cx, fixture.window, |window, _| window.activate_window());
    fixture
}

/// Opens quick open with its key and closes it again. The key works only
/// while krust has the keyboard.
fn shortcuts_work(cx: &mut TestAppContext, window: AnyWindowHandle) {
    step(cx, window, |window, cx| window.press("ctrl-p", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("quick-open-input").is_some()
    });
    step(cx, window, |window, cx| window.press("escape", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("quick-open").is_none()
    });
}

/// `table` on the left, and on the right `other`, which the sidebar opens.
fn two_tables(cx: &mut TestAppContext, dir: &Path, table: &Scratch, other: &Scratch) -> Fixture {
    let fixture = open(cx, dir, &table.name);
    let window = fixture.window;
    let row = ElementId::from(SharedString::from(format!("table:{}", path_of(other))));
    step(cx, window, |window, cx| window.click(row, cx));
    menu(cx, window, tab_id(&path_of(other)), "Split right");
    assert_eq!(
        strips(cx, window),
        [format!("{}*", table.name), format!("{}*!", other.name)]
    );
    let other = path_of(other);
    settle(cx, window, LIVE_WAIT, |window, _| {
        let pane = pane_of(window, &other);
        let cell = window.within(pane).try_find(cell_id(0, 1));
        cell.is_some_and(|cell| cell.label().is_some())
    });
    fixture
}

/// Whether the pane of `table` shows pending changes.
fn pending(cx: &mut TestAppContext, window: AnyWindowHandle, table: &str) -> bool {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let pane = pane_of(window, table);
        let count = window.within(pane).try_find("pending-count");
        count.is_some()
    })
    .unwrap()
}

#[gpui_kit::test]
fn the_keys_go_to_the_table_that_was_clicked_from_an_open_editor(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let left = items(Store::Postgres, "tog_left");
    let right = items(Store::Postgres, "tog_right");
    let dir = tempfile::tempdir().unwrap();
    let window = two_tables(cx, dir.path(), &left, &right).window;
    let (left, right) = (path_of(&left), path_of(&right));

    // An editor that nobody typed in closes without a change.
    double_click(cx, window, &left, cell_id(0, 2));
    click(cx, window, &right, cell_id(0, 2));
    step(cx, window, |window, cx| window.press("delete", cx));
    assert_eq!(
        (pending(cx, window, &left), pending(cx, window, &right)),
        (false, true)
    );
    step(cx, window, |window, cx| window.press("ctrl-z", cx));

    // What the user typed stays, and the next key still goes to the right.
    double_click(cx, window, &left, cell_id(0, 2));
    step(cx, window, |window, cx| window.input("typed", cx));
    click(cx, window, &right, cell_id(0, 3));
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("pasted".into()));
    step(cx, window, |window, cx| window.press("ctrl-v", cx));
    cx.update_window(window, |_, window, _| {
        let shown = |window: &mut Window, table: &str, col| {
            let pane = pane_of(window, table);
            label_in(window, pane, cell_id(0, col))
        };
        assert_eq!(shown(window, &left, 2), "typed");
        assert_eq!(shown(window, &left, 3), "first");
        assert_eq!(shown(window, &right, 3), "pasted");
    })
    .unwrap();

    // So it does from the inline editor of a Structure tab.
    let pane = |window: &Window| pane_of(window, &left);
    step(cx, window, |window, cx| {
        let pane = pane(window);
        window.within(pane).click("view-structure", cx)
    });
    double_click(cx, window, &left, cell_id(1, structure::NAME));
    step(cx, window, |window, cx| {
        assert!(window.try_find("structure-editor").is_some());
        window.input("renamed", cx);
    });
    click(cx, window, &right, cell_id(0, 2));
    step(cx, window, |window, cx| window.press("ctrl-v", cx));
    cx.update_window(window, |_, window, _| {
        let (from, to) = (pane(window), pane_of(window, &right));
        assert_eq!(label_in(window, from.clone(), cell_id(1, 0)), "renamed");
        assert_eq!(label_in(window, from, "structure-pending"), "1 change");
        assert_eq!(label_in(window, to, cell_id(0, 2)), "pasted");
    })
    .unwrap();
}

fn label_in(window: &mut Window, scope: ElementId, id: impl Into<ElementId>) -> String {
    let found = window.within(scope).try_find(id);
    found
        .and_then(|element| element.label().map(str::to_owned))
        .unwrap_or_default()
}

/// A press outside closes each of these; the place pressed keeps the keys.
#[gpui_kit::test]
fn the_keys_go_to_the_table_that_was_clicked_from_an_open_popover(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let right = items(Store::Postgres, "tog_right");
    let left = Scratch::create(
        "tog_left",
        &format!(
            "id int PRIMARY KEY, item int REFERENCES {} (id)",
            structure::quoted(Store::Postgres, &right.name)
        ),
        "INSERT INTO {table} VALUES (1, 1)",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = two_tables(cx, dir.path(), &left, &right).window;
    let (left, right) = (path_of(&left), path_of(&right));
    for popover in ["filter-editor", "reference", "structure-popover"] {
        match popover {
            "filter-editor" => click(cx, window, &left, "filter-toggle".into()),
            "reference" => {
                click(cx, window, &left, cell_id(0, 2));
                step(cx, window, |window, cx| window.press("alt-enter", cx));
            }
            _ => {
                click(cx, window, &left, "view-structure".into());
                click(cx, window, &left, cell_id(1, structure::TYPE));
            }
        }
        cx.update_window(window, |_, window, _| {
            assert!(window.try_find(popover).is_some(), "{popover} opens");
        })
        .unwrap();
        click(cx, window, &right, cell_id(0, 2));
        step(cx, window, |window, cx| window.press("delete", cx));
        cx.update_window(window, |_, window, _| {
            assert!(window.try_find(popover).is_none(), "{popover} closes");
        })
        .unwrap();
        assert_eq!(
            (pending(cx, window, &left), pending(cx, window, &right)),
            (false, true),
            "after {popover}"
        );
        step(cx, window, |window, cx| window.press("ctrl-z", cx));
    }
}

#[gpui_kit::test]
fn sql_typed_after_a_click_from_an_open_editor_reaches_the_sql_editor(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let table = items(Store::Postgres, "tog_sql");
    let dir = tempfile::tempdir().unwrap();
    let fixture = open(cx, dir.path(), &table.name);
    let window = fixture.window;
    step(cx, window, |window, cx| window.press("ctrl-n", cx));
    menu(cx, window, tab_id("Query 1"), "Split right");
    let sql = cx
        .read(|cx| fixture.shell.read(cx).active_sql_editor())
        .expect("the query tab is active");
    for typed in ["", "typed"] {
        double_click(cx, window, &path_of(&table), cell_id(0, 2));
        if !typed.is_empty() {
            step(cx, window, |window, cx| window.input(typed, cx));
        }
        crate::panes::click_below(cx, window, "Query 1");
        step(cx, window, |window, cx| window.input("x", cx));
    }
    let text = cx.read(|cx| sql.read(cx).editor().read(cx).value().to_string());
    assert_eq!(text, "xx");
    cx.update_window(window, |_, window, _| {
        assert_eq!(label(window, "pending-count"), "1 change");
        assert_eq!(common::cell(window, 0, 2).as_deref(), Some("typed"));
    })
    .unwrap();
}

#[gpui_kit::test]
fn the_keyboard_outlives_an_editor_that_the_view_switch_closes(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let table = items(Store::Postgres, "tog_switch");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), &table.name).window;
    let tab = path_of(&table);

    double_click(cx, window, &tab, cell_id(0, 2));
    step(cx, window, |window, cx| window.input("typed", cx));
    click(cx, window, &tab, "view-structure".into());
    shortcuts_work(cx, window);
    double_click(cx, window, &tab, cell_id(1, structure::NAME));
    step(cx, window, |window, cx| window.input("renamed", cx));
    click(cx, window, &tab, "view-data".into());
    shortcuts_work(cx, window);
    cx.update_window(window, |_, window, _| {
        assert_eq!(common::cell(window, 0, 2).as_deref(), Some("typed"));
    })
    .unwrap();

    // Enter, Escape and Tab keep the keyboard in the rows.
    for key in ["enter", "escape", "tab"] {
        double_click(cx, window, &tab, cell_id(0, 3));
        step(cx, window, |window, cx| window.press(key, cx));
        if key == "tab" {
            step(cx, window, |window, cx| window.press("escape", cx));
        }
        shortcuts_work(cx, window);
    }

    // Another program in front leaves the editor open.
    double_click(cx, window, &tab, cell_id(0, 3));
    step(cx, window, |window, cx| window.input("kept", cx));
    VisualTestContext::from_window(window, cx).deactivate_window();
    step(cx, window, |window, _| window.activate_window());
    step(cx, window, |window, cx| {
        window.input("!", cx);
        window.press("enter", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(common::cell(window, 0, 3).as_deref(), Some("kept!"));
    })
    .unwrap();
}

#[gpui_kit::test]
fn the_keyboard_follows_the_section_of_structure(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let table = items(Store::Postgres, "tog_section");
    let dir = tempfile::tempdir().unwrap();
    let window = open_structure(cx, dir.path(), Store::Postgres, &table.name, false).window;
    step(cx, window, |window, _| window.activate_window());
    let tab = path_of(&table);
    click(cx, window, &tab, cell_id(1, structure::NAME));
    for (section, list) in [
        ("section-indexes", "structure-indexes"),
        ("section-foreign-keys", "structure-points-to"),
        ("section-used-by", "structure-used-by"),
        ("section-columns", "structure-columns"),
    ] {
        click(cx, window, &tab, section.into());
        cx.update_window(window, |_, window, _| {
            assert!(window.try_find(list).is_some(), "{section} shows its list");
        })
        .unwrap();
        shortcuts_work(cx, window);
    }
    // The rows have it, not only the window: F2 opens the cell selected there.
    step(cx, window, |window, cx| window.press("f2", cx));
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("structure-editor").is_some());
    })
    .unwrap();
}

/// Moves the tab of `table` to window 2, beside a query tab that is shown
/// there. The main window keeps a query tab.
fn popped_behind_a_query(
    cx: &mut TestAppContext,
    dir: &Path,
    table: &str,
) -> (Fixture, AnyWindowHandle, Entity<TableBrowser>) {
    let fixture = open(cx, dir, table);
    let main = fixture.window;
    step(cx, main, |window, cx| window.press("ctrl-n", cx));
    menu(
        cx,
        main,
        tab_id(&format!("public.{table}")),
        "Move to new window",
    );
    let popped = popped_one(cx, &fixture);
    let second = popped.window;
    let browser = cx.read(|cx| popped.shell.read(cx).active_table_browser());
    step(cx, second, |window, cx| window.press("ctrl-n", cx));
    step(cx, second, |window, cx| {
        window.click(tab_id(&format!("public.{table}")), cx)
    });
    settle(cx, second, LIVE_WAIT, |window, _| {
        common::cell(window, 0, 1).is_some()
    });
    (fixture, second, browser.expect("the table moved"))
}

/// Shows the query tab of window 2, then sends its tabs back to the main
/// window, which goes on showing that query.
fn back_to_main(cx: &mut TestAppContext, second: AnyWindowHandle) {
    step(cx, second, |window, cx| window.click(tab_id("Query 2"), cx));
    cx.update_window(second, |_, window, cx| window.click("back-to-main", cx))
        .unwrap();
    cx.run_until_parked();
    assert!(cx.update_window(second, |_, _, _| ()).is_err());
}

fn notes(prefix: &str) -> Scratch {
    Scratch::create(
        prefix,
        "id serial PRIMARY KEY, note text",
        "INSERT INTO {table} (note) VALUES ('one'), ('two')",
    )
}

/// Adds a row with `note` and leaves it pending.
fn add_note(cx: &mut TestAppContext, window: AnyWindowHandle, note: &str) {
    step(cx, window, |window, cx| window.click("add-row", cx));
    step(cx, window, |window, cx| {
        window.input(note, cx);
        window.press("enter", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(common::cell(window, 0, 2).as_deref(), Some(note));
    })
    .unwrap();
}

/// Clicks Review & apply, then Apply. A lock of another session holds the
/// apply back.
fn start_apply(cx: &mut TestAppContext, window: AnyWindowHandle) {
    step(cx, window, |window, cx| window.click("review-open", cx));
    step(cx, window, |window, cx| window.click("review-apply", cx));
    cx.update_window(window, |_, window, _| {
        assert_eq!(window.find("review-apply").disabled(), Some(true));
    })
    .unwrap();
}

#[gpui_kit::test]
fn an_apply_that_ends_after_its_window_closed_is_not_applied_again(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let table = notes("tog_apply");
    let dir = tempfile::tempdir().unwrap();
    let (fixture, second, browser) = popped_behind_a_query(cx, dir.path(), &table.name);
    add_note(cx, second, "three");
    table.run("BEGIN; LOCK TABLE {table} IN EXCLUSIVE MODE");
    start_apply(cx, second);
    step(cx, second, |window, cx| window.press("escape", cx));
    back_to_main(cx, second);
    table.run("COMMIT");

    settle(cx, fixture.window, LIVE_WAIT, |_, cx| {
        browser.read(cx).pending_edits(cx) == 0
    });
    assert_eq!(table.rows("note", "id").len(), 3);
}

#[gpui_kit::test]
fn a_copy_that_reads_rows_goes_on_after_its_window_closed(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let table = notes("tog_copy");
    table.run("INSERT INTO {table} (note) SELECT 'more' FROM generate_series(1, 2000)");
    let dir = tempfile::tempdir().unwrap();
    let (fixture, second, _) = popped_behind_a_query(cx, dir.path(), &table.name);
    step(cx, second, |window, cx| window.click(cell_id(0, 2), cx));
    table.run("BEGIN; LOCK TABLE {table}");
    step(cx, second, |window, cx| window.press("ctrl-a", cx));
    step(cx, second, |window, cx| window.press("ctrl-c", cx));
    cx.update_window(second, |_, window, _| {
        assert!(label(window, "grid-status").contains("Reading rows…"));
    })
    .unwrap();
    back_to_main(cx, second);
    table.run("COMMIT");
    settle(cx, fixture.window, LIVE_WAIT, |_, cx| {
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        copied.is_some_and(|text| text.lines().count() == 2_002)
    });
}

#[gpui_kit::test]
fn a_structure_apply_that_ends_after_its_window_closed_is_known(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let table = notes("tog_ddl");
    let dir = tempfile::tempdir().unwrap();
    let (fixture, second, browser) = popped_behind_a_query(cx, dir.path(), &table.name);
    step(cx, second, |window, cx| window.click("view-structure", cx));
    settle(cx, second, LIVE_WAIT, |window, _| {
        window.try_find("structure-columns").is_some()
    });
    structure::edit(cx, second, 1, structure::NAME, "remark");
    step(cx, second, |window, cx| {
        window.click("structure-review-open", cx)
    });
    table.run("BEGIN; LOCK TABLE {table} IN ACCESS SHARE MODE");
    structure::apply_review(cx, second);
    step(cx, second, |window, cx| window.press("escape", cx));
    back_to_main(cx, second);
    table.run("COMMIT");
    settle(cx, fixture.window, LIVE_WAIT, |_, cx| {
        browser.read(cx).pending_edits(cx) == 0
    });
    let columns = structure::describe(Store::Postgres, &table.name).columns;
    assert_eq!(columns[1].column.name, "remark");
}

/// An apply goes on after Escape. Review & apply shows that one again, and
/// its end closes its own dialog, not one that the user opened since.
#[gpui_kit::test]
fn a_running_apply_is_shown_again_and_not_started_twice(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let table = notes("tog_twice");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), &table.name).window;
    add_note(cx, window, "three");
    table.run("BEGIN; LOCK TABLE {table} IN EXCLUSIVE MODE");
    start_apply(cx, window);
    step(cx, window, |window, cx| window.press("escape", cx));
    step(cx, window, |window, cx| window.click("review-open", cx));
    step(cx, window, |window, cx| window.click("review-apply", cx));
    step(cx, window, |window, cx| window.press("escape", cx));
    step(cx, window, |window, cx| window.press("ctrl-,", cx));
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("settings-dialog").is_some());
    })
    .unwrap();
    table.run("COMMIT");
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "pending-count").is_empty()
    });
    assert_eq!(table.rows("note", "id").len(), 3);
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("settings-dialog").is_some());
    })
    .unwrap();
}

/// Clicks `target` in the dialog of window `second`, closes the dialog and
/// sends the tabs back to the main window, all before the server can answer.
pub(crate) fn leave_before_the_answer(
    cx: &mut TestAppContext,
    second: AnyWindowHandle,
    target: &'static str,
) {
    cx.update_window(second, |_, window, cx| {
        window.render_frame(cx);
        window.click(target, cx);
        window.render_frame(cx);
        window.press("escape", cx);
        window.render_frame(cx);
        window.click("back-to-main", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.update_window(second, |_, _, _| ()).is_err());
}

on_both_stores!(
    changes_to_rows_follow_an_applied_structure => follow_the_structure,
    an_apply_asks_before_it_drops_changes_to_rows => ask_first,
    a_rename_in_another_window_keeps_every_change => rename_elsewhere,
);

/// `items` with three rows, its tab open and its window in front.
pub(crate) fn open_items(
    cx: &mut TestAppContext,
    dir: &Path,
    store: Store,
    prefix: &str,
) -> (Scratch, Fixture) {
    let table = items(store, prefix);
    table.run("INSERT INTO {table} (id, name, qty) VALUES (2, 'beta', 1), (3, 'gamma', 7)");
    let fixture = common::open_table_fixture(cx, dir, store, &table.name, false);
    step(cx, fixture.window, |window, _| window.activate_window());
    (table, fixture)
}

/// Types `text` in a cell of the rows and leaves it pending.
pub(crate) fn change(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    row: usize,
    col: usize,
    text: &str,
) {
    step(cx, window, |window, cx| {
        window.double_click(cell_id(row, col), cx)
    });
    step(cx, window, |window, cx| {
        window.press("ctrl-a", cx);
        window.input(text, cx);
        window.press("enter", cx);
    });
}

pub(crate) fn view(cx: &mut TestAppContext, window: AnyWindowHandle, button: &'static str) {
    step(cx, window, |window, cx| window.click(button, cx));
}

/// Opens Review SQL and applies, until the dialog closes.
fn apply_structure(cx: &mut TestAppContext, window: AnyWindowHandle) {
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    structure::apply_review(cx, window);
    applied(cx, window);
}

fn applied(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("structure-review").is_none()
            && window.try_find("structure-pending").is_none()
    });
}

pub(crate) fn apply_rows(cx: &mut TestAppContext, window: AnyWindowHandle) {
    step(cx, window, |window, cx| window.click("review-open", cx));
    step(cx, window, |window, cx| window.click("review-apply", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("review-apply").is_none() && label(window, "pending-count").is_empty()
    });
}

pub(crate) fn shown(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: impl Into<ElementId>,
) -> String {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        label(window, id)
    })
    .unwrap()
}

pub(crate) fn some(values: &[&str]) -> Vec<Option<String>> {
    values.iter().map(|value| Some(value.to_string())).collect()
}

fn follow_the_structure(cx: &mut TestAppContext, store: Store) {
    let dir = tempfile::tempdir().unwrap();
    let (table, fixture) = open_items(cx, dir.path(), store, "tog_follow");
    let window = fixture.window;
    // Sorted by name, and only the rows with qty 1.
    step(cx, window, |window, cx| window.click(("th", 2usize), cx));
    step(cx, window, |window, cx| window.click("filter-toggle", cx));
    for keys in ["enter", "qty", "enter", "1", "enter"] {
        step(cx, window, |window, cx| match keys {
            "enter" => window.press(keys, cx),
            text => window.input(text, cx),
        });
    }
    change(cx, window, 0, 2, "changed");
    step(cx, window, |window, cx| window.click(cell_id(1, 0), cx));
    step(cx, window, |window, cx| window.press("delete", cx));
    step(cx, window, |window, cx| window.click("add-row", cx));
    step(cx, window, |window, cx| window.input("9", cx));
    step(cx, window, |window, cx| window.press("tab", cx));
    step(cx, window, |window, cx| window.input("new", cx));
    step(cx, window, |window, cx| window.press("enter", cx));
    assert_eq!(shown(cx, window, "pending-count"), "3 changes");

    // The key, the changed column and the filtered one get other names, and
    // a column comes before they are applied.
    view(cx, window, "view-structure");
    for (was, now) in [("id", "code"), ("name", "title"), ("qty", "amount")] {
        let row = structure::row_of(cx, window, was);
        structure::edit(cx, window, row, structure::NAME, now);
    }
    step(cx, window, |window, cx| {
        window.click("structure-add-column", cx)
    });
    structure::type_and_enter(cx, window, "extra");
    apply_structure(cx, window);
    view(cx, window, "view-data");
    settle(cx, window, LIVE_WAIT, |window, _| {
        common::cell(window, 1, 2).as_deref() == Some("changed")
    });
    assert_eq!(shown(cx, window, "pending-count"), "3 changes");
    assert_eq!(shown(cx, window, ("filter-chip", 0usize)), "amount = 1");
    assert_eq!(shown(cx, window, ("th", 2usize)), "Sort by title");
    assert_eq!(shown(cx, window, cell_id(0, 2)), "new");
    assert_eq!(shown(cx, window, cell_id(2, 2)), "beta");
    assert_eq!(shown(cx, window, "grid-status").matches("of 2").count(), 1);

    apply_rows(cx, window);
    assert_eq!(
        table.rows("code, title", "code"),
        [
            some(&["1", "changed"]),
            some(&["3", "gamma"]),
            some(&["9", "new"])
        ]
    );
}

fn ask_first(cx: &mut TestAppContext, store: Store) {
    let dir = tempfile::tempdir().unwrap();
    let (table, fixture) = open_items(cx, dir.path(), store, "tog_ask");
    let window = fixture.window;
    change(cx, window, 0, 2, "changed");
    change(cx, window, 0, 3, "a note");
    change(cx, window, 1, 3, "another");
    assert_eq!(shown(cx, window, "pending-count"), "2 changes");

    view(cx, window, "view-structure");
    let note = structure::row_of(cx, window, "note");
    structure::menu(
        cx,
        window,
        "structure-columns",
        cell_id(note, structure::NAME),
        "Delete column",
    );
    let ask = |cx: &mut TestAppContext| {
        structure::apply_review(cx, window);
        settle(cx, window, LIVE_WAIT, |window, _| {
            window.try_find("discard-dialog").is_some()
        });
        cx.update_window(window, |_, window, _| {
            assert_eq!(
                label(window, "discard-dialog"),
                format!("Discard 2 changes to {}?", table.name)
            );
            assert_eq!(
                label(window, "discard-detail"),
                "They wait for Review & apply. Applying drops their values in column note."
            );
        })
        .unwrap();
    };
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    ask(cx);
    step(cx, window, |window, cx| window.click("discard-cancel", cx));
    assert_eq!(structure::describe(store, &table.name).columns.len(), 4);
    assert_eq!(shown(cx, window, "structure-pending"), "1 change");

    ask(cx);
    step(cx, window, |window, cx| window.click("discard-confirm", cx));
    applied(cx, window);
    settle(cx, window, LIVE_WAIT, |window, _| {
        structure::column_in(window, "structure-columns", 0) == ["id", "name", "qty"]
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("structure-error").is_none());
    })
    .unwrap();
    view(cx, window, "view-data");
    settle(cx, window, LIVE_WAIT, |window, _| {
        common::cell(window, 0, 2).as_deref() == Some("changed")
    });
    assert_eq!(shown(cx, window, "pending-count"), "1 change");

    // Without the key no change finds its row.
    view(cx, window, "view-structure");
    structure::menu(
        cx,
        window,
        "structure-columns",
        cell_id(0, structure::NAME),
        "Delete column",
    );
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    structure::apply_review(cx, window);
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "discard-dialog") == format!("Discard 1 change to {}?", table.name)
    });
    assert_eq!(
        shown(cx, window, "discard-detail"),
        "They wait for Review & apply. Applying changes the primary key that names their rows, \
         and drops them."
    );
    step(cx, window, |window, cx| window.click("discard-confirm", cx));
    applied(cx, window);
    view(cx, window, "view-data");
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("read-only").is_some()
    });
}

fn rename_elsewhere(cx: &mut TestAppContext, store: Store) {
    let dir = tempfile::tempdir().unwrap();
    let (table, fixture) = open_items(cx, dir.path(), store, "tog_rename");
    let main = fixture.window;
    let renamed = format!("{}_b", table.name);
    let _drop = DropTable(store, renamed.clone());
    let tab = tab_id(&format!("{}.{}", store.schema(), table.name));
    menu(cx, main, tab, "Move to new window");
    let second = popped_one(cx, &fixture).window;
    settle(cx, second, LIVE_WAIT, |window, _| {
        common::cell(window, 0, 1).is_some()
    });
    change(cx, second, 0, 2, "changed");
    view(cx, second, "view-structure");
    structure::edit(cx, second, 3, structure::NAME, "amount");
    view(cx, second, "view-data");
    step(cx, second, |window, cx| {
        window.double_click(cell_id(1, 3), cx)
    });
    step(cx, second, |window, cx| window.input("half ", cx));

    step(cx, main, |window, _| window.activate_window());
    let row = format!("table:{}.{}", store.schema(), table.name);
    structure::tree_menu(cx, main, row, "Rename table");
    step(cx, main, |window, cx| {
        window.click("structure-rename", cx);
        window.press("ctrl-a", cx);
        window.input(&renamed, cx);
    });
    step(cx, main, |window, cx| {
        window.click("structure-review-apply", cx)
    });
    let tab = tab_id(&format!("{}.{renamed}", store.schema()));
    settle(cx, second, LIVE_WAIT, |window, _| {
        window.try_find(tab.clone()).is_some() && common::cell(window, 0, 2).is_some()
    });

    // The editor that was open goes on, and undo still goes back.
    step(cx, second, |window, _| window.activate_window());
    step(cx, second, |window, cx| window.input("done", cx));
    step(cx, second, |window, cx| window.press("enter", cx));
    assert_eq!(shown(cx, second, cell_id(0, 2)), "changed");
    assert_eq!(shown(cx, second, cell_id(1, 3)), "half done");
    assert_eq!(shown(cx, second, "pending-count"), "2 changes");
    step(cx, second, |window, cx| window.press("ctrl-z", cx));
    step(cx, second, |window, cx| window.press("ctrl-z", cx));
    assert_eq!(shown(cx, second, cell_id(0, 2)), "alpha");
    step(cx, second, |window, cx| window.press("ctrl-y", cx));
    apply_rows(cx, second);
    view(cx, second, "view-structure");
    assert_eq!(shown(cx, second, "structure-pending"), "1 change");
    apply_structure(cx, second);
    let names = structure::describe(store, &renamed).columns;
    assert_eq!(names[3].column.name, "amount");
    let driver = store.driver();
    let sql = format!(
        "SELECT name FROM {} WHERE id = 1",
        structure::quoted(store, &renamed)
    );
    let rows = common::block(async move { driver.execute(&sql).await }).unwrap();
    assert!(format!("{rows:?}").contains("changed"), "{rows:?}");
}

/// The question counts a column that someone else deleted.
#[gpui_kit::test]
fn an_apply_asks_about_a_column_that_went_on_the_server(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (table, fixture) = open_items(cx, dir.path(), Store::Postgres, "tog_gone");
    let window = fixture.window;
    change(cx, window, 0, 3, "a note");
    view(cx, window, "view-structure");
    structure::edit(cx, window, 1, structure::NAME, "title");
    table.run("ALTER TABLE {table} DROP COLUMN note");
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    structure::apply_review(cx, window);
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "discard-detail").ends_with("drops their values in column note.")
    });
    let columns = structure::describe(Store::Postgres, &table.name).columns;
    assert_eq!(columns[1].column.name, "name", "nothing ran");
    step(cx, window, |window, cx| window.click("discard-confirm", cx));
    applied(cx, window);
    view(cx, window, "view-data");
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, ("th", 2usize)) == "Sort by title"
            && label(window, "pending-count").is_empty()
    });
}

/// A change made while the apply runs was in no question.
#[gpui_kit::test]
fn changes_that_an_apply_dropped_unasked_are_named(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (table, fixture) = open_items(cx, dir.path(), Store::Postgres, "tog_late");
    let window = fixture.window;
    view(cx, window, "view-structure");
    structure::menu(
        cx,
        window,
        "structure-columns",
        cell_id(2, structure::NAME),
        "Delete column",
    );
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    table.run("BEGIN; LOCK TABLE {table} IN ACCESS SHARE MODE");
    structure::apply_review(cx, window);
    step(cx, window, |window, cx| window.press("escape", cx));
    view(cx, window, "view-data");
    change(cx, window, 0, 3, "late");
    view(cx, window, "view-structure");
    table.run("COMMIT");
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "structure-error")
            == "Dropped the values of 1 pending change to a row in column note, which the table \
                no longer has."
    });
}

/// The value editor outlives the end of an apply that moves its column.
#[gpui_kit::test]
fn a_value_is_saved_in_its_column_after_another_one_went(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (table, fixture) = open_items(cx, dir.path(), Store::Postgres, "tog_value");
    let window = fixture.window;
    view(cx, window, "view-structure");
    structure::menu(
        cx,
        window,
        "structure-columns",
        cell_id(1, structure::NAME),
        "Delete column",
    );
    step(cx, window, |window, cx| {
        window.click("structure-review-open", cx)
    });
    table.run("BEGIN; LOCK TABLE {table} IN ACCESS SHARE MODE");
    structure::apply_review(cx, window);
    step(cx, window, |window, cx| window.press("escape", cx));
    view(cx, window, "view-data");
    step(cx, window, |window, cx| window.click(cell_id(0, 3), cx));
    step(cx, window, |window, cx| window.press("shift-enter", cx));
    step(cx, window, |window, cx| {
        assert!(window.try_find("value-editor").is_some());
        window.press("ctrl-a", cx);
        window.input("long", cx);
    });
    table.run("COMMIT");
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, ("th", 2usize)) == "Sort by note"
    });
    step(cx, window, |window, cx| window.press("ctrl-s", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("value-editor").is_none()
            && common::cell(window, 0, 2).as_deref() == Some("long")
    });
    apply_rows(cx, window);
    assert_eq!(table.rows("note, qty", "id")[0], some(&["long", "1"]));
}
