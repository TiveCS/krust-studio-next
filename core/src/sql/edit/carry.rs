//! Brings pending edits onto the table after its structure changed.

use std::sync::Arc;

use super::{Draft, Edits, Entry, Index, RowEdit, Target};
use crate::{
    history::History,
    model::{Cell, RowKey, Value},
};

/// What became of a column: its old name with the new one, or with `None`
/// when it was deleted. A column that kept its name is not listed.
pub type Moved = (String, Option<String>);

/// A table after its structure changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shape {
    /// In the order a row holds its cells.
    pub columns: Vec<String>,
    /// Empty when the table has no primary key.
    pub primary_key: Vec<String>,
    pub moved: Vec<Moved>,
}

/// The edits that a [`Shape`] has no place for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lost {
    /// The changes that lose something, as Review & apply counts them.
    pub changes: Vec<Target>,
    /// The columns that are gone and that they have values for, by their old
    /// names.
    pub columns: Vec<String>,
    /// The key that named their rows is gone.
    pub key: bool,
}

/// Where the parts of the edits go.
#[derive(Clone, Debug)]
pub struct Carry {
    /// The new position of each old column.
    columns: Vec<Option<usize>>,
    len: usize,
    /// For each column of the new key, its name and its place in the old one.
    /// `None` when the two do not name the same rows.
    key: Option<Vec<(String, usize)>>,
}

impl Shape {
    /// What the column `name` is called now, if the table still has it.
    pub fn now<'a>(&'a self, name: &'a str) -> Option<&'a str> {
        let now = self.renamed(name)?;
        self.columns
            .iter()
            .any(|column| column == now)
            .then_some(now)
    }

    fn renamed<'a>(&'a self, name: &'a str) -> Option<&'a str> {
        match self.moved.iter().find(|(was, _)| was == name) {
            Some((_, now)) => now.as_deref(),
            // Another column took the name.
            None if self
                .moved
                .iter()
                .any(|(_, now)| now.as_deref() == Some(name)) =>
            {
                None
            }
            None => Some(name),
        }
    }

    fn position(&self, name: &str) -> Option<usize> {
        let now = self.now(name)?;
        self.columns.iter().position(|column| column == now)
    }
}

impl Carry {
    fn new(edits: &Edits, to: &Shape) -> Self {
        let columns = edits.columns.iter().map(|name| to.position(name));
        let columns: Vec<Option<usize>> = columns.collect();
        let place = |name: &String| {
            let now = to.columns.iter().position(|column| column == name)?;
            let old = edits
                .key
                .iter()
                .position(|&key| columns[key] == Some(now))?;
            Some((name.clone(), old))
        };
        let key: Option<Vec<_>> = to.primary_key.iter().map(place).collect();
        Self {
            key: key.filter(|key| key.len() == edits.key.len()),
            len: to.columns.len(),
            columns,
        }
    }

    /// The new position of a column; `None` when it is gone.
    pub fn column(&self, column: usize) -> Option<usize> {
        self.columns.get(column).copied().flatten()
    }

    fn key(&self, key: &RowKey) -> Option<RowKey> {
        let places = self.key.as_ref()?.iter();
        let values =
            places.map(|(name, old)| Some((name.clone(), key.columns().get(*old)?.1.clone())));
        RowKey::new(values.collect::<Option<Vec<_>>>()?)
    }

    /// The same row in the new table.
    pub fn target(&self, target: &Target) -> Option<Target> {
        match target {
            Target::Row(key) => self.key(key).map(Target::Row),
            Target::Draft(id) => Some(Target::Draft(*id)),
        }
    }

    /// The cells of a row in the new order. A new column has none yet.
    pub fn cells(&self, cells: &[Cell]) -> Vec<Cell> {
        let mut out = vec![Cell::Null; self.len];
        for (column, cell) in cells.iter().enumerate() {
            if let Some(now) = self.column(column) {
                out[now] = cell.clone();
            }
        }
        out
    }

    /// `entry` in the new table, if anything of it is left, and the old
    /// columns that it changed and that are gone. `None` when its row cannot
    /// be named any more.
    fn entry(&self, entry: &Entry) -> Option<(Option<Entry>, Vec<usize>)> {
        let mut gone = Vec::new();
        let mut place = |(column, value): (usize, Value)| match self.column(column) {
            Some(now) => Some((now, value)),
            None => {
                gone.push(column);
                None
            }
        };
        let entry = match entry {
            Entry::Row(edit) => {
                let key = self.key(&edit.key)?;
                let mut after: Vec<_> = edit.after.iter().cloned().filter_map(place).collect();
                after.sort_by_key(|(column, _)| *column);
                Entry::Row(RowEdit {
                    key,
                    before: self.cells(&edit.before),
                    after,
                    deleted: edit.deleted,
                })
            }
            Entry::Draft(draft) => {
                let mut values = vec![None; self.len];
                let set = draft.values.iter().cloned().enumerate();
                let set = set.filter_map(|(column, value)| Some((column, value?)));
                for (now, value) in set.filter_map(&mut place) {
                    values[now] = Some(value);
                }
                Entry::Draft(Draft { values, ..*draft })
            }
        };
        Some(((!entry.is_idle()).then_some(entry), gone))
    }
}

impl Edits {
    /// Whether a row means the same in the table as `to` has it.
    pub fn fits(&self, to: &Shape) -> bool {
        to.moved.is_empty()
            && self.columns == to.columns
            && self.key.len() == to.primary_key.len()
            && self
                .key
                .iter()
                .zip(&to.primary_key)
                .all(|(&at, key)| self.columns[at] == *key)
    }

    /// The edits in the table as `to` has it, matched by column name and by
    /// primary key, and what it has no place for. `None` when it has no
    /// primary key: it is read-only then. The steps of undo stay behind.
    pub fn carry(&self, to: &Shape) -> (Option<(Self, Carry)>, Lost) {
        let carry = Carry::new(self, to);
        let next = Self::new(to.columns.clone(), &to.primary_key);
        let (mut entries, mut lost) = (Vec::new(), Lost::default());
        let mut gone: Vec<usize> = Vec::new();
        for entry in &self.entries {
            let carried = next.as_ref().and_then(|_| carry.entry(entry));
            lost.key |= carried.is_none();
            let (kept, missing) = carried.unwrap_or_default();
            if kept.is_none() || !missing.is_empty() {
                lost.changes.push(entry.target());
            }
            gone.extend(missing);
            entries.extend(kept.map(Arc::new));
        }
        gone.sort_unstable();
        gone.dedup();
        lost.columns = gone.iter().map(|&at| self.columns[at].clone()).collect();
        let next = next.map(|next| {
            let mut next = Self {
                entries,
                next_draft: self.next_draft,
                index: Index::default(),
                history: History::default(),
                ..next
            };
            next.reindex();
            (next, carry)
        });
        (next, lost)
    }
}
