//! Selecting many cells and rows, and acting on all of them, against the dev
//! databases in `dev/compose.yaml` and through the real window. Every test
//! here is live: it runs when `KRUST_LIVE=1`, on a scratch table of its own.

use std::path::Path;

use crate::common::{self, LIVE_WAIT, Scratch, Store, cell, cell_id, label};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ClipboardItem, Modifiers, MouseButton, ScrollDelta,
    TestAppContext, Window, point, px,
    test::{TestEventExt as _, TestWindowExt as _},
};

const ID: usize = 1;
const NAME: usize = 2;
const NOTE: usize = 3;
const QTY: usize = 4;

/// `id` that the server fills, `name text NOT NULL`, `note text`, `qty
/// integer`, with `rows` rows: id `n`, name `name n`, note `note n` for an
/// odd `n` and `NULL` for an even one, and qty `n * 10`.
fn items(store: Store, prefix: &str, rows: usize) -> Scratch {
    let id = match store {
        Store::Postgres => "id serial PRIMARY KEY",
        Store::MariaDb => "id int AUTO_INCREMENT PRIMARY KEY",
    };
    let series = match store {
        Store::Postgres => format!("generate_series(1, {rows}) AS s(n)"),
        Store::MariaDb => format!("(SELECT seq AS n FROM seq_1_to_{rows}) AS s"),
    };
    let text = |word: &str| match store {
        Store::Postgres => format!("'{word} ' || n"),
        Store::MariaDb => format!("concat('{word} ', n)"),
    };
    Scratch::create_in(
        store,
        prefix,
        &format!("{id}, name text NOT NULL, note text, qty integer"),
        &format!(
            "INSERT INTO {{table}} (name, note, qty) \
             SELECT {}, CASE WHEN n % 2 = 1 THEN {} END, n * 10 FROM {series} ORDER BY n",
            text("name"),
            text("note")
        ),
    )
}

/// Opens `scratch` and waits for its first page.
fn open(cx: &mut TestAppContext, dir: &Path, store: Store, scratch: &Scratch) -> AnyWindowHandle {
    let window = common::open_table_in(cx, dir, store, &scratch.name, false);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 0, NAME).as_deref() == Some("name 1")
    });
    window
}

fn step(cx: &mut TestAppContext, window: AnyWindowHandle, act: impl FnOnce(&mut Window, &mut App)) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        act(window, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    step(cx, window, |window, cx| window.press(key, cx));
}

/// Clicks a cell, or a row number with `col` 0, holding `modifiers`.
fn click(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    row: usize,
    col: usize,
    modifiers: Modifiers,
) {
    step(cx, window, |window, cx| {
        window.click_with_modifiers(cell_id(row, col), modifiers, cx)
    });
}

const PLAIN: Modifiers = Modifiers {
    control: false,
    alt: false,
    shift: false,
    platform: false,
    function: false,
};
const SHIFT: Modifiers = Modifiers {
    shift: true,
    ..PLAIN
};

fn ctrl() -> Modifiers {
    if cfg!(target_os = "macos") {
        Modifiers {
            platform: true,
            ..PLAIN
        }
    } else {
        Modifiers {
            control: true,
            ..PLAIN
        }
    }
}

/// `ctrl-c` with the platform's own modifier.
fn key(key: &str) -> String {
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    format!("{modifier}-{key}")
}

fn has(window: &mut Window, row: usize, col: usize, id: &'static str) -> bool {
    window.try_find(cell_id(row, col)).is_some()
        && window.within(cell_id(row, col)).try_find(id).is_some()
}

/// The table cells among the first `rows` rows that hold a `mark`, as
/// `(row, col)`. Column 0 is the row number.
fn marked(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    rows: usize,
    mark: &'static str,
) -> Vec<(usize, usize)> {
    cx.update_window(window, |_, window, _| {
        (0..rows)
            .flat_map(|row| (0..=QTY).map(move |col| (row, col)))
            .filter(|&(row, col)| has(window, row, col, mark))
            .collect()
    })
    .unwrap()
}

/// Every cell of rows `rows`, with their numbers.
fn whole(rows: &[usize]) -> Vec<(usize, usize)> {
    let cells = |row: &usize| (0..=QTY).map(|col| (*row, col)).collect::<Vec<_>>();
    rows.iter().flat_map(cells).collect()
}

fn text(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) -> String {
    cx.update_window(window, |_, window, _| label(window, id))
        .unwrap()
}

fn shown(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, col: usize) -> String {
    cx.update_window(window, |_, window, _| {
        cell(window, row, col).unwrap_or_default()
    })
    .unwrap()
}

fn clipboard(cx: &mut TestAppContext) -> String {
    cx.read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default()
}

fn wait_for_notice(cx: &mut TestAppContext, window: AnyWindowHandle, notice: &str) {
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "grid-notice") == notice
    });
}

fn menu_labels(cx: &mut TestAppContext, window: AnyWindowHandle, labels: &[&str]) -> Vec<String> {
    cx.update_window(window, |_, window, _| {
        let menu = window.within("popup-menu");
        labels
            .iter()
            .filter(|label| menu.try_find_by_label(label).is_some())
            .map(|label| label.to_string())
            .collect()
    })
    .unwrap()
}

fn menu_click(cx: &mut TestAppContext, window: AnyWindowHandle, item: &str) {
    step(cx, window, |window, cx| {
        let item = window
            .within("popup-menu")
            .find_by_label(item)
            .bounds()
            .center();
        window.pointer_move(item, None, cx);
        window.pointer_down(item, MouseButton::Left, cx);
        window.pointer_up(item, MouseButton::Left, cx);
    });
}

#[gpui_kit::test]
fn a_drag_and_shift_select_a_block_that_copies_as_tab_separated_text(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "sel_block", 8);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);

    let block = [(1, NAME), (1, NOTE), (2, NAME), (2, NOTE)];
    step(cx, window, |window, cx| {
        window.drag_to(cell_id(1, NAME), cell_id(2, NOTE), cx)
    });
    assert_eq!(marked(cx, window, 8, "selected"), block);
    // Only the rows of the block have their number tinted.
    assert_eq!(marked(cx, window, 8, "beside"), [(1, 0), (2, 0)]);
    let status = text(cx, window, "grid-status");
    assert!(
        status.starts_with("2 rows × 2 columns selected  ·  Rows 1–8 of 8"),
        "{status}"
    );
    press(cx, window, &key("c"));
    assert_eq!(clipboard(cx), "name 2\t\nname 3\tnote 3");
    assert_eq!(text(cx, window, "grid-notice"), "Copied 2 rows × 2 columns");
    // The mouse moves on without the button: the selection stays.
    step(cx, window, |window, cx| window.hover(cell_id(6, QTY), cx));
    assert_eq!(marked(cx, window, 8, "selected"), block);

    // Shift click moves the far corner, and Shift with the arrows goes on
    // from there.
    click(cx, window, 3, NOTE, PLAIN);
    click(cx, window, 2, QTY, SHIFT);
    let block = [(2, NOTE), (2, QTY), (3, NOTE), (3, QTY)];
    assert_eq!(marked(cx, window, 8, "selected"), block);
    press(cx, window, "shift-down");
    press(cx, window, "shift-left");
    assert_eq!(marked(cx, window, 8, "selected"), [(3, NOTE)]);
    press(cx, window, "shift-down");
    press(cx, window, "shift-end");
    let block = [(3, NOTE), (3, QTY), (4, NOTE), (4, QTY)];
    assert_eq!(marked(cx, window, 8, "selected"), block);

    // A plain arrow leaves the block for the cell beside its moving corner.
    press(cx, window, "up");
    assert_eq!(marked(cx, window, 8, "selected"), [(3, QTY)]);
    press(cx, window, &key("c"));
    assert_eq!(clipboard(cx), "40");
}

