//! Tabs in the shell's tab strip. A [`TabTarget`] names what a tab shows and
//! keys it; [`tab_body`] builds its view.
//!
//! To add a kind of tab, add a [`TabTarget`] variant and its arm in
//! [`tab_body`]. `P4` swaps the `Table` arm's [`ColumnsTab`] for the table
//! browser.

use std::sync::Arc;

use gpui_kit::{AnyView, App, AppContext as _, SharedString, Window};
use krust_core::{
    model::ConnectionId,
    sql::{SqlDriver, TableRef},
};

use super::columns_tab::ColumnsTab;

/// What a tab shows. Opening a target that already has a tab activates that
/// tab.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TabTarget {
    Table {
        connection: ConnectionId,
        table: TableRef,
    },
}

impl TabTarget {
    pub fn connection(&self) -> &ConnectionId {
        match self {
            Self::Table { connection, .. } => connection,
        }
    }

    pub fn title(&self) -> SharedString {
        match self {
            Self::Table { table, .. } => table.name.clone().into(),
        }
    }

    /// The breadcrumb tail, such as `public.orders`.
    pub fn path(&self) -> SharedString {
        match self {
            Self::Table { table, .. } => format!("{}.{}", table.schema, table.name).into(),
        }
    }

    /// A lucide icon name.
    pub fn icon(&self) -> &'static str {
        match self {
            Self::Table { .. } => "table",
        }
    }
}

pub struct Tab {
    pub target: TabTarget,
    pub body: AnyView,
}

/// Builds the view of a tab on `driver`, the session of the target's
/// connection.
pub fn tab_body(
    target: &TabTarget,
    driver: Arc<dyn SqlDriver>,
    _window: &mut Window,
    cx: &mut App,
) -> AnyView {
    match target {
        TabTarget::Table { table, .. } => cx
            .new(|cx| ColumnsTab::new(driver, table.clone(), cx))
            .into(),
    }
}
