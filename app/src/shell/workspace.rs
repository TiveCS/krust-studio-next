//! `P12`: each connection's open tabs, saved with
//! [`krust_core::workspace`] and reopened when the connection opens again,
//! after a disconnect or a restart.
//!
//! [`Shell::save_workspace`] is the one place that writes a workspace.
//! Opening and closing a tab save at once and SQL edits after a pause. A
//! disconnect and closing the window save what is open before the tabs go,
//! so they do not count as the user closing tabs.

use std::{collections::BTreeSet, time::Duration};

use gpui_kit::{App, Context, Window};
use krust_core::{
    model::ConnectionId,
    sql::TableRef,
    workspace::{SavedTab, Workspace},
};

use super::{
    Shell,
    tabs::{Tab, TabBody, TabTarget},
};
use crate::{s3::Place, settings::config_folder};

/// How long SQL edits wait for a pause in typing before they are saved.
const SAVE_DELAY: Duration = Duration::from_secs(1);

impl Shell {
    /// The workspace of connection `id`, from its open tabs.
    fn workspace_of(&self, id: &ConnectionId, cx: &App) -> Workspace {
        // A New table tab is not kept: its table does not exist yet.
        let tabs: Vec<(&Tab, SavedTab)> = self
            .tabs
            .iter()
            .filter(|tab| tab.target.connection() == id)
            .filter_map(|tab| Some((tab, saved_tab(tab, cx)?)))
            .collect();
        let active = self
            .last_active
            .get(id)
            .and_then(|target| tabs.iter().position(|(tab, _)| &tab.target == target));
        Workspace {
            tabs: tabs.into_iter().map(|(_, saved)| saved).collect(),
            active,
        }
    }

    /// Writes the workspace of connection `id` from its open tabs, or
    /// removes it once the connection is deleted, and drops a save that
    /// waits. A failed write keeps the last file; the tabs stay open.
    pub(super) fn save_workspace(&mut self, id: &ConnectionId, cx: &App) {
        self.pending_saves.remove(id);
        let connections = self.state.connections.read(cx);
        let Some(dir) = config_folder(connections) else {
            return;
        };
        let _ = if connections.get(id).is_some() {
            self.workspace_of(id, cx).save(&dir, id)
        } else {
            Workspace::delete(&dir, id)
        };
    }

    /// Saves the workspace of connection `id` once SQL edits pause for
    /// [`SAVE_DELAY`]. Each edit starts the wait again.
    pub(super) fn save_workspace_soon(&mut self, id: &ConnectionId, cx: &mut Context<Self>) {
        let connection = id.clone();
        let save = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update(cx, |this, cx| this.save_workspace(&connection, cx))
                .ok();
        });
        self.pending_saves.insert(id.clone(), save);
    }

    /// Saves the workspace of every connection with open tabs, as the
    /// window closes.
    pub(super) fn save_all_workspaces(&mut self, cx: &App) {
        let ids: BTreeSet<ConnectionId> = self
            .tabs
            .iter()
            .map(|tab| tab.target.connection().clone())
            .collect();
        for id in &ids {
            self.save_workspace(id, cx);
        }
    }

    /// Reopens the tabs connection `id` had open last time, in order, with
    /// their SQL and the same tab active, unless it has tabs open already.
    pub(super) fn restore_workspace(
        &mut self,
        id: &ConnectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.iter().any(|tab| tab.target.connection() == id) {
            return;
        }
        let Some(dir) = config_folder(self.state.connections.read(cx)) else {
            return;
        };
        let workspace = Workspace::load(&dir, id);
        let sessions = self.state.sessions.read(cx);
        let kind = if sessions.sql(id).is_some() {
            Kind::Sql
        } else if sessions.redis(id).is_some() {
            Kind::Redis
        } else {
            Kind::S3
        };
        let mut shown_any = false;
        let mut active = None;
        for (index, saved) in workspace.tabs.into_iter().enumerate() {
            let Some((target, sql)) = restored_tab(id, saved, kind) else {
                continue;
            };
            if let TabTarget::Query { number, .. } = target {
                let last = self.last_query_number.entry(id.clone()).or_insert(0);
                *last = (*last).max(number);
            }
            let Some(shown) = self.show_tab(target, window, cx) else {
                continue;
            };
            shown_any = true;
            if let (Some(sql), TabBody::Query(editor)) = (sql, &self.tabs[shown].body) {
                let input = editor.read(cx).editor().clone();
                input.update(cx, |input, cx| input.set_value(sql, window, cx));
            }
            if workspace.active == Some(index) {
                active = Some(shown);
            }
        }
        if !shown_any {
            return;
        }
        if let Some(index) = active {
            self.focus_tab(index);
        }
        // Each query tab took the focus as it opened, so the keyboard may
        // sit in one that is now hidden, out of reach of the shortcuts.
        window.focus(&self.focus_handle, cx);
        self.focus_shown(window, cx);
    }
}

fn saved_tab(tab: &Tab, cx: &App) -> Option<SavedTab> {
    Some(match &tab.target {
        TabTarget::Table { table, .. } => SavedTab::Table {
            schema: table.schema.clone(),
            name: table.name.clone(),
        },
        TabTarget::Query { number, .. } => SavedTab::Query {
            number: *number,
            sql: match &tab.body {
                TabBody::Query(editor) => editor.read(cx).editor().read(cx).text().to_string(),
                TabBody::Table(_)
                | TabBody::RedisKey(_)
                | TabBody::RedisConsole(_)
                | TabBody::S3Folder(_) => String::new(),
            },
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

/// The store family of a session, which decides the tabs it can show.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Sql,
    Redis,
    S3,
}

/// The tab that `saved` reopens on connection `id`, and the SQL a query tab
/// starts with. `None` for a tab its session cannot show: a SQL tab on a
/// Redis connection, or the other way round.
fn restored_tab(
    id: &ConnectionId,
    saved: SavedTab,
    kind: Kind,
) -> Option<(TabTarget, Option<String>)> {
    let connection = id.clone();
    match saved {
        SavedTab::Table { schema, name } if kind == Kind::Sql => Some((
            TabTarget::Table {
                connection,
                table: TableRef::new(schema, name),
            },
            None,
        )),
        SavedTab::Query { number, sql } if kind == Kind::Sql => {
            Some((TabTarget::Query { connection, number }, Some(sql)))
        }
        SavedTab::RedisKey { database, key } if kind == Kind::Redis => Some((
            TabTarget::RedisKey {
                connection,
                database,
                key,
            },
            None,
        )),
        SavedTab::RedisConsole if kind == Kind::Redis => {
            Some((TabTarget::RedisConsole { connection }, None))
        }
        SavedTab::S3Folder { bucket, prefix } if kind == Kind::S3 => Some((
            TabTarget::S3Folder {
                connection,
                place: Place { bucket, prefix },
            },
            None,
        )),
        SavedTab::Table { .. }
        | SavedTab::Query { .. }
        | SavedTab::RedisKey { .. }
        | SavedTab::RedisConsole
        | SavedTab::S3Folder { .. } => None,
    }
}