#[gpui_kit::test]
fn rows_picked_apart_copy_delete_and_restore_in_one_step(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "sel_rows", 8);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);

    click(cx, window, 0, 0, PLAIN);
    click(cx, window, 1, 0, SHIFT);
    click(cx, window, 3, 0, ctrl());
    click(cx, window, 5, 0, ctrl());
    click(cx, window, 6, 0, SHIFT);
    // Ctrl takes a picked row out again. A cell stands for its row.
    click(cx, window, 5, 0, ctrl());
    click(cx, window, 7, NOTE, ctrl());
    assert_eq!(marked(cx, window, 8, "selected"), whole(&[0, 1, 3, 6, 7]));
    click(cx, window, 7, NAME, ctrl());
    let rows = whole(&[0, 1, 3, 6]);
    assert_eq!(marked(cx, window, 8, "selected"), rows);
    assert_eq!(text(cx, window, "grid-status"), "4 rows selected");
    press(cx, window, &key("c"));
    assert_eq!(
        clipboard(cx),
        "1\tname 1\tnote 1\t10\n2\tname 2\t\t20\n4\tname 4\t\t40\n7\tname 7\tnote 7\t70"
    );
    assert_eq!(text(cx, window, "grid-notice"), "Copied 4 rows");

    // Delete from the footer. The rows stay selected, so Delete again takes
    // the marks back.
    step(cx, window, |window, cx| {
        window.click("selection-delete", cx)
    });
    let numbers = [(0, 0), (1, 0), (3, 0), (6, 0)];
    assert_eq!(marked(cx, window, 8, "deleted"), numbers);
    assert_eq!(text(cx, window, "pending-count"), "4 changes");
    assert_eq!(text(cx, window, "undo-step"), "Undo delete 4 rows");
    assert_eq!(text(cx, window, "selection-delete"), "Restore");
    press(cx, window, "delete");
    assert_eq!(marked(cx, window, 8, "deleted"), []);
    assert_eq!(text(cx, window, "undo-step"), "Undo restore 4 rows");

    // Each was one step.
    press(cx, window, &key("z"));
    assert_eq!(marked(cx, window, 8, "deleted"), numbers);
    press(cx, window, &key("z"));
    assert_eq!(marked(cx, window, 8, "deleted"), []);
    assert_eq!(text(cx, window, "pending-count"), "");

    // With one row marked already, Delete marks the others too.
    click(cx, window, 2, NAME, PLAIN);
    press(cx, window, "delete");
    click(cx, window, 1, 0, PLAIN);
    click(cx, window, 3, 0, SHIFT);
    press(cx, window, "delete");
    assert_eq!(marked(cx, window, 8, "deleted"), [(1, 0), (2, 0), (3, 0)]);
    assert_eq!(text(cx, window, "undo-step"), "Undo delete 2 rows");

    press(cx, window, "escape");
    assert_eq!(marked(cx, window, 8, "selected"), []);
    assert!(text(cx, window, "grid-status").starts_with("Rows 1–8 of 8"));
}

#[gpui_kit::test]
fn a_paste_past_the_end_edits_rows_and_adds_new_ones(cx: &mut TestAppContext) {
    paste_past_the_end(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_a_paste_past_the_end_edits_rows_and_adds_new_ones(cx: &mut TestAppContext) {
    paste_past_the_end(cx, Store::MariaDb);
}

fn paste_past_the_end(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let scratch = items(store, "sel_paste", 4);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &scratch);

    // Four rows of three columns, as a spreadsheet copies them, from the
    // third row and the third column: two columns fit.
    let sheet = "a\t1\tx\r\n\"two\nlines\"\t2\tx\r\n\t\tx\r\nd\t\tx\r\n";
    cx.write_to_clipboard(ClipboardItem::new_string(sheet.into()));
    // The paste starts at the top left of a selection, whatever its shape.
    click(cx, window, 3, QTY, PLAIN);
    click(cx, window, 2, NOTE, SHIFT);
    press(cx, window, &key("v"));

    let status = text(cx, window, "grid-status");
    assert!(status.starts_with("Rows 1–4 of 4 + 2 new"), "{status}");
    assert!(
        status.ends_with("Pasted 4 rows × 2 columns  ·  1 column didn't fit"),
        "{status}"
    );
    let block: Vec<_> = (2..6).flat_map(|row| [(row, NOTE), (row, QTY)]).collect();
    assert_eq!(marked(cx, window, 6, "pasted"), block);
    assert_eq!(marked(cx, window, 6, "draft"), [(4, 0), (5, 0)]);
    assert_eq!(text(cx, window, "pending-count"), "4 changes");
    let shows = |cx: &mut TestAppContext, row| {
        (1..=QTY)
            .map(|col| shown(cx, window, row, col))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        shown(cx, window, 4, 0),
        "5",
        "new rows go on after the last"
    );
    assert_eq!(shows(cx, 2), ["3", "name 3", "a", "1"]);
    assert_eq!(shows(cx, 3), ["4", "name 4", "two↵lines", "2"]);
    // An empty cell is empty text in a text column, and no value in a
    // number column.
    assert_eq!(shows(cx, 4), ["auto", "DEFAULT", "", "NULL"]);
    assert_eq!(shows(cx, 5), ["auto", "DEFAULT", "d", "NULL"]);

    // The outline goes with the next selection.
    click(cx, window, 0, NAME, PLAIN);
    assert_eq!(marked(cx, window, 6, "pasted"), []);
    assert!(!text(cx, window, "grid-status").contains("Pasted"));

    // One step, all of it.
    assert_eq!(
        text(cx, window, "undo-step"),
        "Undo paste 4 rows × 2 columns"
    );
    press(cx, window, &key("z"));
    assert_eq!(text(cx, window, "pending-count"), "");
    assert_eq!(shown(cx, window, 3, NOTE), "NULL");
    step(cx, window, |window, cx| {
        window.click(cell_id(0, NAME), cx);
        let redo = if cfg!(target_os = "macos") {
            "cmd-shift-z"
        } else {
            "ctrl-y"
        };
        window.press(redo, cx);
    });
    assert_eq!(text(cx, window, "pending-count"), "4 changes");

    // The new rows need a name; then all of it reaches the table.
    let name = ClipboardItem::new_string("e\nf".into());
    cx.write_to_clipboard(name);
    click(cx, window, 4, NAME, PLAIN);
    press(cx, window, &key("v"));
    assert_eq!(text(cx, window, "pending-count"), "4 changes");
    step(cx, window, |window, cx| window.click("review-open", cx));
    step(cx, window, |window, cx| window.click("review-apply", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("review-dialog").is_none() && window.try_find("pending-count").is_none()
    });
    let some = |value: &str| Some(value.to_string());
    assert_eq!(
        scratch.rows("name, note, qty", "id")[2..],
        [
            vec![some("name 3"), some("a"), some("1")],
            vec![some("name 4"), some("two\nlines"), some("2")],
            vec![some("e"), some(""), None],
            vec![some("f"), some("d"), None],
        ]
    );
}

#[gpui_kit::test]
fn a_paste_on_a_new_row_adds_more_new_rows(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "sel_new_rows", 4);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);
    for _ in 0..2 {
        step(cx, window, |window, cx| window.click("add-row", cx));
        press(cx, window, "escape");
    }
    cx.write_to_clipboard(ClipboardItem::new_string("a\nb\nc".into()));
    click(cx, window, 1, NAME, PLAIN);
    press(cx, window, &key("v"));
    let drafts = [(0, 0), (1, 0), (2, 0), (3, 0)];
    assert_eq!(marked(cx, window, 8, "draft"), drafts);
    let names: Vec<_> = (0..5).map(|row| shown(cx, window, row, NAME)).collect();
    assert_eq!(names, ["DEFAULT", "a", "b", "c", "name 1"]);
    assert_eq!(marked(cx, window, 8, "changed"), []);
    let block = [(1, NAME), (2, NAME), (3, NAME)];
    assert_eq!(marked(cx, window, 8, "pasted"), block);

    // Shift goes on from the end of the pasted block.
    press(cx, window, "shift-right");
    press(cx, window, "shift-down");
    let block: Vec<_> = (1..5).flat_map(|row| [(row, NAME), (row, NOTE)]).collect();
    assert_eq!(marked(cx, window, 8, "selected"), block);
}

