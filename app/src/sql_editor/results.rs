//! Result grid and multi-statement result presentation for the SQL editor.

use std::time::Duration;

use gpui_kit::component::{
    ActiveTheme as _, h_flex,
    label::Label,
    table::{Column as GridColumn, TableDelegate, TableState},
    tooltip::Tooltip,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::{
    model::{Cell, Column, ColumnKind, ResultSet},
    sql::query::QueryError,
};

use crate::theme::Palette;

const SHOWN_CHARS: usize = 256;
const CELL_PAD_X: Pixels = px(8.);
const CELL_PAD_Y: Pixels = px(4.);

/// Deterministic element ID for a body cell in a SQL result grid.
pub fn result_cell_id(row: usize, data_col: usize) -> ElementId {
    ElementId::from(SharedString::from(format!(
        "sql-result-cell:{row}:{data_col}"
    )))
}

/// One executed statement's result tab entry.
pub struct StatementResult {
    pub index: usize,
    pub sql: String,
    pub span_start: usize,
    pub elapsed: Duration,
    pub outcome: StatementOutcome,
}

impl StatementResult {
    pub fn tab_label(&self) -> SharedString {
        let n = self.index + 1;
        match &self.outcome {
            StatementOutcome::Rows { row_count, .. } => format!(
                "Result {n} ({row_count} {})",
                if *row_count == 1 { "row" } else { "rows" }
            )
            .into(),
            StatementOutcome::Affected(count) => format!(
                "Statement {n} ({count} {})",
                if *count == 1 { "row" } else { "rows" }
            )
            .into(),
            StatementOutcome::Error(err) => match err.location {
                Some(loc) => format!("Error · line {}", loc.line).into(),
                None => "Error".into(),
            },
            StatementOutcome::Canceled => "Canceled".into(),
        }
    }
}

pub enum StatementOutcome {
    Rows {
        row_count: usize,
        table: Entity<TableState<ResultGrid>>,
    },
    Affected(u64),
    Error(QueryError),
    Canceled,
}

/// Virtual `TableDelegate` backing one `Outcome::Rows(ResultSet)` tab.
///
/// Table column 0 is the 1-based row number; columns `1..=n` hold result cells.
pub struct ResultGrid {
    result: ResultSet,
    widths: Vec<Pixels>,
}

impl ResultGrid {
    pub fn new(result: ResultSet) -> Self {
        Self {
            result,
            widths: Vec::new(),
        }
    }

    pub fn set_widths(&mut self, widths: Vec<Pixels>) {
        self.widths = widths;
    }

    /// The result cell under table column `col`, with its column.
    pub fn cell(&self, row: usize, col: usize) -> Option<(&Column, &Cell)> {
        let data_col = col.checked_sub(1)?;
        Some((
            self.result.columns().get(data_col)?,
            self.result.row(row).get(data_col)?,
        ))
    }

    fn width(&self, col: usize) -> Option<Pixels> {
        self.widths.get(col).copied()
    }
}

impl TableDelegate for ResultGrid {
    fn columns_count(&self, _: &App) -> usize {
        self.result.columns().len() + 1
    }

    fn rows_count(&self, _: &App) -> usize {
        self.result.len()
    }

    fn column(&self, col: usize, _: &App) -> GridColumn {
        if col == 0 {
            return GridColumn::new("#", "")
                .width(px(16. + 8. * digits(self.result.len() as u64).max(2) as f32))
                .fixed_left()
                .resizable(false)
                .movable(false)
                .selectable(false)
                .text_right();
        }
        let column = &self.result.columns()[col - 1];
        GridColumn::new(
            SharedString::from(format!("col-{col}")),
            column.name.clone(),
        )
        .width(self.width(col).unwrap_or_else(|| default_width(column)))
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
        let column = &self.result.columns()[col - 1];
        let name = column.name.clone();
        let db_type = column.db_type.clone();
        let hint: SharedString = if db_type.is_empty() {
            name.clone().into()
        } else {
            format!("{name} · {db_type}").into()
        };
        h_flex()
            .id(("result-th", col))
            .w_full()
            .h_full()
            .gap_2()
            .text_size(px(12.))
            .child(
                Label::new(name)
                    .text_color(palette.text)
                    .font_weight(FontWeight::MEDIUM)
                    .truncate(),
            )
            .child(div().flex_1())
            .when(!db_type.is_empty(), |th| {
                th.child(
                    div()
                        .flex_shrink(1.)
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.))
                        .text_color(palette.muted)
                        .child(short_type(&db_type)),
                )
            })
            .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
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
            return div()
                .font_family(mono)
                .text_size(px(11.))
                .text_color(palette.muted)
                .child((row + 1).to_string())
                .into_any_element();
        }
        let data_col = col - 1;
        let kind = self.result.columns()[data_col].kind;
        let cell = &self.result.row(row)[data_col];
        let aria = format_cell_label(cell);
        let content = match cell {
            Cell::Null => div()
                .font_family(mono)
                .text_size(px(11.))
                .text_color(palette.muted.opacity(0.7))
                .child("NULL")
                .into_any_element(),
            Cell::Bytes { len, preview } => h_flex()
                .gap_2()
                .overflow_hidden()
                .font_family(mono)
                .child(div().truncate().child(hex(preview, *len)))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(11.))
                        .text_color(palette.muted)
                        .child(byte_size(*len)),
                )
                .into_any_element(),
            Cell::Text(text) => div()
                .truncate()
                .when(mono_kind(kind), |d| d.font_family(mono))
                .child(one_line(text))
                .into_any_element(),
        };
        div()
            .id(result_cell_id(row, data_col))
            .test_support()
            .aria_label(aria)
            .w_full()
            .overflow_hidden()
            .child(content)
            .into_any_element()
    }

    fn cell_label(&self, row: usize, col: usize, _: &App) -> Option<SharedString> {
        if col == 0 {
            return Some((row + 1).to_string().into());
        }
        let cell = self.result.row(row).get(col - 1)?;
        Some(format_cell_label(cell))
    }

    fn cell_text(&self, row: usize, col: usize, _: &App) -> String {
        let Some(data_col) = col.checked_sub(1) else {
            return String::new();
        };
        match self.result.row(row).get(data_col) {
            Some(Cell::Text(text)) => text.clone(),
            Some(Cell::Bytes { len, preview }) => hex(preview, *len),
            Some(Cell::Null) | None => String::new(),
        }
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let palette = Palette::of(cx);
        h_flex()
            .size_full()
            .justify_center()
            .child(Label::new("The query returned no rows.").text_color(palette.muted))
    }
}

