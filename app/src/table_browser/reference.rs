//! The popover under a foreign key cell: a small view of the table that the
//! key points at. Peek shows the referenced row and the rows after it. Pick
//! searches with the text of the cell's inline editor and hands the chosen
//! key to the grid.

use std::{ops::Range, sync::Arc, time::Duration};

use gpui_kit::base::{Align, Placement, Positioner};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    popover::Popover,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::{
    model::{Cell, Column, ResultSet},
    sql::{
        Browse, ColumnInfo, Dialect, ForeignKey, SqlDriver, TableRef,
        browse::{REFERENCED_PAGE_ROWS, ReferencedRows, Typed},
    },
};

use super::{
    SEARCH_DELAY,
    grid::{CELL_PAD_X, ColumnKey, Shown, joined, one_line, render_value_element},
};
use crate::theme::{Palette, lucide};

actions!(reference, [ClosePeek, ScrollUp, ScrollDown]);

const CONTEXT: &str = "Reference";
const ROW_HEIGHT: Pixels = px(28.);
const ROW_PAD_X: Pixels = px(4.);
const HEADER_HEIGHT: Pixels = px(42.);
/// The header, the column names, the footer and the borders.
const CHROME_HEIGHT: Pixels = px(42. + 28. + 28. + 2.);
/// The gap between the cell and the popover.
const GAP: Pixels = px(4.);
const WINDOW_MARGIN: Pixels = px(8.);
const MIN_ROWS: usize = 3;
const MAX_ROWS: usize = 8;
/// The least width, which the first columns fill until the user picks others.
const MIN_WIDTH: Pixels = px(660.);
const MAX_WIDTH: Pixels = px(960.);
/// The room for `Current value` after the last value of a picker's row.
const CURRENT_VALUE_WIDTH: Pixels = px(92.);
/// Rows left below the viewport when the next page is read.
const LOOKAHEAD: usize = 10;

pub(super) fn init(cx: &mut App) {
    // The search box has its own Escape, Up and Down.
    for context in ["Reference", "Reference > Input"] {
        cx.bind_keys([
            KeyBinding::new("escape", ClosePeek, Some(context)),
            KeyBinding::new("up", ScrollUp, Some(context)),
            KeyBinding::new("down", ScrollDown, Some(context)),
        ]);
    }
}

pub(super) enum Mode {
    /// Look at the referenced row; the popover has its own search box.
    Peek { search: Entity<InputState> },
    /// Pick another key; the cell's inline editor is the search box.
    Pick { nullable: bool },
}

/// The foreign key of one cell.
pub(super) struct ReferenceCell {
    pub foreign_key: ForeignKey,
    /// The place in the key of the cell's column.
    pub place: usize,
    /// The row's value for each column of the key; `None` for `NULL` or a
    /// default.
    pub values: Vec<Option<String>>,
    /// The columns of the cell's own table.
    pub own: Vec<ColumnInfo>,
}

pub(super) enum ReferenceEvent {
    /// Write this key, in key order.
    Picked(Vec<String>),
    SetNull,
    OpenTable(TableRef),
    /// The columns to show from now on, by name.
    ShowColumns(Vec<String>),
    Close,
    /// The keyboard went elsewhere.
    Left,
}

/// What Enter in the inline editor writes.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Choice {
    /// The key of the highlighted row.
    Row(Vec<String>),
    /// The text as typed.
    Typed,
    /// Nothing: the column cannot hold the text, and no row is highlighted.
    Nothing,
}

enum Rows {
    Loading,
    Ready(Box<Found>),
    Failed(SharedString),
}

/// The rows that answer one search.
struct Found {
    /// The search text; blank for the rows from the current key on.
    text: String,
    rows: Vec<Vec<Cell>>,
    /// The first row has exactly the typed key.
    exact: bool,
    /// The last read, and how many rows the reads of this search returned.
    read: Browse,
    returned: usize,
    tail: Tail,
}

/// What follows the rows read so far.
enum Tail {
    End,
    More,
    Reading,
    Failed(SharedString),
}