#[gpui_kit::test]
fn pasted_rows_leave_the_key_to_the_database(cx: &mut TestAppContext) {
    pasted_rows(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_pasted_rows_leave_the_key_to_the_database(cx: &mut TestAppContext) {
    pasted_rows(cx, Store::MariaDb);
}

fn pasted_rows(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let scratch = items(store, "sel_ids", 5);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &scratch);
    let ids = |cx: &mut TestAppContext, rows: std::ops::Range<usize>| -> Vec<String> {
        rows.map(|row| shown(cx, window, row, ID)).collect()
    };

    // Rows 1 and 2 over the last row and past it.
    click(cx, window, 0, 0, PLAIN);
    click(cx, window, 1, 0, SHIFT);
    press(cx, window, &key("c"));
    click(cx, window, 4, 0, PLAIN);
    press(cx, window, &key("v"));
    assert_eq!(ids(cx, 4..6), ["5", "auto"]);
    let status = text(cx, window, "grid-status");
    assert!(
        status.ends_with("Pasted 2 rows × 4 columns  ·  1 generated column skipped"),
        "{status}"
    );
    apply(cx, window);
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 5, NAME).as_deref() == Some("name 2")
    });

    // A new row, then a cut: the rows keep their keys in it. A second paste
    // of them is a copy.
    step(cx, window, |window, cx| window.click("add-row", cx));
    press(cx, window, "escape");
    click(cx, window, 3, 0, PLAIN);
    click(cx, window, 4, 0, SHIFT);
    press(cx, window, &key("x"));
    click(cx, window, 0, 0, PLAIN);
    press(cx, window, &key("v"));
    assert_eq!(ids(cx, 0..3), ["3", "4", "1"]);
    let status = text(cx, window, "grid-status");
    assert!(status.ends_with("Pasted 2 rows × 4 columns"), "{status}");
    step(cx, window, |window, cx| window.click("add-row", cx));
    press(cx, window, "escape");
    click(cx, window, 2, 0, PLAIN);
    press(cx, window, &key("v"));
    assert_eq!(ids(cx, 0..5), ["3", "4", "auto", "auto", "1"]);
    apply(cx, window);
    let names: Vec<_> = scratch
        .rows("id, name", "id")
        .into_iter()
        .map(|row| row.into_iter().map(Option::unwrap).collect::<Vec<_>>())
        .collect();
    assert_eq!(
        names[..5],
        [
            ["1", "name 1"],
            ["2", "name 2"],
            ["3", "name 3"],
            ["4", "name 4"],
            ["5", "name 1"],
        ]
    );
    assert_eq!(
        names[5..].iter().map(|row| &row[1]).collect::<Vec<_>>(),
        ["name 2", "name 3", "name 4"]
    );
}

