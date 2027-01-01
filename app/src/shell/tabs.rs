//! Tabs in the shell's panes. A [`TabTarget`] names what a tab shows and
//! keys it; [`tab_body`] builds its view.
//!
//! To add a kind of tab, add a [`TabTarget`] variant, a [`TabBody`] variant,
//! and their arms.

use gpui_kit::{AnyView, App, AppContext as _, Entity, SharedString, Subscription, Window};
use krust_core::{
    connections::{Connected, Session},
    layout::Slot,
    model::ConnectionId,
    preferences::Preferences,
    redis::RedisKey,
    sql::TableRef,
};

use crate::{
    activity::Activity,
    connections::Connections,
    redis::{RedisConsole, RedisKeyView},
    s3::{Place, S3Browser},
    shell::{tree::ObjectTree, windows::ClosedTab},
    sql_editor::SqlEditor,
    table_browser::{Owner, TableBrowser},
};

/// What a tab shows. No two tabs show the same target, in all windows
/// together: opening one that is open somewhere goes to its tab.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TabTarget {
    Table {
        connection: ConnectionId,
        table: TableRef,
    },
    Query {
        connection: ConnectionId,
        number: u32,
    },
    RedisKey {
        connection: ConnectionId,
        database: u16,
        key: RedisKey,
    },
    RedisConsole {
        connection: ConnectionId,
    },
    /// A folder of a bucket. Browsing changes the tab's place.
    S3Folder {
        connection: ConnectionId,
        place: Place,
    },
    /// A table that does not exist yet, drafted in `schema`. Once Review
    /// SQL creates it, the tab becomes its [`TabTarget::Table`].
    NewTable {
        connection: ConnectionId,
        schema: String,
        number: u32,
    },
}

impl TabTarget {
    pub fn connection(&self) -> &ConnectionId {
        match self {
            Self::Table { connection, .. }
            | Self::Query { connection, .. }
            | Self::RedisKey { connection, .. }
            | Self::RedisConsole { connection }
            | Self::S3Folder { connection, .. }
            | Self::NewTable { connection, .. } => connection,
        }
    }

    pub fn title(&self) -> SharedString {
        match self {
            Self::Table { table, .. } => table.name.clone().into(),
            Self::Query { number, .. } => format!("Query {number}").into(),
            Self::RedisKey { key, .. } => key.to_string().into(),
            Self::RedisConsole { .. } => "Console".into(),
            Self::S3Folder { place, .. } if place.prefix.is_empty() => place.bucket.clone().into(),
            Self::S3Folder { place, .. } => place.prefix.clone().into(),
            Self::NewTable { number: 1, .. } => "New table".into(),
            Self::NewTable { number, .. } => format!("New table {number}").into(),
        }
    }

    /// The breadcrumb tail, such as `public.orders`, `Query 1`, `db0:user:1`, or `Console`.
    pub fn path(&self) -> SharedString {
        match self {
            Self::Table { table, .. } => format!("{}.{}", table.schema, table.name).into(),
            Self::Query { number, .. } => format!("Query {number}").into(),
            Self::RedisKey { database, key, .. } => format!("db{database}:{key}").into(),
            Self::RedisConsole { .. } => "Console".into(),
            Self::S3Folder { place, .. } => format!("{}/{}", place.bucket, place.prefix).into(),
            Self::NewTable { .. } => self.title(),
        }
    }

    /// A lucide icon name.
    pub fn icon(&self) -> &'static str {
        match self {
            Self::Table { .. } | Self::NewTable { .. } => "table",
            Self::Query { .. } | Self::RedisConsole { .. } => "terminal",
            Self::RedisKey { .. } => "key-round",
            Self::S3Folder { .. } => "cloud",
        }
    }
}

pub struct Tab {
    pub target: TabTarget,
    pub content: Content,
    /// Counts up over all tabs of the window as they are shown. The highest
    /// one of a connection is the tab it showed last.
    pub shown: u64,
}

pub enum Content {
    Open {
        body: TabBody,
        _events: Subscription,
    },
    /// Keeps the tab's place while its connection is closed, and the SQL of
    /// a query tab.
    Waiting { sql: String },
}

impl Slot for Tab {
    fn is_open(&self) -> bool {
        self.body().is_some()
    }
}

impl Tab {
    pub fn body(&self) -> Option<&TabBody> {
        match &self.content {
            Content::Open { body, .. } => Some(body),
            Content::Waiting { .. } => None,
        }
    }

    /// The text of a query tab. Empty for the others.
    pub fn sql(&self, cx: &App) -> String {
        match &self.content {
            Content::Open {
                body: TabBody::Query(editor),
                ..
            } => editor.read(cx).editor().read(cx).text().to_string(),
            Content::Open { .. } => String::new(),
            Content::Waiting { sql } => sql.clone(),
        }
    }

    /// What Reopen closed tab needs to bring the tab back.
    pub(super) fn closed(&self, cx: &App) -> Option<ClosedTab> {
        (!matches!(self.target, TabTarget::NewTable { .. })).then(|| ClosedTab {
            target: self.target.clone(),
            sql: self.sql(cx),
        })
    }

    /// How many edits closing the tab would drop.
    pub fn pending_edits(&self, cx: &App) -> usize {
        self.body().map_or(0, |body| body.pending_edits(cx))
    }
}

/// The view of a tab.
#[derive(Clone)]
pub enum TabBody {
    Table(Entity<TableBrowser>),
    Query(Entity<SqlEditor>),
    RedisKey(Entity<RedisKeyView>),
    RedisConsole(Entity<RedisConsole>),
    S3Folder(Entity<S3Browser>),
}