pub(super) struct Reference {
    driver: Arc<dyn SqlDriver>,
    cell: ReferenceCell,
    mode: Mode,
    /// `None` until the referenced table's columns are known.
    reads: Option<ReferencedRows>,
    /// The search text now; `rows` may still answer an older one.
    typed: String,
    rows: Rows,
    /// The read in flight. A newer one takes its place, which drops the
    /// answer of the older one.
    reading: Task<()>,
    /// The row that Enter picks.
    highlight: Option<usize>,
    /// The referenced row, once read.
    current: Option<Vec<Cell>>,
    /// The columns to show, by name, as the user picked them.
    wanted: Option<Vec<String>>,
    /// The width of each column, from the first rows read.
    widths: Vec<Pixels>,
    /// The search box of the column menu, while that is open.
    column_menu: Option<Entity<InputState>>,
    /// The cell on screen.
    anchor: Option<Bounds<Pixels>>,
    focus_handle: FocusHandle,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ReferenceEvent> for Reference {}

impl Reference {
    pub fn peek(
        driver: Arc<dyn SqlDriver>,
        cell: ReferenceCell,
        wanted: Option<Vec<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let table = &cell.foreign_key.referenced_table.name;
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(format!("Search {table}")));
        let focus_handle = cx.focus_handle();
        let subscriptions = vec![
            cx.subscribe(&search, |this, search, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.search(search.read(cx).value().to_string(), cx);
                }
            }),
            cx.on_focus_out(&focus_handle, window, |_, _, _, cx| {
                cx.emit(ReferenceEvent::Left)
            }),
        ];
        search.update(cx, |search, cx| search.focus(window, cx));
        Self::new(
            driver,
            cell,
            Mode::Peek { search },
            wanted,
            focus_handle,
            subscriptions,
            cx,
        )
    }

    pub fn pick(
        driver: Arc<dyn SqlDriver>,
        cell: ReferenceCell,
        wanted: Option<Vec<String>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let nullable = cell.foreign_key.columns.iter().all(|pair| {
            cell.own
                .iter()
                .any(|info| info.column.name == pair.column && info.nullable)
        });
        let focus_handle = cx.focus_handle();
        Self::new(
            driver,
            cell,
            Mode::Pick { nullable },
            wanted,
            focus_handle,
            Vec::new(),
            cx,
        )
    }

    fn new(
        driver: Arc<dyn SqlDriver>,
        cell: ReferenceCell,
        mode: Mode,
        wanted: Option<Vec<String>>,
        focus_handle: FocusHandle,
        subscriptions: Vec<Subscription>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            driver,
            cell,
            mode,
            reads: None,
            typed: String::new(),
            rows: Rows::Loading,
            reading: Task::ready(()),
            highlight: None,
            current: None,
            wanted,
            widths: Vec::new(),
            column_menu: None,
            anchor: None,
            focus_handle,
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        this.read(Duration::ZERO, cx);
        this
    }

    /// Where the cell is on screen. The popover shows once this is known.
    pub fn set_anchor(&mut self, anchor: Bounds<Pixels>, cx: &mut Context<Self>) {
        if self.anchor != Some(anchor) {
            self.anchor = Some(anchor);
            cx.notify();
        }
    }

    pub fn table(&self) -> &TableRef {
        &self.cell.foreign_key.referenced_table
    }

    /// How many columns the key has.
    pub fn key_len(&self) -> usize {
        self.cell.foreign_key.columns.len()
    }

    pub fn choosing_columns(&self) -> bool {
        self.column_menu.is_some()
    }

    /// Shows the rows that match `text` once the typing pauses. Until they
    /// are here the older rows stay on screen and none is highlighted.
    pub fn search(&mut self, text: String, cx: &mut Context<Self>) {
        self.typed = text;
        self.highlight = None;
        if matches!(self.rows, Rows::Failed(_)) {
            self.rows = Rows::Loading;
        }
        self.read(SEARCH_DELAY, cx);
        cx.notify();
    }

    fn picks(&self) -> bool {
        matches!(self.mode, Mode::Pick { .. })
    }

    /// Whether the rows answer the text typed now.
    fn settled(&self) -> bool {
        match &self.rows {
            Rows::Loading => false,
            Rows::Ready(found) => found.text == self.typed && !matches!(found.tail, Tail::Reading),
            Rows::Failed(_) => true,
        }
    }

    /// What Enter writes.
    pub fn choice(&self) -> Choice {
        if let Some(key) = self
            .highlight
            .and_then(|index| self.row(index))
            .and_then(|row| self.key_of(row))
        {
            return Choice::Row(key);
        }
        match self.typed_as() {
            Typed::Words => Choice::Nothing,
            Typed::Key | Typed::Either => Choice::Typed,
        }
    }

    /// Whether to keep the typed text when the user goes on to the next cell
    /// (`stepping`) or clicks elsewhere. Words that only searched are not a
    /// value.
    pub fn keeps_typed(&self, stepping: bool) -> bool {
        match self.typed_as() {
            Typed::Key => true,
            Typed::Words => false,
            Typed::Either => {
                stepping
                    || !self.settled()
                    || matches!(&self.rows, Rows::Ready(found) if found.exact)
            }
        }
    }

    fn typed_as(&self) -> Typed {
        let name = &self.cell.foreign_key.columns[self.cell.place].column;
        let own = self.cell.own.iter().find(|info| info.column.name == *name);
        own.map_or(Typed::Either, |info| Typed::of(&self.typed, &info.column))
    }

    /// Highlights the row `by` places from the highlighted one.
    pub fn move_highlight(&mut self, by: isize, cx: &mut Context<Self>) {
        let len = self.len();
        if len == 0 {
            return;
        }
        let next = match self.highlight {
            Some(index) => index.saturating_add_signed(by).min(len - 1),
            None if by < 0 => len - 1,
            // The current row is no change, so the first step skips it.
            None => (0..len)
                .find(|&index| self.row(index).is_some_and(|row| !self.is_current(row)))
                .unwrap_or(0),
        };
        self.highlight = Some(next);
        self.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// The key that the cell holds now, when no part of it is `NULL`.
    fn current_key(&self) -> Option<Vec<String>> {
        self.cell.values.iter().cloned().collect()
    }

    fn key_of(&self, row: &[Cell]) -> Option<Vec<String>> {
        self.reads
            .as_ref()?
            .key()
            .iter()
            .map(|&index| match row.get(index)? {
                Cell::Text(text) => Some(text.clone()),
                Cell::Null | Cell::Bytes { .. } => None,
            })
            .collect()
    }

    fn is_current(&self, row: &[Cell]) -> bool {
        self.key_of(row)
            .zip(self.current_key())
            .is_some_and(|(key, current)| same_key(&key, &current, self.driver.dialect()))
    }

    /// The current row, listed after the matches of a search that lacks it.
    fn pinned(&self) -> Option<&Vec<Cell>> {
        let Rows::Ready(found) = &self.rows else {
            return None;
        };
        let current = self.current.as_ref()?;
        let listed = self.picks()
            && matches!(found.tail, Tail::End)
            && !found.text.trim().is_empty()
            && !found.rows.iter().any(|row| self.is_current(row));
        listed.then_some(current)
    }

    fn len(&self) -> usize {
        match &self.rows {
            Rows::Ready(found) => found.rows.len() + usize::from(self.pinned().is_some()),
            Rows::Loading | Rows::Failed(_) => 0,
        }
    }

    fn row(&self, index: usize) -> Option<&Vec<Cell>> {
        let Rows::Ready(found) = &self.rows else {
            return None;
        };
        found
            .rows
            .get(index)
            .or_else(|| (index == found.rows.len()).then(|| self.pinned()).flatten())
    }

    /// Reads the rows for the text typed now, after `delay`.
    fn read(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let driver = self.driver.clone();
        let table = self.cell.foreign_key.referenced_table.clone();
        let text = self.typed.clone();
        self.reading = cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let Ok(known) = this.update(cx, |this, _| this.reads.clone()) else {
                return;
            };
            let reads = match known {
                Some(reads) => reads,
                None => {
                    let describing = {
                        let driver = driver.clone();
                        krust_core::spawn(async move { driver.describe(&table).await })
                    };
                    let described = joined(describing.await);
                    let Ok(Some(reads)) = this.update(cx, |this, cx| match described {
                        Ok(details) => {
                            let cell = &this.cell;
                            let reads =
                                ReferencedRows::new(&cell.foreign_key, &cell.own, &details);
                            this.reads = Some(reads.clone());
                            Some(reads)
                        }
                        Err(error) => {
                            this.failed(error, cx);
                            None
                        }
                    }) else {
                        return;
                    };
                    reads
                }
            };
            let Ok(plan) = this.update(cx, |this, _| this.plan(&reads, &text)) else {
                return;
            };
            if let Some(exact) = plan.exact {
                // The server may refuse the text for the key's type. The
                // search below still answers.
                let found = browse(&driver, exact).await.ok();
                if let Some(row) = found.and_then(|set| set.rows().next().map(<[Cell]>::to_vec)) {
                    let shown = Found {
                        text: text.clone(),
                        rows: vec![row],
                        exact: true,
                        read: plan.rows.clone(),
                        returned: 0,
                        tail: Tail::Reading,
                    };
                    if this.update(cx, |this, cx| this.start(shown, cx)).is_err() {
                        return;
                    }
                }
            }
            let answer = browse(&driver, plan.rows.clone()).await;
            this.update(cx, |this, cx| match answer {
                Ok(set) => {
                    let started =
                        matches!(&this.rows, Rows::Ready(found) if found.text == text && found.exact);
                    if !started {
                        let none = Found {
                            text,
                            rows: Vec::new(),
                            exact: false,
                            read: plan.rows,
                            returned: 0,
                            tail: Tail::Reading,
                        };
                        this.start(none, cx);
                    }
                    this.append(set, cx);
                }
                Err(error) => this.failed(error, cx),
            })
            .ok();
        });
    }

    /// The reads that answer `text`.
    fn plan(&self, reads: &ReferencedRows, text: &str) -> Plan {
        if text.trim().is_empty() {
            return Plan {
                exact: None,
                rows: match self.current_key() {
                    Some(key) => reads.from_key(&key),
                    None => reads.first(),
                },
            };
        }
        // The other columns of a composite key keep their values.
        let exact = (self.typed_as() != Typed::Words).then(|| {
            let mut key: Vec<(usize, &str)> = vec![(self.cell.place, text)];
            for (place, value) in self.cell.values.iter().enumerate() {
                if let Some(value) = value.as_deref().filter(|_| place != self.cell.place) {
                    key.push((place, value));
                }
            }
            Browse {
                limit: 1,
                ..reads.exact(&key)
            }
        });
        Plan {
            exact,
            rows: reads.matching(text),
        }
    }

    /// Shows the first rows of an answer in place of the older rows.
    fn start(&mut self, found: Found, cx: &mut Context<Self>) {
        self.highlight = (found.exact && self.picks()).then_some(0);
        self.rows = Rows::Ready(Box::new(found));
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    /// Adds a page to the rows of the search that asked for it.
    fn append(&mut self, page: ResultSet, cx: &mut Context<Self>) {
        // A typed key that no row has is not a search for the rows that
        // contain it, so Enter must not pick one of them.
        let highlights = self.picks() && self.typed_as() != Typed::Key;
        let Rows::Ready(found) = &self.rows else {
            return;
        };
        let exact = found.exact.then(|| self.key_of(&found.rows[0])).flatten();
        let rows: Vec<Vec<Cell>> = page
            .rows()
            .filter(|row| exact.is_none() || self.key_of(row) != exact)
            .map(<[Cell]>::to_vec)
            .collect();
        let first = found.returned == 0;
        if first && found.text.trim().is_empty() {
            self.current = rows.first().filter(|row| self.is_current(row)).cloned();
        }
        let Rows::Ready(found) = &mut self.rows else {
            return;
        };
        found.returned += page.len();
        found.rows.extend(rows);
        if self.widths.is_empty()
            && !found.rows.is_empty()
            && let Some(reads) = &self.reads
        {
            self.widths = column_widths(reads.columns(), &found.rows);
        }
        found.tail = if page.len() < REFERENCED_PAGE_ROWS as usize {
            Tail::End
        } else {
            Tail::More
        };
        if first
            && highlights
            && self.highlight.is_none()
            && !found.rows.is_empty()
            && !found.text.trim().is_empty()
        {
            self.highlight = Some(0);
        }
        cx.notify();
    }

    /// Reads the next page once the last rows come into view.
    fn read_on(&mut self, visible: &Range<usize>, cx: &mut Context<Self>) {
        let (Rows::Ready(found), Some(reads)) = (&mut self.rows, &self.reads) else {
            return;
        };
        // Once the user types on, the next read is the one for the new text.
        let more = matches!(found.tail, Tail::More) && found.text == self.typed;
        if !more || visible.end + LOOKAHEAD < found.rows.len() {
            return;
        }
        let Some(last) = found.rows.last() else {
            return;
        };
        found.read = reads.after(&found.read, last, found.returned);
        found.tail = Tail::Reading;
        let (driver, read) = (self.driver.clone(), found.read.clone());
        self.reading = cx.spawn(async move |this, cx| {
            let answer = browse(&driver, read).await;
            this.update(cx, |this, cx| match (answer, &mut this.rows) {
                (Ok(page), _) => this.append(page, cx),
                (Err(error), Rows::Ready(found)) => {
                    found.tail = Tail::Failed(error);
                    cx.notify();
                }
                (Err(_), _) => {}
            })
            .ok();
        });
        cx.notify();
    }

    fn failed(&mut self, error: SharedString, cx: &mut Context<Self>) {
        self.highlight = None;
        self.rows = Rows::Failed(error);
        cx.notify();
    }

    /// The columns on screen with their widths.
    fn sized_columns(&self) -> Vec<(usize, Pixels)> {
        let columns = self.shown_columns().into_iter();
        let mut columns: Vec<(usize, Pixels)> = columns
            .filter_map(|index| Some((index, *self.widths.get(index)?)))
            .collect();
        if self.picks()
            && let Some((_, width)) = columns.last_mut()
        {
            *width += CURRENT_VALUE_WIDTH;
        }
        columns
    }

    /// The columns on screen, the key first.
    fn shown_columns(&self) -> Vec<usize> {
        let Some(reads) = &self.reads else {
            return Vec::new();
        };
        match &self.wanted {
            Some(wanted) => {
                let picked = reads.columns().iter().enumerate();
                let picked = picked
                    .filter(|(index, column)| {
                        !reads.key().contains(index) && wanted.contains(&column.name)
                    })
                    .map(|(index, _)| index);
                reads.key().iter().copied().chain(picked).collect()
            }
            None => first_columns(&self.widths, reads.key(), MIN_WIDTH),
        }
    }

    fn toggle_column(&mut self, column: usize, cx: &mut Context<Self>) {
        let mut shown = self.shown_columns();
        match shown.iter().position(|shown| *shown == column) {
            Some(at) => {
                shown.remove(at);
            }
            None => shown.push(column),
        }
        if let Some(reads) = &self.reads {
            let names: Vec<String> = shown
                .iter()
                .map(|&index| reads.columns()[index].name.clone())
                .collect();
            self.wanted = Some(names.clone());
            cx.emit(ReferenceEvent::ShowColumns(names));
        }
        cx.notify();
    }

    fn open_column_menu(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.column_menu = open.then(|| {
            let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search columns"));
            search.update(cx, |search, cx| search.focus(window, cx));
            cx.observe(&search, |_, _, cx| cx.notify()).detach();
            search
        });
        cx.notify();
    }
}