#[gpui_kit::test]
fn columns_that_the_server_computes_are_left_to_it(cx: &mut TestAppContext) {
    computed_columns(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_columns_that_the_server_computes_are_left_to_it(cx: &mut TestAppContext) {
    computed_columns(cx, Store::MariaDb);
}

fn computed_columns(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let columns = match store {
        Store::Postgres => {
            "id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name text, \
             big text GENERATED ALWAYS AS (upper(name)) STORED"
        }
        Store::MariaDb => {
            "id int AUTO_INCREMENT PRIMARY KEY, name varchar(20), \
             big varchar(20) AS (upper(name)) STORED"
        }
    };
    let scratch = Scratch::create_in(
        store,
        "sel_generated",
        columns,
        "INSERT INTO {table} (name) VALUES ('a'), ('b'), ('c')",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table_in(cx, dir.path(), store, &scratch.name, false);
    // Row 1 over the last row and past it, and row 2 twice.
    click(cx, window, 0, 0, PLAIN);
    click(cx, window, 1, 0, SHIFT);
    press(cx, window, &key("c"));
    click(cx, window, 2, 0, PLAIN);
    press(cx, window, &key("v"));
    let status = text(cx, window, "grid-status");
    assert!(status.ends_with("2 generated columns skipped"), "{status}");
    click(cx, window, 1, 0, PLAIN);
    press(cx, window, &key("d"));
    press(cx, window, "escape");
    // NULL over a name and the column made of it.
    click(cx, window, 1, NAME, PLAIN);
    click(cx, window, 1, NOTE, SHIFT);
    step(cx, window, |window, cx| {
        window.right_click(cell_id(1, NAME), cx)
    });
    menu_click(cx, window, "Set 1 cell to NULL");
    assert_eq!(
        text(cx, window, "grid-notice"),
        "Set 1 cell to NULL  ·  1 generated column skipped"
    );
    apply(cx, window);
    let mut want = vec![some(&["", ""]), some(&["b", "B"]), some(&["a", "A"])];
    want[0] = vec![None, None];
    let rows = scratch.rows("name, big", "id");
    assert_eq!(rows[..3], want);
    assert_eq!(rows[3..], [some(&["b", "B"]), some(&["b", "B"])]);
}

/// A binary key is not text that finds the row again.
#[gpui_kit::test]
fn rows_with_a_binary_key_are_counted_as_skipped(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = Scratch::create_in(
        Store::MariaDb,
        "sel_binary_key",
        "id binary(2) PRIMARY KEY, note text",
        "INSERT INTO {table} VALUES (unhex('0001'), 'a'), (unhex('0002'), 'b')",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table_in(cx, dir.path(), Store::MariaDb, &scratch.name, false);
    let skipped = "2 rows with a binary primary key skipped";
    click(cx, window, 0, 2, PLAIN);
    click(cx, window, 1, 2, SHIFT);
    press(cx, window, &key("x"));
    let notice = text(cx, window, "grid-notice");
    assert_eq!(notice, format!("Copied 2 rows × 1 column  ·  {skipped}"));
    press(cx, window, &key("v"));
    let status = text(cx, window, "grid-status");
    assert!(status.ends_with(skipped), "{status}");
    press(cx, window, "delete");
    assert_eq!(text(cx, window, "grid-notice"), skipped);
    assert_eq!(text(cx, window, "pending-count"), "");
}

#[gpui_kit::test]
fn null_and_empty_text_survive_a_copy_inside_krust(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "sel_null", 4);
    scratch.run("UPDATE {table} SET note = '' WHERE id = 1");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);

    // `''` and `NULL` from rows 1 and 2 over `note 3` and `NULL`.
    click(cx, window, 0, NOTE, PLAIN);
    click(cx, window, 1, NOTE, SHIFT);
    press(cx, window, &key("c"));
    click(cx, window, 2, NOTE, PLAIN);
    press(cx, window, &key("v"));
    assert_eq!(shown(cx, window, 2, NOTE), "");
    assert_eq!(shown(cx, window, 3, NOTE), "NULL");
    // `NULL` over `NULL` is no change.
    assert_eq!(text(cx, window, "pending-count"), "1 change");

    // A `NULL` does not go into a NOT NULL column, and the footer says so.
    click(cx, window, 2, NAME, PLAIN);
    press(cx, window, &key("v"));
    assert_eq!(shown(cx, window, 2, NAME), "");
    assert_eq!(shown(cx, window, 3, NAME), "name 4");
    let status = text(cx, window, "grid-status");
    assert!(
        status.ends_with("1 NULL skipped in NOT NULL columns"),
        "{status}"
    );
}

/// `id`, `data` and `tag`, two binary columns, with the server's hex function.
fn binaries(store: Store, prefix: &str, setup: &str) -> (Scratch, &'static str) {
    let (columns, hex) = match store {
        Store::Postgres => (
            "id serial PRIMARY KEY, data bytea, tag bytea",
            "encode(data, 'hex'), encode(tag, 'hex')",
        ),
        Store::MariaDb => (
            "id int AUTO_INCREMENT PRIMARY KEY, data blob, tag binary(2)",
            "lower(hex(data)), lower(hex(tag))",
        ),
    };
    let setup = setup.replace(
        "{hex}",
        match store {
            Store::Postgres => "decode",
            Store::MariaDb => "unhex",
        },
    );
    let setup = match store {
        Store::Postgres => setup.replace("')", "', 'hex')"),
        Store::MariaDb => setup,
    };
    (Scratch::create_in(store, prefix, columns, &setup), hex)
}

/// Opens Review and applies every pending change.
fn apply(cx: &mut TestAppContext, window: AnyWindowHandle) {
    step(cx, window, |window, cx| window.click("review-open", cx));
    step(cx, window, |window, cx| window.click("review-apply", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        assert_eq!(label(window, "review-error"), "");
        window.try_find("review-dialog").is_none() && window.try_find("pending-count").is_none()
    });
}

fn some(values: &[&str]) -> Vec<Option<String>> {
    values.iter().map(|value| Some(value.to_string())).collect()
}

#[gpui_kit::test]
fn copied_bytes_paste_as_the_same_bytes(cx: &mut TestAppContext) {
    copied_bytes(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_copied_bytes_paste_as_the_same_bytes(cx: &mut TestAppContext) {
    copied_bytes(cx, Store::MariaDb);
}

fn copied_bytes(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let (scratch, hex) = binaries(
        store,
        "sel_bytes",
        "INSERT INTO {table} (data, tag) VALUES ({hex}('dead00ff'), {hex}('5c78')), \
         (NULL, NULL), (NULL, NULL)",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table_in(cx, dir.path(), store, &scratch.name, false);
    const DATA: usize = 2;
    const TAG: usize = 3;

    click(cx, window, 0, DATA, PLAIN);
    click(cx, window, 0, TAG, SHIFT);
    press(cx, window, &key("c"));
    assert_eq!(clipboard(cx), "\\xdead00ff\t\\x5c78");
    // Over itself, nothing changes.
    press(cx, window, &key("v"));
    assert_eq!(text(cx, window, "pending-count"), "");
    click(cx, window, 1, DATA, PLAIN);
    press(cx, window, &key("v"));
    assert_eq!(shown(cx, window, 1, DATA), r"\xdead00ff · 4 bytes");

    // The hex text that another app gives back, and what a user types.
    cx.write_to_clipboard(ClipboardItem::new_string(r"\xdead00FF".into()));
    click(cx, window, 2, DATA, PLAIN);
    press(cx, window, &key("v"));
    click(cx, window, 2, TAG, PLAIN);
    step(cx, window, |window, cx| {
        window.press("enter", cx);
        window.input(r"\x0041", cx);
        window.press("enter", cx);
    });

    apply(cx, window);
    assert_eq!(
        scratch.rows(hex, "id"),
        [
            some(&["dead00ff", "5c78"]),
            some(&["dead00ff", "5c78"]),
            some(&["dead00ff", "0041"]),
        ]
    );
}

#[gpui_kit::test]
fn long_bytes_move_and_duplicate_whole(cx: &mut TestAppContext) {
    long_bytes(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_long_bytes_move_and_duplicate_whole(cx: &mut TestAppContext) {
    long_bytes(cx, Store::MariaDb);
}

/// The grid holds the first 64 bytes of a binary value.
fn long_bytes(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let long = "00ff5c27".repeat(100);
    let (scratch, hex) = binaries(
        store,
        "sel_long",
        &format!(
            "INSERT INTO {{table}} (data, tag) VALUES ({{hex}}('{long}'), {{hex}}('0001')), \
             ({{hex}}('{long}aa'), {{hex}}('0002')), (NULL, {{hex}}('0003'))"
        ),
    );
    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table_in(cx, dir.path(), store, &scratch.name, false);
    const DATA: usize = 2;
    let changes = |cx: &mut TestAppContext, count: &'static str| {
        common::settle(cx, window, LIVE_WAIT, move |window, _| {
            label(window, "pending-count") == count
        });
    };

    // Cut a cell, and paste it below.
    click(cx, window, 0, DATA, PLAIN);
    press(cx, window, &key("x"));
    changes(cx, "1 change");
    assert_eq!(clipboard(cx), format!("\\x{long}"));
    click(cx, window, 2, DATA, PLAIN);
    press(cx, window, &key("v"));
    // Duplicate the row under it.
    click(cx, window, 1, 0, PLAIN);
    press(cx, window, &key("d"));
    changes(cx, "3 changes");
    apply(cx, window);
    let moved = format!("{long}aa");
    let mut want = [
        some(&["", "0001"]),
        some(&[&moved, "0002"]),
        some(&[&long, "0003"]),
        some(&[&moved, "0002"]),
    ];
    want[0][0] = None;
    assert_eq!(scratch.rows(hex, "id"), want);
}

#[gpui_kit::test]
fn bytes_too_big_to_read_whole_are_not_cut(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = Scratch::create(
        "sel_big",
        "id serial PRIMARY KEY, note text, data bytea",
        "INSERT INTO {table} (note, data) VALUES \
         ('a', decode(repeat('ab', 17 * 1024 * 1024), 'hex')), ('b', NULL)",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table(cx, dir.path(), &scratch.name);
    cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
    for (keys, done) in [("x", "cut"), ("d", "duplicated")] {
        click(cx, window, 0, 0, PLAIN);
        press(cx, window, &key(keys));
        assert_eq!(
            text(cx, window, "grid-notice"),
            format!("1 binary value could not be read whole. Nothing was {done}.")
        );
        assert_eq!(text(cx, window, "pending-count"), "");
        press(cx, window, "escape");
    }
    assert_eq!(clipboard(cx), "before");

    // A copy takes the start for other apps. A paste leaves it out and says
    // so.
    click(cx, window, 0, NOTE - 1, PLAIN);
    click(cx, window, 0, NOTE, SHIFT);
    press(cx, window, &key("c"));
    assert_eq!(
        text(cx, window, "grid-notice"),
        "Copied 1 row × 2 columns · 1 binary value cut to 64 bytes"
    );
    click(cx, window, 1, NOTE - 1, PLAIN);
    press(cx, window, &key("v"));
    assert_eq!(shown(cx, window, 1, NOTE - 1), "a");
    assert_eq!(shown(cx, window, 1, NOTE), "NULL");
    let status = text(cx, window, "grid-status");
    assert!(
        status.ends_with("1 binary value skipped: only the first 64 bytes were copied"),
        "{status}"
    );
}

#[gpui_kit::test]
fn cut_and_set_null_leave_not_null_columns(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "sel_cut", 6);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);

    // Cut `name` and `note` of rows 1 to 3, over a row marked for delete.
    click(cx, window, 1, NAME, PLAIN);
    press(cx, window, "delete");
    click(cx, window, 0, NAME, PLAIN);
    click(cx, window, 2, NOTE, SHIFT);
    press(cx, window, &key("x"));
    assert_eq!(clipboard(cx), "name 1\tnote 1\nname 2\t\nname 3\tnote 3");
    assert_eq!(text(cx, window, "undo-step"), "Undo cut 2 cells");
    assert_eq!(
        text(cx, window, "grid-notice"),
        "Copied 3 rows × 2 columns  ·  2 cells in NOT NULL columns kept  ·  \
         1 row marked for delete skipped"
    );
    for row in [0, 2] {
        assert_eq!(shown(cx, window, row, NAME), format!("name {}", row + 1));
        assert_eq!(shown(cx, window, row, NOTE), "NULL");
    }
    press(cx, window, &key("z"));
    assert_eq!(shown(cx, window, 0, NOTE), "note 1");
    assert_eq!(text(cx, window, "pending-count"), "1 change");

    // Set NULL on whole rows, from the menu. The marked row does not count.
    click(cx, window, 0, 0, PLAIN);
    click(cx, window, 2, 0, SHIFT);
    step(cx, window, |window, cx| {
        window.right_click(cell_id(1, QTY), cx)
    });
    menu_click(cx, window, "Set 4 cells to NULL");
    assert_eq!(text(cx, window, "undo-step"), "Undo set 4 cells to NULL");
    assert_eq!(marked(cx, window, 6, "selected"), whole(&[0, 1, 2]));
    for row in [0, 2] {
        assert_eq!(shown(cx, window, row, NOTE), "NULL");
        assert_eq!(shown(cx, window, row, QTY), "NULL");
        assert_eq!(shown(cx, window, row, NAME), format!("name {}", row + 1));
    }
    press(cx, window, &key("z"));

    // One cell that cannot be cut: nothing changes, and the message says so.
    click(cx, window, 3, NAME, PLAIN);
    press(cx, window, &key("x"));
    assert_eq!(clipboard(cx), "name 4");
    assert_eq!(
        text(cx, window, "grid-notice"),
        "Copied 1 cell  ·  1 cell in a NOT NULL column kept"
    );
    assert_eq!(text(cx, window, "pending-count"), "1 change");

    // Cut on whole rows marks them for delete.
    click(cx, window, 3, 0, PLAIN);
    click(cx, window, 4, 0, SHIFT);
    press(cx, window, &key("x"));
    assert_eq!(clipboard(cx), "4\tname 4\t\t40\n5\tname 5\tnote 5\t50");
    assert_eq!(marked(cx, window, 6, "deleted"), [(1, 0), (3, 0), (4, 0)]);
}

#[gpui_kit::test]
fn the_menu_acts_on_the_selection_it_opens_in(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "sel_menu", 6);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);
    let items = [
        "Edit cell",
        "Cut",
        "Copy",
        "Copy with column names",
        "Paste",
        "Set 4 cells to NULL",
        "Copy 2 whole rows",
        "Copy row",
        "Restore 1 row",
        "Delete 1 row",
        "Delete 2 rows",
        "Delete row",
    ];

    click(cx, window, 1, NOTE, PLAIN);
    click(cx, window, 2, QTY, SHIFT);
    step(cx, window, |window, cx| {
        window.right_click(cell_id(2, NOTE), cx)
    });
    let block = [(1, NOTE), (1, QTY), (2, NOTE), (2, QTY)];
    assert_eq!(marked(cx, window, 6, "selected"), block);
    assert_eq!(
        menu_labels(cx, window, &items),
        [
            "Cut",
            "Copy",
            "Copy with column names",
            "Paste",
            "Set 4 cells to NULL",
            "Copy 2 whole rows",
            "Delete 2 rows"
        ]
    );
    menu_click(cx, window, "Copy with column names");
    assert_eq!(clipboard(cx), "note\tqty\n\t20\nnote 3\t30");

    step(cx, window, |window, cx| {
        window.right_click(cell_id(1, NOTE), cx)
    });
    menu_click(cx, window, "Copy 2 whole rows");
    assert_eq!(clipboard(cx), "2\tname 2\t\t20\n3\tname 3\tnote 3\t30");

    // Outside the block, the cell under the mouse is selected first.
    step(cx, window, |window, cx| {
        window.right_click(cell_id(4, NAME), cx)
    });
    assert_eq!(marked(cx, window, 6, "selected"), [(4, NAME)]);
    assert_eq!(
        menu_labels(cx, window, &items),
        [
            "Edit cell",
            "Cut",
            "Copy",
            "Copy with column names",
            "Paste",
            "Copy row",
            "Delete row"
        ]
    );
    menu_click(cx, window, "Delete row");
    assert_eq!(marked(cx, window, 6, "deleted"), [(4, 0)]);

    // One marked row among the picked ones: it can be restored alone.
    click(cx, window, 3, 0, PLAIN);
    click(cx, window, 4, 0, SHIFT);
    step(cx, window, |window, cx| {
        window.right_click(cell_id(3, NAME), cx)
    });
    let labels = menu_labels(cx, window, &items);
    assert!(labels.contains(&"Restore 1 row".into()) && labels.contains(&"Delete 1 row".into()));
    menu_click(cx, window, "Restore 1 row");
    assert_eq!(marked(cx, window, 6, "deleted"), []);
    assert_eq!(text(cx, window, "undo-step"), "Undo restore row");
}

#[gpui_kit::test]
fn duplicating_rows_adds_and_selects_the_new_ones(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "sel_dup", 5);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);

    click(cx, window, 1, 0, PLAIN);
    click(cx, window, 4, 0, ctrl());
    press(cx, window, &key("d"));
    assert_eq!(text(cx, window, "pending-count"), "2 changes");
    assert_eq!(text(cx, window, "undo-step"), "Undo duplicate 2 rows");
    assert_eq!(marked(cx, window, 7, "draft"), [(0, 0), (1, 0)]);
    assert_eq!(marked(cx, window, 7, "selected"), whole(&[0, 1]));
    for (row, name, note) in [(0, "name 2", "NULL"), (1, "name 5", "note 5")] {
        assert_eq!(shown(cx, window, row, ID), "auto");
        assert_eq!(shown(cx, window, row, NAME), name);
        assert_eq!(shown(cx, window, row, NOTE), note);
    }

    // Delete drops the new row and marks the table's row beside it, as one
    // step. The rows moved, so nothing stays selected.
    click(cx, window, 1, 0, PLAIN);
    click(cx, window, 2, 0, SHIFT);
    press(cx, window, "delete");
    assert_eq!(marked(cx, window, 6, "draft"), [(0, 0)]);
    assert_eq!(marked(cx, window, 6, "deleted"), [(1, 0)]);
    assert_eq!(marked(cx, window, 6, "selected"), []);
    press(cx, window, &key("z"));
    assert_eq!(marked(cx, window, 7, "draft"), [(0, 0), (1, 0)]);
    assert_eq!(marked(cx, window, 7, "deleted"), []);
}

#[gpui_kit::test]
fn a_selection_goes_when_the_rows_move(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "sel_moves", 6);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);
    let pick = |cx: &mut TestAppContext, first: usize| {
        click(cx, window, first, 0, PLAIN);
        click(cx, window, first + 1, 0, SHIFT);
        assert_eq!(
            marked(cx, window, 7, "selected"),
            whole(&[first, first + 1])
        );
    };

    // Sorted the other way round, the picked places hold other rows.
    pick(cx, 0);
    for _ in 0..2 {
        step(cx, window, |window, cx| window.click(("th", ID), cx));
    }
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 0, ID).as_deref() == Some("6")
    });
    assert_eq!(marked(cx, window, 6, "selected"), []);
    press(cx, window, "delete");
    assert_eq!(text(cx, window, "pending-count"), "");

    // Another client adds a row in front, and the grid reads again.
    pick(cx, 0);
    scratch.run("INSERT INTO {table} (id, name) VALUES (99, 'in front')");
    step(cx, window, |window, cx| window.click("reload-rows", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 0, ID).as_deref() == Some("99")
    });
    assert_eq!(marked(cx, window, 7, "selected"), []);

    // Add row puts a new row in front; its editor is what is selected.
    pick(cx, 1);
    step(cx, window, |window, cx| window.click("add-row", cx));
    assert_eq!(marked(cx, window, 7, "selected"), []);
}

