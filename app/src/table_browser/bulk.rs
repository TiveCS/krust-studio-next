//! What the grid does with everything that is selected: copy, cut, paste,
//! set NULL, delete, restore and duplicate. Each change is one step of undo.
//!
//! An action works on [`Picked`] rows. Those that the grid does not hold are
//! read first, so an action never does part of what was asked; past a limit
//! it does nothing and says so.

use std::{collections::HashSet, ops::Range, time::Duration};

use gpui_kit::component::table::{TableDelegate as _, TableState};
use gpui_kit::*;
use krust_core::{
    model::{BYTES_PREVIEW_LEN, Cell, ColumnKind, RowKey, Value},
    sql::{
        ColumnInfo,
        browse::{PAGE_ROWS, RowCount, Rows, RowsError},
        edit::{Draft, DraftId, Edits, Place},
    },
};

use super::{
    clip::{self, Clip, Copied, CopiedValue, Origin, Unpasted},
    edit::is_generated_key,
    grid::{Grid, hex},
    selection::{At, Selection, Spot},
    thousands,
};

/// The most rows one copy takes.
const MAX_COPIED: usize = 100_000;
/// The most rows one action changes. Each is a change that Review & apply
/// lists.
const MAX_CHANGED: usize = 10_000;
/// The most bytes of binary values one action reads whole. The grid holds
/// only the start of a longer value.
const MAX_BINARY: u64 = 16 * 1024 * 1024;
/// A copy of more rows than this builds its text off the UI thread.
const COPIED_AT_ONCE: usize = 2_000;

const NOTICE_TIME: Duration = Duration::from_millis(2_500);
const REFUSAL_TIME: Duration = Duration::from_secs(7);

/// A short message over the grid.
pub(super) struct Notice {
    pub text: SharedString,
    /// The action did not happen.
    pub refused: bool,
    _gone: Task<()>,
}

/// What the last paste did, for the footer. The selection is the pasted
/// block while this is here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Pasted {
    pub rows: usize,
    pub columns: usize,
    /// Columns of the clipboard past the table's last column.
    pub dropped_columns: usize,
    pub skipped: Skipped,
    /// `NULL` for a `NOT NULL` column of a row that the table holds.
    pub skipped_nulls: usize,
    /// Binary values that the clipboard holds only the start of.
    pub skipped_bytes: usize,
}

/// What a change left as it was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Skipped {
    pub marked_rows: usize,
    /// Rows without a key to edit them by.
    pub unkeyed_rows: usize,
    /// Columns that the server fills in.
    pub generated_columns: usize,
}

impl Skipped {
    fn parts(self) -> impl Iterator<Item = String> {
        let marked = many(self.marked_rows, "row");
        [
            (
                self.marked_rows,
                format!("{marked} marked for delete skipped"),
            ),
            (self.unkeyed_rows, unkeyed_text(self.unkeyed_rows)),
            (
                self.generated_columns,
                format!(
                    "{} skipped",
                    many(self.generated_columns, "generated column")
                ),
            ),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(_, text)| text)
    }
}

impl Pasted {
    /// The parts of the footer.
    pub fn parts(&self) -> Vec<String> {
        let mut parts = vec![format!(
            "Pasted {} × {}",
            many(self.rows, "row"),
            many(self.columns, "column")
        )];
        if self.dropped_columns > 0 {
            parts.push(format!(
                "{} didn't fit",
                many(self.dropped_columns, "column")
            ));
        }
        parts.extend(self.skipped.parts());
        if self.skipped_nulls > 0 {
            parts.push(format!(
                "{} skipped in NOT NULL columns",
                many(self.skipped_nulls, "NULL")
            ));
        }
        if self.skipped_bytes > 0 {
            parts.push(format!(
                "{} skipped: only the first {BYTES_PREVIEW_LEN} bytes were copied",
                many(self.skipped_bytes, "binary value")
            ));
        }
        parts
    }
}

/// The rows an action works on, in the order the grid shows them.
#[derive(Clone)]
struct Picked {
    top: Vec<DraftId>,
    rows: Rows,
    end: Vec<DraftId>,
    /// How many rows were asked for. `None` for all rows of a table whose
    /// size is an estimate: only reading them tells.
    asked: Option<usize>,
}

enum Source<'a> {
    Draft(&'a Draft),
    Row(&'a [Cell]),
}

impl Picked {
    fn len(&self) -> usize {
        self.top.len() + self.rows.len() + self.end.len()
    }

    fn sources<'a>(&'a self, edits: Option<&'a Edits>) -> impl Iterator<Item = Source<'a>> {
        let drafts = move |ids: &'a [DraftId]| {
            ids.iter()
                .filter_map(move |id| edits?.draft(*id))
                .map(Source::Draft)
        };
        drafts(&self.top)
            .chain(self.rows.iter().map(|(_, cells)| Source::Row(cells)))
            .chain(drafts(&self.end))
    }

    /// How many of the values in `columns` are binary and here only in part.
    /// A pending edit takes the place of the value it changes.
    fn cut_values(&self, columns: Range<usize>, edits: Option<&Edits>) -> usize {
        let rows = self.rows.iter();
        rows.map(|(_, cells)| {
            let edit = edits.and_then(|edits| edits.row(cells));
            let shown = |column: &usize| edit.is_none_or(|edit| edit.value(*column).is_none());
            let columns = columns.clone().filter(|column| cells[*column].is_cut());
            columns.filter(shown).count()
        })
        .sum()
    }

    /// How many of the rows are marked for delete.
    fn marked(&self, edits: &Edits) -> usize {
        let marked = |cells| edits.row(cells).is_some_and(|edit| edit.deleted);
        let rows = self.rows.iter();
        rows.filter(|(_, cells)| marked(cells)).count()
    }

    fn draft_ids(&self) -> impl Iterator<Item = DraftId> {
        self.top.iter().chain(&self.end).copied()
    }
}

