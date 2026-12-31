//! `P12` and `P3c`: each window's tabs and panes, saved with
//! [`krust_core::workspace`]. They are back in place, off screen, as the
//! window opens, and each tab opens when its connection does, after a
//! disconnect or a restart.
//!
//! [`Shell::save_tabs`] and [`Shell::save_layout`] are the only places that
//! write them. Opening, closing and moving a tab save at once, SQL edits and
//! a dragged divider after a pause. A disconnect and closing krust keep the
//! tabs, so they do not count as the user closing tabs. A tab that moved to
//! another window stays in this window's file until that one has saved it.

use std::{collections::BTreeSet, path::PathBuf, time::Duration};

use gpui_kit::{App, Context, Window};
use krust_core::{
    layout::TabAt,
    model::ConnectionId,
    sql::TableRef,
    workspace::{MAIN_WINDOW, SavedPlace, SavedTab, WindowState, Workspace, restore, window_dir},
};

use super::{
    Shell,
    tabs::{Content, Tab, TabBody, TabTarget},
    windows::forget_files,
};
use crate::{s3::Place, settings::config_folder};

/// How long SQL edits and a divider wait for a pause before they are saved.
const SAVE_DELAY: Duration = Duration::from_secs(1);

impl Shell {
    /// The folder this window saves in.
    fn folder(&self, cx: &App) -> Option<PathBuf> {
        let dir = config_folder(self.state.connections.read(cx))?;
        Some(window_dir(&dir, self.number))
    }

    /// The tabs of connection `id`, open or waiting.
    fn workspace_of(&self, id: &ConnectionId, cx: &App) -> Workspace {
        // A New table tab is not kept: its table does not exist yet.
        let tabs: Vec<(u64, SavedTab)> = self
            .layout
            .tabs()
            .filter(|tab| tab.target.connection() == id)
            .filter_map(|tab| Some((tab.shown, saved_tab(&tab.target, tab.sql(cx))?)))
            .collect();
        let windows = self.state.windows.read(cx);
        let active = (0..tabs.len())
            .filter(|index| tabs[*index].0 > 0)
            .max_by_key(|index| tabs[*index].0);
        Workspace {
            tabs: tabs
                .into_iter()
                .map(|(_, saved)| saved)
                .chain(windows.kept_by(self.number, id).cloned())
                .collect(),
            active,
        }
    }

    /// Writes the tabs of connection `id` and where they sit.
    pub(super) fn save_workspace(&mut self, id: &ConnectionId, cx: &mut Context<Self>) {
        self.save_workspaces(std::slice::from_ref(id), cx);
    }

    pub(super) fn save_workspaces(&mut self, ids: &[ConnectionId], cx: &mut Context<Self>) {
        for id in ids {
            self.save_tabs(id, cx);
        }
        self.save_layout(cx);
    }

    /// Writes the tabs of connection `id`, or removes them once the
    /// connection is deleted, and drops a save that waits. A failed write
    /// keeps the last file; the tabs stay open.
    fn save_tabs(&mut self, id: &ConnectionId, cx: &mut Context<Self>) {
        self.pending_saves.remove(id);
        let Some(dir) = self.folder(cx) else {
            return;
        };
        let saved = if self.state.connections.read(cx).get(id).is_some() {
            self.workspace_of(id, cx).save(&dir, id)
        } else {
            Workspace::delete(&dir, id)
        };
        if saved.is_err() {
            return;
        }
        let number = self.number;
        let left = self
            .state
            .windows
            .update(cx, |windows, _| windows.note_saved(number, id));
        for from in left {
            let open = self.others(cx).into_iter().find(|w| w.number == from);
            match open {
                Some(window) => {
                    let id = id.clone();
                    window.update_later(cx, move |shell, _, cx| shell.save_workspace(&id, cx));
                }
                None => forget_files(&self.state, from, cx),
            }
        }
    }

    /// Writes where the tabs sit.
    pub(super) fn save_layout(&mut self, cx: &App) {
        self.pending_layout_save = None;
        let Some(dir) = self.folder(cx) else {
            return;
        };
        let state = WindowState {
            layout: self.layout.filter_map(|tab| {
                Some(SavedPlace {
                    connection: tab.target.connection().clone(),
                    tab: saved_tab(&tab.target, String::new())?,
                })
            }),
            bounds: self.bounds,
        };
        let _ = state.save(&dir);
    }