#[gpui_kit::test]
fn a_read_only_table_copies_but_does_not_change(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = Scratch::create(
        "sel_read_only",
        "id int, name text",
        "INSERT INTO {table} VALUES (1, 'name 1'), (2, 'name 2')",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);
    press(cx, window, "escape");
    click(cx, window, 0, 0, PLAIN);
    press(cx, window, &key("a"));
    assert_eq!(text(cx, window, "grid-status"), "2 rows selected");
    press(cx, window, &key("c"));
    assert_eq!(clipboard(cx), "1\tname 1\n2\tname 2");

    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("selection-copy").is_some());
        assert!(window.try_find("selection-delete").is_none());
        assert!(window.try_find("selection-duplicate").is_none());
    })
    .unwrap();
    for keys in ["x", "v", "d"] {
        press(cx, window, "escape");
        click(cx, window, 0, 0, PLAIN);
        press(cx, window, &key(keys));
        assert_eq!(
            text(cx, window, "grid-notice"),
            "Read-only: this table has no primary key.",
            "ctrl-{keys}"
        );
    }
    assert_eq!(shown(cx, window, 0, NAME), "name 1");
    assert_eq!(clipboard(cx), "1\tname 1\n2\tname 2");

    step(cx, window, |window, cx| {
        window.right_click(cell_id(1, NAME), cx)
    });
    let items = ["Edit cell", "Cut", "Copy", "Paste", "Set NULL", "Copy row"];
    assert_eq!(menu_labels(cx, window, &items), ["Copy", "Copy row"]);
}

