//! The main window: a rail with one button per connection, the object tree
//! of the active connection, a tab strip, and a status bar. See "Shell" in
//! the UI spec. Splits and pop-out windows come in `P3c`.

pub(crate) mod discard;
mod menus;
mod rename;
pub mod tabs;
pub mod tree;
mod workspace;

use std::{collections::HashMap, path::PathBuf, time::Duration};

use gpui_kit::component::{
    Disableable as _, Sizable as _, TitleBar, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex, h_resizable,
    label::Label,
    menu::ContextMenuExt as _,
    resizable_panel, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::{
    connections::PasswordChange,
    model::{Connection, ConnectionConfig, ConnectionId},
    sql::{TableKind, TableRef, ddl::SchemaChange},
    ssh::{HostKey, KNOWN_HOSTS_ENV, KnownHosts},
};

use self::{
    discard::Discard,
    rename::RenameDialog,
    tabs::{Tab, TabBody, TabTarget, tab_body},
    tree::{ObjectTree, TreeEvent},
};
use crate::{
    AppState,
    commands::{self, ActiveConnection, ActiveTab, Run, Situation},
    connections::{ConnectionDialog, DialogEvent, host_key, open_connection_dialog},
    palette::{
        EntryConnection, EntryKind, LoadingProgress, PaletteEntry, Pick, QuickOpen, QuickOpenEvent,
        open_quick_open,
    },
    redis::{
        ConsoleEvent, NewKeyDialog, NewKeyEvent, ProdDeleteDialog, ProdDeleteEvent, RedisKeyEvent,
        RedisKeyTree, RedisKeyView, RedisTreeEvent, open_new_key_dialog,
    },
    s3::{Place, S3Browser, S3BrowserEvent, S3Tree, S3TreeEvent},
    sessions::{SessionEvent, SessionState},
    settings::open_settings_dialog,
    sql_editor::{RunMode, SqlEditor, SqlEditorEvent},
    table_browser::{
        TableBrowser, TableTabEvent, View,
        structure::review::{ReviewEvent, ReviewSql, Source, open_review_sql},
    },
    theme::{Palette, connection_color, lucide},
};

actions!(
    shell,
    [
        NewQuery,
        OpenSettings,
        OpenQuickOpen,
        RefreshTab,
        CloseTab,
        NextTab,
        PrevTab,
        ReopenClosedTab,
    ]
);

const CONTEXT: &str = "Shell";
const MAX_CLOSED_TABS: usize = 20;
/// How long a closing window waits for stopped transfers to clean up.
const STOP_WAIT: Duration = Duration::from_millis(1500);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-n", NewQuery, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-n", NewQuery, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-,", OpenSettings, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-,", OpenSettings, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-p", OpenQuickOpen, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-p", OpenQuickOpen, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-k", OpenQuickOpen, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-k", OpenQuickOpen, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-r", RefreshTab, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-r", RefreshTab, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-w", CloseTab, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-w", CloseTab, Some(CONTEXT)),
        KeyBinding::new("ctrl-tab", NextTab, Some(CONTEXT)),
        KeyBinding::new("ctrl-shift-tab", PrevTab, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-t", ReopenClosedTab, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-t", ReopenClosedTab, Some(CONTEXT)),
    ]);
}

#[derive(Clone)]
enum SidebarTree {
    Sql(Entity<ObjectTree>),
    Redis(Entity<RedisKeyTree>),
    S3(Entity<S3Tree>),
}

impl SidebarTree {
    fn view(&self) -> AnyView {
        match self {
            Self::Sql(tree) => tree.clone().into(),
            Self::Redis(tree) => tree.clone().into(),
            Self::S3(tree) => tree.clone().into(),
        }
    }

    fn reload(&self, cx: &mut App) {
        match self {
            Self::Sql(tree) => tree.update(cx, |tree, cx| tree.reload(cx)),
            Self::Redis(tree) => tree.update(cx, |tree, cx| tree.reload(cx)),
            Self::S3(tree) => tree.update(cx, |tree, cx| tree.reload(cx)),
        }
    }
}

struct QuickOpenSession {
    view: Entity<QuickOpen>,
    _subscriptions: Vec<Subscription>,
}

struct ClosedTab {
    target: TabTarget,
    sql: Option<String>,
}

pub struct Shell {
    state: AppState,
    focus_handle: FocusHandle,
    /// The connection whose tree the sidebar shows.
    active: Option<ConnectionId>,
    trees: HashMap<ConnectionId, SidebarTree>,
    tabs: Vec<Tab>,
    active_tab: Option<usize>,
    /// Recently closed tabs, most recent last, for Reopen closed tab.
    closed_tabs: Vec<ClosedTab>,
    /// Scrolls the tab strip so the active tab is in view.
    tab_scroll: ScrollHandle,
    last_query_number: HashMap<ConnectionId, u32>,
    /// The tab each connection showed last, kept in its saved workspace
    /// while another connection's tab is active.
    last_active: HashMap<ConnectionId, TabTarget>,
    /// A workspace save that waits for a pause in SQL edits, per connection.
    /// Replacing or removing one cancels it.
    pending_saves: HashMap<ConnectionId, Task<()>>,
    /// The last connection dialog opened. Holding it keeps the view alive
    /// after it closes, so its Saved or Deleted event still arrives.
    dialog: Option<(Entity<ConnectionDialog>, Subscription)>,
    new_key_dialog: Option<(Entity<NewKeyDialog>, Subscription)>,
    quick_open_dialog: Option<QuickOpenSession>,
    rename_dialog: Option<Entity<RenameDialog>>,
    key_delete_dialog: Option<(Entity<ProdDeleteDialog>, Subscription)>,
    /// The last Review SQL that renames or deletes a table from the tree.
    table_review: Option<(Entity<ReviewSql>, Subscription)>,
    _subscriptions: Vec<Subscription>,
}

/// Something the user closes that may hold edits waiting for Review &
/// apply.
#[derive(Clone)]
enum Closing {
    Tabs(Vec<TabTarget>),
    /// A disconnect closes the connection's tabs.
    Connection(ConnectionId),
    Window,
}

impl Closing {
    fn closes(&self, tab: &TabTarget) -> bool {
        match self {
            Self::Tabs(targets) => targets.contains(tab),
            Self::Connection(id) => tab.connection() == id,
            Self::Window => true,
        }
    }
}

