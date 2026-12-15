//! F4b: right-click menus on tabs, connections, tables and Redis keys.

use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, SharedString, TestAppContext,
    test::TestWindowExt as _,
};
use krust_core::{
    connections::PasswordChange,
    model::{ColorPreset, Connection, ConnectionId, Secret},
};

use crate::{
    common::{self, Fixture, LIVE_WAIT, Scratch, Store, cell_id, label, live, open, settle},
    redis::{RedisKeyGuard, dev_redis_driver, open_redis_connection, unique_prefix},
};

/// Runs one step in the window, then lets the app settle.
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

/// Right-clicks `target`, then clicks the menu item labelled `item`.
fn menu(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    target: impl Into<ElementId>,
    item: &str,
) {
    let target = target.into();
    step(cx, window, |window, cx| window.right_click(target, cx));
    step(cx, window, |window, cx| {
        let found = window.within("popup-menu").find_by_label(item);
        let id = found.path().last().cloned().expect("the item has an id");
        window.within("popup-menu").click(id, cx);
    });
}

/// Whether the item labelled `item` in the open menu is disabled.
fn menu_item_disabled(cx: &mut TestAppContext, window: AnyWindowHandle, item: &str) -> bool {
    cx.update_window(window, |_, window, _| {
        window.within("popup-menu").find_by_label(item).disabled() == Some(true)
    })
    .unwrap()
}

fn titles(cx: &mut TestAppContext, fixture: &Fixture) -> Vec<String> {
    cx.read(|cx| {
        fixture
            .shell
            .read(cx)
            .tab_targets()
            .iter()
            .map(|target| target.title().to_string())
            .collect()
    })
}

fn tab_id(path: &str) -> ElementId {
    ElementId::from(SharedString::from(format!("tab:{path}")))
}

fn save(fixture: &Fixture, cx: &mut TestAppContext, id: &str, name: &str) {
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections.save(
                Connection {
                    id: ConnectionId::new(id),
                    name: name.into(),
                    color: ColorPreset::Blue,
                    icon: "database".into(),
                    production: false,
                    config: Store::Postgres.config(),
                },
                PasswordChange::Set(Secret::new("krust-dev")),
                PasswordChange::Keep,
                cx,
            )
        })
    })
    .unwrap();
}

