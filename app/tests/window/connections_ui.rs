//! The connection dialog and the shell, driven through the real views with
//! pointer and keyboard input.
//!
//! The live parts run when `KRUST_LIVE=1`, against the dev Postgres and
//! MariaDB in `dev/compose.yaml`.

use crate::common;

use std::{fs, path::Path, time::Duration};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ScrollDelta, TestAppContext, Window,
    base::test_support::texts,
    point, px,
    test::{TestAppContextExt as _, TestWindowExt as _},
};
use krust_core::{
    connections::{ConnectionStore, FILE_NAME, PasswordChange, SecretStore as _},
    model::{ColorPreset, Connection, ConnectionConfig, ConnectionId, Secret, SqlConfig, TlsMode},
};

const WAIT: Duration = Duration::from_secs(2);
const LIVE_WAIT: Duration = Duration::from_secs(20);

/// Clicks a dialog field and replaces its text.
fn fill(window: &mut Window, field: &'static str, text: &str, cx: &mut App) {
    let mut dialog = window.within("dialog");
    dialog.click(field, cx);
    dialog.press("ctrl-a", cx);
    dialog.input(text, cx);
}

/// The accessible label of `id`, or an empty string when it is not shown.
fn label(window: &Window, id: &'static str) -> String {
    window
        .try_find(id)
        .and_then(|element| element.label().map(str::to_owned))
        .unwrap_or_default()
}

fn dialog_label(window: &mut Window, id: &'static str) -> String {
    window
        .within("dialog")
        .try_find(id)
        .and_then(|element| element.label().map(str::to_owned))
        .unwrap_or_default()
}

async fn open_new_connection_dialog(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("welcome-add", cx);
    })
    .unwrap();
    cx.wait_for(window, WAIT, |window, _| {
        window.try_find("dialog").is_some()
    })
    .await;
}