/// A table state in the grid's own terms.
type Table = TableState<Grid>;

impl Grid {
    /// Shows a short message over the grid.
    pub(super) fn say(table: &mut Table, text: String, refused: bool, cx: &mut Context<Table>) {
        let time = if refused { REFUSAL_TIME } else { NOTICE_TIME };
        let gone = cx.spawn(async move |table, cx| {
            cx.background_executor().timer(time).await;
            table
                .update(cx, |table, cx| {
                    table.delegate_mut().notice = None;
                    cx.notify();
                })
                .ok();
        });
        table.delegate_mut().notice = Some(Notice {
            text: text.into(),
            refused,
            _gone: gone,
        });
        cx.notify();
    }

    /// Whether the table can change. Says why when it cannot.
    fn can_change(table: &mut Table, cx: &mut Context<Table>) -> bool {
        let editable = table.delegate().edits.is_some();
        if !editable {
            Self::say(
                table,
                "Read-only: this table has no primary key.".into(),
                true,
                cx,
            );
        }
        editable
    }

    /// The selected rows. Those of the table that the grid does not hold are
    /// still missing.
    fn picked(&self) -> Picked {
        let (top, count) = (self.drafts_at(Place::Top), self.count().rows() as usize);
        let end = self.drafts_at(Place::End);
        let mut picked = Picked {
            top: Vec::new(),
            rows: self.pages.rows([]),
            end: Vec::new(),
            asked: match self.count() {
                RowCount::Estimate(_) if self.selection.is_open() => None,
                _ => Some(self.selection.row_count(top + count + end)),
            },
        };
        let mut rows = Vec::new();
        for range in self.selection.rows() {
            picked
                .top
                .extend(self.draft_ids(Place::Top, range.start..range.end.min(top)));
            let first = range.start.max(top) - top;
            // "All rows" runs to the real end, which an estimate may miss.
            let last = match (range.end, self.count()) {
                (usize::MAX, RowCount::Estimate(_)) => u64::MAX,
                (end, _) => (end.saturating_sub(top)).min(count) as u64,
            };
            rows.push(first as u64..last);
            let after = top + count;
            let last = range.end.min(after + end).saturating_sub(after);
            picked
                .end
                .extend(self.draft_ids(Place::End, range.start.max(after) - after..last));
        }
        picked.rows = self.pages.rows(rows);
        picked
    }

    fn draft_ids(&self, place: Place, places: Range<usize>) -> impl Iterator<Item = DraftId> {
        places.filter_map(move |nth| Some(self.edits.as_ref()?.draft_at(place, nth)?.id))
    }

    /// Runs `act` on `picked` once every row is here: at once when the grid
    /// holds them, else after reading the others. Does nothing past `limit`
    /// rows, or when the rows moved while it read. The binary values among
    /// `whole` are read whole too, unless they are more than [`MAX_BINARY`]
    /// or their row has no key to find it by; `act` sees which are not.
    ///
    /// One action waits at a time: the next one, another selection and an
    /// editor that opens each cancel it.
    fn with_rows(
        table: &mut Table,
        picked: Picked,
        whole: Range<usize>,
        limit: usize,
        window: &mut Window,
        cx: &mut Context<Table>,
        act: impl FnOnce(&mut Table, Picked, &mut Window, &mut Context<Table>) + 'static,
    ) {
        let refusal = move |rows: Option<usize>| {
            let rows = match rows {
                Some(rows) => format!("{} are selected", many(rows, "row")),
                None => format!("More than {} are selected", many(limit, "row")),
            };
            format!("{rows}. This works on up to {}.", thousands(limit as u64))
        };
        table.delegate_mut().reading = None;
        if let Some(asked) = picked.asked.filter(|asked| *asked > limit) {
            return Self::say(table, refusal(Some(asked)), true, cx);
        }
        if picked.rows.is_complete() && picked.rows.cut_bytes(whole.clone()) == 0 {
            return act(table, picked, window, cx);
        }
        let grid = table.delegate();
        let place = grid.place();
        let (driver, query, name) = (grid.driver(), grid.query().clone(), grid.table().clone());
        let (columns, key) = (grid.read_columns.clone(), grid.primary_key().to_vec());
        let rows = picked.rows.clone();
        let reading = krust_core::spawn(async move {
            let rows = rows
                .read(&*driver, &query, &name, &columns, &key, limit)
                .await?;
            match rows.cut_bytes(whole.clone()) {
                1..=MAX_BINARY => {
                    rows.read_whole(&*driver, &name, &columns, &key, whole)
                        .await
                }
                _ => Ok(rows),
            }
        });
        let task = cx.spawn_in(window, async move |table, cx| {
            let outcome = reading.await;
            table
                .update_in(cx, |table, window, cx| {
                    table.delegate_mut().reading = None;
                    cx.notify();
                    let refused = match outcome {
                        Ok(Ok(_)) if table.delegate().place() != place => {
                            "The rows changed while they were read. Nothing was done.".into()
                        }
                        Ok(Ok(rows)) => {
                            return act(table, Picked { rows, ..picked }, window, cx);
                        }
                        Ok(Err(RowsError::TooMany)) => refusal(None),
                        Ok(Err(RowsError::TooBig)) => {
                            "The selected rows hold too much text. Select fewer rows.".into()
                        }
                        Ok(Err(RowsError::Changed)) => {
                            "The rows changed on the server. Reload them and select again.".into()
                        }
                        Ok(Err(RowsError::Sql(error))) => {
                            format!("The rows could not be read: {error}")
                        }
                        Err(error) => format!("The rows could not be read: {error}"),
                    };
                    Self::say(table, refused, true, cx);
                })
                .ok();
        });
        table.delegate_mut().reading = Some(task);
        cx.notify();
    }