    /// Saves the tabs of connection `id` once SQL edits pause for
    /// [`SAVE_DELAY`]. Each edit starts the wait again.
    pub(super) fn save_tabs_soon(&mut self, id: &ConnectionId, cx: &mut Context<Self>) {
        let connection = id.clone();
        let save = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update(cx, |this, cx| this.save_tabs(&connection, cx))
                .ok();
        });
        self.pending_saves.insert(id.clone(), save);
    }

    /// Saves the layout once a drag of a divider or of the window pauses.
    pub(super) fn save_layout_soon(&mut self, cx: &mut Context<Self>) {
        if self.layout.tabs().next().is_none() {
            return;
        }
        self.pending_layout_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update(cx, |this, cx| this.save_layout(cx)).ok();
        }));
    }

    /// Saves every tab, open or waiting, as the window closes.
    pub(super) fn save_all(&mut self, cx: &mut Context<Self>) {
        let ids: BTreeSet<ConnectionId> = self
            .layout
            .tabs()
            .map(|tab| tab.target.connection().clone())
            .collect();
        if !ids.is_empty() {
            self.save_workspaces(&Vec::from_iter(ids), cx);
        }
    }

    /// Puts the saved tabs back in their panes, to wait for their
    /// connections.
    pub(super) fn load_layout(&mut self, cx: &mut Context<Self>) {
        let connections = self.state.connections.read(cx);
        let ids: Vec<ConnectionId> = connections.list().iter().map(|c| c.id.clone()).collect();
        self.active = ids.first().cloned();
        let Some(dir) = self.folder(cx) else {
            return;
        };
        let state = WindowState::load(&dir).unwrap_or_default();
        let workspaces = ids
            .into_iter()
            .map(|id| {
                let workspace = Workspace::load(&dir, &id);
                (id, workspace)
            })
            .collect();
        let restored = restore(state.layout, workspaces);
        self.state.windows.update(cx, |windows, _| {
            for tab in restored.tabs() {
                if let SavedTab::Query { number, .. } = &tab.tab {
                    windows.saw_query(&tab.connection, *number);
                }
            }
        });
        let mut last_shown = 0;
        self.layout = restored.filter_map(|tab| {
            let (mut target, sql) = target_of(&tab.connection, &tab.tab);
            if self.holds(&target, cx) {
                // Two windows saved the same tab, as krust ended while it
                // moved. A query tab may hold other SQL, so it stays, under
                // a number of its own.
                let TabTarget::Query { connection, number } = &mut target else {
                    return None;
                };
                *number = self
                    .state
                    .windows
                    .update(cx, |windows, _| windows.next_query(connection));
            }
            last_shown += u64::from(tab.last_shown);
            Some(Tab {
                target,
                content: Content::Waiting { sql },
                shown: if tab.last_shown { last_shown } else { 0 },
            })
        });
        self.shown = last_shown;
        // Another window opens on the connection of the tab it showed.
        if self.number != MAIN_WINDOW
            && let Some(tab) = self.layout.focused_tab()
        {
            self.active = Some(tab.target.connection().clone());
        }
    }

    /// Whether another window has a tab for `target`, open or waiting.
    fn holds(&self, target: &TabTarget, cx: &App) -> bool {
        self.others(cx).iter().any(|window| {
            window
                .shell()
                .is_some_and(|shell| shell.read(cx).position(target).is_some())
        })
    }

    /// Opens the tabs that wait for connection `id`, whose session is open
    /// now. When the sidebar shows this connection, the tab it showed last
    /// is active again. A tab on screen gives way only if this window asked
    /// to connect: the user may be typing in it. A dialog (`in_dialog`) keeps
    /// the keyboard.
    pub(super) fn wake_tabs(
        &mut self,
        id: &ConnectionId,
        in_dialog: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let waits = |tab: &Tab| {
            tab.target.connection() == id && matches!(tab.content, Content::Waiting { .. })
        };
        let on_screen = self.layout.active();
        if let Some(at) = on_screen {
            // The focused pane and tab may be ones that waited until now.
            self.layout.activate(at);
        }
        // A query tab takes the keyboard as it opens.
        let focused = window.focused(cx);
        let mut woken = false;
        while let Some(at) = self.layout.position(waits) {
            woken |= self.wake_tab(at, window, cx);
        }
        window.focus(focused.as_ref().unwrap_or(&self.focus_handle), cx);
        let asked = self.state.windows.read(cx).connects(id) == Some(self.number);
        let stays = on_screen.is_some() && (in_dialog || !asked);
        if !woken || stays || self.active.as_ref() != Some(id) {
            return;
        }
        let last = self
            .open_tabs()
            .filter(|(tab, _)| tab.target.connection() == id)
            .max_by_key(|(tab, _)| tab.shown)
            .map(|(tab, _)| tab.target.clone());
        if let Some(at) = last.and_then(|target| self.position(&target)) {
            self.focus_tab(at);
            if !in_dialog {
                self.park_keyboard(window, cx);
            }
        }
    }

    /// Opens the waiting tab at `at`, or drops one that its session cannot
    /// show: a SQL tab on a Redis connection, or the other way round.
    fn wake_tab(&mut self, at: TabAt, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(tab) = self.layout.get(at) else {
            return false;
        };
        let (target, sql) = (tab.target.clone(), tab.sql(cx));
        let content = self
            .can_show(&target, cx)
            .then(|| self.open_content(&target, window, cx))
            .flatten();
        let Some(content) = content else {
            self.layout.remove(at);
            return false;
        };
        if let Content::Open {
            body: TabBody::Query(editor),
            ..
        } = &content
        {
            let input = editor.read(cx).editor().clone();
            input.update(cx, |input, cx| input.set_value(sql, window, cx));
        }
        if let Some(tab) = self.layout.get_mut(at) {
            tab.content = content;
        }
        true
    }

    fn can_show(&self, target: &TabTarget, cx: &App) -> bool {
        let sessions = self.state.sessions.read(cx);
        let id = target.connection();
        match target {
            TabTarget::Table { .. } | TabTarget::Query { .. } | TabTarget::NewTable { .. } => {
                sessions.sql(id).is_some()
            }
            TabTarget::RedisKey { .. } | TabTarget::RedisConsole { .. } => {
                sessions.redis(id).is_some()
            }
            TabTarget::S3Folder { .. } => sessions.s3(id).is_some(),
        }
    }
}