#[gpui_kit::test]
async fn a_postgres_connection_made_in_the_dialog_reloads_from_disk_without_its_password(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;
    open_new_connection_dialog(cx, window).await;

    cx.update_window(window, |_, window, cx| {
        assert_eq!(
            window.within("dialog").find("field-port").value(),
            Some("5432"),
            "a new Postgres connection starts on the default port"
        );
        fill(window, "field-name", "local-dev", cx);
        fill(window, "field-host", "127.0.0.1", cx);
        fill(window, "field-port", "15432", cx);
        fill(window, "field-database", "krust", cx);
        fill(window, "field-user", "krust", cx);
        fill(window, "field-password", "krust-dev", cx);
        window.within("dialog").click("save", cx);
    })
    .unwrap();
    cx.wait_for(window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    })
    .await;

    // The store kept the connection, and the password went to the secret
    // store only.
    let saved = cx.update(|cx| fixture.state.connections.read(cx).list().to_vec());
    assert_eq!(saved.len(), 1);
    let id = saved[0].id.clone();
    assert_eq!(saved[0].name, "local-dev");
    let reloaded = ConnectionStore::open(dir.path(), fixture.secrets.clone()).unwrap();
    assert_eq!(reloaded.list(), saved.as_slice());
    assert_eq!(
        reloaded.get(&id).unwrap().config,
        ConnectionConfig::Postgres(SqlConfig {
            host: "127.0.0.1".into(),
            port: 15432,
            user: "krust".into(),
            database: Some("krust".into()),
            tls: TlsMode::Prefer,
            ca_file: None,
            ssh: None,
            shown_schemas: None,
        })
    );
    assert_eq!(
        reloaded.password(&id).unwrap().unwrap().expose(),
        "krust-dev"
    );
    let file = fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
    assert!(
        !file.contains("krust-dev"),
        "the password reached the file: {file}"
    );

    // Save and connect made it the active connection; the rail shows it.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find(format!("rail:{}", id.as_str())).visible());
    })
    .unwrap();

    if !common::live() {
        return;
    }
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("table:public.type_matrix").is_some()
            && window.try_find("table:public.big_table").is_some()
    });
    cx.update_window(window, |_, window, cx| {
        let status = label(window, "status-connection");
        assert!(
            status.starts_with("PostgreSQL 17") && status.contains("local-dev"),
            "status bar: {status}"
        );
        window.click("table:public.type_matrix", cx);
    })
    .unwrap();
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        label(window, "row-count") == "3 rows"
    });
    cx.update_window(window, |_, window, _| {
        assert!(window.find("tab:public.type_matrix").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn a_mariadb_connection_tests_saves_and_opens_from_the_dialog(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;
    open_new_connection_dialog(cx, window).await;

    cx.update_window(window, |_, window, cx| {
        window.within("dialog").click("kind-mariadbmysql", cx);
        window.render_frame(cx);
        assert_eq!(
            window.within("dialog").find("field-port").value(),
            Some("3306"),
            "the port follows the store type"
        );
        fill(window, "field-name", "local-maria", cx);
        fill(window, "field-host", "127.0.0.1", cx);
        fill(window, "field-port", "13306", cx);
        fill(window, "field-database", "krust", cx);
        fill(window, "field-user", "krust", cx);
        fill(window, "field-password", "krust-dev", cx);
        window.within("dialog").click("test", cx);
    })
    .unwrap();
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        dialog_label(window, "footer-status").starts_with("Connected · MariaDB 11.")
    });

    cx.update_window(window, |_, window, cx| {
        window.within("dialog").click("save", cx)
    })
    .unwrap();
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("dialog").is_none()
            && window.try_find("table:krust.type_matrix").is_some()
            && window.try_find("table:krust.big_table").is_some()
    });
    let saved = cx.update(|cx| fixture.state.connections.read(cx).list().to_vec());
    assert!(matches!(saved[0].config, ConnectionConfig::MariaDb(_)));
    cx.update_window(window, |_, window, _| {
        let status = label(window, "status-connection");
        assert!(
            status.starts_with("MariaDB 11.") && status.contains("local-maria"),
            "status bar: {status}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
async fn a_redis_connection_tests_saves_and_opens_from_the_dialog(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;
    open_new_connection_dialog(cx, window).await;

    cx.update_window(window, |_, window, cx| {
        window.within("dialog").click("kind-redis", cx);
        window.render_frame(cx);
        assert_eq!(
            window.within("dialog").find("field-port").value(),
            Some("6379"),
            "the port follows the store type"
        );
        fill(window, "field-name", "local-redis", cx);
        fill(window, "field-host", "127.0.0.1", cx);
        fill(window, "field-port", "16379", cx);
        fill(window, "field-redis-database", "0", cx);
        fill(window, "field-password", "krust-dev", cx);
        window.within("dialog").click("test", cx);
    })
    .unwrap();
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        dialog_label(window, "footer-status").starts_with("Connected · Redis 7.")
    });

    cx.update_window(window, |_, window, cx| {
        window.within("dialog").click("save", cx)
    })
    .unwrap();
    common::settle(cx, window, LIVE_WAIT, |window, _| {
        window.try_find("dialog").is_none()
            && window.try_find("redis-pattern").is_some()
            && window.try_find("redis-db-select").is_some()
    });
    let saved = cx.update(|cx| fixture.state.connections.read(cx).list().to_vec());
    assert!(matches!(saved[0].config, ConnectionConfig::Redis(_)));
    let file = fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
    assert!(
        !file.contains("krust-dev"),
        "the Redis password reached the file: {file}"
    );
    cx.update_window(window, |_, window, _| {
        let status = label(window, "status-connection");
        assert!(
            status.starts_with("Redis 7.") && status.contains("local-redis"),
            "status bar: {status}"
        );
    })
    .unwrap();
}

/// Verify checks the server's certificate. The dev Postgres presents a
/// self-signed one, so Verify fails where Required connects.
#[gpui_kit::test]
async fn verify_checks_the_certificate_and_takes_a_ca_file(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;
    open_new_connection_dialog(cx, window).await;
    let live = common::live();
    let test_says = |cx: &mut TestAppContext, start: &str| {
        cx.update_window(window, |_, window, cx| {
            window.within("dialog").click("test", cx)
        })
        .unwrap();
        common::settle(cx, window, LIVE_WAIT, |window, _| {
            dialog_label(window, "footer-status").starts_with(start)
        });
    };

    cx.update_window(window, |_, window, cx| {
        fill(window, "field-name", "verified", cx);
        fill(window, "field-host", "127.0.0.1", cx);
        fill(window, "field-port", "15432", cx);
        fill(window, "field-database", "krust", cx);
        fill(window, "field-user", "krust", cx);
        fill(window, "field-password", "krust-dev", cx);
        assert!(window.within("dialog").try_find("field-ca-file").is_none());
        window.within("dialog").click("tls-verify", cx);
        window.render_frame(cx);
        // The field shows below the Encryption card, under the fold.
        let down = ScrollDelta::Pixels(point(px(0.), px(-600.)));
        window.within("dialog").scroll("connection-form", down, cx);
        window.render_frame(cx);
        assert!(window.within("dialog").find("field-ca-file").visible());
    })
    .unwrap();
    if live {
        test_says(
            cx,
            "the server's certificate is not signed by a trusted authority",
        );
    }
    cx.update_window(window, |_, window, cx| {
        fill(window, "field-ca-file", "no-such-ca.pem", cx)
    })
    .unwrap();
    if live {
        test_says(cx, "could not read the CA file no-such-ca.pem");
    }
    cx.update_window(window, |_, window, cx| {
        window.within("dialog").click("tls-require", cx);
        window.render_frame(cx);
        assert!(window.within("dialog").try_find("field-ca-file").is_none());
    })
    .unwrap();
    if live {
        test_says(cx, "Connected · PostgreSQL 17");
    }

    // The CA file stays while the dialog is open, and saves with Verify.
    cx.update_window(window, |_, window, cx| {
        window.within("dialog").click("tls-verify", cx);
        window.render_frame(cx);
        assert_eq!(
            window.within("dialog").find("field-ca-file").value(),
            Some("no-such-ca.pem")
        );
        window.within("dialog").click("save", cx);
    })
    .unwrap();
    cx.wait_for(window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    })
    .await;
    let saved = cx.update(|cx| fixture.state.connections.read(cx).list().to_vec());
    let ConnectionConfig::Postgres(sql) = &saved[0].config else {
        panic!("a Postgres connection");
    };
    assert_eq!(sql.tls, TlsMode::VerifyFull);
    assert_eq!(sql.ca_file.as_deref(), Some(Path::new("no-such-ca.pem")));
}