    /// Runs `act` on the pending edits, and cancels an action that still
    /// waits for its rows. The rows below a new row that came or went have
    /// moved, so nothing stays selected then.
    pub(super) fn change<R>(
        table: &mut Table,
        cx: &mut Context<Table>,
        act: impl FnOnce(&mut Edits) -> R,
    ) -> Option<R> {
        let grid = table.delegate_mut();
        grid.reading = None;
        let before = grid.place();
        let result = act(grid.edits.as_mut()?);
        if grid.place() != before {
            Self::select(table, Selection::Nothing, cx);
        }
        cx.notify();
        Some(result)
    }

    /// [`with_rows`](Self::with_rows) on the selected rows. They may be gone,
    /// when the table has fewer rows than the grid shows.
    fn with_selected(
        table: &mut Table,
        whole: Range<usize>,
        limit: usize,
        window: &mut Window,
        cx: &mut Context<Table>,
        act: impl FnOnce(&mut Table, Picked, &mut Window, &mut Context<Table>) + 'static,
    ) {
        let picked = table.delegate().picked();
        Self::with_rows(
            table,
            picked,
            whole,
            limit,
            window,
            cx,
            |table, picked, window, cx| {
                if picked.len() == 0 {
                    return Self::say(table, "The selected rows no longer exist.".into(), true, cx);
                }
                act(table, picked, window, cx)
            },
        )
    }

    /// What a position means now: it stays the same row while this stays
    /// equal.
    fn place(&self) -> (u64, usize, usize) {
        (
            self.pages.generation(),
            self.drafts_at(Place::Top),
            self.drafts_at(Place::End),
        )
    }

    /// Copies the selected cells, with the column names above them when
    /// `names`.
    pub(super) fn copy(
        table: &mut Table,
        names: bool,
        window: &mut Window,
        cx: &mut Context<Table>,
    ) {
        Self::copy_columns(table, names, false, window, cx);
    }

    /// Copies every column of the selected rows.
    pub(super) fn copy_rows(table: &mut Table, window: &mut Window, cx: &mut Context<Table>) {
        Self::copy_columns(table, false, true, window, cx);
    }

    fn copy_columns(
        table: &mut Table,
        names: bool,
        whole_rows: bool,
        window: &mut Window,
        cx: &mut Context<Table>,
    ) {
        let grid = table.delegate();
        if grid.selection.is_empty() {
            return;
        }
        let whole_rows = whole_rows || grid.selection.is_rows();
        let copying = Copying {
            origin: match whole_rows {
                true => Origin::Rows,
                false => Origin::Cells,
            },
            columns: match whole_rows {
                true => 0..grid.columns().len(),
                false => grid.selection.columns(grid.columns().len()),
            },
            names: names.then(|| grid.column_names()),
        };
        let whole = copying.columns.clone();
        Self::with_selected(
            table,
            whole,
            MAX_COPIED,
            window,
            cx,
            move |table, picked, _, cx| {
                if picked.len() <= COPIED_AT_ONCE {
                    let copy = copying.run(&picked, table.delegate().edits());
                    return Self::copied(table, copy, cx);
                }
                let edits = table.delegate().edits.clone();
                let copying =
                    cx.background_spawn(async move { copying.run(&picked, edits.as_ref()) });
                let task = cx.spawn(async move |table, cx| {
                    let copy = copying.await;
                    table
                        .update(cx, |table, cx| {
                            table.delegate_mut().reading = None;
                            Self::copied(table, copy, cx);
                        })
                        .ok();
                });
                table.delegate_mut().reading = Some(task);
                cx.notify();
            },
        );
    }

    fn copied(table: &mut Table, copy: Copy, cx: &mut Context<Table>) {
        cx.write_to_clipboard(copy.item);
        Self::say(table, copy.text, false, cx);
    }

