//! A table tab: a "Data | Structure" switch over the grid of rows (Data)
//! and the table's columns, indexes and keys (Structure). See "Table
//! browser" in the UI spec and "P11: table management" in `docs/plan.md`.

mod edit;
mod filters;
mod grid;
mod reference;
pub mod structure;

use std::{sync::Arc, time::Duration};

use gpui_kit::component::{
    Disableable as _, FocusableExt as _, IndexPath, Selectable as _, Sizable as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    h_flex,
    input::{EditorState, Input, InputEvent, InputState},
    label::Label,
    searchable_list::SearchableListItem,
    select::{SearchableVec, Select, SelectEvent, SelectState},
    table::{DataTable, TableDelegate as _, TableEvent, TableSelection, TableState},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::{
    model::{ColumnKind, ConnectionId, Value},
    sql::{
        SqlDriver, TableDetails, TableRef,
        browse::{OpKind, Query, RowCount, search_filter},
    },
};

use self::edit::{
    DeleteRow, DuplicateRow, EditCell, OpenReview, PeekReference, RedoEdit, Review, SetCellNull,
    UndoEdit, UseCellDefault, open_review,
};
use self::filters::{Condition, Match, combine};
pub use self::grid::Grid;
pub(crate) use self::grid::one_line;
use self::structure::Structure;
use crate::{
    connections::Connections,
    shell::tree::{Load, ObjectTree},
    theme::{Palette, lucide},
    value_editor::OpenInEditor,
};

actions!(table_browser, [CopyCell]);

const CONTEXT: &str = "TableBrowser";

pub fn init(cx: &mut App) {
    cx.bind_keys([
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-c", CopyCell, Some("TableBrowser > DataTable")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-c", CopyCell, Some("TableBrowser > DataTable")),
    ]);
    edit::bind_keys(cx);
    reference::init(cx);
    structure::init(cx);
}

/// The saved connection a tab belongs to. The tab reads its name and its
/// Production flag when Review & apply opens, so an edit to the connection
/// applies at once.
#[derive(Clone)]
pub struct Owner {
    pub connections: Entity<Connections>,
    pub id: ConnectionId,
}

impl Owner {
    pub(crate) fn name_and_production(&self, cx: &App) -> (SharedString, bool) {
        match self.connections.read(cx).get(&self.id) {
            Some(connection) => (connection.name.clone().into(), connection.production),
            // A deleted connection closes its tabs; guard the edge anyway.
            None => (self.id.as_str().to_owned().into(), true),
        }
    }
}

/// Which view a table tab shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Data,
    Structure,
}

/// What a table tab asks of the shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TableTabEvent {
    /// The table's columns are known and its rows can take the keyboard.
    Loaded,
    /// Open this table's tab.
    OpenTable(TableRef),
    /// Open this table's tab in Structure.
    OpenStructure(TableRef),
    /// The table's structure changed: the sidebar reads its schema again.
    StructureChanged(TableRef),
    /// Open a query tab holding this SQL.
    ShowSql(String),
    /// A New table tab's table now exists: the tab becomes its table tab.
    Created(TableRef),
}

pub struct TableBrowser {
    driver: Arc<dyn SqlDriver>,
    owner: Owner,
    table: TableRef,
    sql_tree: Option<Entity<ObjectTree>>,
    view: View,
    pending_column: Option<String>,
    state: Load<Views>,
}

/// The two views of a table tab, once its columns are known. A New table
/// tab has no Data until the table exists.
struct Views {
    data: Option<Entity<Browser>>,
    structure: Entity<Structure>,
}

impl EventEmitter<TableTabEvent> for TableBrowser {}

impl TableBrowser {
    pub fn new(
        driver: Arc<dyn SqlDriver>,
        owner: Owner,
        table: TableRef,
        sql_tree: Option<Entity<ObjectTree>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut browser = Self {
            driver,
            owner,
            table,
            sql_tree,
            view: View::Data,
            pending_column: None,
            state: Load::Loading,
        };
        browser.load(window, cx);
        browser
    }

    /// A New table tab: a table in `schema` that does not exist yet, in
    /// Structure, with Data off until Review SQL creates it.
    pub fn new_table(
        driver: Arc<dyn SqlDriver>,
        owner: Owner,
        schema: String,
        sql_tree: Option<Entity<ObjectTree>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let parent = cx.entity().downgrade();
        let structure = {
            let (driver, owner, sql_tree) = (driver.clone(), owner.clone(), sql_tree.clone());
            let schema = schema.clone();
            cx.new(|cx| Structure::new_table(driver, owner, parent, schema, sql_tree, window, cx))
        };
        Self {
            driver,
            owner,
            table: TableRef::new(schema, ""),
            sql_tree,
            view: View::Structure,
            pending_column: None,
            state: Load::Ready(Views {
                data: None,
                structure,
            }),
        }
    }

    /// Whether the table does not exist yet.
    pub fn is_new(&self) -> bool {
        matches!(&self.state, Load::Ready(views) if views.data.is_none())
    }

    pub fn table(&self) -> &TableRef {
        &self.table
    }

    /// Switches to Data view and scrolls/selects `column`, deferring if the
    /// table metadata is still loading.
    pub fn focus_column(&mut self, column: String, cx: &mut Context<Self>) {
        self.view = View::Data;
        if let Load::Ready(views) = &self.state
            && let Some(data) = &views.data
        {
            self.pending_column = None;
            data.update(cx, |browser, cx| browser.focus_column(&column, cx));
        } else {
            self.pending_column = Some(column);
        }
        cx.notify();
    }

    /// Gives the keyboard to the rows on screen, so the selected cell
    /// answers its keys. A table still loading leaves it.
    pub fn focus_rows(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Load::Ready(views) = &self.state else {
            return;
        };
        let rows = match (self.view, &views.data) {
            (View::Data, Some(data)) => data.read(cx).grid.focus_handle(cx),
            (View::Data | View::Structure, _) => views.structure.read(cx).rows_focus(cx),
        };
        window.focus(&rows, cx);
    }

