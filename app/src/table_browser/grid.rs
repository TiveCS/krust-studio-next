//! The grid of a table tab: a virtual `DataTable` over the pages of one
//! query. Rows that have not loaded show `…`; the grid reads them a page at
//! a time as they come near the viewport.
//!
//! Table column 0 is the row number. Data column `i` is table column `i + 1`.

use std::{
    collections::{HashMap, HashSet},
    fmt::Display,
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::base::ElementExt as _;
use gpui_kit::component::{
    ActiveTheme as _, h_flex,
    label::Label,
    menu::ContextMenuExt as _,
    table::{Column as GridColumn, TableDelegate, TableSelection, TableState},
    tooltip::Tooltip,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::{
    model::{BYTES_PREVIEW_LEN, Cell, Column, ColumnKind, Direction, ResultSet, Sort, Value},
    sql::{
        ColumnDefault, ColumnInfo, Dialect, ForeignKey, SqlDriver, SqlError, TableDetails,
        TableRef,
        browse::{PAGE_ROWS, PageCache, Query, RowCount, Ticket},
        edit::{Draft, Edits, Lost, Place, Shape},
    },
};

use super::{
    Owner, TableBrowser,
    bulk::{Notice, Pasted},
    drag::Drag,
    edit::{self, CellEditor},
    reference::{Reference, ReferenceCell},
    selection::{At, Selection, Spot},
};
use crate::{
    theme::{Palette, lucide},
    value_editor::ValueEditor,
};

/// Pages kept around the viewport: 10,000 rows.
const CACHE_PAGES: usize = 20;

/// Text cells longer than this are cut before layout; the cell shows the
/// rest as an ellipsis.
const SHOWN_CHARS: usize = 256;

/// The padding and text size of a body cell. Cells draw in a layer over the
/// whole cell, so a marker fills it; the header keeps the same padding, and
/// the inline editor shares these so text stays put when editing starts.
pub(super) const CELL_PAD_X: Pixels = px(8.);
const CELL_PAD_Y: Pixels = px(4.);
pub(super) const CELL_FONT_SIZE: Pixels = px(13.);

pub struct Grid {
    pub(super) owner: Owner,
    /// The tab, which opens other tables.
    pub(super) parent: WeakEntity<TableBrowser>,
    driver: Arc<dyn SqlDriver>,
    table: TableRef,
    pub(super) columns: Vec<ColumnInfo>,
    /// `columns` as a page read asks for them.
    pub(super) read_columns: Vec<Column>,
    pub(super) primary_key: Vec<String>,
    foreign_keys: Vec<ForeignKey>,
    query: Query,
    pub(super) pages: PageCache,
    pub(super) count: RowCount,
    /// An exact count is running.
    counting: bool,
    /// The rows on screen, as the table last reported them.
    viewport: Range<usize>,
    /// How long the last page read took.
    last_read: Option<Duration>,
    /// The last driver error. Reads stop until the query changes or the
    /// user reloads.
    error: Option<SharedString>,
    /// Column widths after the user resized them, by table column.
    widths: Vec<Pixels>,
    /// Pending edits, keyed by primary key. `None` when the table has no
    /// primary key: it is read-only.
    pub(super) edits: Option<Edits>,
    /// The inline editor, while one is open.
    pub(super) editing: Option<CellEditor>,
    /// The last value editor; held so its events outlive the close.
    pub(super) value_editor: Option<OpenedValue>,
    /// The peek at a referenced row, while it is open.
    pub(super) peek: Option<Peek>,
    /// The columns the user picked for each referenced table.
    pub(super) reference_columns: HashMap<TableRef, Vec<String>>,
    /// What is selected. The table's own selected cell follows its head:
    /// see [`Grid::select`].
    pub(super) selection: Selection,
    /// What the paste that made the selection did.
    pub(super) pasted: Option<Pasted>,
    /// The selection follows the mouse.
    pub(super) drag: Option<Drag>,
    /// Reads or copies the rows that an action works on. Dropping it cancels
    /// the action.
    pub(super) reading: Option<Task<()>>,
    pub(super) notice: Option<Notice>,
    /// The foreign key cell under the mouse, by row and data column.
    hovered: Option<(usize, usize)>,
}

/// A value editor and the cell that it writes.
pub(super) struct OpenedValue {
    pub _editor: Entity<ValueEditor>,
    /// `None` when the cell cannot be edited, or is gone.
    pub cell: Option<(edit::Target, Option<Vec<Cell>>, usize)>,
    pub _events: Subscription,
}

/// An open peek and the cell it belongs to, by row and data column.
pub(super) struct Peek {
    pub row: usize,
    pub column: usize,
    pub view: Entity<Reference>,
    pub _events: Subscription,
}

/// A table row: the rows of the table, with new rows above them or after the
/// last one.
pub(super) enum Line<'a> {
    Draft(&'a Draft),
    /// A row of the table, by position in the query.
    Row(u64),
}

/// What a data cell shows, with its pending edit applied.
pub(super) enum Shown<'a> {
    /// The row's page has not loaded.
    Loading,
    /// A column of a new row that the insert leaves out, with the word for
    /// what the server puts there.
    Default(&'static str),
    Null,
    Text(&'a str),
    Bytes {
        len: u64,
        preview: &'a [u8],
    },
}

/// The state of a whole row.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RowMark {
    None,
    Deleted,
    Draft,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ColumnKey {
    Plain,
    Primary,
    Foreign,
    PrimaryAndForeign,
}

impl ColumnKey {
    fn from_flags(primary: bool, foreign: bool) -> Self {
        match (primary, foreign) {
            (false, false) => Self::Plain,
            (true, false) => Self::Primary,
            (false, true) => Self::Foreign,
            (true, true) => Self::PrimaryAndForeign,
        }
    }

    fn is_primary(self) -> bool {
        matches!(self, Self::Primary | Self::PrimaryAndForeign)
    }

    fn color(self, palette: &Palette, fk_color: Hsla) -> Option<Hsla> {
        match self {
            Self::Plain => None,
            Self::Primary | Self::PrimaryAndForeign => Some(palette.warning),
            Self::Foreign => Some(fk_color),
        }
    }

    fn tag_count(self) -> usize {
        match self {
            Self::Plain => 0,
            Self::Primary | Self::Foreign => 1,
            Self::PrimaryAndForeign => 2,
        }
    }
}

impl Grid {
    pub fn new(
        owner: Owner,
        parent: WeakEntity<TableBrowser>,
        driver: Arc<dyn SqlDriver>,
        table: TableRef,
        details: TableDetails,
    ) -> Self {
        let read_columns: Vec<Column> = details
            .columns
            .iter()
            .map(|info| info.column.clone())
            .collect();
        let edits = Edits::new(
            read_columns
                .iter()
                .map(|column| column.name.clone())
                .collect(),
            &details.primary_key,
        );
        Self {
            owner,
            parent,
            driver,
            table,
            columns: details.columns,
            read_columns,
            primary_key: details.primary_key,
            foreign_keys: details.foreign_keys,
            query: Query::default(),
            pages: PageCache::new(CACHE_PAGES),
            count: RowCount::Unknown,
            counting: false,
            viewport: 0..0,
            last_read: None,
            error: None,
            widths: Vec::new(),
            edits,
            editing: None,
            value_editor: None,
            peek: None,
            reference_columns: HashMap::new(),
            selection: Selection::Nothing,
            pasted: None,
            drag: None,
            reading: None,
            notice: None,
            hovered: None,
        }
    }

    pub fn table(&self) -> &TableRef {
        &self.table
    }

    /// The table has the name `table` now.
    pub(super) fn rename(&mut self, table: TableRef) {
        self.table = table;
    }

    /// Whether the cell of the open editor has a place in `shape`.
    pub(super) fn editor_fits(&self, shape: &Shape) -> bool {
        let (Some(editor), Some(edits)) = (&self.editing, &self.edits) else {
            return true;
        };
        edits.fits(shape)
            || edits.carry(shape).0.is_some_and(|(_, carry)| {
                carry.target(&editor.target).is_some() && carry.column(editor.column).is_some()
            })
    }

    /// Takes in the table as `details` has it now, in `shape`. The pending
    /// edits follow their columns and the primary key; what the table has no
    /// place for is returned. The rows still have to be read again.
    pub(super) fn take_in(&mut self, details: TableDetails, shape: &Shape) -> Lost {
        let lost = match &self.edits {
            Some(edits) if edits.fits(shape) => Lost::default(),
            Some(edits) => {
                let (carried, lost) = edits.carry(shape);
                let (edits, carry) = carried.unzip();
                let carry = carry.as_ref();
                let cell = |target: &edit::Target, cells: &Option<Vec<Cell>>, column| {
                    let (carry, cells) = (carry?, cells.as_deref());
                    Some((
                        carry.target(target)?,
                        cells.map(|cells| carry.cells(cells)),
                        carry.column(column)?,
                    ))
                };
                self.edits = edits;
                self.editing = self.editing.take().and_then(|editor| editor.moved(cell));
                if let Some(open) = &mut self.value_editor {
                    let now = open.cell.take();
                    open.cell =
                        now.and_then(|(target, cells, column)| cell(&target, &cells, column));
                }
                lost
            }
            None => {
                self.edits = Edits::new(shape.columns.clone(), &shape.primary_key);
                Lost::default()
            }
        };
        let names = self.columns.iter().map(|info| &info.column.name);
        if !shape.moved.is_empty() || !names.eq(&shape.columns) {
            self.widths.clear();
            self.peek = None;
        }
        if let Some(sort) = self.query.sort.take() {
            self.query.sort = shape.now(&sort.column).map(|now| Sort {
                column: now.to_owned(),
                ..sort
            });
        }
        self.hovered = None;
        self.read_columns = details
            .columns
            .iter()
            .map(|info| info.column.clone())
            .collect();
        self.columns = details.columns;
        self.primary_key = details.primary_key;
        self.foreign_keys = details.foreign_keys;
        lost
    }

    pub fn driver(&self) -> Arc<dyn SqlDriver> {
        self.driver.clone()
    }

    pub fn dialect(&self) -> Dialect {
        self.driver.dialect()
    }

    pub fn primary_key(&self) -> &[String] {
        &self.primary_key
    }

    /// The pending edits; `None` for a read-only table.
    pub fn edits(&self) -> Option<&Edits> {
        self.edits.as_ref()
    }

    /// How many new rows show at `place`.
    pub fn drafts_at(&self, place: Place) -> usize {
        self.edits
            .as_ref()
            .map_or(0, |edits| edits.drafts_at(place))
    }

    /// The rows of the table among table rows `rows`, without new rows.
    pub fn data_rows(&self, rows: Range<usize>) -> Range<usize> {
        let above = self.drafts_at(Place::Top);
        rows.start.saturating_sub(above)..rows.end.saturating_sub(above)
    }

    pub(super) fn line(&self, row: usize) -> Line<'_> {
        let Some(edits) = &self.edits else {
            return Line::Row(row as u64);
        };
        let Some(index) = row.checked_sub(edits.drafts_at(Place::Top)) else {
            let draft = edits.draft_at(Place::Top, row);
            return Line::Draft(draft.expect("the row is among the new rows at the top"));
        };
        let after = index.checked_sub(self.count.rows() as usize);
        match after.and_then(|nth| edits.draft_at(Place::End, nth)) {
            Some(draft) => Line::Draft(draft),
            None => Line::Row(index as u64),
        }
    }

    /// The cells of table row `row`, when it is a loaded row of the table.
    pub(super) fn row_cells(&self, row: usize) -> Option<&[Cell]> {
        match self.line(row) {
            Line::Row(index) => self.pages.row(index),
            Line::Draft(_) => None,
        }
    }

    pub fn columns(&self) -> &[ColumnInfo] {
        &self.columns
    }

    pub fn query(&self) -> &Query {
        &self.query
    }

    pub fn count(&self) -> RowCount {
        self.count
    }

    pub fn counting(&self) -> bool {
        self.counting
    }

    pub fn last_read(&self) -> Option<Duration> {
        self.last_read
    }

    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// The cell at table row `row` and data column `column`, as the table
    /// holds it, when its page is loaded.
    pub fn cell(&self, row: usize, column: usize) -> Option<&Cell> {
        self.row_cells(row)?.get(column)
    }

    /// What data column `column` of table row `row` shows, and whether it
    /// holds a pending edit.
    pub(super) fn shown(&self, row: usize, column: usize) -> (Shown<'_>, bool) {
        let cells = match self.line(row) {
            Line::Draft(draft) => {
                return match &draft.values[column] {
                    None => (Shown::Default(self.default_word(column)), false),
                    Some(value) => (shown_value(value), false),
                };
            }
            Line::Row(index) => match self.pages.row(index) {
                Some(cells) => cells,
                None => return (Shown::Loading, false),
            },
        };
        let staged = self
            .edits
            .as_ref()
            .and_then(|edits| edits.row(cells))
            .and_then(|edit| edit.value(column));
        match staged {
            Some(value) => (shown_value(value), true),
            None => (
                match &cells[column] {
                    Cell::Null => Shown::Null,
                    Cell::Text(text) => Shown::Text(text),
                    Cell::Bytes { len, preview } => Shown::Bytes { len: *len, preview },
                },
                false,
            ),
        }
    }

    /// What a new row shows in a column that its insert leaves out: a number
    /// the server counts up, the column's default, or `NULL` when it has
    /// none.
    fn default_word(&self, column: usize) -> &'static str {
        let info = &self.columns[column];
        match &info.default {
            _ if edit::is_generated_key(info, &self.primary_key) => "auto",
            None if info.nullable && !info.generated => "NULL",
            _ => "DEFAULT",
        }
    }

    /// The foreign key of data column `column`, and the column's place in it.
    /// The first by constraint name when the column is in several. `None` for
    /// a key with binary columns, whose cells hold only a preview.
    pub(super) fn foreign_key(&self, column: usize) -> Option<(&ForeignKey, usize)> {
        let name = &self.columns.get(column)?.column.name;
        let (key, place) = self.foreign_keys.iter().find_map(|key| {
            let place = key.columns.iter().position(|pair| pair.column == *name)?;
            Some((key, place))
        })?;
        key.columns
            .iter()
            .all(|pair| {
                self.columns.iter().any(|info| {
                    info.column.name == pair.column && info.column.kind != ColumnKind::Binary
                })
            })
            .then_some((key, place))
    }

    /// The foreign key of a cell with the values its row shows.
    pub(super) fn reference_cell(&self, row: usize, column: usize) -> Option<ReferenceCell> {
        let (key, place) = self.foreign_key(column)?;
        let values = key
            .columns
            .iter()
            .map(|pair| {
                let index = self
                    .columns
                    .iter()
                    .position(|info| info.column.name == pair.column)?;
                match self.shown(row, index).0 {
                    Shown::Text(text) => Some(text.to_owned()),
                    _ => None,
                }
            })
            .collect();
        Some(ReferenceCell {
            foreign_key: key.clone(),
            place,
            values,
            own: self.columns.clone(),
        })
    }

    /// Whether a cell points at a row: no part of its foreign key is `NULL`.
    pub(super) fn points_at_a_row(&self, row: usize, column: usize) -> bool {
        self.reference_cell(row, column)
            .is_some_and(|cell| cell.values.iter().all(Option::is_some))
    }

    /// Selects `selection`. The table's own selected cell goes to its head,
    /// so the arrow keys, the editor and the peek act from there.
    pub(super) fn select(
        table: &mut TableState<Self>,
        selection: Selection,
        cx: &mut Context<TableState<Self>>,
    ) {
        let head = selection.head();
        let grid = table.delegate_mut();
        if grid.selection != selection {
            grid.pasted = None;
            grid.reading = None;
            grid.selection = selection;
        }
        match head {
            Some(head) => {
                let (row, col) = head.to_table();
                table.set_selected_cell(row, col, cx);
            }
            None => table.clear_selection(cx),
        }
    }

    /// Takes over a selection that the table made itself: its arrow keys,
    /// Escape, or a click that assistive technology made.
    pub(super) fn sync_selection(table: &mut TableState<Self>, cx: &mut Context<TableState<Self>>) {
        let head = match table.selection() {
            TableSelection::Cell(row, col) => Some(Spot::from_table((row, col))),
            // The table draws a selected row its own way; its number stands
            // for it here.
            TableSelection::Row(row) => {
                return Self::select(table, Selection::at(Spot::Row(row)), cx);
            }
            TableSelection::Column(_) | TableSelection::None => None,
        };
        if head != table.delegate().selection.head() {
            Self::select(table, head.map(Selection::at).unwrap_or_default(), cx);
        }
    }

    pub(super) fn select_cell(
        table: &mut TableState<Self>,
        row: usize,
        column: usize,
        cx: &mut Context<TableState<Self>>,
    ) {
        Self::select(table, Selection::at(Spot::Cell(At { row, column })), cx);
    }

    /// The open popover of a foreign key, while its cell is on screen.
    pub(super) fn reference_in_view(table: &TableState<Self>) -> Option<Entity<Reference>> {
        let grid = table.delegate();
        let visible = table.visible_range();
        let column = match (&grid.peek, &grid.editing) {
            (Some(peek), _) => peek.column,
            (None, Some(editor)) => editor.column,
            (None, None) => return None,
        };
        if !visible.cols().contains(&column) {
            return None;
        }
        visible
            .rows()
            .clone()
            .find_map(|row| grid.reference_at(row, column).cloned())
    }

    /// The popover open on a cell.
    fn reference_at(&self, row: usize, column: usize) -> Option<&Entity<Reference>> {
        if let Some(peek) = &self.peek {
            return ((peek.row, peek.column) == (row, column)).then_some(&peek.view);
        }
        let editor = self.editing.as_ref()?;
        let (view, _) = editor.reference.as_ref()?;
        self.is_editing(editor, row, column).then_some(view)
    }

    fn row_mark(&self, row: usize) -> RowMark {
        match self.line(row) {
            Line::Draft(_) => RowMark::Draft,
            Line::Row(index) => {
                let deleted = self
                    .pages
                    .row(index)
                    .zip(self.edits.as_ref())
                    .and_then(|(cells, edits)| edits.row(cells))
                    .is_some_and(|edit| edit.deleted);
                if deleted {
                    RowMark::Deleted
                } else {
                    RowMark::None
                }
            }
        }
    }

    /// Keeps the widths the user dragged, so a refresh of the columns does
    /// not undo them.
    pub fn set_widths(&mut self, widths: Vec<Pixels>) {
        self.widths = widths;
    }

    /// Shows the rows of `query`: drops every page, scrolls to the top, and
    /// asks for a new estimate when the filter changed.
    pub fn set_query(
        table: &mut TableState<Self>,
        query: Query,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate_mut();
        let before = grid.count.rows();
        let refilter = grid.query.filter != query.filter || grid.count == RowCount::Unknown;
        grid.query = query;
        grid.restart();
        if refilter {
            grid.count = RowCount::Unknown;
            grid.estimate(cx);
        }
        Self::select(table, Selection::Nothing, cx);
        table.scroll_to_row(0, cx);
        Self::changed(table, before, cx);
    }

    /// Reads the visible rows again. Keeps the scroll position, and a count
    /// the user asked for. The selection goes: another row may take the
    /// place of a selected one.
    pub fn reload(table: &mut TableState<Self>, cx: &mut Context<TableState<Self>>) {
        Self::select(table, Selection::Nothing, cx);
        let grid = table.delegate_mut();
        let before = grid.count.rows();
        grid.restart();
        if !matches!(grid.count, RowCount::Exact(_)) {
            grid.estimate(cx);
        }
        Self::changed(table, before, cx);
    }

    /// Reads the rows again after other clients moved them.
    fn reload_moved(table: &mut TableState<Self>, cx: &mut Context<TableState<Self>>) {
        let selected = !table.delegate().selection.is_empty();
        Self::reload(table, cx);
        if selected {
            let text =
                "The rows changed on the server. They were read again, and nothing is selected.";
            Self::say(table, text.into(), true, cx);
        }
    }

    /// Asks the server for the exact number of rows.
    pub fn count_rows(&mut self, cx: &mut Context<TableState<Self>>) {
        if self.counting {
            return;
        }
        self.counting = true;
        let generation = self.pages.generation();
        let driver = self.driver.clone();
        let table = self.table.clone();
        let filter = self.query.filter.clone();
        let counting =
            krust_core::spawn(async move { driver.count(&table, filter.as_ref()).await });
        cx.spawn(async move |table, cx| {
            let result = joined(counting.await);
            table
                .update(cx, |table, cx| {
                    let grid = table.delegate_mut();
                    if grid.pages.generation() != generation {
                        return;
                    }
                    let before = grid.count.rows();
                    grid.counting = false;
                    match result {
                        Ok(rows) => grid.count = RowCount::Exact(rows),
                        Err(error) => grid.fail(error),
                    }
                    Self::changed(table, before, cx);
                })
                .ok();
        })
        .detach();
        cx.notify();
    }

    /// Drops the pages and every call in flight.
    fn restart(&mut self) {
        self.pages.clear();
        self.counting = false;
        self.error = None;
        self.last_read = None;
    }

    /// Asks the planner how many rows the query has.
    fn estimate(&mut self, cx: &mut Context<TableState<Self>>) {
        let generation = self.pages.generation();
        let driver = self.driver.clone();
        let table = self.table.clone();
        let filter = self.query.filter.clone();
        let estimating =
            krust_core::spawn(async move { driver.estimate(&table, filter.as_ref()).await });
        cx.spawn(async move |table, cx| {
            let result = joined(estimating.await);
            table
                .update(cx, |table, cx| {
                    let grid = table.delegate_mut();
                    if grid.pages.generation() != generation {
                        return;
                    }
                    let before = grid.count.rows();
                    match result {
                        // A page that pinned the end, or a count, knows
                        // better, and a query that failed has no count.
                        Ok(rows)
                            if grid.error.is_none()
                                && !matches!(grid.count, RowCount::Exact(_)) =>
                        {
                            grid.count = RowCount::Estimate(rows)
                        }
                        Ok(_) => {}
                        Err(error) => grid.fail(error),
                    }
                    Self::changed(table, before, cx);
                })
                .ok();
        })
        .detach();
    }

    /// Starts the next page read, if the viewport needs one.
    fn pump(&mut self, cx: &mut Context<TableState<Self>>) {
        if self.error.is_some() || self.count == RowCount::Unknown {
            return;
        }
        let Some(ticket) = self.pages.next(self.viewport_rows(), self.count.rows()) else {
            return;
        };
        let read = self.pages.read(
            ticket.page,
            &self.query,
            &self.table,
            &self.read_columns,
            &self.primary_key,
        );
        let driver = self.driver.clone();
        let reading = krust_core::spawn(async move {
            let started = Instant::now();
            let rows = driver.browse(&read.browse).await;
            rows.map(|rows| (read.page(rows), started.elapsed()))
        });
        cx.spawn(async move |table, cx| {
            let outcome = joined(reading.await);
            table
                .update(cx, |table, cx| Self::page_read(table, ticket, outcome, cx))
                .ok();
        })
        .detach();
    }

    /// Takes in a page. `None` for its rows means that they no longer fit
    /// beside the rows on screen, so all of them are read again.
    fn page_read(
        table: &mut TableState<Self>,
        ticket: Ticket,
        outcome: Result<(Option<ResultSet>, Duration), SharedString>,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate_mut();
        let before = grid.count.rows();
        let viewport = grid.viewport_rows();
        let (rows, error) = match outcome {
            Ok((rows, took)) => {
                grid.last_read = Some(took);
                (rows, None)
            }
            Err(error) => (None, Some(error)),
        };
        let moved = rows.is_none() && error.is_none();
        let len = rows.as_ref().map(|rows| rows.len() as u64);
        // An action on the selection must find the rows that the user picked,
        // however far the grid scrolls and whatever other clients do.
        let top = grid.drafts_at(Place::Top);
        let edges = grid.selection.edges().into_iter();
        let picked: HashSet<u64> = edges
            .filter_map(|row| Some(row.checked_sub(top)? as u64 / PAGE_ROWS))
            .collect();
        if !(grid.pages).finish(ticket, rows, viewport, |page| picked.contains(&page)) {
            return;
        }
        if moved {
            return Self::reload_moved(table, cx);
        }
        if let Some(len) = len
            && grid.count.page_read(ticket.page, len)
        {
            grid.count_rows(cx);
        }
        if let Some(error) = error {
            grid.fail(error);
        }
        Self::changed(table, before, cx);
    }

    /// Stops the reads until the query changes. An estimate goes with them:
    /// MariaDB plans `c_int = 'abc'` without a complaint and fails only on
    /// the read, so its estimate counts rows of a query that cannot run.
    fn fail(&mut self, error: SharedString) {
        self.error = Some(error);
        if !matches!(self.count, RowCount::Exact(_)) {
            self.count = RowCount::Unknown;
        }
    }

    /// After the rows or the row count changed: read on, and widen the row
    /// number column when the count gains a digit.
    pub(super) fn changed(
        table: &mut TableState<Self>,
        rows_before: u64,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate_mut();
        grid.pump(cx);
        let rows = grid.count.rows();
        let digits_changed = digits(rows_before) != digits(rows);
        // The new rows after the last row moved with it.
        let moved_from = grid.drafts_at(Place::Top) + rows.min(rows_before) as usize;
        let moved = rows != rows_before
            && grid.drafts_at(Place::End) > 0
            && !grid.selection.is_open()
            && grid
                .selection
                .rows()
                .last()
                .is_some_and(|last| last.end > moved_from);
        if moved {
            Self::select(table, Selection::Nothing, cx);
        }
        if digits_changed {
            table.refresh(cx);
        }
        cx.notify();
    }

    fn viewport_rows(&self) -> Range<u64> {
        self.viewport.start as u64..self.viewport.end as u64
    }

    /// Cycles the sort on data column `column`: ascending, descending, none.
    fn cycle_sort(table: &mut TableState<Self>, column: usize, cx: &mut Context<TableState<Self>>) {
        let grid = table.delegate();
        let name = grid.columns[column].column.name.clone();
        let direction = match &grid.query.sort {
            Some(sort) if sort.column == name => match sort.direction {
                Direction::Asc => Some(Direction::Desc),
                Direction::Desc => None,
            },
            _ => Some(Direction::Asc),
        };
        let query = Query {
            filter: grid.query.filter.clone(),
            sort: direction.map(|direction| Sort {
                column: name,
                direction,
            }),
        };
        Self::set_query(table, query, cx);
    }

    fn width(&self, col: usize) -> Option<Pixels> {
        self.widths.get(col).copied()
    }

    fn column_key(&self, name: &str) -> ColumnKey {
        ColumnKey::from_flags(
            self.primary_key.iter().any(|key| key == name),
            self.foreign_keys
                .iter()
                .any(|fk| fk.columns.iter().any(|pair| pair.column == name)),
        )
    }
}

impl TableDelegate for Grid {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len() + 1
    }

    fn rows_count(&self, _: &App) -> usize {
        self.drafts_at(Place::Top) + self.count.rows() as usize + self.drafts_at(Place::End)
    }

    fn column(&self, col: usize, _: &App) -> GridColumn {
        if col == 0 {
            return GridColumn::new("#", "")
                .width(px(16. + 8. * digits(self.count.rows()).max(2) as f32))
                .fixed_left()
                .resizable(false)
                .movable(false)
                .selectable(false)
                .text_right();
        }
        let column = &self.columns[col - 1].column;
        let tags = self.column_key(&column.name).tag_count();
        GridColumn::new(SharedString::from(column.name.clone()), column.name.clone())
            .width(
                self.width(col)
                    .unwrap_or_else(|| default_width(column, tags)),
            )
            .min_width(px(48.))
            .movable(false)
            .paddings(Edges {
                top: CELL_PAD_Y,
                bottom: CELL_PAD_Y,
                left: CELL_PAD_X,
                right: CELL_PAD_X,
            })
            .when(right_aligned(column.kind), GridColumn::text_right)
    }

    fn th_bg(&self, col: usize, cx: &App) -> Option<Background> {
        if col == 0 {
            return None;
        }
        let palette = Palette::of(cx);
        if self.selection.single_cell().is_none()
            && self.pasted.is_none()
            && self.selection.in_block_column(col - 1)
        {
            return Some(palette.accent.opacity(0.14).into());
        }
        let name = &self.columns[col - 1].column.name;
        self.column_key(name)
            .color(&palette, cx.theme().info)
            .map(|color| color.opacity(0.10).into())
    }

    fn render_tr(
        &mut self,
        row: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let palette = Palette::of(cx);
        let tr = div().id(("row", row));
        match self.row_mark(row) {
            RowMark::None => tr,
            RowMark::Deleted => tr.bg(palette.danger.opacity(0.09)),
            RowMark::Draft => tr.bg(palette.success.opacity(0.08)),
        }
    }

    fn render_th(
        &mut self,
        col: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let palette = Palette::of(cx);
        if col == 0 {
            return div().into_any_element();
        }
        let fk_color = cx.theme().info;
        let info = &self.columns[col - 1];
        let name = info.column.name.clone();
        let key_kind = self.column_key(&name);
        let name_color = key_kind.color(&palette, fk_color).unwrap_or(palette.text);
        let fk_hint = fk_hint(&self.foreign_keys, &name);
        let sorted = self
            .query
            .sort
            .as_ref()
            .filter(|sort| sort.column == name)
            .map(|sort| sort.direction);
        // `json` has no ordering; `jsonb` does.
        let sortable = info.column.db_type != "json";
        let hint = column_hint(info, key_kind.is_primary(), fk_hint.as_deref());
        h_flex()
            .id(("th", col))
            .test_support()
            .role(Role::Button)
            .aria_label(SharedString::from(format!("Sort by {name}")))
            .w_full()
            .h_full()
            .gap_1()
            .text_size(px(12.))
            .child(
                Label::new(name)
                    .text_color(name_color)
                    .font_weight(FontWeight::MEDIUM)
                    .truncate(),
            )
            .when(key_kind.is_primary(), |th| {
                th.child(key_tag(
                    ("pk-tag", col),
                    ("pk-tag-label", col),
                    "PK",
                    palette.warning,
                    None,
                ))
            })
            .when_some(fk_hint, |th, fk_hint| {
                th.child(key_tag(
                    ("fk-tag", col),
                    ("fk-tag-label", col),
                    "FK",
                    fk_color,
                    Some(fk_hint),
                ))
            })
            .child(div().flex_1())
            .child(
                div()
                    .flex_shrink(1.)
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.))
                    .text_color(palette.muted)
                    .child(short_type(&info.column.db_type)),
            )
            .when_some(sorted, |th, direction| {
                th.child(
                    lucide(match direction {
                        Direction::Asc => "arrow-up",
                        Direction::Desc => "arrow-down",
                    })
                    .size(px(12.))
                    .text_color(palette.accent),
                )
            })
            .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
            .when(sortable, |th| {
                th.cursor_pointer().on_click(
                    cx.listener(move |table, _, _, cx| Self::cycle_sort(table, col - 1, cx)),
                )
            })
            .into_any_element()
    }

    fn render_td(
        &mut self,
        row: usize,
        col: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let palette = Palette::of(cx);
        let mono = cx.theme().mono_font_family.clone();
        if col == 0 {
            return self.render_row_number(row, &palette, mono, cx);
        }
        let column = col - 1;
        let kind = self.columns[column].column.kind;
        // The popover opens beside this cell, wherever it scrolls to.
        let reference = self.reference_at(row, column).cloned();
        let peeking = self.peek.is_some() && reference.is_some();
        let anchor = move |bounds: Bounds<Pixels>, cx: &mut App| {
            if let Some(reference) = reference {
                reference.update(cx, |reference, cx| reference.set_anchor(bounds, cx));
            }
        };
        if let Some(editor) = &self.editing
            && self.is_editing(editor, row, column)
        {
            return editor
                .render(row, kind, &palette, cx)
                .on_prepaint(move |bounds, _, cx| anchor(bounds, cx))
                .into_any_element();
        }
        let fk_color = cx.theme().info;
        let key_kind = self.column_key(&self.columns[column].column.name);
        let (shown, changed) = self.shown(row, column);
        let content = render_value_element(shown, kind, key_kind, &palette, fk_color, mono);
        let spot = Spot::Cell(At { row, column });
        let layer = cell_layer()
            .id("cell")
            .text_size(CELL_FONT_SIZE)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |table, event, window, cx| {
                    Self::press(table, spot, event, window, cx)
                }),
            )
            .when(changed, |cell| {
                cell.bg(palette.accent.opacity(0.12))
                    .child(marker("changed", palette.accent))
            })
            .children(self.render_selected(spot, &palette))
            .child(content)
            .when(self.foreign_key(column).is_some(), |cell| {
                let here = (row, column);
                let offered =
                    peeking || self.selection.head() == Some(spot) || self.hovered == Some(here);
                cell.on_prepaint(move |bounds, _, cx| anchor(bounds, cx))
                    .on_hover(cx.listener(move |table, over: &bool, _, cx| {
                        let grid = table.delegate_mut();
                        if *over {
                            grid.hovered = Some(here);
                        } else if grid.hovered == Some(here) {
                            grid.hovered = None;
                        }
                        cx.notify();
                    }))
                    .when(offered && self.points_at_a_row(row, column), |cell| {
                        cell.child(peek_button(row, column, right_aligned(kind), peeking, cx))
                    })
            });
        let table = cx.entity().downgrade();
        layer
            .context_menu(move |menu, _, cx| edit::cell_menu(menu, table.clone(), spot, cx))
            .into_any_element()
    }

    fn cell_label(&self, row: usize, col: usize, _: &App) -> Option<SharedString> {
        if col == 0 {
            return Some(self.row_number(row));
        }
        Some(match self.shown(row, col - 1).0 {
            Shown::Loading => return None,
            Shown::Null => "NULL".into(),
            Shown::Default(word) => word.into(),
            Shown::Text(text) => one_line(text),
            Shown::Bytes { len, preview } => {
                format!("{} · {}", hex(preview, len), byte_size(len)).into()
            }
        })
    }

    fn loading(&self, _: &App) -> bool {
        self.count == RowCount::Unknown && self.error.is_none()
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let palette = Palette::of(cx);
        let text = match (&self.error, &self.query.filter) {
            (Some(_), _) => "",
            (None, Some(_)) => "No rows match the filter.",
            (None, None) => "This table has no rows.",
        };
        h_flex()
            .size_full()
            .justify_center()
            .text_color(palette.muted)
            .child(text)
    }

    fn visible_rows_changed(
        &mut self,
        rows: Range<usize>,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        self.viewport = self.data_rows(rows);
        self.pump(cx);
        // The table learns its rows while it paints, after the status line
        // has rendered; without a new frame the status names the old rows
        // until the next input. A notify during a paint asks for no frame.
        let table = cx.entity_id();
        cx.defer(move |cx| cx.notify(table));
    }
}

