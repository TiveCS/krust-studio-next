use crate::common;

use std::{fs, time::Duration};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ScrollDelta, TestAppContext, Window, point, px,
    test::{TestAppContextExt as _, TestWindowExt as _},
};
use krust_core::{
    connections::{ConnectionStore, FILE_NAME, PasswordChange, SecretStore as _},
    model::{
        ColorPreset, Connection, ConnectionConfig, ConnectionId, Secret, SqlConfig, SshAuth,
        SshTunnel, TlsMode,
    },
};

const WAIT: Duration = Duration::from_secs(2);

fn fill(window: &mut Window, field: &'static str, text: &str, cx: &mut App) {
    let mut dialog = window.within("dialog");
    dialog.click(field, cx);
    dialog.press("ctrl-a", cx);
    dialog.input(text, cx);
}

fn dialog_label(window: &mut Window, id: &'static str) -> String {
    window
        .within("dialog")
        .try_find(id)
        .and_then(|element| element.label().map(str::to_owned))
        .unwrap_or_default()
}

fn scroll_form_down(window: &mut Window, cx: &mut App) {
    let down = ScrollDelta::Pixels(point(px(0.), px(-600.)));
    window.within("dialog").scroll("connection-form", down, cx);
    window.render_frame(cx);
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
async fn an_ssh_connection_saves_its_tunnel_and_keeps_the_ssh_secret_out_of_the_file(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;
    open_new_connection_dialog(cx, window).await;

    cx.update_window(window, |_, window, cx| {
        fill(window, "field-name", "private-pg", cx);
        fill(window, "field-host", "pg_private", cx);
        fill(window, "field-port", "5432", cx);
        fill(window, "field-database", "krust", cx);
        fill(window, "field-user", "krust", cx);
        fill(window, "field-password", "db-secret-value", cx);
        window.within("dialog").click("ssh-switch", cx);
        window.render_frame(cx);
        scroll_form_down(window, cx);
        fill(window, "field-ssh-host", "bastion.example.com", cx);
        fill(window, "field-ssh-port", "2222", cx);
        fill(window, "field-ssh-user", "ops", cx);
        fill(window, "field-ssh-password", "ssh-secret-value", cx);
        window.within("dialog").click("save", cx);
    })
    .unwrap();
    cx.wait_for(window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    })
    .await;

    let saved = cx.update(|cx| fixture.state.connections.read(cx).list().to_vec());
    assert_eq!(saved.len(), 1);
    let id = saved[0].id.clone();

    let reloaded = ConnectionStore::open(dir.path(), fixture.secrets.clone()).unwrap();
    assert_eq!(
        reloaded.get(&id).unwrap().config.ssh(),
        Some(&SshTunnel {
            host: "bastion.example.com".into(),
            port: 2222,
            user: "ops".into(),
            auth: SshAuth::Password,
        })
    );
    let ssh_account = format!("{}:ssh_secret", id.as_str());
    assert_eq!(
        fixture.secrets.get(&ssh_account).unwrap().unwrap().expose(),
        "ssh-secret-value"
    );
    assert_eq!(
        reloaded.ssh_secret(&id).unwrap().unwrap().expose(),
        "ssh-secret-value"
    );
    let file = fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
    assert!(
        !file.contains("ssh-secret-value") && !file.contains("db-secret-value"),
        "a secret reached {FILE_NAME}: {file}"
    );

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
        window.render_frame(cx);
        scroll_form_down(window, cx);
        assert_eq!(
            window.within("dialog").find("field-ssh-host").value(),
            Some("bastion.example.com")
        );
        assert_eq!(
            window.within("dialog").find("field-ssh-port").value(),
            Some("2222")
        );
        assert_eq!(
            window.within("dialog").find("field-ssh-user").value(),
            Some("ops")
        );
        // The switch heads the SSH card, above the fields scrolled to.
        let up = ScrollDelta::Pixels(point(px(0.), px(600.)));
        window.within("dialog").scroll("connection-form", up, cx);
        window.render_frame(cx);
        window.within("dialog").click("ssh-switch", cx);
        window.render_frame(cx);
        assert!(window.within("dialog").try_find("field-ssh-host").is_none());
        window.within("dialog").click("save", cx);
    })
    .unwrap();
    cx.wait_for(window, WAIT, |window, _| {
        window.try_find("dialog").is_none()
    })
    .await;

    assert_eq!(fixture.secrets.get(&ssh_account).unwrap(), None);
    let reloaded = ConnectionStore::open(dir.path(), fixture.secrets.clone()).unwrap();
    assert_eq!(reloaded.get(&id).unwrap().config.ssh(), None);
}