    /// Name of the currently selected data column in Data view, if any.
    pub fn selected_column_name(&self, cx: &App) -> Option<String> {
        let Load::Ready(views) = &self.state else {
            return None;
        };
        let data = views.data.as_ref()?.read(cx);
        let grid = data.grid.read(cx);
        let (_, col) = grid.selected_cell()?;
        let data_col = col.checked_sub(1)?;
        grid.delegate()
            .columns()
            .get(data_col)
            .map(|info| info.column.name.clone())
    }

    /// The table was renamed: the tab reads it again under `table`.
    pub fn retarget(&mut self, table: TableRef, window: &mut Window, cx: &mut Context<Self>) {
        self.table = table;
        self.load(window, cx);
    }

    /// Reads the table's columns, then builds both views.
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state = Load::Loading;
        let describing = {
            let driver = self.driver.clone();
            let table = self.table.clone();
            krust_core::spawn(async move { driver.describe(&table).await })
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = describing.await;
            this.update_in(cx, |this, window, cx| {
                this.state = match result {
                    Ok(Ok(details)) if details.columns.is_empty() => {
                        Load::Failed("The table has no columns, or it no longer exists.".into())
                    }
                    Ok(Ok(details)) => {
                        let (driver, owner, table, sql_tree) = (
                            this.driver.clone(),
                            this.owner.clone(),
                            this.table.clone(),
                            this.sql_tree.clone(),
                        );
                        let parent = cx.entity().downgrade();
                        let data = Some(cx.new(|cx| {
                            Browser::new(
                                driver.clone(),
                                owner.clone(),
                                parent.clone(),
                                table.clone(),
                                details.clone(),
                                window,
                                cx,
                            )
                        }));
                        if let Some(column) = this.pending_column.take()
                            && let Some(data) = &data
                        {
                            data.update(cx, |browser, cx| browser.focus_column(&column, cx));
                        }
                        let structure = cx.new(|cx| {
                            Structure::new(
                                driver, owner, parent, table, details, sql_tree, window, cx,
                            )
                        });
                        cx.emit(TableTabEvent::Loaded);
                        Load::Ready(Views { data, structure })
                    }
                    Ok(Err(error)) => Load::Failed(error.to_string().into()),
                    Err(error) => Load::Failed(format!("the call stopped: {error}").into()),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// How many edits wait for Review & apply or Review SQL.
    pub fn pending_edits(&self, cx: &App) -> usize {
        match &self.state {
            Load::Ready(views) => {
                let rows = views.data.as_ref().map_or(0, |data| {
                    let grid = data.read(cx).grid.read(cx);
                    grid.delegate().edits().map_or(0, |edits| edits.len())
                });
                rows + views.structure.read(cx).pending()
            }
            Load::Loading | Load::Failed(_) => 0,
        }
    }

    /// The active inline editor's input state, in whichever view is open.
    pub fn active_inline_input(&self, cx: &App) -> Option<Entity<InputState>> {
        let Load::Ready(views) = &self.state else {
            return None;
        };
        match self.view {
            View::Data => views
                .data
                .as_ref()?
                .read(cx)
                .grid
                .read(cx)
                .delegate()
                .editing
                .as_ref()
                .map(|editor| editor.input.clone()),
            View::Structure => views.structure.read(cx).active_inline_input(),
        }
    }

    /// The open Review dialog's SQL preview editor state, if any.
    pub fn active_review_sql_editor(&self, cx: &App) -> Option<Entity<EditorState>> {
        let Load::Ready(views) = &self.state else {
            return None;
        };
        match self.view {
            View::Data => views
                .data
                .as_ref()?
                .read(cx)
                .review
                .as_ref()
                .map(|review| review.read(cx).sql_editor()),
            View::Structure => views.structure.read(cx).active_review_sql_editor(cx),
        }
    }

    /// The structure of `table` changed: the Data view reads the new
    /// columns, and the sidebar reads the schema again. A New table tab
    /// becomes the table's tab.
    fn structure_changed(
        &mut self,
        table: TableRef,
        details: TableDetails,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let created = self.is_new();
        self.table = table.clone();
        if let Load::Ready(views) = &mut self.state {
            let parent = cx.entity().downgrade();
            let (driver, owner) = (self.driver.clone(), self.owner.clone());
            views.data =
                Some(cx.new(|cx| {
                    Browser::new(driver, owner, parent, table.clone(), details, window, cx)
                }));
        }
        if created {
            cx.emit(TableTabEvent::Created(table.clone()));
        }
        cx.emit(TableTabEvent::StructureChanged(table));
        cx.notify();
    }

    /// Reloads rows from the database when the table is ready.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if let Load::Ready(Views {
            data: Some(data), ..
        }) = &self.state
        {
            data.update(cx, |browser, cx| browser.grid.update(cx, Grid::reload));
        }
    }

    pub fn view(&self) -> View {
        self.view
    }

    /// Shows `view`.
    pub fn set_view(&mut self, view: View, cx: &mut Context<Self>) {
        self.view = view;
        cx.notify();
    }

    /// Asks the shell to open `table`.
    fn open_table(&mut self, table: TableRef, cx: &mut Context<Self>) {
        cx.emit(TableTabEvent::OpenTable(table));
    }

    /// Asks the shell to open `table` in Structure.
    fn open_structure(&mut self, table: TableRef, cx: &mut Context<Self>) {
        cx.emit(TableTabEvent::OpenStructure(table));
    }

    /// Opens a query tab on this connection holding `sql`.
    pub fn show_sql(&mut self, sql: String, cx: &mut Context<Self>) {
        cx.emit(TableTabEvent::ShowSql(sql));
    }
}

impl Render for TableBrowser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        match &self.state {
            Load::Ready(views) => match (self.view, &views.data) {
                (View::Data, Some(data)) => data.clone().into_any_element(),
                (View::Data | View::Structure, _) => views.structure.clone().into_any_element(),
            },
            Load::Loading => note("Reading columns…", palette.muted).into_any_element(),
            Load::Failed(error) => div()
                .id("table-error")
                .test_support()
                .aria_label(error.clone())
                .child(note(error.clone(), palette.danger))
                .into_any_element(),
        }
    }
}

