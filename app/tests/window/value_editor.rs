//! The value editor against the dev databases, driven through the real
//! window: what opens it, what a save writes byte for byte, and what it
//! never writes. Every test is live and works on its own table or key.

use std::path::Path;

use app::sql_editor::results::result_cell_id;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ClipboardItem, ElementId, TestAppContext, Window,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use krust_core::redis::{RedisDriver, RedisValue};

use crate::{
    common::{self, LIVE_WAIT, Scratch, Store, block, cell, cell_id, label, live, settle},
    redis::{RedisKeyGuard, dev_redis_driver, open_redis_connection, unique_prefix},
    sql_editor::{open_connected_query_tab, set_editor_sql},
};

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

fn on_screen(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) -> bool {
    cx.update_window(window, |_, window, _| window.try_find(id).is_some())
        .unwrap()
}

#[track_caller]
fn assert_label(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str, text: &str) {
    let shown = cx
        .update_window(window, |_, window, _| label(window, id))
        .unwrap();
    assert_eq!(shown, text, "{id}");
}

fn disabled(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) -> bool {
    cx.update_window(window, |_, window, _| {
        window.find(id).disabled() == Some(true)
    })
    .unwrap()
}

/// All the text of the open value editor, taken the way a user copies it.
#[track_caller]
fn editor_text(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    assert!(on_screen(cx, window, "value-editor"), "the dialog is open");
    cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(String::new())));
    step(cx, window, |window, cx| {
        window.press("ctrl-a", cx);
        window.press("ctrl-c", cx);
    });
    cx.update(|cx| cx.read_from_clipboard())
        .and_then(|item| item.text())
        .unwrap_or_default()
}

/// Replaces all the text of the open value editor by pasting `text`.
#[track_caller]
fn paste_over(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    assert!(on_screen(cx, window, "value-editor"), "the dialog is open");
    cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned())));
    step(cx, window, |window, cx| {
        window.press("ctrl-a", cx);
        window.press("ctrl-v", cx);
    });
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    step(cx, window, |window, cx| window.press(key, cx));
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    step(cx, window, |window, cx| window.click(id, cx));
}

fn open_table(
    cx: &mut TestAppContext,
    dir: &Path,
    store: Store,
    scratch: &Scratch,
) -> AnyWindowHandle {
    common::open_table_in(cx, dir, store, &scratch.name, false)
}

fn review_and_apply(cx: &mut TestAppContext, window: AnyWindowHandle) {
    click(cx, window, "review-open");
    click(cx, window, "review-apply");
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("review-dialog").is_none() && window.try_find("pending-count").is_none()
    });
}

fn value(scratch: &Scratch, column: &str, id: u32) -> Option<String> {
    scratch
        .rows(&format!("id, {column}"), "id")
        .into_iter()
        .find(|row| row[0].as_deref() == Some(&id.to_string()))
        .and_then(|row| row[1].clone())
}

/// Opens the tab of `key`, which has one `:` in its name.
fn open_key(cx: &mut TestAppContext, dir: &Path, key: &str) -> AnyWindowHandle {
    let (_, window) = open_redis_connection(cx, dir, false);
    let folder = ElementId::from(gpui_kit::SharedString::from(format!(
        "redis-folder:{}",
        key.split_once(':').unwrap().0
    )));
    let item = ElementId::from(gpui_kit::SharedString::from(format!("redis-key:{key}")));
    step(cx, window, |window, cx| {
        window.click("redis-pattern", cx);
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
        window.input(key, cx);
        window.press("enter", cx);
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(folder.clone()).is_some()
    });
    step(cx, window, |window, cx| window.click(folder, cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(item.clone()).is_some()
    });
    step(cx, window, |window, cx| window.click(item, cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-key-type").is_some()
    });
    window
}

fn hash_field(driver: &std::sync::Arc<RedisDriver>, key: &str, field: &str) -> Option<String> {
    let (driver, key) = (driver.clone(), key.into());
    let details = block(async move { driver.on_db(0).inspect(&key).await })
        .unwrap()
        .expect("the key exists");
    let RedisValue::Hash(entries) = details.value else {
        panic!("not a hash: {:?}", details.value);
    };
    entries
        .into_iter()
        .find(|(name, _)| name.as_text() == Some(field))
        .and_then(|(_, value)| value.as_text().map(str::to_owned))
}