    /// Copies the selection and takes it away: whole rows are marked for
    /// delete, cells become `NULL` where the column allows it.
    pub(super) fn cut(table: &mut Table, window: &mut Window, cx: &mut Context<Table>) {
        let grid = table.delegate();
        if grid.selection.is_empty() || !Self::can_change(table, cx) {
            return;
        }
        let grid = table.delegate();
        let rows = grid.selection.is_rows();
        let columns = grid.selection.columns(grid.columns().len());
        let copying = Copying {
            columns: columns.clone(),
            names: None,
            origin: match rows {
                true => Origin::CutRows,
                false => Origin::Cells,
            },
        };
        Self::with_selected(
            table,
            columns.clone(),
            MAX_CHANGED,
            window,
            cx,
            move |table, picked, _, cx| {
                let copy = copying.run(&picked, table.delegate().edits());
                if copy.cut > 0 {
                    return Self::say(table, not_whole(copy.cut, "cut"), true, cx);
                }
                let mut text = vec![copy.text.clone()];
                Self::copied(table, copy, cx);
                if rows {
                    let label = format!("cut {}", many(picked.len(), "row"));
                    let unkeyed = Self::mark_deleted(table, &picked, true, label, cx);
                    text.extend((unkeyed > 0).then(|| unkeyed_text(unkeyed)));
                } else {
                    let label = |cells| format!("cut {}", many(cells, "cell"));
                    let nulled = Self::write_null(table, &picked, columns, label, cx);
                    text.extend(nulled.skipped());
                }
                if text.len() > 1 {
                    Self::say(table, text.join("  ·  "), true, cx);
                }
            },
        );
    }

    /// Writes `NULL` to the selected cells whose column allows it.
    pub(super) fn set_null(table: &mut Table, window: &mut Window, cx: &mut Context<Table>) {
        if table.delegate().selection.is_empty() || !Self::can_change(table, cx) {
            return;
        }
        let grid = table.delegate();
        let columns = grid.selection.columns(grid.columns().len());
        let single = grid.selection.single_cell();
        let single = single.map(|at| grid.columns()[at.column].column.name.clone());
        Self::with_selected(
            table,
            0..0,
            MAX_CHANGED,
            window,
            cx,
            move |table, picked, _, cx| {
                let label = |cells| match single {
                    Some(name) => format!("set {name} to NULL"),
                    None => format!("set {} to NULL", many(cells, "cell")),
                };
                let nulled = Self::write_null(table, &picked, columns, label, cx);
                let skipped: Vec<String> = nulled.skipped().collect();
                if !skipped.is_empty() {
                    let text = format!("Set {} to NULL", many(nulled.cells, "cell"));
                    let text = [vec![text], skipped].concat().join("  ·  ");
                    Self::say(table, text, true, cx);
                }
            },
        );
    }

    fn write_null(
        table: &mut Table,
        picked: &Picked,
        columns: Range<usize>,
        label: impl FnOnce(usize) -> String,
        cx: &mut Context<Table>,
    ) -> Nulled {
        let grid = table.delegate();
        let nullable: Vec<usize> = grid.nullable(columns.clone()).collect();
        let Some(edits) = grid.edits() else {
            return Nulled::default();
        };
        let marked_rows = picked.marked(edits);
        let unkeyed = |(_, cells): &(u64, &[Cell])| edits.key(cells).is_none();
        let unkeyed_rows = picked.rows.iter().filter(unkeyed).count();
        let generated = grid.columns()[columns.clone()].iter();
        let generated_columns = generated.filter(|info| info.generated).count();
        let rows = picked.len() - marked_rows - unkeyed_rows;
        let nulled = Nulled {
            cells: rows * nullable.len(),
            not_null: rows * (columns.len() - nullable.len() - generated_columns),
            skipped: Skipped {
                marked_rows,
                unkeyed_rows,
                generated_columns,
            },
        };
        let label = label(nulled.cells);
        Self::change(table, cx, |edits| {
            edits.step(label, |edits| {
                for (_, cells) in picked.rows.iter() {
                    if edits.row(cells).is_some_and(|edit| edit.deleted) {
                        continue;
                    }
                    for &column in &nullable {
                        edits.set(cells, column, Value::Null);
                    }
                }
                for id in picked.draft_ids() {
                    for &column in &nullable {
                        edits.set_draft(id, column, Some(Value::Null));
                    }
                }
            })
        });
        nulled
    }

    /// Gives the selected cells of new rows back to their default.
    pub(super) fn use_default(table: &mut Table, cx: &mut Context<Table>) {
        let grid = table.delegate();
        let ids: Vec<DraftId> = grid.picked().draft_ids().collect();
        let columns = grid.selection.columns(grid.columns().len());
        let label = match grid.selection.single_cell() {
            Some(at) => format!("use default for {}", grid.columns()[at.column].column.name),
            None => format!(
                "use default for {}",
                many(ids.len() * columns.len(), "cell")
            ),
        };
        Self::change(table, cx, |edits| {
            edits.step(label, |edits| {
                for &id in &ids {
                    for column in columns.clone() {
                        edits.set_draft(id, column, None);
                    }
                }
            })
        });
    }

    /// Marks the selected rows for delete and removes the selected new rows.
    /// When every one is marked already, takes the marks back: the footer
    /// says which of the two it is.
    pub(super) fn delete_or_restore(
        table: &mut Table,
        window: &mut Window,
        cx: &mut Context<Table>,
    ) {
        let deleted = !table.delegate().all_marked();
        Self::mark(table, deleted, window, cx);
    }

