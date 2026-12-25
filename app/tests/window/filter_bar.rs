//! F12: the row of filter chips. Conditions mix `AND` and `OR`, outlines
//! show what binds, and the rows on screen are compared with those of a
//! `WHERE` clause written by hand, on both stores.

use std::time::Duration;

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, ElementId, Pixels, TestAppContext, Window,
    test::TestWindowExt as _,
};
use krust_core::{model::Cell, sql::Outcome};

use crate::common::{self, LIVE_WAIT, Scratch, Store, cell, cell_id, label};

/// One row for each way to set `a` to `d` to 1, and to 0 or `NULL`.
fn scratch(store: Store) -> Scratch {
    let rows: Vec<String> = (0..16)
        .map(|bits| {
            let value = |bit: i32, unset: &'static str| match bits & bit {
                0 => unset,
                _ => "1",
            };
            format!(
                "({}, {}, {}, {}, {}, 'note {bits}')",
                bits + 1,
                value(1, "0"),
                value(2, "NULL"),
                value(4, "0"),
                value(8, "NULL"),
            )
        })
        .collect();
    Scratch::create_in(
        store,
        "filter_bar",
        "pk INT PRIMARY KEY, a INT, b INT, c INT, d INT, note VARCHAR(80)",
        &format!("INSERT INTO {{table}} VALUES {}", rows.join(", ")),
    )
}

struct Bar<'a> {
    cx: &'a mut TestAppContext,
    window: AnyWindowHandle,
    table: &'a Scratch,
}