/// The "Data | Structure" switch at the start of each view's top bar.
/// Data is off while the table does not exist yet.
fn view_switch(
    parent: WeakEntity<TableBrowser>,
    active: View,
    data: bool,
    palette: &Palette,
) -> impl IntoElement {
    let button = |id: &'static str, label: &'static str, view: View| {
        let parent = parent.clone();
        Button::new(id)
            .xsmall()
            .ghost()
            .label(label)
            .selected(active == view)
            .on_click(move |_, _, cx| {
                parent
                    .update(cx, |parent, cx| parent.set_view(view, cx))
                    .ok();
            })
    };
    h_flex()
        .id("view-switch")
        .flex_none()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(6.))
        .border_1()
        .border_color(palette.border)
        .bg(palette.background)
        .child(button("view-data", "Data", View::Data).disabled(!data))
        .child(button("view-structure", "Structure", View::Structure))
}

/// Typing in the search box applies after this pause; Enter applies at once.
const SEARCH_DELAY: Duration = Duration::from_millis(300);

/// A table tab once the table's columns are known.
pub struct Browser {
    title: SharedString,
    owner: Owner,
    parent: WeakEntity<TableBrowser>,
    grid: Entity<TableState<Grid>>,
    /// The last Review & apply; held so its events outlive the close.
    review: Option<Entity<Review>>,
    search: Entity<InputState>,
    /// The search text the grid shows.
    searched: String,
    search_delay: Task<()>,
    filters_open: bool,
    /// The conditions in the filter builder, applied or not.
    drafts: Vec<Draft>,
    how: Match,
    /// The conditions the grid shows, as chips.
    applied: Vec<Condition>,
    applied_how: Match,
    _subscriptions: Vec<Subscription>,
}

/// One row of the filter builder.
struct Draft {
    /// Data column index.
    column: usize,
    /// The column list, with a search box. Picking a column sets `column`.
    column_select: Entity<SelectState<SearchableVec<ColumnOption>>>,
    op: OpKind,
    /// The operator list, searchable by label or SQL keyword (`LIKE`, `IS NULL`, `>=`, `!=`).
    op_select: Entity<SelectState<SearchableVec<OpOption>>>,
    value: Entity<InputState>,
    _subscriptions: [Subscription; 3],
}

/// A column in a condition's column list; it picks its data column index.
#[derive(Clone)]
struct ColumnOption {
    index: usize,
    name: SharedString,
}

impl SearchableListItem for ColumnOption {
    type Value = usize;

    fn title(&self) -> SharedString {
        self.name.clone()
    }

    fn value(&self) -> &usize {
        &self.index
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div()
            .id(("filter-column-option", self.index))
            .test_support()
            .aria_label(self.name.clone())
            .child(self.name.clone())
    }
}

/// An operator in a condition's operator list.
#[derive(Clone)]
struct OpOption {
    op: OpKind,
}

fn op_search_terms(op: OpKind) -> &'static [&'static str] {
    match op {
        OpKind::Eq => &["=", "eq", "equals"],
        OpKind::Ne => &["≠", "!=", "<>", "ne", "not equal"],
        OpKind::Lt => &["<", "lt", "less"],
        OpKind::Le => &["≤", "<=", "le", "less or equal"],
        OpKind::Gt => &[">", "gt", "greater"],
        OpKind::Ge => &["≥", ">=", "ge", "greater or equal"],
        OpKind::Contains => &["contains", "like", "ilike"],
        OpKind::StartsWith => &["starts with", "like", "prefix"],
        OpKind::EndsWith => &["ends with", "like", "suffix"],
        OpKind::In => &["is one of", "in"],
        OpKind::IsNull => &["is null", "null"],
        OpKind::IsNotNull => &["is not null", "not null"],
    }
}

fn op_options_for_kind(kind: ColumnKind) -> Vec<OpOption> {
    OpKind::for_kind(kind)
        .iter()
        .copied()
        .map(|op| OpOption { op })
        .collect()
}

impl SearchableListItem for OpOption {
    type Value = OpKind;

    fn title(&self) -> SharedString {
        self.op.label().into()
    }

    fn value(&self) -> &OpKind {
        &self.op
    }

    fn matches(&self, query: &str) -> bool {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        self.op.label().to_lowercase().contains(&q)
            || op_search_terms(self.op)
                .iter()
                .any(|term| term.contains(&q))
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div()
            .id(SharedString::from(format!(
                "filter-op-option:{}",
                self.op.label()
            )))
            .test_support()
            .aria_label(self.op.label())
            .child(self.op.label())
    }
}