/// The reads that answer one search: the row with the typed key, then the
/// rows to list.
struct Plan {
    exact: Option<Browse>,
    rows: Browse,
}

async fn browse(driver: &Arc<dyn SqlDriver>, read: Browse) -> Result<ResultSet, SharedString> {
    let driver = driver.clone();
    joined(krust_core::spawn(async move { driver.browse(&read).await }).await)
}

/// Whether two keys name the same row. MariaDB's usual collations ignore
/// case, so a foreign key there may spell its row's key differently.
fn same_key(a: &[String], b: &[String], dialect: Dialect) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| match dialect {
            Dialect::Postgres => a == b,
            Dialect::MariaDb => a.eq_ignore_ascii_case(b),
        })
}

/// A width for each column that fits its name and the values of `rows`.
fn column_widths(columns: &[Column], rows: &[Vec<Cell>]) -> Vec<Pixels> {
    columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let longest = rows
                .iter()
                .map(|row| match &row[index] {
                    Cell::Null => 4,
                    Cell::Text(text) => text.chars().take(64).count(),
                    Cell::Bytes { .. } => 16,
                })
                .max()
                .unwrap_or(0);
            let chars = longest.max(column.name.chars().count());
            px((chars as f32 * 8. + 24.).clamp(64., 240.))
        })
        .collect()
}

