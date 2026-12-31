//! "Databases to show" in the connection dialog, and the tree's "Show all"
//! row and filter box (0.1.0 feedback, F4a).
//!
//! The live test runs when `KRUST_LIVE=1`, against the dev MariaDB in
//! `dev/compose.yaml`. It connects as root, who sees every database, and
//! creates and drops its own scratch databases.

use crate::common;

use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui_kit::{
    App, AppContext as _, ElementId, Role, ScrollDelta, TestAppContext, Window, point, px,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use krust_core::{
    connections::PasswordChange,
    model::{ColorPreset, Connection, ConnectionConfig, ConnectionId, Secret, SqlConfig},
    sql::{SqlDriver, mariadb::MariaDbDriver},
};

const WAIT: Duration = Duration::from_secs(2);
const ROOT_PASSWORD: &str = "krust-dev-root";

/// The dev MariaDB as root.
fn root_config(database: Option<&str>) -> SqlConfig {
    SqlConfig {
        port: 13306,
        user: "root".into(),
        database: database.map(str::to_owned),
        ..common::dev_postgres()
    }
}

/// Databases that a test creates on the dev MariaDB and drops when it ends.
struct ScratchDatabases {
    /// In every name, so the filter box can find all of them.
    tag: String,
    names: Vec<String>,
    driver: Arc<dyn SqlDriver>,
}

impl ScratchDatabases {
    fn create(suffixes: &[&str]) -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            % 1_000_000_000;
        let tag = format!("f4a_{}_{unique}", std::process::id());
        let config = root_config(None);
        let driver = common::block(async move {
            let driver = MariaDbDriver::connect(&config, Some(&Secret::new(ROOT_PASSWORD))).await?;
            Ok::<_, krust_core::sql::SqlError>(Arc::new(driver) as Arc<dyn SqlDriver>)
        })
        .unwrap_or_else(|error| panic!("connect to the dev MariaDB as root: {error}"));
        let scratch = Self {
            names: suffixes
                .iter()
                .map(|suffix| format!("{tag}_{suffix}"))
                .collect(),
            tag,
            driver,
        };
        for name in &scratch.names {
            scratch.run(&format!("CREATE DATABASE {}", scratch.quote(name)));
        }
        scratch
    }

    fn quote(&self, name: &str) -> String {
        self.driver.dialect().quote_ident(name)
    }

    fn run(&self, sql: &str) {
        let driver = self.driver.clone();
        let sql = sql.to_owned();
        common::block(async move { driver.execute(&sql).await }).expect("the statement runs");
    }
}

impl Drop for ScratchDatabases {
    fn drop(&mut self) {
        for name in &self.names {
            let sql = format!("DROP DATABASE IF EXISTS {}", self.quote(name));
            let driver = self.driver.clone();
            if let Err(error) = common::block(async move { driver.execute(&sql).await }) {
                eprintln!("could not drop {name}: {error}");
            }
        }
    }
}

/// Clicks a dialog field and replaces its text.
fn fill(window: &mut Window, field: &'static str, text: &str, cx: &mut App) {
    let mut dialog = window.within("dialog");
    dialog.click(field, cx);
    dialog.press("ctrl-a", cx);
    dialog.input(text, cx);
}

/// Scrolls the connection form to its last cards.
fn scroll_form_down(window: &mut Window, cx: &mut App) {
    let down = ScrollDelta::Pixels(point(px(0.), px(-900.)));
    window.within("dialog").scroll("connection-form", down, cx);
    window.render_frame(cx);
}

fn dialog_label(window: &mut Window, id: &'static str) -> String {
    window
        .within("dialog")
        .try_find(id)
        .and_then(|element| element.label().map(str::to_owned))
        .unwrap_or_default()
}

/// The schema rows the tree shows, top to bottom.
fn schema_rows(window: &Window) -> Vec<String> {
    window
        .find_all_by_role(Role::TreeItem)
        .into_iter()
        .filter(|row| {
            matches!(row.path().last(), Some(ElementId::Name(id)) if id.starts_with("schema:"))
        })
        .filter_map(|row| row.label().map(str::to_owned))
        .collect()
}

fn filter_text(window: &Window) -> String {
    window
        .find("tree-filter")
        .value()
        .unwrap_or_default()
        .to_owned()
}

