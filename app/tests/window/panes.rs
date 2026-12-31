//! `P3c`: tabs side by side in panes. Everything here is read from the
//! screen: which strips there are, what is on them and where the accent line
//! is.

use std::{collections::BTreeMap, path::Path, time::Duration};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ElementId, MouseButton, Pixels, Point, ScrollDelta,
    SharedString, TestAppContext, Window, point, px,
    test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _},
};
use krust_core::model::ConnectionId;

use crate::{
    common::{self, Fixture, LIVE_WAIT, Scratch, Store, cell, cell_id, label, live, settle},
    sql_editor::{open_connected_query_tab, type_into_editor},
};

/// Clicks in the content of the pane that has `tab` on its strip.
pub(crate) fn click_below(cx: &mut TestAppContext, window: AnyWindowHandle, tab: &str) {
    step(cx, window, |window, cx| {
        let tab = window.find(tab_id(tab)).bounds();
        let at = point(tab.left() + px(60.), tab.bottom() + px(120.));
        window.pointer_down(at, MouseButton::Left, cx);
        window.pointer_up(at, MouseButton::Left, cx);
    });
}

fn status(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        label(window, "status-connection")
    })
    .unwrap()
}

/// Runs one step in the window, then lets the app settle.
pub(crate) fn step(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    act: impl FnOnce(&mut Window, &mut App),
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

/// Right-clicks `target`, then clicks the menu item labelled `item`.
pub(crate) fn menu(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    target: impl Into<ElementId>,
    item: &str,
) {
    open_menu(cx, window, target);
    step(cx, window, |window, cx| {
        let found = window.within("popup-menu").find_by_label(item);
        let id = found.path().last().cloned().expect("the item has an id");
        window.within("popup-menu").click(id, cx);
    });
}

fn open_menu(cx: &mut TestAppContext, window: AnyWindowHandle, target: impl Into<ElementId>) {
    let target = target.into();
    step(cx, window, |window, cx| window.right_click(target, cx));
}

pub(crate) fn tab_id(path: &str) -> ElementId {
    ElementId::from(SharedString::from(format!("tab:{path}")))
}

/// The panes on screen in reading order, each as the titles on its strip:
/// `*` after the shown tab, and `!` after it when the accent line is on it.
pub(crate) fn strips(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let mut panes: BTreeMap<u64, Vec<(Point<Pixels>, String)>> = BTreeMap::new();
        for tab in window.elements() {
            let Some(ElementId::Name(id)) = tab.path().last() else {
                continue;
            };
            let pane = tab.path().iter().find_map(|id| match id {
                ElementId::NamedInteger(name, pane) if name == "pane" => Some(*pane),
                _ => None,
            });
            let (Some(pane), true) = (pane, id.starts_with("tab:")) else {
                continue;
            };
            let mut title = tab.label().unwrap_or_default().to_owned();
            if tab.selected() == Some(true) {
                title.push('*');
            }
            let line = window.elements().iter().any(|line| {
                line.path().starts_with(tab.path())
                    && line.path().last() == Some(&ElementId::from("focus-line"))
            });
            if line {
                title.push('!');
            }
            panes
                .entry(pane)
                .or_default()
                .push((tab.bounds().origin, title));
        }
        let mut panes: Vec<Vec<(Point<Pixels>, String)>> = panes.into_values().collect();
        let place = |at: Point<Pixels>| (at.y.as_f32() as i32, at.x.as_f32() as i32);
        for tabs in &mut panes {
            tabs.sort_by_key(|(at, _)| place(*at));
        }
        panes.sort_by_key(|tabs| place(tabs[0].0));
        panes
            .into_iter()
            .map(|tabs| {
                let titles: Vec<String> = tabs.into_iter().map(|(_, title)| title).collect();
                titles.join(" ")
            })
            .collect()
    })
    .unwrap()
}

/// Opens Postgres with the tabs `Query 1` to `Query <count>`.
pub(crate) fn open_queries(cx: &mut TestAppContext, dir: &Path, count: usize) -> Fixture {
    let (fixture, _) = open_connected_query_tab(cx, dir, Store::Postgres);
    for _ in 1..count {
        step(cx, fixture.window, |window, cx| window.press("ctrl-n", cx));
    }
    fixture
}