impl Browser {
    fn new(
        driver: Arc<dyn SqlDriver>,
        owner: Owner,
        parent: WeakEntity<TableBrowser>,
        table: TableRef,
        details: TableDetails,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text_columns = details
            .columns
            .iter()
            .filter(|info| info.column.kind == ColumnKind::Text)
            .count();
        let title = format!("{}.{}", table.schema, table.name).into();
        let grid = Grid::new(owner.clone(), parent.clone(), driver, table, details);
        let grid = cx.new(|cx| {
            let mut state = TableState::new(grid, window, cx)
                .cell_selectable(true)
                .row_header(false)
                .col_selectable(false)
                .col_movable(false);
            Grid::reload(&mut state, cx);
            state
        });
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(match text_columns {
                0 => "No text columns to search".to_string(),
                1 => "Search 1 text column".to_string(),
                n => format!("Search {n} text columns"),
            })
        });
        let subscriptions = vec![
            cx.observe(&grid, |_, grid, cx| {
                grid.update(cx, |grid, _| {
                    let cell = grid.selected_cell();
                    grid.delegate_mut().set_selected(cell);
                });
                cx.notify();
            }),
            cx.subscribe_in(
                &grid,
                window,
                |_, grid, event: &TableEvent, window, cx| match event {
                    TableEvent::ColumnWidthsChanged(widths) => {
                        let widths = widths.clone();
                        grid.update(cx, |grid, _| grid.delegate_mut().set_widths(widths));
                    }
                    &TableEvent::DoubleClickedCell(row, col) if col > 0 => {
                        grid.update(cx, |grid, cx| {
                            Grid::begin_edit(grid, row, col - 1, window, cx)
                        });
                    }
                    _ => {}
                },
            ),
            cx.subscribe(&search, |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    this.search_delay = cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(SEARCH_DELAY).await;
                        this.update(cx, |this, cx| this.apply_search(cx)).ok();
                    });
                }
                InputEvent::PressEnter { .. } => {
                    this.search_delay = Task::ready(());
                    this.apply_search(cx);
                }
                _ => {}
            }),
        ];
        Self {
            title,
            owner,
            parent,
            grid,
            review: None,
            search,
            searched: String::new(),
            search_delay: Task::ready(()),
            filters_open: false,
            drafts: Vec::new(),
            how: Match::All,
            applied: Vec::new(),
            applied_how: Match::All,
            _subscriptions: subscriptions,
        }
    }

    fn focus_column(&mut self, column: &str, cx: &mut Context<Self>) {
        let col_idx = self
            .grid
            .read(cx)
            .delegate()
            .columns()
            .iter()
            .position(|info| info.column.name == column);
        if let Some(col_idx) = col_idx {
            self.grid.update(cx, |table, cx| {
                table.scroll_to_col(col_idx + 1, cx);
                table.set_selected_cell(0, col_idx + 1, cx);
            });
            cx.notify();
        }
    }

    /// Shows the rows that pass the applied conditions and the search, in
    /// the current sort.
    fn requery(&mut self, cx: &mut Context<Self>) {
        let grid = self.grid.read(cx).delegate();
        let columns: Vec<_> = grid
            .columns()
            .iter()
            .map(|info| info.column.clone())
            .collect();
        let query = Query {
            filter: combine(
                &self.applied,
                self.applied_how,
                search_filter(&columns, &self.searched),
            ),
            sort: grid.query().sort.clone(),
        };
        if &query != grid.query() {
            self.grid
                .update(cx, |grid, cx| Grid::set_query(grid, query, cx));
        }
        cx.notify();
    }

    fn apply_search(&mut self, cx: &mut Context<Self>) {
        self.searched = self.search.read(cx).value().to_string();
        self.requery(cx);
    }

    fn toggle_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filters_open = !self.filters_open;
        if self.filters_open && self.drafts.is_empty() {
            self.add_draft(0, OpKind::for_kind(self.kind(0, cx))[0], "", window, cx);
        }
        cx.notify();
    }

    /// The kind of a data column.
    fn kind(&self, column: usize, cx: &App) -> ColumnKind {
        self.grid.read(cx).delegate().columns()[column].column.kind
    }

    fn add_draft(
        &mut self,
        column: usize,
        op: OpKind,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("value")
                .default_value(value.to_string())
        });
        let enter = cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.apply_filters(cx);
            }
        });
        let options: Vec<ColumnOption> = self
            .grid
            .read(cx)
            .delegate()
            .columns()
            .iter()
            .enumerate()
            .map(|(index, info)| ColumnOption {
                index,
                name: info.column.name.clone().into(),
            })
            .collect();
        let column_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(options),
                Some(IndexPath::default().row(column)),
                window,
                cx,
            )
            .searchable(true)
        });
        let pick_column =
            cx.subscribe_in(&column_select, window, |this, select, event, window, cx| {
                let SelectEvent::Confirm(Some(column)) = event else {
                    return;
                };
                if let Some(index) = this
                    .drafts
                    .iter()
                    .position(|draft| draft.column_select == *select)
                {
                    this.set_draft_column(index, *column, window, cx);
                }
            });
        let op_options = op_options_for_kind(self.kind(column, cx));
        let op_index = op_options
            .iter()
            .position(|option| option.op == op)
            .map(|row| IndexPath::default().row(row));
        let op_select = cx.new(|cx| {
            SelectState::new(SearchableVec::new(op_options), op_index, window, cx).searchable(true)
        });
        let pick_op = cx.subscribe(&op_select, |this, select, event, cx| {
            let SelectEvent::Confirm(Some(op)) = event else {
                return;
            };
            if let Some(index) = this
                .drafts
                .iter()
                .position(|draft| draft.op_select == select)
            {
                this.set_draft_op(index, *op, cx);
            }
        });
        self.drafts.push(Draft {
            column,
            column_select,
            op,
            op_select,
            value: input,
            _subscriptions: [enter, pick_column, pick_op],
        });
        cx.notify();
    }

    fn set_draft_column(
        &mut self,
        index: usize,
        column: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let to = self.kind(column, cx);
        let Some(from) = self
            .drafts
            .get(index)
            .map(|draft| self.kind(draft.column, cx))
        else {
            return;
        };
        if let Some(draft) = self.drafts.get_mut(index) {
            draft.column = column;
            let next_op = filters::op_for_new_column(draft.op, from, to);
            draft.op = next_op;
            let op_options = op_options_for_kind(to);
            let op_index = op_options
                .iter()
                .position(|option| option.op == next_op)
                .map(|row| IndexPath::default().row(row));
            draft.op_select.update(cx, |select, cx| {
                select.set_items(SearchableVec::new(op_options), window, cx);
                select.set_selected_index(op_index, window, cx);
            });
        }
        cx.notify();
    }

    fn set_draft_op(&mut self, index: usize, op: OpKind, cx: &mut Context<Self>) {
        if let Some(draft) = self.drafts.get_mut(index) {
            draft.op = op;
        }
        cx.notify();
    }

    fn remove_draft(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.drafts.len() {
            self.drafts.remove(index);
        }
        cx.notify();
    }

    fn apply_filters(&mut self, cx: &mut Context<Self>) {
        let grid = self.grid.read(cx).delegate();
        self.applied = self
            .drafts
            .iter()
            .map(|draft| Condition {
                column: grid.columns()[draft.column].column.name.clone(),
                op: draft.op,
                value: draft.value.read(cx).value().to_string(),
            })
            .collect();
        self.applied_how = self.how;
        self.filters_open = false;
        self.requery(cx);
    }

    /// Removes one applied condition; the builder follows the chips.
    fn remove_condition(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.applied.len() {
            return;
        }
        self.applied.remove(index);
        let applied = self.applied.clone();
        let grid = self.grid.read(cx).delegate();
        let columns: Vec<String> = grid
            .columns()
            .iter()
            .map(|info| info.column.name.clone())
            .collect();
        self.drafts.clear();
        for condition in applied {
            if let Some(column) = columns.iter().position(|name| *name == condition.column) {
                self.add_draft(column, condition.op, &condition.value, window, cx);
            }
        }
        self.how = self.applied_how;
        self.requery(cx);
    }

    fn clear_filters(&mut self, cx: &mut Context<Self>) {
        self.drafts.clear();
        self.applied.clear();
        self.filters_open = false;
        self.requery(cx);
    }

    /// Copies the selected cell, or the selected row as tab-separated text.
    /// A selected row number stands for its row. A `NULL` copies as empty
    /// text.
    fn copy(&mut self, _: &CopyCell, _: &mut Window, cx: &mut Context<Self>) {
        let state = self.grid.read(cx);
        let grid = state.delegate();
        let text = match state.selection() {
            TableSelection::Cell(row, col) if col > 0 => grid.cell_text(row, col, cx),
            TableSelection::Cell(row, _) | TableSelection::Row(row) => (1..grid.columns_count(cx))
                .map(|col| grid.cell_text(row, col, cx))
                .collect::<Vec<_>>()
                .join("\t"),
            TableSelection::Column(_) | TableSelection::None => return,
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// Enter or F2: opens the editor on the selected cell.
    fn edit_cell(&mut self, _: &EditCell, window: &mut Window, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| {
            if let Some((row, col)) = grid.selected_cell()
                && col > 0
            {
                Grid::begin_edit(grid, row, col - 1, window, cx);
            }
        });
    }

    /// Shift+Enter: opens the value editor on the selected cell.
    fn open_value_editor(&mut self, _: &OpenInEditor, window: &mut Window, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| {
            if let Some((row, col)) = grid.selected_cell()
                && col > 0
            {
                Grid::open_value_editor(grid, row, col - 1, window, cx);
            }
        });
    }

    /// Alt+Enter: shows the row that the selected foreign key cell points at.
    fn peek_reference(&mut self, _: &PeekReference, window: &mut Window, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| {
            if let Some((row, col)) = grid.selected_cell()
                && col > 0
                && grid.delegate().editing.is_none()
            {
                Grid::open_peek(grid, row, col - 1, window, cx);
            }
        });
    }

    /// Delete: marks the selected row for delete, or takes the mark back.
    fn delete_row(&mut self, _: &DeleteRow, _: &mut Window, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| {
            let row = match grid.selection() {
                TableSelection::Cell(row, _) | TableSelection::Row(row) => row,
                TableSelection::Column(_) | TableSelection::None => return,
            };
            Grid::toggle_delete(grid, row, cx);
        });
    }

    fn duplicate_row(&mut self, _: &DuplicateRow, window: &mut Window, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| {
            let row = match grid.selection() {
                TableSelection::Cell(row, _) | TableSelection::Row(row) => row,
                TableSelection::Column(_) | TableSelection::None => return,
            };
            Grid::duplicate_row(grid, row, window, cx);
        });
    }

    fn set_cell_null(&mut self, _: &SetCellNull, _: &mut Window, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| {
            if let Some((row, col)) = grid.selected_cell()
                && col > 0
                && grid.delegate().columns()[col - 1].nullable
            {
                Grid::set_cell(grid, row, col - 1, Some(Value::Null), cx);
            }
        });
    }

    fn use_cell_default(&mut self, _: &UseCellDefault, _: &mut Window, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| {
            if let Some((row, col)) = grid.selected_cell()
                && col > 0
            {
                Grid::set_cell(grid, row, col - 1, None, cx);
            }
        });
    }

    /// The Undo and Redo buttons. The editor's text is written first, so
    /// Undo takes it back.
    fn cross_step(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| {
            Grid::commit(grid, window, cx);
            Grid::cross_step(grid, back, cx);
        });
    }

    fn on_open_review(&mut self, _: &OpenReview, window: &mut Window, cx: &mut Context<Self>) {
        self.open_review(window, cx);
    }

    fn open_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.grid
            .update(cx, |grid, cx| Grid::commit(grid, window, cx));
        if self
            .grid
            .read(cx)
            .delegate()
            .edits()
            .is_none_or(|edits| edits.is_empty())
        {
            return;
        }
        let (name, production) = self.owner.name_and_production(cx);
        self.review = Some(open_review(self.grid.clone(), name, production, window, cx));
    }
}