    /// Marks the selected rows for delete and removes the selected new rows.
    pub(super) fn delete(table: &mut Table, window: &mut Window, cx: &mut Context<Table>) {
        Self::mark(table, true, window, cx);
    }

    /// Takes back the delete marks of the selected rows.
    pub(super) fn restore(table: &mut Table, window: &mut Window, cx: &mut Context<Table>) {
        Self::mark(table, false, window, cx);
    }

    /// Marks the selected rows for delete (`deleted`), or takes the marks
    /// back.
    fn mark(table: &mut Table, deleted: bool, window: &mut Window, cx: &mut Context<Table>) {
        if table.delegate().selection.is_empty() || !Self::can_change(table, cx) {
            return;
        }
        Self::with_selected(
            table,
            0..0,
            MAX_CHANGED,
            window,
            cx,
            move |table, picked, _, cx| {
                let Some(edits) = table.delegate().edits() else {
                    return;
                };
                let marked = picked.marked(edits);
                let changing = match deleted {
                    true => picked.rows.len() - marked,
                    false => marked,
                };
                let label = match (deleted, changing, picked.draft_ids().count()) {
                    (false, 0, _) => {
                        let text = "No selected row is marked for delete.";
                        return Self::say(table, text.into(), true, cx);
                    }
                    (true, 0, 0) => {
                        let text = "The selected rows are marked for delete already.";
                        return Self::say(table, text.into(), true, cx);
                    }
                    (false, 1, _) => "restore row".into(),
                    (false, rows, _) => format!("restore {}", many(rows, "row")),
                    (true, 0, 1) => "remove new row".into(),
                    (true, 0, drafts) => format!("remove {}", many(drafts, "new row")),
                    (true, 1, 0) => "delete row".into(),
                    (true, rows, drafts) => format!("delete {}", many(rows + drafts, "row")),
                };
                let unkeyed = Self::mark_deleted(table, &picked, deleted, label, cx);
                if unkeyed > 0 {
                    Self::say(table, unkeyed_text(unkeyed), true, cx);
                }
            },
        );
    }

    /// Returns how many rows have no key to mark them by.
    fn mark_deleted(
        table: &mut Table,
        picked: &Picked,
        deleted: bool,
        label: String,
        cx: &mut Context<Table>,
    ) -> usize {
        let drafts: HashSet<DraftId> = match deleted {
            true => picked.draft_ids().collect(),
            false => HashSet::new(),
        };
        let unkeyed = Self::change(table, cx, |edits| {
            edits.step(label, |edits| {
                edits.remove_drafts(&drafts);
                let rows = picked.rows.iter();
                rows.filter(|(_, cells)| !edits.set_deleted(cells, deleted))
                    .count()
            })
        });
        unkeyed.unwrap_or_default()
    }

    /// Adds a new row for each selected one, with its values. A key that the
    /// database fills in is left to it. One new row opens its editor; more
    /// are selected.
    pub(super) fn duplicate(table: &mut Table, window: &mut Window, cx: &mut Context<Table>) {
        Self::commit(table, window, cx);
        if table.delegate().selection.is_empty() || !Self::can_change(table, cx) {
            return;
        }
        let every = 0..table.delegate().columns.len();
        Self::with_selected(
            table,
            every,
            MAX_CHANGED,
            window,
            cx,
            |table, picked, window, cx| {
                let grid = table.delegate();
                let every = 0..grid.columns.len();
                let cut = picked.cut_values(every, grid.edits());
                if cut > 0 {
                    return Self::say(table, not_whole(cut, "duplicated"), true, cx);
                }
                let grid = table.delegate_mut();
                let first = grid.drafts_at(Place::Top);
                let Some(edits) = &grid.edits else {
                    return;
                };
                let rows: Vec<_> = picked
                    .sources(Some(edits))
                    .map(|source| duplicate(source, edits, &grid.columns, &grid.primary_key))
                    .collect();
                let added = rows.len();
                let label = match added {
                    0 => return,
                    1 => "duplicate row".into(),
                    _ => format!("duplicate {}", many(added, "row")),
                };
                let Some(edits) = &mut grid.edits else {
                    return;
                };
                edits.step(label, |edits| {
                    for values in rows {
                        let id = edits.add_draft();
                        for (column, value) in values.into_iter().enumerate() {
                            if value.is_some() {
                                edits.set_draft(id, column, value);
                            }
                        }
                    }
                });
                if added == 1 {
                    let column = grid.first_to_fill();
                    Self::continue_edit(table, first, column, window, cx);
                } else {
                    Self::select(table, Selection::rows_from(first, added), cx);
                    table.scroll_to_row(first, cx);
                }
            },
        );
    }