fn breadcrumb(cx: &mut TestAppContext, fixture: &Fixture) -> String {
    cx.read(|cx| {
        let crumbs = fixture.shell.read(cx).breadcrumb(cx);
        crumbs.last().unwrap().to_string()
    })
}

/// The middle of a tab's title.
pub(crate) fn middle(window: &Window, id: impl Into<ElementId>) -> Point<Pixels> {
    window.find(id).bounds().center()
}

/// Presses the button on `tab` and drags it to `to`, without letting go.
pub(crate) fn drag(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    tab: &str,
    to: impl FnOnce(&Window) -> Point<Pixels>,
) -> Point<Pixels> {
    let mut end = Point::default();
    step(cx, window, |window, cx| {
        let from = middle(window, tab_id(tab));
        end = to(window);
        window.pointer_down(from, MouseButton::Left, cx);
        window.pointer_move(from + point(px(6.), px(0.)), Some(MouseButton::Left), cx);
        window.pointer_move(end, Some(MouseButton::Left), cx);
    });
    end
}

pub(crate) fn release(cx: &mut TestAppContext, window: AnyWindowHandle, at: Point<Pixels>) {
    step(cx, window, |window, cx| {
        window.pointer_up(at, MouseButton::Left, cx)
    });
}

/// A point in the only pane on screen, from 0 to 1 across its content.
fn in_pane(window: &Window, x: f32, y: f32) -> Point<Pixels> {
    let pane = window
        .elements()
        .into_iter()
        .find(|element| {
            matches!(element.path().last(), Some(ElementId::NamedInteger(name, _)) if name == "pane")
        })
        .expect("a pane is on screen")
        .bounds();
    // The strip takes the first 34 px.
    let top = pane.top() + px(34.);
    point(
        pane.left() + pane.size.width * x,
        top + (pane.bottom() - top) * y,
    )
}

#[gpui_kit::test]
fn a_split_tab_gets_its_own_pane_and_everything_follows_the_focused_one(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 3);
    let window = fixture.window;
    assert_eq!(strips(cx, window), ["Query 1 Query 2 Query 3*!"]);

    // The menu splits the tab that was right-clicked, not the shown one.
    menu(cx, window, tab_id("Query 2"), "Split right");
    assert_eq!(
        strips(cx, window),
        ["Query 1 Query 3*", "Query 2*!"],
        "the split moved the tab and its pane has the accent line"
    );
    assert_eq!(breadcrumb(cx, &fixture), "Query 2");
    let bounds = |cx: &mut TestAppContext, tab: &str| {
        cx.update_window(window, |_, window, _| window.find(tab_id(tab)).bounds())
            .unwrap()
    };
    assert_eq!(bounds(cx, "Query 1").top(), bounds(cx, "Query 2").top());

    // The shortcuts act in the focused pane: a new query, the next tab,
    // closing, reopening.
    step(cx, window, |window, cx| window.press("ctrl-n", cx));
    assert_eq!(
        strips(cx, window),
        ["Query 1 Query 3*", "Query 2 Query 4*!"]
    );
    step(cx, window, |window, cx| window.press("ctrl-tab", cx));
    assert_eq!(
        strips(cx, window),
        ["Query 1 Query 3*", "Query 2*! Query 4"]
    );
    step(cx, window, |window, cx| window.press("ctrl-w", cx));
    step(cx, window, |window, cx| window.press("ctrl-shift-t", cx));
    assert_eq!(
        strips(cx, window),
        ["Query 1 Query 3*", "Query 4 Query 2*!"]
    );

    // A click in the other pane's content focuses that pane.
    step(cx, window, |window, cx| {
        let tab = window.find(tab_id("Query 1")).bounds();
        window.pointer_down(
            point(tab.left() + px(60.), tab.bottom() + px(120.)),
            MouseButton::Left,
            cx,
        );
        window.pointer_up(
            point(tab.left() + px(60.), tab.bottom() + px(120.)),
            MouseButton::Left,
            cx,
        );
    });
    assert_eq!(
        strips(cx, window),
        ["Query 1 Query 3*!", "Query 4 Query 2*"]
    );
    assert_eq!(breadcrumb(cx, &fixture), "Query 3");
    step(cx, window, |window, cx| window.input("SELECT 3", cx));
    assert_eq!(
        cx.read(|cx| {
            let editor = fixture.shell.read(cx).active_sql_editor().unwrap();
            editor.read(cx).editor().read(cx).value().to_string()
        }),
        "SELECT 3",
        "the keyboard went with the click"
    );

    // Ctrl \ splits the focused pane, and closing the last tab of a pane
    // closes the pane.
    step(cx, window, |window, cx| window.press("ctrl-\\", cx));
    assert_eq!(
        strips(cx, window),
        ["Query 1*", "Query 3*!", "Query 4 Query 2*"]
    );
    step(cx, window, |window, cx| window.press("ctrl-w", cx));
    assert_eq!(strips(cx, window), ["Query 1*!", "Query 4 Query 2*"]);

    // Down puts the new pane under the old one.
    menu(cx, window, tab_id("Query 4"), "Split down");
    let (above, below) = (bounds(cx, "Query 2"), bounds(cx, "Query 4"));
    assert!(below.top() > above.bottom());
    assert_eq!(above.left(), below.left());
}

