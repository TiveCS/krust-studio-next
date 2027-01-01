//! Row editing in the grid: the inline cell editor, delete marks and new
//! rows. The pending edits live in the grid's [`Edits`], keyed by primary
//! key, so they follow their rows through sort, filter and reload. Review &
//! apply ([`review`]) turns them into statements.
//!
//! [`Edits`]: krust_core::sql::edit::Edits

mod review;

use std::sync::Arc;

use gpui_kit::base::input::{Copy, Cut, Paste, SelectAll};
use gpui_kit::component::{
    ActiveTheme as _,
    input::{Input, InputEvent, InputState},
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    table::TableState,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
pub use krust_core::sql::edit::Target;
use krust_core::{
    model::{BYTES_PREVIEW_LEN, Cell, ColumnKind, Value},
    sql::{
        ColumnDefault, ColumnInfo,
        edit::{Entry, Place},
    },
};

pub use self::review::{Review, open_review};
use super::{
    CopyCell,
    bulk::many,
    grid::{
        CELL_FONT_SIZE, CELL_PAD_X, Grid, Line, OpenedValue, Peek, Shown, byte_size, hex, mono_kind,
    },
    reference::{Choice, Reference, ReferenceCell, ReferenceEvent},
    selection::{Selection, Spot},
};
use crate::{
    theme::Palette,
    value_editor::{
        Access, OpenInEditor, OpenValue, ValueEditor, ValueEditorEvent, needs_value_editor,
    },
};

actions!(
    table_browser,
    [
        EditCell,
        CancelEdit,
        CutCells,
        PasteCells,
        DeleteRow,
        OpenReview,
        ApplyReview,
        DuplicateRow,
        NextCell,
        PrevCell,
        SetCellNull,
        UseCellDefault,
        UndoEdit,
        RedoEdit,
        PeekReference,
        PrevReference,
        NextReference,
        SelectAllRows,
        ExtendUp,
        ExtendDown,
        ExtendLeft,
        ExtendRight,
        ExtendHome,
        ExtendEnd,
        ExtendPageUp,
        ExtendPageDown,
    ]
);

/// Where the keys of the rows on screen apply.
const ROWS: Option<&str> = Some("TableBrowser > DataTable");

pub(super) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("enter", EditCell, Some("TableBrowser > DataTable")),
        KeyBinding::new("f2", EditCell, Some("TableBrowser > DataTable")),
        KeyBinding::new(
            "shift-enter",
            OpenInEditor,
            Some("TableBrowser > DataTable"),
        ),
        KeyBinding::new("shift-enter", OpenInEditor, Some("CellEditor > Input")),
        KeyBinding::new("alt-enter", PeekReference, Some("TableBrowser > DataTable")),
        KeyBinding::new("up", PrevReference, Some("ReferenceEditor > Input")),
        KeyBinding::new("down", NextReference, Some("ReferenceEditor > Input")),
        KeyBinding::new("delete", DeleteRow, Some("TableBrowser > DataTable")),
        KeyBinding::new("shift-up", ExtendUp, ROWS),
        KeyBinding::new("shift-down", ExtendDown, ROWS),
        KeyBinding::new("shift-left", ExtendLeft, ROWS),
        KeyBinding::new("shift-right", ExtendRight, ROWS),
        KeyBinding::new("shift-home", ExtendHome, ROWS),
        KeyBinding::new("shift-end", ExtendEnd, ROWS),
        KeyBinding::new("shift-pageup", ExtendPageUp, ROWS),
        KeyBinding::new("shift-pagedown", ExtendPageDown, ROWS),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-a", SelectAllRows, ROWS),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-a", SelectAllRows, ROWS),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-x", CutCells, ROWS),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-x", CutCells, ROWS),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-v", PasteCells, ROWS),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-v", PasteCells, ROWS),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-z", UndoEdit, Some("TableBrowser > DataTable")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-z", UndoEdit, Some("TableBrowser > DataTable")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-z", UndoEdit, Some("Structure > DataTable")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-z", UndoEdit, Some("Structure > DataTable")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-y", RedoEdit, Some("TableBrowser > DataTable")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-y", RedoEdit, Some("Structure > DataTable")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-z", RedoEdit, Some("TableBrowser > DataTable")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-z", RedoEdit, Some("TableBrowser > DataTable")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-z", RedoEdit, Some("Structure > DataTable")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-z", RedoEdit, Some("Structure > DataTable")),
        // Bound after the input's own Escape/Tab, so they win inside the editor.
        KeyBinding::new("escape", CancelEdit, Some("CellEditor > Input")),
        KeyBinding::new("tab", NextCell, Some("CellEditor > Input")),
        KeyBinding::new("shift-tab", PrevCell, Some("CellEditor > Input")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-s", OpenReview, Some("TableBrowser")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-s", OpenReview, Some("TableBrowser")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-s", OpenReview, Some("CellEditor > Input")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-s", OpenReview, Some("CellEditor > Input")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-s", OpenReview, Some("Structure")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-s", OpenReview, Some("Structure")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-s", OpenReview, Some("StructureEditor > Input")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-s", OpenReview, Some("StructureEditor > Input")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-enter", ApplyReview, Some("ReviewDialog")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-enter", ApplyReview, Some("ReviewDialog")),
        #[cfg(target_os = "macos")]
        KeyBinding::new(
            "cmd-shift-d",
            DuplicateRow,
            Some("TableBrowser > DataTable"),
        ),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new(
            "ctrl-shift-d",
            DuplicateRow,
            Some("TableBrowser > DataTable"),
        ),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-d", DuplicateRow, ROWS),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-d", DuplicateRow, ROWS),
        #[cfg(target_os = "macos")]
        KeyBinding::new(
            "cmd-shift-backspace",
            SetCellNull,
            Some("TableBrowser > DataTable"),
        ),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new(
            "ctrl-shift-backspace",
            SetCellNull,
            Some("TableBrowser > DataTable"),
        ),
        #[cfg(target_os = "macos")]
        KeyBinding::new(
            "cmd-shift-backspace",
            SetCellNull,
            Some("CellEditor > Input"),
        ),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new(
            "ctrl-shift-backspace",
            SetCellNull,
            Some("CellEditor > Input"),
        ),
        #[cfg(target_os = "macos")]
        KeyBinding::new(
            "cmd-alt-backspace",
            UseCellDefault,
            Some("TableBrowser > DataTable"),
        ),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new(
            "ctrl-alt-backspace",
            UseCellDefault,
            Some("TableBrowser > DataTable"),
        ),
        #[cfg(target_os = "macos")]
        KeyBinding::new(
            "cmd-alt-backspace",
            UseCellDefault,
            Some("CellEditor > Input"),
        ),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new(
            "ctrl-alt-backspace",
            UseCellDefault,
            Some("CellEditor > Input"),
        ),
    ]);
}