/// Replaces the tree filter's text; Escape empties it.
fn type_filter(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle, text: &str) {
    cx.update_window(window, |_, window, cx| {
        window.click("tree-filter", cx);
        window.press("escape", cx);
        window.input(text, cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| filter_text(window) == text);
}

#[gpui_kit::test]
async fn only_the_chosen_databases_show_until_show_all_and_the_filter_narrows_them(
    cx: &mut TestAppContext,
) {
    if !common::live() {
        return;
    }
    let scratch = ScratchDatabases::create(&["alpha", "beta", "gamma"]);
    let [alpha, beta, gamma] = [0, 1, 2].map(|index| scratch.names[index].clone());
    scratch.run(&format!(
        "CREATE TABLE {}.ledger (id INT PRIMARY KEY)",
        scratch.quote(&alpha)
    ));
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;

    // A new MariaDB connection whose Database is alpha picks "Only these":
    // the server's list loads with the dialog's settings.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("welcome-add", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("dialog").is_some()
    });
    cx.update_window(window, |_, window, cx| {
        window.within("dialog").click("kind-mariadbmysql", cx);
        window.render_frame(cx);
        fill(window, "field-name", "maria-root", cx);
        fill(window, "field-host", "127.0.0.1", cx);
        fill(window, "field-port", "13306", cx);
        fill(window, "field-database", &alpha, cx);
        fill(window, "field-user", "root", cx);
        fill(window, "field-password", ROOT_PASSWORD, cx);
        scroll_form_down(window, cx);
        window.within("dialog").click("shown-schemas-only", cx);
    })
    .unwrap();
    let pick = |name: &str| format!("shown-schema:{name}");
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.within("dialog").try_find(pick(&gamma)).is_some()
    });
    cx.update_window(window, |_, window, cx| {
        scroll_form_down(window, cx);
        for name in [&alpha, &beta, &gamma, &"krust".to_owned()] {
            let checkbox = window.within("dialog").find(pick(name));
            assert_eq!(checkbox.checked(), Some(false), "{name} starts unticked");
        }
        window.within("dialog").click(pick(&alpha), cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.within("dialog").find(pick(&alpha)).checked() == Some(true)
    });
    cx.update_window(window, |_, window, cx| {
        window.within("dialog").click("save", cx)
    })
    .unwrap();

    // The tree lists alpha alone, opened because it is the Database.
    let alpha_row = format!("schema:{alpha}");
    let ledger = format!("table:{alpha}.ledger");
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find("dialog").is_none() && window.try_find(ledger.clone()).is_some()
    });
    let saved = cx.update(|cx| fixture.state.connections.read(cx).list().to_vec());
    let ConnectionConfig::MariaDb(sql) = &saved[0].config else {
        panic!("a MariaDB connection");
    };
    assert_eq!(sql.shown_schemas, Some(BTreeSet::from([alpha.clone()])));
    cx.update_window(window, |_, window, _| {
        assert_eq!(schema_rows(window), std::slice::from_ref(&alpha));
        assert_eq!(
            window.find(alpha_row.clone()).expanded(),
            Some(true),
            "MariaDB opens the connection's Database"
        );
        assert_eq!(
            window.find("tree-filter").placeholder(),
            Some("Filter databases and tables")
        );
        let show_all = common::label(window, "tree-show-all");
        let total: usize = show_all
            .strip_prefix("Show all ")
            .and_then(|rest| rest.strip_suffix(" databases"))
            .and_then(|count| count.parse().ok())
            .unwrap_or_else(|| panic!("the Show all row: {show_all:?}"));
        assert!(total >= 4, "alpha, beta, gamma and krust: {total}");
    })
    .unwrap();

    // The filter box works on top of the chosen databases: beta and gamma
    // match the tag but stay hidden.
    type_filter(cx, window, &scratch.tag);
    cx.update_window(window, |_, window, _| {
        assert_eq!(schema_rows(window), std::slice::from_ref(&alpha));
        assert!(window.try_find("tree-show-all").is_some());
    })
    .unwrap();
    type_filter(cx, window, "");

    // "Show all" brings the rest back for as long as the tree lives.
    cx.update_window(window, |_, window, cx| window.click("tree-show-all", cx))
        .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        let rows = schema_rows(window);
        [&alpha, &beta, &gamma, &"krust".to_owned()]
            .iter()
            .all(|name| rows.contains(name))
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("tree-show-all").is_none());
    })
    .unwrap();

    // Filter text narrows the databases by name, in any case, and does not
    // open them.
    type_filter(cx, window, &format!("{}_BETA", scratch.tag.to_uppercase()));
    cx.update_window(window, |_, window, _| {
        assert_eq!(schema_rows(window), std::slice::from_ref(&beta));
        assert_eq!(
            window.find(format!("schema:{beta}")).expanded(),
            Some(false)
        );
    })
    .unwrap();

    // An open database also shows when one of its loaded tables matches.
    type_filter(cx, window, "LEDGER");
    cx.update_window(window, |_, window, _| {
        assert_eq!(schema_rows(window), std::slice::from_ref(&alpha));
        assert!(window.find(ledger.clone()).visible());
    })
    .unwrap();

    // Clearing the text restores the list.
    type_filter(cx, window, "");
    cx.update_window(window, |_, window, _| {
        let rows = schema_rows(window);
        for name in [&alpha, &beta, &gamma] {
            assert!(rows.contains(name), "{name} is back: {rows:?}");
        }
    })
    .unwrap();
}