fn set_hash_field(driver: &std::sync::Arc<RedisDriver>, key: &str, field: &str, value: &str) {
    let (driver, key) = (driver.clone(), key.into());
    let (field, value) = (field.to_owned(), value.to_owned());
    block(async move { driver.on_db(0).hash_set(&key, &field, &value).await }).unwrap();
}

/// As the .NET serializer writes it, with a number that a parser would
/// shorten and an escape it would rewrite.
const STORED: &str = r#"{"$id":"1","$values":[{"$id":"2","Price":149000.00,"Name":"caf\u00e9"}]}"#;
const FORMATTED: &str = r#"{
  "$id": "1",
  "$values": [
    {
      "$id": "2",
      "Price": 149000.00,
      "Name": "caf\u00e9"
    }
  ]
}"#;

#[gpui_kit::test]
fn formatting_a_hash_value_to_read_it_keeps_its_bytes_and_an_edit_keeps_its_style(
    cx: &mut TestAppContext,
) {
    if !live() {
        return;
    }
    let driver = dev_redis_driver(0);
    let mut guard = RedisKeyGuard::new();
    let key = format!("{}hash", unique_prefix("f3json"));
    guard.track(0, key.clone());
    set_hash_field(&driver, &key, "order", STORED);

    let dir = tempfile::tempdir().unwrap();
    let window = open_key(cx, dir.path(), &key);
    step(cx, window, |window, cx| {
        window.double_click("redis-hash-value:order", cx)
    });
    assert_eq!(editor_text(cx, window), FORMATTED);
    assert_label(cx, window, "value-json", "Valid JSON");
    assert_label(cx, window, "value-state", "No changes");
    assert!(disabled(cx, window, "value-save"));

    // Other layouts are for reading too, and there is nothing to save.
    click(cx, window, "value-minify");
    assert_eq!(editor_text(cx, window), STORED);
    assert_label(cx, window, "value-state", "No changes");
    click(cx, window, "value-format");
    assert_eq!(editor_text(cx, window), FORMATTED);
    press(cx, window, "ctrl-s");
    assert_label(cx, window, "value-state", "No changes");
    press(cx, window, "escape");
    assert!(!on_screen(cx, window, "value-editor"), "Escape closes it");
    assert_eq!(hash_field(&driver, &key, "order").as_deref(), Some(STORED));

    // The Edit button takes a JSON value to the same editor. An edit is
    // written on one line, as the value was.
    click(cx, window, "redis-hash-edit:order");
    assert!(!on_screen(cx, window, "redis-hash-edit-input"));
    paste_over(cx, window, &FORMATTED.replace("149000.00", "149000.50"));
    assert_label(cx, window, "value-state", "1 line changed");
    press(cx, window, "ctrl-s");
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("value-editor").is_none()
    });
    assert_label(cx, window, "redis-key-status", "Saved field");
    let edited = STORED.replace("149000.00", "149000.50");
    assert_eq!(
        hash_field(&driver, &key, "order").as_deref(),
        Some(&*edited)
    );

    // Only "Save formatted" stores the layout.
    click(cx, window, "redis-hash-open:order");
    click(cx, window, "value-save-formatted");
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("value-editor").is_none()
    });
    assert_eq!(
        hash_field(&driver, &key, "order").as_deref(),
        Some(&*FORMATTED.replace("149000.00", "149000.50"))
    );
}

#[gpui_kit::test]
fn a_failed_redis_save_keeps_the_dialog_and_the_text(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let driver = dev_redis_driver(0);
    let mut guard = RedisKeyGuard::new();
    let key = format!("{}hash", unique_prefix("f3fail"));
    guard.track(0, key.clone());
    set_hash_field(&driver, &key, "note", "one\ntwo");

    let dir = tempfile::tempdir().unwrap();
    let window = open_key(cx, dir.path(), &key);
    click(cx, window, "redis-hash-open:note");
    paste_over(cx, window, "one\n2");

    // Another client replaces the hash with a string, so HSET fails.
    {
        let (driver, key) = (driver.clone(), key.clone().into());
        block(async move { driver.on_db(0).set_string(&key, "x", false).await }).unwrap();
    }
    press(cx, window, "ctrl-s");
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("value-save-error").is_some()
    });
    cx.update_window(window, |_, window, _| {
        let error = label(window, "value-save-error");
        assert!(error.contains("WRONGTYPE"), "{error}");
        assert!(
            window.try_find("redis-key-error").is_none(),
            "the error shows once"
        );
    })
    .unwrap();
    assert_eq!(editor_text(cx, window), "one\n2");
    assert_label(cx, window, "value-state", "1 line changed");

    // The key is a hash again, and the same dialog saves.
    {
        let (driver, key) = (driver.clone(), key.clone().into());
        block(async move { driver.on_db(0).delete_key(&key).await }).unwrap();
    }
    press(cx, window, "ctrl-s");
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("value-editor").is_none()
    });
    assert_eq!(hash_field(&driver, &key, "note").as_deref(), Some("one\n2"));
}

