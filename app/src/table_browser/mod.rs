//! A table tab: a "Data | Structure" switch over the grid of rows (Data)
//! and the table's columns, indexes and keys (Structure). See "Table
//! browser" in the UI spec and "P11: table management" in `docs/plan.md`.

mod bulk;
mod clip;
mod drag;
mod edit;
mod filter_bar;
mod filters;
mod grid;
mod reference;
mod selection;
pub mod structure;
pub mod turn;

use std::{rc::Rc, sync::Arc, time::Duration};

use gpui_kit::base::actions::{
    SelectDown, SelectFirst, SelectLast, SelectNextColumn, SelectPageDown, SelectPageUp,
    SelectPrevColumn, SelectUp,
};
use gpui_kit::component::{
    Disableable as _, FocusableExt as _, Selectable as _, Sizable as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    h_flex,
    input::{EditorState, Input, InputEvent, InputState},
    label::Label,
    table::{DataTable, TableDelegate as _, TableEvent, TableState},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::{
    model::{ColumnKind, ConnectionId},
    sql::{
        SqlDriver, TableDetails, TableRef,
        browse::{Query, RowCount, search_filter},
        edit::{Lost, Moved, Place, Shape},
    },
};

use self::bulk::many;
use self::edit::{
    CutCells, DeleteRow, DuplicateRow, EditCell, ExtendDown, ExtendEnd, ExtendHome, ExtendLeft,
    ExtendPageDown, ExtendPageUp, ExtendRight, ExtendUp, OpenReview, PasteCells, PeekReference,
    RedoEdit, Review, SelectAllRows, SetCellNull, UndoEdit, UseCellDefault, open_review,
};
use self::filter_bar::{FilterBar, FilterBarEvent};
pub use self::grid::Grid;
pub(crate) use self::grid::one_line;
use self::selection::{Selection, Step};
use self::structure::Structure;
use self::turn::Work;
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
    filter_bar::init(cx);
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
    pub fn focus_column(&mut self, column: String, window: &mut Window, cx: &mut Context<Self>) {
        self.set_view(View::Data, window, cx);
        if let Load::Ready(views) = &self.state
            && let Some(data) = &views.data
        {
            self.pending_column = None;
            data.update(cx, |browser, cx| browser.focus_column(&column, cx));
        } else {
            self.pending_column = Some(column);
        }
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

    /// The table was renamed: the tab goes on under `table`, with its pending
    /// changes, and reads the structure again.
    pub fn retarget(&mut self, table: TableRef, window: &mut Window, cx: &mut Context<Self>) {
        self.table = table.clone();
        let Load::Ready(views) = &self.state else {
            return self.load(window, cx);
        };
        if let Some(data) = &views.data {
            data.update(cx, |data, cx| data.rename(table.clone(), cx));
        }
        let structure = views.structure.clone();
        structure.update(cx, |structure, cx| structure.retarget(table, window, cx));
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

    /// The tab moved to the window whose object tree is `tree`.
    pub fn set_tree(&mut self, tree: Option<Entity<ObjectTree>>, cx: &mut Context<Self>) {
        self.sql_tree = tree.clone();
        if let Load::Ready(views) = &self.state {
            views
                .structure
                .update(cx, |structure, cx| structure.set_tree(tree, cx));
        }
    }

    /// Reads every view of the tab that runs callbacks in its window, for
    /// [`TabBody::claim`](crate::shell::tabs::TabBody::claim).
    pub fn claim(&self, cx: &App) {
        let Load::Ready(Views { data, structure }) = &self.state else {
            return;
        };
        if let Some(review) = &structure.read(cx).review {
            review.read(cx);
        }
        if let Some(data) = data {
            let data = data.read(cx);
            data.grid.read(cx);
            data.filters.read(cx);
            if let Some(review) = &data.review {
                review.read(cx);
            }
        }
    }

    /// The apply that runs in this tab.
    pub fn applying(&self, cx: &App) -> Option<Work> {
        let Load::Ready(views) = &self.state else {
            return None;
        };
        views.structure.read(cx).applying()
    }

    /// Gives the turn to apply in this tab to `work`: see [`turn::Turn`].
    /// `None` while the tab has no table.
    fn begin(
        &self,
        work: Work,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Result<Rc<Work>, Work>> {
        let Load::Ready(views) = &self.state else {
            return None;
        };
        let structure = views.structure.clone();
        Some(structure.update(cx, |structure, cx| structure.begin(work, window, cx)))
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

    /// The pending changes to rows that the table has no place for in
    /// `shape`.
    fn lost_in(&self, shape: &Shape, cx: &App) -> Lost {
        let Load::Ready(Views {
            data: Some(data), ..
        }) = &self.state
        else {
            return Lost::default();
        };
        let edits = data.read(cx).grid.read(cx).delegate().edits();
        edits.map_or_else(Lost::default, |edits| edits.carry(shape).1)
    }

    /// The structure of `table` changed, and the columns in `moved` with it:
    /// the Data view goes on in the new columns, and the sidebar reads the
    /// schema again. A New table tab becomes the table's tab. Returns the
    /// pending changes to rows that the table has no place for.
    fn structure_changed(
        &mut self,
        table: TableRef,
        details: TableDetails,
        moved: Vec<Moved>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Lost {
        let created = self.is_new();
        self.table = table.clone();
        let mut lost = Lost::default();
        if let Load::Ready(views) = &mut self.state {
            if let Some(data) = &views.data {
                lost = data.update(cx, |data, cx| data.take_in(details, moved, window, cx));
            } else {
                let parent = cx.entity().downgrade();
                let (driver, owner) = (self.driver.clone(), self.owner.clone());
                let table = table.clone();
                let data =
                    cx.new(|cx| Browser::new(driver, owner, parent, table, details, window, cx));
                views.data = Some(data);
            }
        }
        if created {
            cx.emit(TableTabEvent::Created(table.clone()));
        }
        cx.emit(TableTabEvent::StructureChanged(table));
        cx.notify();
        lost
    }

    /// Says `text` over the rows.
    fn say(&self, text: String, cx: &mut Context<Self>) {
        if let Load::Ready(Views {
            data: Some(data), ..
        }) = &self.state
        {
            let grid = data.read(cx).grid.clone();
            grid.update(cx, |grid, cx| Grid::say(grid, text, true, cx));
        }
    }

    /// Reloads rows from the database when the table is ready, and the
    /// structure when its last read failed.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Load::Ready(Views { data, structure }) = &self.state else {
            return;
        };
        structure.update(cx, |structure, cx| structure.catch_up(window, cx));
        if let Some(data) = data {
            data.update(cx, |browser, cx| browser.grid.update(cx, Grid::reload));
        }
    }

    pub fn view(&self) -> View {
        self.view
    }

    /// Shows `view` and gives its rows the keyboard. The rows that had it
    /// may leave the screen, and then no shortcut would reach krust.
    pub fn set_view(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        self.view = view;
        self.focus_rows(window, cx);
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
            .on_click(move |_, window, cx| {
                parent
                    .update(cx, |parent, cx| parent.set_view(view, window, cx))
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

fn title(table: &TableRef) -> SharedString {
    format!("{}.{}", table.schema, table.name).into()
}

fn search_placeholder(details: &TableDetails) -> String {
    let columns = details.columns.iter();
    match columns
        .filter(|info| info.column.kind == ColumnKind::Text)
        .count()
    {
        0 => "No text columns to search".to_string(),
        1 => "Search 1 text column".to_string(),
        n => format!("Search {n} text columns"),
    }
}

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
    filters: Entity<FilterBar>,
    _subscriptions: Vec<Subscription>,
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
        let searches = search_placeholder(&details);
        let title = title(&table);
        let filters = cx.new(|_| {
            let columns = details.columns.iter().map(|info| info.column.clone());
            FilterBar::new(columns.collect())
        });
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
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(searches));
        let subscriptions = vec![
            cx.observe(&grid, |_, grid, cx| {
                grid.update(cx, Grid::sync_selection);
                cx.notify();
            }),
            cx.subscribe(&grid, |_, grid, event: &TableEvent, cx| {
                if let TableEvent::ColumnWidthsChanged(widths) = event {
                    let widths = widths.clone();
                    grid.update(cx, |grid, _| grid.delegate_mut().set_widths(widths));
                }
            }),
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
            // The Filter button in the toolbar shows the state of the bar.
            cx.observe(&filters, |_, _, cx| cx.notify()),
            cx.subscribe_in(&filters, window, |this, _, event, window, cx| match event {
                FilterBarEvent::Changed => _ = this.requery(cx),
                FilterBarEvent::Released => {
                    window.focus(&this.grid.focus_handle(cx), cx);
                }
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
            filters,
            _subscriptions: subscriptions,
        }
    }

    fn rename(&mut self, table: TableRef, cx: &mut Context<Self>) {
        self.title = title(&table);
        self.grid
            .update(cx, |grid, _| grid.delegate_mut().rename(table));
        cx.notify();
    }

    /// Goes on with the table as `details` has it now, after the columns in
    /// `moved` changed. Returns the pending changes that it has no place for.
    fn take_in(
        &mut self,
        details: TableDetails,
        moved: Vec<Moved>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Lost {
        let columns: Vec<_> = details
            .columns
            .iter()
            .map(|info| info.column.clone())
            .collect();
        let shape = Shape {
            columns: columns.iter().map(|column| column.name.clone()).collect(),
            primary_key: details.primary_key.clone(),
            moved,
        };
        let searches = search_placeholder(&details);
        self.search.update(cx, |search, cx| {
            search.set_placeholder(searches, window, cx)
        });
        self.filters
            .update(cx, |filters, cx| filters.take_in(columns, &shape, cx));
        let lost = self.grid.update(cx, |grid, cx| {
            // What the user typed in a cell that goes counts as lost, and the
            // rows get the keyboard.
            if !grid.delegate().editor_fits(&shape) {
                Grid::commit(grid, window, cx);
            }
            let lost = grid.delegate_mut().take_in(details, &shape);
            grid.refresh(cx);
            lost
        });
        if !self.requery(cx) {
            self.grid.update(cx, Grid::reload);
        }
        lost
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
                Grid::select_cell(table, 0, col_idx, cx);
            });
            cx.notify();
        }
    }

    /// Shows the rows that pass the applied conditions and the search, in
    /// the current sort. `false` when those are on screen already.
    fn requery(&mut self, cx: &mut Context<Self>) -> bool {
        let grid = self.grid.read(cx).delegate();
        let columns: Vec<_> = grid
            .columns()
            .iter()
            .map(|info| info.column.clone())
            .collect();
        let query = Query {
            filter: self
                .filters
                .read(cx)
                .conditions()
                .filter(search_filter(&columns, &self.searched)),
            sort: grid.query().sort.clone(),
        };
        let differs = &query != grid.query();
        if differs {
            self.grid
                .update(cx, |grid, cx| Grid::set_query(grid, query, cx));
        }
        cx.notify();
        differs
    }

    fn apply_search(&mut self, cx: &mut Context<Self>) {
        self.searched = self.search.read(cx).value().to_string();
        self.requery(cx);
    }

    /// Listens for an action on the selection. An open cell editor keeps the
    /// keys that it has a use for: they reach here only when it does not.
    fn on_selection<A: Action>(
        &self,
        cx: &mut Context<Self>,
        act: impl Fn(&mut TableState<Grid>, &mut Window, &mut Context<TableState<Grid>>) + 'static,
    ) -> impl Fn(&A, &mut Window, &mut App) + 'static {
        cx.listener(move |this, _: &A, window, cx| {
            if this.grid.read(cx).delegate().editing.is_some() {
                return cx.propagate();
            }
            this.act(&act, window, cx);
        })
    }

    /// A click on a control that acts on the selection. The rows take the
    /// keyboard back, so the next key acts on them too.
    fn act_by_click(
        &self,
        act: impl Fn(&mut TableState<Grid>, &mut Window, &mut Context<TableState<Grid>>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.grid.focus_handle(cx), cx);
        self.act(act, window, cx);
    }

    /// Runs `act` on what is selected now.
    fn act(
        &self,
        act: impl Fn(&mut TableState<Grid>, &mut Window, &mut Context<TableState<Grid>>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.grid.update(cx, |grid, cx| {
            Grid::sync_selection(grid, cx);
            act(grid, window, cx);
        });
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
        // An apply goes on after its dialog closes. Another one would write
        // the same changes again.
        if let Some(review) = &self.review
            && review.read(cx).applying()
        {
            return Review::show(review, window, cx);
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
            self.filters.read(cx).conditions().len(),
            Around::of(delegate),
        );
        let dragging = delegate.drag.is_some();
        let notice = render_notice(delegate, &palette);
        let actions = (delegate.selection.is_rows() && delegate.pasted.is_none())
            .then(|| self.render_selection_actions(&palette, cx));

        v_flex()
            .id("table-browser")
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::on_open_review))
            .size_full()
            .bg(palette.background)
            .text_size(px(13.))
            .child(self.render_toolbar(&palette, cx))
            .child(self.filters.clone())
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
                    .relative()
                    .on_action(self.on_selection::<CopyCell>(cx, |grid, window, cx| {
                        Grid::copy(grid, false, window, cx)
                    }))
                    .on_action(self.on_selection::<CutCells>(cx, Grid::cut))
                    .on_action(self.on_selection::<PasteCells>(cx, Grid::paste))
                    .on_action(self.on_selection::<SelectAllRows>(cx, |grid, _, cx| {
                        let rows = grid.delegate().rows_count(cx);
                        let all = grid.delegate().selection.all(rows);
                        Grid::select(grid, all, cx);
                    }))
                    .map(|rows| self.step_actions(rows, cx))
                    .on_action(cx.listener(Self::edit_cell))
                    .on_action(cx.listener(Self::open_value_editor))
                    .on_action(cx.listener(Self::peek_reference))
                    .on_action(self.on_selection::<DeleteRow>(cx, Grid::delete_or_restore))
                    .on_action(cx.listener(|this, _: &DuplicateRow, window, cx| {
                        this.act(Grid::duplicate, window, cx)
                    }))
                    .on_action(self.on_selection::<SetCellNull>(cx, Grid::set_null))
                    .on_action(self.on_selection::<UseCellDefault>(cx, |grid, _, cx| {
                        Grid::use_default(grid, cx)
                    }))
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
                            .with_size(drag::ROW_HEIGHT)
                            .bordered(false)
                            .accessibility_label(self.title.clone()),
                    )
                    .child(Grid::render_outline(&grid, palette.accent))
                    .when(dragging, |rows| rows.child(Grid::drag_listener(&grid)))
                    .children(notice),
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
                    .map(|line| match actions {
                        Some(actions) => line.gap_4().child(Label::new(status)).child(actions),
                        None => line.child(Label::new(status).text_color(palette.muted)),
                    }),
            )
    }
}