#[gpui_kit::test]
fn a_pane_with_one_tab_offers_no_split(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 1);
    let window = fixture.window;
    step(cx, window, |window, cx| window.press("ctrl-\\", cx));
    assert_eq!(strips(cx, window), ["Query 1*!"], "no empty pane");
    assert_eq!(
        cx.update_window(window, |_, window, _| window.find("split-pane").disabled())
            .unwrap(),
        Some(true)
    );
    open_menu(cx, window, tab_id("Query 1"));
    let disabled = |item: &str, cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, _| {
            window.within("popup-menu").find_by_label(item).disabled()
        })
        .unwrap()
    };
    assert_eq!(disabled("Split right", cx), Some(true));
    assert_eq!(disabled("Split down", cx), Some(true));
    assert_eq!(disabled("Reopen closed tab", cx), Some(true));
    step(cx, window, |window, cx| window.press("escape", cx));

    // Nor does a drop on its own edge.
    let at = drag(cx, window, "Query 1", |window| in_pane(window, 0.95, 0.5));
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("drop-zone").is_none())
    })
    .unwrap();
    release(cx, window, at);
    assert_eq!(strips(cx, window), ["Query 1*!"]);

    // The strip's buttons: a new tab, then a split.
    step(cx, window, |window, cx| window.click("new-tab", cx));
    step(cx, window, |window, cx| window.click("split-pane", cx));
    assert_eq!(strips(cx, window), ["Query 1*", "Query 2*!"]);
}