#[gpui_kit::test]
fn closing_with_an_edit_asks_and_broken_json_asks_once(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let driver = dev_redis_driver(0);
    let mut guard = RedisKeyGuard::new();
    let key = format!("{}hash", unique_prefix("f3ask"));
    guard.track(0, key.clone());
    set_hash_field(&driver, &key, "order", STORED);

    let dir = tempfile::tempdir().unwrap();
    let window = open_key(cx, dir.path(), &key);
    click(cx, window, "redis-hash-open:order");
    let broken = FORMATTED.replace("149000.00,", "149000.00");
    paste_over(cx, window, &broken);
    assert_label(
        cx,
        window,
        "value-json",
        "Line 7, column 7: a comma is missing before \"Name\"",
    );
    for button in ["value-format", "value-minify", "value-save-formatted"] {
        assert!(disabled(cx, window, button), "{button}");
    }

    // Escape and the close button ask; Cancel keeps the edit.
    for leave in ["escape", "x"] {
        match leave {
            "escape" => press(cx, window, "escape"),
            _ => click(cx, window, "value-dismiss"),
        }
        assert_label(cx, window, "discard-dialog", "Discard 1 changed line?");
        click(cx, window, "discard-cancel");
        assert_eq!(editor_text(cx, window), broken, "after {leave}");
    }
    // So does a click outside.
    step(cx, window, |window, cx| {
        let outside = gpui_kit::point(gpui_kit::px(20.), gpui_kit::px(400.));
        window.click_at("dialog", outside, cx);
    });
    assert!(on_screen(cx, window, "discard-dialog"));
    click(cx, window, "discard-cancel");

    // Discard goes back to the opened text.
    click(cx, window, "value-discard");
    assert_eq!(editor_text(cx, window), FORMATTED);
    assert_label(cx, window, "value-state", "No changes");

    // Saving broken JSON asks first, and writes what was typed.
    paste_over(cx, window, &broken);
    press(cx, window, "ctrl-s");
    assert_label(
        cx,
        window,
        "discard-dialog",
        "This is no longer valid JSON. Save anyway?",
    );
    assert_eq!(hash_field(&driver, &key, "order").as_deref(), Some(STORED));
    click(cx, window, "discard-confirm");
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("value-editor").is_none()
    });
    assert_eq!(
        hash_field(&driver, &key, "order").as_deref(),
        Some(&*broken)
    );

    // The stored value is broken now, so another edit to it does not ask.
    click(cx, window, "redis-hash-open:order");
    paste_over(cx, window, "[1");
    press(cx, window, "ctrl-s");
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("value-editor").is_none()
    });
    assert_eq!(hash_field(&driver, &key, "order").as_deref(), Some("[1"));

    // Discard and close drops the edit.
    click(cx, window, "redis-hash-open:order");
    paste_over(cx, window, "[2");
    press(cx, window, "escape");
    click(cx, window, "discard-confirm");
    assert!(!on_screen(cx, window, "value-editor"));
    assert_eq!(hash_field(&driver, &key, "order").as_deref(), Some("[1"));
}