/// The message over the rows, such as "Copied 3 rows".
fn render_notice(grid: &Grid, palette: &Palette) -> Option<impl IntoElement + use<>> {
    let notice = grid.notice.as_ref()?;
    let dot = if notice.refused {
        palette.warning
    } else {
        palette.success
    };
    Some(
        h_flex()
            .absolute()
            .bottom(px(24.))
            .left_0()
            .right_0()
            .justify_center()
            .child(
                h_flex()
                    .id("grid-notice")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(notice.text.clone())
                    .h(px(32.))
                    .px_3()
                    .gap_2()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.elevated)
                    .shadow_md()
                    .text_size(px(12.))
                    .child(div().size(px(6.)).rounded_full().bg(dot))
                    .child(Label::new(notice.text.clone()).id("grid-notice-text")),
            ),
    )
}

impl Browser {
    /// The keys that move the selected cell, alone and with Shift. The
    /// table's own moves would count the row number as a cell and run on
    /// from the last cell to the first, so they end here.
    fn step_actions(&self, rows: Div, cx: &mut Context<Self>) -> Div {
        fn go<A: Action>(
            this: &Browser,
            step: Step,
            cx: &mut Context<Browser>,
        ) -> impl Fn(&A, &mut Window, &mut App) + 'static {
            this.on_selection::<A>(cx, move |grid, _, cx| {
                Grid::step_selection(grid, step, false, cx);
                cx.stop_propagation();
            })
        }
        fn step<A: Action>(
            this: &Browser,
            step: Step,
            cx: &mut Context<Browser>,
        ) -> impl Fn(&A, &mut Window, &mut App) + 'static {
            this.on_selection::<A>(cx, move |grid, _, cx| {
                Grid::step_selection(grid, step, true, cx)
            })
        }
        let rows = rows
            .capture_action(go::<SelectUp>(self, Step::Up, cx))
            .capture_action(go::<SelectDown>(self, Step::Down, cx))
            .capture_action(go::<SelectPrevColumn>(self, Step::Left, cx))
            .capture_action(go::<SelectNextColumn>(self, Step::Right, cx))
            .capture_action(go::<SelectFirst>(self, Step::Home, cx))
            .capture_action(go::<SelectLast>(self, Step::End, cx))
            .capture_action(go::<SelectPageUp>(self, Step::PageUp, cx))
            .capture_action(go::<SelectPageDown>(self, Step::PageDown, cx));
        rows.on_action(step::<ExtendUp>(self, Step::Up, cx))
            .on_action(step::<ExtendDown>(self, Step::Down, cx))
            .on_action(step::<ExtendLeft>(self, Step::Left, cx))
            .on_action(step::<ExtendRight>(self, Step::Right, cx))
            .on_action(step::<ExtendHome>(self, Step::Home, cx))
            .on_action(step::<ExtendEnd>(self, Step::End, cx))
            .on_action(step::<ExtendPageUp>(self, Step::PageUp, cx))
            .on_action(step::<ExtendPageDown>(self, Step::PageDown, cx))
    }

    /// What the footer offers for the selected rows, each with its key.
    fn render_selection_actions(
        &self,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        const PRIMARY: &str = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        };
        let grid = self.grid.read(cx).delegate();
        let editable = grid.edits().is_some();
        let delete = if grid.all_marked() {
            "Restore"
        } else {
            "Delete"
        };
        let (text, muted, hover) = (palette.text, palette.muted, palette.hover);
        type Act = fn(&mut TableState<Grid>, &mut Window, &mut Context<TableState<Grid>>);
        let action = |id: &'static str, label: &'static str, key: String, color: Hsla, act: Act| {
            h_flex()
                .id(id)
                .test_support()
                .role(Role::Button)
                .aria_label(label)
                .px_1()
                .gap(px(6.))
                .rounded(px(3.))
                .cursor_pointer()
                .text_color(color)
                .hover(|action| action.bg(hover).text_color(text))
                .child(label)
                .child(div().text_color(muted).child(key))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.act_by_click(act, window, cx)),
                )
        };
        h_flex()
            .gap_2()
            .child(action(
                "selection-copy",
                "Copy",
                format!("{PRIMARY} C"),
                text,
                |grid, window, cx| Grid::copy(grid, false, window, cx),
            ))
            .when(editable, |actions| {
                actions
                    .child(action(
                        "selection-duplicate",
                        "Duplicate",
                        format!("{PRIMARY} D"),
                        text,
                        Grid::duplicate,
                    ))
                    .child(action(
                        "selection-delete",
                        delete,
                        "Del".into(),
                        text,
                        Grid::delete_or_restore,
                    ))
            })
            .child(action(
                "selection-clear",
                "Clear",
                "Esc".into(),
                muted,
                |grid, _, cx| Grid::select(grid, Selection::Nothing, cx),
            ))
    }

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
            .child(FilterBar::render_button(&self.filters, cx))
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
                    .tooltip("Mark the selected rows for delete (Delete)")
                    .accessibility_label("Delete row")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.act_by_click(Grid::delete_or_restore, window, cx)
                    })),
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