/// The key, then the first other columns that fit in `width` with it.
fn first_columns(widths: &[Pixels], key: &[usize], width: Pixels) -> Vec<usize> {
    let mut shown = key.to_vec();
    let mut used: Pixels = key
        .iter()
        .filter_map(|&index| widths.get(index))
        .copied()
        .sum();
    for (index, column) in widths.iter().enumerate() {
        if key.contains(&index) {
            continue;
        }
        used += *column;
        if used > width {
            break;
        }
        shown.push(index);
    }
    shown
}

/// `3 matches in id, name, email`, or `50+ matches in …` while there are
/// more rows than the ones read.
fn matches_text(rows: usize, more: bool, columns: &[&str]) -> String {
    let count = match (rows, more) {
        (0, false) => "No matches".to_owned(),
        (1, false) => "1 match".to_owned(),
        (rows, false) => format!("{rows} matches"),
        (rows, true) => format!("{rows}+ matches"),
    };
    let named = &columns[..columns.len().min(3)];
    let rest = columns.len() - named.len();
    let rest = if rest > 0 {
        format!(" and {rest} more")
    } else {
        String::new()
    };
    format!("{count} in {}{rest}", named.join(", "))
}

/// The side of the cell the popover opens on, and the rows that fit there:
/// below, unless a full popover fits only above or there is more room above.
/// Both hold while a search changes the number of rows.
fn place(anchor: Bounds<Pixels>, viewport: Size<Pixels>) -> (Placement, usize) {
    let below = viewport.height - WINDOW_MARGIN - anchor.bottom() - GAP;
    let above = anchor.top() - WINDOW_MARGIN - GAP;
    let full = CHROME_HEIGHT + ROW_HEIGHT * MAX_ROWS as f32;
    let (side, room) = if below >= full || below >= above {
        (Placement::Bottom, below)
    } else {
        (Placement::Top, above)
    };
    let rows = ((room - CHROME_HEIGHT) / ROW_HEIGHT).floor() as isize;
    (
        side,
        rows.clamp(MIN_ROWS as isize, MAX_ROWS as isize) as usize,
    )
}