#[gpui_kit::test]
fn a_dragged_tab_splits_at_an_edge_and_joins_a_pane_elsewhere(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 3);
    let window = fixture.window;
    let zone = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, _| {
            window.try_find("drop-zone").map(|zone| {
                let bounds = zone.bounds();
                (zone.label().unwrap_or_default().to_owned(), bounds)
            })
        })
        .unwrap()
    };

    // Each edge names what a drop there does and tints that half.
    let pane = cx
        .update_window(window, |_, window, _| {
            (in_pane(window, 0., 0.), in_pane(window, 1., 1.))
        })
        .unwrap();
    let middle_of_pane = pane.0 + (pane.1 - pane.0) / 2.;
    for (x, y, text) in [
        (0.05, 0.5, "Drop to split left"),
        (0.5, 0.05, "Drop to split up"),
        (0.5, 0.95, "Drop to split down"),
        (0.95, 0.5, "Drop to split right"),
    ] {
        let at = drag(cx, window, "Query 1", |window| in_pane(window, x, y));
        let (label, bounds) = zone(cx).expect("the edge is a drop zone");
        assert_eq!(label, text);
        assert!(bounds.contains(&at));
        let half = bounds.right() <= middle_of_pane.x
            || bounds.left() >= middle_of_pane.x
            || bounds.bottom() <= middle_of_pane.y
            || bounds.top() >= middle_of_pane.y;
        assert!(half, "{text} covers {bounds:?}");
        // Escape lets the tab go nowhere.
        step(cx, window, |window, cx| window.press("escape", cx));
        // GPUI hovers nothing after a key until the pointer moves.
        step(cx, window, |window, cx| {
            window.pointer_move(at, Some(MouseButton::Left), cx)
        });
        release(cx, window, at);
        assert_eq!(zone(cx), None);
        assert_eq!(strips(cx, window), ["Query 1 Query 2 Query 3*!"], "{text}");
    }

    let at = drag(cx, window, "Query 1", |window| in_pane(window, 0.95, 0.5));
    release(cx, window, at);
    assert_eq!(strips(cx, window), ["Query 2 Query 3*", "Query 1*!"]);

    // The centre of another pane takes the tab, and its emptied pane goes.
    let at = drag(cx, window, "Query 1", |window| {
        let tab = window.find(tab_id("Query 2")).bounds();
        point(tab.left() + px(240.), tab.bottom() + px(300.))
    });
    assert_eq!(zone(cx).unwrap().0, "Drop to move here");
    release(cx, window, at);
    assert_eq!(strips(cx, window), ["Query 2 Query 3 Query 1*!"]);

    // On a strip a dropped tab takes the place of the one it lands on.
    let at = drag(cx, window, "Query 2", |window| {
        middle(window, tab_id("Query 3"))
    });
    release(cx, window, at);
    assert_eq!(strips(cx, window), ["Query 3 Query 2*! Query 1"]);
    let at = drag(cx, window, "Query 1", |window| {
        middle(window, tab_id("Query 3"))
    });
    release(cx, window, at);
    assert_eq!(strips(cx, window), ["Query 1*! Query 3 Query 2"]);

    // Into another pane's strip, and to the end of it past its tabs.
    menu(cx, window, tab_id("Query 2"), "Split right");
    let at = drag(cx, window, "Query 1", |window| {
        middle(window, tab_id("Query 2"))
    });
    release(cx, window, at);
    assert_eq!(strips(cx, window), ["Query 3*", "Query 1*! Query 2"]);
    let at = drag(cx, window, "Query 1", |window| {
        let last = window.find(tab_id("Query 2")).bounds();
        point(last.right() + px(120.), last.center().y)
    });
    release(cx, window, at);
    assert_eq!(strips(cx, window), ["Query 3*", "Query 2 Query 1*!"]);
}

#[gpui_kit::test]
fn a_pinned_tab_sits_first_and_survives_close_others(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 4);
    let window = fixture.window;
    menu(cx, window, tab_id("Query 3"), "Pin tab");
    assert_eq!(strips(cx, window), ["Query 3 Query 1 Query 2 Query 4*!"]);

    menu(cx, window, tab_id("Query 1"), "Close others");
    assert_eq!(strips(cx, window), ["Query 3 Query 1*!"]);

    // To the right of a pinned tab, the unpinned ones go.
    step(cx, window, |window, cx| window.press("ctrl-n", cx));
    menu(cx, window, tab_id("Query 5"), "Pin tab");
    assert_eq!(strips(cx, window), ["Query 3 Query 5*! Query 1"]);
    menu(cx, window, tab_id("Query 3"), "Close tabs to the right");
    assert_eq!(strips(cx, window), ["Query 3 Query 5*!"]);

    // Its pin takes it back.
    step(cx, window, |window, cx| {
        window.click("tab-unpin:Query 3", cx)
    });
    menu(cx, window, tab_id("Query 5"), "Close others");
    assert_eq!(strips(cx, window), ["Query 5*!"]);

    // Close all takes the pinned tab too, and reopening brings one back.
    menu(cx, window, tab_id("Query 5"), "Close all");
    assert!(strips(cx, window).is_empty());
    step(cx, window, |window, cx| window.press("ctrl-shift-t", cx));
    assert_eq!(strips(cx, window), ["Query 5*!"]);
}