/// What the status line says besides the rows on screen.
#[derive(Default)]
struct Around {
    /// The selection, in front.
    selected: Option<String>,
    /// Only the selection shows, to make room for its actions.
    alone: bool,
    /// New rows that wait to be applied.
    new: usize,
    reading: bool,
    /// What the last paste did, at the end.
    pasted: Vec<String>,
}

impl Around {
    fn of(grid: &Grid) -> Self {
        let selection = &grid.selection;
        let about = match grid.count() {
            RowCount::Estimate(_) if selection.is_open() => "about ",
            _ => "",
        };
        let rows = format!("{about}{}", many(grid.selected_rows(), "row"));
        let columns = selection.columns(grid.columns().len()).len();
        let selected = match selection {
            _ if grid.pasted.is_some() || selection.single_cell().is_some() => None,
            Selection::Nothing => None,
            Selection::Rows(_) => Some(format!("{rows} selected")),
            Selection::Block { .. } => {
                Some(format!("{rows} × {} selected", many(columns, "column")))
            }
        };
        Self {
            alone: selection.is_rows() && selected.is_some(),
            selected,
            new: grid.drafts_at(Place::Top) + grid.drafts_at(Place::End),
            reading: grid.reading.is_some(),
            pasted: grid.pasted.map(|pasted| pasted.parts()).unwrap_or_default(),
        }
    }
}