impl Grid {
    /// `new` for a new row above the table's rows; the row's place in the
    /// query for the others, on past the last row for new rows after it.
    fn row_number(&self, row: usize) -> SharedString {
        match self.line(row) {
            Line::Draft(draft) if draft.place == Place::Top => "new".into(),
            Line::Draft(_) | Line::Row(_) => {
                let place = row - self.drafts_at(Place::Top) + 1;
                place.to_string().into()
            }
        }
    }

    /// The tint of a selected cell or row number. A pasted block has none:
    /// its cells show their own marks.
    fn render_selected(&self, spot: Spot, palette: &Palette) -> Option<AnyElement> {
        let layer = |id| div().absolute().inset_0().id(id).test_support();
        if self.selection.contains(spot) {
            // A selected row that is marked for delete still shows its mark.
            let color = match self.row_mark(spot.row()) {
                RowMark::Deleted => palette.danger,
                RowMark::None | RowMark::Draft => palette.accent,
            };
            let tint = if spot == Spot::Row(spot.row()) {
                0.30
            } else {
                0.12
            };
            return Some(match self.pasted {
                Some(_) => layer("pasted").into_any_element(),
                None => layer("selected").bg(color.opacity(tint)).into_any_element(),
            });
        }
        // The rows of a block have their numbers tinted, as its columns have
        // their headers.
        let beside_block = matches!(spot, Spot::Row(row) if self.selection.contains_row(row))
            && self.selection.single_cell().is_none()
            && self.pasted.is_none();
        beside_block.then(|| {
            layer("beside")
                .bg(palette.accent.opacity(0.14))
                .into_any_element()
        })
    }