/// The inline editor of one cell.
pub struct CellEditor {
    pub(super) target: Target,
    /// Data column.
    pub(super) column: usize,
    /// The row's cells when the edit began; a new row has none.
    row: Option<Vec<Cell>>,
    pub(super) input: Entity<InputState>,
    /// The user typed. Until then the editor writes nothing, so opening a
    /// `NULL` cell and pressing Enter does not turn it into empty text.
    touched: bool,
    /// The picker of a foreign key cell. It searches for what the user types.
    pub(super) reference: Option<(Entity<Reference>, Subscription)>,
    _events: Subscription,
}

/// Builds the inline cell input matching the grid cell's font size, font
/// family, height, and horizontal padding (accounting for the 1 px editor
/// border).
pub(crate) fn cell_input(
    input: &Entity<InputState>,
    kind: ColumnKind,
    mono: SharedString,
) -> Input {
    Styled::h_full(Input::new(input).id("cell-input").appearance(false))
        .py_0()
        .pl(CELL_PAD_X - px(1.))
        .pr_1()
        .text_size(CELL_FONT_SIZE)
        .when(mono_kind(kind), |el| el.font_family(mono))
}

impl CellEditor {
    /// The editor on the cell that its own is now, by `cell`.
    pub(super) fn moved(
        mut self,
        cell: impl FnOnce(
            &Target,
            &Option<Vec<Cell>>,
            usize,
        ) -> Option<(Target, Option<Vec<Cell>>, usize)>,
    ) -> Option<Self> {
        (self.target, self.row, self.column) = cell(&self.target, &self.row, self.column)?;
        Some(self)
    }

    pub(super) fn render(
        &self,
        row: usize,
        kind: ColumnKind,
        palette: &Palette,
        cx: &mut Context<TableState<Grid>>,
    ) -> impl IntoElement + ParentElement + use<> {
        let mono = cx.theme().mono_font_family.clone();
        let table = cx.entity().downgrade();
        let input = self.input.clone();
        let column = self.column;
        div()
            .id("cell-editor")
            .test_support()
            .key_context(match self.reference {
                Some(_) => "CellEditor ReferenceEditor",
                None => "CellEditor",
            })
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .gap_1()
            .pr_1()
            .bg(palette.elevated)
            .border_1()
            .border_color(palette.accent)
            .on_action(cx.listener(|table, _: &CancelEdit, window, cx| {
                Grid::close_editor(table, window, cx)
            }))
            .on_action(cx.listener(|table, _: &PrevReference, _, cx| {
                Grid::move_reference(table, -1, cx);
            }))
            .on_action(cx.listener(|table, _: &NextReference, _, cx| {
                Grid::move_reference(table, 1, cx);
            }))
            .on_action(cx.listener(move |table, _: &OpenInEditor, window, cx| {
                Grid::open_value_editor(table, row, column, window, cx)
            }))
            .on_action(cx.listener(|table, _: &NextCell, window, cx| {
                Grid::step_edit(table, true, window, cx)
            }))
            .on_action(cx.listener(|table, _: &PrevCell, window, cx| {
                Grid::step_edit(table, false, window, cx)
            }))
            .on_action(cx.listener(move |table, _: &SetCellNull, window, cx| {
                let nullable = table
                    .delegate()
                    .nullable(column..column + 1)
                    .next()
                    .is_some();
                if nullable {
                    Grid::write_editor(table, Some(Value::Null), window, cx);
                }
            }))
            .on_action(cx.listener(|table, _: &UseCellDefault, window, cx| {
                if matches!(
                    table.delegate().editing.as_ref().map(|e| &e.target),
                    Some(Target::Draft(_))
                ) {
                    Grid::write_editor(table, None, window, cx);
                }
            }))
            .context_menu(move |menu, window, cx| {
                editor_menu(menu, table.clone(), input.clone(), row, column, window, cx)
            })
            .child(div().flex_1().min_w_0().h_full().child(cell_input(
                &self.input,
                kind,
                mono.clone(),
            )))
            // The picker of a foreign key has its own Set NULL.
            .when(self.reference.is_none(), |editor| {
                editor.child(set_null_chip(palette, mono, cx))
            })
    }
}

/// Runs `close` on an inline editor that lost the keyboard. Closing gives the
/// keyboard to the rows, as Enter and Escape need it, but here the place that
/// the user went to keeps it.
pub(super) fn close_on_blur<T>(
    window: &mut Window,
    cx: &mut Context<T>,
    close: impl FnOnce(&mut Window, &mut Context<T>),
) {
    let taken = window.focused(cx);
    close(window, cx);
    if let Some(taken) = taken {
        window.focus(&taken, cx);
    }
}

/// The `NULL` chip of the inline editor. It acts on mouse down and keeps the
/// focus where it is, so the input does not lose it and write its text first.
fn set_null_chip(
    palette: &Palette,
    mono: SharedString,
    cx: &mut Context<TableState<Grid>>,
) -> impl IntoElement + use<> {
    let (hover, text) = (palette.hover, palette.text);
    div()
        .id("cell-set-null")
        .test_support()
        .role(Role::Button)
        .aria_label("Set NULL")
        .flex_none()
        .px_1()
        .rounded(px(3.))
        .font_family(mono)
        .text_size(px(10.))
        .text_color(palette.muted)
        .cursor_pointer()
        .hover(|chip| chip.bg(hover).text_color(text))
        .child("NULL")
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|table, _, window, cx| {
                cx.stop_propagation();
                window.prevent_default();
                Grid::write_editor(table, Some(Value::Null), window, cx);
            }),
        )
}

