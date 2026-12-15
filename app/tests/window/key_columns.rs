use std::time::Duration;

use gpui_kit::{
    AppContext as _, Background, TestAppContext, base::test_support::texts,
    component::ActiveTheme as _, test::TestWindowExt as _,
};

use crate::common::{self, Scratch, Store};

#[gpui_kit::test]
fn key_columns_show_pk_and_fk_tags_colors_and_hover_hints(cx: &mut TestAppContext) {
    check_key_columns(cx, Store::Postgres);
}

#[gpui_kit::test]
fn mariadb_key_columns_show_pk_and_fk_tags_colors_and_hover_hints(cx: &mut TestAppContext) {
    check_key_columns(cx, Store::MariaDb);
}

fn check_key_columns(cx: &mut TestAppContext, store: Store) {
    if !common::live() {
        return;
    }
    let parent = Scratch::create_in(
        store,
        "f5_win_parent",
        "id integer PRIMARY KEY, account_id integer NOT NULL UNIQUE",
        "INSERT INTO {table} (id, account_id) VALUES (1, 10)",
    );
    let schema = store.schema();
    let child_columns = format!(
        "order_id integer NOT NULL, \
         line_no integer NOT NULL, \
         account_id integer, \
         note varchar(32), \
         PRIMARY KEY (order_id, line_no), \
         FOREIGN KEY (order_id) REFERENCES {schema}.{} (id), \
         FOREIGN KEY (account_id) REFERENCES {schema}.{} (account_id)",
        parent.name, parent.name
    );
    let child = Scratch::create_in(
        store,
        "f5_win_child",
        &child_columns,
        "INSERT INTO {table} (order_id, line_no, account_id, note) VALUES \
         (1, 1, 10, 'rush'), (1, 2, NULL, 'pending')",
    );

    let dir = tempfile::tempdir().unwrap();
    let window = common::open_table_in(cx, dir.path(), store, &child.name, false);
    let order_hint = format!("References {schema}.{}(id)", parent.name);
    let account_hint = format!("References {schema}.{}(account_id)", parent.name);

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);

        assert_eq!(common::cell(window, 0, 1).as_deref(), Some("1"));
        assert_eq!(common::cell(window, 0, 2).as_deref(), Some("1"));
        assert_eq!(common::cell(window, 0, 3).as_deref(), Some("10"));
        assert_eq!(common::cell(window, 0, 4).as_deref(), Some("rush"));
        assert_eq!(common::cell(window, 1, 1).as_deref(), Some("1"));
        assert_eq!(common::cell(window, 1, 2).as_deref(), Some("2"));
        assert_eq!(common::cell(window, 1, 3).as_deref(), Some("NULL"));
        assert_eq!(common::cell(window, 1, 4).as_deref(), Some("pending"));
        assert!(
            window
                .within(common::cell_id(1, 3))
                .try_find("null")
                .is_some(),
            "NULL FK cell should keep its NULL token"
        );

        let pk_on_both = window
            .within(("th", 1usize))
            .try_find(("pk-tag", 1usize))
            .expect("order_id shows PK tag");
        assert_eq!(pk_on_both.label(), Some("PK"));
        let fk_on_both = window
            .within(("th", 1usize))
            .try_find(("fk-tag", 1usize))
            .expect("order_id shows FK tag");
        assert_eq!(fk_on_both.label(), Some("FK"));
        assert_eq!(fk_on_both.description(), Some(order_hint.as_str()));

        let pk_only = window
            .within(("th", 2usize))
            .try_find(("pk-tag", 2usize))
            .expect("line_no shows PK tag");
        assert_eq!(pk_only.label(), Some("PK"));
        assert!(
            window
                .within(("th", 2usize))
                .try_find(("fk-tag", 2usize))
                .is_none()
        );

        assert!(
            window
                .within(("th", 3usize))
                .try_find(("pk-tag", 3usize))
                .is_none()
        );
        let fk_only = window
            .within(("th", 3usize))
            .try_find(("fk-tag", 3usize))
            .expect("account_id shows FK tag");
        assert_eq!(fk_only.label(), Some("FK"));
        assert_eq!(fk_only.description(), Some(account_hint.as_str()));

        assert!(
            window
                .within(("th", 4usize))
                .try_find(("pk-tag", 4usize))
                .is_none()
        );
        assert!(
            window
                .within(("th", 4usize))
                .try_find(("fk-tag", 4usize))
                .is_none()
        );

        let theme = cx.theme();
        assert_ne!(theme.warning, theme.info);
        assert_ne!(theme.warning, theme.danger);
        assert_ne!(theme.info, theme.danger);
        let pk_bg: Background = theme.warning.opacity(0.10).into();
        let fk_bg: Background = theme.info.opacity(0.10).into();
        window.draw(cx).clear(cx);
        let quads = window.painted_quads();
        assert!(
            quads.iter().any(|quad| quad.background == pk_bg),
            "PK header tint was not painted"
        );
        assert!(
            quads.iter().any(|quad| quad.background == fk_bg),
            "FK header tint was not painted"
        );
    })
    .unwrap();

    for (col, expected_hint) in [(3usize, &account_hint), (1usize, &order_hint)] {
        cx.update_window(window, |_, window, cx| {
            window.hover(("fk-tag", col), cx);
        })
        .unwrap();
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
            let painted = texts(window);
            assert!(
                painted
                    .iter()
                    .any(|text| text.visible() && text.text() == expected_hint.as_str()),
                "hovering FK tag on column {col} did not show {expected_hint:?}: {painted:?}"
            );
        })
        .unwrap();
    }
}