impl Render for Reference {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(anchor) = self.anchor else {
            return Empty.into_any_element();
        };
        let palette = Palette::of(cx);
        let (side, fitting) = place(anchor, window.viewport_size());
        let columns = self.sized_columns();
        let shown = columns.len();
        let total: Pixels = columns.iter().map(|(_, width)| *width).sum();
        let max_width = MAX_WIDTH.min(window.viewport_size().width - WINDOW_MARGIN * 2.);
        let width = (total + ROW_PAD_X * 2. + px(2.)).clamp(MIN_WIDTH.min(max_width), max_width);
        let table = &self.cell.foreign_key.referenced_table;
        let title = SharedString::from(format!("{}.{}", table.schema, table.name));

        let panel = v_flex()
            .id("reference")
            .test_support()
            .role(Role::Dialog)
            .aria_label(title.clone())
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .w(width)
            .bg(cx.theme().popover)
            .border_1()
            .border_color(palette.border)
            .rounded(px(8.))
            .shadow_lg()
            .overflow_hidden()
            .text_size(px(13.))
            .text_color(palette.text)
            // The search box keeps the keyboard. For a picker that is the
            // inline editor, which writes its text when it loses it.
            .on_any_mouse_down(|_, window, _| window.prevent_default())
            .map(|panel| match &self.mode {
                Mode::Peek { .. } => panel
                    .on_action(cx.listener(|this, _: &ClosePeek, window, cx| {
                        // The search box of the column menu gets here too.
                        match &this.mode {
                            Mode::Peek { search } if this.choosing_columns() => {
                                search
                                    .clone()
                                    .update(cx, |search, cx| search.focus(window, cx));
                                this.open_column_menu(false, window, cx);
                            }
                            _ => cx.emit(ReferenceEvent::Close),
                        }
                    }))
                    .on_action(cx.listener(|this, _: &ScrollUp, _, cx| this.scroll_by(-1., cx)))
                    .on_action(cx.listener(|this, _: &ScrollDown, _, cx| this.scroll_by(1., cx)))
                    .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                        // The column menu reaches past this popover.
                        if this.choosing_columns() {
                            return;
                        }
                        // The press gives the keyboard to what it lands on,
                        // if that takes it.
                        cx.defer_in(window, |this, window, cx| {
                            let stays = this.focus_handle.contains_focused(window, cx);
                            cx.emit(match stays {
                                true => ReferenceEvent::Close,
                                false => ReferenceEvent::Left,
                            });
                        });
                    })),
                Mode::Pick { .. } => panel,
            })
            .child(self.render_header(title, &palette, cx))
            .child(self.render_rows(columns, width - px(2.), fitting, &palette, cx))
            .child(self.render_footer(shown, &palette, cx));
        deferred(
            Positioner::side(anchor)
                .placement(side)
                .align(Align::Start)
                .offset(GAP)
                .margin(WINDOW_MARGIN)
                .occlude()
                .child(panel),
        )
        .with_priority(1)
        .into_any_element()
    }
}