/// The status line: what is selected, the rows on screen, the total, the
/// number of filters, the last read time, and what a paste did.
fn status_line(
    visible: std::ops::Range<usize>,
    count: RowCount,
    last_read: Option<std::time::Duration>,
    filters: usize,
    around: Around,
) -> SharedString {
    let mut parts: Vec<String> = around.selected.into_iter().collect();
    if around.reading {
        parts.push("Reading rows…".into());
    }
    if around.alone {
        return parts.join("  ·  ").into();
    }
    let new = match around.new {
        0 => String::new(),
        new => format!(" + {} new", thousands(new as u64)),
    };
    match count {
        RowCount::Unknown => {}
        _ if count.rows() == 0 => parts.push(format!("No rows{new}")),
        RowCount::Estimate(total) | RowCount::Exact(total) => {
            let about = if matches!(count, RowCount::Estimate(_)) {
                "about "
            } else {
                ""
            };
            let end = (visible.end as u64).min(total);
            let start = (visible.start as u64 + 1).min(end);
            parts.push(format!(
                "Rows {}–{} of {about}{}{new}",
                thousands(start),
                thousands(end),
                thousands(total)
            ));
        }
    }
    match filters {
        0 => {}
        1 => parts.push("1 filter".to_string()),
        n => parts.push(format!("{n} filters")),
    }
    if let Some(took) = last_read {
        parts.push(format!("last page {} ms", took.as_millis()));
    }
    parts.extend(around.pasted);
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
    // More lines than this are past `max_h` in any window.
    let visual_lines: usize = sql
        .lines()
        .take(50)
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
        Around, RowCount, review_dialog_max_height, review_dialog_width, review_sql_height,
        row_count_text, status_line, thousands,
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
                Some(Duration::from_millis(38)),
                2,
                Around::default()
            ),
            "Rows 1–30 of about 1,000,000  ·  2 filters  ·  last page 38 ms"
        );
        assert_eq!(
            status_line(0..30, RowCount::Exact(3), None, 0, Around::default()),
            "Rows 1–3 of 3"
        );
        assert_eq!(
            status_line(0..0, RowCount::Exact(0), None, 1, Around::default()),
            "No rows  ·  1 filter"
        );
        assert_eq!(
            status_line(0..0, RowCount::Unknown, None, 0, Around::default()),
            ""
        );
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
}
