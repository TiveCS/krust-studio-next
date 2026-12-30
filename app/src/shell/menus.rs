//! The shell's right-click menus: a tab's actions (`F4b`, `P3c`) and a
//! connection's (`F4b`). Each item acts through the [`Shell`], so a menu item and
//! the matching button run the same code, and destructive items ask first.

use gpui_kit::{
    Context, WeakEntity, Window,
    component::menu::{PopupMenu, PopupMenuItem},
    prelude::FluentBuilder as _,
    px,
};
use krust_core::{
    layout::Side,
    model::{ConnectionConfig, ConnectionId},
};

use super::{CloseTab, Closing, ReopenClosedTab, Shell, SplitRight, tabs::TabTarget};
use crate::{sessions::SessionState, theme::lucide};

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

/// The menu of the tab that shows `target`. The close items act on the tab's
/// pane.
pub(super) fn tab_menu(
    menu: PopupMenu,
    shell: WeakEntity<Shell>,
    target: TabTarget,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(state) = shell.upgrade() else {
        return menu;
    };
    let state = state.read(cx);
    let Some(at) = state.open_position(&target) else {
        return menu;
    };
    let Some(pane) = state.layout.pane(at.pane) else {
        return menu;
    };
    let can_split = state.layout.can_split(at.pane);
    let sessions = state.state.sessions.read(cx);
    let has_closed = state
        .state
        .windows
        .read(cx)
        .has_closed(|id| sessions.connected(id).is_some());
    let pinned = pane.is_pinned(at.index);
    // Each open tab of the pane, with its index.
    let open: Vec<(usize, TabTarget)> = pane
        .tabs()
        .iter()
        .enumerate()
        .filter(|(_, tab)| tab.body().is_some())
        .map(|(index, tab)| (index, tab.target.clone()))
        .collect();
    let picked = |pick: &dyn Fn(usize) -> bool| -> Vec<TabTarget> {
        open.iter()
            .filter(|(index, _)| pick(*index))
            .map(|(_, target)| target.clone())
            .collect()
    };
    let others = picked(&|index| index != at.index && !pane.is_pinned(index));
    let right = picked(&|index| index > at.index && !pane.is_pinned(index));
    let all = picked(&|_| true);

    let split = |label, icon, side| {
        shell_item(&shell, label, move |shell, window, cx| {
            shell.split_tab(at, side, window, cx)
        })
        .icon(lucide(icon))
        .disabled(!can_split)
    };
    let close = |label, tabs: Vec<TabTarget>| {
        let disabled = tabs.is_empty();
        shell_item(&shell, label, move |shell, window, cx| {
            shell.close(Closing::Tabs(tabs.clone()), window, cx)
        })
        .disabled(disabled)
    };
    let (moved, pin) = (target.clone(), target.clone());
    menu.min_w(px(248.))
        .item(split("Split right", "columns-2", Side::Right).action(Box::new(SplitRight)))
        .item(split("Split down", "rows-2", Side::Down))
        .item(
            shell_item(&shell, "Move to new window", move |shell, window, cx| {
                shell.move_to_new_window(&moved, window, cx)
            })
            .icon(lucide("app-window")),
        )
        .separator()
        .item(
            shell_item(
                &shell,
                if pinned { "Unpin tab" } else { "Pin tab" },
                move |shell, _, cx| shell.set_pinned(&pin, !pinned, cx),
            )
            .icon(lucide(if pinned { "pin-off" } else { "pin" })),
        )
        .separator()
        .item(
            close("Close", vec![target])
                .icon(lucide("x"))
                .action(Box::new(CloseTab)),
        )
        .item(close("Close others", others))
        .item(close("Close tabs to the right", right))
        .item(close("Close all", all))
        .separator()
        .item(
            shell_item(&shell, "Reopen closed tab", |shell, window, cx| {
                shell.reopen_closed_tab(window, cx)
            })
            .action(Box::new(ReopenClosedTab))
            .disabled(!has_closed),
        )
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