/// The saved picks show before the server's list loads, a failed load says
/// why in the footer, and "Only these" with nothing ticked is refused under
/// the card. No server answers on port 1.
#[gpui_kit::test]
async fn saved_picks_show_ticked_and_an_empty_pick_is_refused_under_the_card(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;
    let id = ConnectionId::new("c-picky");
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections.save(
                Connection {
                    id: id.clone(),
                    name: "picky".into(),
                    color: ColorPreset::Teal,
                    icon: "database".into(),
                    production: false,
                    config: ConnectionConfig::MariaDb(SqlConfig {
                        port: 1,
                        shown_schemas: Some(BTreeSet::from(["billing".into(), "shop".into()])),
                        ..common::dev_postgres()
                    }),
                },
                PasswordChange::Set(Secret::new("krust-dev")),
                PasswordChange::Keep,
                cx,
            )
        })
    })
    .unwrap();
    cx.update_window(window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.open_dialog(Some(id.clone()), window, cx)
        });
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("dialog").is_some()
    });

    cx.update_window(window, |_, window, cx| {
        scroll_form_down(window, cx);
        let dialog = window.within("dialog");
        assert_eq!(
            dialog.find("shown-schemas-only").selected(),
            Some(true),
            "a saved list opens as Only these"
        );
        for name in ["billing", "shop"] {
            assert_eq!(
                dialog.find(format!("shown-schema:{name}")).checked(),
                Some(true),
                "{name} shows ticked before the list loads"
            );
        }
        window.within("dialog").click("shown-schemas-load", cx);
    })
    .unwrap();
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        !dialog_label(window, "footer-status").is_empty()
            && dialog_label(window, "shown-schemas-status").starts_with("Load ")
    });

    cx.update_window(window, |_, window, cx| {
        scroll_form_down(window, cx);
        window.within("dialog").click("shown-schema:billing", cx);
        window.within("dialog").click("shown-schema:shop", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.within("dialog").find("shown-schema:shop").checked() == Some(false)
    });
    cx.update_window(window, |_, window, cx| {
        window.within("dialog").click("save", cx)
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        !dialog_label(window, "field-error").is_empty()
    });
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            dialog_label(window, "field-error"),
            "Pick at least one database, or choose All"
        );
        assert_eq!(dialog_label(window, "footer-status"), "");
        // Under the list, in the card, and scrolled into view.
        let list = window.within("dialog").find("shown-schemas-list").bounds();
        let form = window.within("dialog").find("connection-form").bounds();
        let error = window.within("dialog").find("field-error").bounds();
        assert!(
            error.top() >= list.bottom() && error.bottom() <= form.bottom(),
            "list {list:?}, error {error:?}, form {form:?}"
        );
    })
    .unwrap();
    let saved = cx.update(|cx| fixture.state.connections.read(cx).get(&id).cloned());
    let ConnectionConfig::MariaDb(sql) = saved.unwrap().config else {
        panic!("a MariaDB connection");
    };
    assert_eq!(
        sql.shown_schemas,
        Some(BTreeSet::from(["billing".into(), "shop".into()])),
        "nothing was saved"
    );

    // All saves, and drops the list.
    cx.update_window(window, |_, window, cx| {
        window.within("dialog").click("shown-schemas-all", cx);
        window.render_frame(cx);
        assert_eq!(dialog_label(window, "field-error"), "");
        window.within("dialog").click("save", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    });
    let saved = cx.update(|cx| fixture.state.connections.read(cx).get(&id).cloned());
    let ConnectionConfig::MariaDb(sql) = saved.unwrap().config else {
        panic!("a MariaDB connection");
    };
    assert_eq!(sql.shown_schemas, None);
}

