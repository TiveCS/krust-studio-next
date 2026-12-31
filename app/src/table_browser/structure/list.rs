//! The Structure tab's lists: virtual tables like the data grid, with
//! columns whose widths drag. Each draws the [`Line`]s that [`Structure`]
//! computes from the draft, and hands clicks, edits and menus back to it.

use gpui_kit::base::ElementExt as _;
use gpui_kit::component::{
    ActiveTheme as _,
    input::{Input, InputState},
    menu::ContextMenuExt as _,
    table::{Column, TableDelegate, TableState},
    tooltip::Tooltip,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::sql::{TableRef, ddl::draft::ColumnKey};

use super::{CancelStructureEdit, FOREIGN_KEY, Structure, popover::At};
use crate::theme::{Palette, lucide};
use gpui_kit::component::menu::PopupMenu;

const CELL_PAD_X: Pixels = px(8.);
const CELL_FONT_SIZE: Pixels = px(13.);
const CODE_FONT_SIZE: Pixels = px(12.);

/// The inline input of a Name or Comment cell, with the cell's text size,
/// height and horizontal padding (less the 1 px editor border), so the text
/// stays where it was.
fn structure_input(input: &Entity<InputState>) -> Input {
    Styled::h_full(Input::new(input).id("structure-input").appearance(false))
        .py_0()
        .pl(CELL_PAD_X - px(1.))
        .pr(CELL_PAD_X - px(1.))
        .text_size(CELL_FONT_SIZE)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListKind {
    Columns,
    Indexes,
    PointsTo,
    UsedBy,
}

impl ListKind {
    /// Each column's title and starting width.
    fn headers(self) -> &'static [(&'static str, f32)] {
        match self {
            Self::Columns => &[
                // Up to Foreign key they fit the smallest pane that the
                // window starts with.
                ("Name", 170.),
                ("Type", 140.),
                ("Nullable", 72.),
                ("Default", 98.),
                ("Key", 104.),
                ("Foreign key", 184.),
                ("Comment", 280.),
            ],
            Self::Indexes => &[("Name", 280.), ("Columns", 280.), ("Kind", 180.)],
            Self::PointsTo => &[
                ("Column", 180.),
                ("", 28.),
                ("References", 220.),
                ("ON DELETE", 150.),
                ("ON UPDATE", 150.),
                ("", 72.),
            ],
            Self::UsedBy => &[
                ("Referencing column", 220.),
                ("", 28.),
                ("Referenced column", 180.),
                ("ON DELETE", 150.),
                ("ON UPDATE", 150.),
                ("", 72.),
            ],
        }
    }
}

/// How a line differs from the table as read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    None,
    Changed,
    New,
    Deleted,
}

/// What a line's menu and its Open act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Column(ColumnKey),
    Index(String),
    Key { name: String, table: TableRef },
    UsedBy(TableRef),
}