impl Reference {
    /// Up and Down in the search box of a peek.
    fn scroll_by(&self, rows: f32, cx: &mut Context<Self>) {
        let handle = self.scroll.0.borrow().base_handle.clone();
        let mut offset = handle.offset();
        let last = -handle.max_offset().y;
        offset.y = (offset.y - ROW_HEIGHT * rows).clamp(last, px(0.));
        handle.set_offset(offset);
        cx.notify();
    }

    /// What the rows are: the key they start at, or how many match.
    fn status(&self) -> (SharedString, bool) {
        if self.typed.trim().is_empty() {
            let key = self.current_key().map(|values| {
                let pairs = self.cell.foreign_key.columns.iter().zip(values);
                let pairs: Vec<String> = pairs
                    .map(|(pair, value)| format!("{} = {value}", pair.referenced_column))
                    .collect();
                pairs.join(", ")
            });
            return (key.unwrap_or_default().into(), true);
        }
        let text = match (&self.rows, &self.reads) {
            (Rows::Failed(_), _) => String::new(),
            (Rows::Ready(found), Some(reads)) if self.settled() => {
                let searched: Vec<&str> = reads.searched().map(|c| c.name.as_str()).collect();
                let more = !matches!(found.tail, Tail::End);
                matches_text(found.rows.len(), more, &searched)
            }
            _ => "Searching…".to_owned(),
        };
        (text.into(), false)
    }

    /// Says that no row has the cell's key, as after a delete that skipped the
    /// constraint, or for a key the user typed.
    fn missing(&self) -> SharedString {
        format!("No row has {}", self.status().0).into()
    }