impl Render for Browser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let grid = self.grid.clone();
        let state = grid.read(cx);
        let delegate = state.delegate();
        let error = delegate.error().cloned();
        let reference = Grid::reference_in_view(state);
        let status = status_line(
            delegate.data_rows(state.visible_range().rows().clone()),
            delegate.count(),
            delegate.last_read(),
        );

        v_flex()
            .id("table-browser")
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::on_open_review))
            .size_full()
            .bg(palette.background)
            .text_size(px(13.))
            .child(self.render_toolbar(&palette, cx))
            .when(self.filters_open, |browser| {
                browser.child(self.render_filters(&palette, cx))
            })
            .when_some(error, |browser, error| {
                browser.child(
                    h_flex()
                        .id("grid-error")
                        .test_support()
                        .aria_label(error.clone())
                        .px_3()
                        .py_2()
                        .gap_2()
                        .bg(palette.danger.opacity(0.1))
                        .border_b_1()
                        .border_color(palette.danger.opacity(0.4))
                        .text_size(px(12.))
                        .text_color(palette.danger)
                        .child(lucide("circle-alert").size(px(14.)))
                        .child(Label::new(error).text_color(palette.danger)),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .on_action(cx.listener(Self::copy))
                    .on_action(cx.listener(Self::edit_cell))
                    .on_action(cx.listener(Self::open_value_editor))
                    .on_action(cx.listener(Self::peek_reference))
                    .on_action(cx.listener(Self::delete_row))
                    .on_action(cx.listener(Self::duplicate_row))
                    .on_action(cx.listener(Self::set_cell_null))
                    .on_action(cx.listener(Self::use_cell_default))
                    .on_action(cx.listener(|this, _: &UndoEdit, _, cx| {
                        this.grid
                            .update(cx, |grid, cx| Grid::cross_step(grid, true, cx));
                    }))
                    .on_action(cx.listener(|this, _: &RedoEdit, _, cx| {
                        this.grid
                            .update(cx, |grid, cx| Grid::cross_step(grid, false, cx));
                    }))
                    .child(
                        DataTable::new(&grid)
                            .focus_ring(false)
                            .with_size(px(28.))
                            .bordered(false)
                            .accessibility_label(self.title.clone()),
                    ),
            )
            .children(reference)
            .child(
                h_flex()
                    .id("grid-status")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(status.clone())
                    .h(px(28.))
                    .flex_none()
                    .px_3()
                    .border_t_1()
                    .border_color(palette.border)
                    .bg(palette.panel)
                    .text_size(px(11.))
                    .child(Label::new(status).text_color(palette.muted)),
            )
    }
}