impl Target {
    /// The table Open shows.
    fn opens(&self) -> Option<&TableRef> {
        match self {
            Self::Key { table, .. } | Self::UsedBy(table) => Some(table),
            Self::Column(_) | Self::Index(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Style {
    #[default]
    Plain,
    /// Types, defaults and other SQL, in the mono font.
    Code,
    /// `none`, `NULL` and the arrow.
    Muted,
    /// A primary key, in the key color.
    PrimaryKey,
    /// A foreign key, in the key color.
    ForeignKey,
    /// The Open button of a key's table.
    Open,
}

#[derive(Clone, Debug, Default)]
pub struct Text {
    pub text: SharedString,
    /// Muted, after the text: a foreign key's `ON DELETE` rule.
    pub note: SharedString,
    /// The value as read, when the draft changes it; empty when there was
    /// none.
    pub was: Option<SharedString>,
    pub style: Style,
}

impl Text {
    pub fn new(text: impl Into<SharedString>, style: Style) -> Self {
        Self {
            text: text.into(),
            note: SharedString::default(),
            was: None,
            style,
        }
    }

    pub fn note(mut self, note: String) -> Self {
        self.note = note.into();
        self
    }

    /// The text and its note.
    fn whole(&self) -> SharedString {
        if self.note.is_empty() {
            self.text.clone()
        } else {
            SharedString::from(format!("{} {}", self.text, self.note))
        }
    }

    pub fn was(mut self, was: Option<String>) -> Self {
        self.was = was.map(Into::into);
        self
    }
}

pub struct Line {
    pub cells: Vec<Text>,
    pub mark: Mark,
    pub target: Target,
}

/// The inline editor of one cell of the Columns list.
pub struct CellEditor {
    pub row: usize,
    pub col: usize,
    pub input: Entity<InputState>,
}

pub struct List {
    kind: ListKind,
    lines: Vec<Line>,
    structure: WeakEntity<Structure>,
    pub editor: Option<CellEditor>,
    /// The cell that a popover hangs on.
    pub hung: Option<(ColumnKey, usize)>,
    /// The list columns whose cells open a popover.
    pub popovers: Vec<usize>,
}

impl List {
    pub fn new(kind: ListKind, structure: WeakEntity<Structure>) -> Self {
        Self {
            kind,
            lines: Vec::new(),
            structure,
            editor: None,
            hung: None,
            popovers: Vec::new(),
        }
    }

    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    pub fn set_lines(&mut self, lines: Vec<Line>) {
        self.lines = lines;
    }

    fn render_editor(&self, editor: &CellEditor, palette: &Palette) -> AnyElement {
        let structure = self.structure.clone();
        div()
            .id("structure-editor")
            .test_support()
            .key_context("StructureEditor")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .bg(palette.elevated)
            .border_1()
            .border_color(palette.accent)
            .on_action(move |_: &CancelStructureEdit, window, cx| {
                structure
                    .update(cx, |structure, cx| structure.close_editor(window, cx))
                    .ok();
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(structure_input(&editor.input)),
            )
            .into_any_element()
    }
}

impl TableDelegate for List {
    fn columns_count(&self, _: &App) -> usize {
        self.kind.headers().len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.lines.len()
    }

    fn column(&self, col: usize, _: &App) -> Column {
        let (title, width) = self.kind.headers()[col];
        let fixed = title.is_empty();
        Column::new(SharedString::from(format!("{col}")), title)
            .width(px(width))
            .min_width(px(if fixed { width } else { 60. }))
            .resizable(!fixed)
            .movable(false)
            .paddings(Edges {
                top: px(0.),
                bottom: px(0.),
                left: CELL_PAD_X,
                right: CELL_PAD_X,
            })
    }

    fn render_th(
        &mut self,
        col: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let palette = Palette::of(cx);
        div()
            .w_full()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .text_size(px(12.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.muted)
            .child(self.kind.headers()[col].0)
    }

    fn render_tr(
        &mut self,
        row: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let palette = Palette::of(cx);
        let tr = div().id(("structure-row", row));
        match self.lines.get(row).map_or(Mark::None, |line| line.mark) {
            Mark::None => tr,
            Mark::Changed => tr.bg(palette.accent.opacity(0.10)),
            Mark::New => tr.bg(palette.success.opacity(0.14)),
            Mark::Deleted => tr.bg(palette.danger.opacity(0.10)),
        }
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
        if let Some(editor) = &self.editor
            && editor.row == row
            && editor.col == col
        {
            return self.render_editor(editor, &palette);
        }
        let Some(line) = self.lines.get(row) else {
            return div().into_any_element();
        };
        let cell = &line.cells[col];
        let deleted = line.mark == Mark::Deleted;
        if cell.style == Style::Open {
            let Some(table) = line.target.opens().cloned() else {
                return div().into_any_element();
            };
            let structure = self.structure.clone();
            let label = SharedString::from(format!("Open {}.{}", table.schema, table.name));
            return div()
                .id(("structure-open", row))
                .test_support()
                .role(Role::Button)
                .aria_label(label.clone())
                .h_full()
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(palette.accent)
                .hover(|open| open.underline())
                .child("Open")
                .child(lucide("arrow-up-right").size(px(12.)))
                .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                .on_click(move |_, _, cx| {
                    structure
                        .update(cx, |structure, cx| structure.open_table(table.clone(), cx))
                        .ok();
                })
                .into_any_element();
        }
        let menu = {
            let (structure, target, mark) =
                (self.structure.clone(), line.target.clone(), line.mark);
            move |menu, window: &mut Window, cx: &mut Context<PopupMenu>| match structure.upgrade()
            {
                Some(structure) => {
                    Structure::line_menu(&structure, menu, target.clone(), mark, window, cx)
                }
                None => menu,
            }
        };
        let opens = match &line.target {
            Target::Column(column)
                if self.kind == ListKind::Columns && !deleted && self.popovers.contains(&col) =>
            {
                Some(column.clone())
            }
            _ => None,
        };
        let hung = opens
            .as_ref()
            .is_some_and(|column| self.hung.as_ref() == Some(&(column.clone(), col)));
        let was = cell.was.clone().filter(|was| !was.is_empty());
        let shown_was = was.clone().filter(|_| cell.note.is_empty());
        let color = match cell.style {
            _ if cell.was.is_some() => palette.accent,
            Style::Plain | Style::Code => palette.text,
            Style::Muted => palette.muted,
            Style::PrimaryKey => palette.warning,
            Style::ForeignKey => cx.theme().info,
            Style::Open => palette.accent,
        };
        let whole = cell.whole();
        let hint = match &was {
            Some(was) => SharedString::from(format!("{whole}  (was {was})").trim().to_owned()),
            None => whole,
        };
        // The cell names what a click sets while it is empty.
        let asks = opens.is_some() && col == FOREIGN_KEY && cell.text.is_empty() && was.is_none();
        let structure = self.structure.clone();
        div()
            .id("structure-cell")
            .group("structure-cell")
            .size_full()
            .flex()
            .items_center()
            .gap_2()
            .overflow_hidden()
            .text_size(CELL_FONT_SIZE)
            .when(!cell.text.is_empty(), |content| {
                content.child(
                    div()
                        // The value keeps its room and "was …" gives way,
                        // down to nothing: the color and the tooltip still
                        // say it. A note after the value shows whole.
                        .min_w_0()
                        .when(cell.note.is_empty(), |text| text.flex_none())
                        .max_w_full()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        // Long names keep their start and end.
                        .text_ellipsis_middle()
                        .text_color(if deleted { palette.danger } else { color })
                        .when(cell.style == Style::Code, |text| {
                            text.font_family(mono.clone()).text_size(CODE_FONT_SIZE)
                        })
                        .when(deleted, |text| text.line_through())
                        .child(cell.text.clone()),
                )
            })
            .when(!cell.note.is_empty(), |content| {
                content.child(
                    div()
                        .flex_none()
                        .text_size(px(11.))
                        .text_color(palette.muted)
                        .child(cell.note.clone()),
                )
            })
            .when(asks, |content| {
                content.child(
                    div()
                        .text_color(palette.muted)
                        .when(!hung, |hint| {
                            hint.invisible()
                                .group_hover("structure-cell", |hint| hint.visible())
                        })
                        .child("Set foreign key"),
                )
            })
            .when_some(shown_was, |content, was| {
                content.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis_middle()
                        .text_size(px(11.))
                        .text_color(palette.muted)
                        .child(SharedString::from(format!("was {was}"))),
                )
            })
            // It would cover the popover's search box.
            .when(!hint.is_empty() && !hung, |content| {
                content.tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
            })
            .when_some(opens, |content, column| {
                let (clicked, measured) = (structure.clone(), structure);
                let at = At::Cell(column.clone(), col);
                let title = self.kind.headers()[col].0;
                // An empty cell has no other name to be found by.
                let name = format!("{title} of {}", line.cells[0].text);
                content
                    .relative()
                    .role(Role::Button)
                    .aria_label(name)
                    .aria_expanded(hung)
                    .cursor_pointer()
                    .hover(|cell| cell.bg(palette.hover))
                    .child(
                        div()
                            .absolute()
                            .right_0()
                            .invisible()
                            .group_hover("structure-cell", |caret| caret.visible())
                            .child(
                                lucide("chevron-down")
                                    .size(px(13.))
                                    .text_color(palette.muted),
                            ),
                    )
                    .on_click(move |_, window, cx| {
                        clicked
                            .update(cx, |structure, cx| {
                                structure.open_popover(&column, col, window, cx)
                            })
                            .ok();
                    })
                    .when(hung, |cell| {
                        cell.on_prepaint(move |bounds, window, cx| {
                            measured
                                .update(cx, |structure, cx| {
                                    structure.set_anchor(&at, bounds, window, cx)
                                })
                                .ok();
                        })
                    })
            })
            .context_menu(menu)
            .into_any_element()
    }

    fn cell_label(&self, row: usize, col: usize, _: &App) -> Option<SharedString> {
        let line = self.lines.get(row)?;
        let cell = line.cells.get(col)?;
        Some(match cell.style {
            Style::Open => "Open".into(),
            _ => cell.whole(),
        })
    }

    fn cell_text(&self, row: usize, col: usize, cx: &App) -> String {
        self.cell_label(row, col, cx)
            .map(|text| text.to_string())
            .unwrap_or_default()
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let palette = Palette::of(cx);
        div()
            .size_full()
            .flex()
            .justify_center()
            .pt_4()
            .text_size(px(12.))
            .text_color(palette.muted)
            .child(match self.kind {
                ListKind::Columns => "No columns match.",
                ListKind::Indexes => "No indexes.",
                ListKind::PointsTo => "No foreign keys.",
                ListKind::UsedBy => "No other table points here.",
            })
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{
        AbsoluteLength, AppContext as _, DefiniteLength, Length, Styled as _, TestAppContext,
        component::input::InputState, px, relative,
    };

    use super::{CELL_FONT_SIZE, CELL_PAD_X, structure_input};

    #[gpui_kit::test]
    fn structure_input_matches_column_typography_and_padding(cx: &mut TestAppContext) {
        let pad = Some(DefiniteLength::Absolute(AbsoluteLength::Pixels(
            CELL_PAD_X - px(1.),
        )));
        cx.add_window(|window, cx| {
            let state = cx.new(|cx| InputState::new(window, cx));
            let mut input = structure_input(&state);
            let style = input.style();
            assert_eq!(
                style.text.font_size,
                Some(AbsoluteLength::Pixels(CELL_FONT_SIZE))
            );
            assert_eq!(style.text.font_family, None);
            assert_eq!(style.padding.left, pad);
            assert_eq!(style.padding.right, pad);
            assert_eq!(style.size.height, Some(Length::Definite(relative(1.))));
            gpui_kit::Empty
        });
    }
}