#[gpui_kit::test]
fn all_rows_reach_past_the_rows_the_grid_holds(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    // The grid holds the first pages; the last rows only come from a read.
    let scratch = items(Store::Postgres, "sel_all", 2_300);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);
    click(cx, window, 0, NAME, PLAIN);
    press(cx, window, &key("a"));
    press(cx, window, &key("c"));
    wait_for_notice(cx, window, "Copied 2,300 rows");
    let copied = clipboard(cx);
    assert_eq!(copied.lines().count(), 2_300);
    assert_eq!(copied.lines().last(), Some("2300\tname 2300\t\t23000"));

    // Only a read tells how many of these rows are marked, so the footer and
    // the menu name no number, and each does what it says.
    let changes = |cx: &mut TestAppContext, count: &'static str| {
        common::settle(cx, window, LIVE_WAIT, move |window, _| {
            label(window, "pending-count") == count
                && !label(window, "grid-status").contains("Reading")
        });
    };
    press(cx, window, "delete");
    changes(cx, "2300 changes");
    assert_eq!(text(cx, window, "undo-step"), "Undo delete 2,300 rows");
    assert_eq!(text(cx, window, "selection-delete"), "Delete");
    step(cx, window, |window, cx| {
        window.click("selection-delete", cx)
    });
    wait_for_notice(
        cx,
        window,
        "The selected rows are marked for delete already.",
    );
    assert_eq!(text(cx, window, "pending-count"), "2300 changes");

    let open_menu = |cx: &mut TestAppContext| {
        step(cx, window, |window, cx| {
            window.right_click(cell_id(1, NAME), cx)
        });
    };
    open_menu(cx);
    let items = [
        "Set cells to NULL",
        "Restore rows",
        "Restore 500 rows",
        "Delete rows",
        "Delete 1,800 rows",
    ];
    assert_eq!(
        menu_labels(cx, window, &items),
        ["Set cells to NULL", "Restore rows", "Delete rows"]
    );
    menu_click(cx, window, "Delete rows");
    wait_for_notice(
        cx,
        window,
        "The selected rows are marked for delete already.",
    );
    assert_eq!(text(cx, window, "pending-count"), "2300 changes");
    open_menu(cx);
    menu_click(cx, window, "Restore rows");
    changes(cx, "");
    assert_eq!(text(cx, window, "undo-step"), "Undo restore 2,300 rows");
}

/// MariaDB plans a filter without an index as a read of every row.
#[gpui_kit::test]
fn all_rows_of_a_filter_are_as_many_as_match(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = many_items(Store::MariaDb, "sel_filter");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::MariaDb, &scratch);
    step(cx, window, |window, cx| {
        window.click("grid-search", cx);
        window.input("name 1", cx);
        window.press("enter", cx);
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 1, NAME).as_deref() == Some("name 10")
    });
    click(cx, window, 0, 0, PLAIN);
    press(cx, window, &key("a"));
    let status = text(cx, window, "grid-status");
    assert!(status.starts_with("about 1"), "{status}");
    press(cx, window, "delete");
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        assert_eq!(label(window, "grid-notice"), "");
        label(window, "pending-count") == "3112 changes"
    });
}

#[gpui_kit::test]
fn too_many_rows_do_nothing_and_say_so(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table(cx, dir.path(), "big_table");
    cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
    click(cx, window, 0, 1, PLAIN);
    press(cx, window, &key("a"));
    assert_eq!(
        text(cx, window, "grid-status"),
        "about 1,000,000 rows selected"
    );
    // The count is an estimate, so only the read finds out.
    press(cx, window, &key("c"));
    wait_for_notice(
        cx,
        window,
        "More than 100,000 rows are selected. This works on up to 100,000.",
    );
    assert_eq!(clipboard(cx), "before");
    press(cx, window, "delete");
    wait_for_notice(
        cx,
        window,
        "More than 10,000 rows are selected. This works on up to 10,000.",
    );
    assert_eq!(text(cx, window, "pending-count"), "");
}

/// A table of exactly one page: the grid shows one row more than there is
/// until it reads on.
#[gpui_kit::test]
fn a_paste_finds_the_real_end_of_the_table(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "sel_end", 1_000);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);
    // The whole block starts on a held row and runs past the held pages.
    let lines: Vec<String> = (0..1_002).map(|n| format!("pasted {n}")).collect();
    cx.write_to_clipboard(ClipboardItem::new_string(lines.join("\n")));
    click(cx, window, 1, NAME, PLAIN);
    press(cx, window, &key("v"));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "pending-count") == "1002 changes"
    });
    let status = text(cx, window, "grid-status");
    assert!(status.contains("of 1,000 + 3 new"), "{status}");

    // Every row past the first got its own value, and three are new.
    step(cx, window, |window, cx| window.click("review-open", cx));
    step(cx, window, |window, cx| window.click("review-apply", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("review-dialog").is_none() && window.try_find("pending-count").is_none()
    });
    let names = scratch.rows("name", "id");
    assert_eq!(names.len(), 1_003);
    assert_eq!(names[0], [Some("name 1".to_string())]);
    for (n, name) in names[1..].iter().enumerate() {
        assert_eq!(name[0].as_deref(), Some(lines[n].as_str()));
    }
}

#[gpui_kit::test]
fn a_drag_past_the_edge_scrolls_and_goes_on_selecting(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "sel_scroll", 400);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);
    let below = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let start = window.find(cell_id(5, 0)).bounds().center();
            let below = point(
                start.x,
                window.find("grid-status").bounds().center().y + px(40.),
            );
            window.pointer_down(start, MouseButton::Left, cx);
            window.pointer_move(below, Some(MouseButton::Left), cx);
            below
        })
        .unwrap();
    // Each tick of the clock scrolls once.
    let on_screen = |cx: &mut TestAppContext, row| {
        cx.update_window(window, |_, window, _| {
            window.try_find(cell_id(row, 0)).is_some()
        })
        .unwrap()
    };
    let mut ticks = 0;
    while !on_screen(cx, 200) {
        ticks += 1;
        assert!(ticks < 400, "the grid does not scroll");
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(50));
        step(cx, window, |_, _| {});
    }
    step(cx, window, |window, cx| {
        window.pointer_up(below, MouseButton::Left, cx)
    });
    // Let go, nothing scrolls on.
    let status = text(cx, window, "grid-status");
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(text(cx, window, "grid-status"), status);
    let rows: usize = status
        .strip_suffix(" rows selected")
        .and_then(|rows| rows.parse().ok())
        .unwrap_or_else(|| panic!("{status}"));
    assert!((190..=395).contains(&rows), "{rows}");
    press(cx, window, &key("c"));
    let copied = clipboard(cx);
    assert_eq!(copied.lines().count(), rows);
    assert!(copied.starts_with("6\tname 6\t"));
}