impl Browser {
    fn render_toolbar(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let delegate = self.grid.read(cx).delegate();
        let count = delegate.count();
        let counting = delegate.counting();
        // After an error nothing is estimating: the reads stop until the
        // query changes.
        let unknown = count == RowCount::Unknown && delegate.error().is_some();
        let rows = row_count_text(count);
        let grid = self.grid.clone();
        h_flex()
            .id("grid-toolbar")
            .min_h(px(40.))
            .flex_none()
            .flex_wrap()
            .px_2()
            .py_1()
            .gap_2()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.panel)
            .child(view_switch(self.parent.clone(), View::Data, true, palette))
            .when(
                self.applied.len() > 1 && self.applied_how == Match::Any,
                |toolbar| {
                    toolbar.child(
                        div()
                            .text_size(px(11.))
                            .text_color(palette.muted)
                            .child("any of"),
                    )
                },
            )
            .children(self.applied.iter().enumerate().map(|(index, condition)| {
                let chip = SharedString::from(condition.chip());
                h_flex()
                    .id(("filter-chip", index))
                    .test_support()
                    .aria_label(chip.clone())
                    .h(px(24.))
                    .pl_2()
                    .gap_1()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.elevated)
                    .text_size(px(12.))
                    .child(Label::new(chip))
                    .child(
                        Button::new(("filter-chip-remove", index))
                            .ghost()
                            .xsmall()
                            .icon(lucide("x"))
                            .tooltip("Remove this condition")
                            .accessibility_label("Remove this condition")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.remove_condition(index, window, cx)
                            })),
                    )
            }))
            .child(
                Button::new("filter-toggle")
                    .ghost()
                    .small()
                    .icon(lucide("list-filter"))
                    .label("Filter")
                    .selected(self.filters_open)
                    .tooltip("Show only rows that match conditions")
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_filters(window, cx))),
            )
            .child(
                div().w(px(260.)).child(
                    Input::new(&self.search)
                        .id("grid-search")
                        .small()
                        .cleanable(true)
                        .prefix(lucide("search").size(px(13.)).text_color(palette.muted)),
                ),
            )
            .child(div().flex_1())
            .when(!unknown, |toolbar| {
                toolbar.child(
                    div()
                        .id("row-count")
                        .test_support()
                        .aria_label(rows.clone())
                        .text_size(px(12.))
                        .child(Label::new(rows).text_color(palette.muted)),
                )
            })
            .when(
                !unknown && !matches!(count, RowCount::Exact(_)),
                |toolbar| {
                    let grid = grid.clone();
                    toolbar.child(
                        Button::new("count-rows")
                            .ghost()
                            .xsmall()
                            .icon(lucide("sigma"))
                            .label(if counting { "Counting…" } else { "Count" })
                            .tooltip("Count the rows exactly. On a big table this reads every row.")
                            .disabled(counting || count == RowCount::Unknown)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                grid.update(cx, |grid, cx| grid.delegate_mut().count_rows(cx));
                            })),
                    )
                },
            )
            .child({
                #[cfg(target_os = "macos")]
                let reload_tip = "Reload rows (Cmd+R)";
                #[cfg(not(target_os = "macos"))]
                let reload_tip = "Reload rows (Ctrl+R)";
                Button::new("reload-rows")
                    .ghost()
                    .xsmall()
                    .icon(lucide("refresh-cw"))
                    .tooltip(reload_tip)
                    .accessibility_label("Reload rows")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        grid.update(cx, Grid::reload);
                    }))
            })
            .child(self.render_edit_controls(palette, cx))
    }

    /// Add row and Delete row, then "N changes · Discard · Review & apply"
    /// while edits are pending. A table without a primary key shows that
    /// it is read-only instead.
    fn render_edit_controls(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(edits) = self.grid.read(cx).delegate().edits() else {
            return h_flex()
                .id("read-only")
                .test_support()
                .aria_label("Read-only: this table has no primary key")
                .gap_1()
                .text_size(px(12.))
                .text_color(palette.muted)
                .child(lucide("lock").size(px(12.)))
                .child(Label::new("Read-only").text_color(palette.muted))
                .tooltip(|window, cx| {
                    Tooltip::new("This table has no primary key, so krust cannot tell its rows apart to edit them.")
                        .build(window, cx)
                })
                .into_any_element();
        };
        let pending = edits.len();
        let steps = (!edits.history().is_empty()).then(|| {
            step_buttons(
                edits.history().undo_label(),
                edits.history().redo_label(),
                cx.listener(|this, back: &bool, window, cx| this.cross_step(*back, window, cx)),
            )
        });
        let grid = self.grid.clone();
        // Grey at rest, red on hover: see "Destructive actions".
        let quiet = ButtonCustomVariant::new(cx)
            .color(transparent_black())
            .foreground(palette.muted)
            .hover(palette.hover)
            .hover_foreground(palette.danger)
            .active(palette.elevated);
        h_flex()
            .gap_1()
            .child(
                Button::new("add-row")
                    .ghost()
                    .xsmall()
                    .icon(lucide("plus"))
                    .tooltip("Add a row")
                    .accessibility_label("Add row")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.grid
                            .update(cx, |grid, cx| Grid::add_row(grid, window, cx));
                    })),
            )
            .child(
                Button::new("delete-row")
                    .xsmall()
                    .custom(quiet)
                    .icon(lucide("trash"))
                    .tooltip("Mark the selected row for delete (Delete)")
                    .accessibility_label("Delete row")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.delete_row(&DeleteRow, window, cx)),
                    ),
            )
            .children(steps)
            .when(pending > 0, |controls| {
                let count = SharedString::from(format!(
                    "{pending} {}",
                    if pending == 1 { "change" } else { "changes" }
                ));
                controls
                    .child(
                        div()
                            .id("pending-count")
                            .test_support()
                            .aria_label(count.clone())
                            .ml_2()
                            .text_size(px(12.))
                            .child(Label::new(count)),
                    )
                    .child(
                        Button::new("discard-edits")
                            .ghost()
                            .xsmall()
                            .label("Discard")
                            .tooltip("Drop every pending change")
                            .on_click(move |_, _, cx| grid.update(cx, Grid::discard)),
                    )
                    .child(
                        Button::new("review-open")
                            .primary()
                            .xsmall()
                            .label("Review & apply")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_review(window, cx)),
                            ),
                    )
            })
            .into_any_element()
    }

    fn render_filters(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("filter-panel")
            .flex_none()
            .px_2()
            .py_2()
            .gap_2()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.panel)
            .children(self.drafts.iter().enumerate().map(|(index, draft)| {
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .w(px(40.))
                            .text_size(px(11.))
                            .text_color(palette.muted)
                            .child(match (index, self.how) {
                                (0, _) => "where",
                                (_, Match::All) => "and",
                                (_, Match::Any) => "or",
                            }),
                    )
                    .child(
                        div().w(px(200.)).child(
                            Select::new(&draft.column_select)
                                .id(("filter-column", index))
                                .small()
                                .accessibility_label("Column")
                                .search_placeholder("Search columns")
                                .menu_width(px(280.))
                                .menu_max_h(px(360.)),
                        ),
                    )
                    .child(
                        div().w(px(155.)).child(
                            Select::new(&draft.op_select)
                                .id(("filter-op", index))
                                .small()
                                .accessibility_label("Operator")
                                .search_placeholder("Search operators")
                                .menu_width(px(220.))
                                .menu_max_h(px(360.)),
                        ),
                    )
                    .when(draft.op.takes_value(), |row| {
                        row.child(
                            div().w(px(240.)).child(
                                Input::new(&draft.value).id(("filter-value", index)).small(),
                            ),
                        )
                    })
                    .child(
                        Button::new(("filter-remove", index))
                            .ghost()
                            .xsmall()
                            .icon(lucide("x"))
                            .tooltip("Remove this condition")
                            .accessibility_label("Remove this condition")
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.remove_draft(index, cx)),
                            ),
                    )
            }))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("filter-add")
                            .ghost()
                            .small()
                            .icon(lucide("plus"))
                            .label("Add condition")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let column = this.drafts.last().map_or(0, |draft| draft.column);
                                let op = OpKind::for_kind(this.kind(column, cx))[0];
                                this.add_draft(column, op, "", window, cx)
                            })),
                    )
                    .child(
                        Button::new("filter-match-all")
                            .ghost()
                            .small()
                            .label("Match all")
                            .selected(self.how == Match::All)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.how = Match::All;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("filter-match-any")
                            .ghost()
                            .small()
                            .label("Match any")
                            .selected(self.how == Match::Any)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.how = Match::Any;
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("filter-clear")
                            .ghost()
                            .small()
                            .label("Clear")
                            .on_click(cx.listener(|this, _, _, cx| this.clear_filters(cx))),
                    )
                    .child(
                        Button::new("filter-apply")
                            .primary()
                            .small()
                            .label("Apply")
                            .on_click(cx.listener(|this, _, _, cx| this.apply_filters(cx))),
                    ),
            )
    }
}