#[gpui_kit::test]
fn connection_menu_renames_duplicates_edits_and_deletes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = open(cx, dir.path());
    let window = fixture.window;
    save(&fixture, cx, "c-one", "one");
    let one = ConnectionId::new("c-one");

    // Rename: the name is selected, typing replaces it, Enter saves.
    menu(cx, window, "rail:c-one", "Rename");
    step(cx, window, |window, cx| {
        assert!(window.try_find("rename-dialog").is_some());
        window.input("orders db", cx);
        window.press("enter", cx);
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("rename-dialog").is_none());
    })
    .unwrap();
    let name = cx.read(|cx| {
        fixture
            .state
            .connections
            .read(cx)
            .get(&one)
            .unwrap()
            .name
            .clone()
    });
    assert_eq!(name, "orders db");

    // An empty name is refused under the field.
    menu(cx, window, "rail:c-one", "Rename");
    step(cx, window, |window, cx| {
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
    });
    step(cx, window, |window, cx| window.click("rename-save", cx));
    cx.update_window(window, |_, window, cx| {
        assert_eq!(label(window, "rename-error"), "Enter a name");
        window.click("rename-cancel", cx);
    })
    .unwrap();

    // Duplicate: a copy with the keychain password, selected, not connected.
    menu(cx, window, "rail:c-one", "Duplicate");
    let (copy, password) = cx.read(|cx| {
        let connections = fixture.state.connections.read(cx);
        let copy = connections
            .list()
            .iter()
            .find(|connection| connection.id != one)
            .expect("a copy was saved")
            .clone();
        let password = connections.password(&copy.id).unwrap();
        (copy, password)
    });
    assert_eq!(copy.name, "orders db copy");
    assert_eq!(copy.config, Store::Postgres.config());
    assert_eq!(password, Some(Secret::new("krust-dev")));
    cx.update_window(window, |_, window, _| {
        let rail = format!("rail:{}", copy.id.as_str());
        assert_eq!(
            window.find(SharedString::from(rail)).selected(),
            Some(true),
            "the copy is the active connection"
        );
        assert!(
            window.try_find("connect").is_some(),
            "the copy is not connected"
        );
    })
    .unwrap();

    // The sidebar header has the same menu; Edit opens the dialog.
    step(cx, window, |window, cx| {
        window.right_click("sidebar-header", cx)
    });
    assert!(!menu_item_disabled(cx, window, "Connect"));
    step(cx, window, |window, cx| {
        let found = window.within("popup-menu").find_by_label("Edit");
        let id = found.path().last().cloned().unwrap();
        window.within("popup-menu").click(id, cx);
    });
    step(cx, window, |window, cx| {
        assert!(window.try_find("test").is_some());
        assert!(
            !window.find("shown-schemas-only").visible(),
            "Edit opens the dialog at its top"
        );
        window.press("escape", cx);
    });

    // "Schemas to show…" opens the dialog too, at its card.
    menu(cx, window, "rail:c-one", "Schemas to show…");
    step(cx, window, |window, cx| {
        assert!(window.try_find("test").is_some());
        assert!(
            window.find("shown-schemas-only").visible(),
            "the form scrolled to the card"
        );
        window.press("escape", cx);
    });

    // Delete asks first; Cancel keeps it, Delete connection removes it.
    menu(cx, window, "rail:c-one", "Delete");
    step(cx, window, |window, cx| {
        assert_eq!(label(window, "discard-dialog"), "Delete orders db?");
        window.click("discard-cancel", cx);
    });
    assert!(cx.read(|cx| fixture.state.connections.read(cx).get(&one).is_some()));
    menu(cx, window, "rail:c-one", "Delete");
    step(cx, window, |window, cx| window.click("discard-confirm", cx));
    cx.read(|cx| {
        let connections = fixture.state.connections.read(cx);
        assert!(connections.get(&one).is_none());
        assert_eq!(connections.password(&one).unwrap(), None);
        assert!(connections.get(&copy.id).is_some(), "the copy stays");
    });
}

#[gpui_kit::test]
fn tab_table_and_connection_menus_on_postgres(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let scratch = Scratch::create_in(
        Store::Postgres,
        "f4_menu",
        "id serial PRIMARY KEY, name text NOT NULL",
        "INSERT INTO {table} (name) VALUES ('alpha'), ('beta')",
    );
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open_table_fixture(cx, dir.path(), Store::Postgres, &scratch.name, false);
    let window = fixture.window;
    let fixture_shell = fixture.shell.clone();
    let read_titles = |cx: &mut TestAppContext| titles(cx, &fixture);
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count") == "2 rows"
    });

    // A pending edit in the scratch tab.
    step(cx, window, |window, cx| {
        window.double_click(cell_id(0, 2), cx)
    });
    step(cx, window, |window, cx| {
        window.press("ctrl-a", cx);
        window.input("alpha 2", cx);
        window.press("enter", cx);
    });

    // Table menu: Open, then Open in SQL editor, then Copy name.
    menu(cx, window, "table:public.type_matrix", "Open");
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(tab_id("public.type_matrix")).is_some()
    });
    menu(cx, window, "table:public.type_matrix", "Open in SQL editor");
    let editor = cx
        .read(|cx| fixture_shell.read(cx).active_sql_editor())
        .expect("a query tab opened");
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-status") == "Ready"
    });
    let sql = cx.read(|cx| editor.read(cx).editor().read(cx).text().to_string());
    assert_eq!(sql, r#"SELECT * FROM "public"."type_matrix" LIMIT 100;"#);
    step(cx, window, |window, cx| window.click("sql-run", cx));
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "sql-result-tab:0").contains("3 rows")
    });
    menu(cx, window, "table:public.type_matrix", "Copy name");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("type_matrix".to_owned())
    );
    assert_eq!(
        read_titles(cx),
        [scratch.name.as_str(), "type_matrix", "Query 1"]
    );

    // Close tabs to the right of type_matrix closes the query tab.
    menu(
        cx,
        window,
        tab_id("public.type_matrix"),
        "Close tabs to the right",
    );
    assert_eq!(read_titles(cx), [scratch.name.as_str(), "type_matrix"]);
    step(cx, window, |window, cx| {
        window.right_click(tab_id("public.type_matrix"), cx)
    });
    assert!(menu_item_disabled(cx, window, "Close tabs to the right"));
    step(cx, window, |window, cx| window.press("escape", cx));

    // Close others would drop the scratch tab's edit: it asks first.
    menu(cx, window, tab_id("public.type_matrix"), "Close others");
    step(cx, window, |window, cx| {
        assert_eq!(
            label(window, "discard-dialog"),
            format!("Discard 1 change to {}?", scratch.name)
        );
        window.click("discard-cancel", cx);
    });
    assert_eq!(read_titles(cx), [scratch.name.as_str(), "type_matrix"]);

    // Close takes one tab; Close all asks for the edit and closes the rest.
    menu(cx, window, tab_id("public.type_matrix"), "Close");
    assert_eq!(read_titles(cx), [scratch.name.as_str()]);
    let scratch_tab = tab_id(&format!("public.{}", scratch.name));
    menu(cx, window, scratch_tab, "Close all");
    step(cx, window, |window, cx| window.click("discard-confirm", cx));
    assert!(read_titles(cx).is_empty());
    assert_eq!(
        scratch.rows("name", "id"),
        vec![vec![Some("alpha".into())], vec![Some("beta".into())]],
        "the dropped edit was not saved"
    );

    // The connection menu disconnects.
    menu(cx, window, "rail:c-local-dev", "Disconnect");
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("connect").is_some()
    });
}