impl TabBody {
    pub fn view(&self) -> AnyView {
        match self {
            Self::Table(browser) => browser.clone().into(),
            Self::Query(editor) => editor.clone().into(),
            Self::RedisKey(key_view) => key_view.clone().into(),
            Self::RedisConsole(console) => console.clone().into(),
            Self::S3Folder(browser) => browser.clone().into(),
        }
    }

    /// How many edits wait for Review & apply. Closing the tab drops them.
    pub fn pending_edits(&self, cx: &App) -> usize {
        match self {
            Self::Table(browser) => browser.read(cx).pending_edits(cx),
            Self::Query(_) | Self::RedisKey(_) | Self::RedisConsole(_) | Self::S3Folder(_) => 0,
        }
    }

    /// Cancels any query running inside this tab before it closes.
    pub fn cancel_running(&self, cx: &mut App) {
        match self {
            Self::Table(_) | Self::RedisKey(_) | Self::RedisConsole(_) | Self::S3Folder(_) => {}
            Self::Query(editor) => {
                editor.update(cx, |editor, cx| editor.cancel(cx));
            }
        }
    }

    /// Makes the window that draws now the one the view's callbacks run in.
    ///
    /// GPUI runs them in the last window that read the view while drawing.
    /// A view that moved here behind another tab is not drawn, and the window
    /// it came from may be gone, so a query that ends in it would report to
    /// nobody. Call this once while drawing the new window.
    ///
    /// A view inside another one is drawn apart from it, so each view of a
    /// tab that runs callbacks in its window (`spawn_in`, `subscribe_in` and
    /// the like) needs a read of its own here or in the `claim` that this
    /// calls. A dialog counts: it reports after the user closed it.
    pub fn claim(&self, cx: &App) {
        match self {
            Self::Table(browser) => browser.read(cx).claim(cx),
            Self::Query(editor) => _ = editor.read(cx),
            Self::RedisKey(key_view) => key_view.read(cx).claim(cx),
            Self::RedisConsole(console) => _ = console.read(cx),
            Self::S3Folder(browser) => _ = browser.read(cx),
        }
    }

    /// Follows the object tree of the window the tab moved to.
    pub fn set_tree(&self, tree: Option<Entity<ObjectTree>>, cx: &mut App) {
        match self {
            Self::Table(browser) => browser.update(cx, |browser, cx| browser.set_tree(tree, cx)),
            Self::Query(editor) => editor.update(cx, |editor, cx| editor.set_tree(tree, cx)),
            Self::RedisKey(_) | Self::RedisConsole(_) | Self::S3Folder(_) => {}
        }
    }

    /// Reloads the active tab when its view supports refreshing.
    pub fn refresh(&self, window: &mut Window, cx: &mut App) {
        match self {
            Self::Table(browser) => browser.update(cx, |browser, cx| browser.reload(window, cx)),
            Self::RedisKey(key_view) => key_view.update(cx, |view, cx| view.reload(window, cx)),
            Self::S3Folder(browser) => browser.update(cx, |browser, cx| browser.reload(cx)),
            Self::Query(_) | Self::RedisConsole(_) => {}
        }
    }
}

/// Builds the view of a tab on `connected`, the session of the target's
/// connection, which `connections` holds.
#[allow(clippy::too_many_arguments)]
pub fn tab_body(
    target: &TabTarget,
    connected: Connected,
    connections: Entity<Connections>,
    preferences: Entity<Preferences>,
    activity: Entity<Activity>,
    sql_tree: Option<Entity<ObjectTree>>,
    window: &mut Window,
    cx: &mut App,
) -> TabBody {
    match target {
        TabTarget::Table { connection, table } => {
            let Session::Sql(driver) = connected.session else {
                unreachable!("table tab requires a SQL session");
            };
            let owner = Owner {
                connections,
                id: connection.clone(),
            };
            TabBody::Table(
                cx.new(|cx| TableBrowser::new(driver, owner, table.clone(), sql_tree, window, cx)),
            )
        }
        TabTarget::NewTable {
            connection, schema, ..
        } => {
            let Session::Sql(driver) = connected.session else {
                unreachable!("table tab requires a SQL session");
            };
            let owner = Owner {
                connections,
                id: connection.clone(),
            };
            TabBody::Table(cx.new(|cx| {
                TableBrowser::new_table(driver, owner, schema.clone(), sql_tree, window, cx)
            }))
        }
        TabTarget::Query { connection, .. } => {
            let owner = Owner {
                connections,
                id: connection.clone(),
            };
            TabBody::Query(
                cx.new(|cx| SqlEditor::new(connected, owner, preferences, sql_tree, window, cx)),
            )
        }
        TabTarget::RedisKey {
            connection,
            database,
            key,
        } => {
            let Session::Redis(driver) = connected.session else {
                unreachable!("Redis key tab requires a Redis session");
            };
            let owner = Owner {
                connections,
                id: connection.clone(),
            };
            TabBody::RedisKey(
                cx.new(|cx| RedisKeyView::new(driver, owner, *database, key.clone(), window, cx)),
            )
        }
        TabTarget::S3Folder { connection, place } => {
            let Session::S3(client) = connected.session else {
                unreachable!("S3 tab requires an S3 session");
            };
            let owner = Owner {
                connections,
                id: connection.clone(),
            };
            TabBody::S3Folder(
                cx.new(|cx| S3Browser::new(client, owner, activity, place.clone(), window, cx)),
            )
        }
        TabTarget::RedisConsole { connection } => {
            let Session::Redis(driver) = connected.session else {
                unreachable!("Redis console tab requires a Redis session");
            };
            let owner = Owner {
                connections,
                id: connection.clone(),
            };
            TabBody::RedisConsole(cx.new(|cx| RedisConsole::new(driver, owner, window, cx)))
        }
    }
}