/// Undo and Redo, each named after the step it crosses. `cross` gets `true`
/// for Undo.
fn step_buttons(
    undo: Option<&str>,
    redo: Option<&str>,
    cross: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let cross = std::rc::Rc::new(cross);
    let button = |id: &'static str, icon: &str, verb: &str, step: Option<&str>, back: bool| {
        let cross = cross.clone();
        let text = match step {
            Some(step) => format!("{verb} {step}"),
            None => format!("Nothing to {}", verb.to_lowercase()),
        };
        let action: &dyn Action = if back { &UndoEdit } else { &RedoEdit };
        Button::new(id)
            .ghost()
            .xsmall()
            .icon(lucide(icon))
            .tooltip_with_action(text.clone(), action, Some("DataTable"))
            .accessibility_label(text)
            .disabled(step.is_none())
            .on_click(move |_, window, cx| cross(&back, window, cx))
    };
    h_flex()
        .gap_1()
        .ml_2()
        .child(button("undo-step", "undo-2", "Undo", undo, true))
        .child(button("redo-step", "redo-2", "Redo", redo, false))
}

/// `~1,000,000 rows` for an estimate, `3 rows` for an exact count.
fn row_count_text(count: RowCount) -> SharedString {
    let rows = |rows: u64| if rows == 1 { "row" } else { "rows" };
    match count {
        RowCount::Unknown => "Estimating rows…".into(),
        RowCount::Estimate(n) => format!("~{} {}", thousands(n), rows(n)).into(),
        RowCount::Exact(n) => format!("{} {}", thousands(n), rows(n)).into(),
    }
}

/// The status line: the rows on screen, the total, and the last read time.
fn status_line(
    visible: std::ops::Range<usize>,
    count: RowCount,
    last_read: Option<std::time::Duration>,
) -> SharedString {
    let mut parts = Vec::new();
    match count {
        RowCount::Unknown => {}
        _ if count.rows() == 0 => parts.push("No rows".to_string()),
        RowCount::Estimate(total) | RowCount::Exact(total) => {
            let about = if matches!(count, RowCount::Estimate(_)) {
                "about "
            } else {
                ""
            };
            let end = (visible.end as u64).min(total);
            let start = (visible.start as u64 + 1).min(end);
            parts.push(format!(
                "Rows {}–{} of {about}{}",
                thousands(start),
                thousands(end),
                thousands(total)
            ));
        }
    }
    if let Some(took) = last_read {
        parts.push(format!("last page {} ms", took.as_millis()));
    }
    parts.join("  ·  ").into()
}

pub(crate) fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn note(text: impl Into<SharedString>, color: Hsla) -> impl IntoElement {
    div()
        .px_4()
        .py_3()
        .text_size(px(12.))
        .child(Label::new(text.into()).text_color(color))
}