#[gpui_kit::test]
async fn stores_krust_cannot_open_yet_and_ssh_say_so_in_the_dialog_footer(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;
    open_new_connection_dialog(cx, window).await;

    cx.update_window(window, |_, window, cx| {
        assert!(
            window
                .within("dialog")
                .within("kind-redis")
                .try_find("kind-soon")
                .is_none(),
            "Redis is supported and does not show the Soon tag"
        );
        assert!(
            window
                .within("dialog")
                .within("kind-s3-compatible")
                .try_find("kind-soon")
                .is_some(),
            "S3 still shows the Soon tag"
        );
        window.within("dialog").click("kind-redis", cx);
        window.render_frame(cx);
        assert_eq!(
            window.within("dialog").find("field-port").value(),
            Some("6379"),
            "the port follows the store type"
        );
        window.within("dialog").click("kind-s3-compatible", cx);
        window.render_frame(cx);
        fill(window, "field-endpoint", "http://127.0.0.1:19000", cx);
        fill(window, "field-access-key", "krust", cx);
        window.within("dialog").click("test", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        dialog_label(window, "footer-status").starts_with("Coming soon")
    });

    // Enabling SSH reveals the tunnel fields and auth methods, and validates
    // required SSH inputs before connecting.
    cx.update_window(window, |_, window, cx| {
        window.within("dialog").click("kind-postgresql", cx);
        window.render_frame(cx);
        assert_eq!(
            window.within("dialog").find("field-port").value(),
            Some("5432")
        );
        assert!(window.within("dialog").try_find("field-ssh-host").is_none());

        window.within("dialog").click("ssh-switch", cx);
        window.render_frame(cx);
        let down = ScrollDelta::Pixels(point(px(0.), px(-600.)));
        window.within("dialog").scroll("connection-form", down, cx);
        window.render_frame(cx);

        assert!(window.within("dialog").try_find("field-ssh-host").is_some());
        assert_eq!(
            window.within("dialog").find("field-ssh-port").value(),
            Some("22")
        );
        assert!(window.within("dialog").try_find("field-ssh-user").is_some());
        assert!(
            window
                .within("dialog")
                .try_find("field-ssh-password")
                .is_some()
        );
        assert!(
            window
                .within("dialog")
                .try_find("ssh-auth-password")
                .is_some()
        );
        assert!(window.within("dialog").try_find("ssh-auth-key").is_some());
        assert!(window.within("dialog").try_find("ssh-auth-agent").is_some());
        assert!(
            window
                .within("dialog")
                .try_find("field-ssh-key-path")
                .is_none()
        );
        assert!(
            window
                .within("dialog")
                .try_find("field-ssh-passphrase")
                .is_none()
        );

        window.within("dialog").click("ssh-auth-key", cx);
        window.render_frame(cx);
        assert!(
            window
                .within("dialog")
                .try_find("field-ssh-key-path")
                .is_some()
        );
        assert!(
            window
                .within("dialog")
                .try_find("field-ssh-passphrase")
                .is_some()
        );
        assert!(
            window
                .within("dialog")
                .try_find("field-ssh-password")
                .is_none()
        );

        window.within("dialog").click("ssh-auth-agent", cx);
        window.render_frame(cx);
        assert!(
            window
                .within("dialog")
                .try_find("field-ssh-password")
                .is_none()
        );
        assert!(
            window
                .within("dialog")
                .try_find("field-ssh-key-path")
                .is_none()
        );
        assert!(
            window
                .within("dialog")
                .try_find("field-ssh-passphrase")
                .is_none()
        );

        window.within("dialog").click("test", cx);
        window.render_frame(cx);
        assert_eq!(dialog_label(window, "field-error"), "SSH host is required");
        assert_eq!(dialog_label(window, "footer-status"), "");
    })
    .unwrap();
}

/// 0.1.0 feedback: "Name is required" showed beside the buttons, far from
/// the empty field.
#[gpui_kit::test]
async fn a_field_problem_shows_under_the_field_and_moves_the_focus_there(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;
    open_new_connection_dialog(cx, window).await;

    let in_view = |window: &mut Window, id: &'static str| {
        let dialog = window.within("dialog");
        let form = dialog.find("connection-form").bounds();
        let field = dialog.find(id).bounds();
        field.top() >= form.top() && field.bottom() <= form.bottom()
    };
    cx.update_window(window, |_, window, cx| {
        // Scroll the name out of view, then save with it empty.
        window.within("dialog").click("ssh-switch", cx);
        window.render_frame(cx);
        let down = ScrollDelta::Pixels(point(px(0.), px(-600.)));
        window.within("dialog").scroll("connection-form", down, cx);
        window.render_frame(cx);
        assert!(
            !in_view(window, "field-name"),
            "the test needs a scrolled form"
        );
        window.within("dialog").click("save", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, cx| {
        window.render_frame(cx);
        in_view(window, "field-name")
    });
    cx.update_window(window, |_, window, cx| {
        assert_eq!(
            dialog_label(window, "field-error"),
            "Connection name is required"
        );
        assert_eq!(dialog_label(window, "footer-status"), "");

        // The focus is in the name: typing fills it and clears the problem.
        window.within("dialog").input("shop", cx);
        window.render_frame(cx);
        assert_eq!(
            window.within("dialog").find("field-name").value(),
            Some("shop")
        );
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, cx| {
        window.render_frame(cx);
        dialog_label(window, "field-error").is_empty()
    });
    cx.update_window(window, |_, window, cx| {
        // The next problem is the SSH host, further down.
        window.within("dialog").click("save", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, cx| {
        window.render_frame(cx);
        in_view(window, "field-ssh-host")
    });
    cx.update_window(window, |_, window, cx| {
        assert_eq!(dialog_label(window, "field-error"), "SSH host is required");
        window.within("dialog").input("bastion", cx);
        window.render_frame(cx);
        assert_eq!(
            window.within("dialog").find("field-ssh-host").value(),
            Some("bastion")
        );
    })
    .unwrap();
}

#[gpui_kit::test]
async fn deleting_a_connection_asks_first_and_removes_its_password(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;
    let id = ConnectionId::new("c-delete-me");
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections.save(
                Connection {
                    id: id.clone(),
                    name: "scratch".into(),
                    color: ColorPreset::Teal,
                    icon: "database".into(),
                    production: false,
                    config: ConnectionConfig::Postgres(SqlConfig {
                        host: "127.0.0.1".into(),
                        port: 15432,
                        user: "krust".into(),
                        database: None,
                        tls: TlsMode::Prefer,
                        ca_file: None,
                        ssh: None,
                        shown_schemas: None,
                    }),
                },
                PasswordChange::Set(Secret::new("scratch-password")),
                PasswordChange::Keep,
                cx,
            )
        })
    })
    .unwrap();
    let account = format!("{}:password", id.as_str());
    assert!(fixture.secrets.get(&account).unwrap().is_some());

    // A click on the rail item connects; the wrong password fails later,
    // which this test does not wait for.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("connect").is_some(),
            "not connected at startup"
        );
        window.click("rail:c-delete-me", cx);
    })
    .unwrap();
    cx.update(|cx| {
        assert!(fixture.state.sessions.read(cx).state(&id).is_some());
    });

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("edit-connection", cx);
    })
    .unwrap();
    cx.wait_for(window, WAIT, |window, _| {
        window.try_find("dialog").is_some()
    })
    .await;
    cx.update_window(window, |_, window, cx| {
        window.within("dialog").click("delete", cx);
        window.render_frame(cx);
        // Nothing is gone until the delete is confirmed.
        assert!(window.within("dialog").try_find("delete-confirm").is_some());
        window.within("dialog").click("delete-keep", cx);
        window.render_frame(cx);
        assert!(window.within("dialog").try_find("delete-confirm").is_none());
        window.within("dialog").click("delete", cx);
        window.within("dialog").click("delete-confirm", cx);
    })
    .unwrap();
    cx.wait_for(window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    })
    .await;

    assert!(cx.update(|cx| fixture.state.connections.read(cx).list().is_empty()));
    assert!(
        ConnectionStore::open(dir.path(), fixture.secrets.clone())
            .unwrap()
            .list()
            .is_empty()
    );
    assert_eq!(fixture.secrets.get(&account).unwrap(), None);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("welcome-add").visible());
    })
    .unwrap();
}