/// The search box narrows a long list, and "Select all" and "Clear" change
/// only what it lists. No server answers on port 1.
#[gpui_kit::test]
async fn the_databases_to_show_are_searched_and_picked_together(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;
    let id = ConnectionId::new("c-many");
    let names = ["app_audit", "app_dev", "Audit_archive", "billing", "shop"];
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections.save(
                Connection {
                    id: id.clone(),
                    name: "many".into(),
                    color: ColorPreset::Teal,
                    icon: "database".into(),
                    production: false,
                    config: ConnectionConfig::MariaDb(SqlConfig {
                        port: 1,
                        shown_schemas: Some(names.map(String::from).into()),
                        ..common::dev_postgres()
                    }),
                },
                PasswordChange::Set(Secret::new("krust-dev")),
                PasswordChange::Keep,
                cx,
            )
        })
    })
    .unwrap();
    cx.update_window(window, |_, window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.open_dialog(Some(id.clone()), window, cx)
        });
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("dialog").is_some()
    });
    cx.update_window(window, |_, window, cx| {
        scroll_form_down(window, cx);
        assert_eq!(dialog_label(window, "shown-schemas-count"), "5 of 5 shown");
        assert_eq!(
            window
                .within("dialog")
                .find("shown-schemas-select-all")
                .disabled(),
            Some(true),
            "all of them show already"
        );
        window.within("dialog").click("shown-schemas-search", cx);
        window.input("audit", cx);
    })
    .unwrap();
    let listed = |window: &mut Window| -> Vec<&str> {
        let dialog = window.within("dialog");
        names
            .into_iter()
            .filter(|name| dialog.try_find(format!("shown-schema:{name}")).is_some())
            .collect()
    };
    common::settle(cx, window, WAIT, |window, _| {
        listed(window) == ["app_audit", "Audit_archive"]
    });

    // Clear leaves the ones the search hides.
    cx.update_window(window, |_, window, cx| {
        window.within("dialog").click("shown-schemas-clear", cx)
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        dialog_label(window, "shown-schemas-count") == "3 of 5 shown"
    });
    cx.update_window(window, |_, window, cx| {
        assert_eq!(
            dialog_label(window, "shown-schemas-select-all"),
            "Select all 2"
        );
        window
            .within("dialog")
            .click("shown-schema:Audit_archive", cx);
        window.render_frame(cx);
        assert_eq!(dialog_label(window, "shown-schemas-count"), "4 of 5 shown");
        window
            .within("dialog")
            .click("shown-schemas-select-all", cx);
        window.render_frame(cx);
        assert_eq!(dialog_label(window, "shown-schemas-count"), "5 of 5 shown");
        window.within("dialog").click("shown-schema:app_audit", cx);
        window.within("dialog").click("shown-schemas-search", cx);
        window.input("nothing", cx);
        // Enter in the search leaves the dialog and its picks as they are.
        window.press("enter", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| listed(window).is_empty());
    cx.update_window(window, |_, window, cx| {
        assert_eq!(dialog_label(window, "shown-schemas-count"), "4 of 5 shown");
        // In a field it saves, as "Save" does.
        let up = ScrollDelta::Pixels(point(px(0.), px(900.)));
        window.within("dialog").scroll("connection-form", up, cx);
        window.render_frame(cx);
        fill(window, "field-name", "several", cx);
        window.press("enter", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    });
    let saved = cx.update(|cx| fixture.state.connections.read(cx).get(&id).cloned());
    let saved = saved.unwrap();
    assert_eq!(saved.name, "several");
    let ConnectionConfig::MariaDb(sql) = saved.config else {
        panic!("a MariaDB connection");
    };
    let kept = ["Audit_archive", "app_dev", "billing", "shop"].map(String::from);
    assert_eq!(sql.shown_schemas, Some(kept.into()));
}

/// Enter on a button of the dialog presses that button, and in a form that
/// cannot be saved it shows what is missing.
#[gpui_kit::test]
async fn enter_in_the_connection_dialog_loses_nothing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("welcome-add", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("dialog").is_some()
    });
    cx.update_window(window, |_, window, cx| {
        fill(window, "field-host", "db.example.com", cx);
        window.press("enter", cx);
        window.render_frame(cx);
        let dialog = window.within("dialog");
        assert_eq!(dialog.find("field-host").value(), Some("db.example.com"));
        // The name is missing, and has the keyboard now. The button before
        // it is Close.
        window.press("shift-tab", cx);
        window.press("enter", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    });
    let saved = cx.update(|cx| fixture.state.connections.read(cx).list().len());
    assert_eq!(saved, 0);
}