impl Shell {
    pub fn new(state: AppState, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let shell = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            shell
                .update(cx, |shell, cx| {
                    let close = shell.may_close(&Closing::Window, window, cx);
                    if close {
                        shell.save_all_workspaces(cx);
                        shell.cancel_all_tabs(cx);
                    }
                    close
                })
                .unwrap_or(true)
        });
        let focus_handle = cx.focus_handle();
        let subscriptions = vec![
            cx.observe(&state.connections, |this, connections, cx| {
                // Keep the active connection when it still exists.
                let list = connections.read(cx).list();
                if !this
                    .active
                    .as_ref()
                    .is_some_and(|id| list.iter().any(|c| &c.id == id))
                {
                    this.active = list.first().map(|c| c.id.clone());
                }
                cx.notify();
            }),
            cx.observe(&state.sessions, |_, _, cx| cx.notify()),
            cx.subscribe_in(&state.sessions, window, Self::on_session_event),
            cx.observe(&state.update, |_, _, cx| cx.notify()),
            // A click on something that takes no keyboard, such as the tab
            // strip or the sidebar, focuses the shell. The table on screen
            // still draws its selected cell, so its keys must keep working.
            cx.on_focus(&focus_handle, window, |this, window, cx| {
                this.focus_shown_table(window, cx);
            }),
        ];
        window.focus(&focus_handle, cx);
        let active = state
            .connections
            .read(cx)
            .list()
            .first()
            .map(|connection| connection.id.clone());
        Self {
            state,
            focus_handle,
            active,
            trees: HashMap::new(),
            tabs: Vec::new(),
            active_tab: None,
            closed_tabs: Vec::new(),
            tab_scroll: ScrollHandle::new(),
            last_query_number: HashMap::new(),
            last_active: HashMap::new(),
            pending_saves: HashMap::new(),
            dialog: None,
            new_key_dialog: None,
            quick_open_dialog: None,
            rename_dialog: None,
            table_review: None,
            key_delete_dialog: None,
            _subscriptions: subscriptions,
        }
    }

    fn on_session_event(
        &mut self,
        sessions: &Entity<crate::sessions::Sessions>,
        event: &SessionEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SessionEvent::Opened(id) => {
                if let Some(driver) = sessions.read(cx).sql(id) {
                    // Postgres opens `public`. MariaDB opens the connection's
                    // database, which is a schema there.
                    let (open, shown) =
                        match self.state.connections.read(cx).get(id).map(|c| &c.config) {
                            Some(ConnectionConfig::MariaDb(sql)) => {
                                (sql.database.clone(), sql.shown_schemas.clone())
                            }
                            Some(ConnectionConfig::Postgres(sql)) => {
                                (Some("public".into()), sql.shown_schemas.clone())
                            }
                            _ => (Some("public".into()), None),
                        };
                    let tree = cx.new(|cx| ObjectTree::new(driver, open, shown, window, cx));
                    let connection = id.clone();
                    cx.subscribe_in(
                        &tree,
                        window,
                        move |this, _, event, window, cx| match event {
                            TreeEvent::OpenTable(table) => this.open_tab(
                                TabTarget::Table {
                                    connection: connection.clone(),
                                    table: table.clone(),
                                },
                                window,
                                cx,
                            ),
                            TreeEvent::OpenInEditor(table) => {
                                this.open_table_in_editor(&connection, table, window, cx)
                            }
                            TreeEvent::NewTable(schema) => {
                                this.open_new_table(&connection, schema.clone(), window, cx)
                            }
                            TreeEvent::RenameTable(table) => {
                                this.review_table_change(&connection, table, true, window, cx)
                            }
                            TreeEvent::DeleteTable(table) => {
                                this.review_table_change(&connection, table, false, window, cx)
                            }
                        },
                    )
                    .detach();
                    self.trees.insert(id.clone(), SidebarTree::Sql(tree));
                } else if let Some(driver) = sessions.read(cx).redis(id) {
                    let tree = cx.new(|cx| RedisKeyTree::new(driver, window, cx));
                    let connection = id.clone();
                    cx.subscribe_in(
                        &tree,
                        window,
                        move |this, _, event, window, cx| match event {
                            RedisTreeEvent::OpenKey { database, key } => this.open_tab(
                                TabTarget::RedisKey {
                                    connection: connection.clone(),
                                    database: *database,
                                    key: key.clone(),
                                },
                                window,
                                cx,
                            ),
                            RedisTreeEvent::DatabaseChanged(db) => {
                                this.on_redis_db_changed(&connection, *db, cx);
                            }
                            RedisTreeEvent::DeleteKey { database, key } => {
                                this.review_key_delete(&connection, *database, key, window, cx)
                            }
                        },
                    )
                    .detach();
                    self.trees.insert(id.clone(), SidebarTree::Redis(tree));
                } else if let Some(client) = sessions.read(cx).s3(id) {
                    let tree = cx.new(|cx| S3Tree::new(client, window, cx));
                    let connection = id.clone();
                    cx.subscribe_in(&tree, window, move |this, _, event, window, cx| {
                        let S3TreeEvent::Open { place, new_tab } = event;
                        this.open_s3(&connection, place.clone(), *new_tab, window, cx);
                    })
                    .detach();
                    self.trees.insert(id.clone(), SidebarTree::S3(tree));
                }
                self.restore_workspace(id, window, cx);
            }
            SessionEvent::UnknownHostKey(id, key) => {
                self.prompt_host_key(id.clone(), key.clone(), window, cx);
            }
            SessionEvent::Closed(id) => {
                self.state
                    .activity
                    .update(cx, |activity, cx| activity.cancel_all(Some(id), cx));
                self.trees.remove(id);
                self.close_tabs_of(id, cx);
            }
        }
        cx.notify();
    }

    fn prompt_host_key(
        &mut self,
        id: ConnectionId,
        key: HostKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let known_hosts = self
            .state
            .known_hosts
            .clone()
            .or_else(KnownHosts::default_path);
        let path = known_hosts.as_ref().map_or_else(
            || PathBuf::from("~/.ssh/known_hosts"),
            |kh| kh.path().to_path_buf(),
        );
        let shell = cx.entity().downgrade();
        let trust_id = id.clone();
        let trust_key = key.clone();
        let cancel_shell = shell.clone();
        let cancel_id = id;
        host_key::confirm(
            key,
            path,
            window,
            cx,
            move |_, cx| {
                shell
                    .update(cx, |shell, cx| {
                        let Some(kh) = &known_hosts else {
                            shell.state.sessions.update(cx, |sessions, cx| {
                                sessions.fail(
                                    trust_id.clone(),
                                    format!(
                                        "no home folder: set {KNOWN_HOSTS_ENV} to the path of a known_hosts file"
                                    ),
                                    cx,
                                );
                            });
                            return;
                        };
                        match kh.trust(&trust_key) {
                            Ok(()) => shell.connect(&trust_id, cx),
                            Err(error) => {
                                shell.state.sessions.update(cx, |sessions, cx| {
                                    sessions.fail(trust_id.clone(), error.to_string(), cx);
                                });
                            }
                        }
                    })
                    .ok();
            },
            move |_, cx| {
                cancel_shell
                    .update(cx, |shell, cx| {
                        shell.state.sessions.update(cx, |sessions, cx| {
                            sessions.fail(
                                cancel_id.clone(),
                                "SSH host key was not trusted".into(),
                                cx,
                            );
                        });
                    })
                    .ok();
            },
        );
    }

    /// Makes `id` the active connection and connects it unless it is open
    /// or connecting.
    pub fn activate(&mut self, id: ConnectionId, cx: &mut Context<Self>) {
        self.active = Some(id.clone());
        self.connect(&id, cx);
        cx.notify();
    }

    fn connect(&mut self, id: &ConnectionId, cx: &mut Context<Self>) {
        let connections = self.state.connections.read(cx);
        let Some(connection) = connections.get(id).cloned() else {
            return;
        };
        let password = connections.password(id);
        let ssh_secret = if connection.config.ssh().is_some() {
            connections.ssh_secret(id)
        } else {
            Ok(None)
        };
        let known_hosts = self.state.known_hosts.clone();
        self.state
            .sessions
            .update(cx, |sessions, cx| match (password, ssh_secret) {
                (Ok(password), Ok(ssh_secret)) => {
                    sessions.connect(&connection, password, ssh_secret, known_hosts, cx)
                }
                (Err(error), _) | (_, Err(error)) => {
                    sessions.fail(connection.id.clone(), error.to_string(), cx)
                }
            });
    }

    fn disconnect(&mut self, id: &ConnectionId, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            if tab.target.connection() == id {
                tab.body.cancel_running(cx);
            }
        }
        self.state
            .sessions
            .update(cx, |sessions, cx| sessions.close(id, cx));
    }

    pub fn open_dialog(
        &mut self,
        editing: Option<ConnectionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.connections.read(cx).load_error().is_some() {
            return;
        }
        let dialog = open_connection_dialog(self.state.clone(), editing, window, cx);
        let events = cx.subscribe(&dialog, |this, _, event, cx| match event {
            DialogEvent::Saved(id) => {
                let id = id.clone();
                // A saved change takes effect on the next connect.
                this.disconnect(&id, cx);
                this.activate(id, cx);
            }
            DialogEvent::Deleted(id) => {
                this.trees.remove(id);
                this.close_tabs_of(id, cx);
                cx.notify();
            }
        });
        self.dialog = Some((dialog, events));
    }

    /// Opens the modal Settings dialog when no other dialog is active.
    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        open_settings_dialog(&self.state, window, cx);
    }

    /// Reloads the active tab when no modal dialog is open.
    fn refresh_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        if let Some(tab) = self.active_tab.and_then(|index| self.tabs.get(index)) {
            tab.body.refresh(window, cx);
        }
    }

    /// Opens the quick-open palette when no other dialog is active.
    pub fn open_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let sql_trees: Vec<Entity<ObjectTree>> = self
            .trees
            .values()
            .filter_map(|tree| match tree {
                SidebarTree::Sql(tree) => Some(tree.clone()),
                SidebarTree::Redis(_) | SidebarTree::S3(_) => None,
            })
            .collect();
        for tree in &sql_trees {
            tree.update(cx, |tree, cx| {
                tree.load_visible_schemas(cx);
                tree.load_visible_columns(cx);
            });
        }
        let (entries, loading) = self.palette_snapshot(cx);
        let palette = open_quick_open(entries, loading, window, cx);
        let mut subscriptions = Vec::with_capacity(sql_trees.len() + 1);
        subscriptions.push(
            cx.subscribe_in(&palette, window, |this, _, event, window, cx| match event {
                QuickOpenEvent::Chose(pick) => {
                    this.quick_open_dialog = None;
                    match pick.clone() {
                        Pick::Open(_, target) => this.open_tab(target, window, cx),
                        Pick::OpenColumn {
                            connection,
                            table,
                            column,
                        } => this.open_table_column(&connection, table, column, window, cx),
                        Pick::Run(run) => this.run(run, window, cx),
                    }
                }
                QuickOpenEvent::Closed => {
                    this.quick_open_dialog = None;
                }
            }),
        );
        for tree in sql_trees {
            subscriptions.push(cx.observe(&tree, |this, _, cx| this.sync_quick_open(cx)));
        }
        self.quick_open_dialog = Some(QuickOpenSession {
            view: palette,
            _subscriptions: subscriptions,
        });
    }

    fn open_table_column(
        &mut self,
        connection: &ConnectionId,
        table: krust_core::sql::TableRef,
        column: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = TabTarget::Table {
            connection: connection.clone(),
            table,
        };
        self.open_tab(target.clone(), window, cx);
        if let Some(Tab {
            body: TabBody::Table(browser),
            ..
        }) = self.tabs.iter().find(|tab| tab.target == target)
        {
            browser.update(cx, |browser, cx| browser.focus_column(column, cx));
        }
    }

    fn sync_quick_open(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self
            .quick_open_dialog
            .as_ref()
            .map(|session| session.view.clone())
        else {
            return;
        };
        let (entries, loading) = self.palette_snapshot(cx);
        view.update(cx, |palette, cx| palette.set_entries(entries, loading, cx));
    }

    /// What the palette lists: the commands that apply now, then the
    /// loaded tables, columns, and keys of every open connection, in rail order.
    fn palette_snapshot(&self, cx: &App) -> (Vec<PaletteEntry>, LoadingProgress) {
        let connections = self.state.connections.read(cx);
        let active = self.active_connection(cx).map(EntryConnection::from);
        let mut entries: Vec<PaletteEntry> = commands::offered(&self.situation(cx))
            .map(|(command, run)| PaletteEntry {
                name: command.label.into(),
                connection: active.clone().filter(|_| run.on_connection()),
                pick: Pick::Run(run),
            })
            .collect();
        let mut loading = LoadingProgress::default();
        for connection in connections.list() {
            let Some(tree) = self.trees.get(&connection.id) else {
                continue;
            };
            match tree {
                SidebarTree::Sql(tree) => {
                    let tree = tree.read(cx);
                    if tree.is_loading_schemas() {
                        loading.connections += 1;
                    }
                    loading.databases += tree.loading_visible_schemas();
                    let entry_conn = EntryConnection::from(connection);
                    for (table, kind) in tree.loaded_tables() {
                        let entry_kind = match kind {
                            TableKind::Table | TableKind::ForeignTable => EntryKind::Table,
                            TableKind::View | TableKind::MaterializedView => EntryKind::View,
                        };
                        entries.push(PaletteEntry {
                            name: table.name.clone(),
                            connection: Some(entry_conn.clone()),
                            pick: Pick::Open(
                                entry_kind,
                                TabTarget::Table {
                                    connection: connection.id.clone(),
                                    table,
                                },
                            ),
                        });
                    }
                    for (table, column) in tree.loaded_columns() {
                        entries.push(PaletteEntry {
                            name: column.clone(),
                            connection: Some(entry_conn.clone()),
                            pick: Pick::OpenColumn {
                                connection: connection.id.clone(),
                                table,
                                column,
                            },
                        });
                    }
                }
                SidebarTree::Redis(tree) => {
                    let tree = tree.read(cx);
                    let database = tree.database();
                    let mut keys: Vec<_> = tree
                        .loaded_keys()
                        .iter()
                        .map(|key| (key.display().into_owned(), key.clone()))
                        .collect();
                    keys.sort_by(|(left, _), (right, _)| {
                        left.to_lowercase()
                            .cmp(&right.to_lowercase())
                            .then_with(|| left.cmp(right))
                    });
                    for (name, key) in keys {
                        entries.push(PaletteEntry {
                            name,
                            connection: Some(connection.into()),
                            pick: Pick::Open(
                                EntryKind::RedisKey,
                                TabTarget::RedisKey {
                                    connection: connection.id.clone(),
                                    database,
                                    key,
                                },
                            ),
                        });
                    }
                }
                SidebarTree::S3(tree) => {
                    for place in tree.read(cx).loaded() {
                        entries.push(PaletteEntry {
                            name: format!("{}/{}", place.bucket, place.prefix),
                            connection: Some(connection.into()),
                            pick: Pick::Open(
                                EntryKind::S3Folder,
                                TabTarget::S3Folder {
                                    connection: connection.id.clone(),
                                    place,
                                },
                            ),
                        });
                    }
                }
            }
        }
        (entries, loading)
    }

    /// What decides which commands the palette offers.
    fn situation(&self, cx: &App) -> Situation {
        let sessions = self.state.sessions.read(cx);
        let connection = self.active_connection(cx).map(|connection| {
            let id = &connection.id;
            match sessions.state(id) {
                None => ActiveConnection::Closed,
                Some(SessionState::Connecting { .. } | SessionState::TrustHostKey(_)) => {
                    ActiveConnection::Connecting
                }
                Some(SessionState::Failed(_)) => ActiveConnection::Failed,
                Some(SessionState::Open(_)) if sessions.redis(id).is_some() => {
                    ActiveConnection::Redis
                }
                Some(SessionState::Open(_)) if sessions.s3(id).is_some() => ActiveConnection::S3,
                Some(SessionState::Open(_)) => ActiveConnection::Sql {
                    has_schema: self.new_table_schema(cx).is_some(),
                },
            }
        });
        let tab = self
            .active_tab
            .and_then(|index| self.tabs.get(index))
            .map(|tab| match (&tab.target, &tab.body) {
                (TabTarget::NewTable { .. }, _) => ActiveTab::NewTable,
                (_, TabBody::Table(_)) => ActiveTab::Table,
                (_, TabBody::Query(editor)) => ActiveTab::Query {
                    can_run: editor.read(cx).can_run(),
                },
                (_, TabBody::RedisKey(_)) => ActiveTab::RedisKey,
                (_, TabBody::RedisConsole(_)) => ActiveTab::RedisConsole,
                (_, TabBody::S3Folder(_)) => ActiveTab::S3Folder,
            });
        Situation {
            can_add_connection: self.state.connections.read(cx).load_error().is_none(),
            connection,
            tab,
        }
    }

    /// The schema a New table from the palette goes in: the active tab's,
    /// when it shows a table of the active connection, else the sidebar's.
    fn new_table_schema(&self, cx: &App) -> Option<String> {
        let id = self.active.as_ref()?;
        match self
            .active_tab
            .and_then(|index| self.tabs.get(index))
            .map(|tab| &tab.target)
        {
            Some(TabTarget::Table { connection, table }) if connection == id => {
                return Some(table.schema.clone());
            }
            Some(TabTarget::NewTable {
                connection, schema, ..
            }) if connection == id => return Some(schema.clone()),
            _ => {}
        }
        match self.trees.get(id)? {
            SidebarTree::Sql(tree) => tree.read(cx).default_schema(),
            SidebarTree::Redis(_) | SidebarTree::S3(_) => None,
        }
    }

    /// Runs a command the palette chose, through the same code as its key,
    /// button or menu item.
    fn run(&mut self, run: Run, window: &mut Window, cx: &mut Context<Self>) {
        match (run, self.active.clone()) {
            (Run::NewQuery, _) => self.open_new_query(window, cx),
            (Run::NewTable, Some(id)) => {
                if let Some(schema) = self.new_table_schema(cx) {
                    self.open_new_table(&id, schema, window, cx);
                }
            }
            (Run::NewKey, Some(id)) => self.open_new_key_dialog(&id, window, cx),
            (Run::CommandConsole, Some(id)) => self.open_redis_console(&id, window, cx),
            (Run::RefreshTab, _) => self.refresh_active_tab(window, cx),
            (Run::RunQuery | Run::RunScript, _) => {
                let mode = if run == Run::RunScript {
                    RunMode::Script
                } else {
                    RunMode::CurrentOrSelection
                };
                if let Some(editor) = self.active_sql_editor() {
                    editor.update(cx, |editor, cx| editor.execute(mode, window, cx));
                }
            }
            (Run::CloseTab, _) => {
                if let Some(tab) = self.active_tab.and_then(|index| self.tabs.get(index)) {
                    self.close(Closing::Tabs(vec![tab.target.clone()]), window, cx);
                }
            }
            (Run::Connect, Some(id)) => self.activate(id, cx),
            (Run::Disconnect, Some(id)) => self.close(Closing::Connection(id), window, cx),
            (Run::NewConnection, _) => self.open_dialog(None, window, cx),
            (Run::OpenSettings, _) => self.open_settings(window, cx),
            (
                Run::NewTable | Run::NewKey | Run::CommandConsole | Run::Connect | Run::Disconnect,
                None,
            ) => {}
        }
    }

    /// Opens a new SQL query tab for the active connection when its SQL session is open.
    pub fn open_new_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.active.clone() else {
            return;
        };
        if self.state.sessions.read(cx).sql(&id).is_none() {
            return;
        }
        let last = self.last_query_number.entry(id.clone()).or_insert(0);
        *last += 1;
        let number = *last;
        self.open_tab(
            TabTarget::Query {
                connection: id,
                number,
            },
            window,
            cx,
        );
    }

    /// Opens a new query tab on connection `id` holding a `SELECT` of
    /// `table`, ready to run.
    fn open_table_in_editor(
        &mut self,
        id: &ConnectionId,
        table: &krust_core::sql::TableRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(driver) = self.state.sessions.read(cx).sql(id) else {
            return;
        };
        let sql = format!(
            "SELECT * FROM {} LIMIT 100;",
            driver.dialect().quote_table(table)
        );
        self.open_sql_in_editor(id, sql, window, cx);
    }

    /// Opens a new query tab on connection `id` holding `sql`.
    fn open_sql_in_editor(
        &mut self,
        id: &ConnectionId,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active = Some(id.clone());
        self.open_new_query(window, cx);
        if let Some(editor) = self.active_sql_editor() {
            let editor = editor.read(cx).editor().clone();
            editor.update(cx, |state, cx| state.set_value(sql, window, cx));
            self.save_workspace(id, cx);
        }
    }

    /// Opens a New table tab on connection `id`, drafting a table in
    /// `schema`.
    fn open_new_table(
        &mut self,
        id: &ConnectionId,
        schema: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let number = self
            .tabs
            .iter()
            .filter_map(|tab| match &tab.target {
                TabTarget::NewTable {
                    connection, number, ..
                } if connection == id => Some(*number),
                _ => None,
            })
            .max()
            .unwrap_or(0)
            + 1;
        let target = TabTarget::NewTable {
            connection: id.clone(),
            schema,
            number,
        };
        self.open_tab(target, window, cx);
    }

    /// A New table tab's table now exists: the tab becomes its table tab,
    /// and the workspace keeps it.
    fn table_created(
        &mut self,
        id: &ConnectionId,
        browser: &Entity<TableBrowser>,
        table: &TableRef,
        cx: &mut Context<Self>,
    ) {
        let target = TabTarget::Table {
            connection: id.clone(),
            table: table.clone(),
        };
        if let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|tab| matches!(&tab.body, TabBody::Table(body) if body == browser))
        {
            let old = std::mem::replace(&mut tab.target, target.clone());
            for active in self.last_active.values_mut() {
                if *active == old {
                    *active = target.clone();
                }
            }
        }
        self.save_workspace(id, cx);
        cx.notify();
    }

    /// Reviews renaming (`rename`) or deleting `table` from the tree's
    /// menu. On Production a delete waits for the table's typed name.
    fn review_table_change(
        &mut self,
        id: &ConnectionId,
        table: &TableRef,
        rename: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let Some(driver) = self.state.sessions.read(cx).sql(id) else {
            return;
        };
        let Some(connection) = self.state.connections.read(cx).get(id) else {
            return;
        };
        let (name, production) = (connection.name.clone().into(), connection.production);
        let source = if rename {
            let current = table.name.clone();
            Source::Rename(cx.new(|cx| {
                gpui_kit::component::input::InputState::new(window, cx)
                    .placeholder("New name")
                    .default_value(current)
            }))
        } else {
            Source::Drop
        };
        let review = open_review_sql(source, driver, table.clone(), name, production, window, cx);
        let (connection, table) = (id.clone(), table.clone());
        let applied = cx.subscribe_in(
            &review,
            window,
            move |this, _, event: &ReviewEvent, window, cx| {
                let ReviewEvent::Applied(changes) = event;
                this.table_changed(&connection, &table, changes, window, cx);
            },
        );
        self.table_review = Some((review, applied));
    }

    /// `changes` ran on `table`: a renamed table's tabs follow it, a deleted
    /// table's tabs close, and the tree reads the schema again.
    fn table_changed(
        &mut self,
        id: &ConnectionId,
        table: &TableRef,
        changes: &[SchemaChange],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let old = TabTarget::Table {
            connection: id.clone(),
            table: table.clone(),
        };
        for change in changes {
            match change {
                SchemaChange::RenameTable { to } => {
                    let renamed = TableRef::new(table.schema.clone(), to.clone());
                    let target = TabTarget::Table {
                        connection: id.clone(),
                        table: renamed.clone(),
                    };
                    for tab in &mut self.tabs {
                        if tab.target == old {
                            tab.target = target.clone();
                            if let TabBody::Table(browser) = &tab.body {
                                browser.update(cx, |browser, cx| {
                                    browser.retarget(renamed.clone(), window, cx)
                                });
                            }
                        }
                    }
                    for active in self.last_active.values_mut() {
                        if *active == old {
                            *active = target.clone();
                        }
                    }
                }
                SchemaChange::DropTable => self.remove_tab(&old, cx),
                _ => {}
            }
        }
        if let Some(SidebarTree::Sql(tree)) = self.trees.get(id) {
            tree.update(cx, |tree, cx| tree.reload_schema(&table.schema, cx));
        }
        self.save_workspace(id, cx);
        cx.notify();
    }

    /// Opens the tab of `table` on connection `id` in Structure.
    fn open_structure(
        &mut self,
        id: &ConnectionId,
        table: &krust_core::sql::TableRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = TabTarget::Table {
            connection: id.clone(),
            table: table.clone(),
        };
        self.open_tab(target.clone(), window, cx);
        if let Some(Tab {
            body: TabBody::Table(browser),
            ..
        }) = self.tabs.iter().find(|tab| tab.target == target)
        {
            browser.update(cx, |browser, cx| browser.set_view(View::Structure, cx));
        }
    }

    /// Reviews deleting `key` from the key tree's menu, with the Production
    /// confirmation on a Production connection. Once deleted, the key leaves
    /// the tree and its tab closes.
    fn review_key_delete(
        &mut self,
        id: &ConnectionId,
        database: u16,
        key: &krust_core::redis::RedisKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let Some(driver) = self.state.sessions.read(cx).redis(id) else {
            return;
        };
        let Some(connection) = self.state.connections.read(cx).get(id) else {
            return;
        };
        let (name, production) = (connection.name.clone(), connection.production);
        let dialog = ProdDeleteDialog::open(
            driver,
            database,
            key.clone(),
            name.into(),
            production,
            window,
            cx,
        );
        let connection = id.clone();
        let key = key.clone();
        let events = cx.subscribe(&dialog, move |this, _, event: &ProdDeleteEvent, cx| {
            let ProdDeleteEvent::Deleted = event;
            this.remove_tab(
                &TabTarget::RedisKey {
                    connection: connection.clone(),
                    database,
                    key: key.clone(),
                },
                cx,
            );
            if let Some(SidebarTree::Redis(tree)) = this.trees.get(&connection) {
                tree.update(cx, |tree, cx| tree.remove_key(database, &key, cx));
            }
        });
        self.key_delete_dialog = Some((dialog, events));
    }

    /// Opens the Redis command console tab for `id`.
    pub fn open_redis_console(
        &mut self,
        id: &ConnectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.sessions.read(cx).redis(id).is_none() {
            return;
        }
        self.open_tab(
            TabTarget::RedisConsole {
                connection: id.clone(),
            },
            window,
            cx,
        );
    }

    /// Opens the modal dialog to create a new key on Redis connection `id`.
    pub fn open_new_key_dialog(
        &mut self,
        id: &ConnectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(driver) = self.state.sessions.read(cx).redis(id) else {
            return;
        };
        let dialog = open_new_key_dialog(driver, window, cx);
        let connection = id.clone();
        let events = cx.subscribe_in(&dialog, window, move |this, _, event, window, cx| {
            let NewKeyEvent::Created { database, key } = event;
            if let Some(SidebarTree::Redis(tree)) = this.trees.get(&connection) {
                tree.update(cx, |tree, cx| tree.insert_key(*database, key.clone(), cx));
            }
            this.open_tab(
                TabTarget::RedisKey {
                    connection: connection.clone(),
                    database: *database,
                    key: key.clone(),
                },
                window,
                cx,
            );
        });
        self.new_key_dialog = Some((dialog, events));
    }

    fn on_redis_db_changed(&mut self, id: &ConnectionId, new_db: u16, cx: &mut Context<Self>) {
        if let Some(SidebarTree::Redis(tree)) = self.trees.get(id)
            && tree.read(cx).database() != new_db
        {
            tree.update(cx, |tree, cx| tree.sync_database(new_db, cx));
        }
        let active = self
            .active_tab
            .and_then(|index| self.tabs.get(index))
            .map(|tab| tab.target.clone());
        self.tabs.retain(|tab| {
            !matches!(
                &tab.target,
                TabTarget::RedisKey {
                    connection,
                    database,
                    ..
                } if connection == id && *database != new_db
            )
        });
        self.active_tab = active
            .and_then(|target| self.tabs.iter().position(|tab| tab.target == target))
            .or((!self.tabs.is_empty()).then_some(0));
        self.save_workspace(id, cx);
        cx.notify();
    }

    /// What the open tabs show, in strip order.
    pub fn tab_targets(&self) -> Vec<TabTarget> {
        self.tabs.iter().map(|tab| tab.target.clone()).collect()
    }

    /// The currently active tab's [`SqlEditor`], if the active tab is a query tab.
    pub fn active_sql_editor(&self) -> Option<Entity<SqlEditor>> {
        let tab = self.tabs.get(self.active_tab?)?;
        match &tab.body {
            TabBody::Query(editor) => Some(editor.clone()),
            TabBody::Table(_)
            | TabBody::RedisKey(_)
            | TabBody::RedisConsole(_)
            | TabBody::S3Folder(_) => None,
        }
    }

    /// The currently active tab's [`TableBrowser`], if the active tab is a table tab.
    pub fn active_table_browser(&self) -> Option<Entity<TableBrowser>> {
        let tab = self.tabs.get(self.active_tab?)?;
        match &tab.body {
            TabBody::Table(browser) => Some(browser.clone()),
            TabBody::Query(_)
            | TabBody::RedisKey(_)
            | TabBody::RedisConsole(_)
            | TabBody::S3Folder(_) => None,
        }
    }

    /// The currently active tab's [`RedisKeyView`], if the active tab is a Redis key tab.
    pub fn active_redis_key_view(&self) -> Option<Entity<RedisKeyView>> {
        let tab = self.tabs.get(self.active_tab?)?;
        match &tab.body {
            TabBody::RedisKey(view) => Some(view.clone()),
            TabBody::Table(_)
            | TabBody::Query(_)
            | TabBody::RedisConsole(_)
            | TabBody::S3Folder(_) => None,
        }
    }

    /// The currently active tab's [`S3Browser`], if the active tab is an S3 folder.
    pub fn active_s3_browser(&self) -> Option<Entity<S3Browser>> {
        let tab = self.tabs.get(self.active_tab?)?;
        match &tab.body {
            TabBody::S3Folder(browser) => Some(browser.clone()),
            TabBody::Table(_)
            | TabBody::Query(_)
            | TabBody::RedisKey(_)
            | TabBody::RedisConsole(_) => None,
        }
    }

    /// Shows a folder that was picked in the sidebar: in the tab that shows
    /// it already, else in the bucket's active tab, else in a new one.
    fn open_s3(
        &mut self,
        id: &ConnectionId,
        place: Place,
        new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = TabTarget::S3Folder {
            connection: id.clone(),
            place: place.clone(),
        };
        let reuse = self
            .active_tab
            .and_then(|index| self.tabs.get(index))
            .filter(|tab| tab.target.connection() == id)
            .and_then(|tab| match &tab.body {
                TabBody::S3Folder(browser) => Some(browser.clone()),
                _ => None,
            });
        match reuse {
            Some(browser) if !new_tab => self.navigate_s3(&browser, place, window, cx),
            _ => self.open_tab(target, window, cx),
        }
    }

    /// Shows `place` in the tab of `browser`. When another tab shows it
    /// already, that tab becomes active, so no two tabs are the same.
    fn navigate_s3(
        &mut self,
        browser: &Entity<S3Browser>,
        place: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self
            .tabs
            .iter()
            .position(|tab| matches!(&tab.body, TabBody::S3Folder(body) if body == browser))
        else {
            return;
        };
        let connection = self.tabs[index].target.connection().clone();
        let target = TabTarget::S3Folder {
            connection: connection.clone(),
            place: place.clone(),
        };
        if self.tabs.iter().any(|tab| tab.target == target) {
            return self.open_tab(target, window, cx);
        }
        self.tabs[index].target = target;
        browser.update(cx, |browser, cx| browser.show(place, window, cx));
        self.focus_tab(index);
        self.focus_shown(window, cx);
        self.save_workspace(&connection, cx);
        cx.notify();
    }

    /// Shows the tab of `target`, opening it if needed, and saves the
    /// workspace when it opened.
    fn open_tab(&mut self, target: TabTarget, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.tabs.len();
        let connection = target.connection().clone();
        self.show_tab(target, window, cx);
        if self.tabs.len() > open {
            self.save_workspace(&connection, cx);
        }
        cx.notify();
    }

    /// Makes the tab of `target` active, opening it when it is not open,
    /// and returns its index. `None` when its connection is not open.
    fn show_tab(
        &mut self,
        target: TabTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        if let Some(index) = self.tabs.iter().position(|tab| tab.target == target) {
            if self.active_tab != Some(index) && self.focus_handle.contains_focused(window, cx) {
                window.focus(&self.focus_handle, cx);
            }
            self.focus_tab(index);
            self.focus_shown(window, cx);
            Some(index)
        } else {
            let connected = self
                .state
                .sessions
                .read(cx)
                .connected(target.connection())?;
            let sql_tree = match self.trees.get(target.connection()) {
                Some(SidebarTree::Sql(tree)) => Some(tree.clone()),
                _ => None,
            };
            let take_shell_focus = !matches!(
                target,
                TabTarget::Query { .. }
                    | TabTarget::NewTable { .. }
                    | TabTarget::RedisConsole { .. }
            ) && self.focus_handle.contains_focused(window, cx);
            let body = tab_body(
                &target,
                connected,
                self.state.connections.clone(),
                self.state.preferences.clone(),
                self.state.activity.clone(),
                sql_tree,
                window,
                cx,
            );
            let subscription = match &body {
                TabBody::RedisKey(view) => {
                    let connection = target.connection().clone();
                    Some(
                        cx.subscribe(view, move |this, _, event: &RedisKeyEvent, cx| {
                            let RedisKeyEvent::Deleted { database, key } = event;
                            let target = TabTarget::RedisKey {
                                connection: connection.clone(),
                                database: *database,
                                key: key.clone(),
                            };
                            this.remove_tab(&target, cx);
                            if let Some(SidebarTree::Redis(tree)) = this.trees.get(&connection) {
                                tree.update(cx, |tree, cx| tree.remove_key(*database, key, cx));
                            }
                        }),
                    )
                }
                TabBody::RedisConsole(console) => {
                    let connection = target.connection().clone();
                    Some(
                        cx.subscribe(console, move |this, _, event: &ConsoleEvent, cx| {
                            let ConsoleEvent::DatabaseChanged(new_db) = event;
                            this.on_redis_db_changed(&connection, *new_db, cx);
                        }),
                    )
                }
                TabBody::S3Folder(browser) => {
                    let connection = target.connection().clone();
                    Some(cx.subscribe_in(
                        browser,
                        window,
                        move |this, browser, event: &S3BrowserEvent, window, cx| match event {
                            S3BrowserEvent::Navigate(place) => {
                                this.navigate_s3(browser, place.clone(), window, cx)
                            }
                            S3BrowserEvent::OpenInNewTab(place) => {
                                this.open_s3(&connection, place.clone(), true, window, cx)
                            }
                            S3BrowserEvent::FoldersChanged(place) => {
                                if let Some(SidebarTree::S3(tree)) = this.trees.get(&connection) {
                                    tree.update(cx, |tree, cx| tree.refresh(place, cx));
                                }
                            }
                        },
                    ))
                }
                TabBody::Query(editor) => {
                    let connection = target.connection().clone();
                    Some(cx.subscribe(editor, move |this, _, event, cx| {
                        let SqlEditorEvent::SqlChanged = event;
                        this.save_workspace_soon(&connection, cx);
                    }))
                }
                TabBody::Table(browser) => {
                    let connection = target.connection().clone();
                    Some(cx.subscribe_in(
                        browser,
                        window,
                        move |this, browser, event: &TableTabEvent, window, cx| match event {
                            // The tab opened before its rows could take the
                            // keyboard.
                            TableTabEvent::Loaded => {
                                if this.active_table_browser().as_ref() == Some(browser) {
                                    this.focus_shown_table(window, cx);
                                }
                            }
                            TableTabEvent::OpenTable(table) => {
                                let target = TabTarget::Table {
                                    connection: connection.clone(),
                                    table: table.clone(),
                                };
                                this.open_tab(target, window, cx);
                            }
                            TableTabEvent::OpenStructure(table) => {
                                this.open_structure(&connection, table, window, cx)
                            }
                            TableTabEvent::StructureChanged(table) => {
                                if let Some(SidebarTree::Sql(tree)) = this.trees.get(&connection) {
                                    tree.update(cx, |tree, cx| {
                                        tree.reload_schema(&table.schema, cx)
                                    });
                                }
                            }
                            TableTabEvent::ShowSql(sql) => {
                                this.open_sql_in_editor(&connection, sql.clone(), window, cx)
                            }
                            TableTabEvent::Created(table) => {
                                this.table_created(&connection, browser, table, cx)
                            }
                        },
                    ))
                }
            };
            self.tabs.push(Tab {
                target,
                body,
                _subscription: subscription,
            });
            let index = self.tabs.len() - 1;
            if take_shell_focus {
                window.focus(&self.focus_handle, cx);
            }
            self.focus_tab(index);
            self.mark_s3_folder(cx);
            Some(index)
        }
    }

    /// Marks the shown tab's folder in its connection's bucket tree.
    fn mark_s3_folder(&self, cx: &mut Context<Self>) {
        if let Some(Tab {
            target: TabTarget::S3Folder { connection, place },
            ..
        }) = self.active_tab.and_then(|index| self.tabs.get(index))
            && let Some(SidebarTree::S3(tree)) = self.trees.get(connection)
        {
            tree.update(cx, |tree, cx| tree.set_current(Some(place.clone()), cx));
        }
    }

    /// Gives the keyboard to the content of the shown tab: a query's
    /// editor, a Redis console's command field, or a table's rows. Another
    /// tab leaves it with the shell.
    fn focus_shown(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.mark_s3_folder(cx);
        if let Some(editor) = self.active_sql_editor() {
            let input = editor.read(cx).editor().clone();
            input.update(cx, |input, cx| input.focus(window, cx));
        } else if let Some(TabBody::RedisConsole(console)) = self
            .active_tab
            .and_then(|index| self.tabs.get(index))
            .map(|tab| &tab.body)
        {
            console.update(cx, |console, cx| console.focus_input(window, cx));
        } else {
            self.focus_shown_table(window, cx);
        }
    }

    /// Hands the keyboard from the shell to the rows of the shown table or
    /// S3 folder.
    /// Does nothing while something else has it.
    fn focus_shown_table(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_handle.is_focused(window) {
            return;
        }
        if let Some(browser) = self.active_table_browser() {
            browser.update(cx, |browser, cx| browser.focus_rows(window, cx));
        } else if let Some(browser) = self.active_s3_browser() {
            window.focus(&browser.focus_handle(cx), cx);
        }
    }

    /// Makes tab `index` active, and its connection with it, so the
    /// sidebar, breadcrumb and status bar follow the tab (UI spec, "Shell").
    fn focus_tab(&mut self, index: usize) {
        self.active_tab = Some(index);
        self.tab_scroll.scroll_to_item(index);
        if let Some(tab) = self.tabs.get(index) {
            self.active = Some(tab.target.connection().clone());
            self.last_active
                .insert(tab.target.connection().clone(), tab.target.clone());
        }
    }

    /// Closes `closing` unless it would drop pending edits; then asks first.
    fn close(&mut self, closing: Closing, window: &mut Window, cx: &mut Context<Self>) {
        if self.may_close(&closing, window, cx) {
            self.close_now(closing, window, cx);
        }
    }

    /// Whether `closing` drops no pending edits. When it would, this asks,
    /// and "Discard and …" closes it.
    fn may_close(
        &mut self,
        closing: &Closing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let pending: Vec<(SharedString, usize)> = self
            .tabs
            .iter()
            .filter(|tab| closing.closes(&tab.target))
            .map(|tab| (tab.target.title(), tab.body.pending_edits(cx)))
            .filter(|(_, edits)| *edits > 0)
            .collect();
        // Transfers belong to the connection, not to a tab.
        let moving = match closing {
            Closing::Tabs(_) => 0,
            Closing::Connection(id) => self.state.activity.read(cx).active(Some(id)),
            Closing::Window => self.state.activity.read(cx).active(None),
        };
        let transfers = format!(
            "{moving} {}",
            if moving == 1 { "transfer" } else { "transfers" }
        );
        if pending.is_empty() && moving == 0 {
            return true;
        }
        if pending.is_empty() {
            let text = Discard {
                title: format!("Stop {transfers}?").into(),
                detail: "Files that are not done yet are not kept.".into(),
                action: match closing {
                    Closing::Window => "Stop and close",
                    _ => "Stop and disconnect",
                },
            };
            self.ask_to_close(text, closing, window, cx);
            return false;
        }
        let stops = if moving > 0 {
            format!(" It also stops {transfers}.")
        } else {
            String::new()
        };
        let edits: usize = pending.iter().map(|(_, edits)| edits).sum();
        let changes = format!("{edits} {}", if edits == 1 { "change" } else { "changes" });
        let tabs = and_list(pending.iter().map(|(title, _)| title.as_ref()));
        let text = match closing {
            Closing::Tabs(targets) if targets.len() == 1 => Discard {
                title: format!("Discard {changes} to {}?", targets[0].title()).into(),
                detail: "They wait for Review & apply. Closing the tab drops them.".into(),
                action: "Discard and close",
            },
            Closing::Tabs(_) => Discard {
                title: format!("Discard {changes}?").into(),
                detail: format!(
                    "Changes in {tabs} wait for Review & apply. Closing the tabs drops them."
                )
                .into(),
                action: "Discard and close",
            },
            Closing::Connection(id) => {
                let name = self
                    .state
                    .connections
                    .read(cx)
                    .get(id)
                    .map_or_else(|| id.as_str().to_owned(), |c| c.name.clone());
                Discard {
                    title: format!("Discard {changes} on {name}?").into(),
                    detail: format!(
                        "Changes in {tabs} wait for Review & apply. \
                         Disconnecting closes the tabs and drops them.{stops}"
                    )
                    .into(),
                    action: "Discard and disconnect",
                }
            }
            Closing::Window => Discard {
                title: format!("Discard {changes}?").into(),
                detail: format!(
                    "Changes in {tabs} wait for Review & apply. Closing krust drops them.{stops}"
                )
                .into(),
                action: "Discard and close",
            },
        };
        self.ask_to_close(text, closing, window, cx);
        false
    }

    fn ask_to_close(
        &self,
        text: Discard,
        closing: &Closing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shell = cx.entity().downgrade();
        let closing = closing.clone();
        discard::confirm(text, window, cx, move |window, cx| {
            shell
                .update(cx, |shell, cx| shell.close_now(closing.clone(), window, cx))
                .ok();
        });
    }

    fn close_now(&mut self, closing: Closing, window: &mut Window, cx: &mut Context<Self>) {
        // Removing the tab on screen while it has the keyboard leaves
        // nothing focused, and the shell's keys (Ctrl P, Ctrl N) stop
        // working until a click. The shell takes the keyboard first.
        if self.closes_shown_tab(&closing) && self.focus_handle.contains_focused(window, cx) {
            window.focus(&self.focus_handle, cx);
        }
        match closing {
            Closing::Tabs(targets) => {
                for target in &targets {
                    self.remove_tab(target, cx);
                }
            }
            Closing::Connection(id) => self.disconnect(&id, cx),
            Closing::Window => {
                self.save_all_workspaces(cx);
                self.cancel_all_tabs(cx);
                let activity = self.state.activity.clone();
                if activity.read(cx).active(None) == 0 {
                    return window.remove_window();
                }
                // A stopped upload removes the parts it sent; give it a
                // moment before the app goes.
                activity.update(cx, |activity, cx| activity.cancel_all(None, cx));
                cx.spawn_in(window, async move |_, cx| {
                    cx.background_executor().timer(STOP_WAIT).await;
                    cx.update(|window, _| window.remove_window()).ok();
                })
                .detach();
            }
        }
    }

    /// Whether `closing` removes the tab on screen.
    fn closes_shown_tab(&self, closing: &Closing) -> bool {
        let Some(shown) = self.active_tab.and_then(|index| self.tabs.get(index)) else {
            return false;
        };
        match closing {
            Closing::Tabs(targets) => targets.contains(&shown.target),
            Closing::Connection(id) => shown.target.connection() == id,
            Closing::Window => false,
        }
    }

    fn cancel_all_tabs(&self, cx: &mut App) {
        for tab in &self.tabs {
            tab.body.cancel_running(cx);
        }
    }

    fn remove_tab(&mut self, target: &TabTarget, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.iter().position(|tab| &tab.target == target) else {
            return;
        };
        let tab = self.tabs.remove(index);
        if !matches!(tab.target, TabTarget::NewTable { .. }) {
            let sql = match &tab.body {
                TabBody::Query(editor) => {
                    Some(editor.read(cx).editor().read(cx).text().to_string())
                }
                TabBody::Table(_)
                | TabBody::RedisKey(_)
                | TabBody::RedisConsole(_)
                | TabBody::S3Folder(_) => None,
            };
            self.closed_tabs.retain(|entry| entry.target != tab.target);
            self.closed_tabs.push(ClosedTab {
                target: tab.target.clone(),
                sql,
            });
            if self.closed_tabs.len() > MAX_CLOSED_TABS {
                let overflow = self.closed_tabs.len() - MAX_CLOSED_TABS;
                self.closed_tabs.drain(..overflow);
            }
        }
        tab.body.cancel_running(cx);
        match self.active_tab {
            _ if self.tabs.is_empty() => self.active_tab = None,
            Some(active) if active > index => self.active_tab = Some(active - 1),
            Some(active) => self.focus_tab(active.min(self.tabs.len() - 1)),
            None => {}
        }
        self.save_workspace(tab.target.connection(), cx);
        cx.notify();
    }

    fn close_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let Some(target) = self
            .active_tab
            .and_then(|index| self.tabs.get(index))
            .map(|tab| tab.target.clone())
        else {
            return;
        };
        self.close(Closing::Tabs(vec![target]), window, cx);
    }

    fn cycle_tab(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) || self.tabs.len() < 2 {
            return;
        }
        let current = self.active_tab.unwrap_or(0);
        let next = (current as isize + delta).rem_euclid(self.tabs.len() as isize) as usize;
        if self.focus_handle.contains_focused(window, cx) {
            window.focus(&self.focus_handle, cx);
        }
        self.focus_tab(next);
        self.focus_shown(window, cx);
        cx.notify();
    }

    fn reopen_closed_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        while let Some(closed) = self.closed_tabs.pop() {
            let connection = closed.target.connection().clone();
            if self
                .state
                .sessions
                .read(cx)
                .connected(&connection)
                .is_none()
            {
                continue;
            }
            if let TabTarget::Query { number, .. } = &closed.target {
                let last = self
                    .last_query_number
                    .entry(connection.clone())
                    .or_insert(0);
                *last = (*last).max(*number);
            }
            let Some(index) = self.show_tab(closed.target, window, cx) else {
                continue;
            };
            if let Some(sql) = closed.sql
                && let Some(TabBody::Query(editor)) = self.tabs.get(index).map(|tab| &tab.body)
            {
                let input = editor.read(cx).editor().clone();
                input.update(cx, |input, cx| input.set_value(sql, window, cx));
            }
            self.save_workspace(&connection, cx);
            cx.notify();
            return;
        }
    }

    /// Closes the tabs of connection `id` as it disconnects or is deleted.
    /// It saves them first, so they reopen on the next connect; a deleted
    /// connection's workspace is removed instead.
    fn close_tabs_of(&mut self, id: &ConnectionId, cx: &mut App) {
        self.save_workspace(id, cx);
        self.closed_tabs
            .retain(|closed| closed.target.connection() != id);
        for tab in &self.tabs {
            if tab.target.connection() == id {
                tab.body.cancel_running(cx);
            }
        }
        let active = self
            .active_tab
            .and_then(|index| self.tabs.get(index))
            .map(|tab| tab.target.clone());
        self.tabs.retain(|tab| tab.target.connection() != id);
        self.active_tab = active
            .and_then(|target| self.tabs.iter().position(|tab| tab.target == target))
            .or((!self.tabs.is_empty()).then_some(0));
    }

    /// Opens the Rename dialog for connection `id`.
    fn open_rename(&mut self, id: &ConnectionId, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        self.rename_dialog = RenameDialog::open(self.state.clone(), id.clone(), window, cx);
    }

    /// Saves a copy of connection `id` named "<name> copy", with its
    /// keychain secrets, and selects it without connecting.
    fn duplicate(&mut self, id: &ConnectionId, cx: &mut Context<Self>) {
        let connections = self.state.connections.read(cx);
        let Some(original) = connections.get(id).cloned() else {
            return;
        };
        let secret = |secret: Result<Option<krust_core::model::Secret>, _>| match secret {
            Ok(Some(secret)) => PasswordChange::Set(secret),
            _ => PasswordChange::Keep,
        };
        let password = secret(connections.password(id));
        let ssh_secret = secret(connections.ssh_secret(id));
        let Ok(new_id) = connections.new_id() else {
            return;
        };
        let copy = Connection {
            id: new_id.clone(),
            name: format!("{} copy", original.name),
            ..original
        };
        let saved = self.state.connections.update(cx, |connections, cx| {
            connections.save(copy, password, ssh_secret, cx)
        });
        if saved.is_ok() {
            self.active = Some(new_id);
            cx.notify();
        }
    }

    /// Opens the connection dialog of `id` at its "Databases to show" card.
    fn open_shown_schemas(
        &mut self,
        id: &ConnectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        self.open_dialog(Some(id.clone()), window, cx);
        if let Some((dialog, _)) = &self.dialog {
            dialog.update(cx, |dialog, cx| dialog.reveal_shown_schemas(cx));
        }
    }

    /// Asks, then deletes connection `id`: its saved settings, its keychain
    /// secrets, its session and its tabs, with any pending edits in them.
    fn confirm_delete(&mut self, id: &ConnectionId, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let Some(name) = self
            .state
            .connections
            .read(cx)
            .get(id)
            .map(|connection| connection.name.clone())
        else {
            return;
        };
        let tabs = self
            .tabs
            .iter()
            .filter(|tab| tab.target.connection() == id)
            .count();
        let edits: usize = self
            .tabs
            .iter()
            .filter(|tab| tab.target.connection() == id)
            .map(|tab| tab.body.pending_edits(cx))
            .sum();
        let mut detail = String::from(
            "Its settings and the secrets saved in the OS keychain are removed. \
             This cannot be undone.",
        );
        if tabs > 0 {
            detail.push_str(&format!(
                " Its {tabs} open {} close",
                if tabs == 1 { "tab" } else { "tabs" }
            ));
            if edits > 0 {
                detail.push_str(&format!(
                    ", dropping {edits} {} that wait for Review & apply",
                    if edits == 1 { "change" } else { "changes" }
                ));
            }
            detail.push('.');
        }
        let shell = cx.entity().downgrade();
        let id = id.clone();
        discard::confirm(
            Discard {
                title: format!("Delete {name}?").into(),
                detail: detail.into(),
                action: "Delete connection",
            },
            window,
            cx,
            move |_, cx| {
                shell
                    .update(cx, |shell, cx| shell.delete_connection(&id, cx))
                    .ok();
            },
        );
    }

    fn delete_connection(&mut self, id: &ConnectionId, cx: &mut Context<Self>) {
        let deleted = self
            .state
            .connections
            .update(cx, |connections, cx| connections.delete(id, cx));
        if deleted.is_ok() {
            self.disconnect(id, cx);
            self.trees.remove(id);
            self.close_tabs_of(id, cx);
            cx.notify();
        }
    }

    fn active_connection<'a>(&self, cx: &'a App) -> Option<&'a Connection> {
        self.state.connections.read(cx).get(self.active.as_ref()?)
    }
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        v_flex()
            .id("shell")
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(
                cx.listener(|this, _: &NewQuery, window, cx| this.open_new_query(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &OpenSettings, window, cx| this.open_settings(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &OpenQuickOpen, window, cx| this.open_quick_open(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &RefreshTab, window, cx| this.refresh_active_tab(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &CloseTab, window, cx| this.close_active_tab(window, cx)),
            )
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.cycle_tab(1, window, cx)))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| this.cycle_tab(-1, window, cx)))
            .on_action(cx.listener(|this, _: &ReopenClosedTab, window, cx| {
                this.reopen_closed_tab(window, cx)
            }))
            .relative()
            .size_full()
            .bg(palette.background)
            .text_color(palette.text)
            .text_size(px(13.))
            .child(self.render_title_bar(&palette, cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(self.render_rail(&palette, cx))
                    .child(
                        div().flex_1().min_w_0().h_full().child(
                            h_resizable("shell-split")
                                .child(
                                    resizable_panel()
                                        .size(px(264.))
                                        .size_range(px(180.)..px(480.))
                                        .child(self.render_sidebar(&palette, cx)),
                                )
                                .child(resizable_panel().child(self.render_main(&palette, cx))),
                        ),
                    ),
            )
            .child(self.render_status_bar(&palette, cx))
            .child(wake_mouse_for_file_drags())
            .child(
                div()
                    .absolute()
                    .right(px(16.))
                    .bottom(px(40.))
                    .child(self.state.activity.clone()),
            )
    }
}