    fn render_row_number(
        &self,
        row: usize,
        palette: &Palette,
        mono: SharedString,
        cx: &mut Context<TableState<Self>>,
    ) -> AnyElement {
        let spot = Spot::Row(row);
        let mark = self.row_mark(row);
        let number = div()
            .font_family(mono)
            .text_size(px(11.))
            .text_color(match mark {
                RowMark::Draft => palette.success,
                _ if self.selection.contains(spot) => palette.text,
                RowMark::None | RowMark::Deleted => palette.muted,
            })
            .child(self.row_number(row));
        let table = cx.entity().downgrade();
        cell_layer()
            .id("row-number")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |table, event, window, cx| {
                    Self::press(table, spot, event, window, cx)
                }),
            )
            .children(self.render_selected(spot, palette))
            .children(match mark {
                RowMark::None => None,
                RowMark::Deleted => Some(marker("deleted", palette.danger)),
                RowMark::Draft => Some(marker("draft", palette.success)),
            })
            .child(number)
            .context_menu(move |menu, _, cx| edit::cell_menu(menu, table.clone(), spot, cx))
            .into_any_element()
    }

    /// Whether `editor` is open on table row `row`, data column `column`.
    fn is_editing(&self, editor: &CellEditor, row: usize, column: usize) -> bool {
        if editor.column != column {
            return false;
        }
        match (self.line(row), &editor.target) {
            (Line::Draft(draft), edit::Target::Draft(id)) => draft.id == *id,
            (Line::Row(index), edit::Target::Row(key)) => self
                .pages
                .row(index)
                .zip(self.edits.as_ref())
                .is_some_and(|(cells, edits)| edits.has_key(cells, key)),
            _ => false,
        }
    }
}

