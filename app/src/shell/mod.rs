//! A krust window: a rail with one button per connection, the object tree
//! of the active connection, the panes with the tabs, and a status bar. See
//! "Shell" in the UI spec.

pub(crate) mod discard;
mod menus;
pub(crate) mod opened_dialog;
mod panes;
mod rename;
pub mod tabs;
pub mod tree;
pub mod windows;
mod workspace;

use std::{collections::HashMap, path::PathBuf, rc::Rc, time::Duration};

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
    layout::{Layout, PaneId, Side, TabAt},
    model::{Connection, ConnectionConfig, ConnectionId},
    sql::{TableKind, TableRef, ddl::SchemaChange},
    ssh::{HostKey, KNOWN_HOSTS_ENV, KnownHosts},
    workspace::{MAIN_WINDOW, SavedBounds},
};

use self::{
    discard::Discard,
    panes::{Dragging, PaneFocus},
    rename::RenameDialog,
    tabs::{Content, Tab, TabBody, TabTarget, tab_body},
    tree::{ObjectTree, TreeEvent},
    windows::OpenWindow,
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
        structure::review::{ReviewEvent, ReviewSql, Running, Source, open_review_sql},
        turn::Work,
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
        SplitRight,
    ]
);

const CONTEXT: &str = "Shell";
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
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-\\", SplitRight, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-\\", SplitRight, Some(CONTEXT)),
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

pub struct Shell {
    state: AppState,
    number: u32,
    focus_handle: FocusHandle,
    /// The connection whose tree the sidebar shows.
    active: Option<ConnectionId>,
    trees: HashMap<ConnectionId, SidebarTree>,
    /// Every tab, in its pane. The tabs of a closed connection wait there
    /// off screen.
    layout: Layout<Tab>,
    /// Counts tabs as they are shown, for [`Tab::shown`].
    shown: u64,
    pane_focus: HashMap<PaneId, PaneFocus>,
    /// Scrolls each tab strip so its shown tab is in view.
    pane_scroll: HashMap<PaneId, ScrollHandle>,
    dragging: Option<Dragging>,
    /// Tabs that came from another window and were not drawn here yet. See
    /// [`TabBody::claim`].
    unclaimed: Vec<TabTarget>,
    /// A workspace save that waits for a pause in SQL edits, per connection.
    /// Replacing or removing one cancels it.
    pending_saves: HashMap<ConnectionId, Task<()>>,
    pending_layout_save: Option<Task<()>>,
    /// Where this window is, unless it is the main one, which opens centered.
    bounds: Option<SavedBounds>,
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
    /// So does a connect with changed settings.
    Reconnect(ConnectionId),
    /// And a delete from the open connection dialog.
    Delete(ConnectionId),
    Window,
}

impl Closing {
    fn closes(&self, tab: &TabTarget) -> bool {
        match self {
            Self::Tabs(targets) => targets.contains(tab),
            Self::Connection(id) | Self::Reconnect(id) | Self::Delete(id) => tab.connection() == id,
            Self::Window => true,
        }
    }
}