impl Shell {
    fn render_title_bar(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let crumbs = self.breadcrumb(cx);
        TitleBar::new().child(
            h_flex()
                .gap_3()
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .child("krust"),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette.muted)
                        .child(crumbs.join("  /  ")),
                ),
        )
    }

    /// The title bar's path: the active connection, its database, and the
    /// active tab when it belongs to that connection.
    pub fn breadcrumb(&self, cx: &App) -> Vec<SharedString> {
        let mut crumbs: Vec<SharedString> = Vec::new();
        if let Some(connection) = self.active_connection(cx) {
            crumbs.push(connection.name.clone().into());
            if let ConnectionConfig::Postgres(sql) | ConnectionConfig::MariaDb(sql) =
                &connection.config
                && let Some(database) = &sql.database
            {
                crumbs.push(database.clone().into());
            }
            if let Some(tab) = self.active_tab.and_then(|index| self.tabs.get(index))
                && tab.target.connection() == &connection.id
            {
                crumbs.push(tab.target.path());
            }
        }
        crumbs
    }

    fn render_rail(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let shell = cx.entity().downgrade();
        let connections = self.state.connections.read(cx).list();
        let sessions = self.state.sessions.read(cx);
        v_flex()
            .id("rail")
            .w(px(48.))
            .h_full()
            .flex_none()
            .py_2()
            .gap(px(6.))
            .items_center()
            .bg(palette.panel)
            .border_r_1()
            .border_color(palette.border)
            .children(connections.iter().map(|connection| {
                let active = self.active.as_ref() == Some(&connection.id);
                let dot = match sessions.state(&connection.id) {
                    Some(SessionState::Open(_)) => Some(palette.success),
                    Some(SessionState::Connecting { .. } | SessionState::TrustHostKey(_)) => {
                        Some(palette.warning)
                    }
                    Some(SessionState::Failed(_)) => Some(palette.danger),
                    None => None,
                };
                let tooltip: SharedString = if connection.production {
                    format!("{} · Production", connection.name).into()
                } else {
                    connection.name.clone().into()
                };
                let id = connection.id.clone();
                div()
                    .relative()
                    .w_full()
                    .flex()
                    .justify_center()
                    .when(active, |slot| {
                        slot.child(
                            div()
                                .absolute()
                                .left_0()
                                .top(px(8.))
                                .w(px(2.))
                                .h(px(16.))
                                .bg(palette.accent),
                        )
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "rail:{}",
                                connection.id.as_str()
                            )))
                            .test_support()
                            // One connection is active at a time, like a tab list.
                            .role(Role::Tab)
                            .aria_label(connection.name.clone())
                            .aria_selected(active)
                            .relative()
                            .size(px(32.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .border_1()
                            .border_color(if connection.production {
                                palette.danger.opacity(0.7)
                            } else {
                                transparent_black()
                            })
                            .when(active, |button| button.bg(palette.elevated))
                            .hover(|button| button.bg(palette.elevated))
                            .tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(tooltip.clone())
                                    .build(window, cx)
                            })
                            .child(
                                lucide(&connection.icon)
                                    .size(px(16.))
                                    .text_color(connection_color(connection.color)),
                            )
                            .when_some(dot, |button, color| {
                                button.child(
                                    div()
                                        .absolute()
                                        .right(px(2.))
                                        .bottom(px(2.))
                                        .size(px(6.))
                                        .rounded_full()
                                        .border_1()
                                        .border_color(palette.panel)
                                        .bg(color),
                                )
                            })
                            .on_click({
                                let id = id.clone();
                                cx.listener(move |this, _, _, cx| this.activate(id.clone(), cx))
                            })
                            .context_menu({
                                let shell = shell.clone();
                                move |menu, _, cx| {
                                    menus::connection_menu(menu, shell.clone(), id.clone(), cx)
                                }
                            }),
                    )
            }))
            .when(!connections.is_empty(), |rail| {
                rail.child(div().w(px(20.)).h(px(1.)).my_1().bg(palette.border))
            })
            .child(
                Button::new("add-connection")
                    .ghost()
                    .icon(lucide("plus"))
                    .tooltip("New connection")
                    .accessibility_label("New connection")
                    .disabled(self.state.connections.read(cx).load_error().is_some())
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_dialog(None, window, cx)),
                    ),
            )
            .child(div().flex_1())
            .child({
                #[cfg(target_os = "macos")]
                let tip = "Quick open (Cmd+P)";
                #[cfg(not(target_os = "macos"))]
                let tip = "Quick open (Ctrl+P)";
                Button::new("open-quick-open")
                    .ghost()
                    .icon(lucide("search"))
                    .tooltip(tip)
                    .accessibility_label("Quick open")
                    .on_click(cx.listener(|this, _, window, cx| this.open_quick_open(window, cx)))
            })
            .child({
                #[cfg(target_os = "macos")]
                let tip = "Settings (Cmd+,)";
                #[cfg(not(target_os = "macos"))]
                let tip = "Settings (Ctrl+,)";
                Button::new("open-settings")
                    .ghost()
                    .icon(lucide("settings"))
                    .tooltip(tip)
                    .accessibility_label("Settings")
                    .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx)))
            })
    }

    fn render_sidebar(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let base = v_flex()
            .id("sidebar")
            .size_full()
            .bg(palette.panel)
            .border_r_1()
            .border_color(palette.border);

        if let Some(error) = self.state.connections.read(cx).load_error() {
            return base
                .p_3()
                .gap_2()
                .child(
                    Label::new("krust could not read your saved connections")
                        .text_color(palette.danger),
                )
                .child(
                    div()
                        .id("store-error")
                        .test_support()
                        .aria_label(error.to_string())
                        .text_size(px(12.))
                        .text_color(palette.muted)
                        .child(error.to_string()),
                )
                .child(
                    div().text_size(px(12.)).text_color(palette.muted).child(
                        "Fix or move the file, then restart krust. krust does not change it.",
                    ),
                )
                .into_any_element();
        }

        let Some(connection) = self.active_connection(cx).cloned() else {
            return base
                .p_4()
                .gap_3()
                .items_center()
                .justify_center()
                .child(div().text_color(palette.muted).child("No connections yet"))
                .child(
                    Button::new("sidebar-add")
                        .label("Add a connection")
                        .small()
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_dialog(None, window, cx)),
                        ),
                )
                .into_any_element();
        };

        let id = connection.id.clone();
        let sessions = self.state.sessions.read(cx);
        let state = sessions.state(&id);
        let open = matches!(state, Some(SessionState::Open(_)));
        let open_sql = sessions.sql(&id).is_some();
        let open_redis = sessions.redis(&id).is_some();
        let reload_tip = if sessions.s3(&id).is_some() {
            "Reload buckets"
        } else {
            "Reload schemas"
        };
        #[cfg(target_os = "macos")]
        let new_query_tip = "New query (Cmd+N)";
        #[cfg(not(target_os = "macos"))]
        let new_query_tip = "New query (Ctrl+N)";
        // Redis shows its database in the selector row under the header, so
        // the header leaves the room to the connection name.
        let database = match &connection.config {
            ConnectionConfig::Postgres(sql) | ConnectionConfig::MariaDb(sql) => {
                sql.database.clone()
            }
            ConnectionConfig::Redis(_) => None,
            ConnectionConfig::S3(s3) => Some(s3.region.clone()),
        };
        let header = h_flex()
            .id("sidebar-header")
            .test_support()
            .h(px(36.))
            .pl_3()
            .pr_1()
            .gap_1()
            .child(
                Label::new(connection.name.clone())
                    .text_size(px(13.))
                    .truncate(),
            )
            .when(connection.production, |header| {
                header.child(production_tag(palette))
            })
            .child(div().flex_1())
            .when_some(database, |header, database| {
                header.child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette.muted)
                        .child(database),
                )
            })
            .when(open_sql, |header| {
                header.child(
                    Button::new("new-query")
                        .ghost()
                        .xsmall()
                        .icon(lucide("terminal"))
                        .tooltip(new_query_tip)
                        .accessibility_label("New query")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_new_query(window, cx)),
                        ),
                )
            })
            .when(open_redis, |header| {
                let new_key_id = id.clone();
                let console_id = id.clone();
                header
                    .child(
                        Button::new("redis-new-key")
                            .ghost()
                            .xsmall()
                            .icon(lucide("plus"))
                            .tooltip("Add new key")
                            .accessibility_label("Add new key")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_new_key_dialog(&new_key_id, window, cx)
                            })),
                    )
                    .child(
                        Button::new("redis-console")
                            .ghost()
                            .xsmall()
                            .icon(lucide("terminal"))
                            .tooltip("Command console")
                            .accessibility_label("Command console")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_redis_console(&console_id, window, cx)
                            })),
                    )
            })
            // Redis reloads its keys from the database row under the header.
            .when(open && !open_redis, |header| {
                let tree = self.trees.get(&id).cloned();
                header.child(
                    Button::new("refresh-tree")
                        .ghost()
                        .xsmall()
                        .icon(lucide("refresh-cw"))
                        .tooltip(reload_tip)
                        .accessibility_label(reload_tip)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            if let Some(tree) = &tree {
                                tree.reload(cx);
                            }
                        })),
                )
            })
            .child({
                let id = id.clone();
                Button::new("edit-connection")
                    .ghost()
                    .xsmall()
                    .icon(lucide("pencil"))
                    .tooltip("Edit connection")
                    .accessibility_label("Edit connection")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_dialog(Some(id.clone()), window, cx)
                    }))
            })
            .when(open, |header| {
                let id = id.clone();
                header.child(
                    Button::new("disconnect")
                        .ghost()
                        .xsmall()
                        .icon(lucide("unplug"))
                        .tooltip("Disconnect")
                        .accessibility_label("Disconnect")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.close(Closing::Connection(id.clone()), window, cx)
                        })),
                )
            });

        let body =
            match state {
                Some(SessionState::Open(_)) => match self.trees.get(&id) {
                    Some(tree) => div()
                        .flex_1()
                        .min_h_0()
                        .child(tree.view())
                        .into_any_element(),
                    None => div().into_any_element(),
                },
                Some(SessionState::Connecting { .. }) => {
                    sidebar_note("Connecting…", palette.muted).into_any_element()
                }
                Some(SessionState::TrustHostKey(key)) => {
                    let key = key.clone();
                    let review_id = id.clone();
                    let cancel_id = id;
                    let message = format!("Unknown SSH host key for {}:{}", key.host, key.port);
                    v_flex()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .child(
                            div()
                                .id("host-key-waiting")
                                .test_support()
                                .aria_label(message.clone())
                                .text_size(px(12.))
                                .text_color(palette.warning)
                                .child(message),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("review-host-key")
                                        .label("Review host key")
                                        .small()
                                        .primary()
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.prompt_host_key(
                                                review_id.clone(),
                                                key.clone(),
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("cancel-host-key")
                                        .label("Cancel")
                                        .small()
                                        .ghost()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.state.sessions.update(cx, |sessions, cx| {
                                                sessions.fail(
                                                    cancel_id.clone(),
                                                    "SSH host key was not trusted".into(),
                                                    cx,
                                                );
                                            });
                                        })),
                                ),
                        )
                        .into_any_element()
                }
                Some(SessionState::Failed(error)) => {
                    v_flex()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .child(
                            div()
                                .id("connect-error")
                                .test_support()
                                .aria_label(SharedString::from(error.clone()))
                                .text_size(px(12.))
                                .text_color(palette.danger)
                                .child(error.clone()),
                        )
                        .child(Button::new("retry").label("Try again").small().on_click(
                            cx.listener(move |this, _, _, cx| this.activate(id.clone(), cx)),
                        ))
                        .into_any_element()
                }
                None => {
                    v_flex()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(palette.muted)
                                .child("Not connected"),
                        )
                        .child(Button::new("connect").label("Connect").small().on_click(
                            cx.listener(move |this, _, _, cx| this.activate(id.clone(), cx)),
                        ))
                        .into_any_element()
                }
            };
        let header = header.context_menu({
            let shell = cx.entity().downgrade();
            let id = connection.id.clone();
            move |menu, _, cx| menus::connection_menu(menu, shell.clone(), id.clone(), cx)
        });
        base.child(header).child(body).into_any_element()
    }

    fn render_main(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        if self.tabs.is_empty() {
            let empty = self.state.connections.read(cx).list().is_empty();
            let active_sql_open = self
                .active
                .as_ref()
                .is_some_and(|id| self.state.sessions.read(cx).sql(id).is_some());
            let active_redis_id = self.active.as_ref().and_then(|id| {
                self.state
                    .sessions
                    .read(cx)
                    .redis(id)
                    .is_some()
                    .then(|| id.clone())
            });
            return v_flex()
                .id("welcome")
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .bg(palette.background)
                .when(empty, |welcome| {
                    welcome
                        .child(
                            Label::new("krust")
                                .text_2xl()
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                        .child(
                            Label::new(format!("v{}", krust_core::VERSION))
                                .text_sm()
                                .text_color(palette.muted),
                        )
                        .child(
                            div().pt_3().child(
                                Button::new("welcome-add")
                                    .label("Add a connection")
                                    .primary()
                                    .small()
                                    .disabled(
                                        self.state.connections.read(cx).load_error().is_some(),
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_dialog(None, window, cx)
                                    })),
                            ),
                        )
                })
                .when(!empty, |welcome| {
                    welcome
                        .child(
                            Label::new(if active_sql_open {
                                "Open a table from the tree, or start a new query."
                            } else if active_redis_id.is_some() {
                                "Open a key from the tree, or open the command console."
                            } else {
                                "Open a table from the tree."
                            })
                            .text_color(palette.muted),
                        )
                        .when(active_sql_open, |welcome| {
                            welcome.child(
                                div().pt_2().child(
                                    Button::new("welcome-new-query")
                                        .label("New query")
                                        .primary()
                                        .small()
                                        .icon(lucide("terminal"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_new_query(window, cx)
                                        })),
                                ),
                            )
                        })
                        .when_some(active_redis_id, |welcome, redis_id| {
                            let console_id = redis_id.clone();
                            welcome.child(
                                h_flex()
                                    .pt_2()
                                    .gap_2()
                                    .child(
                                        Button::new("welcome-redis-console")
                                            .label("Open console")
                                            .primary()
                                            .small()
                                            .icon(lucide("terminal"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.open_redis_console(&console_id, window, cx)
                                            })),
                                    )
                                    .child(
                                        Button::new("welcome-redis-new-key")
                                            .label("Add new key")
                                            .small()
                                            .icon(lucide("plus"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.open_new_key_dialog(&redis_id, window, cx)
                                            })),
                                    ),
                            )
                        })
                })
                .into_any_element();
        }
        let active = self.active_tab.unwrap_or(0);
        let shell = cx.entity().downgrade();
        let connections = self.state.connections.read(cx);
        v_flex()
            .size_full()
            .min_w_0()
            .child(
                div()
                    .h(px(34.))
                    .flex_none()
                    .relative()
                    .bg(palette.panel)
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        h_flex()
                            .id("tab-strip")
                            .test_support()
                            .absolute()
                            .inset_0()
                            .overflow_x_scroll()
                            .track_scroll(&self.tab_scroll)
                            .children(self.tabs.iter().enumerate().map(|(index, tab)| {
                                let selected = index == active;
                                let color = connections
                                    .get(tab.target.connection())
                                    .map_or(palette.muted, |c| connection_color(c.color));
                                h_flex()
                                    .id(SharedString::from(format!("tab:{}", tab.target.path())))
                                    .test_support()
                                    .role(Role::Tab)
                                    .aria_label(tab.target.title())
                                    .aria_selected(selected)
                                    .h_full()
                                    .pl_3()
                                    .pr_1()
                                    .gap_2()
                                    .flex_none()
                                    .cursor_pointer()
                                    .border_r_1()
                                    .border_color(palette.border)
                                    .text_size(px(12.))
                                    .relative()
                                    .when(selected, |tab| {
                                        tab.bg(palette.background).text_color(palette.text).child(
                                            div()
                                                .absolute()
                                                .top_0()
                                                .left_0()
                                                .right_0()
                                                .h(px(2.))
                                                .bg(palette.accent),
                                        )
                                    })
                                    .when(!selected, |tab| tab.text_color(palette.muted))
                                    .child(
                                        lucide(tab.target.icon()).size(px(13.)).text_color(
                                            if selected { color } else { palette.muted },
                                        ),
                                    )
                                    .child(tab.target.title())
                                    .child({
                                        let target = tab.target.clone();
                                        Button::new(SharedString::from(format!(
                                            "tab-close:{}",
                                            tab.target.path()
                                        )))
                                        .ghost()
                                        .xsmall()
                                        .icon(lucide("x"))
                                        .tooltip("Close")
                                        .accessibility_label("Close tab")
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.close(
                                                    Closing::Tabs(vec![target.clone()]),
                                                    window,
                                                    cx,
                                                )
                                            }),
                                        )
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        // The tab on screen until now may hold
                                        // the keyboard, and it goes away.
                                        window.focus(&this.focus_handle, cx);
                                        this.focus_tab(index);
                                        this.focus_shown(window, cx);
                                        cx.notify();
                                    }))
                                    .context_menu({
                                        let shell = shell.clone();
                                        let target = tab.target.clone();
                                        move |menu, _, cx| {
                                            menus::tab_menu(menu, shell.clone(), target.clone(), cx)
                                        }
                                    })
                            })),
                    ),
            )
            // The tab fills the space left over, whatever its content's
            // natural width: an absolute child adds nothing to the min-content
            // size, so a wide grid cannot push the main area past the window.
            .child(
                div().flex_1().min_h_0().relative().child(
                    div()
                        .absolute()
                        .inset_0()
                        .child(self.tabs[active].body.view()),
                ),
            )
            .into_any_element()
    }

    fn render_status_bar(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let (dot, text, production): (Hsla, SharedString, bool) = match self.active_connection(cx) {
            None => (palette.muted, "No connection".into(), false),
            Some(connection) => {
                let route = if connection.config.ssh().is_some() {
                    "via SSH"
                } else {
                    "direct"
                };
                let (dot, text) = match self.state.sessions.read(cx).state(&connection.id) {
                    Some(SessionState::Open(connected)) => (
                        palette.success,
                        format!("{}  ·  {}  ·  {route}", connected.server, connection.name),
                    ),
                    Some(SessionState::Connecting { .. }) => (
                        palette.warning,
                        format!("Connecting to {}…", connection.name),
                    ),
                    Some(SessionState::TrustHostKey(_)) => (
                        palette.warning,
                        format!("{}  ·  waiting to trust SSH host key", connection.name),
                    ),
                    Some(SessionState::Failed(_)) => (
                        palette.danger,
                        format!("{}  ·  connection failed", connection.name),
                    ),
                    None => (
                        palette.muted,
                        format!("{}  ·  not connected", connection.name),
                    ),
                };
                (dot, text.into(), connection.production)
            }
        };
        h_flex()
            .id("status-bar")
            .h(px(24.))
            .flex_none()
            .px_3()
            .gap_2()
            .bg(palette.panel)
            .border_t_1()
            .border_color(palette.border)
            .text_size(px(11.))
            .text_color(palette.muted)
            .child(div().size(px(6.)).rounded_full().bg(dot))
            .child(
                div()
                    .id("status-connection")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .child(Label::new(text).text_color(palette.muted)),
            )
            .when(production, |bar| bar.child(production_tag(palette)))
            .child(div().flex_1())
            .when_some(self.state.update.read(cx).clone(), |bar, release| {
                let text: SharedString = format!("Update available: v{}", release.version).into();
                bar.child(
                    div()
                        .id("status-update")
                        .test_support()
                        .role(Role::Link)
                        .aria_label(text.clone())
                        .cursor_pointer()
                        .tooltip(|window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new("Open the release page")
                                .build(window, cx)
                        })
                        .child(Label::new(text).text_color(palette.accent))
                        .on_click(move |_, _, cx| cx.open_url(&release.page)),
                )
            })
            .child(Label::new(format!("krust v{}", krust_core::VERSION)).text_color(palette.muted))
    }
}