    fn render_header(
        &self,
        title: SharedString,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (status, is_key) = self.status();
        let color = if is_key {
            cx.theme().info
        } else {
            palette.muted
        };
        h_flex()
            .h(HEADER_HEIGHT)
            .flex_none()
            .px_3()
            .gap_3()
            .child(
                Label::new(title)
                    .id("reference-title")
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                div()
                    .id("reference-status")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(status.clone())
                    .flex_1()
                    .min_w(px(96.))
                    .truncate()
                    .text_color(color)
                    .child(status.clone())
                    .when(!status.is_empty(), |line| {
                        line.tooltip(move |window, cx| {
                            Tooltip::new(status.clone()).build(window, cx)
                        })
                    }),
            )
            .map(|header| match &self.mode {
                Mode::Peek { search } => {
                    let table = self.cell.foreign_key.referenced_table.clone();
                    header
                        .child(
                            div()
                                .w(px(190.))
                                .flex_none()
                                .child(Input::new(search).id("reference-search").small()),
                        )
                        .child(
                            Button::new("reference-open-table")
                                .ghost()
                                .small()
                                .label("Open table")
                                .child(lucide("arrow-up-right").size(px(12.)))
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(ReferenceEvent::OpenTable(table.clone()));
                                })),
                        )
                }
                Mode::Pick { nullable } => header.when(*nullable, |header| {
                    header.child(
                        Button::new("reference-set-null")
                            .outline()
                            .small()
                            .label("Set NULL")
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(ReferenceEvent::SetNull);
                            })),
                    )
                }),
            })
    }

    fn render_rows(
        &self,
        columns: Vec<(usize, Pixels)>,
        width: Pixels,
        fitting: usize,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let line = |id: &'static str, text: SharedString, color: Hsla| {
            div()
                .id(id)
                .test_support()
                .aria_label(text.clone())
                .px_3()
                .py(px(5.))
                .border_t_1()
                .border_color(palette.border)
                .text_color(color)
                .child(text)
        };
        let reads = match (&self.rows, &self.reads) {
            (Rows::Failed(error), _) => {
                return line("reference-error", error.clone(), palette.danger).into_any_element();
            }
            (Rows::Ready(_), Some(reads)) => reads,
            _ => {
                return line("reference-loading", "Reading rows…".into(), palette.muted)
                    .into_any_element();
            }
        };
        let len = self.len();
        if len == 0 {
            let text = match (self.typed.trim().is_empty(), self.current_key()) {
                (false, _) => "No matches".into(),
                (true, None) => "This table has no rows.".into(),
                (true, Some(_)) => self.missing(),
            };
            return line("reference-empty", text, palette.muted).into_any_element();
        }
        let total: Pixels = columns.iter().map(|(_, width)| *width).sum();
        let names = columns.iter().enumerate().map(|(at, &(index, width))| {
            let column = &reads.columns()[index];
            let color = if reads.key().contains(&index) {
                palette.warning
            } else {
                palette.text
            };
            cell_box(at + 1 == columns.len(), width)
                .text_size(px(12.))
                .text_color(color)
                .child(SharedString::from(column.name.clone()))
        });
        let names = h_flex()
            .h(ROW_HEIGHT)
            .flex_none()
            .px(ROW_PAD_X)
            .border_y_1()
            .border_color(palette.border)
            .children(names);
        let rows = uniform_list(
            "reference-rows",
            len,
            cx.processor(move |this, visible: Range<usize>, _, cx| {
                this.read_on(&visible, cx);
                visible
                    .filter_map(|index| this.render_row(index, &columns, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .h(ROW_HEIGHT * len.min(fitting) as f32);
        div()
            .id("reference-table")
            .test_support()
            .role(Role::ListBox)
            .aria_label("Rows")
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .child(
                v_flex()
                    .w((total + ROW_PAD_X * 2.).max(width))
                    .child(names)
                    .child(rows),
            )
            .into_any_element()
    }

    fn render_row(
        &self,
        index: usize,
        columns: &[(usize, Pixels)],
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let palette = Palette::of(cx);
        let mono = cx.theme().mono_font_family.clone();
        let info = cx.theme().info;
        let reads = self.reads.as_ref()?;
        let row = self.row(index)?;
        let picks = self.picks();
        let current = self.is_current(row);
        let highlighted = self.highlight == Some(index);
        let label: Vec<String> = columns
            .iter()
            .map(|&(column, _)| match &row[column] {
                Cell::Null => "NULL".to_owned(),
                Cell::Text(text) => one_line(text).to_string(),
                Cell::Bytes { len, .. } => format!("{len} bytes"),
            })
            .collect();
        let cells = columns.iter().enumerate().map(|(at, &(column, width))| {
            let last = at + 1 == columns.len();
            let key = if reads.key().contains(&column) {
                ColumnKey::Primary
            } else {
                ColumnKey::Plain
            };
            let shown = match &row[column] {
                Cell::Null => Shown::Null,
                Cell::Text(text) => Shown::Text(text),
                Cell::Bytes { len, preview } => Shown::Bytes { len: *len, preview },
            };
            let kind = reads.columns()[column].kind;
            let value = render_value_element(shown, kind, key, &palette, info, mono.clone());
            cell_box(last, width)
                .id(("reference-cell", column))
                .flex()
                .gap_2()
                .child(div().flex_1().min_w_0().child(value))
                .when(picks && current && last, |cell| {
                    let tag = div().flex_none().text_size(px(12.)).text_color(info);
                    cell.child(tag.child("Current value"))
                })
        });
        let tint = if highlighted {
            Some(palette.accent.opacity(0.18))
        } else {
            current.then(|| info.opacity(0.14))
        };
        Some(
            h_flex()
                .id(("reference-row", index))
                .test_support()
                .role(Role::ListBoxOption)
                .aria_label(SharedString::from(label.join(" · ")))
                .aria_selected(highlighted)
                .when(current, |row| row.aria_description("Current value"))
                .h(ROW_HEIGHT)
                .w_full()
                .px(ROW_PAD_X)
                .children(cells)
                .map(|row| match tint {
                    Some(tint) => row.bg(tint),
                    None => row.hover(|row| row.bg(palette.hover)),
                })
                .when(picks, |row| {
                    row.cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(key) = this.row(index).and_then(|row| this.key_of(row)) {
                                cx.emit(ReferenceEvent::Picked(key));
                            }
                        }))
                })
                .into_any_element(),
        )
    }

    fn render_footer(
        &self,
        shown: usize,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let all = self.reads.as_ref().map_or(0, |reads| reads.columns().len());
        let note = match &self.rows {
            Rows::Ready(found) => match &found.tail {
                Tail::Failed(error) => Some((error.clone(), palette.danger)),
                _ if found.text.trim().is_empty()
                    && !found.rows.is_empty()
                    && self.current_key().is_some()
                    && self.current.is_none() =>
                {
                    Some((self.missing(), palette.warning))
                }
                _ => None,
            },
            Rows::Loading | Rows::Failed(_) => None,
        };
        h_flex()
            .h(ROW_HEIGHT)
            .flex_none()
            .px_1()
            .gap_2()
            .border_t_1()
            .border_color(palette.border)
            .when(all > 0 && !self.widths.is_empty(), |footer| {
                footer.child(self.render_column_menu(shown, all, cx))
            })
            .when_some(note, |footer, (note, color)| {
                footer.child(
                    div()
                        .id("reference-note")
                        .test_support()
                        .aria_label(note.clone())
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.))
                        .text_color(color)
                        .child(note),
                )
            })
    }

    /// `5 of 14 columns`, and the menu it opens to pick them.
    fn render_column_menu(
        &self,
        shown: usize,
        all: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let content = this.clone();
        Popover::new("reference-columns")
            .anchor(Anchor::BottomLeft)
            .open(self.choosing_columns())
            .on_open_change(move |open, window, cx| {
                let open = *open;
                this.update(cx, |this, cx| this.open_column_menu(open, window, cx))
                    .ok();
            })
            .p_2()
            .w(px(240.))
            .trigger(
                Button::new("reference-columns-open")
                    .ghost()
                    .xsmall()
                    .label(format!("{shown} of {all} columns"))
                    .dropdown_caret(true),
            )
            .content(move |_, _, cx| {
                content
                    .update(cx, |this, cx| this.render_columns(cx))
                    .unwrap_or_else(|_| Empty.into_any_element())
            })
    }

    fn render_columns(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let (Some(search), Some(reads)) = (&self.column_menu, &self.reads) else {
            return Empty.into_any_element();
        };
        let palette = Palette::of(cx);
        let wanted = search.read(cx).value().trim().to_lowercase();
        let shown = self.shown_columns();
        let listed: Vec<(usize, &Column)> = reads
            .columns()
            .iter()
            .enumerate()
            .filter(|(_, column)| column.name.to_lowercase().contains(&wanted))
            .collect();
        v_flex()
            .gap_2()
            .child(Input::new(search).id("reference-columns-search").small())
            .child(
                v_flex()
                    .id("reference-columns-list")
                    .test_support()
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .gap_1()
                    .when(listed.is_empty(), |list| {
                        list.child(Label::new("No matches").text_color(palette.muted))
                    })
                    .children(listed.into_iter().map(|(index, column)| {
                        Checkbox::new(SharedString::from(format!(
                            "reference-column:{}",
                            column.name
                        )))
                        .checked(shown.contains(&index))
                        // The key is what the popover is about.
                        .disabled(reads.key().contains(&index))
                        .label(column.name.clone())
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_column(index, cx)))
                    })),
            )
            .into_any_element()
    }
}