impl Grid {
    /// Opens the editor of table row `row`, data column `column`: inline, or
    /// the value editor for a value that an input cannot hold.
    pub(super) fn begin_edit(
        table: &mut TableState<Self>,
        row: usize,
        column: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        match table.delegate().editor_for(row, column) {
            Some(EditorKind::Inline | EditorKind::Pick) => {
                Self::begin_inline(table, row, column, window, cx)
            }
            Some(EditorKind::Value) => Self::open_value_editor(table, row, column, window, cx),
            Some(EditorKind::Peek) => Self::open_peek(table, row, column, window, cx),
            None => {}
        }
    }

    /// Goes on editing in the cell at `row` and `column`, after Tab or in a
    /// new row. A cell for the value editor is only selected: a dialog that
    /// opens on Tab would be in the way.
    pub(super) fn continue_edit(
        table: &mut TableState<Self>,
        row: usize,
        column: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        match table.delegate().editor_for(row, column) {
            Some(EditorKind::Inline | EditorKind::Pick) => {
                Self::begin_inline(table, row, column, window, cx)
            }
            Some(EditorKind::Value) => {
                Self::commit(table, window, cx);
                Self::show_cell(table, row, column, cx);
            }
            Some(EditorKind::Peek) | None => {}
        }
    }

    /// Which editor a cell opens in. This is the one place that decides it.
    /// `None` for a cell that has nothing to open: its row has not loaded, or
    /// it cannot be edited and shows its whole value already.
    fn editor_for(&self, row: usize, column: usize) -> Option<EditorKind> {
        let json = self.columns().get(column)?.column.kind == ColumnKind::Json;
        let kind = match self.start(row, column)? {
            Start::Bytes { .. } => EditorKind::Inline,
            _ if json => EditorKind::Value,
            Start::Text(text) if self.has_value_editor(column) && needs_value_editor(&text) => {
                EditorKind::Value
            }
            _ if self.foreign_key(column).is_some() => EditorKind::Pick,
            Start::Text(_) | Start::Null | Start::Default => EditorKind::Inline,
        };
        if kind == EditorKind::Value || self.row_is_editable(row) {
            return Some(kind);
        }
        (kind == EditorKind::Pick && self.points_at_a_row(row, column)).then_some(EditorKind::Peek)
    }

    /// What an editor on a cell starts from, with its pending edit applied.
    /// `None` when the row's page has not loaded.
    fn start(&self, row: usize, column: usize) -> Option<Start> {
        Some(match self.shown(row, column).0 {
            Shown::Loading => return None,
            Shown::Default(_) => Start::Default,
            Shown::Null => Start::Null,
            Shown::Text(text) => Start::Text(text.to_owned()),
            Shown::Bytes { len, preview } => Start::Bytes {
                len,
                preview: hex(preview, len),
            },
        })
    }

    /// Selects a cell and scrolls it into view.
    fn show_cell(
        table: &mut TableState<Self>,
        row: usize,
        column: usize,
        cx: &mut Context<TableState<Self>>,
    ) {
        Self::select_cell(table, row, column, cx);
        if !table.visible_range().rows().contains(&row) {
            table.scroll_to_row(row, cx);
        }
        table.scroll_to_col(column + 1, cx);
    }