    /// Writes the clipboard's cells over the grid from the top-left selected
    /// cell, in the shape they were copied. Rows past the end of the table
    /// become new rows after its last one; columns past the last are
    /// dropped. A paste that starts on a new row above the table goes on in
    /// more new rows, never over the table's rows.
    pub(super) fn paste(table: &mut Table, window: &mut Window, cx: &mut Context<Table>) {
        if !Self::can_change(table, cx) {
            return;
        }
        let read = match cx.read_from_clipboard() {
            Some(item) => clip::paste(&item, MAX_CHANGED),
            None => Err(Unpasted::NoText),
        };
        let clip = match read {
            Ok(clip) => clip,
            Err(Unpasted::NoText) => {
                return Self::say(table, "The clipboard holds no text.".into(), true, cx);
            }
            Err(Unpasted::TooMany) => {
                let most = thousands(MAX_CHANGED as u64);
                let text = format!(
                    "The clipboard holds more than {most} rows. A paste takes up to {most}."
                );
                return Self::say(table, text, true, cx);
            }
        };
        let grid = table.delegate();
        let start = match grid.selection.top_left() {
            Some(start) => start,
            // There is no cell to select in an empty table.
            None if grid.rows_count(cx) == 0 && grid.count() != RowCount::Unknown => {
                At { row: 0, column: 0 }
            }
            None => {
                return Self::say(table, "Select a cell to paste at.".into(), true, cx);
            }
        };
        let count = clip.rows.len();
        // The rows of the table that the block may cover. Only reading tells
        // where the table ends while its count is an estimate.
        let top = grid.drafts_at(Place::Top);
        let first = start.row.saturating_sub(top) as u64;
        let above = top.saturating_sub(start.row).min(count);
        let mut last = first + (count - above) as u64;
        if let RowCount::Exact(rows) = grid.count() {
            last = last.min(rows);
        }
        if above > 0 {
            last = first;
        }
        let rows = (first < last).then_some(first..last);
        let picked = Picked {
            top: grid
                .draft_ids(Place::Top, start.row..start.row + above)
                .collect(),
            rows: grid.pages.rows(rows),
            end: Vec::new(),
            asked: Some(count),
        };
        Self::with_rows(
            table,
            picked,
            0..0,
            MAX_CHANGED,
            window,
            cx,
            move |table, picked, _, cx| Self::write_clip(table, clip, start, picked, cx),
        );
    }

    fn write_clip(
        table: &mut Table,
        mut clip: Clip,
        start: At,
        mut picked: Picked,
        cx: &mut Context<Table>,
    ) {
        let grid = table.delegate_mut();
        let count = clip.rows.len();
        let before = grid.count().rows();
        let covered = picked.top.len() + picked.rows.len();
        // What the read found out about the size of the table.
        let last = picked.rows.iter().last().map(|(row, _)| row + 1);
        if covered < count
            && let Some(end) = picked.rows.end()
        {
            // An empty page past the first says only that the table ends
            // somewhere before it.
            if last.is_none() && end > 0 && end.is_multiple_of(PAGE_ROWS) {
                return Self::say(table, "That row no longer exists.".into(), true, cx);
            }
            grid.count = RowCount::Exact(end);
        } else if let Some(last) = last
            && last > before
        {
            grid.count = RowCount::Estimate(last + 1);
        }
        let top = grid.drafts_at(Place::Top);
        let end = top + grid.count().rows() as usize;
        let place = match start.row < top {
            true => Place::Top,
            false => Place::End,
        };
        if covered < count && place == Place::End {
            if start.row > end + grid.drafts_at(Place::End) {
                return Self::say(table, "That row no longer exists.".into(), true, cx);
            }
            let first = start.row.saturating_sub(end);
            picked.end = grid
                .draft_ids(Place::End, first..first + count - covered)
                .collect();
        }

        let columns = &grid.columns[start.column..];
        let columns = &columns[..columns.len().min(clip.columns())];
        let mut pasted = Pasted {
            rows: count,
            columns: columns.len(),
            dropped_columns: clip.columns() - columns.len(),
            ..Pasted::default()
        };
        let Some(edits) = &mut grid.edits else {
            return;
        };
        let label = match (count, columns.len()) {
            (1, 1) => format!("paste {}", columns[0].column.name),
            (rows, columns) => {
                format!("paste {} × {}", many(rows, "row"), many(columns, "column"))
            }
        };
        let cut = clip.cut.iter();
        pasted.skipped_bytes = cut.filter(|(_, column)| *column < columns.len()).count();
        // The start of a longer value, which another app gave back.
        let is_start = |value: &Value| matches!(value, Value::Text(text) if text.starts_with(r"\x") && text.ends_with('…'));
        for row in &mut clip.rows {
            for (value, info) in row.iter_mut().zip(columns) {
                if info.column.kind == ColumnKind::Binary && value.as_ref().is_some_and(is_start) {
                    *value = None;
                    pasted.skipped_bytes += 1;
                }
            }
        }
        // Whole rows bring a key that the database counts up. The table has
        // it already, so a new row gets its own, and a row that is there
        // keeps its own. A cut row frees its key when it goes, so the first
        // new row that it is pasted into takes it.
        let whole_rows = matches!(clip.origin, Origin::Rows | Origin::CutRows);
        let own_key = |info: &ColumnInfo| whole_rows && is_generated_key(info, &grid.primary_key);
        let skips = |info: &ColumnInfo| info.generated || own_key(info);
        pasted.skipped.generated_columns = columns.iter().filter(|info| skips(info)).count();
        let drafts = edits
            .drafts()
            .filter_map(|draft| edits.key_of(&draft.values));
        let mut taken: HashSet<RowKey> = drafts.collect();
        let mut takes_key = |edits: &Edits, row: &[Option<Value>]| {
            clip.origin == Origin::CutRows
                && start.column == 0
                && edits
                    .key_of(row)
                    .is_some_and(|key| edits.is_deleted(&key) && taken.insert(key))
        };
        edits.step(label, |edits| {
            let mut rows = clip.rows.into_iter();
            let foreign = clip.origin == Origin::Foreign;
            let mut write_draft = |edits: &mut Edits, id, row: Vec<Option<Value>>| {
                let keeps_key = takes_key(edits, &row);
                for (index, (value, info)) in row.into_iter().zip(columns).enumerate() {
                    if skips(info) && (info.generated || !keeps_key) {
                        continue;
                    }
                    let now = |draft: &Draft| draft.values[start.column + index].clone();
                    let null_now = edits.draft(id).and_then(now) == Some(Value::Null);
                    let value = fitted(value, info, foreign, null_now)
                        // A new row leaves such a column to its default.
                        .filter(|value| info.nullable || *value != Value::Null);
                    if value.is_some() {
                        edits.set_draft(id, start.column + index, value);
                    }
                }
            };
            for (id, row) in picked.top.iter().zip(&mut rows) {
                write_draft(edits, *id, row);
            }
            for ((_, cells), row) in picked.rows.iter().zip(&mut rows) {
                if edits.key(cells).is_none() {
                    pasted.skipped.unkeyed_rows += 1;
                    continue;
                }
                if edits.row(cells).is_some_and(|edit| edit.deleted) {
                    pasted.skipped.marked_rows += 1;
                    continue;
                }
                for (index, (value, info)) in row.into_iter().zip(columns).enumerate() {
                    if skips(info) {
                        continue;
                    }
                    let column = start.column + index;
                    let staged = edits.row(cells).and_then(|edit| edit.value(column));
                    let null_now = match staged {
                        Some(staged) => *staged == Value::Null,
                        None => cells[column] == Cell::Null,
                    };
                    match fitted(value, info, foreign, null_now) {
                        Some(Value::Null) if !info.nullable => pasted.skipped_nulls += 1,
                        Some(value) => {
                            edits.set(cells, column, value);
                        }
                        None => {}
                    }
                }
            }
            for (id, row) in picked.end.iter().zip(&mut rows) {
                write_draft(edits, *id, row);
            }
            for row in rows {
                let id = edits.add_draft_at(place);
                write_draft(edits, id, row);
            }
        });
        Self::changed(table, before, cx);
        let corner = Spot::Cell(At {
            row: start.row + count - 1,
            column: start.column + pasted.columns - 1,
        });
        let block = Selection::at(Spot::Cell(start)).extend(corner);
        Self::select(table, block, cx);
        table.delegate_mut().pasted = Some(pasted);
        // Show the rows it added, when its first row can stay on screen.
        if count < table.visible_range().rows().len() {
            Self::reveal_row(table, corner.row());
        }
        cx.notify();
    }

