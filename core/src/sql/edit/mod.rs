//! Pending edits to one table: the change set that the user builds in the
//! grid before Review & apply. See "Edits are a change set" in
//! `docs/plan.md`.
//!
//! Rows are keyed by primary key, never by position. A sort, a filter or a
//! reload moves rows, and each edit finds its row again by key.

use std::sync::Arc;

use super::{Dialect, Statement, TableRef};
use crate::{
    history::History,
    model::{Cell, RowChange, RowKey, Value},
};

/// The edits to one table that wait for Review & apply, in the order the
/// user first made each one.
#[derive(Clone, Debug)]
pub struct Edits {
    /// Column names, in the order a row holds its cells.
    columns: Vec<String>,
    /// The position in a row of each primary key column, in key order.
    key: Vec<usize>,
    /// Every entry holds a change; an entry left empty is removed. Shared
    /// with the steps in `history`, so a step costs no copy of the rows.
    entries: Vec<Arc<Entry>>,
    next_draft: u64,
    history: History<Vec<Arc<Entry>>>,
}

/// One pending change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// Edits to a row that the table holds.
    Row(RowEdit),
    /// A new row.
    Draft(Draft),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowEdit {
    pub key: RowKey,
    /// The row as the grid showed it when the user first changed it.
    pub before: Vec<Cell>,
    /// New values by column position, in column order.
    pub after: Vec<(usize, Value)>,
    /// The row goes. The delete keeps `after`, so taking it back brings the
    /// edits back.
    pub deleted: bool,
}

impl RowEdit {
    /// The staged value of `column`, if it has one.
    pub fn value(&self, column: usize) -> Option<&Value> {
        self.after
            .iter()
            .find(|(staged, _)| *staged == column)
            .map(|(_, value)| value)
    }
}

/// Names a new row while it is pending.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DraftId(u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    pub id: DraftId,
    /// One slot per column. `None` leaves the column out of the insert, so
    /// the database fills in its default.
    pub values: Vec<Option<Value>>,
}

/// The row that an entry changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Row(RowKey),
    Draft(DraftId),
}

impl Entry {
    pub fn target(&self) -> Target {
        match self {
            Self::Row(edit) => Target::Row(edit.key.clone()),
            Self::Draft(draft) => Target::Draft(draft.id),
        }
    }
}