    fn begin_inline(
        table: &mut TableState<Self>,
        row: usize,
        column: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate();
        let Some((target, cells)) = grid.target(row) else {
            return;
        };
        let Some(shown) = grid.start(row, column) else {
            return;
        };
        if grid
            .editing
            .as_ref()
            .is_some_and(|editor| editor.target == target && editor.column == column)
        {
            return;
        }
        let picks = grid.editor_for(row, column) == Some(EditorKind::Pick);
        // An editor open on another cell writes what it holds first.
        Self::commit(table, window, cx);
        let grid = table.delegate_mut();
        grid.peek = None;
        grid.reading = None;

        let placeholder = shown.placeholder();
        let text = match shown {
            Start::Text(text) => text,
            Start::Null | Start::Default | Start::Bytes { .. } => String::new(),
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .context_menu(false)
                .placeholder(placeholder)
                .default_value(text)
        });
        let events = cx.subscribe_in(&input, window, |table, input, event, window, cx| {
            match event {
                // A click elsewhere keeps what the user typed: it is only
                // staged, and Review & apply can take it back. Right-clicking
                // moves focus to the popup menu, which keeps selection focus.
                InputEvent::PressEnter { .. } => Self::confirm(table, window, cx),
                InputEvent::Blur => {
                    let choosing =
                        |(view, _): &(Entity<Reference>, _)| view.read(cx).choosing_columns();
                    let editor = table.delegate().editing.as_ref();
                    let reference = editor.and_then(|editor| editor.reference.as_ref());
                    if !input.read(cx).has_selection_focus(window, cx)
                        && !reference.is_some_and(choosing)
                    {
                        close_on_blur(window, cx, |window, cx| Self::commit(table, window, cx));
                    }
                }
                InputEvent::Change => {
                    if let Some(editor) = &mut table.delegate_mut().editing {
                        editor.touched = true;
                        if let Some((reference, _)) = &editor.reference {
                            let text = input.read(cx).value().to_string();
                            reference.update(cx, |reference, cx| reference.search(text, cx));
                        }
                    }
                }
                InputEvent::Focus => {}
            }
        });
        let reference = picks
            .then(|| Self::picker(table, row, column, window, cx))
            .flatten();
        table.delegate_mut().editing = Some(CellEditor {
            target,
            column,
            row: cells,
            input: input.clone(),
            touched: false,
            reference,
            _events: events,
        });
        Self::show_cell(table, row, column, cx);
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
    }

    /// Opens the value editor on a cell. Saving there stages the text like an
    /// inline edit does. A cell that cannot be edited opens to read. Does
    /// nothing on a row whose page has not loaded, or on a value such as a
    /// number that never needs more than its cell.
    pub(super) fn open_value_editor(
        table: &mut TableState<Self>,
        row: usize,
        column: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if !table.delegate().has_value_editor(column) {
            return;
        }
        // What an open inline editor holds is staged first, and shows here.
        Self::commit(table, window, cx);
        let grid = table.delegate();
        let Some(start) = grid.start(row, column) else {
            return;
        };
        let access = grid.access(row, &start);
        let target = grid.target(row);
        let info = &grid.columns()[column];
        let (connection, production) = grid.owner.name_and_production(cx);
        let placeholder = start.placeholder();
        let value = OpenValue {
            title: format!("{} · {}", info.column.name, grid.row_name(row)).into(),
            subtitle: format!(
                "{}.{} · {} · {connection}",
                grid.table().schema,
                grid.table().name,
                info.column.db_type
            )
            .into(),
            production,
            text: match start {
                Start::Text(text) => text,
                Start::Null | Start::Default => String::new(),
                Start::Bytes { preview, .. } => preview,
            },
            typed: None,
            placeholder,
            json: info.column.kind == ColumnKind::Json,
            access,
        };
        table.delegate_mut().reading = None;
        Self::show_cell(table, row, column, cx);
        // The dialog gives the keyboard back to what had it.
        table.focus_handle(cx).focus(window, cx);
        let editor = ValueEditor::open(value, window, cx);
        let events = cx.subscribe_in(&editor, window, |table, editor, event, window, cx| {
            let ValueEditorEvent::Save(text) = event;
            let open = table.delegate().value_editor.as_ref();
            let Some((target, cells, column)) = open.and_then(|open| open.cell.clone()) else {
                let gone = "The table changed and has no such cell any more";
                return editor.update(cx, |editor, cx| editor.failed(gone, cx));
            };
            let value = Some(Value::Text(text.clone()));
            table
                .delegate_mut()
                .stage(&target, cells.as_deref(), vec![(column, value)]);
            editor.update(cx, |editor, cx| editor.saved(window, cx));
            cx.notify();
        });
        table.delegate_mut().value_editor = Some(OpenedValue {
            _editor: editor,
            cell: target.map(|(target, cells)| (target, cells, column)),
            _events: events,
        });
    }

    /// Whether the values of a column can be longer than a cell shows.
    pub(super) fn has_value_editor(&self, column: usize) -> bool {
        self.columns().get(column).is_some_and(|info| {
            matches!(
                info.column.kind,
                ColumnKind::Text
                    | ColumnKind::Json
                    | ColumnKind::Array
                    | ColumnKind::Binary
                    | ColumnKind::Other
            )
        })
    }

    fn access(&self, row: usize, start: &Start) -> Access {
        if let Start::Bytes { len, .. } = start {
            let size = byte_size(*len);
            return Access::ReadOnly(if *len > BYTES_PREVIEW_LEN as u64 {
                format!("Binary value, first {BYTES_PREVIEW_LEN} bytes of {size}").into()
            } else {
                format!("Binary value, {size}").into()
            });
        }
        if self.edits().is_none() {
            return Access::ReadOnly("This table has no primary key".into());
        }
        if !self.row_is_editable(row) {
            return Access::ReadOnly("This row is marked for delete".into());
        }
        Access::Edit
    }

    /// Names a row by its primary key, such as `row id 10482`.
    fn row_name(&self, row: usize) -> String {
        let key = self
            .edits()
            .zip(self.row_cells(row))
            .and_then(|(edits, cells)| edits.key(cells));
        match (self.line(row), key) {
            (Line::Draft(_), _) => "new row".into(),
            (Line::Row(_), Some(key)) => {
                let key: Vec<String> = key
                    .columns()
                    .iter()
                    .map(|(name, value)| format!("{name} {value}"))
                    .collect();
                format!("row {}", key.join(", "))
            }
            (Line::Row(index), None) => format!("row {}", index + 1),
        }
    }

    /// Stages what the open editor holds, if the user typed, and closes it.
    pub(super) fn commit(
        table: &mut TableState<Self>,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        Self::leave_editor(table, false, window, cx);
    }

    /// [`commit`](Self::commit), with whether Tab goes on to another cell.
    fn leave_editor(
        table: &mut TableState<Self>,
        stepping: bool,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let Some(editor) = table.delegate().editing.as_ref() else {
            return;
        };
        let keeps = editor
            .reference
            .as_ref()
            .is_none_or(|(reference, _)| reference.read(cx).keeps_typed(stepping));
        if editor.touched && keeps {
            let text = editor.input.read(cx).value().to_string();
            Self::write_editor(table, Some(Value::Text(text)), window, cx);
        } else {
            Self::close_editor(table, window, cx);
        }
    }

    /// Enter in the inline editor: writes the key of the highlighted row, or
    /// what the user typed.
    fn confirm(
        table: &mut TableState<Self>,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let Some(editor) = table.delegate().editing.as_ref() else {
            return;
        };
        let touched = editor.touched;
        let reference = editor.reference.as_ref();
        let choice = reference.map(|(reference, _)| reference.read(cx).choice());
        match choice {
            Some(Choice::Row(key)) => {
                let key = key.into_iter().map(Value::Text).collect();
                Self::write_key(table, key, window, cx);
            }
            Some(Choice::Nothing) if touched => {}
            Some(Choice::Typed) if touched => {
                Self::leave_editor(table, true, window, cx);
            }
            _ => Self::commit(table, window, cx),
        }
    }

    /// Stages a value for each column of the foreign key that the open
    /// editor picks for, as one step, and closes the editor.
    fn write_key(
        table: &mut TableState<Self>,
        key: Vec<Value>,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate_mut();
        if let Some(editor) = grid.editing.take()
            && let Some((foreign_key, _)) = grid.foreign_key(editor.column)
        {
            let values = foreign_key
                .columns
                .iter()
                .zip(key)
                .filter_map(|(pair, value)| {
                    let mut columns = grid.columns().iter();
                    let column = columns.position(|info| info.column.name == pair.column)?;
                    Some((column, Some(value)))
                })
                .collect();
            grid.stage(&editor.target, editor.row.as_deref(), values);
        }
        Self::close_editor(table, window, cx);
    }

    /// Takes in the changes `ran`, and names the rows that lose what the user
    /// changed in them since.
    fn applied(
        table: &mut TableState<Self>,
        ran: &[Arc<Entry>],
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        // A new row that ran has no cells to go on editing in.
        let gone = |target: &Target| {
            matches!(target, Target::Draft(_)) && ran.iter().any(|entry| entry.target() == *target)
        };
        let grid = table.delegate_mut();
        if let Some(open) = &mut grid.value_editor {
            open.cell.take_if(|(target, ..)| gone(target));
        }
        if grid.editing.as_ref().is_some_and(|open| gone(&open.target)) {
            Self::commit(table, window, cx);
        }
        let edits = table.delegate_mut().edits.as_mut();
        let lost = edits.map_or(0, |edits| edits.applied(ran));
        if lost > 0 {
            let text = match lost {
                1 => "Dropped the changes made to 1 row while it was applied.".into(),
                n => format!("Dropped the changes made to {n} rows while they were applied."),
            };
            Self::say(table, text, true, cx);
        }
    }

    /// The popover that picks a row for a foreign key cell.
    fn picker(
        table: &mut TableState<Self>,
        row: usize,
        column: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Option<(Entity<Reference>, Subscription)> {
        let grid = table.delegate();
        let cell = grid.reference_cell(row, column)?;
        let columns = grid.picked_columns(&cell);
        let driver = grid.driver();
        let view = cx.new(|cx| Reference::pick(driver, cell, columns, cx));
        let events = cx.subscribe_in(&view, window, Self::on_reference);
        Some((view, events))
    }

    /// Opens the popover that shows the row a foreign key cell points at.
    pub(super) fn open_peek(
        table: &mut TableState<Self>,
        row: usize,
        column: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        Self::commit(table, window, cx);
        let grid = table.delegate();
        if !grid.points_at_a_row(row, column) {
            return;
        }
        let Some(cell) = grid.reference_cell(row, column) else {
            return;
        };
        let columns = grid.picked_columns(&cell);
        let driver = grid.driver();
        let view = cx.new(|cx| Reference::peek(driver, cell, columns, window, cx));
        let events = cx.subscribe_in(&view, window, Self::on_reference);
        table.delegate_mut().peek = Some(Peek {
            row,
            column,
            view,
            _events: events,
        });
        Self::show_cell(table, row, column, cx);
        cx.notify();
    }

    fn picked_columns(&self, cell: &ReferenceCell) -> Option<Vec<String>> {
        self.reference_columns
            .get(&cell.foreign_key.referenced_table)
            .cloned()
    }

    fn move_reference(table: &mut TableState<Self>, by: isize, cx: &mut Context<TableState<Self>>) {
        if let Some(editor) = &table.delegate().editing
            && let Some((reference, _)) = &editor.reference
        {
            reference
                .clone()
                .update(cx, |reference, cx| reference.move_highlight(by, cx));
        }
    }

    fn on_reference(
        table: &mut TableState<Self>,
        view: &Entity<Reference>,
        event: &ReferenceEvent,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        match event {
            ReferenceEvent::Picked(key) => {
                let key = key.iter().cloned().map(Value::Text).collect();
                Self::write_key(table, key, window, cx);
            }
            ReferenceEvent::SetNull => {
                let columns = view.read(cx).key_len();
                Self::write_key(table, vec![Value::Null; columns], window, cx);
            }
            ReferenceEvent::OpenTable(referenced) => {
                table.delegate_mut().peek = None;
                table.focus_handle(cx).focus(window, cx);
                let parent = table.delegate().parent.clone();
                parent
                    .update(cx, |parent, cx| parent.open_table(referenced.clone(), cx))
                    .ok();
                cx.notify();
            }
            ReferenceEvent::ShowColumns(names) => {
                let referenced = view.read(cx).table().clone();
                table
                    .delegate_mut()
                    .reference_columns
                    .insert(referenced, names.clone());
            }
            ReferenceEvent::Close => {
                table.delegate_mut().peek = None;
                table.focus_handle(cx).focus(window, cx);
                cx.notify();
            }
            ReferenceEvent::Left => {
                table.delegate_mut().peek = None;
                cx.notify();
            }
        }
    }

    /// Stages `value` in the cell the editor is open on, and closes it.
    fn write_editor(
        table: &mut TableState<Self>,
        value: Option<Value>,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate_mut();
        if let Some(editor) = grid.editing.take() {
            grid.stage(
                &editor.target,
                editor.row.as_deref(),
                vec![(editor.column, value)],
            );
        }
        Self::close_editor(table, window, cx);
    }

    /// Closes the editor without writing, and gives the focus back to the
    /// grid.
    pub(super) fn close_editor(
        table: &mut TableState<Self>,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        table.delegate_mut().editing = None;
        table.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Writes a value to each of these columns of a target, as one step.
    /// `None` gives a new row's column back to its default; a row the table
    /// holds has no default to go back to.
    fn stage(
        &mut self,
        target: &Target,
        row: Option<&[Cell]>,
        values: Vec<(usize, Option<Value>)>,
    ) {
        let names: Vec<&str> = values
            .iter()
            .map(|(column, _)| self.columns()[*column].column.name.as_str())
            .collect();
        let names = names.join(", ");
        let label = match values.first() {
            Some((_, Some(Value::Text(_) | Value::Bytes(_)))) => format!("edit {names}"),
            Some((_, Some(Value::Null))) => format!("set {names} to NULL"),
            Some((_, None)) => format!("use default for {names}"),
            None => return,
        };
        let Some(edits) = &mut self.edits else {
            return;
        };
        let columns = &self.columns;
        edits.step(label, |edits| {
            for (column, value) in values {
                let value = value.map(|value| match value {
                    Value::Text(text) => Value::written(text, columns[column].column.kind),
                    value => value,
                });
                match (target, row, value) {
                    (Target::Draft(id), _, value) => edits.set_draft(*id, column, value),
                    (Target::Row(_), Some(cells), Some(value)) => {
                        edits.set(cells, column, value);
                    }
                    (Target::Row(_), ..) => {}
                }
            }
        });
    }

    /// The target of table row `row` and, for a row the table holds, its
    /// cells.
    fn target(&self, row: usize) -> Option<(Target, Option<Vec<Cell>>)> {
        let edits = self.edits()?;
        match self.line(row) {
            Line::Draft(draft) => Some((Target::Draft(draft.id), None)),
            Line::Row(_) => {
                let cells = self.row_cells(row)?;
                Some((Target::Row(edits.key(cells)?), Some(cells.to_vec())))
            }
        }
    }

    /// Takes back the pending value of one cell.
    pub(super) fn revert_cell(
        table: &mut TableState<Self>,
        row: usize,
        column: usize,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate();
        let label = format!("revert {}", grid.columns()[column].column.name);
        if let Some((_, Some(cells))) = grid.target(row) {
            Self::change(table, cx, |edits| {
                edits.step(label, |edits| edits.revert(&cells, column))
            });
        }
    }

    /// Adds a new row above the table's rows, and opens the editor on its
    /// first column without a default.
    pub(super) fn add_row(
        table: &mut TableState<Self>,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        Self::commit(table, window, cx);
        let added = Self::change(table, cx, |edits| {
            edits.step("add row", |edits| edits.add_draft())
        });
        if added.is_none() {
            return;
        }
        let grid = table.delegate();
        let row = grid.drafts_at(Place::Top) - 1;
        let column = grid.first_to_fill();
        Self::continue_edit(table, row, column, window, cx);
    }

    /// The column of a new row that the user fills in first: the first
    /// without a default.
    pub(super) fn first_to_fill(&self) -> usize {
        self.columns()
            .iter()
            .position(|info| info.default.is_none() && !info.generated)
            .unwrap_or(0)
    }

    /// Commits the open cell editor and moves editing to the next or previous
    /// editable cell, wrapping across rows and skipping deleted/unloaded rows.
    pub(super) fn step_edit(
        table: &mut TableState<Self>,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let Some((cur_row, cur_col)) = table.selected_cell() else {
            return;
        };
        if cur_col == 0 {
            return;
        }
        let col_count = table.delegate().columns().len();
        if col_count == 0 {
            return;
        }
        let row_count = gpui_kit::component::table::TableDelegate::rows_count(table.delegate(), cx);
        if row_count == 0 {
            return;
        }
        Self::leave_editor(table, true, window, cx);
        let mut row = cur_row;
        let mut data_col = cur_col - 1;
        let max_steps = row_count.min(200) * col_count;
        for _ in 0..max_steps {
            if forward {
                if data_col + 1 < col_count {
                    data_col += 1;
                } else if row + 1 < row_count {
                    row += 1;
                    data_col = 0;
                } else {
                    return;
                }
            } else if data_col > 0 {
                data_col -= 1;
            } else if row > 0 {
                row -= 1;
                data_col = col_count - 1;
            } else {
                return;
            }
            if table.delegate().row_is_editable(row) {
                Self::continue_edit(table, row, data_col, window, cx);
                return;
            }
        }
    }

    fn row_is_editable(&self, row: usize) -> bool {
        let Some(edits) = &self.edits else {
            return false;
        };
        match self.line(row) {
            Line::Draft(_) => true,
            Line::Row(_) => {
                let Some(cells) = self.row_cells(row) else {
                    return false;
                };
                edits.key(cells).is_some() && !edits.row(cells).is_some_and(|edit| edit.deleted)
            }
        }
    }

    /// Takes back one change, as Undo in Review & apply does.
    pub(super) fn undo(
        table: &mut TableState<Self>,
        target: &Target,
        cx: &mut Context<TableState<Self>>,
    ) {
        Self::change(table, cx, |edits| {
            edits.step("revert change", |edits| edits.undo(target))
        });
    }

    /// Takes back the last step (`back`), or does the last one taken back
    /// again. An open editor keeps its own undo, so nothing happens then.
    pub(super) fn cross_step(
        table: &mut TableState<Self>,
        back: bool,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate_mut();
        if grid.editing.is_some() {
            return;
        }
        grid.pasted = None;
        Self::change(table, cx, |edits| match back {
            true => edits.undo_step(),
            false => edits.redo_step(),
        });
    }

    /// Drops every pending edit. Undo brings them back.
    pub(super) fn discard(table: &mut TableState<Self>, cx: &mut Context<TableState<Self>>) {
        let grid = table.delegate_mut();
        grid.editing = None;
        grid.pasted = None;
        Self::change(table, cx, |edits| {
            let label = discard_label(edits.len());
            edits.step(label, |edits| edits.clear())
        });
    }
}

/// Names a discard of `pending` changes for undo.
pub(super) fn discard_label(pending: usize) -> String {
    match pending {
        1 => "discard 1 change".into(),
        n => format!("discard {n} changes"),
    }
}

/// The editors a cell can open in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditorKind {
    /// A single-line input over the cell.
    Inline,
    /// The value editor dialog.
    Value,
    /// The inline editor of a foreign key, with a popover that searches the
    /// referenced table.
    Pick,
    /// The same popover to look only: the row cannot be edited.
    Peek,
}