#[gpui_kit::test]
fn an_unreadable_connections_file_is_reported_and_left_alone(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE_NAME);
    fs::write(&path, "{ not json").unwrap();
    let fixture = common::open(cx, dir.path());

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        let error = label(window, "store-error");
        assert!(
            error.contains(&path.display().to_string()),
            "the error names the file: {error}"
        );
    })
    .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "{ not json");
}

#[gpui_kit::test]
fn a_production_connection_carries_a_red_tag_beside_its_name(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections.save(
                Connection {
                    id: ConnectionId::new("c-shop"),
                    name: "shop".into(),
                    color: ColorPreset::Red,
                    icon: "database".into(),
                    production: true,
                    config: ConnectionConfig::Postgres(SqlConfig {
                        host: "db.example.com".into(),
                        port: 5432,
                        user: "shop".into(),
                        database: None,
                        tls: TlsMode::Require,
                        ca_file: None,
                        ssh: None,
                        shown_schemas: None,
                    }),
                },
                PasswordChange::Clear,
                PasswordChange::Keep,
                cx,
            )
        })
    })
    .unwrap();

    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        window.draw(cx).clear(cx);
        let tags = texts(window)
            .iter()
            .filter(|text| text.visible() && text.text() == "Production")
            .count();
        assert_eq!(tags, 2, "the sidebar header and the status bar tag it");
    })
    .unwrap();
}
