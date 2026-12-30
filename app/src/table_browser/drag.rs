//! The mouse in the grid: a press selects, and a drag extends the selection,
//! scrolling when the pointer leaves the rows.

use std::time::Duration;

use gpui_kit::component::table::{TableDelegate as _, TableState};
use gpui_kit::*;

use super::{
    grid::Grid,
    selection::{At, Extent, Selection, Spot, Step},
};

/// The height of a grid row and of the header.
pub(super) const ROW_HEIGHT: Pixels = px(28.);

const SCROLL_TICK: Duration = Duration::from_millis(40);

/// A drag that extends the selection.
pub(super) struct Drag {
    /// It began on a row number, so it picks whole rows.
    rows: bool,
    pointer: Point<Pixels>,
    /// Scrolls while the pointer is outside the rows.
    scroll: Option<Task<()>>,
}

/// The part of the grid that scrolls, in window coordinates, and how far it
/// is scrolled.
struct Viewport {
    bounds: Bounds<Pixels>,
    /// Zero or less on both axes.
    offset: Point<Pixels>,
    /// How far each axis can scroll.
    most: Point<Pixels>,
}

impl Viewport {
    fn of(table: &TableState<Grid>) -> Self {
        let body = table.vertical_scroll_handle.0.borrow().base_handle.clone();
        let columns = &table.horizontal_scroll_handle;
        let (rows, columns_bounds) = (body.bounds(), columns.bounds());
        Self {
            bounds: Bounds::from_corners(
                point(columns_bounds.left(), rows.top()),
                point(columns_bounds.right().min(rows.right()), rows.bottom()),
            ),
            offset: point(columns.offset().x, body.offset().y),
            most: point(columns.max_offset().x, body.max_offset().y),
        }
    }

    /// How far `pointer` is outside, on each axis.
    fn outside(&self, pointer: Point<Pixels>) -> Point<Pixels> {
        let beyond = |at: Pixels, start: Pixels, end: Pixels| {
            if at < start {
                at - start
            } else {
                (at - end).max(px(0.))
            }
        };
        point(
            beyond(pointer.x, self.bounds.left(), self.bounds.right()),
            beyond(pointer.y, self.bounds.top(), self.bounds.bottom()),
        )
    }
}

impl Grid {
    /// A press of the left button on a cell or a row number: selects it, or
    /// with Shift or Ctrl changes the selection, and starts a drag. A double
    /// click on a cell edits it. The table's own click would select one cell
    /// again on release, so the press ends here.
    pub(super) fn press(
        table: &mut TableState<Self>,
        spot: Spot,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        cx.stop_propagation();
        window.prevent_default();
        table.focus_handle(cx).focus(window, cx);
        let modifiers = event.modifiers;
        let (shift, ctrl) = (modifiers.shift, modifiers.secondary(cx));
        let grid = table.delegate();
        let selection = match spot {
            _ if shift => grid.selection.extend(spot),
            Spot::Row(row) if ctrl => grid.selection.toggle_row(row, grid.rows_count(cx)),
            _ => Selection::at(spot),
        };
        let picked = selection.contains(spot);
        Self::select(table, selection, cx);
        if let Spot::Cell(at) = spot
            && event.click_count == 2
            && !shift
            && !ctrl
        {
            table.delegate_mut().drag = None;
            return Self::begin_edit(table, at.row, at.column, window, cx);
        }
        table.delegate_mut().drag = picked.then(|| Drag {
            rows: matches!(spot, Spot::Row(_)),
            pointer: event.position,
            scroll: None,
        });
    }

    /// Hears the mouse while a drag runs, wherever the pointer goes.
    pub(super) fn drag_listener(table: &Entity<TableState<Self>>) -> impl IntoElement + use<> {
        let table = table.clone();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let moved = table.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        moved.update(cx, |table, cx| {
                            if event.pressed_button == Some(MouseButton::Left) {
                                Self::drag_to(table, event.position, cx);
                            } else {
                                Self::end_drag(table, cx);
                            }
                        });
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                        table.update(cx, Self::end_drag);
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }

    fn drag_to(
        table: &mut TableState<Self>,
        pointer: Point<Pixels>,
        cx: &mut Context<TableState<Self>>,
    ) {
        let outside = Viewport::of(table).outside(pointer);
        let Some(drag) = &mut table.delegate_mut().drag else {
            return;
        };
        drag.pointer = pointer;
        let (rows, scrolling) = (drag.rows, drag.scroll.is_some());
        let scrolls = outside.y != px(0.) || (!rows && outside.x != px(0.));
        if scrolls && !scrolling {
            drag.scroll = Some(cx.spawn(async move |table, cx| {
                loop {
                    cx.background_executor().timer(SCROLL_TICK).await;
                    if !matches!(table.update(cx, Self::scroll_drag), Ok(true)) {
                        return;
                    }
                }
            }));
        }
        let Some(spot) = Self::spot_at(table, pointer, rows, cx) else {
            return;
        };
        if table.delegate().selection.head() != Some(spot) {
            let selection = table.delegate().selection.extend(spot);
            Self::select(table, selection, cx);
        }
    }

    /// Scrolls towards a pointer outside the rows, faster the farther it is.
    /// Returns `false` when the drag needs no more of it.
    fn scroll_drag(table: &mut TableState<Self>, cx: &mut Context<TableState<Self>>) -> bool {
        let viewport = Viewport::of(table);
        let Some(drag) = &mut table.delegate_mut().drag else {
            return false;
        };
        let mut outside = viewport.outside(drag.pointer);
        if drag.rows {
            outside.x = px(0.);
        }
        if outside == Point::default() {
            drag.scroll = None;
            return false;
        }
        let pointer = drag.pointer;
        let speed = |outside: Pixels| {
            let rows = (outside / ROW_HEIGHT).abs().ceil().min(12.);
            ROW_HEIGHT * (rows * outside.signum())
        };
        let to = |offset: Pixels, by: Pixels, most: Pixels| (offset - by).clamp(-most, px(0.));
        let body = table.vertical_scroll_handle.0.borrow().base_handle.clone();
        body.set_offset(point(
            body.offset().x,
            to(viewport.offset.y, speed(outside.y), viewport.most.y),
        ));
        let columns = &table.horizontal_scroll_handle;
        columns.set_offset(point(
            to(viewport.offset.x, speed(outside.x), viewport.most.x),
            columns.offset().y,
        ));
        Self::drag_to(table, pointer, cx);
        cx.notify();
        true
    }

    fn end_drag(table: &mut TableState<Self>, cx: &mut Context<TableState<Self>>) {
        if table.delegate_mut().drag.take().is_some() {
            Self::reveal_head(table, cx);
            cx.notify();
        }
    }

    /// The cell or row number nearest to `pointer`.
    fn spot_at(
        table: &TableState<Self>,
        pointer: Point<Pixels>,
        rows: bool,
        cx: &App,
    ) -> Option<Spot> {
        let grid = table.delegate();
        let last_row = grid.rows_count(cx).checked_sub(1)?;
        let last_column = grid.columns().len().checked_sub(1)?;
        let Viewport { bounds, offset, .. } = Viewport::of(table);
        let y = pointer.y.clamp(bounds.top(), bounds.bottom() - px(1.)) - bounds.top() - offset.y;
        let row = ((y / ROW_HEIGHT).floor().max(0.) as usize).min(last_row);
        if rows {
            return Some(Spot::Row(row));
        }
        let mut x =
            pointer.x.clamp(bounds.left(), bounds.right() - px(1.)) - bounds.left() - offset.x;
        let mut column = 0;
        while column < last_column {
            let width = table.col_width(column + 1)?;
            if x < width {
                break;
            }
            x -= width;
            column += 1;
        }
        Some(Spot::Cell(At { row, column }))
    }

    /// Shift with an arrow, Home, End or a page key.
    pub(super) fn step_selection(
        table: &mut TableState<Self>,
        step: Step,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate();
        let extent = Extent {
            rows: grid.rows_count(cx),
            columns: grid.columns().len(),
            page: table.visible_range().rows().len().saturating_sub(1).max(1),
        };
        let selection = grid.selection.step(step, extent);
        Self::select(table, selection, cx);
        Self::reveal_head(table, cx);
    }

    /// Scrolls as far as it takes to show the head of the selection.
    fn reveal_head(table: &mut TableState<Self>, cx: &mut Context<TableState<Self>>) {
        let Some((row, col)) = table.delegate().selection.head().map(Spot::to_table) else {
            return;
        };
        let above = row < table.visible_range().rows().start;
        let edge = if above {
            ScrollStrategy::Top
        } else {
            ScrollStrategy::Bottom
        };
        table.vertical_scroll_handle.scroll_to_item(row, edge);
        if col > 0 {
            table.scroll_to_col(col, cx);
        }
        cx.notify();
    }
}