/// Review draws only the changes on screen when a bulk action leaves many.
#[gpui_kit::test]
fn review_lists_thousands_of_changes(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "sel_review", 1_200);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);
    click(cx, window, 0, 0, PLAIN);
    press(cx, window, &key("a"));
    press(cx, window, "delete");
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "pending-count") == "1200 changes"
    });
    step(cx, window, |window, cx| window.click("review-open", cx));
    let card = |cx: &mut TestAppContext, index: usize| {
        cx.update_window(window, |_, window, _| {
            label(window, ("review-change", index))
        })
        .unwrap()
    };
    assert_eq!(card(cx, 0), "Delete id = 1");
    assert_eq!(card(cx, 1_100), "", "a change off screen is not drawn");

    // The search finds one far down, and Undo there takes that one back.
    step(cx, window, |window, cx| {
        window.click("review-search", cx);
        window.input("name 1101", cx);
    });
    assert_eq!(card(cx, 1_100), "Delete id = 1101");
    step(cx, window, |window, cx| {
        window.click(("review-undo", 1_100usize), cx)
    });
    step(cx, window, |window, cx| {
        window.press(&key("a"), cx);
        window.press("backspace", cx);
    });
    step(cx, window, |window, cx| window.click("review-apply", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("review-dialog").is_none() && window.try_find("pending-count").is_none()
    });
    assert_eq!(
        scratch.rows("name", "id"),
        [[Some("name 1101".to_string())]]
    );
}

/// [`items`] whose row count the planner knows, so the grid shows them all.
fn many_items(store: Store, prefix: &str) -> Scratch {
    let scratch = items(store, prefix, 12_000);
    scratch.run(match store {
        Store::Postgres => "ANALYZE {table}",
        Store::MariaDb => "ANALYZE TABLE {table}",
    });
    scratch
}

/// Scrolls the grid by whole rows, and waits until the row at the top is
/// there.
fn scroll_to(cx: &mut TestAppContext, window: AnyWindowHandle, from: usize, to: usize) {
    let rows = to as f32 - from as f32;
    step(cx, window, |window, cx| {
        let by = ScrollDelta::Pixels(point(px(0.), px(-28. * rows)));
        window.scroll("table", by, cx)
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, to + 2, ID).is_some()
    });
}

/// Scrolls down through 23 pages, so the first ones leave the grid's cache.
fn scroll_far(cx: &mut TestAppContext, window: AnyWindowHandle) {
    for page in 0..23 {
        scroll_to(cx, window, page * 500, (page + 1) * 500);
    }
}

#[gpui_kit::test]
fn a_picked_row_is_the_one_acted_on_after_a_long_scroll(cx: &mut TestAppContext) {
    picked_after_scroll(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_a_picked_row_is_the_one_acted_on_after_a_long_scroll(cx: &mut TestAppContext) {
    picked_after_scroll(cx, Store::MariaDb);
}

fn picked_after_scroll(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let scratch = many_items(store, "sel_far");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), store, &scratch);
    click(cx, window, 2, 0, PLAIN);
    scroll_far(cx, window);
    scratch.run("INSERT INTO {table} (id, name) VALUES (-3, 'x'), (-2, 'x'), (-1, 'x')");
    click(cx, window, 11_505, 0, ctrl());
    assert_eq!(shown(cx, window, 11_505, ID), "11506");
    press(cx, window, "delete");
    assert_eq!(text(cx, window, "pending-count"), "2 changes");
    apply(cx, window);
    let left = scratch.rows("id", "id");
    let ids: Vec<i64> = left
        .iter()
        .map(|row| row[0].as_ref().unwrap().parse().unwrap())
        .collect();
    let gone: Vec<i64> = (1..=12_000)
        .filter(|id| ids.binary_search(id).is_err())
        .collect();
    assert_eq!(gone, [3, 11_506]);
}

#[gpui_kit::test]
fn a_range_reads_the_rows_between_its_ends_or_says_that_they_changed(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = many_items(Store::Postgres, "sel_between");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);

    // All rows but the third, copied after its page would have left and new
    // rows came in above it.
    click(cx, window, 2, 0, PLAIN);
    press(cx, window, &key("a"));
    click(cx, window, 2, 0, ctrl());
    scroll_far(cx, window);
    scratch.run("INSERT INTO {table} (id, name) VALUES (-3, 'x'), (-2, 'x'), (-1, 'x')");
    press(cx, window, &key("c"));
    wait_for_notice(cx, window, "Copied 11,999 rows");
    let ids = |text: &str| -> Vec<i64> {
        let ids = text.lines().map(|line| line.split('\t').next().unwrap());
        ids.map(|id| id.parse().unwrap()).collect()
    };
    let want: Vec<i64> = (1..=12_000).filter(|id| *id != 3).collect();
    assert_eq!(ids(&clipboard(cx)), want);

    // A range from the third row on. The rows between leave the cache.
    press(cx, window, "escape");
    scroll_to(cx, window, 11_500, 0);
    let first = if shown(cx, window, 0, ID) == "1" {
        2
    } else {
        5
    };
    click(cx, window, first, 0, PLAIN);
    assert_eq!(shown(cx, window, first, ID), "3");
    scroll_far(cx, window);
    let last = shown(cx, window, 11_505, ID);
    click(cx, window, 11_505, 0, SHIFT);
    press(cx, window, &key("c"));
    let rows = last.parse::<usize>().unwrap() - 2;
    wait_for_notice(cx, window, &format!("Copied {} rows", with_comma(rows)));
    let want: Vec<i64> = (3..=last.parse().unwrap()).collect();
    assert_eq!(ids(&clipboard(cx)), want);

    // Another client deletes a row between them.
    cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
    scratch.run("DELETE FROM {table} WHERE id = 700");
    press(cx, window, &key("c"));
    wait_for_notice(
        cx,
        window,
        "The rows changed on the server. Reload them and select again.",
    );
    assert_eq!(clipboard(cx), "before");
}

fn with_comma(n: usize) -> String {
    format!("{},{:03}", n / 1_000, n % 1_000)
}

/// The first page, read again from the page after it, is short when another
/// client deleted rows from it. That is not the end of the table.
#[gpui_kit::test]
fn rows_gone_above_do_not_cut_the_table_short(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = many_items(Store::Postgres, "sel_above");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);
    scroll_far(cx, window);
    scratch.run("DELETE FROM {table} WHERE id <= 3");
    for page in (0..23).rev() {
        scroll_to(cx, window, (page + 1) * 500, page * 500);
    }
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 0, ID).as_deref() == Some("4")
    });
    let status = text(cx, window, "grid-status");
    assert!(status.starts_with("Rows 1–"), "{status}");
    assert!(!status.contains("of 497"), "{status}");
    scroll_to(cx, window, 0, 600);
    assert_eq!(shown(cx, window, 602, ID), "606");
}