#[gpui_kit::test]
fn a_moved_table_keeps_its_pending_edit_and_its_keys(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = Scratch::create(
        "p3c_edit",
        "id int PRIMARY KEY, note text",
        "INSERT INTO {table} VALUES (1, 'one'), (2, 'two')",
    );
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open_table_fixture(cx, dir.path(), Store::Postgres, &scratch.name, false);
    let window = fixture.window;
    let table = format!("public.{}", scratch.name);
    step(cx, window, |window, cx| {
        window.double_click(cell_id(0, 2), cx)
    });
    step(cx, window, |window, cx| {
        window.press("ctrl-a", cx);
        window.input("changed", cx);
        window.press("enter", cx);
    });
    step(cx, window, |window, cx| window.press("ctrl-n", cx));

    menu(cx, window, tab_id(&table), "Split right");
    assert_eq!(
        strips(cx, window),
        ["Query 1*".to_owned(), format!("{}*!", scratch.name)]
    );
    cx.update_window(window, |_, window, _| {
        assert_eq!(cell(window, 0, 2).as_deref(), Some("changed"));
        assert_eq!(cell(window, 1, 2).as_deref(), Some("two"));
    })
    .unwrap();
    // The rows took the keyboard: Ctrl Z undoes the edit.
    step(cx, window, |window, cx| window.press("ctrl-z", cx));
    cx.update_window(window, |_, window, _| {
        assert_eq!(cell(window, 0, 2).as_deref(), Some("one"));
    })
    .unwrap();
    assert_eq!(scratch.rows("note", "id")[0], [Some("one".to_owned())]);
}

#[gpui_kit::test]
fn panes_and_their_sizes_come_back_after_a_crash(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 3);
    let window = fixture.window;
    menu(cx, window, tab_id("Query 2"), "Pin tab");
    let editor = cx
        .read(|cx| fixture.shell.read(cx).active_sql_editor())
        .unwrap();
    type_into_editor(cx, window, &editor, "SELECT 3");
    pause(cx);
    menu(cx, window, tab_id("Query 3"), "Split right");

    // A split is saved at once, before any pause.
    let fixture = crash_and_restart(cx, fixture, dir.path());
    let window = fixture.window;
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(tab_id("Query 3")).is_some()
    });
    assert_eq!(strips(cx, window), ["Query 2 Query 1*", "Query 3*!"]);
    let sql = cx.read(|cx| {
        let editor = fixture.shell.read(cx).active_sql_editor().unwrap();
        editor.read(cx).editor().read(cx).value().to_string()
    });
    assert_eq!(sql, "SELECT 3");

    // The divider follows the pointer.
    let left_edge = |cx: &mut TestAppContext, window: AnyWindowHandle| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.find(tab_id("Query 3")).bounds().left()
        })
        .unwrap()
    };
    let before = left_edge(cx, window);
    step(cx, window, |window, cx| {
        let handle = window.find(("pane-divider", 0_usize)).bounds().center();
        window.pointer_down(handle, MouseButton::Left, cx);
        window.pointer_move(handle + point(px(8.), px(0.)), Some(MouseButton::Left), cx);
        let to = handle + point(px(150.), px(0.));
        window.pointer_move(to, Some(MouseButton::Left), cx);
        window.pointer_up(to, MouseButton::Left, cx);
    });
    let after = left_edge(cx, window);
    assert!(
        (after - before - px(150.)).abs() < px(3.),
        "{before:?} to {after:?}"
    );
    pause(cx);

    let fixture = crash_and_restart(cx, fixture, dir.path());
    let window = fixture.window;
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(tab_id("Query 3")).is_some()
    });
    assert_eq!(strips(cx, window), ["Query 2 Query 1*", "Query 3*!"]);
    assert!((left_edge(cx, window) - after).abs() < px(2.));
    // Still pinned.
    menu(cx, window, tab_id("Query 1"), "Close others");
    assert_eq!(strips(cx, window), ["Query 2 Query 1*!", "Query 3*"]);
}

/// Lets the saves that wait for a pause run.
fn pause(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_millis(1100));
    cx.run_until_parked();
}

/// Ends krust without a close, starts it again on the config folder `dir`,
/// and connects to `c-local-dev`.
fn crash_and_restart(cx: &mut TestAppContext, before: Fixture, dir: &Path) -> Fixture {
    cx.update_window(before.window, |_, window, _| window.remove_window())
        .unwrap();
    drop(before);
    cx.run_until_parked();
    let fixture = common::open(cx, dir);
    common::keep_password(cx, &fixture, &ConnectionId::new("c-local-dev"));
    step(cx, fixture.window, |window, cx| {
        window.click("rail:c-local-dev", cx)
    });
    fixture
}