impl Shell {
    /// The shell of window `number`, with the tabs it had open last time
    /// waiting for their connections.
    pub fn new(state: AppState, number: u32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let shell = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            shell
                .update(cx, |shell, cx| {
                    let close = shell.may_close(&Closing::Window, window, cx);
                    if close {
                        shell.leave(cx);
                    }
                    close
                })
                .unwrap_or(true)
        });
        if number != MAIN_WINDOW {
            window.set_window_title(&format!("krust · Window {number}"));
        }
        let focus_handle = cx.focus_handle();
        let subscriptions = vec![
            cx.observe_in(
                &state.connections,
                window,
                |this, connections, window, cx| {
                    // Keep the active connection when it still exists.
                    let list = connections.read(cx).list();
                    let exists = |id: &ConnectionId| list.iter().any(|c| &c.id == id);
                    let active = this
                        .active
                        .clone()
                        .filter(exists)
                        .or_else(|| list.first().map(|c| c.id.clone()));
                    let mut gone: Vec<ConnectionId> = Vec::new();
                    for tab in this.layout.tabs() {
                        let id = tab.target.connection();
                        if !exists(id) && !gone.contains(id) {
                            gone.push(id.clone());
                        }
                    }
                    this.active = active;
                    for id in gone {
                        this.close_tabs_of(&id, window, cx);
                    }
                    cx.notify();
                },
            ),
            cx.observe(&state.sessions, |_, _, cx| cx.notify()),
            cx.subscribe_in(&state.sessions, window, Self::on_session_event),
            cx.observe(&state.update, |_, _, cx| cx.notify()),
            cx.observe_window_bounds(window, |this, window, cx| {
                if !this.is_main() {
                    this.note_bounds(window);
                    this.save_layout_soon(cx);
                }
            }),
            // A click on something that takes no keyboard, such as the
            // sidebar, focuses the shell. The table on screen still draws
            // its selected cell, so its keys must keep working.
            cx.on_focus(&focus_handle, window, |this, window, cx| {
                this.focus_shown_table(window, cx);
            }),
            Self::watch_escape(cx),
            cx.on_release({
                let shell = cx.entity_id();
                move |this, cx| {
                    this.state
                        .windows
                        .update(cx, |windows, _| windows.remove(shell));
                }
            }),
        ];
        window.focus(&focus_handle, cx);
        let this = OpenWindow::new(number, window.window_handle(), cx.weak_entity());
        state.windows.update(cx, |windows, _| windows.add(this));
        let mut shell = Self {
            state,
            number,
            focus_handle,
            active: None,
            trees: HashMap::new(),
            layout: Layout::default(),
            shown: 0,
            pane_focus: HashMap::new(),
            pane_scroll: HashMap::new(),
            dragging: None,
            unclaimed: Vec::new(),
            pending_saves: HashMap::new(),
            pending_layout_save: None,
            bounds: None,
            dialog: None,
            new_key_dialog: None,
            quick_open_dialog: None,
            rename_dialog: None,
            table_review: None,
            key_delete_dialog: None,
            _subscriptions: subscriptions,
        };
        if !shell.is_main() {
            shell.note_bounds(window);
        }
        shell.load_layout(cx);
        for id in shell.state.sessions.read(cx).open() {
            shell.open_tree(&id, window, cx);
            shell.wake_tabs(&id, false, window, cx);
        }
        shell
    }

    fn on_session_event(
        &mut self,
        _: &Entity<crate::sessions::Sessions>,
        event: &SessionEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SessionEvent::Opened(id) => {
                self.open_tree(id, window, cx);
                let in_dialog = window.has_active_dialog(cx);
                self.wake_tabs(id, in_dialog, window, cx);
            }
            SessionEvent::UnknownHostKey(id, key) => {
                // Every window hears of it; one of them asks.
                if self.state.windows.read(cx).connects(id) == Some(self.number) {
                    self.prompt_host_key(id.clone(), key.clone(), window, cx);
                }
            }
            SessionEvent::Closed(id) => {
                self.state
                    .activity
                    .update(cx, |activity, cx| activity.cancel_all(Some(id), cx));
                self.close_tabs_of(id, window, cx);
            }
        }
        cx.notify();
    }

    /// Builds the sidebar tree of connection `id`, whose session is open.
    fn open_tree(&mut self, id: &ConnectionId, window: &mut Window, cx: &mut Context<Self>) {
        let sessions = self.state.sessions.clone();
        if let Some(driver) = sessions.read(cx).sql(id) {
            // Postgres opens `public`. MariaDB opens the connection's
            // database, which is a schema there.
            let (open, shown) = match self.state.connections.read(cx).get(id).map(|c| &c.config) {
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
                        this.redis_db_changed(&connection, *db, window, cx);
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
        let number = self.number;
        self.state
            .windows
            .update(cx, |windows, _| windows.connecting(id, number));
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
        // Every window closes its tabs as it hears of this.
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
        let events = cx.subscribe_in(&dialog, window, |this, _, event, window, cx| match event {
            // A saved change takes effect on the next connect, which waits
            // when it would drop pending edits.
            DialogEvent::Saved(id) => this.close(Closing::Reconnect(id.clone()), window, cx),
            DialogEvent::Delete(id) => this.close(Closing::Delete(id.clone()), window, cx),
            DialogEvent::Deleted(id) => {
                this.close_tabs_of(id, window, cx);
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
        if let Some(body) = self.active_body() {
            body.refresh(window, cx);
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
        self.open_tab_then(target, window, cx, |body, window, cx| {
            if let TabBody::Table(browser) = body {
                browser.update(cx, |browser, cx| browser.focus_column(column, window, cx));
            }
        });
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
            .active_tab()
            .and_then(|tab| Some((&tab.target, tab.body()?)))
            .map(|tab| match tab {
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
            can_split: self.layout.can_split(self.layout.focused()),
        }
    }

    /// The schema a New table from the palette goes in: the active tab's,
    /// when it shows a table of the active connection, else the sidebar's.
    fn new_table_schema(&self, cx: &App) -> Option<String> {
        let id = self.active.as_ref()?;
        match self.active_tab().map(|tab| &tab.target) {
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
            (Run::CloseTab, _) => self.close_active_tab(window, cx),
            (Run::SplitRight, _) => self.split_active(Side::Right, window, cx),
            (Run::SplitDown, _) => self.split_active(Side::Down, window, cx),
            (Run::MoveToNewWindow, _) => {
                if let Some(target) = self.active_tab().map(|tab| tab.target.clone()) {
                    self.move_to_new_window(&target, window, cx);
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
        let number = self
            .state
            .windows
            .update(cx, |windows, _| windows.next_query(&id));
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
        let last = |shell: &Self| {
            shell
                .layout
                .tabs()
                .filter_map(|tab| match &tab.target {
                    TabTarget::NewTable {
                        connection, number, ..
                    } if connection == id => Some(*number),
                    _ => None,
                })
                .max()
        };
        let number = self
            .in_all_windows(cx, last)
            .into_iter()
            .flatten()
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
        let tab = self
            .layout
            .position(|tab| matches!(tab.body(), Some(TabBody::Table(body)) if body == browser));
        if let Some(tab) = tab.and_then(|at| self.layout.get_mut(at)) {
            tab.target = target;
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
        let target = TabTarget::Table {
            connection: id.clone(),
            table: table.clone(),
        };
        let windows = self.state.windows.clone();
        let running: Running = Rc::new(move |cx| {
            let mut shells = windows.read(cx).open().iter().filter_map(OpenWindow::shell);
            shells.find_map(|shell| shell.read(cx).applying(&target, cx))
        });
        let source = if rename {
            let current = table.name.clone();
            let name = cx.new(|cx| {
                gpui_kit::component::input::InputState::new(window, cx)
                    .placeholder("New name")
                    .default_value(current)
            });
            Source::Rename(name, running)
        } else {
            Source::Drop(running)
        };
        let review = open_review_sql(source, driver, table.clone(), name, production, window, cx);
        let (connection, table) = (id.clone(), table.clone());
        let applied = cx.subscribe_in(
            &review,
            window,
            move |this, _, event: &ReviewEvent, window, cx| {
                let ReviewEvent::Applied(changes) = event;
                let (connection, table, changes) =
                    (connection.clone(), table.clone(), changes.clone());
                this.in_every_window(window, cx, move |this, window, cx| {
                    this.table_changed(&connection, &table, &changes, window, cx)
                });
            },
        );
        self.table_review = Some((review, applied));
    }

    /// The apply that runs in this window's tab of the table `target`.
    fn applying(&self, target: &TabTarget, cx: &App) -> Option<Work> {
        let tab = self.layout.get(self.position(target)?)?;
        match tab.body()? {
            TabBody::Table(browser) => browser.read(cx).applying(cx),
            _ => None,
        }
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
                    if let Some(at) = self.position(&old)
                        && let Some(tab) = self.layout.get_mut(at)
                    {
                        tab.target = target;
                        if let Some(TabBody::Table(browser)) = tab.body() {
                            browser.update(cx, |browser, cx| browser.retarget(renamed, window, cx));
                        }
                    }
                }
                SchemaChange::DropTable => self.remove_tabs(std::slice::from_ref(&old), window, cx),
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
        self.open_tab_then(target, window, cx, |body, window, cx| {
            if let TabBody::Table(browser) = body {
                browser.update(cx, |browser, cx| {
                    browser.set_view(View::Structure, window, cx)
                });
            }
        });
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
        let events = cx.subscribe_in(
            &dialog,
            window,
            move |this, _, event: &ProdDeleteEvent, window, cx| {
                let ProdDeleteEvent::Deleted = event;
                this.key_deleted(&connection, database, &key, window, cx);
            },
        );
        self.key_delete_dialog = Some((dialog, events));
    }

    /// `key` is gone: in every window its tab closes and it leaves the tree.
    fn key_deleted(
        &mut self,
        id: &ConnectionId,
        database: u16,
        key: &krust_core::redis::RedisKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (id, key) = (id.clone(), key.clone());
        self.in_every_window(window, cx, move |this, window, cx| {
            let tab = TabTarget::RedisKey {
                connection: id.clone(),
                database,
                key: key.clone(),
            };
            this.remove_tabs(&[tab], window, cx);
            if let Some(SidebarTree::Redis(tree)) = this.trees.get(&id) {
                tree.update(cx, |tree, cx| tree.remove_key(database, &key, cx));
            }
        });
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
            let (id, database, key) = (connection.clone(), *database, key.clone());
            this.in_every_window(window, cx, {
                let key = key.clone();
                move |this, _, cx| {
                    if let Some(SidebarTree::Redis(tree)) = this.trees.get(&id) {
                        tree.update(cx, |tree, cx| tree.insert_key(database, key.clone(), cx));
                    }
                }
            });
            this.open_tab(
                TabTarget::RedisKey {
                    connection: connection.clone(),
                    database,
                    key,
                },
                window,
                cx,
            );
        });
        self.new_key_dialog = Some((dialog, events));
    }

    /// Connection `id` selected database `new_db`. Every window works on its
    /// one session, so all of them go along.
    fn redis_db_changed(
        &mut self,
        id: &ConnectionId,
        new_db: u16,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = id.clone();
        self.in_every_window(window, cx, move |this, window, cx| {
            this.keep_keyboard(window, cx, |this, cx| this.follow_redis_db(&id, new_db, cx))
        });
    }

    fn follow_redis_db(&mut self, id: &ConnectionId, new_db: u16, cx: &mut Context<Self>) {
        if let Some(SidebarTree::Redis(tree)) = self.trees.get(id)
            && tree.read(cx).database() != new_db
        {
            tree.update(cx, |tree, cx| tree.sync_database(new_db, cx));
        }
        let elsewhere = |tab: &Tab| {
            tab.body().is_some()
                && matches!(
                    &tab.target,
                    TabTarget::RedisKey {
                        connection,
                        database,
                        ..
                    } if connection == id && *database != new_db
                )
        };
        while let Some(at) = self.layout.position(elsewhere) {
            self.layout.remove(at);
        }
        self.save_workspace(id, cx);
        cx.notify();
    }

    /// What the open tabs show, pane by pane in strip order.
    pub fn tab_targets(&self) -> Vec<TabTarget> {
        self.open_tabs()
            .map(|(tab, _)| tab.target.clone())
            .collect()
    }

    /// The tabs on the strips, with their views.
    fn open_tabs(&self) -> impl Iterator<Item = (&Tab, &TabBody)> {
        self.layout
            .tabs()
            .filter_map(|tab| Some((tab, tab.body()?)))
    }

    /// The place of the tab of `target`, on a strip or waiting for its
    /// connection.
    fn position(&self, target: &TabTarget) -> Option<TabAt> {
        self.layout.position(|tab| &tab.target == target)
    }

    fn open_position(&self, target: &TabTarget) -> Option<TabAt> {
        self.layout
            .position(|tab| &tab.target == target && tab.body().is_some())
    }

    /// The shown tab of the focused pane. The sidebar, the breadcrumb, the
    /// status bar and every shortcut follow it.
    fn active_tab(&self) -> Option<&Tab> {
        self.layout.get(self.layout.active()?)
    }

    fn active_body(&self) -> Option<&TabBody> {
        self.active_tab()?.body()
    }

    fn sql_tree(&self, id: &ConnectionId) -> Option<Entity<ObjectTree>> {
        match self.trees.get(id) {
            Some(SidebarTree::Sql(tree)) => Some(tree.clone()),
            _ => None,
        }
    }

    /// The currently active tab's [`SqlEditor`], if the active tab is a query tab.
    pub fn active_sql_editor(&self) -> Option<Entity<SqlEditor>> {
        match self.active_body()? {
            TabBody::Query(editor) => Some(editor.clone()),
            TabBody::Table(_)
            | TabBody::RedisKey(_)
            | TabBody::RedisConsole(_)
            | TabBody::S3Folder(_) => None,
        }
    }

    /// The currently active tab's [`TableBrowser`], if the active tab is a table tab.
    pub fn active_table_browser(&self) -> Option<Entity<TableBrowser>> {
        match self.active_body()? {
            TabBody::Table(browser) => Some(browser.clone()),
            TabBody::Query(_)
            | TabBody::RedisKey(_)
            | TabBody::RedisConsole(_)
            | TabBody::S3Folder(_) => None,
        }
    }

    /// The currently active tab's [`RedisKeyView`], if the active tab is a Redis key tab.
    pub fn active_redis_key_view(&self) -> Option<Entity<RedisKeyView>> {
        match self.active_body()? {
            TabBody::RedisKey(view) => Some(view.clone()),
            TabBody::Table(_)
            | TabBody::Query(_)
            | TabBody::RedisConsole(_)
            | TabBody::S3Folder(_) => None,
        }
    }

    /// The currently active tab's [`S3Browser`], if the active tab is an S3 folder.
    pub fn active_s3_browser(&self) -> Option<Entity<S3Browser>> {
        match self.active_body()? {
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
            .active_tab()
            .filter(|tab| tab.target.connection() == id)
            .and_then(|_| self.active_s3_browser());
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
        let Some(at) = self
            .layout
            .position(|tab| matches!(tab.body(), Some(TabBody::S3Folder(body)) if body == browser))
        else {
            return;
        };
        let Some(connection) = self
            .layout
            .get(at)
            .map(|tab| tab.target.connection().clone())
        else {
            return;
        };
        let target = TabTarget::S3Folder {
            connection: connection.clone(),
            place: place.clone(),
        };
        if self.open_position(&target).is_some() || self.window_of(&target, cx).is_some() {
            return self.open_tab(target, window, cx);
        }
        if let Some(tab) = self.layout.get_mut(at) {
            tab.target = target;
        }
        browser.update(cx, |browser, cx| browser.show(place, window, cx));
        self.focus_tab(at);
        self.focus_shown(window, cx);
        self.save_workspace(&connection, cx);
        cx.notify();
    }

    /// Goes to the tab of `target`, in whichever window has it, or opens it
    /// in the focused pane.
    fn open_tab(&mut self, target: TabTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.open_tab_then(target, window, cx, |_, _, _| {});
    }

    /// [`Shell::open_tab`], then runs `then` on the tab's view.
    fn open_tab_then(
        &mut self,
        target: TabTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&TabBody, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let is_new = self.open_position(&target).is_none();
        if is_new && let Some(other) = self.window_of(&target, cx) {
            return other.update_later(cx, move |shell, window, cx| {
                window.activate_window();
                if !window.has_active_dialog(cx) {
                    shell.open_tab_then(target, window, cx, then);
                }
            });
        }
        let connection = target.connection().clone();
        if let Some(at) = self.show_tab(target, window, cx) {
            if is_new {
                self.save_workspace(&connection, cx);
            }
            if let Some(body) = self.layout.get(at).and_then(Tab::body).cloned() {
                then(&body, window, cx);
            }
        }
        cx.notify();
    }

    /// Makes the tab of `target` active, opening it when it is not open,
    /// and returns its place. `None` when its connection is not open.
    fn show_tab(
        &mut self,
        target: TabTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<TabAt> {
        if let Some(at) = self.open_position(&target) {
            self.show_at(at, window, cx);
            return Some(at);
        }
        let take_shell_focus = !matches!(
            target,
            TabTarget::Query { .. } | TabTarget::NewTable { .. } | TabTarget::RedisConsole { .. }
        ) && self.focus_handle.contains_focused(window, cx);
        let content = self.open_content(&target, window, cx)?;
        let tab = Tab {
            target,
            content,
            shown: 0,
        };
        let at = self.layout.insert(tab, false, self.layout.focused(), None);
        if take_shell_focus {
            window.focus(&self.focus_handle, cx);
        }
        self.focus_tab(at);
        self.mark_s3_folder(cx);
        Some(at)
    }

    /// Shows the open tab at `at` and gives it the keyboard.
    fn show_at(&mut self, at: TabAt, window: &mut Window, cx: &mut Context<Self>) {
        // The tab on screen until now may hold the keyboard, and it goes
        // away.
        if self.layout.active() != Some(at) && self.focus_handle.contains_focused(window, cx) {
            window.focus(&self.focus_handle, cx);
        }
        self.focus_tab(at);
        self.focus_shown(window, cx);
        cx.notify();
    }

    /// Builds the view of `target`. `None` when its connection is not open.
    fn open_content(
        &mut self,
        target: &TabTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Content> {
        let connected = self
            .state
            .sessions
            .read(cx)
            .connected(target.connection())?;
        let body = tab_body(
            target,
            connected,
            self.state.connections.clone(),
            self.state.preferences.clone(),
            self.state.activity.clone(),
            self.sql_tree(target.connection()),
            window,
            cx,
        );
        let _events = self.watch(target, &body, window, cx);
        Some(Content::Open { body, _events })
    }

    /// Acts on what the view of a tab reports, for as long as the tab is in
    /// this window.
    fn watch(
        &self,
        target: &TabTarget,
        body: &TabBody,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        let connection = target.connection().clone();
        match body {
            TabBody::RedisKey(view) => cx.subscribe_in(
                view,
                window,
                move |this, _, event: &RedisKeyEvent, window, cx| {
                    let RedisKeyEvent::Deleted { database, key } = event;
                    this.key_deleted(&connection, *database, key, window, cx);
                },
            ),
            TabBody::RedisConsole(console) => {
                cx.subscribe_in(console, window, move |this, _, event, window, cx| {
                    let ConsoleEvent::DatabaseChanged(new_db) = event;
                    this.redis_db_changed(&connection, *new_db, window, cx);
                })
            }
            TabBody::S3Folder(browser) => cx.subscribe_in(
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
                        let (id, place) = (connection.clone(), place.clone());
                        this.in_every_window(window, cx, move |this, _, cx| {
                            if let Some(SidebarTree::S3(tree)) = this.trees.get(&id) {
                                tree.update(cx, |tree, cx| tree.refresh(&place, cx));
                            }
                        });
                    }
                },
            ),
            TabBody::Query(editor) => cx.subscribe(editor, move |this, _, event, cx| {
                let SqlEditorEvent::SqlChanged = event;
                this.save_tabs_soon(&connection, cx);
            }),
            TabBody::Table(browser) => cx.subscribe_in(
                browser,
                window,
                move |this, browser, event: &TableTabEvent, window, cx| match event {
                    // The tab opened before its rows could take the keyboard.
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
                        let (id, table) = (connection.clone(), table.clone());
                        this.in_every_window(window, cx, move |this, _, cx| {
                            if let Some(tree) = this.sql_tree(&id) {
                                tree.update(cx, |tree, cx| tree.reload_schema(&table.schema, cx));
                            }
                        });
                    }
                    TableTabEvent::ShowSql(sql) => {
                        this.open_sql_in_editor(&connection, sql.clone(), window, cx)
                    }
                    TableTabEvent::Created(table) => {
                        this.table_created(&connection, browser, table, cx)
                    }
                },
            ),
        }
    }

    /// Marks the shown tab's folder in its connection's bucket tree.
    fn mark_s3_folder(&self, cx: &mut Context<Self>) {
        if let Some(Tab {
            target: TabTarget::S3Folder { connection, place },
            ..
        }) = self.active_tab()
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
        } else if let Some(TabBody::RedisConsole(console)) = self.active_body() {
            console.update(cx, |console, cx| console.focus_input(window, cx));
        } else {
            self.focus_shown_table(window, cx);
        }
    }

    /// Hands the keyboard from the shell, or from the frame of the focused
    /// pane, to the rows of the shown table or S3 folder.
    /// Does nothing while something else has it.
    fn focus_shown_table(&self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane_focus.get(&self.layout.focused());
        if !self.focus_handle.is_focused(window)
            && !pane.is_some_and(|pane| pane.handle.is_focused(window))
        {
            return;
        }
        if let Some(browser) = self.active_table_browser() {
            browser.update(cx, |browser, cx| browser.focus_rows(window, cx));
        } else if let Some(browser) = self.active_s3_browser() {
            window.focus(&browser.focus_handle(cx), cx);
        }
    }

    /// Makes the tab at `at` active, and its pane and connection with it, so
    /// the sidebar, breadcrumb and status bar follow the tab (UI spec,
    /// "Shell").
    fn focus_tab(&mut self, at: TabAt) {
        self.layout.activate(at);
        self.follow_active();
    }

    /// Notes that the active tab is on screen, after it changed, and scrolls
    /// its strip to it.
    fn follow_active(&mut self) {
        if let Some(at) = self.follow() {
            self.scroll_to(at);
        }
    }

    fn follow(&mut self) -> Option<TabAt> {
        let at = self.layout.active()?;
        self.shown += 1;
        let shown = self.shown;
        if let Some(tab) = self.layout.get_mut(at) {
            tab.shown = shown;
            self.active = Some(tab.target.connection().clone());
        }
        Some(at)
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
        let edits = |shell: &Self| -> Vec<(SharedString, usize)> {
            shell
                .layout
                .tabs()
                .filter(|tab| closing.closes(&tab.target))
                .map(|tab| (tab.target.title(), tab.pending_edits(cx)))
                .filter(|(_, edits)| *edits > 0)
                .collect()
        };
        // A disconnect and closing the main window reach every window.
        let pending = match closing {
            Closing::Connection(_) | Closing::Reconnect(_) | Closing::Delete(_) => {
                self.in_all_windows(cx, edits).concat()
            }
            Closing::Window if self.is_main() => self.in_all_windows(cx, edits).concat(),
            Closing::Tabs(_) | Closing::Window => edits(self),
        };
        // Transfers belong to the connection, not to a tab or a window.
        let moving = match closing {
            Closing::Connection(id) | Closing::Reconnect(id) | Closing::Delete(id) => {
                self.state.activity.read(cx).active(Some(id))
            }
            Closing::Window if self.is_main() => self.state.activity.read(cx).active(None),
            Closing::Tabs(_) | Closing::Window => 0,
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
                    Closing::Tabs(_) | Closing::Window => "Stop and close",
                    Closing::Connection(_) => "Stop and disconnect",
                    Closing::Reconnect(_) => "Stop and reconnect",
                    Closing::Delete(_) => "Stop and delete",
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
            Closing::Connection(id) | Closing::Reconnect(id) | Closing::Delete(id) => {
                let (doing, action) = match closing {
                    Closing::Reconnect(_) => ("Reconnecting", "Discard and reconnect"),
                    Closing::Delete(_) => ("Deleting the connection", "Discard and delete"),
                    _ => ("Disconnecting", "Discard and disconnect"),
                };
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
                         {doing} closes the tabs and drops them.{stops}"
                    )
                    .into(),
                    action,
                }
            }
            Closing::Window => Discard {
                title: format!("Discard {changes}?").into(),
                detail: format!(
                    "Changes in {tabs} wait for Review & apply. Closing {} drops them.{stops}",
                    if self.is_main() {
                        "krust"
                    } else {
                        "the window"
                    }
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
        match closing {
            Closing::Tabs(targets) => self.remove_tabs(&targets, window, cx),
            Closing::Connection(id) => self.disconnect(&id, cx),
            Closing::Reconnect(id) => {
                self.disconnect(&id, cx);
                self.activate(id, cx);
            }
            Closing::Delete(_) => {
                if let Some((dialog, _)) = &self.dialog {
                    dialog.update(cx, |dialog, cx| dialog.delete(window, cx));
                }
            }
            Closing::Window => {
                self.leave(cx);
                let activity = self.state.activity.clone();
                if !self.is_main() || activity.read(cx).active(None) == 0 {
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

    /// The user closes this window. Closing the main one closes krust: every
    /// window saves its tabs, to open them again next time.
    fn leave(&mut self, cx: &mut Context<Self>) {
        if !self.is_main() {
            return self.dissolve(cx);
        }
        self.save_all(cx);
        self.cancel_all_tabs(cx);
        for shell in self.others(cx).iter().filter_map(OpenWindow::shell) {
            shell.update(cx, |shell, cx| {
                shell.save_all(cx);
                shell.cancel_all_tabs(cx);
            });
        }
        self.close_others(cx);
    }

    fn cancel_all_tabs(&self, cx: &mut App) {
        for (_, body) in self.open_tabs() {
            body.cancel_running(cx);
        }
    }

    fn remove_tabs(&mut self, targets: &[TabTarget], window: &mut Window, cx: &mut Context<Self>) {
        self.keep_keyboard(window, cx, |shell, cx| {
            for target in targets {
                shell.remove_tab(target, cx);
            }
        });
    }

    fn remove_tab(&mut self, target: &TabTarget, cx: &mut Context<Self>) {
        let Some((tab, _)) = self
            .open_position(target)
            .and_then(|at| self.layout.remove(at))
        else {
            return;
        };
        let closed = tab.closed(cx).into_iter().collect();
        self.state
            .windows
            .update(cx, |windows, _| windows.push_closed(closed));
        if let Some(body) = tab.body() {
            body.cancel_running(cx);
        }
        self.follow_active();
        self.save_workspace(target.connection(), cx);
        cx.notify();
    }

    fn close_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let Some(target) = self.active_tab().map(|tab| tab.target.clone()) else {
            return;
        };
        self.close(Closing::Tabs(vec![target]), window, cx);
    }

    /// Shows the next tab of the focused pane, or the one before.
    fn cycle_tab(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.layout.active() else {
            return;
        };
        let open: Vec<usize> = self.layout.pane(at.pane).map_or_else(Vec::new, |pane| {
            (0..pane.tabs().len())
                .filter(|index| pane.tabs()[*index].body().is_some())
                .collect()
        });
        let Some(current) = open.iter().position(|index| *index == at.index) else {
            return;
        };
        if window.has_active_dialog(cx) || open.len() < 2 {
            return;
        }
        let next = (current as isize + delta).rem_euclid(open.len() as isize) as usize;
        self.show_at(
            TabAt {
                pane: at.pane,
                index: open[next],
            },
            window,
            cx,
        );
    }

    fn reopen_closed_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let sessions = self.state.sessions.clone();
        let Some(closed) = self.state.windows.update(cx, |windows, cx| {
            windows.pop_closed(|id| sessions.read(cx).connected(id).is_some())
        }) else {
            return;
        };
        let connection = closed.target.connection().clone();
        self.open_tab_then(closed.target, window, cx, move |body, window, cx| {
            if let TabBody::Query(editor) = body {
                let input = editor.read(cx).editor().clone();
                input.update(cx, |input, cx| input.set_value(closed.sql, window, cx));
            }
        });
        self.save_workspace(&connection, cx);
    }

    /// Closes the tree and the tabs of connection `id` as it disconnects or
    /// is deleted. Each tab keeps its place and waits there for the next
    /// connect. A deleted connection's tabs go, and what was saved of them.
    fn close_tabs_of(&mut self, id: &ConnectionId, window: &mut Window, cx: &mut Context<Self>) {
        self.keep_keyboard(window, cx, |shell, cx| {
            shell.trees.remove(id);
            shell.drop_tabs_of(id, cx);
        });
    }

    fn drop_tabs_of(&mut self, id: &ConnectionId, cx: &mut Context<Self>) {
        let deleted = self.state.connections.read(cx).get(id).is_none();
        if deleted {
            self.state
                .windows
                .update(cx, |windows, _| windows.forget_closed(id));
        }
        let goes = |tab: &Tab| {
            tab.target.connection() == id
                && (deleted || matches!(tab.target, TabTarget::NewTable { .. }))
        };
        while let Some(at) = self.layout.position(goes) {
            if let Some((tab, _)) = self.layout.remove(at)
                && let Some(body) = tab.body()
            {
                body.cancel_running(cx);
            }
        }
        while let Some(at) = self
            .layout
            .position(|tab| tab.target.connection() == id && tab.body().is_some())
        {
            let Some(tab) = self.layout.get_mut(at) else {
                break;
            };
            let sql = tab.sql(cx);
            let was = std::mem::replace(&mut tab.content, Content::Waiting { sql });
            if let Content::Open { body, .. } = was {
                body.cancel_running(cx);
            }
        }
        self.save_workspace(id, cx);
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
        let edits_of = |shell: &Self| -> Vec<usize> {
            shell
                .open_tabs()
                .filter(|(tab, _)| tab.target.connection() == id)
                .map(|(_, body)| body.pending_edits(cx))
                .collect()
        };
        let edits = self.in_all_windows(cx, edits_of).concat();
        let (tabs, edits) = (edits.len(), edits.iter().sum::<usize>());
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
            move |window, cx| {
                shell
                    .update(cx, |shell, cx| shell.delete_connection(&id, window, cx))
                    .ok();
            },
        );
    }

    fn delete_connection(
        &mut self,
        id: &ConnectionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let deleted = self
            .state
            .connections
            .update(cx, |connections, cx| connections.delete(id, cx));
        if deleted.is_ok() {
            self.disconnect(id, cx);
            self.close_tabs_of(id, window, cx);
            cx.notify();
        }
    }

    fn active_connection<'a>(&self, cx: &'a App) -> Option<&'a Connection> {
        self.state.connections.read(cx).get(self.active.as_ref()?)
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        for target in std::mem::take(&mut self.unclaimed) {
            if let Some(body) = self
                .open_position(&target)
                .and_then(|at| self.layout.get(at)?.body())
            {
                body.claim(cx);
            }
        }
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
            .on_action(cx.listener(|this, _: &SplitRight, window, cx| {
                this.split_active(Side::Right, window, cx)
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
                                .child(
                                    resizable_panel().child(self.render_main(&palette, window, cx)),
                                ),
                        ),
                    ),
            )
            .child(self.render_status_bar(&palette, cx))
            .child(wake_mouse_for_file_drags())
            .child(self.end_tab_drags(cx))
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
        let shell = cx.entity().downgrade();
        TitleBar::new()
            // The close button that gpui-kit draws on Linux skips
            // `on_window_should_close`, and with it the question about
            // pending edits.
            .on_close_window(move |_, window, cx| {
                shell
                    .update(cx, |shell, cx| shell.close(Closing::Window, window, cx))
                    .ok();
            })
            .child(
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
                    )
                    .when(!self.is_main(), |left| {
                        left.child(self.window_label(palette))
                    }),
            )
            .when(!self.is_main(), |bar| {
                bar.child(
                    div().flex_none().pr_3().child(
                        Button::new("back-to-main")
                            .label("Back to main window")
                            .icon(lucide("square-arrow-down-left"))
                            .outline()
                            .xsmall()
                            .on_click(
                                cx.listener(|this, _, window, cx| this.back_to_main(window, cx)),
                            ),
                    ),
                )
            })
    }

    fn window_label(&self, palette: &Palette) -> impl IntoElement {
        let text: SharedString = format!("Window {}", self.number).into();
        div()
            .id("window-label")
            .test_support()
            .aria_label(text.clone())
            .h(px(18.))
            .px(px(6.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .border_1()
            .border_color(palette.border)
            .child(
                Label::new(text)
                    .text_size(px(11.))
                    .text_color(palette.muted),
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
            if let Some(tab) = self.active_tab()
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

    fn render_main(
        &mut self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.open_tabs().next().is_none() {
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
        self.render_panes(palette, window, cx)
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