/// Width of a Review dialog for `viewport`: up to 90% of the window, capped at
/// 1200 px, staying inside the viewport with a margin and at least 480 px when
/// the window allows.
pub(crate) fn review_dialog_width(viewport: Size<Pixels>) -> Pixels {
    (viewport.width * 0.9)
        .min(px(1200.))
        .min((viewport.width - px(32.)).max(px(0.)))
        .max(px(480.).min((viewport.width - px(16.)).max(px(0.))))
}

/// Maximum height of a Review dialog for `viewport`: up to 85% of the window,
/// staying inside the viewport with a margin and at least 360 px when the
/// window allows.
pub(crate) fn review_dialog_max_height(viewport: Size<Pixels>) -> Pixels {
    (viewport.height * 0.85)
        .min((viewport.height - px(32.)).max(px(0.)))
        .max(px(360.).min((viewport.height - px(16.)).max(px(0.))))
}

/// Height of the expanded SQL preview editor inside a Review dialog: fits short
/// SQL without starving the change list, and grows up to 28% of the window
/// height (clamped to 160..340 px) for longer SQL.
pub(crate) fn review_sql_height(sql: &str, viewport: Size<Pixels>) -> Pixels {
    let max_h = (viewport.height * 0.28).clamp(px(160.), px(340.));
    let visual_lines: usize = sql
        .lines()
        .map(|line| line.chars().count().div_ceil(100).max(1))
        .sum::<usize>()
        .max(1);
    let content_h = px(visual_lines as f32 * 20. + 20.);
    content_h.clamp(px(64.), max_h)
}

/// Builds a read-only SQL preview editor state with syntax highlighting and
/// soft wrapping so long SQL lines do not clip at the dialog edge.
pub(crate) fn new_sql_preview_editor(
    window: &mut Window,
    cx: &mut Context<EditorState>,
) -> EditorState {
    EditorState::new(window, cx)
        .language("sql")
        .line_number(false)
        .folding(false)
        .indent_guides(false)
        .active_line_only_when_focused(true)
        .soft_wrap(true)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::{px, size};

    // Not a glob import: `gpui_kit::*` would shadow `#[test]`.
    use super::{
        OpKind, OpOption, RowCount, SearchableListItem as _, review_dialog_max_height,
        review_dialog_width, review_sql_height, row_count_text, status_line, thousands,
    };

    #[test]
    fn counts_read_with_thousands_separators() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000), "1,000");
        assert_eq!(thousands(1_284_410), "1,284,410");
        assert_eq!(
            row_count_text(RowCount::Estimate(1_000_000)),
            "~1,000,000 rows"
        );
        assert_eq!(row_count_text(RowCount::Exact(1)), "1 row");
    }

    #[test]
    fn the_status_line_names_the_rows_on_screen() {
        assert_eq!(
            status_line(
                0..30,
                RowCount::Estimate(1_000_000),
                Some(Duration::from_millis(38))
            ),
            "Rows 1–30 of about 1,000,000  ·  last page 38 ms"
        );
        assert_eq!(
            status_line(0..30, RowCount::Exact(3), None),
            "Rows 1–3 of 3"
        );
        assert_eq!(status_line(0..0, RowCount::Exact(0), None), "No rows");
        assert_eq!(status_line(0..0, RowCount::Unknown, None), "");
    }

    #[test]
    fn review_dialog_sizing_scales_with_viewport_and_clamps() {
        let many_lines = (0..30)
            .map(|i| format!("DELETE FROM \"t\" WHERE \"id\" = {i};"))
            .collect::<Vec<_>>()
            .join("\n");
        let short_sql = "BEGIN;\nDELETE FROM \"t\" WHERE \"id\" = 1;\nCOMMIT;";

        // Default 1280x800 window: 90% width (1152), 85% height (680), 28% SQL cap (224).
        let standard = size(px(1280.), px(800.));
        assert_eq!(review_dialog_width(standard), px(1152.));
        assert_eq!(review_dialog_max_height(standard), px(680.));
        assert_eq!(review_sql_height(&many_lines, standard), px(224.));
        assert_eq!(review_sql_height(short_sql, standard), px(80.));

        // Large 1920x1200 window: width caps at 1200, SQL height caps at 340.
        let large = size(px(1920.), px(1200.));
        assert_eq!(review_dialog_width(large), px(1200.));
        assert_eq!(review_dialog_max_height(large), px(1020.));
        assert_eq!(review_sql_height(&many_lines, large), px(336.));
        assert_eq!(
            review_sql_height(&many_lines, size(px(1920.), px(1400.))),
            px(340.)
        );

        // Small 500x400 window: respects floor (480 / 360) and viewport margins.
        let small = size(px(500.), px(400.));
        assert_eq!(review_dialog_width(small), px(480.));
        assert_eq!(review_dialog_max_height(small), px(360.));
        assert_eq!(review_sql_height(&many_lines, small), px(160.));

        // Tiny 400x300 window: stays inside viewport - 16 px.
        let tiny = size(px(400.), px(300.));
        assert_eq!(review_dialog_width(tiny), px(384.));
        assert_eq!(review_dialog_max_height(tiny), px(284.));
        assert_eq!(review_sql_height(&many_lines, tiny), px(160.));
    }

    #[test]
    fn op_option_matches_labels_and_sql_tokens() {
        assert!(
            OpOption {
                op: OpKind::Contains
            }
            .matches("LIKE")
        );
        assert!(
            OpOption {
                op: OpKind::Contains
            }
            .matches("contains")
        );
        assert!(OpOption { op: OpKind::IsNull }.matches("IS NULL"));
        assert!(
            OpOption {
                op: OpKind::IsNotNull
            }
            .matches("not null")
        );
        assert!(OpOption { op: OpKind::Ge }.matches(">="));
        assert!(OpOption { op: OpKind::Le }.matches("<="));
        assert!(OpOption { op: OpKind::Ne }.matches("!="));
        assert!(OpOption { op: OpKind::Ne }.matches("<>"));
        assert!(OpOption { op: OpKind::In }.matches("IN"));
        assert!(!OpOption { op: OpKind::Eq }.matches("LIKE"));
    }
}