#[gpui_kit::test]
fn a_string_opens_with_its_unsaved_text_and_a_set_member_opens_to_read(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let driver = dev_redis_driver(0);
    let mut guard = RedisKeyGuard::new();
    let string = format!("{}string", unique_prefix("f3str"));
    guard.track(0, string.clone());
    let set = format!("{}set", unique_prefix("f3set"));
    guard.track(0, set.clone());
    {
        let (driver, string, set) = (driver.clone(), string.clone().into(), set.clone().into());
        block(async move {
            driver.on_db(0).set_string(&string, "stored", false).await?;
            driver.on_db(0).set_add(&set, r#"{"a": 1}"#).await
        })
        .unwrap();
    }

    let dir = tempfile::tempdir().unwrap();
    let window = open_key(cx, dir.path(), &string);
    step(cx, window, |window, cx| {
        window.click("redis-string-value", cx);
        window.press("ctrl-end", cx);
        window.input(" typed", cx);
    });
    click(cx, window, "redis-string-open");
    assert_eq!(editor_text(cx, window), "stored typed");
    assert_label(cx, window, "value-state", "1 line changed");
    press(cx, window, "ctrl-s");
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("value-editor").is_none()
    });
    let details = {
        let (driver, key) = (driver.clone(), string.clone().into());
        block(async move { driver.on_db(0).inspect(&key).await }).unwrap()
    };
    assert_eq!(
        details.unwrap().value,
        RedisValue::String("stored typed".into())
    );

    let dir = tempfile::tempdir().unwrap();
    let window = open_key(cx, dir.path(), &set);
    click(cx, window, r#"redis-set-open:{"a": 1}"#);
    assert!(on_screen(cx, window, "value-read-only"));
    assert_label(
        cx,
        window,
        "value-state",
        "A set member cannot be changed in place",
    );
    assert!(!on_screen(cx, window, "value-save"));
    step(cx, window, |window, cx| window.input("x", cx));
    assert_eq!(editor_text(cx, window), "{\n  \"a\": 1\n}");
    // Copy takes the member as stored, not as laid out for reading.
    click(cx, window, "value-copy");
    let copied = cx.update(|cx| cx.read_from_clipboard()).unwrap();
    assert_eq!(copied.text().as_deref(), Some(r#"{"a": 1}"#));
    click(cx, window, "value-close");
    assert!(!on_screen(cx, window, "value-editor"));
}

#[gpui_kit::test]
fn a_json_cell_is_edited_reviewed_and_applied(cx: &mut TestAppContext) {
    json_cell(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_a_json_cell_is_edited_reviewed_and_applied(cx: &mut TestAppContext) {
    json_cell(cx, Store::MariaDb);
}

/// Table columns of the scratch tables below; column 0 is the row number.
const DOC: usize = 2;
const NOTE: usize = 3;

/// `json` keeps its text on both stores, so the bytes show what was written.
fn json_cell(cx: &mut TestAppContext, store: Store) {
    if !live() {
        return;
    }
    let scratch = Scratch::create_in(
        store,
        "f3_json",
        "id integer PRIMARY KEY, doc json, note text",
        r#"INSERT INTO {table} VALUES (1, '{"z": 1.10, "a": [1, 2]}', 'short'), (2, NULL, NULL)"#,
    );
    let dir = tempfile::tempdir().unwrap();
    let window = open_table(cx, dir.path(), store, &scratch);

    step(cx, window, |window, cx| {
        window.double_click(cell_id(0, DOC), cx)
    });
    let formatted = "{\n  \"z\": 1.10,\n  \"a\": [\n    1,\n    2\n  ]\n}";
    assert_eq!(editor_text(cx, window), formatted);
    assert_label(cx, window, "value-editor", "doc · row id 1");
    press(cx, window, "escape");
    assert!(
        !on_screen(cx, window, "pending-count"),
        "reading stages nothing"
    );

    // The grid has the keyboard again, so Enter opens the selected cell. The
    // save only stages.
    press(cx, window, "enter");
    paste_over(cx, window, &formatted.replace("1.10", "2.50"));
    press(cx, window, "ctrl-s");
    assert!(!on_screen(cx, window, "value-editor"));
    assert_label(cx, window, "pending-count", "1 change");
    assert_eq!(
        value(&scratch, "doc", 1).as_deref(),
        Some(r#"{"z": 1.10, "a": [1, 2]}"#),
        "nothing is written before Review & apply"
    );
    press(cx, window, "ctrl-z");
    assert!(!on_screen(cx, window, "pending-count"));
    press(cx, window, "ctrl-shift-z");

    // A NULL opens empty. Closing it leaves NULL; text makes it a value.
    // MariaDB's json is longtext, whose NULL needs Shift+Enter.
    step(cx, window, |window, cx| {
        window.click(cell_id(1, DOC), cx);
        window.press("shift-enter", cx);
    });
    assert_eq!(editor_text(cx, window), "");
    press(cx, window, "ctrl-s");
    press(cx, window, "escape");
    assert_label(cx, window, "pending-count", "1 change");
    press(cx, window, "shift-enter");
    paste_over(cx, window, "[true]");
    press(cx, window, "ctrl-s");
    assert_label(cx, window, "pending-count", "2 changes");

    review_and_apply(cx, window);
    assert_eq!(
        value(&scratch, "doc", 1).as_deref(),
        Some(r#"{"z": 2.50, "a": [1, 2]}"#)
    );
    assert_eq!(value(&scratch, "doc", 2).as_deref(), Some("[true]"));
    assert_eq!(value(&scratch, "note", 2), None);
}

#[gpui_kit::test]
fn a_crlf_value_keeps_its_line_ends(cx: &mut TestAppContext) {
    crlf(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_a_crlf_value_keeps_its_line_ends(cx: &mut TestAppContext) {
    crlf(cx, Store::MariaDb);
}

fn crlf(cx: &mut TestAppContext, store: Store) {
    if !live() {
        return;
    }
    let text = match store {
        Store::Postgres => r"E'one\r\ntwo\r\n', E'a\r\nb\nc'",
        Store::MariaDb => r"'one\r\ntwo\r\n', 'a\r\nb\nc'",
    };
    let scratch = Scratch::create_in(
        store,
        "f3_crlf",
        "id integer PRIMARY KEY, note text, mixed text",
        &format!("INSERT INTO {{table}} VALUES (1, {text})"),
    );
    let dir = tempfile::tempdir().unwrap();
    let window = open_table(cx, dir.path(), store, &scratch);

    step(cx, window, |window, cx| {
        window.double_click(cell_id(0, 2), cx)
    });
    assert!(!on_screen(cx, window, "cell-editor"));
    assert_eq!(editor_text(cx, window), "one\ntwo\n");
    cx.update_window(window, |_, window, _| {
        let place = label(window, "value-place");
        assert!(place.contains("3 lines  ·  CRLF  ·  10 bytes"), "{place}");
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.press("ctrl-end", cx);
        window.input("three", cx);
        window.press("enter", cx);
        window.input("four", cx);
    });
    press(cx, window, "ctrl-s");

    // Mixed line ends are shown as such and kept where they are.
    step(cx, window, |window, cx| {
        window.double_click(cell_id(0, 3), cx)
    });
    cx.update_window(window, |_, window, _| {
        let place = label(window, "value-place");
        assert!(place.contains("Mixed line ends"), "{place}");
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.press("ctrl-end", cx);
        window.input("!", cx);
    });
    press(cx, window, "ctrl-s");

    review_and_apply(cx, window);
    assert_eq!(
        value(&scratch, "note", 1).as_deref(),
        Some("one\r\ntwo\r\nthree\r\nfour")
    );
    assert_eq!(value(&scratch, "mixed", 1).as_deref(), Some("a\r\nb\nc!"));
}

#[gpui_kit::test]
fn the_value_decides_which_editor_opens(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = Scratch::create(
        "f3_open",
        "id integer PRIMARY KEY, doc jsonb, note text",
        "INSERT INTO {table} VALUES (1, '1', 'short'), (2, NULL, repeat('long ', 30))",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = open_table(cx, dir.path(), Store::Postgres, &scratch);

    // Short text stays inline; Shift+Enter takes what is typed so far along.
    step(cx, window, |window, cx| {
        window.double_click(cell_id(0, NOTE), cx)
    });
    assert!(on_screen(cx, window, "cell-editor"));
    step(cx, window, |window, cx| {
        window.press("end", cx);
        window.input("er", cx);
    });
    press(cx, window, "shift-enter");
    assert!(!on_screen(cx, window, "cell-editor"));
    assert_eq!(editor_text(cx, window), "shorter");
    paste_over(cx, window, "two\nlines");
    press(cx, window, "ctrl-s");
    cx.update_window(window, |_, window, _| {
        assert_eq!(cell(window, 0, NOTE).as_deref(), Some("two↵lines"));
    })
    .unwrap();

    // The pending text with two lines, still selected, and long text open the
    // dialog.
    press(cx, window, "f2");
    assert_eq!(editor_text(cx, window), "two\nlines");
    press(cx, window, "escape");
    step(cx, window, |window, cx| {
        window.click(cell_id(1, NOTE), cx);
        window.press("f2", cx);
    });
    assert_eq!(editor_text(cx, window), "long ".repeat(30));
    press(cx, window, "escape");

    // The menu offers it for text and JSON, not for a number.
    for (col, offered) in [(1, false), (DOC, true), (NOTE, true)] {
        step(cx, window, |window, cx| {
            window.right_click(cell_id(1, col), cx)
        });
        cx.update_window(window, |_, window, _| {
            assert_eq!(
                window.try_find_by_label("Open in editor").is_some(),
                offered,
                "column {col}"
            );
        })
        .unwrap();
        press(cx, window, "escape");
    }

    // A new row: Tab passes from the inline editor onto the JSON cell without
    // opening a dialog, and Enter opens it.
    click(cx, window, "add-row");
    assert!(on_screen(cx, window, "cell-editor"));
    step(cx, window, |window, cx| window.input("3", cx));
    press(cx, window, "tab");
    assert!(!on_screen(cx, window, "cell-editor"));
    assert!(!on_screen(cx, window, "value-editor"));
    press(cx, window, "enter");
    assert_label(cx, window, "value-editor", "doc · new row");
    assert_eq!(editor_text(cx, window), "");
    paste_over(cx, window, r#"{"a":1}"#);
    press(cx, window, "ctrl-s");

    // A row marked for delete only opens to read.
    step(cx, window, |window, cx| {
        window.click(cell_id(2, NOTE), cx);
        window.press("delete", cx);
        window.press("shift-enter", cx);
    });
    assert_label(cx, window, "value-state", "This row is marked for delete");
    press(cx, window, "escape");
    press(cx, window, "delete");

    review_and_apply(cx, window);
    assert_eq!(value(&scratch, "note", 1).as_deref(), Some("two\nlines"));
    assert_eq!(value(&scratch, "doc", 3).as_deref(), Some(r#"{"a": 1}"#));
}

#[gpui_kit::test]
fn a_table_without_a_primary_key_and_bytes_open_to_read(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = Scratch::create(
        "f3_nokey",
        "id integer, note text, data bytea",
        r"INSERT INTO {table} VALUES (1, E'one\ntwo', decode(repeat('ab', 100), 'hex'))",
    );
    let dir = tempfile::tempdir().unwrap();
    let window = open_table(cx, dir.path(), Store::Postgres, &scratch);
    step(cx, window, |window, cx| {
        window.double_click(cell_id(0, 2), cx)
    });
    assert_label(cx, window, "value-state", "This table has no primary key");
    step(cx, window, |window, cx| window.input("x", cx));
    assert_eq!(editor_text(cx, window), "one\ntwo");
    press(cx, window, "escape");
    assert!(!on_screen(cx, window, "value-editor"));

    // The grid holds only the first bytes, so they can never be saved back.
    step(cx, window, |window, cx| {
        window.click(cell_id(0, 3), cx);
        window.press("shift-enter", cx);
    });
    assert_label(
        cx,
        window,
        "value-state",
        "Binary value, first 64 bytes of 100 bytes",
    );
    assert_eq!(editor_text(cx, window), format!(r"\x{}…", "ab".repeat(64)));
}

#[gpui_kit::test]
fn a_query_result_cell_opens_to_read(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (fixture, sql_editor) = open_connected_query_tab(cx, dir.path(), Store::Postgres);
    let window = fixture.window;
    set_editor_sql(
        cx,
        window,
        &sql_editor,
        r#"SELECT '{"a": 1.10}'::json AS doc"#,
    );
    click(cx, window, "sql-run");
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(result_cell_id(0, 0)).is_some()
    });
    step(cx, window, |window, cx| {
        window.click(result_cell_id(0, 0), cx)
    });
    press(cx, window, "shift-enter");
    assert_label(cx, window, "value-editor", "doc · row 1");
    assert_label(cx, window, "value-state", "Query results are read only");
    assert!(!on_screen(cx, window, "value-save"));
    step(cx, window, |window, cx| window.input("x", cx));
    assert_eq!(editor_text(cx, window), "{\n  \"a\": 1.10\n}");
    press(cx, window, "escape");

    step(cx, window, |window, cx| {
        window.double_click(result_cell_id(0, 0), cx)
    });
    assert!(on_screen(cx, window, "value-editor"));
}
