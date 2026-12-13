//! A table tab: a toolbar, the grid of rows, and a status line. See "Table
//! browser" in the UI spec.

mod grid;

use std::sync::Arc;

use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    label::Label,
    table::{DataTable, TableDelegate as _, TableEvent, TableSelection, TableState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::sql::{SqlDriver, TableDetails, TableRef, browse::RowCount};

pub use self::grid::Grid;
use crate::{
    shell::tree::Load,
    theme::{Palette, lucide},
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
}

pub struct TableBrowser {
    table: TableRef,
    state: Load<Browser>,
}

/// The tab once the table's columns are known.
struct Browser {
    grid: Entity<TableState<Grid>>,
    _subscriptions: Vec<Subscription>,
}

impl TableBrowser {
    pub fn new(
        driver: Arc<dyn SqlDriver>,
        table: TableRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let describing = {
            let driver = driver.clone();
            let table = table.clone();
            krust_core::spawn(async move { driver.describe(&table).await })
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = describing.await;
            this.update_in(cx, |this, window, cx| {
                this.state = match result {
                    Ok(Ok(details)) if details.columns.is_empty() => {
                        Load::Failed("The table has no columns, or it no longer exists.".into())
                    }
                    Ok(Ok(details)) => Load::Ready(Browser::new(
                        driver,
                        this.table.clone(),
                        details,
                        window,
                        cx,
                    )),
                    Ok(Err(error)) => Load::Failed(error.to_string().into()),
                    Err(error) => Load::Failed(format!("the call stopped: {error}").into()),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
        Self {
            table,
            state: Load::Loading,
        }
    }

    /// The grid, once the table's columns are known.
    pub fn grid(&self) -> Option<&Entity<TableState<Grid>>> {
        match &self.state {
            Load::Ready(browser) => Some(&browser.grid),
            Load::Loading | Load::Failed(_) => None,
        }
    }

    /// Copies the selected cell, or the selected row as tab-separated text.
    /// A `NULL` copies as empty text.
    fn copy(&mut self, _: &CopyCell, _: &mut Window, cx: &mut Context<Self>) {
        let Some(grid) = self.grid() else {
            return;
        };
        let state = grid.read(cx);
        let grid = state.delegate();
        let text = match state.selection() {
            TableSelection::Cell(row, col) => grid.cell_text(row, col, cx),
            TableSelection::Row(row) => (1..grid.columns_count(cx))
                .map(|col| grid.cell_text(row, col, cx))
                .collect::<Vec<_>>()
                .join("\t"),
            TableSelection::Column(_) | TableSelection::None => return,
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }
}

impl Browser {
    fn new(
        driver: Arc<dyn SqlDriver>,
        table: TableRef,
        details: TableDetails,
        window: &mut Window,
        cx: &mut Context<TableBrowser>,
    ) -> Self {
        let grid = cx.new(|cx| {
            let mut state = TableState::new(Grid::new(driver, table, details), window, cx)
                .cell_selectable(true)
                .row_header(false)
                .col_selectable(false)
                .col_movable(false);
            Grid::reload(&mut state, cx);
            state
        });
        let subscriptions = vec![
            cx.observe(&grid, |_, _, cx| cx.notify()),
            cx.subscribe(&grid, |_, grid, event: &TableEvent, cx| {
                if let TableEvent::ColumnWidthsChanged(widths) = event {
                    let widths = widths.clone();
                    grid.update(cx, |grid, _| grid.delegate_mut().set_widths(widths));
                }
            }),
        ];
        Self {
            grid,
            _subscriptions: subscriptions,
        }
    }
}

impl Render for TableBrowser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let base = v_flex()
            .id("table-browser")
            .size_full()
            .bg(palette.background)
            .text_size(px(13.));
        let browser = match &self.state {
            Load::Loading => return base.child(note("Reading columns…", palette.muted)),
            Load::Failed(error) => {
                return base.child(
                    div()
                        .id("table-error")
                        .test_support()
                        .aria_label(error.clone())
                        .child(note(error.clone(), palette.danger)),
                );
            }
            Load::Ready(browser) => browser,
        };
        let grid = browser.grid.clone();
        let state = grid.read(cx);
        let delegate = state.delegate();
        let error = delegate.error().cloned();
        let status = status_line(
            state.visible_range().rows().clone(),
            delegate.count(),
            delegate.last_read(),
        );

        base.child(self.render_toolbar(&grid, &palette, cx))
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
                        .child(Label::new(error)),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .key_context(CONTEXT)
                    .on_action(cx.listener(Self::copy))
                    .child(
                        DataTable::new(&grid)
                            .with_size(px(28.))
                            .bordered(false)
                            .accessibility_label(SharedString::from(format!(
                                "{}.{}",
                                self.table.schema, self.table.name
                            ))),
                    ),
            )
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
                    .text_color(palette.muted)
                    .child(Label::new(status)),
            )
    }
}

impl TableBrowser {
    fn render_toolbar(
        &self,
        grid: &Entity<TableState<Grid>>,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let delegate = grid.read(cx).delegate();
        let count = delegate.count();
        let counting = delegate.counting();
        let rows = row_count_text(count);
        h_flex()
            .id("grid-toolbar")
            .h(px(40.))
            .flex_none()
            .px_2()
            .gap_2()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.panel)
            .child(div().flex_1())
            .child(
                div()
                    .id("row-count")
                    .test_support()
                    .aria_label(rows.clone())
                    .text_size(px(12.))
                    .text_color(palette.muted)
                    .child(Label::new(rows)),
            )
            .when(!matches!(count, RowCount::Exact(_)), |toolbar| {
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
            })
            .child({
                let grid = grid.clone();
                Button::new("reload-rows")
                    .ghost()
                    .xsmall()
                    .icon(lucide("refresh-cw"))
                    .tooltip("Reload rows")
                    .accessibility_label("Reload rows")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        grid.update(cx, Grid::reload);
                    }))
            })
    }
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

fn thousands(n: u64) -> String {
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
        .text_color(color)
        .child(Label::new(text.into()))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    // Not a glob import: `gpui_kit::*` would shadow `#[test]`.
    use super::{RowCount, row_count_text, status_line, thousands};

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
}
