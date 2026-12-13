//! Tabs in the shell's tab strip. A [`TabTarget`] names what a tab shows and
//! keys it; [`tab_body`] builds its view.
//!
//! To add a kind of tab, add a [`TabTarget`] variant, a [`TabBody`] variant,
//! and their arms.

use gpui_kit::{AnyView, App, AppContext as _, Entity, SharedString, Window};
use krust_core::{
    connections::{Connected, Session},
    model::ConnectionId,
    sql::TableRef,
};

use crate::{
    connections::Connections,
    sql_editor::SqlEditor,
    table_browser::{Owner, TableBrowser},
};

/// What a tab shows. Opening a target that already has a tab activates that
/// tab.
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
}

impl TabTarget {
    pub fn connection(&self) -> &ConnectionId {
        match self {
            Self::Table { connection, .. } | Self::Query { connection, .. } => connection,
        }
    }

    pub fn title(&self) -> SharedString {
        match self {
            Self::Table { table, .. } => table.name.clone().into(),
            Self::Query { number, .. } => format!("Query {number}").into(),
        }
    }

    /// The breadcrumb tail, such as `public.orders` or `Query 1`.
    pub fn path(&self) -> SharedString {
        match self {
            Self::Table { table, .. } => format!("{}.{}", table.schema, table.name).into(),
            Self::Query { number, .. } => format!("Query {number}").into(),
        }
    }

    /// A lucide icon name.
    pub fn icon(&self) -> &'static str {
        match self {
            Self::Table { .. } => "table",
            Self::Query { .. } => "terminal",
        }
    }
}

pub struct Tab {
    pub target: TabTarget,
    pub body: TabBody,
}

/// The view of a tab.
pub enum TabBody {
    Table(Entity<TableBrowser>),
    Query(Entity<SqlEditor>),
}

impl TabBody {
    pub fn view(&self) -> AnyView {
        match self {
            Self::Table(browser) => browser.clone().into(),
            Self::Query(editor) => editor.clone().into(),
        }
    }

    /// How many edits wait for Review & apply. Closing the tab drops them.
    pub fn pending_edits(&self, cx: &App) -> usize {
        match self {
            Self::Table(browser) => browser.read(cx).pending_edits(cx),
            Self::Query(_) => 0,
        }
    }

    /// Cancels any query running inside this tab before it closes.
    pub fn cancel_running(&self, cx: &mut App) {
        match self {
            Self::Table(_) => {}
            Self::Query(editor) => {
                editor.update(cx, |editor, cx| editor.cancel(cx));
            }
        }
    }
}

/// Builds the view of a tab on `connected`, the session of the target's
/// connection, which `connections` holds.
pub fn tab_body(
    target: &TabTarget,
    connected: Connected,
    connections: Entity<Connections>,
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
            TabBody::Table(cx.new(|cx| TableBrowser::new(driver, owner, table.clone(), window, cx)))
        }
        TabTarget::Query { connection, .. } => {
            let owner = Owner {
                connections,
                id: connection.clone(),
            };
            TabBody::Query(cx.new(|cx| SqlEditor::new(connected, owner, window, cx)))
        }
    }
}