fn shown_value(value: &Value) -> Shown<'_> {
    match value {
        Value::Null => Shown::Null,
        Value::Text(text) => Shown::Text(text),
        Value::Bytes(bytes) => Shown::Bytes {
            len: bytes.len() as u64,
            preview: &bytes[..bytes.len().min(BYTES_PREVIEW_LEN)],
        },
    }
}

/// A layer over the whole cell, padding included, so a tint fills it.
fn cell_layer() -> Div {
    div()
        .absolute()
        .inset_0()
        .pl(CELL_PAD_X)
        .pr(CELL_PAD_X)
        .pt(CELL_PAD_Y)
        .pb(CELL_PAD_Y)
        .overflow_hidden()
}

/// The magnifier in a foreign key cell. It sits at the edge that the value
/// leaves free: a number ends at the right one. It acts on mouse down, when
/// the press has closed an open peek but `open` still tells of it, so a
/// second press closes.
fn peek_button(
    row: usize,
    column: usize,
    value_at_right: bool,
    open: bool,
    cx: &mut Context<TableState<Grid>>,
) -> impl IntoElement {
    let palette = Palette::of(cx);
    h_flex()
        .id("peek")
        .test_support()
        .role(Role::Button)
        .aria_label("Peek at row")
        .absolute()
        .top(px(4.))
        .map(|button| match value_at_right {
            true => button.left(px(4.)),
            false => button.right(px(4.)),
        })
        .size(px(20.))
        .justify_center()
        .rounded(px(4.))
        .bg(palette.elevated)
        .cursor_pointer()
        .hover(|button| button.bg(palette.border))
        .child(lucide("search").size(px(13.)).text_color(palette.text))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |table, _, window, cx| {
                cx.stop_propagation();
                window.prevent_default();
                if !open {
                    Grid::open_peek(table, row, column, window, cx);
                }
            }),
        )
}