impl Bar<'_> {
    /// Runs one step in the window, then lets the app settle.
    fn step<R>(&mut self, act: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        let result = self
            .cx
            .update_window(self.window, |_, window, cx| {
                window.render_frame(cx);
                act(window, cx)
            })
            .unwrap();
        self.cx.run_until_parked();
        self.cx
            .update_window(self.window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        result
    }

    fn click(&mut self, id: impl Into<ElementId>) {
        let id = id.into();
        self.step(|window, cx| window.click(id, cx));
    }

    fn press(&mut self, key: &str) {
        self.step(|window, cx| window.press(key, cx));
    }

    fn input(&mut self, text: &str) {
        self.step(|window, cx| window.input(text, cx));
    }

    fn shows(&mut self, id: impl Into<ElementId>) -> bool {
        let id = id.into();
        self.step(|window, _| window.try_find(id).is_some())
    }

    fn value(&mut self, id: &'static str) -> String {
        self.step(|window, _| window.find(id).value().unwrap_or_default().to_owned())
    }

    /// Adds `<column> = 1` with the keyboard, from the "Add" button on.
    fn add(&mut self, column: &str) {
        let add = match self.shows("filter-add") {
            true => "filter-add",
            false => "filter-toggle",
        };
        self.click(add);
        self.press("enter");
        self.input(column);
        self.press("enter");
        self.input("1");
        self.press("enter");
    }

    fn open_menu(&mut self, chip: usize) {
        self.step(|window, cx| window.right_click(("filter-chip", chip), cx));
    }

    fn offers(&mut self, item: &str) -> bool {
        self.step(|window, _| {
            window
                .within("popup-menu")
                .try_find_by_label(item)
                .is_some()
        })
    }

    fn menu(&mut self, chip: usize, item: &str) {
        self.open_menu(chip);
        self.step(|window, cx| {
            let found = window.within("popup-menu").find_by_label(item);
            let id = found.path().last().cloned().expect("the item has an id");
            window.within("popup-menu").click(id, cx);
        });
    }

    /// The bar as it is on screen: `( )` for a group's outline and `[ ]` for
    /// the one around an `AND` run.
    fn drawn(&mut self) -> String {
        self.step(|window, _| {
            let mut chips: Vec<(String, Bounds<Pixels>)> = Vec::new();
            while let Some(chip) = window.try_find(("filter-chip", chips.len())) {
                chips.push((chip.label().unwrap_or_default().to_owned(), chip.bounds()));
            }
            let mut text = String::new();
            let mut open: Vec<(Bounds<Pixels>, char)> = Vec::new();
            for (at, (chip, bounds)) in chips.iter().enumerate() {
                if at > 0 {
                    text += &format!(" {} ", label(window, ("filter-joiner", at)));
                }
                for (id, start, end) in [
                    ("filter-run", '[', ']'),
                    ("filter-group", '(', ')'),
                    ("filter-group-run", '[', ']'),
                ] {
                    if let Some(outline) = window.try_find((id, at)) {
                        text.push(start);
                        open.push((outline.bounds(), end));
                    }
                }
                text += chip;
                assert!(open.iter().all(|(o, _)| o.contains(&bounds.center())));
                let next = chips.get(at + 1).map(|(_, bounds)| bounds.center());
                while let Some((outline, end)) = open.last().copied()
                    && next.is_none_or(|next| !outline.contains(&next))
                {
                    text.push(end);
                    open.pop();
                }
            }
            text
        })
    }

    /// Checks the picture, then the rows against those of `clause`.
    #[track_caller]
    fn check(&mut self, drawn: &str, clause: &str) {
        assert_eq!(self.drawn(), drawn);
        let sql = match clause {
            "" => "SELECT pk FROM {table} ORDER BY pk".to_owned(),
            clause => format!("SELECT pk FROM {{table}} WHERE {clause} ORDER BY pk"),
        };
        let outcomes = self.table.run(&sql);
        let Some(Outcome::Rows(rows)) = outcomes.first() else {
            panic!("{sql} returned no rows");
        };
        let expected: Vec<String> = rows
            .rows()
            .map(|row| match &row[0] {
                Cell::Text(id) => id.clone(),
                other => panic!("an id is {other:?}"),
            })
            .collect();
        let shown = |window: &Window| -> Vec<String> {
            (0..=expected.len())
                .map_while(|row| cell(window, row, 1))
                .collect()
        };
        let started = std::time::Instant::now();
        loop {
            self.cx.run_until_parked();
            let (ids, status) =
                self.step(|window, _| (shown(window), label(window, "grid-status")));
            if ids == expected {
                break;
            }
            assert!(
                started.elapsed() < LIVE_WAIT,
                "{drawn} shows {ids:?} ({status}), and WHERE {clause} has {expected:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Waits until `rows` rows are on screen.
    fn settle(&mut self, rows: &str) {
        common::settle(self.cx, self.window, LIVE_WAIT, |window, _| {
            label(window, "row-count") == rows
        });
    }
}

fn on_store(cx: &mut TestAppContext, store: Store, test: impl FnOnce(&mut Bar)) {
    if !common::live() {
        return;
    }
    let table = scratch(store);
    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table_in(cx, dir.path(), store, &table.name, false);
    let mut bar = Bar {
        cx,
        window,
        table: &table,
    };
    bar.settle("16 rows");
    test(&mut bar);
}

#[gpui_kit::test]
fn mixed_conditions_show_the_rows_that_the_outline_says(cx: &mut TestAppContext) {
    on_store(cx, Store::Postgres, mixed);
}

#[gpui_kit::test]
fn mariadb_mixed_conditions_show_the_rows_that_the_outline_says(cx: &mut TestAppContext) {
    on_store(cx, Store::MariaDb, mixed);
}

fn mixed(bar: &mut Bar) {
    assert!(!bar.shows("filter-bar"), "no conditions, no row");
    bar.add("a");
    bar.check("a = 1", "a = 1");
    bar.add("b");
    bar.check("a = 1 AND b = 1", "a = 1 AND b = 1");
    bar.add("c");
    bar.check("a = 1 AND b = 1 AND c = 1", "a = 1 AND b = 1 AND c = 1");

    // A click on a joiner switches it, and the outline follows.
    bar.click(("filter-joiner", 2usize));
    bar.check("[a = 1 AND b = 1] OR c = 1", "a = 1 AND b = 1 OR c = 1");
    let (button, status) = bar.step(|window, _| {
        let status = label(window, "grid-status");
        (label(window, "filter-toggle"), status)
    });
    assert_eq!(button, "Filter 3");
    assert!(status.contains("3 filters"), "{status}");

    bar.menu(1, "Group with next");
    bar.check("a = 1 AND (b = 1 OR c = 1)", "a = 1 AND (b = 1 OR c = 1)");
    bar.menu(2, "Ungroup");
    bar.check("[a = 1 AND b = 1] OR c = 1", "a = 1 AND b = 1 OR c = 1");

    // `(a OR b) AND (c OR d)`. "Add" joins as the last two are.
    bar.add("d");
    bar.check(
        "[a = 1 AND b = 1] OR c = 1 OR d = 1",
        "a = 1 AND b = 1 OR c = 1 OR d = 1",
    );
    bar.click(("filter-joiner", 1usize));
    bar.click(("filter-joiner", 2usize));
    bar.check(
        "a = 1 OR [b = 1 AND c = 1] OR d = 1",
        "a = 1 OR b = 1 AND c = 1 OR d = 1",
    );
    bar.menu(0, "Group with next");
    bar.menu(2, "Group with next");
    bar.check(
        "(a = 1 OR b = 1) AND (c = 1 OR d = 1)",
        "(a = 1 OR b = 1) AND (c = 1 OR d = 1)",
    );

    // The search narrows the whole filter, not its last part.
    bar.click(("filter-joiner", 2usize));
    bar.click("grid-search");
    bar.input("note 1");
    bar.press("enter");
    bar.check(
        "(a = 1 OR b = 1) OR (c = 1 OR d = 1)",
        "(a = 1 OR b = 1 OR c = 1 OR d = 1) AND note LIKE '%note 1%'",
    );

    // A group left with one condition is a plain one.
    bar.click(("filter-chip-remove", 1usize));
    bar.click(("filter-chip-remove", 1usize));
    bar.check(
        "a = 1 OR d = 1",
        "(a = 1 OR d = 1) AND note LIKE '%note 1%'",
    );
    bar.click("filter-clear");
    bar.check("", "note LIKE '%note 1%'");
    assert!(!bar.shows("filter-bar"));
}

#[gpui_kit::test]
fn a_chip_opens_its_editor_and_only_enter_changes_it(cx: &mut TestAppContext) {
    on_store(cx, Store::Postgres, edit);
}

#[gpui_kit::test]
fn mariadb_a_chip_opens_its_editor_and_only_enter_changes_it(cx: &mut TestAppContext) {
    on_store(cx, Store::MariaDb, edit);
}

fn edit(bar: &mut Bar) {
    bar.add("a");
    bar.add("b");
    bar.click(("filter-joiner", 1usize));
    bar.check("a = 1 OR b = 1", "a = 1 OR b = 1");

    // The value has the keyboard, selected, so typing replaces it.
    bar.click(("filter-chip", 0usize));
    assert_eq!(bar.value("filter-column"), "a");
    assert_eq!(bar.value("filter-op"), "=");
    assert_eq!(bar.value("filter-value"), "1");
    bar.input("0");
    bar.press("enter");
    assert!(!bar.shows("filter-editor"));
    bar.check("a = 0 OR b = 1", "a = 0 OR b = 1");

    // Escape, a second click on the chip and a click elsewhere change
    // nothing, and the rows get the keyboard back.
    type Close = fn(&mut Bar);
    let ways: [(Close, usize); 3] = [
        (|bar| bar.press("escape"), 1),
        (|bar| bar.click(("filter-chip", 0usize)), 1),
        (|bar| bar.click(cell_id(2, 1)), 2),
    ];
    for (close, row) in ways {
        bar.click(cell_id(0, 1));
        bar.click(cell_id(1, 1));
        bar.click(("filter-chip", 0usize));
        bar.input("7");
        close(bar);
        assert!(!bar.shows("filter-editor"));
        bar.check("a = 0 OR b = 1", "a = 0 OR b = 1");
        bar.press("ctrl-c");
        let copied = bar.cx.read_from_clipboard().and_then(|item| item.text());
        let id = bar.step(|window, _| cell(window, row, 1));
        assert_eq!(copied, id);
    }

    // Escape in an open list closes the list first, and so does a click
    // outside.
    bar.click(("filter-chip", 1usize));
    for close in ["escape", "click"] {
        bar.click("filter-op");
        assert!(bar.shows("filter-op-option:≥"));
        match close {
            "escape" => bar.press("escape"),
            _ => bar.click(cell_id(1, 1)),
        }
        assert!(!bar.shows("filter-op-option:≥"));
        assert!(bar.shows("filter-editor"), "{close} closed the editor too");
    }

    // Another operator, then a new value; the button applies like Enter.
    bar.click("filter-op");
    bar.click("filter-op-option:IN");
    assert_eq!(bar.value("filter-op"), "IN");
    bar.input("1, 5");
    bar.click("filter-apply");
    bar.check("a = 0 OR b IN 1, 5", "a = 0 OR b IN (1, 5)");

    // An operator without a value applies when it is picked.
    bar.click(("filter-chip", 1usize));
    bar.click("filter-op");
    bar.click("filter-op-option:IS NOT NULL");
    bar.check("a = 0 OR b IS NOT NULL", "a = 0 OR b IS NOT NULL");

    // Another column keeps that operator, and Enter applies.
    bar.click(("filter-chip", 1usize));
    bar.click("filter-column");
    bar.input("d");
    bar.press("enter");
    assert_eq!(bar.value("filter-op"), "IS NOT NULL");
    bar.press("enter");
    bar.check("a = 0 OR d IS NOT NULL", "a = 0 OR d IS NOT NULL");
}

#[gpui_kit::test]
fn the_chip_menu_edits_duplicates_groups_and_removes(cx: &mut TestAppContext) {
    on_store(cx, Store::Postgres, |bar| {
        for column in ["a", "b", "c"] {
            bar.add(column);
        }
        // A copy passes the same rows until it changes.
        bar.menu(0, "Duplicate");
        bar.check(
            "a = 1 AND a = 1 AND b = 1 AND c = 1",
            "a = 1 AND b = 1 AND c = 1",
        );
        bar.menu(1, "Edit condition");
        assert!(bar.shows("filter-editor"));
        bar.input("0");
        bar.press("enter");
        bar.check("a = 1 AND a = 0 AND b = 1 AND c = 1", "1 = 0");
        bar.menu(1, "Remove");
        bar.check("a = 1 AND b = 1 AND c = 1", "a = 1 AND b = 1 AND c = 1");

        let offers = |bar: &mut Bar, chip: usize| {
            bar.open_menu(chip);
            let offered = ["Group with next", "Ungroup"].map(|item| bar.offers(item));
            bar.press("escape");
            offered
        };
        assert_eq!(offers(bar, 1), [true, false]);
        assert_eq!(offers(bar, 2), [false, false], "nothing follows the last");
        bar.menu(1, "Group with next");
        assert_eq!(offers(bar, 1), [false, true]);
        assert_eq!(offers(bar, 2), [false, true]);

        // The chip before a group joins it.
        bar.click(("filter-joiner", 2usize));
        bar.menu(0, "Group with next");
        bar.check("([a = 1 AND b = 1] OR c = 1)", "a = 1 AND b = 1 OR c = 1");
    });
}

/// The Filter button opens a new condition, and a second click takes the
/// empty row away again.
#[gpui_kit::test]
fn the_filter_button_opens_and_closes_a_new_condition(cx: &mut TestAppContext) {
    on_store(cx, Store::Postgres, |bar| {
        // The popover is there in the first frame after the click: nothing
        // asks for a second one.
        let window = bar.window;
        let shown = bar.cx.update_window(window, |_, window, cx| {
            window.click("filter-toggle", cx);
            window.try_find("filter-editor").is_some()
        });
        assert!(shown.unwrap());
        bar.click("filter-toggle");
        assert!(!bar.shows("filter-editor"));
        assert!(!bar.shows("filter-bar"));
    });
}

/// The grid keeps its height until the row of chips is full.
#[gpui_kit::test]
fn chips_wrap_only_when_the_row_is_full(cx: &mut TestAppContext) {
    on_store(cx, Store::Postgres, |bar| {
        let lines = |bar: &mut Bar| {
            bar.step(|window, _| {
                let mut lines: Vec<Pixels> = Vec::new();
                let mut chip = 0usize;
                while let Some(found) = window.try_find(("filter-chip", chip)) {
                    let bounds = found.bounds();
                    let bar = window.find("filter-bar").bounds();
                    assert!(bounds.right() <= bar.right(), "chip {chip} is cut");
                    if !lines.contains(&bounds.top()) {
                        lines.push(bounds.top());
                    }
                    chip += 1;
                }
                lines.len()
            })
        };
        for column in ["a", "b", "c", "d"] {
            bar.add(column);
        }
        assert_eq!(lines(bar), 1);
        for _ in 0..12 {
            bar.menu(0, "Duplicate");
        }
        assert!(lines(bar) > 1);
        // One long outline wraps inside itself.
        bar.click(("filter-joiner", 15usize));
        let run = bar.step(|window, _| window.find(("filter-run", 0usize)).bounds());
        let row = bar.step(|window, _| window.find("filter-bar").bounds());
        assert!(run.right() <= row.right());
        assert!(lines(bar) > 1);
    });
}

/// Every control of the bar is reached by its name.
#[gpui_kit::test]
fn each_control_has_a_name_of_its_own(cx: &mut TestAppContext) {
    on_store(cx, Store::Postgres, |bar| {
        bar.add("a");
        bar.add("note");
        bar.check("a = 1 AND note contains 1", "a = 1 AND note LIKE '%1%'");
        for name in [
            "a = 1",
            "Remove a = 1",
            "AND",
            "note contains 1",
            "Remove note contains 1",
            "Add",
            "Clear",
        ] {
            let found = bar.step(|window, _| {
                window
                    .within("filter-bar")
                    .try_find_by_label(name)
                    .is_some()
            });
            assert!(found, "{name}");
        }
    });
}
