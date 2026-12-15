//! The shell's right-click menus: a tab's close items and a connection's
//! actions (`F4b`). Each item acts through the [`Shell`], so a menu item and
//! the matching button run the same code, and destructive items ask first.

use gpui_kit::{
    Context, WeakEntity, Window,
    component::menu::{PopupMenu, PopupMenuItem},
    prelude::FluentBuilder as _,
};
use krust_core::model::{ConnectionConfig, ConnectionId};

use super::{Closing, Shell, tabs::TabTarget};
use crate::sessions::SessionState;

/// An item that runs `run` on the shell, if it is still open.
fn shell_item(
    shell: &WeakEntity<Shell>,
    label: &'static str,
    run: impl Fn(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
) -> PopupMenuItem {
    let shell = shell.clone();
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        shell.update(cx, |shell, cx| run(shell, window, cx)).ok();
    })
}

/// The menu of the tab that shows `target`.
pub(super) fn tab_menu(
    menu: PopupMenu,
    shell: WeakEntity<Shell>,
    target: TabTarget,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(state) = shell.upgrade() else {
        return menu;
    };
    let targets: Vec<TabTarget> = state
        .read(cx)
        .tabs
        .iter()
        .map(|tab| tab.target.clone())
        .collect();
    let Some(index) = targets.iter().position(|tab| tab == &target) else {
        return menu;
    };
    let others: Vec<TabTarget> = targets
        .iter()
        .filter(|tab| **tab != target)
        .cloned()
        .collect();
    let right: Vec<TabTarget> = targets[index + 1..].to_vec();
    let close = |label, tabs: Vec<TabTarget>| {
        let disabled = tabs.is_empty();
        shell_item(&shell, label, move |shell, window, cx| {
            shell.close(Closing::Tabs(tabs.clone()), window, cx)
        })
        .disabled(disabled)
    };
    menu.item(close("Close", vec![target.clone()]))
        .item(close("Close others", others))
        .item(close("Close tabs to the right", right))
        .separator()
        .item(close("Close all", targets))
}

/// The menu of connection `id`, in the rail and on the sidebar header.
pub(super) fn connection_menu(
    menu: PopupMenu,
    shell: WeakEntity<Shell>,
    id: ConnectionId,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(state) = shell.upgrade() else {
        return menu;
    };
    let app = &state.read(cx).state;
    let Some(connection) = app.connections.read(cx).get(&id).cloned() else {
        return menu;
    };
    let session = app.sessions.read(cx).state(&id).map(|state| match state {
        SessionState::Open(_) | SessionState::Connecting { .. } | SessionState::TrustHostKey(_) => {
            true
        }
        SessionState::Failed(_) => false,
    });
    let connected = session.unwrap_or(false);
    let sql = matches!(
        connection.config,
        ConnectionConfig::Postgres(_) | ConnectionConfig::MariaDb(_)
    );
    let shown_label = match connection.config {
        ConnectionConfig::Postgres(_) => "Schemas to show…",
        _ => "Databases to show…",
    };

    let menu = if connected {
        let id = id.clone();
        menu.item(shell_item(
            &shell,
            "Disconnect",
            move |shell, window, cx| shell.close(Closing::Connection(id.clone()), window, cx),
        ))
    } else {
        let id = id.clone();
        menu.item(shell_item(&shell, "Connect", move |shell, _, cx| {
            shell.activate(id.clone(), cx)
        }))
    };
    let edit = id.clone();
    let rename = id.clone();
    let duplicate = id.clone();
    let shown = id.clone();
    let delete = id;
    menu.separator()
        .item(shell_item(&shell, "Edit", move |shell, window, cx| {
            shell.open_dialog(Some(edit.clone()), window, cx)
        }))
        .item(shell_item(&shell, "Rename", move |shell, window, cx| {
            shell.open_rename(&rename, window, cx)
        }))
        .item(shell_item(&shell, "Duplicate", move |shell, _, cx| {
            shell.duplicate(&duplicate, cx)
        }))
        .when(sql, |menu| {
            menu.item(shell_item(&shell, shown_label, move |shell, window, cx| {
                shell.open_shown_schemas(&shown, window, cx)
            }))
        })
        .separator()
        .item(shell_item(&shell, "Delete", move |shell, window, cx| {
            shell.confirm_delete(&delete, window, cx)
        }))
}