fn format_cell_label(cell: &Cell) -> SharedString {
    match cell {
        Cell::Null => "NULL".into(),
        Cell::Text(text) => one_line(text),
        Cell::Bytes { len, preview } => {
            format!("{} · {}", hex(preview, *len), byte_size(*len)).into()
        }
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

fn mono_kind(kind: ColumnKind) -> bool {
    !matches!(kind, ColumnKind::Text)
}

fn default_width(column: &Column) -> Pixels {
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
        + 7.5 * column.name.chars().count() as f32
        + 6.5 * short_type(&column.db_type).chars().count() as f32;
    px(by_kind.max(header).min(420.))
}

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

fn one_line(text: &str) -> SharedString {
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

fn hex(preview: &[u8], len: u64) -> String {
    let mut out = String::with_capacity(2 + preview.len() * 2 + 3);
    out.push_str(r"\x");
    for byte in preview {
        out.push_str(&format!("{byte:02x}"));
    }
    if (preview.len() as u64) < len {
        out.push('…');
    }
    out
}

fn byte_size(len: u64) -> String {
    match len {
        1 => "1 byte".into(),
        0..1024 => format!("{len} bytes"),
        1024..1_048_576 => format!("{:.1} KB", len as f64 / 1024.),
        _ => format!("{:.1} MB", len as f64 / 1_048_576.),
    }
}