/// Lets a file drag from another app land after the user typed.
///
/// GPUI hovers nothing once a key is pressed, until the mouse moves, and a
/// drag from outside does not count as a move: the drop hits no element and
/// the files are lost. The first step of such a drag sends the move.
fn wake_mouse_for_file_drags() -> impl IntoElement {
    canvas(
        |_, _, _| {},
        |_, _, window, _| {
            window.on_mouse_event(|event: &MouseMoveEvent, phase, window, cx| {
                if phase.capture() && window.last_input_was_keyboard() && cx.has_active_drag() {
                    let event = event.clone();
                    window.defer(cx, move |window, cx| {
                        window.dispatch_event(PlatformInput::MouseMove(event), cx);
                    });
                }
            });
        },
    )
    .absolute()
    .size_0()
}

pub(crate) fn production_tag(palette: &Palette) -> impl IntoElement {
    div()
        .px_1()
        .rounded(px(3.))
        .bg(palette.danger.opacity(0.16))
        .child(
            Label::new("Production")
                .text_size(px(10.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.danger),
        )
}

/// `a`, `a and b`, or `a, b and c`.
fn and_list<'a>(items: impl Iterator<Item = &'a str>) -> String {
    let items: Vec<&str> = items.collect();
    match items.split_last() {
        None => String::new(),
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

fn sidebar_note(text: &'static str, color: Hsla) -> impl IntoElement {
    div()
        .px_3()
        .py_2()
        .text_size(px(12.))
        .text_color(color)
        .child(text)
}