impl Edits {
    /// Returns `None` for a table without a primary key, or when a key
    /// column is not among `columns`: such a table is read-only.
    pub fn new(columns: Vec<String>, primary_key: &[String]) -> Option<Self> {
        if primary_key.is_empty() {
            return None;
        }
        let key = primary_key
            .iter()
            .map(|name| columns.iter().position(|column| column == name))
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            columns,
            key,
            entries: Vec::new(),
            next_draft: 0,
            history: History::default(),
        })
    }

    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    /// The number of changes, as Review & apply lists them.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &[Arc<Entry>] {
        &self.entries
    }

    /// How many rows are marked for delete.
    pub fn deletes(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| matches!(&***entry, Entry::Row(edit) if edit.deleted))
            .count()
    }

    /// New rows, in the order the user added them.
    pub fn drafts(&self) -> impl Iterator<Item = &Draft> {
        self.entries.iter().filter_map(|entry| match &**entry {
            Entry::Draft(draft) => Some(draft),
            Entry::Row(_) => None,
        })
    }

    pub fn draft(&self, id: DraftId) -> Option<&Draft> {
        self.drafts().find(|draft| draft.id == id)
    }

    /// The primary key of `row`, or `None` when a key cell is not text.
    pub fn key(&self, row: &[Cell]) -> Option<RowKey> {
        let columns = self
            .key
            .iter()
            .map(|&index| match row.get(index)? {
                Cell::Text(text) => Some((self.columns[index].clone(), text.clone())),
                Cell::Null | Cell::Bytes { .. } => None,
            })
            .collect::<Option<Vec<_>>>()?;
        RowKey::new(columns)
    }

    /// The pending edit of `row`, found by its primary key.
    pub fn row(&self, row: &[Cell]) -> Option<&RowEdit> {
        self.entries.iter().find_map(|entry| match &**entry {
            Entry::Row(edit) if self.has_key(row, &edit.key) => Some(edit),
            _ => None,
        })
    }

    /// Stages `value` for `column` of `row`. A value equal to the row's own
    /// takes the edit back. Returns `false` when `row` has no key.
    pub fn set(&mut self, row: &[Cell], column: usize, value: Value) -> bool {
        let Some(edit) = self.row_entry(row) else {
            return false;
        };
        let unchanged = same(&edit.before[column], &value);
        match edit
            .after
            .binary_search_by_key(&column, |(staged, _)| *staged)
        {
            Ok(index) if unchanged => {
                edit.after.remove(index);
            }
            Ok(index) => edit.after[index].1 = value,
            Err(_) if unchanged => {}
            Err(index) => edit.after.insert(index, (column, value)),
        }
        self.prune();
        true
    }

    /// Takes back the staged value of `column` in `row`.
    pub fn revert(&mut self, row: &[Cell], column: usize) {
        if let Some(index) = self.row_index(row)
            && let Entry::Row(edit) = Arc::make_mut(&mut self.entries[index])
        {
            edit.after.retain(|(staged, _)| *staged != column);
        }
        self.prune();
    }

    /// Marks `row` for delete, or takes the mark back. Returns `false` when
    /// `row` has no key.
    pub fn toggle_delete(&mut self, row: &[Cell]) -> bool {
        let Some(edit) = self.row_entry(row) else {
            return false;
        };
        edit.deleted = !edit.deleted;
        self.prune();
        true
    }

    /// Adds a new row with every column left to its default.
    pub fn add_draft(&mut self) -> DraftId {
        let id = DraftId(self.next_draft);
        self.next_draft += 1;
        self.entries.push(Arc::new(Entry::Draft(Draft {
            id,
            values: vec![None; self.columns.len()],
        })));
        id
    }

    /// Sets `column` of a new row. `None` leaves it to its default.
    pub fn set_draft(&mut self, id: DraftId, column: usize, value: Option<Value>) {
        if let Some(index) = self.position(&Target::Draft(id))
            && let Entry::Draft(draft) = Arc::make_mut(&mut self.entries[index])
            && let Some(slot) = draft.values.get_mut(column)
        {
            *slot = value;
        }
    }

    /// Takes back one change, as Undo in Review & apply does. On a row
    /// marked for delete it takes back the mark, and the row's edits show
    /// again.
    pub fn undo(&mut self, target: &Target) {
        let Some(index) = self.position(target) else {
            return;
        };
        if let Entry::Row(edit) = Arc::make_mut(&mut self.entries[index])
            && edit.deleted
        {
            edit.deleted = false;
        } else {
            self.entries.remove(index);
        }
        self.prune();
    }

    /// Runs one user action that changes the edits, as one step of undo
    /// named `label` (`delete row`). An action that changes nothing is no
    /// step.
    pub fn step<R>(&mut self, label: impl Into<String>, act: impl FnOnce(&mut Self) -> R) -> R {
        let before = self.entries.clone();
        let result = act(self);
        if self.entries != before {
            self.history.record(label, before);
        }
        result
    }

    /// Takes back the last step. Returns `false` when there is none.
    pub fn undo_step(&mut self) -> bool {
        self.history.undo(&mut self.entries)
    }

    /// Does the last step taken back again. Returns `false` when there is
    /// none.
    pub fn redo_step(&mut self) -> bool {
        self.history.redo(&mut self.entries)
    }

    /// The steps that undo and redo can take.
    pub fn history(&self) -> &History<Vec<Arc<Entry>>> {
        &self.history
    }

    /// Drops the entry of `target` once its change is applied. The steps go
    /// too: undo must not bring back a change that the table already has.
    pub fn applied(&mut self, target: &Target) {
        self.history.clear();
        if let Some(index) = self.position(target) {
            self.entries.remove(index);
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// The change of each entry with its target, in order.
    pub fn changes(&self) -> Vec<(Target, RowChange)> {
        self.entries
            .iter()
            .map(|entry| (entry.target(), self.change(entry)))
            .collect()
    }

    /// The statements that apply the changes, one per entry, in order.
    pub fn statements(&self, dialect: Dialect, table: &TableRef) -> Vec<(Target, Statement)> {
        self.changes()
            .into_iter()
            .flat_map(|(target, change)| {
                dialect
                    .changes(table, &[change])
                    .into_iter()
                    .map(move |statement| (target.clone(), statement))
            })
            .collect()
    }

    fn change(&self, entry: &Entry) -> RowChange {
        let name = |column: usize| self.columns[column].clone();
        match entry {
            Entry::Row(edit) if edit.deleted => RowChange::Delete {
                key: edit.key.clone(),
            },
            Entry::Row(edit) => RowChange::Update {
                key: edit.key.clone(),
                changes: edit
                    .after
                    .iter()
                    .map(|(column, value)| (name(*column), value.clone()))
                    .collect(),
            },
            Entry::Draft(draft) => RowChange::Insert {
                values: draft
                    .values
                    .iter()
                    .enumerate()
                    .filter_map(|(column, value)| Some((name(column), value.clone()?)))
                    .collect(),
            },
        }
    }

    /// Whether `row` has the primary key `key`.
    pub fn has_key(&self, row: &[Cell], key: &RowKey) -> bool {
        key.columns()
            .iter()
            .zip(&self.key)
            .all(|((_, value), &index)| matches!(row.get(index), Some(Cell::Text(text)) if text == value))
    }

    fn row_index(&self, row: &[Cell]) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| matches!(&**entry, Entry::Row(edit) if self.has_key(row, &edit.key)))
    }

    /// The entry of `row`, made when it has none.
    fn row_entry(&mut self, row: &[Cell]) -> Option<&mut RowEdit> {
        let index = match self.row_index(row) {
            Some(index) => index,
            None => {
                let key = self.key(row)?;
                self.entries.push(Arc::new(Entry::Row(RowEdit {
                    key,
                    before: row.to_vec(),
                    after: Vec::new(),
                    deleted: false,
                })));
                self.entries.len() - 1
            }
        };
        match Arc::make_mut(&mut self.entries[index]) {
            Entry::Row(edit) => Some(edit),
            Entry::Draft(_) => None,
        }
    }

    fn position(&self, target: &Target) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.target() == *target)
    }

    /// Removes rows that no longer change anything.
    fn prune(&mut self) {
        self.entries.retain(|entry| match &**entry {
            Entry::Row(edit) => edit.deleted || !edit.after.is_empty(),
            Entry::Draft(_) => true,
        });
    }
}

/// Whether writing `value` leaves `cell` as it is.
fn same(cell: &Cell, value: &Value) -> bool {
    match (cell, value) {
        (Cell::Null, Value::Null) => true,
        (Cell::Text(text), Value::Text(new)) => text == new,
        _ => false,
    }
}

#[cfg(test)]
mod tests;