/// What an editor starts from.
enum Start {
    Text(String),
    Null,
    /// A column of a new row left to its default.
    Default,
    /// Bytes: the grid holds only their start, so an input starts empty and
    /// replaces the whole value.
    Bytes {
        len: u64,
        /// The first bytes as hex.
        preview: String,
    },
}

impl Start {
    fn placeholder(&self) -> &'static str {
        match self {
            Self::Text(_) => "",
            Self::Null => "NULL",
            Self::Default => "DEFAULT",
            Self::Bytes { .. } => r"\x… replaces the whole value",
        }
    }
}

/// The right-click menu of a cell or a row number. It acts on the selection
/// when it opens inside it, else on the clicked spot, which becomes the
/// selection.
pub(super) fn cell_menu(
    menu: PopupMenu,
    table: WeakEntity<TableState<Grid>>,
    spot: Spot,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(state) = table.upgrade() else {
        return menu;
    };
    let (single, rows) = state.update(cx, |table, cx| {
        let selection = match table.delegate().selection.contains(spot) {
            true => table.delegate().selection.clone(),
            false => Selection::at(spot),
        };
        Grid::select(table, selection, cx);
        let selection = &table.delegate().selection;
        (selection.single_cell(), selection.is_rows())
    });
    let menu = menu.action_context(state.focus_handle(cx));
    match single {
        Some(at) => append_cell_actions(menu, state, at.row, at.column, false, cx),
        None => bulk_menu(menu, state, rows, cx),
    }
}