#[gpui_kit::test]
fn redis_key_menu_copies_and_deletes_a_key(cx: &mut TestAppContext) {
    if !live() {
        return;
    }
    let verifier = dev_redis_driver(0);
    let prefix = unique_prefix("f4b");
    let folder = prefix.trim_end_matches(':').to_owned();
    let mut guard = RedisKeyGuard::new();
    let key = guard.track(0, format!("{prefix}menu"));
    {
        let (driver, key) = (verifier.clone(), key.clone());
        common::block(async move { driver.set_string(&key, "bye", false).await.unwrap() });
    }

    let dir = tempfile::tempdir().unwrap();
    let (fixture, window) = open_redis_connection(cx, dir.path(), false);
    let pattern = format!("{prefix}*");
    step(cx, window, |window, cx| {
        window.click("redis-pattern", cx);
        window.input(&pattern, cx);
        window.press("enter", cx);
    });
    let folder_id = ElementId::from(SharedString::from(format!("redis-folder:{folder}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(folder_id.clone()).is_some()
    });
    step(cx, window, |window, cx| window.click(folder_id.clone(), cx));
    let key_id = ElementId::from(SharedString::from(format!("redis-key:{key}")));
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find(key_id.clone()).is_some()
    });

    menu(cx, window, key_id.clone(), "Copy key");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(key.to_string())
    );
    menu(cx, window, key_id.clone(), "Open");
    settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "redis-key-type") == "String"
    });
    assert_eq!(titles(cx, &fixture), [key.to_string()]);

    // Delete reviews the command; on a connection that is not Production,
    // Apply is on at once.
    menu(cx, window, key_id.clone(), "Delete");
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("redis-prod-delete-dialog").is_some());
        assert!(window.try_find("redis-prod-delete-check").is_none());
        assert_ne!(
            window.find("redis-prod-delete-apply").disabled(),
            Some(true)
        );
    })
    .unwrap();
    step(cx, window, |window, cx| {
        window.click("redis-prod-delete-apply", cx)
    });
    settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("redis-prod-delete-dialog").is_none()
            && window.try_find(key_id.clone()).is_none()
    });
    assert!(titles(cx, &fixture).is_empty(), "the key's tab closed");
    let (driver, gone) = (verifier.clone(), key.clone());
    assert_eq!(
        common::block(async move { driver.inspect(&gone).await.unwrap() }),
        None
    );
}