#[gpui_kit::test]
async fn connect_through_bastion_to_pg_private_and_browse_type_matrix(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;
    open_new_connection_dialog(cx, window).await;

    cx.update_window(window, |_, window, cx| {
        fill(window, "field-name", "private-pg", cx);
        fill(window, "field-host", "pg_private", cx);
        fill(window, "field-port", "5432", cx);
        fill(window, "field-database", "krust", cx);
        fill(window, "field-user", "krust", cx);
        fill(window, "field-password", "krust-dev", cx);
        window.within("dialog").click("ssh-switch", cx);
        window.render_frame(cx);
        scroll_form_down(window, cx);
        fill(window, "field-ssh-host", "127.0.0.1", cx);
        fill(window, "field-ssh-port", "12222", cx);
        fill(window, "field-ssh-user", "krust", cx);
        fill(window, "field-ssh-password", "krust-dev", cx);
        window.within("dialog").click("test", cx);
    })
    .unwrap();

    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window
            .within("dialog")
            .try_find("host-key-prompt")
            .is_some()
    });
    cx.update_window(window, |_, window, cx| {
        let fingerprint = dialog_label(window, "host-key-fingerprint");
        assert!(
            fingerprint.starts_with("SHA256:"),
            "fingerprint: {fingerprint}"
        );
        window.within("dialog").click("host-key-trust", cx);
    })
    .unwrap();

    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        dialog_label(window, "footer-status").starts_with("Connected · PostgreSQL 17")
    });

    cx.update_window(window, |_, window, cx| {
        window.within("dialog").click("save", cx);
    })
    .unwrap();
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find("dialog").is_none() && window.try_find("table:public.type_matrix").is_some()
    });

    cx.update_window(window, |_, window, cx| {
        let status = common::label(window, "status-connection");
        assert!(
            status.starts_with("PostgreSQL 17")
                && status.contains("private-pg")
                && status.contains("via SSH"),
            "status bar: {status}"
        );
        window.click("table:public.type_matrix", cx);
    })
    .unwrap();
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        common::label(window, "row-count") == "3 rows"
            && common::cell(window, 0, 1).as_deref() == Some("1")
    });
}

#[gpui_kit::test]
fn shell_prompts_for_unknown_host_key_and_rejects_a_changed_key(cx: &mut TestAppContext) {
    if !common::live() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = common::open(cx, dir.path());
    let window = fixture.window;
    cx.update(|cx| {
        fixture.state.connections.update(cx, |connections, cx| {
            connections.save(
                Connection {
                    id: ConnectionId::new("c-private-pg"),
                    name: "private-pg".into(),
                    color: ColorPreset::Blue,
                    icon: "database".into(),
                    production: false,
                    config: ConnectionConfig::Postgres(SqlConfig {
                        host: "pg_private".into(),
                        port: 5432,
                        user: "krust".into(),
                        database: Some("krust".into()),
                        tls: TlsMode::Prefer,
                        ca_file: None,
                        ssh: Some(SshTunnel {
                            host: "127.0.0.1".into(),
                            port: 12222,
                            user: "krust".into(),
                            auth: SshAuth::Password,
                        }),
                        shown_schemas: None,
                    }),
                },
                PasswordChange::Set(Secret::new("krust-dev")),
                PasswordChange::Set(Secret::new("krust-dev")),
                cx,
            )
        })
    })
    .unwrap();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("rail:c-private-pg", cx);
    })
    .unwrap();
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find("host-key-dialog").is_some()
    });
    cx.update_window(window, |_, window, cx| {
        let fingerprint = common::label(window, "host-key-fingerprint");
        assert!(
            fingerprint.starts_with("SHA256:"),
            "fingerprint: {fingerprint}"
        );
        window.click("host-key-trust", cx);
    })
    .unwrap();

    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        window.try_find("host-key-dialog").is_none()
            && window.try_find("table:public.type_matrix").is_some()
    });

    cx.update_window(window, |_, window, cx| {
        window.click("disconnect", cx);
    })
    .unwrap();
    common::settle(cx, window, WAIT, |window, _| {
        window.try_find("connect").is_some()
    });

    fs::write(
        fixture.known_hosts.path(),
        "[127.0.0.1]:12222 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILIG2T/B0l0gaqj3puu510tu9N1OkQ4znY3LYuEm5zCF\n",
    )
    .unwrap();

    cx.update_window(window, |_, window, cx| {
        window.click("connect", cx);
    })
    .unwrap();
    common::settle(cx, window, common::LIVE_WAIT, |window, _| {
        common::label(window, "connect-error").contains("SSH host key changed")
    });
    cx.update_window(window, |_, window, _| {
        assert!(
            window.try_find("host-key-dialog").is_none(),
            "a changed host key must never offer a trust prompt"
        );
    })
    .unwrap();
}
