//! Pending edits to one table: the change set that the user builds in the
//! grid before Review & apply. See "Edits are a change set" in
//! `docs/plan.md`.
//!
//! Rows are keyed by primary key, never by position. A sort, a filter or a
//! reload moves rows, and each edit finds its row again by key.

mod carry;
mod index;

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

pub use self::carry::{Carry, Lost, Moved, Shape};
use self::index::Index;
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
    /// Finds an entry without a walk over `entries`: the grid asks for every
    /// cell it paints, and a bulk action for every row it changes.
    index: Index,
    /// A step runs. The entries it leaves empty go when it ends, so a step
    /// over many rows moves the others once.
    stepping: bool,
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
    /// The row as the grid showed it, each cell from when the user first
    /// changed it.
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

/// Where the grid shows a new row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Place {
    /// Above the table's rows.
    #[default]
    Top,
    /// After the table's last row.
    End,
}

/// Names a new row while it is pending.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DraftId(u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    pub id: DraftId,
    pub place: Place,
    /// One slot per column. `None` leaves the column out of the insert, so
    /// the database fills in its default.
    pub values: Vec<Option<Value>>,
}

/// The row that an entry changes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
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

    /// Whether the entry no longer changes anything.
    fn is_idle(&self) -> bool {
        matches!(self, Self::Row(edit) if !edit.deleted && edit.after.is_empty())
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
            index: Index::default(),
            stepping: false,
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

    /// How many new rows show at `place`.
    pub fn drafts_at(&self, place: Place) -> usize {
        self.index.drafts(place).len()
    }

    /// New row `nth` of those at `place`.
    pub fn draft_at(&self, place: Place, nth: usize) -> Option<&Draft> {
        self.as_draft(*self.index.drafts(place).get(nth)?)
    }

    pub fn draft(&self, id: DraftId) -> Option<&Draft> {
        self.as_draft(self.index.draft(id)?)
    }

    fn as_draft(&self, index: usize) -> Option<&Draft> {
        match &*self.entries[index] {
            Entry::Draft(draft) => Some(draft),
            Entry::Row(_) => None,
        }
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
        match &*self.entries[self.row_index(row)?] {
            Entry::Row(edit) => Some(edit),
            Entry::Draft(_) => None,
        }
    }

    /// Stages `value` for `column` of `row`. A value equal to the row's own
    /// takes the edit back. Returns `false` when `row` has no key.
    pub fn set(&mut self, row: &[Cell], column: usize, value: Value) -> bool {
        let Some(edit) = self.row_entry(row) else {
            return false;
        };
        match edit
            .after
            .binary_search_by_key(&column, |(staged, _)| *staged)
        {
            Ok(index) if same(&edit.before[column], &value) => {
                edit.after.remove(index);
            }
            Ok(index) => edit.after[index].1 = value,
            Err(_) if same(&row[column], &value) => {}
            Err(index) => {
                edit.before[column] = row[column].clone();
                edit.after.insert(index, (column, value));
            }
        }
        self.drop_idle();
        true
    }

    /// Takes back the staged value of `column` in `row`.
    pub fn revert(&mut self, row: &[Cell], column: usize) {
        if let Some(index) = self.row_index(row)
            && let Entry::Row(edit) = Arc::make_mut(&mut self.entries[index])
        {
            edit.after.retain(|(staged, _)| *staged != column);
        }
        self.drop_idle();
    }

    /// Marks `row` for delete (`deleted`), or takes the mark back. Returns
    /// `false` when `row` has no key.
    pub fn set_deleted(&mut self, row: &[Cell], deleted: bool) -> bool {
        let Some(edit) = self.row_entry(row) else {
            return false;
        };
        edit.deleted = deleted;
        self.drop_idle();
        true
    }

    /// Adds a new row above the table's rows, with every column left to its
    /// default.
    pub fn add_draft(&mut self) -> DraftId {
        self.add_draft_at(Place::Top)
    }

    /// [`add_draft`](Self::add_draft) at `place`.
    pub fn add_draft_at(&mut self, place: Place) -> DraftId {
        let id = DraftId(self.next_draft);
        self.next_draft += 1;
        self.push(Entry::Draft(Draft {
            id,
            place,
            values: vec![None; self.columns.len()],
        }));
        id
    }

    /// Drops new rows.
    pub fn remove_drafts(&mut self, ids: &HashSet<DraftId>) {
        self.keep(|entry| !matches!(entry, Entry::Draft(draft) if ids.contains(&draft.id)));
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
            self.reindex();
        }
        self.drop_idle();
    }

    /// Runs one user action that changes the edits, as one step of undo
    /// named `label` (`delete row`). An action that changes nothing is no
    /// step.
    pub fn step<R>(&mut self, label: impl Into<String>, act: impl FnOnce(&mut Self) -> R) -> R {
        let before = self.entries.clone();
        self.stepping = true;
        let result = act(self);
        self.stepping = false;
        self.drop_idle();
        if self.entries != before {
            self.history.record(label, before);
        }
        result
    }

    /// Takes back the last step. Returns `false` when there is none.
    pub fn undo_step(&mut self) -> bool {
        let crossed = self.history.undo(&mut self.entries);
        self.reindex();
        crossed
    }

    /// Does the last step taken back again. Returns `false` when there is
    /// none.
    pub fn redo_step(&mut self) -> bool {
        let crossed = self.history.redo(&mut self.entries);
        self.reindex();
        crossed
    }

    /// The steps that undo and redo can take.
    pub fn history(&self) -> &History<Vec<Arc<Entry>>> {
        &self.history
    }

    /// Drops the entries `ran` once their changes are applied. What the user
    /// changed in such a row since then stays pending, on the row as the table
    /// has it now. Returns how many rows lose such a change: a new row, whose
    /// key the database may have chosen, and a deleted one. The steps go too:
    /// undo must not bring back a change that the table already has.
    pub fn applied(&mut self, ran: &[Arc<Entry>]) -> usize {
        if ran.is_empty() {
            return 0;
        }
        self.history.clear();
        let ran: HashMap<Target, &Entry> =
            ran.iter().map(|entry| (entry.target(), &**entry)).collect();
        let (mut left, mut lost) = (Vec::new(), 0);
        for entry in &self.entries {
            match (&**entry, ran.get(&entry.target())) {
                (_, None) => left.push(entry.clone()),
                (Entry::Row(now), Some(Entry::Row(ran))) if !ran.deleted => {
                    let rest = Entry::Row(self.since(now, ran));
                    if !rest.is_idle() {
                        left.push(Arc::new(rest));
                    }
                }
                (Entry::Row(now), _) => lost += usize::from(!now.deleted),
                (now, Some(ran)) => lost += usize::from(now != *ran),
            }
        }
        self.entries = left;
        self.reindex();
        lost
    }

    /// What `now` changes in the row once `ran` is in the table.
    fn since(&self, now: &RowEdit, ran: &RowEdit) -> RowEdit {
        let mut before = now.before.clone();
        for (column, value) in &ran.after {
            before[*column] = match value {
                Value::Null => Cell::Null,
                Value::Text(text) => Cell::Text(text.clone()),
                Value::Bytes(bytes) => Cell::Bytes {
                    len: bytes.len() as u64,
                    preview: bytes.clone(),
                },
            };
        }
        let after = now.after.iter();
        let after = after.filter(|(column, value)| !same(&before[*column], value));
        RowEdit {
            key: self.key(&before).unwrap_or_else(|| now.key.clone()),
            after: after.cloned().collect(),
            before,
            deleted: now.deleted,
        }
    }

    pub fn clear(&mut self) {
        self.keep(|_| false);
    }

    /// The change of each entry with its target, in the order to apply them:
    /// as the user made them, but a new row that takes the key of a row
    /// marked for delete goes after that delete.
    pub fn changes(&self) -> Vec<(Target, RowChange)> {
        let deletes = self.deletes() > 0;
        let turn = |(index, entry): &(usize, &Arc<Entry>)| {
            let freed = match &***entry {
                Entry::Draft(draft) if deletes => self.freed(&draft.values),
                _ => None,
            };
            match freed.filter(|freed| freed > index) {
                Some(freed) => (freed, 1, *index),
                None => (*index, 0, *index),
            }
        };
        let mut entries: Vec<_> = self.entries.iter().enumerate().collect();
        entries.sort_by_cached_key(turn);
        entries
            .into_iter()
            .map(|(_, entry)| (entry.target(), self.change(entry)))
            .collect()
    }

    /// The entry that deletes the row whose key is among `values`.
    fn freed(&self, values: &[Option<Value>]) -> Option<usize> {
        self.deleted(&self.key_of(values)?)
    }

    /// The primary key that a new row with `values` takes, when each part of
    /// it is a text.
    pub fn key_of(&self, values: &[Option<Value>]) -> Option<RowKey> {
        let columns = self
            .key
            .iter()
            .map(|&index| match values.get(index)? {
                Some(Value::Text(text)) => Some((self.columns[index].clone(), text.clone())),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        RowKey::new(columns)
    }

    /// Whether the row with the key `key` is marked for delete.
    pub fn is_deleted(&self, key: &RowKey) -> bool {
        self.deleted(key).is_some()
    }

    fn deleted(&self, key: &RowKey) -> Option<usize> {
        let index = self.position(&Target::Row(key.clone()))?;
        matches!(&*self.entries[index], Entry::Row(edit) if edit.deleted).then_some(index)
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
        if self.entries.is_empty() {
            return None;
        }
        let key = self.key.iter().map(|&index| match row.get(index) {
            Some(Cell::Text(text)) => Some(text.as_str()),
            _ => None,
        });
        self.index.rows(key)?.iter().copied().find(
            |&index| matches!(&*self.entries[index], Entry::Row(edit) if self.has_key(row, &edit.key)),
        )
    }

    /// The entry of `row`, made when it has none.
    fn row_entry(&mut self, row: &[Cell]) -> Option<&mut RowEdit> {
        let index = match self.row_index(row) {
            Some(index) => index,
            None => {
                let key = self.key(row)?;
                self.push(Entry::Row(RowEdit {
                    key,
                    before: row.to_vec(),
                    after: Vec::new(),
                    deleted: false,
                }));
                self.entries.len() - 1
            }
        };
        match Arc::make_mut(&mut self.entries[index]) {
            Entry::Row(edit) => Some(edit),
            Entry::Draft(_) => None,
        }
    }

    fn position(&self, target: &Target) -> Option<usize> {
        match target {
            Target::Draft(id) => self.index.draft(*id),
            Target::Row(key) => {
                let texts = key.columns().iter().map(|(_, text)| Some(text.as_str()));
                self.index.rows(texts)?.iter().copied().find(
                    |&index| matches!(&*self.entries[index], Entry::Row(edit) if edit.key == *key),
                )
            }
        }
    }

    fn push(&mut self, entry: Entry) {
        self.index.push(self.entries.len(), &entry);
        self.entries.push(Arc::new(entry));
    }

    /// Drops rows that no longer change anything, at the end of a step.
    fn drop_idle(&mut self) {
        if !self.stepping {
            self.keep(|entry| !entry.is_idle());
        }
    }

    fn keep(&mut self, keeps: impl Fn(&Entry) -> bool) {
        let before = self.entries.len();
        self.entries.retain(|entry| keeps(entry));
        if self.entries.len() != before {
            self.reindex();
        }
    }

    fn reindex(&mut self) {
        self.index = Index::default();
        for (at, entry) in self.entries.iter().enumerate() {
            self.index.push(at, entry);
        }
    }
}

/// Whether writing `value` leaves `cell` as it is.
fn same(cell: &Cell, value: &Value) -> bool {
    match (cell, value) {
        (Cell::Null, Value::Null) => true,
        (Cell::Text(text), Value::Text(new)) => text == new,
        (Cell::Bytes { len, preview }, Value::Bytes(new)) => {
            *len == new.len() as u64 && preview == new
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests;