#[gpui_kit::test]
fn the_status_bar_and_sidebar_follow_the_focused_pane(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 2);
    let window = fixture.window;
    common::save_connection(cx, &fixture, "c-maria", "maria", Store::MariaDb.config());
    step(cx, window, |window, cx| window.click("rail:c-maria", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("new-query").is_some()
    });
    step(cx, window, |window, cx| window.press("ctrl-n", cx));
    assert_eq!(strips(cx, window), ["Query 1 Query 2 Query 1*!"]);
    step(cx, window, |window, cx| window.press("ctrl-\\", cx));
    assert_eq!(strips(cx, window), ["Query 1 Query 2*", "Query 1*!"]);
    let shown = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            label(window, "status-connection")
        })
        .unwrap()
    };
    assert!(shown(cx).contains("maria"), "{}", shown(cx));

    step(cx, window, |window, cx| {
        window.click(tab_id("Query 2"), cx);
    });
    assert_eq!(strips(cx, window), ["Query 1 Query 2*!", "Query 1*"]);
    assert!(shown(cx).contains("local-dev"), "{}", shown(cx));

    // A click in a pane does as much as one on its tab.
    step(cx, window, |window, cx| {
        let strip = window.find(tab_id("Query 2")).bounds();
        let right = window.viewport_size().width - px(100.);
        let at = point(right, strip.bottom() + px(120.));
        window.pointer_down(at, MouseButton::Left, cx);
        window.pointer_up(at, MouseButton::Left, cx);
    });
    assert_eq!(strips(cx, window), ["Query 1 Query 2*", "Query 1*!"]);
    assert!(shown(cx).contains("maria"), "{}", shown(cx));
}

#[gpui_kit::test]
fn a_pane_acts_on_its_own_connection_after_the_rail_chose_another(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 1);
    let window = fixture.window;
    // GPUI tells focus changes only to the front window.
    step(cx, window, |window, _| window.activate_window());
    common::save_connection(cx, &fixture, "c-maria", "maria", Store::MariaDb.config());
    let look_at_maria = |cx: &mut TestAppContext| {
        step(cx, window, |window, cx| window.click("rail:c-maria", cx));
        settle(cx, window, LIVE_WAIT, |window, _| {
            window.try_find("new-query").is_some()
        });
        assert!(status(cx, window).contains("maria"));
    };
    look_at_maria(cx);

    // "+" is on the strip of a tab of local-dev.
    step(cx, window, |window, cx| window.click("new-tab", cx));
    assert!(status(cx, window).contains("local-dev"));
    let connections: Vec<ConnectionId> = cx.read(|cx| {
        let tabs = fixture.shell.read(cx).tab_targets();
        tabs.iter().map(|tab| tab.connection().clone()).collect()
    });
    let local = ConnectionId::new("c-local-dev");
    assert_eq!(connections, [local.clone(), local]);

    // So does a click in the tab, although its pane had the focus already.
    look_at_maria(cx);
    click_below(cx, window, "Query 1");
    assert!(status(cx, window).contains("local-dev"));

    // The rows of a table take the keyboard back after a click on the rail.
    // That is no click in the pane, and the rail's choice stays.
    let table = ElementId::from("table:public.type_matrix");
    step(cx, window, |window, cx| window.click(table, cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        cell(window, 0, 1).is_some()
    });
    look_at_maria(cx);
}

#[gpui_kit::test]
fn a_press_on_a_tab_does_not_scroll_it_away(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = open_queries(cx, dir.path(), 14);
    let window = fixture.window;
    common::save_connection(cx, &fixture, "c-maria", "maria", Store::MariaDb.config());
    step(cx, window, |window, cx| window.click("rail:c-maria", cx));
    step(cx, window, |window, cx| {
        let to_the_start = ScrollDelta::Pixels(point(px(5000.), px(0.)));
        window.scroll("tab-strip", to_the_start, cx);
    });
    let mut at = Point::default();
    step(cx, window, |window, cx| {
        at = middle(window, tab_id("Query 2"));
        window.pointer_down(at, MouseButton::Left, cx);
    });
    release(cx, window, at);
    let shown = cx.read(|cx| {
        let crumbs = fixture.shell.read(cx).breadcrumb(cx);
        crumbs.last().unwrap().to_string()
    });
    assert_eq!(shown, "Query 2");
}