/// An item that acts on the selection of `state`.
fn selection_item(
    state: &Entity<TableState<Grid>>,
    label: impl Into<SharedString>,
    act: impl Fn(&mut TableState<Grid>, &mut Window, &mut Context<TableState<Grid>>) + 'static,
) -> PopupMenuItem {
    let state = state.clone();
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        state.update(cx, |table, cx| act(table, window, cx));
    })
}

/// Cut, Copy, Copy with column names and Paste.
fn clipboard_items(state: &Entity<TableState<Grid>>, read_only: bool) -> Vec<PopupMenuItem> {
    let mut items = vec![
        selection_item(state, "Copy", |table, window, cx| {
            Grid::copy(table, false, window, cx)
        })
        .action(Box::new(CopyCell)),
        selection_item(state, "Copy with column names", |table, window, cx| {
            Grid::copy(table, true, window, cx)
        }),
    ];
    if !read_only {
        items.insert(
            0,
            selection_item(state, "Cut", Grid::cut).action(Box::new(CutCells)),
        );
        items.push(selection_item(state, "Paste", Grid::paste).action(Box::new(PasteCells)));
    }
    items
}

/// The menu of a block of cells or of whole rows (`rows`).
fn bulk_menu(
    mut menu: PopupMenu,
    state: Entity<TableState<Grid>>,
    rows: bool,
    cx: &App,
) -> PopupMenu {
    let grid = state.read(cx).delegate();
    let read_only = grid.edits().is_none();
    for item in clipboard_items(&state, read_only) {
        menu = menu.item(item);
    }
    // Rows that the grid does not hold are read when the user picks an item,
    // so until then the items name no number.
    let marks = grid.selected_marks();
    let name = |count: Option<usize>, noun: &str| match count {
        Some(count) => many(count, noun),
        None => format!("{noun}s"),
    };
    let marked = marks.map(|(_, marked)| marked);
    let unmarked = marks.map(|(rows, marked)| rows - marked);
    let nullable = (grid.nullable(grid.selection.columns(grid.columns().len()))).count();
    let cells = unmarked.map(|rows| rows * nullable);
    if !read_only {
        menu = menu.separator().item(
            selection_item(
                &state,
                format!("Set {} to NULL", name(cells, "cell")),
                Grid::set_null,
            )
            .disabled(nullable == 0 || cells == Some(0)),
        );
    }
    if !(rows && read_only) {
        menu = menu.separator();
    }
    if !rows {
        let rows = marks.map(|(rows, _)| rows);
        let label = format!("Copy {}", name(rows, "whole row"));
        menu = menu.item(selection_item(&state, label, Grid::copy_rows));
    }
    if read_only {
        return menu;
    }
    if marked != Some(0) && grid.edits().is_some_and(|edits| edits.deletes() > 0) {
        let label = format!("Restore {}", name(marked, "row"));
        menu = menu.item(selection_item(&state, label, Grid::restore));
    }
    if unmarked != Some(0) {
        let label = format!("Delete {}", name(unmarked, "row"));
        menu = menu.item(selection_item(&state, label, Grid::delete).danger());
    }
    menu
}

