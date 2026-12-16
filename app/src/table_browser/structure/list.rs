//! The Structure tab's lists: virtual tables like the data grid, with
//! columns whose widths drag. Each draws the [`Line`]s that [`Structure`]
//! computes from the draft, and hands clicks, edits and menus back to it.

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    input::{Input, InputState},
    menu::ContextMenuExt as _,
    table::{Column, TableDelegate, TableState},
    tooltip::Tooltip,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::sql::{TableRef, ddl::draft::ColumnKey};

use super::{CancelStructureEdit, Structure};
use crate::theme::{Palette, lucide};
use gpui_kit::component::menu::PopupMenu;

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
                ("Name", 220.),
                ("Type", 170.),
                ("Can be empty", 110.),
                ("Default", 190.),
                ("Key", 220.),
                ("Comment", 280.),
            ],
            Self::Indexes => &[("Name", 280.), ("Columns", 280.), ("Kind", 180.)],
            Self::PointsTo => &[
                ("This table's column", 180.),
                ("", 28.),
                ("Points to", 220.),
                ("If that row is deleted", 170.),
                ("If its key changes", 170.),
                ("", 72.),
            ],
            Self::UsedBy => &[
                ("Other table's column", 220.),
                ("", 28.),
                ("Points to this table", 180.),
                ("If our row is deleted", 170.),
                ("If our key changes", 170.),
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
    /// The value as read, when the draft changes it.
    pub was: Option<SharedString>,
    pub style: Style,
}

impl Text {
    pub fn new(text: impl Into<SharedString>, style: Style) -> Self {
        Self {
            text: text.into(),
            was: None,
            style,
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
}

impl List {
    pub fn new(kind: ListKind, structure: WeakEntity<Structure>) -> Self {
        Self {
            kind,
            lines: Vec::new(),
            structure,
            editor: None,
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
                div().flex_1().min_w_0().child(
                    Input::new(&editor.input)
                        .id("structure-input")
                        .xsmall()
                        .bordered(false),
                ),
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
                left: px(8.),
                right: px(8.),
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
        let mono = cx.theme().mono_font_family.clone();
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
        let color = match cell.style {
            Style::Plain | Style::Code => palette.text,
            Style::Muted => palette.muted,
            Style::PrimaryKey => palette.warning,
            Style::ForeignKey => cx.theme().info,
            Style::Open => palette.accent,
        };
        let hint = match &cell.was {
            Some(was) => SharedString::from(format!("{}  (was {was})", cell.text)),
            None => cell.text.clone(),
        };
        div()
            .id("structure-cell")
            .size_full()
            .flex()
            .items_center()
            .gap_2()
            .overflow_hidden()
            .text_size(px(13.))
            .child(
                div()
                    // The value keeps its room; "was …" gives way first.
                    .flex_none()
                    .max_w(relative(if cell.was.is_some() { 0.7 } else { 1. }))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    // Long names keep their start and end.
                    .text_ellipsis_middle()
                    .text_color(if deleted { palette.danger } else { color })
                    .when(cell.style == Style::Code, |text| {
                        text.font_family(mono.clone()).text_size(px(12.))
                    })
                    .when(deleted, |text| text.line_through())
                    .child(cell.text.clone()),
            )
            .when_some(cell.was.clone(), |content, was| {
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
            .when(!cell.text.is_empty(), |content| {
                content.tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
            })
            .context_menu(menu)
            .into_any_element()
    }

    fn cell_label(&self, row: usize, col: usize, _: &App) -> Option<SharedString> {
        let line = self.lines.get(row)?;
        let cell = line.cells.get(col)?;
        Some(match cell.style {
            Style::Open => "Open".into(),
            _ => cell.text.clone(),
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