/// The 2 px bar on the leading edge of a changed cell, a deleted row, or a
/// new row.
fn marker(id: &'static str, color: Hsla) -> impl IntoElement {
    div()
        .id(id)
        .test_support()
        .absolute()
        .left_0()
        .top_0()
        .bottom_0()
        .w(px(2.))
        .bg(color)
}

/// A muted mono word, such as `NULL`, that cannot be mistaken for text.
fn token_div(
    id: &'static str,
    word: &'static str,
    palette: &Palette,
    mono: SharedString,
) -> impl IntoElement + Styled {
    div()
        .id(id)
        .test_support()
        .font_family(mono)
        .text_size(px(11.))
        .text_color(palette.muted.opacity(0.7))
        .child(word)
}

fn token(
    id: &'static str,
    word: &'static str,
    palette: &Palette,
    mono: SharedString,
) -> AnyElement {
    token_div(id, word, palette, mono).into_any_element()
}

fn render_loading_value(palette: &Palette) -> Div {
    div().text_color(palette.muted).child("…")
}

fn render_text_value(
    text: &str,
    kind: ColumnKind,
    key: ColumnKey,
    palette: &Palette,
    fk_color: Hsla,
    mono: SharedString,
) -> Div {
    div()
        .truncate()
        .when(mono_kind(kind), |cell| cell.font_family(mono))
        .when_some(key.color(palette, fk_color), |cell, color| {
            cell.text_color(color)
        })
        .child(one_line(text))
}