pub(super) fn saved_tab(target: &TabTarget, sql: String) -> Option<SavedTab> {
    Some(match target {
        TabTarget::Table { table, .. } => SavedTab::Table {
            schema: table.schema.clone(),
            name: table.name.clone(),
        },
        TabTarget::Query { number, .. } => SavedTab::Query {
            number: *number,
            sql,
        },
        TabTarget::RedisKey { database, key, .. } => SavedTab::RedisKey {
            database: *database,
            key: key.clone(),
        },
        TabTarget::RedisConsole { .. } => SavedTab::RedisConsole,
        TabTarget::S3Folder { place, .. } => SavedTab::S3Folder {
            bucket: place.bucket.clone(),
            prefix: place.prefix.clone(),
        },
        TabTarget::NewTable { .. } => return None,
    })
}

/// The tab that `saved` reopens on connection `id`, and the SQL a query tab
/// starts with.
fn target_of(id: &ConnectionId, saved: &SavedTab) -> (TabTarget, String) {
    let connection = id.clone();
    let target = match saved.clone() {
        SavedTab::Table { schema, name } => TabTarget::Table {
            connection,
            table: TableRef::new(schema, name),
        },
        SavedTab::Query { number, sql } => return (TabTarget::Query { connection, number }, sql),
        SavedTab::RedisKey { database, key } => TabTarget::RedisKey {
            connection,
            database,
            key,
        },
        SavedTab::RedisConsole => TabTarget::RedisConsole { connection },
        SavedTab::S3Folder { bucket, prefix } => TabTarget::S3Folder {
            connection,
            place: Place { bucket, prefix },
        },
    };
    (target, String::new())
}