    /// The columns of `columns` that take a written `NULL`.
    pub(super) fn nullable(&self, columns: Range<usize>) -> impl Iterator<Item = usize> {
        let info = |column: &usize| &self.columns()[*column];
        columns.filter(move |column| info(column).nullable && !info(column).generated)
    }

    fn column_names(&self) -> Vec<String> {
        let names = self.columns().iter().map(|info| info.column.name.clone());
        names.collect()
    }

    /// How many rows are selected, as far as the grid knows.
    pub(super) fn selected_rows(&self) -> usize {
        let drafts = self.drafts_at(Place::Top) + self.drafts_at(Place::End);
        self.selection
            .row_count(drafts + self.count().rows() as usize)
    }

    /// How many rows are selected, and how many of them are marked for
    /// delete. `None` when the grid does not hold every one: then only
    /// reading them tells.
    pub(super) fn selected_marks(&self) -> Option<(usize, usize)> {
        let picked = self.picked();
        let marks = || match self.edits() {
            Some(edits) if edits.deletes() > 0 => picked.marked(edits),
            _ => 0,
        };
        (picked.rows.is_complete()).then(|| (picked.len(), marks()))
    }

    /// Whether every selected row is known to be marked for delete.
    pub(super) fn all_marked(&self) -> bool {
        self.edits().is_some_and(|edits| edits.deletes() > 0)
            && (self.selected_marks()).is_some_and(|(rows, marked)| rows > 0 && marked == rows)
    }
}

/// What setting cells to `NULL` did.
#[derive(Default)]
struct Nulled {
    cells: usize,
    /// Cells of `NOT NULL` columns, which keep their values.
    not_null: usize,
    skipped: Skipped,
}

impl Nulled {
    fn skipped(&self) -> impl Iterator<Item = String> {
        let not_null = match self.not_null {
            0 => None,
            1 => Some("1 cell in a NOT NULL column kept".into()),
            cells => Some(format!("{} in NOT NULL columns kept", many(cells, "cell"))),
        };
        not_null.into_iter().chain(self.skipped.parts())
    }
}

/// A copy to make from the picked rows.
struct Copying {
    columns: Range<usize>,
    names: Option<Vec<String>>,
    origin: Origin,
}

struct Copy {
    item: ClipboardItem,
    /// Binary values that it holds only the start of.
    cut: usize,
    /// What was copied, for the user.
    text: String,
}