fn render_bytes_hex(
    preview: &[u8],
    len: u64,
    key: ColumnKey,
    palette: &Palette,
    fk_color: Hsla,
) -> Div {
    div()
        .truncate()
        .when_some(key.color(palette, fk_color), |cell, color| {
            cell.text_color(color)
        })
        .child(hex(preview, len))
}

fn render_bytes_size(len: u64, palette: &Palette) -> Div {
    div()
        .flex_none()
        .text_size(px(11.))
        .text_color(palette.muted)
        .child(byte_size(len))
}

pub(super) fn render_value_element(
    shown: Shown<'_>,
    kind: ColumnKind,
    key: ColumnKey,
    palette: &Palette,
    fk_color: Hsla,
    mono: SharedString,
) -> AnyElement {
    match shown {
        Shown::Loading => render_loading_value(palette).into_any_element(),
        // A muted mono token, so it does not read as the text "NULL".
        Shown::Null => token("null", "NULL", palette, mono),
        Shown::Default(word) => token("default", word, palette, mono),
        Shown::Bytes { len, preview } => h_flex()
            .gap_2()
            .overflow_hidden()
            .font_family(mono)
            .child(render_bytes_hex(preview, len, key, palette, fk_color))
            .child(render_bytes_size(len, palette))
            .into_any_element(),
        Shown::Text(text) => {
            render_text_value(text, kind, key, palette, fk_color, mono).into_any_element()
        }
    }
}