/// The right-click menu while editing a cell inline. Keeps standard text
/// actions (`Cut`, `Copy`, `Paste`, `Select All`) above cell actions.
pub(super) fn editor_menu(
    menu: PopupMenu,
    table: WeakEntity<TableState<Grid>>,
    input: Entity<InputState>,
    row: usize,
    column: usize,
    _: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(state) = table.upgrade() else {
        return menu;
    };
    let (capabilities, focus_handle) = {
        let input = input.read(cx);
        (input.context_menu_capabilities(), input.focus_handle(cx))
    };
    let editable = capabilities.is_editable();
    let menu = menu
        .action_context(focus_handle)
        .menu_with_disabled(
            "Cut",
            Box::new(Cut),
            !(editable && capabilities.is_copyable()),
        )
        .menu_with_disabled("Copy", Box::new(Copy), !capabilities.is_copyable())
        .menu_with_disabled("Paste", Box::new(Paste), !editable)
        .menu_with_disabled(
            "Select All",
            Box::new(SelectAll),
            capabilities.is_disabled(),
        )
        .separator();
    append_cell_actions(menu, state, row, column, true, cx)
}

fn append_cell_actions(
    mut menu: PopupMenu,
    state: Entity<TableState<Grid>>,
    row: usize,
    column: usize,
    in_editor: bool,
    cx: &App,
) -> PopupMenu {
    let grid = state.read(cx).delegate();
    let read_only = grid.edits().is_none();
    let nullable = grid.nullable(column..column + 1).next().is_some();
    let editor_touched = in_editor && grid.editing.as_ref().is_some_and(|editor| editor.touched);
    // The editor holds text of its own, with its own clipboard items.
    let clipboard = |mut menu: PopupMenu| {
        if in_editor {
            return menu;
        }
        for item in clipboard_items(&state, read_only) {
            menu = menu.item(item);
        }
        if read_only {
            menu.item(selection_item(&state, "Copy row", Grid::copy_rows))
        } else {
            menu.separator()
        }
    };
    let copy_row = |menu: PopupMenu| match in_editor {
        true => menu,
        false => menu.item(selection_item(&state, "Copy row", Grid::copy_rows)),
    };
    fn menu_item<F>(
        state: &Entity<TableState<Grid>>,
        row: usize,
        column: usize,
        label: &'static str,
        run: F,
    ) -> PopupMenuItem
    where
        F: Fn(&mut TableState<Grid>, usize, usize, &mut Window, &mut Context<TableState<Grid>>)
            + 'static,
    {
        let state = state.clone();
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            state.update(cx, |table, cx| run(table, row, column, window, cx));
        })
    }
    if !in_editor && !read_only {
        menu = menu.item(menu_item(
            &state,
            row,
            column,
            "Edit cell",
            Grid::begin_edit,
        ));
    }
    if grid.has_value_editor(column) {
        menu = menu.item(menu_item(
            &state,
            row,
            column,
            "Open in editor",
            Grid::open_value_editor,
        ));
    }
    if !menu.is_empty() && !in_editor {
        menu = menu.separator();
    }
    menu = clipboard(menu);
    if read_only {
        return menu;
    }
    let set_null = selection_item(&state, "Set NULL", move |table, window, cx| {
        if in_editor {
            Grid::write_editor(table, Some(Value::Null), window, cx);
        } else {
            Grid::set_null(table, window, cx);
        }
    })
    .disabled(!nullable);
    let add_row = menu_item(&state, row, column, "Add row", |table, _, _, window, cx| {
        Grid::add_row(table, window, cx)
    });
    let duplicate_row = selection_item(&state, "Duplicate row", Grid::duplicate);
    // An editor open on a row that goes writes nothing.
    let toggle_delete =
        |table: &mut TableState<Grid>, window: &mut Window, cx: &mut Context<TableState<Grid>>| {
            if table.delegate().editing.is_some() {
                Grid::close_editor(table, window, cx);
            }
            Grid::delete_or_restore(table, window, cx);
        };
    match grid.line(row) {
        Line::Draft(draft) => {
            let defaulted = draft.values[column].is_none() && !editor_touched;
            let menu = menu
                .item(set_null)
                .item(
                    selection_item(&state, "Use default", move |table, window, cx| {
                        if in_editor {
                            Grid::write_editor(table, None, window, cx);
                        } else {
                            Grid::use_default(table, cx);
                        }
                    })
                    .disabled(defaulted),
                )
                .separator();
            copy_row(menu).item(duplicate_row).item(selection_item(
                &state,
                "Remove new row",
                toggle_delete,
            ))
        }
        Line::Row(_) => {
            let Some(edit_state) = grid
                .row_cells(row)
                .map(|cells| grid.edits().and_then(|edits| edits.row(cells)))
            else {
                return menu;
            };
            if edit_state.is_some_and(|edit| edit.deleted) {
                return copy_row(menu).item(selection_item(&state, "Restore row", toggle_delete));
            }
            let changed =
                edit_state.is_some_and(|edit| edit.value(column).is_some()) || editor_touched;
            let menu = menu
                .item(set_null)
                .item(
                    menu_item(
                        &state,
                        row,
                        column,
                        "Revert cell",
                        move |table, row, column, window, cx| {
                            Grid::revert_cell(table, row, column, cx);
                            if in_editor {
                                Grid::close_editor(table, window, cx);
                            }
                        },
                    )
                    .disabled(!changed),
                )
                .separator();
            copy_row(menu)
                .item(add_row)
                .item(duplicate_row)
                .item(selection_item(&state, "Delete row", toggle_delete))
        }
    }
}