/// An action reads the rows that the grid does not hold. Moving on cancels
/// it: another action, another selection, or an editor.
#[gpui_kit::test]
fn an_action_that_still_reads_ends_when_the_user_moves_on(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "sel_stale", 2_300);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);
    let reads = |cx: &mut TestAppContext| {
        let status = text(cx, window, "grid-status");
        status.contains("Reading rows…")
    };
    // The lock holds every read back until the user has moved on.
    let then_free = |cx: &mut TestAppContext| {
        assert!(!reads(cx));
        scratch.run("COMMIT");
        let started = std::time::Instant::now();
        common::settle(cx, window, LIVE_WAIT, |_, _| {
            started.elapsed() > std::time::Duration::from_secs(1)
        });
    };

    // A cut of a cell that is here, while a copy of all rows still reads.
    scratch.run("BEGIN; LOCK TABLE {table}");
    click(cx, window, 0, NOTE, PLAIN);
    press(cx, window, &key("a"));
    press(cx, window, &key("c"));
    assert!(reads(cx));
    click(cx, window, 2, NOTE, PLAIN);
    press(cx, window, &key("x"));
    then_free(cx);
    assert_eq!(clipboard(cx), "note 3");
    press(cx, window, &key("z"));

    // Another cell alone.
    scratch.run("BEGIN; LOCK TABLE {table}");
    press(cx, window, &key("a"));
    press(cx, window, &key("c"));
    assert!(reads(cx));
    click(cx, window, 2, NOTE, PLAIN);
    then_free(cx);
    assert_eq!(clipboard(cx), "note 3");

    // An editor that opens on the selected cell, while a paste still reads.
    let lines = vec!["pasted"; 1_500].join("\n");
    cx.write_to_clipboard(ClipboardItem::new_string(lines));
    scratch.run("BEGIN; LOCK TABLE {table}");
    press(cx, window, &key("v"));
    assert!(reads(cx));
    press(cx, window, "enter");
    then_free(cx);
    assert_eq!(text(cx, window, "pending-count"), "");
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("cell-editor").is_some());
    })
    .unwrap();
}

/// A cut of a long binary value reads the rest of it first.
#[gpui_kit::test]
fn a_paste_ends_a_cut_that_still_reads(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let (scratch, _) = binaries(
        Store::Postgres,
        "sel_cut_paste",
        &format!(
            "INSERT INTO {{table}} (data) VALUES ({{hex}}('{}'))",
            "ab".repeat(100)
        ),
    );
    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table(cx, dir.path(), &scratch.name);
    cx.write_to_clipboard(ClipboardItem::new_string(r"\x01".into()));
    scratch.run("BEGIN; LOCK TABLE {table}");
    click(cx, window, 0, 2, PLAIN);
    press(cx, window, &key("x"));
    assert!(text(cx, window, "grid-status").contains("Reading rows…"));
    press(cx, window, &key("v"));
    scratch.run("COMMIT");
    let started = std::time::Instant::now();
    common::settle(cx, window, LIVE_WAIT, |_, _| {
        started.elapsed() > std::time::Duration::from_secs(1)
    });
    assert_eq!(shown(cx, window, 0, 2), r"\x01 · 1 byte");
    assert_eq!(clipboard(cx), r"\x01");
}

#[gpui_kit::test]
fn plain_keys_stay_on_the_cells(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "sel_keys", 40);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);
    let at = |cx: &mut TestAppContext, keys: &[&str]| {
        for key in keys {
            press(cx, window, key);
        }
        marked(cx, window, 40, "selected")
    };
    click(cx, window, 1, NOTE, PLAIN);
    assert_eq!(at(cx, &["home"]), [(1, ID)]);
    assert_eq!(at(cx, &["left"]), [(1, ID)]);
    assert_eq!(at(cx, &["up", "up"]), [(0, ID)]);
    assert_eq!(at(cx, &["end"]), [(0, QTY)]);
    assert_eq!(at(cx, &["right"]), [(0, QTY)]);
    assert_eq!(at(cx, &["down", "left"]), [(1, NOTE)]);
    let page = at(cx, &["pagedown"]);
    assert!(
        page.len() == 1 && page[0].0 > 5 && page[0].1 == NOTE,
        "{page:?}"
    );
    // The far end stops too, and stays on screen.
    assert_eq!(
        at(cx, &["pagedown", "pagedown", "pagedown", "down"]),
        [(39, NOTE)]
    );

    // From nothing, a key starts at the first cell.
    for key in ["right", "down"] {
        press(cx, window, "escape");
        assert_eq!(at(cx, &[key]), [(0, ID)]);
    }
    // From a row number, up and down go by rows.
    click(cx, window, 1, 0, PLAIN);
    assert_eq!(at(cx, &["down"]), whole(&[2]));
    assert_eq!(at(cx, &["right"]), [(2, ID)]);
}

#[gpui_kit::test]
fn a_filter_without_rows_leaves_nothing_to_select_or_copy(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = items(Store::Postgres, "sel_empty", 4);
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);
    cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
    step(cx, window, |window, cx| {
        window.click("grid-search", cx);
        window.input("nobody", cx);
        window.press("enter", cx);
    });
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "grid-status").starts_with("No rows")
    });
    step(cx, window, |window, cx| window.click("reload-rows", cx));
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "grid-status").starts_with("No rows")
    });
    // The keyboard goes back to the rows.
    let tab = gpui_kit::SharedString::from(format!("tab:public.{}", scratch.name));
    step(cx, window, |window, cx| {
        window.click(gpui_kit::ElementId::from(tab), cx)
    });
    press(cx, window, &key("a"));
    assert!(text(cx, window, "grid-status").starts_with("No rows"));
    press(cx, window, &key("c"));
    assert_eq!(clipboard(cx), "before");
    assert!(text(cx, window, "grid-status").starts_with("No rows"));
}

/// The grid shows a row too many until it reads on.
#[gpui_kit::test]
fn a_row_that_is_not_there_does_not_empty_the_clipboard(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let scratch = many_items(Store::Postgres, "sel_past");
    let dir = tempfile::tempdir().unwrap();
    let window = open(cx, dir.path(), Store::Postgres, &scratch);
    cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
    // The rows go after the grid has counted them, and the lock holds back
    // the read of the last page.
    scratch.run("DELETE FROM {table} WHERE id > 1000");
    scratch.run("BEGIN; LOCK TABLE {table}");
    step(cx, window, |window, cx| {
        let by = ScrollDelta::Pixels(point(px(0.), px(-28. * 6_000.)));
        window.scroll("table", by, cx)
    });
    click(cx, window, 6_002, 0, PLAIN);
    press(cx, window, &key("c"));
    scratch.run("COMMIT");
    wait_for_notice(cx, window, "The selected rows no longer exist.");
    assert_eq!(clipboard(cx), "before");
}

#[gpui_kit::test]
fn a_round_trip_through_a_spreadsheet_changes_only_what_changed_there(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let (scratch, _) = binaries(
        Store::Postgres,
        "sel_sheet",
        "INSERT INTO {table} (data, tag) VALUES ({hex}('ab'), NULL), (NULL, {hex}('cd'))",
    );
    scratch.run("ALTER TABLE {table} ADD COLUMN note text");
    scratch.run("UPDATE {table} SET note = 'b' WHERE id = 2");
    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table(cx, dir.path(), &scratch.name);
    click(cx, window, 0, 2, PLAIN);
    click(cx, window, 1, 4, SHIFT);
    press(cx, window, &key("c"));
    // The same text without krust's note, with one cell written over.
    let sheet = clipboard(cx).replace("\\xcd", "\\xce");
    cx.write_to_clipboard(ClipboardItem::new_string(sheet));
    press(cx, window, &key("v"));
    assert_eq!(text(cx, window, "pending-count"), "1 change");
    assert_eq!(shown(cx, window, 0, 3), "NULL");
    assert_eq!(shown(cx, window, 0, 4), "NULL");
    assert_eq!(shown(cx, window, 1, 3), r"\xce · 1 byte");

    // The start of a longer value is not that value.
    cx.write_to_clipboard(ClipboardItem::new_string("\\xabab…".into()));
    click(cx, window, 0, 2, PLAIN);
    press(cx, window, &key("v"));
    assert_eq!(shown(cx, window, 0, 2), r"\xab · 1 byte");
    let status = text(cx, window, "grid-status");
    assert!(status.contains("1 binary value skipped"), "{status}");
}