/// The outcome of a core call that ran on tokio, with its error as text.
pub(super) fn joined<T>(
    result: Result<Result<T, SqlError>, impl Display>,
) -> Result<T, SharedString> {
    match result {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(error.to_string().into()),
        Err(error) => Err(format!("the call stopped: {error}").into()),
    }
}

fn digits(rows: u64) -> u32 {
    rows.checked_ilog10().map_or(1, |log| log + 1)
}

fn right_aligned(kind: ColumnKind) -> bool {
    matches!(
        kind,
        ColumnKind::Integer | ColumnKind::Decimal | ColumnKind::Float
    )
}

/// Numbers, ids, dates, UUIDs and code-like values use the mono font.
pub(super) fn mono_kind(kind: ColumnKind) -> bool {
    !matches!(kind, ColumnKind::Text)
}

fn key_tag(
    id: (&'static str, usize),
    label_id: (&'static str, usize),
    text: &'static str,
    color: Hsla,
    hint: Option<SharedString>,
) -> impl IntoElement {
    div()
        .id(id)
        .test_support()
        .flex_none()
        .px(px(4.))
        .rounded(px(3.))
        .bg(color.opacity(0.16))
        .aria_label(text)
        .when_some(hint, |tag, hint| {
            let tooltip_text = hint.clone();
            tag.aria_description(hint).tooltip(move |window, cx| {
                let tooltip_text = tooltip_text.clone();
                Tooltip::element(move |_, cx| {
                    Label::new(tooltip_text.clone()).text_color(cx.theme().popover_foreground)
                })
                .build(window, cx)
            })
        })
        .child(
            Label::new(text)
                .id(label_id)
                .text_size(px(10.))
                .line_height(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color),
        )
}

fn default_width(column: &Column, key_tags: usize) -> Pixels {
    let by_kind: f32 = match column.kind {
        ColumnKind::Bool => 72.,
        ColumnKind::Integer => 110.,
        ColumnKind::Decimal | ColumnKind::Float => 140.,
        ColumnKind::Temporal => 200.,
        ColumnKind::Uuid => 300.,
        ColumnKind::Text => 200.,
        ColumnKind::Json => 280.,
        ColumnKind::Binary | ColumnKind::Array => 180.,
        ColumnKind::Other => 150.,
    };
    let header = 40.
        + 28. * key_tags as f32
        + 7.5 * column.name.chars().count() as f32
        + 6.5 * short_type(&column.db_type).chars().count() as f32;
    px(by_kind.max(header).min(420.))
}

/// The type as the header shows it; the tooltip has the full name.
fn short_type(db_type: &str) -> SharedString {
    const SHORT: [(&str, &str); 5] = [
        ("timestamp with time zone", "timestamptz"),
        ("timestamp without time zone", "timestamp"),
        ("time with time zone", "timetz"),
        ("time without time zone", "time"),
        ("double precision", "float8"),
    ];
    if let Some((_, short)) = SHORT.iter().find(|(long, _)| *long == db_type) {
        return (*short).into();
    }
    db_type
        .replace("character varying", "varchar")
        .replace("character", "char")
        .into()
}

fn fk_hint(foreign_keys: &[ForeignKey], column: &str) -> Option<SharedString> {
    let mut targets: Vec<String> = Vec::new();
    for fk in foreign_keys {
        for pair in fk.columns.iter().filter(|pair| pair.column == column) {
            let target = format!(
                "{}.{}({})",
                fk.referenced_table.schema, fk.referenced_table.name, pair.referenced_column
            );
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
    }
    (!targets.is_empty()).then(|| format!("References {}", targets.join(", ")).into())
}

fn column_hint(info: &ColumnInfo, primary: bool, fk: Option<&str>) -> SharedString {
    let mut parts = vec![info.column.db_type.clone()];
    if primary {
        parts.push("primary key".into());
    }
    if let Some(fk) = fk {
        parts.push(fk.to_owned());
    }
    parts.push(
        if info.nullable {
            "nullable"
        } else {
            "not null"
        }
        .into(),
    );
    match &info.default {
        Some(ColumnDefault::Value(sql) | ColumnDefault::Expression(sql)) => {
            parts.push(format!("default {sql}"));
        }
        Some(ColumnDefault::AutoIncrement) => parts.push("default auto_increment".into()),
        Some(ColumnDefault::Generated { expression, .. }) => {
            parts.push(format!("generated always as ({expression})"));
        }
        None => {}
    }
    if let Some(comment) = &info.comment {
        parts.push(comment.clone());
    }
    parts.join(" · ").into()
}

/// Text on one line: line breaks become `↵`, and long text is cut.
pub(crate) fn one_line(text: &str) -> SharedString {
    if text.len() <= SHOWN_CHARS && !text.contains(['\n', '\r', '\t']) {
        return SharedString::from(text.to_owned());
    }
    let mut shown: String = text
        .chars()
        .take(SHOWN_CHARS)
        .filter(|ch| *ch != '\r')
        .map(|ch| match ch {
            '\n' => '↵',
            '\t' => ' ',
            ch => ch,
        })
        .collect();
    if text.chars().nth(SHOWN_CHARS).is_some() {
        shown.push('…');
    }
    shown.into()
}

/// Bytes the way Postgres prints `bytea`, with `…` when the preview is not
/// the whole value.
pub(super) fn hex(preview: &[u8], len: u64) -> String {
    let mut hex = String::with_capacity(2 + preview.len() * 2 + 3);
    hex.push_str(r"\x");
    for byte in preview {
        hex.push_str(&format!("{byte:02x}"));
    }
    if (preview.len() as u64) < len {
        hex.push('…');
    }
    hex
}

pub(super) fn byte_size(len: u64) -> String {
    match len {
        1 => "1 byte".into(),
        0..1024 => format!("{len} bytes"),
        1024..1_048_576 => format!("{:.1} KB", len as f64 / 1024.),
        _ => format!("{:.1} MB", len as f64 / 1_048_576.),
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Hsla, SharedString, Styled as _, rgb};
    use krust_core::{
        model::{Column, ColumnKind},
        sql::{ColumnInfo, ForeignKey, ForeignKeyColumn, KeyOptions, ReferentialAction, TableRef},
    };

    // Not a glob import: `gpui_kit::*` would shadow `#[test]`.
    use super::{
        ColumnKey, SHOWN_CHARS, byte_size, column_hint, default_width, digits, fk_hint, hex,
        one_line, render_bytes_hex, render_bytes_size, render_loading_value, render_text_value,
        short_type, token_div,
    };
    use crate::theme::Palette;

    fn sample_palette() -> (Palette, Hsla) {
        let palette = Palette {
            background: rgb(0x07080A).into(),
            panel: rgb(0x0B0C0E).into(),
            elevated: rgb(0x121316).into(),
            hover: rgb(0x16181C).into(),
            border: rgb(0x1A1C20).into(),
            text: rgb(0xEDEEF0).into(),
            muted: rgb(0x8A8E97).into(),
            accent: rgb(0xF07A3A).into(),
            danger: rgb(0xF2555A).into(),
            warning: rgb(0xE5B54B).into(),
            success: rgb(0x4CC38A).into(),
        };
        (palette, rgb(0x6C9EF8).into())
    }

    #[test]
    fn long_and_multi_line_text_fits_one_line() {
        assert_eq!(one_line("plain"), "plain");
        assert_eq!(one_line("a\r\nb\tc"), "a↵b c");
        let long = "x".repeat(SHOWN_CHARS + 10);
        let shown = one_line(&long);
        assert_eq!(shown.chars().count(), SHOWN_CHARS + 1);
        assert!(shown.ends_with('…'));
        assert_eq!(one_line(&"y".repeat(SHOWN_CHARS)), "y".repeat(SHOWN_CHARS));
    }

    #[test]
    fn bytes_show_hex_and_their_size() {
        assert_eq!(hex(&[0xde, 0xad], 2), r"\xdead");
        assert_eq!(hex(&[0xde, 0xad], 2_000), r"\xdead…");
        assert_eq!(byte_size(1), "1 byte");
        assert_eq!(byte_size(4), "4 bytes");
        assert_eq!(byte_size(2_048), "2.0 KB");
        assert_eq!(byte_size(3 * 1_048_576), "3.0 MB");
    }

    #[test]
    fn long_type_names_are_shortened_in_the_header() {
        assert_eq!(short_type("timestamp with time zone"), "timestamptz");
        assert_eq!(short_type("character varying(64)"), "varchar(64)");
        assert_eq!(short_type("character(8)"), "char(8)");
        assert_eq!(short_type("integer[]"), "integer[]");
    }

    #[test]
    fn digits_count_the_row_number_width() {
        assert_eq!(digits(0), 1);
        assert_eq!(digits(9), 1);
        assert_eq!(digits(10), 2);
        assert_eq!(digits(1_000_000), 7);
    }

    #[test]
    fn pk_and_fk_use_distinct_non_danger_colors() {
        let (palette, fk_color) = sample_palette();
        let pk = ColumnKey::from_flags(true, false)
            .color(&palette, fk_color)
            .unwrap();
        let fk = ColumnKey::from_flags(false, true)
            .color(&palette, fk_color)
            .unwrap();
        let both = ColumnKey::from_flags(true, true)
            .color(&palette, fk_color)
            .unwrap();
        assert_eq!(
            ColumnKey::from_flags(false, false).color(&palette, fk_color),
            None
        );
        assert_ne!(pk, fk);
        assert_ne!(pk, palette.danger);
        assert_ne!(fk, palette.danger);
        assert_eq!(both, pk);
        assert_eq!(ColumnKey::Plain.tag_count(), 0);
        assert_eq!(ColumnKey::Primary.tag_count(), 1);
        assert_eq!(ColumnKey::Foreign.tag_count(), 1);
        assert_eq!(ColumnKey::PrimaryAndForeign.tag_count(), 2);
    }

    #[test]
    fn key_cell_value_elements_color_pk_and_fk_while_keeping_tokens_muted() {
        let (palette, fk_color) = sample_palette();
        let mono = SharedString::from("JetBrains Mono");

        assert_eq!(
            render_text_value(
                "1",
                ColumnKind::Integer,
                ColumnKey::Primary,
                &palette,
                fk_color,
                mono.clone()
            )
            .style()
            .text
            .color,
            Some(palette.warning)
        );
        assert_eq!(
            render_text_value(
                "42",
                ColumnKind::Integer,
                ColumnKey::PrimaryAndForeign,
                &palette,
                fk_color,
                mono.clone()
            )
            .style()
            .text
            .color,
            Some(palette.warning)
        );
        assert_eq!(
            render_text_value(
                "10",
                ColumnKind::Integer,
                ColumnKey::Foreign,
                &palette,
                fk_color,
                mono.clone()
            )
            .style()
            .text
            .color,
            Some(fk_color)
        );
        assert_eq!(
            render_text_value(
                "rush",
                ColumnKind::Text,
                ColumnKey::Plain,
                &palette,
                fk_color,
                mono.clone()
            )
            .style()
            .text
            .color,
            None
        );

        assert_eq!(
            render_bytes_hex(&[0xde, 0xad], 2, ColumnKey::Primary, &palette, fk_color)
                .style()
                .text
                .color,
            Some(palette.warning)
        );
        assert_eq!(
            render_bytes_hex(&[0xde, 0xad], 2, ColumnKey::Foreign, &palette, fk_color)
                .style()
                .text
                .color,
            Some(fk_color)
        );
        assert_eq!(
            render_bytes_hex(&[0xde, 0xad], 2, ColumnKey::Plain, &palette, fk_color)
                .style()
                .text
                .color,
            None
        );
        assert_eq!(
            render_bytes_size(2, &palette).style().text.color,
            Some(palette.muted)
        );
        assert_eq!(
            token_div("null", "NULL", &palette, mono.clone())
                .style()
                .text
                .color,
            Some(palette.muted.opacity(0.7))
        );
        assert_eq!(
            token_div("default", "DEFAULT", &palette, mono)
                .style()
                .text
                .color,
            Some(palette.muted.opacity(0.7))
        );
        assert_eq!(
            render_loading_value(&palette).style().text.color,
            Some(palette.muted)
        );
    }

    #[test]
    fn fk_hint_formats_single_composite_and_deduplicated_targets() {
        let fk = |name: &str, table: &str, pairs: &[(&str, &str)]| ForeignKey {
            name: name.into(),
            columns: pairs
                .iter()
                .map(|(column, referenced_column)| ForeignKeyColumn {
                    column: (*column).into(),
                    referenced_column: (*referenced_column).into(),
                })
                .collect(),
            referenced_table: TableRef::new("shop", table),
            on_delete: ReferentialAction::NoAction,
            on_update: ReferentialAction::NoAction,
            options: KeyOptions::default(),
        };
        let fks = vec![
            fk(
                "orders_customer_fkey",
                "customers",
                &[("customer_id", "id")],
            ),
            fk(
                "orders_region_fkey",
                "regions",
                &[("region_id", "id"), ("tenant_id", "tenant_id")],
            ),
            fk(
                "orders_region_again_fkey",
                "regions",
                &[("tenant_id", "tenant_id")],
            ),
            fk("orders_tenant_fkey", "tenants", &[("tenant_id", "id")]),
        ];
        assert_eq!(
            fk_hint(&fks, "customer_id").as_deref(),
            Some("References shop.customers(id)")
        );
        assert_eq!(
            fk_hint(&fks, "tenant_id").as_deref(),
            Some("References shop.regions(tenant_id), shop.tenants(id)")
        );
        assert_eq!(fk_hint(&fks, "total"), None);

        let info = ColumnInfo {
            column: Column {
                name: "customer_id".into(),
                db_type: "integer".into(),
                kind: ColumnKind::Integer,
            },
            nullable: false,
            default: None,
            comment: None,
            collation: None,
            on_update: None,
            attributes: Vec::new(),
            check: None,
            generated: false,
        };
        assert_eq!(
            column_hint(&info, true, Some("References shop.customers(id)")).as_ref(),
            "integer · primary key · References shop.customers(id) · not null"
        );
        assert!(default_width(&info.column, 2) > default_width(&info.column, 0));
    }
}