pub(super) fn is_generated_key(info: &ColumnInfo, primary_key: &[String]) -> bool {
    match &info.default {
        Some(ColumnDefault::AutoIncrement) => true,
        Some(ColumnDefault::Expression(expr))
            if primary_key.iter().any(|key| key == &info.column.name)
                && expr.to_ascii_lowercase().contains("nextval(") =>
        {
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{
        AbsoluteLength, AppContext as _, DefiniteLength, Length, SharedString, Styled as _,
        TestAppContext, component::input::InputState, px, relative,
    };
    use krust_core::model::ColumnKind;

    use super::{CELL_FONT_SIZE, CELL_PAD_X, cell_input};

    #[gpui_kit::test]
    fn cell_input_matches_cell_typography_and_padding(cx: &mut TestAppContext) {
        let mono = SharedString::from("JetBrains Mono");
        cx.add_window(|window, cx| {
            let state = cx.new(|cx| InputState::new(window, cx));

            let mut text = cell_input(&state, ColumnKind::Text, mono.clone());
            let style = text.style();
            assert_eq!(
                style.text.font_size,
                Some(AbsoluteLength::Pixels(CELL_FONT_SIZE))
            );
            assert_eq!(style.text.font_family, None);
            assert_eq!(
                style.padding.left,
                Some(DefiniteLength::Absolute(AbsoluteLength::Pixels(
                    CELL_PAD_X - px(1.)
                )))
            );
            assert_eq!(
                style.padding.top,
                Some(DefiniteLength::Absolute(AbsoluteLength::Pixels(px(0.))))
            );
            assert_eq!(style.size.height, Some(Length::Definite(relative(1.))));

            for kind in [
                ColumnKind::Integer,
                ColumnKind::Decimal,
                ColumnKind::Float,
                ColumnKind::Bool,
                ColumnKind::Temporal,
                ColumnKind::Uuid,
                ColumnKind::Json,
                ColumnKind::Binary,
                ColumnKind::Array,
                ColumnKind::Other,
            ] {
                let mut input = cell_input(&state, kind, mono.clone());
                let style = input.style();
                assert_eq!(
                    style.text.font_size,
                    Some(AbsoluteLength::Pixels(CELL_FONT_SIZE)),
                    "font size for {kind:?}"
                );
                assert_eq!(
                    style.text.font_family,
                    Some(mono.clone()),
                    "mono font family for {kind:?}"
                );
                assert_eq!(
                    style.padding.left,
                    Some(DefiniteLength::Absolute(AbsoluteLength::Pixels(
                        CELL_PAD_X - px(1.)
                    ))),
                    "left padding for {kind:?}"
                );
            }

            gpui_kit::Empty
        });
    }
}