/// The box of one column in a row; the last one takes the room left.
fn cell_box(last: bool, width: Pixels) -> Div {
    div()
        .flex_none()
        .w(width)
        .when(last, |cell| cell.flex_1().min_w(width))
        .px(CELL_PAD_X)
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Bounds, base::Placement, point, px, size};
    use krust_core::{
        model::{Cell, Column, ColumnKind},
        sql::Dialect,
    };

    use super::{column_widths, first_columns, matches_text, place, same_key};

    #[test]
    fn the_first_columns_that_fit_show_after_the_key() {
        let widths = [150., 70., 200., 100., 100., 90.].map(px);
        assert_eq!(first_columns(&widths, &[1], px(660.)), [1, 0, 2, 3, 4]);
        // A column that does not fit ends the list, so no later one jumps in.
        assert_eq!(first_columns(&widths, &[1], px(230.)), [1, 0]);
        // A composite key keeps its order and always shows.
        assert_eq!(first_columns(&widths, &[4, 2], px(100.)), [4, 2]);
    }

    #[test]
    fn a_column_is_as_wide_as_its_name_or_its_values() {
        let column = |name: &str| Column {
            name: name.into(),
            db_type: "text".into(),
            kind: ColumnKind::Text,
        };
        let columns = [column("id"), column("customer_reference"), column("note")];
        let rows = [
            vec![
                Cell::Text("9007199254740993".into()),
                Cell::Null,
                Cell::Text("x".repeat(500)),
            ],
            vec![Cell::Text("1".into()), Cell::Null, Cell::Null],
        ];
        let widths = column_widths(&columns, &rows);
        assert!(widths[0] >= px(16. * 7.8), "a long key is not cut");
        assert!(widths[1] > widths[0]);
        assert_eq!(widths[2], px(240.), "long text does not push the rest out");
        assert_eq!(column_widths(&columns, &[]).len(), 3);
    }

    #[test]
    fn the_match_count_says_when_there_are_more() {
        let columns = ["id", "name", "email"];
        assert_eq!(
            matches_text(3, false, &columns),
            "3 matches in id, name, email"
        );
        assert_eq!(matches_text(1, false, &["id"]), "1 match in id");
        assert_eq!(
            matches_text(50, true, &columns),
            "50+ matches in id, name, email"
        );
        assert_eq!(matches_text(0, false, &["id"]), "No matches in id");
        assert_eq!(
            matches_text(2, false, &["id", "a", "b", "c", "d"]),
            "2 matches in id, a, b and 2 more"
        );
    }

    #[test]
    fn the_popover_flips_above_when_there_is_no_room_below() {
        let cell = |top: f32| Bounds::new(point(px(400.), px(top)), size(px(110.), px(28.)));
        let window = size(px(1440.), px(900.));
        assert_eq!(place(cell(250.), window), (Placement::Bottom, 8));
        assert_eq!(place(cell(800.), window), (Placement::Top, 8));
        // Neither side holds a full popover: the roomier one, with less rows.
        let (side, rows) = place(cell(250.), size(px(800.), px(500.)));
        assert_eq!(side, Placement::Top);
        assert!((3..8).contains(&rows), "{rows}");
    }

    #[test]
    fn mariadb_keys_match_whatever_their_case() {
        let key = |text: &str| vec![text.to_owned(), "1".to_owned()];
        assert!(same_key(&key("US"), &key("US"), Dialect::Postgres));
        assert!(!same_key(&key("us"), &key("US"), Dialect::Postgres));
        assert!(same_key(&key("us"), &key("US"), Dialect::MariaDb));
        assert!(!same_key(&key("us"), &key("UK"), Dialect::MariaDb));
    }
}