impl Copying {
    fn run(&self, picked: &Picked, edits: Option<&Edits>) -> Copy {
        let mut cut = 0;
        let rows: Vec<Vec<Copied>> = picked
            .sources(edits)
            .map(|source| {
                let edit = match source {
                    Source::Row(cells) => edits.and_then(|edits| edits.row(cells)),
                    Source::Draft(_) => None,
                };
                self.columns
                    .clone()
                    .map(|column| {
                        let staged = match source {
                            Source::Draft(draft) => match &draft.values[column] {
                                None => return left_to_default(),
                                staged => staged.as_ref(),
                            },
                            Source::Row(_) => edit.and_then(|edit| edit.value(column)),
                        };
                        let copied = match (staged, &source) {
                            (Some(value), _) => written(value.clone()),
                            (None, Source::Row(cells)) => held(&cells[column]),
                            (None, Source::Draft(_)) => left_to_default(),
                        };
                        cut += usize::from(copied.value == CopiedValue::Cut);
                        copied
                    })
                    .collect()
            })
            .collect();
        let names = self
            .names
            .as_ref()
            .map(|names| &names[self.columns.clone()]);
        let columns = self.columns.len();
        let whole_rows = self.origin != Origin::Cells;
        let mut text = match (whole_rows, rows.len(), columns) {
            (true, rows, _) => format!("Copied {}", many(rows, "row")),
            (false, 1, 1) => "Copied 1 cell".into(),
            (false, rows, columns) => {
                format!("Copied {} × {}", many(rows, "row"), many(columns, "column"))
            }
        };
        if cut > 0 {
            text.push_str(&format!(
                " · {} cut to {BYTES_PREVIEW_LEN} bytes",
                many(cut, "binary value")
            ));
        }
        Copy {
            item: clip::copy(names, &rows, self.origin),
            cut,
            text,
        }
    }
}

fn written(value: Value) -> Copied {
    match value {
        Value::Null => Copied {
            text: String::new(),
            value: CopiedValue::Null,
        },
        Value::Text(text) => Copied {
            text,
            value: CopiedValue::Text,
        },
        Value::Bytes(bytes) => Copied {
            text: hex(&bytes, bytes.len() as u64),
            value: CopiedValue::Bytes,
        },
    }
}

fn held(cell: &Cell) -> Copied {
    match cell {
        Cell::Null => written(Value::Null),
        Cell::Text(text) => written(Value::Text(text.clone())),
        Cell::Bytes { len, preview } if preview.len() as u64 == *len => {
            written(Value::Bytes(preview.clone()))
        }
        Cell::Bytes { len, preview } => Copied {
            text: hex(preview, *len),
            value: CopiedValue::Cut,
        },
    }
}

fn left_to_default() -> Copied {
    Copied {
        text: String::new(),
        value: CopiedValue::Default,
    }
}

/// A pasted value as the column takes it. An empty cell of a spreadsheet
/// stands for no value in a column that has no empty text, such as a number
/// or a date.
///
/// `null_now` tells that the target holds `NULL`. Another app shows it as an
/// empty cell and gives it back as empty text, which is then no change.
fn fitted(value: Option<Value>, info: &ColumnInfo, foreign: bool, null_now: bool) -> Option<Value> {
    let has_empty_text = matches!(
        info.column.kind,
        ColumnKind::Text | ColumnKind::Binary | ColumnKind::Other
    );
    match value {
        Some(Value::Text(text)) if text.is_empty() && foreign && null_now => None,
        Some(Value::Text(text)) if text.is_empty() && foreign && !has_empty_text => {
            Some(Value::Null)
        }
        Some(Value::Text(text)) => Some(Value::written(text, info.column.kind)),
        // A column of text takes the hex form.
        Some(Value::Bytes(bytes)) if info.column.kind != ColumnKind::Binary => {
            Some(Value::Text(hex(&bytes, bytes.len() as u64)))
        }
        value => value,
    }
}

/// The values of a duplicate of `source`, with `None` for a default.
fn duplicate(
    source: Source<'_>,
    edits: &Edits,
    columns: &[ColumnInfo],
    primary_key: &[String],
) -> Vec<Option<Value>> {
    let edit = match source {
        Source::Row(cells) => edits.row(cells),
        Source::Draft(_) => None,
    };
    let columns = columns.iter().enumerate();
    columns
        .map(|(column, info)| {
            if info.generated || is_generated_key(info, primary_key) {
                return None;
            }
            if let Some(value) = edit.and_then(|edit| edit.value(column)) {
                return Some(value.clone());
            }
            match source {
                Source::Draft(draft) => draft.values[column].clone(),
                Source::Row(cells) => match &cells[column] {
                    Cell::Null => Some(Value::Null),
                    Cell::Text(text) => Some(Value::Text(text.clone())),
                    Cell::Bytes { len, preview } if preview.len() as u64 == *len => {
                        Some(Value::Bytes(preview.clone()))
                    }
                    Cell::Bytes { .. } => None,
                },
            }
        })
        .collect()
}

/// Why an action on binary values did nothing: it would lose their ends.
fn not_whole(values: usize, done: &str) -> String {
    format!(
        "{} could not be read whole. Nothing was {done}.",
        many(values, "binary value")
    )
}

fn unkeyed_text(rows: usize) -> String {
    format!("{} with a binary primary key skipped", many(rows, "row"))
}

/// `1 row`, `1,200 rows`.
pub(super) fn many(count: usize, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{} {noun}{plural}", thousands(count as u64))
}
