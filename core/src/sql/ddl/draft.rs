//! The Structure tab's drafts: pending changes to one table over the
//! structure read last. Each [`Card`] is one card in Review SQL with its own
//! Undo, and [`Draft::changes`] lists their [`SchemaChange`]s in the order
//! they run. See "P11: table management" in `docs/plan.md`.
//!
//! A column the table has is keyed by the name it was read with, so an edit
//! follows it through a rename; a new column is keyed by its card. A drafted
//! index, key or move names its columns by key too, so a rename carries into
//! it, and the names it runs with are read when [`Draft::changes`] runs.

use super::{ColumnDef, SchemaChange, temporary_key_name, term::close};
use crate::sql::{
    Dialect, ForeignKey, ForeignKeyColumn, IndexInfo, KeyOptions, ReferentialAction, TableDetails,
    TableRef,
    edit::{Moved, Shape},
};

/// Names one card, for Undo.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CardId(u32);

impl CardId {
    /// The one card of a new table: its `CREATE TABLE`, which holds every
    /// column.
    pub const CREATE_TABLE: Self = Self(0);
}

/// A column of the draft.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ColumnKey {
    /// A column the table has, by the name it was read with.
    Read(String),
    /// A new column, by its Add column card.
    New(CardId),
}

/// A foreign key of the draft.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum KeyRef {
    /// A key the table has, by its constraint name.
    Read(String),
    /// A key the draft adds or changes, by its card.
    New(CardId),
}

/// A foreign key as the draft writes it. Our columns are draft columns, by
/// key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewForeignKey {
    pub name: String,
    /// Each column of ours with the column of theirs it points at, in key
    /// order.
    pub columns: Vec<(ColumnKey, String)>,
    pub referenced_table: TableRef,
    pub on_delete: ReferentialAction,
    pub on_update: ReferentialAction,
    /// As the key was read. Its columns go by the names they were read with.
    pub options: KeyOptions,
}

impl From<&ForeignKey> for NewForeignKey {
    /// A key the table has, over the columns it was read with.
    fn from(read: &ForeignKey) -> Self {
        Self {
            name: read.name.clone(),
            columns: read
                .columns
                .iter()
                .map(|pair| {
                    let ours = ColumnKey::Read(pair.column.clone());
                    (ours, pair.referenced_column.clone())
                })
                .collect(),
            referenced_table: read.referenced_table.clone(),
            on_delete: read.on_delete,
            on_update: read.on_update,
            options: read.options.clone(),
        }
    }
}

/// A pending change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pending {
    AddColumn(ColumnDef),
    /// `from` is the column as read; there is at most one per column.
    AlterColumn {
        from: ColumnDef,
        to: ColumnDef,
    },
    DropColumn(ColumnDef),
    /// Puts `column` right after `after`, or first. MariaDB only.
    MoveColumn {
        column: ColumnKey,
        after: Option<ColumnKey>,
    },
    AddIndex {
        name: String,
        columns: Vec<ColumnKey>,
        unique: bool,
    },
    DropIndex(IndexInfo),
    AddForeignKey(NewForeignKey),
    /// `from` is the key as read; there is at most one per key.
    ChangeForeignKey {
        from: ForeignKey,
        to: NewForeignKey,
        /// Names the delete when it has to run as a change of its own
        /// ([`Draft::runs_apart`]). The card's own id then names the add.
        delete: CardId,
    },
    DropForeignKey(ForeignKey),
}

impl Pending {
    /// The order changes run in: keys and indexes go before the columns
    /// they name, and come back after them.
    fn rank(&self) -> u8 {
        match self {
            Self::DropForeignKey(_) => 0,
            Self::DropIndex(_) => 1,
            Self::DropColumn(_) => 2,
            Self::AlterColumn { .. } => 3,
            Self::AddColumn(_) => 4,
            Self::MoveColumn { .. } => 5,
            Self::AddIndex { .. } => 6,
            Self::AddForeignKey(_) | Self::ChangeForeignKey { .. } => 7,
        }
    }

    /// The draft columns the change names by key.
    fn keys(&self) -> Vec<&ColumnKey> {
        match self {
            Self::MoveColumn { column, after } => std::iter::once(column).chain(after).collect(),
            Self::AddIndex { columns, .. } => columns.iter().collect(),
            Self::AddForeignKey(key) | Self::ChangeForeignKey { to: key, .. } => {
                key.columns.iter().map(|(ours, _)| ours).collect()
            }
            _ => Vec::new(),
        }
    }

    fn keys_mut(&mut self) -> Vec<&mut ColumnKey> {
        match self {
            Self::MoveColumn { column, after } => {
                std::iter::once(column).chain(after.as_mut()).collect()
            }
            Self::AddIndex { columns, .. } => columns.iter_mut().collect(),
            Self::AddForeignKey(key) | Self::ChangeForeignKey { to: key, .. } => {
                key.columns.iter_mut().map(|(ours, _)| ours).collect()
            }
            _ => Vec::new(),
        }
    }

    /// Takes in that columns of `table`, the draft's own, have other names
    /// now, each `was` with its `now`: the server renamed them in the key and
    /// the index that this change was read with, too.
    fn follow_renames(&mut self, renames: &[(ColumnKey, ColumnKey)], table: Option<&TableRef>) {
        let points_home = |key: &NewForeignKey| table == Some(&key.referenced_table);
        let names: Vec<&mut String> = match self {
            Self::ChangeForeignKey { from, to, .. } => {
                let own = points_home(to);
                names_in(from, table)
                    .into_iter()
                    .chain(names_as_read(to, own))
                    .collect()
            }
            Self::AddForeignKey(key) => {
                let own = points_home(key);
                names_as_read(key, own)
            }
            Self::DropIndex(index) => index.columns.iter_mut().collect(),
            _ => Vec::new(),
        };
        for name in names {
            let now = renames.iter().find_map(|(was, now)| match (was, now) {
                (ColumnKey::Read(was), ColumnKey::Read(now)) if was == name => Some(now),
                _ => None,
            });
            if let Some(now) = now {
                name.clone_from(now);
            }
        }
    }
}

/// The names of columns of `table` that `key` holds: our columns, and the ones
/// they point at when the key points at its own table.
fn names_in<'a>(key: &'a mut ForeignKey, table: Option<&TableRef>) -> Vec<&'a mut String> {
    let own = table == Some(&key.referenced_table);
    let pairs = key.columns.iter_mut().flat_map(|pair| {
        let theirs = own.then_some(&mut pair.referenced_column);
        std::iter::once(&mut pair.column).chain(theirs)
    });
    pairs.chain(&mut key.options.delete_columns).collect()
}

/// The names that `key` holds as they were read. With `own`, the key points at
/// its own table.
fn names_as_read(key: &mut NewForeignKey, own: bool) -> Vec<&mut String> {
    let theirs = key.columns.iter_mut().map(|(_, theirs)| theirs);
    let theirs = theirs.filter(|_| own);
    theirs.chain(&mut key.options.delete_columns).collect()
}

/// Whether `index` can serve `key`: the key's columns come first in it, in
/// order.
fn serves(index: &IndexInfo, key: &ForeignKey) -> bool {
    index.columns.len() >= key.columns.len()
        && index
            .columns
            .iter()
            .zip(&key.columns)
            .all(|(name, pair)| *name == pair.column)
}

/// Whether `index` has the name of `key` and cannot serve it.
fn in_the_way(index: &IndexInfo, key: &ForeignKey) -> bool {
    same_name(&index.name, &key.name) && !serves(index, key)
}

/// Whether two names clash: MariaDB compares the names of columns, indexes
/// and constraints without their case.
pub(super) fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub id: CardId,
    pub pending: Pending,
}

/// How a column differs from the table as read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnState {
    Unchanged,
    /// Edited or moved.
    Changed,
    New,
    Deleted,
}

/// A column as the Columns list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftColumn {
    pub key: ColumnKey,
    /// The column as it will be, or as read when it is deleted.
    pub column: ColumnDef,
    /// The column as read; `None` for a new one.
    pub read: Option<ColumnDef>,
    pub state: ColumnState,
}

/// The pending changes to one table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    /// `None` while the table does not exist yet.
    table: Option<TableRef>,
    /// The columns as read, in table order. Empty for a new table.
    read: Vec<ColumnDef>,
    indexes: Vec<IndexInfo>,
    foreign_keys: Vec<ForeignKey>,
    /// `Some` while the table does not exist yet: its primary key.
    new_table: Option<Vec<ColumnKey>>,
    cards: Vec<Card>,
    /// The id of the next card. `0` is [`CardId::CREATE_TABLE`].
    next: u32,
}

impl Draft {
    /// No changes yet to `table`, which `details` describes.
    pub fn of(table: &TableRef, details: &TableDetails) -> Self {
        Self {
            table: Some(table.clone()),
            read: details.columns.iter().map(ColumnDef::from).collect(),
            indexes: details.indexes.clone(),
            foreign_keys: details.foreign_keys.clone(),
            new_table: None,
            cards: Vec::new(),
            next: 1,
        }
    }

    /// A table that does not exist yet, with `first` as its only column and
    /// its primary key.
    pub fn new_table(first: ColumnDef) -> Self {
        let mut draft = Self {
            new_table: Some(Vec::new()),
            next: 1,
            ..Self::default()
        };
        let key = draft.add_column(first);
        draft.new_table = Some(vec![key]);
        draft
    }

    /// Becomes the draft of another step, as undo and redo do. Card ids stay
    /// unique: one that went away never names another card later.
    pub fn become_step(&mut self, change: impl FnOnce(&mut Self) -> bool) -> bool {
        let next = self.next;
        let changed = change(self);
        self.next = self.next.max(next);
        changed
    }

    /// Whether the table does not exist yet.
    pub fn is_new_table(&self) -> bool {
        self.new_table.is_some()
    }

    pub fn cards(&self) -> &[Card] {
        &self.cards
    }

    /// The number of cards in Review SQL. A new table is one card with its
    /// columns, plus its indexes and keys.
    pub fn len(&self) -> usize {
        match self.new_table {
            Some(_) => 1 + self.cards.iter().filter(|card| !is_column(card)).count(),
            None => {
                let apart = self.cards.iter().filter(|card| self.runs_apart(card));
                self.cards.len() + apart.count()
            }
        }
    }

    /// Whether nothing waits for Review SQL. A new table always waits.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The indexes and foreign keys as read.
    pub fn indexes(&self) -> &[IndexInfo] {
        &self.indexes
    }

    pub fn foreign_keys(&self) -> &[ForeignKey] {
        &self.foreign_keys
    }

    /// The columns as the list shows them: the table's in their order, then
    /// the new ones, each moved where a move puts it. A deleted column stays
    /// in place.
    pub fn columns(&self) -> Vec<DraftColumn> {
        let mut columns: Vec<DraftColumn> = self
            .read
            .iter()
            .map(|read| {
                let key = ColumnKey::Read(read.name.clone());
                let (column, state) = if self.dropped(&read.name).is_some() {
                    (read.clone(), ColumnState::Deleted)
                } else if let Some(to) = self.altered(&read.name) {
                    (to.clone(), ColumnState::Changed)
                } else if self.move_of(&key).is_some() {
                    (read.clone(), ColumnState::Changed)
                } else {
                    (read.clone(), ColumnState::Unchanged)
                };
                DraftColumn {
                    key,
                    column,
                    read: Some(read.clone()),
                    state,
                }
            })
            .collect();
        columns.extend(self.cards.iter().filter_map(|card| match &card.pending {
            Pending::AddColumn(column) => Some(DraftColumn {
                key: ColumnKey::New(card.id),
                column: column.clone(),
                read: None,
                state: ColumnState::New,
            }),
            _ => None,
        }));
        for card in &self.cards {
            let Pending::MoveColumn { column, after } = &card.pending else {
                continue;
            };
            let Some(from) = columns.iter().position(|c| &c.key == column) else {
                continue;
            };
            let moved = columns.remove(from);
            let to = match after {
                None => 0,
                Some(after) => columns
                    .iter()
                    .position(|c| &c.key == after)
                    .map_or(columns.len(), |index| index + 1),
            };
            columns.insert(to, moved);
        }
        columns
    }

    /// The column `key` as it will be.
    pub fn column(&self, key: &ColumnKey) -> Option<ColumnDef> {
        match key {
            ColumnKey::Read(name) => self
                .altered(name)
                .or_else(|| self.read.iter().find(|read| &read.name == name))
                .cloned(),
            ColumnKey::New(id) => match &self.card(*id)?.pending {
                Pending::AddColumn(column) => Some(column.clone()),
                _ => None,
            },
        }
    }

    /// Adds a column at the end and returns its key.
    pub fn add_column(&mut self, column: ColumnDef) -> ColumnKey {
        ColumnKey::New(self.push(Pending::AddColumn(column)))
    }

    /// Changes column `key` with `edit`. An edit that brings a column back
    /// to how it was read drops its card. A deleted column does not change.
    pub fn edit_column(&mut self, key: &ColumnKey, edit: impl FnOnce(&mut ColumnDef)) {
        match key {
            ColumnKey::New(id) => {
                if let Some(Card {
                    pending: Pending::AddColumn(column),
                    ..
                }) = self.card_mut(*id)
                {
                    edit(column);
                }
            }
            ColumnKey::Read(name) => {
                if self.dropped(name).is_some() {
                    return;
                }
                let Some(read) = self.read.iter().find(|read| &read.name == name).cloned() else {
                    return;
                };
                let mut to = self.altered(name).cloned().unwrap_or_else(|| read.clone());
                edit(&mut to);
                to.check = check_after(&read, &to);
                let index = self.cards.iter().position(
                    |card| matches!(&card.pending, Pending::AlterColumn { from, .. } if &from.name == name),
                );
                match (index, to == read) {
                    (Some(index), true) => {
                        self.cards.remove(index);
                    }
                    (Some(index), false) => {
                        self.cards[index].pending = Pending::AlterColumn { from: read, to };
                    }
                    (None, true) => {}
                    (None, false) => {
                        self.push(Pending::AlterColumn { from: read, to });
                    }
                }
            }
        }
    }

    /// Deletes column `key`: a column the table has gets a Delete card in
    /// place of its edits and move, and a new one goes. The moves, indexes
    /// and keys that name it go too. A changed key that names it is as read
    /// again, or deleted when the column is in it as read, too.
    pub fn delete_column(&mut self, key: &ColumnKey) {
        for card in &mut self.cards {
            if let Pending::ChangeForeignKey { from, to, .. } = &card.pending
                && to.columns.iter().any(|(ours, _)| ours == key)
                && from
                    .columns
                    .iter()
                    .any(|pair| matches!(key, ColumnKey::Read(name) if *name == pair.column))
            {
                card.pending = Pending::DropForeignKey(from.clone());
            }
        }
        self.cards.retain(|card| match &card.pending {
            Pending::AlterColumn { from, .. } => {
                !matches!(key, ColumnKey::Read(name) if &from.name == name)
            }
            pending => !pending.keys().contains(&key),
        });
        if let Some(primary_key) = &mut self.new_table {
            primary_key.retain(|column| column != key);
        }
        match key {
            ColumnKey::New(id) => self.cards.retain(|card| card.id != *id),
            ColumnKey::Read(name) => {
                if self.dropped(name).is_some() {
                    return;
                }
                if let Some(read) = self.read.iter().find(|read| &read.name == name).cloned() {
                    self.push(Pending::DropColumn(read));
                }
            }
        }
    }

    /// Takes back the delete of column `name`.
    pub fn restore_column(&mut self, name: &str) {
        self.cards.retain(
            |card| !matches!(&card.pending, Pending::DropColumn(column) if column.name == name),
        );
    }

    /// Puts column `key` right after `after`, or first.
    pub fn move_column(&mut self, key: &ColumnKey, after: Option<ColumnKey>) {
        if after.as_ref() == Some(key) {
            return;
        }
        self.cards.retain(
            |card| !matches!(&card.pending, Pending::MoveColumn { column, .. } if column == key),
        );
        self.push(Pending::MoveColumn {
            column: key.clone(),
            after,
        });
    }

    /// Whether column `key` is in a new table's primary key.
    pub fn in_primary_key(&self, key: &ColumnKey) -> bool {
        self.new_table
            .as_ref()
            .is_some_and(|primary_key| primary_key.contains(key))
    }

    /// Adds column `key` of a new table to its primary key, or takes it out.
    pub fn toggle_primary_key(&mut self, key: &ColumnKey) {
        if let Some(primary_key) = &mut self.new_table {
            match primary_key.iter().position(|column| column == key) {
                Some(index) => {
                    primary_key.remove(index);
                }
                None => primary_key.push(key.clone()),
            }
        }
    }

    pub fn add_index(&mut self, name: String, columns: Vec<ColumnKey>, unique: bool) -> CardId {
        self.push(Pending::AddIndex {
            name,
            columns,
            unique,
        })
    }

    /// Names the index that card `id` adds.
    pub fn rename_index(&mut self, id: CardId, to: String) {
        if let Some(Card {
            pending: Pending::AddIndex { name, .. },
            ..
        }) = self.card_mut(id)
        {
            *name = to;
        }
    }

    /// Deletes index `name`: one the table has gets a card, a new one goes.
    pub fn drop_index(&mut self, name: &str) {
        let added = self.cards.iter().position(
            |card| matches!(&card.pending, Pending::AddIndex { name: added, .. } if added == name),
        );
        if let Some(index) = added {
            self.cards.remove(index);
        } else if self.dropped_index(name).is_none()
            && let Some(read) = self
                .indexes
                .iter()
                .find(|index| index.name == name)
                .cloned()
        {
            self.push(Pending::DropIndex(read));
        }
    }

    pub fn add_foreign_key(&mut self, key: NewForeignKey) -> CardId {
        self.push(Pending::AddForeignKey(key))
    }

    /// Key `key` as it will be; `None` once it is deleted, or changed and so
    /// named by its card.
    pub fn foreign_key(&self, key: &KeyRef) -> Option<NewForeignKey> {
        match key {
            KeyRef::Read(name) if self.dropped_key(name).is_some() => None,
            KeyRef::Read(name) if self.changed_key(name).is_some() => None,
            KeyRef::Read(name) => Some(self.read_key(name)?.into()),
            KeyRef::New(id) => match &self.card(*id)?.pending {
                Pending::AddForeignKey(key) | Pending::ChangeForeignKey { to: key, .. } => {
                    Some(key.clone())
                }
                _ => None,
            },
        }
    }

    /// The keys that column `column` is in, as they will be: the table's,
    /// then the ones the draft changes or adds.
    pub fn keys_on(&self, column: &ColumnKey) -> Vec<(KeyRef, NewForeignKey)> {
        let read = self
            .foreign_keys
            .iter()
            .map(|key| KeyRef::Read(key.name.clone()));
        let added = self.cards.iter().map(|card| KeyRef::New(card.id));
        read.chain(added)
            .filter_map(|at| {
                let key = self.foreign_key(&at)?;
                let named = key.columns.iter().any(|(ours, _)| ours == column);
                named.then_some((at, key))
            })
            .collect()
    }

    /// Changes key `key` with `edit`, and returns what names it from now
    /// on. A key the table has gets a Change card, and an edit that brings
    /// it back to how it was read drops the card.
    pub fn edit_foreign_key(
        &mut self,
        key: &KeyRef,
        edit: impl FnOnce(&mut NewForeignKey),
    ) -> KeyRef {
        let Some(was) = self.foreign_key(key) else {
            return key.clone();
        };
        let mut now = was.clone();
        edit(&mut now);
        if now == was {
            return key.clone();
        }
        match key {
            KeyRef::Read(name) => {
                let Some(from) = self.read_key(name).cloned() else {
                    return key.clone();
                };
                let delete = self.new_id();
                KeyRef::New(self.push(Pending::ChangeForeignKey {
                    from,
                    to: now,
                    delete,
                }))
            }
            KeyRef::New(id) => {
                match self.card_mut(*id).map(|card| &mut card.pending) {
                    Some(Pending::ChangeForeignKey { from, .. })
                        if NewForeignKey::from(&*from) == now =>
                    {
                        let name = from.name.clone();
                        self.cards.retain(|card| card.id != *id);
                        return KeyRef::Read(name);
                    }
                    Some(
                        Pending::AddForeignKey(key) | Pending::ChangeForeignKey { to: key, .. },
                    ) => *key = now,
                    _ => {}
                }
                key.clone()
            }
        }
    }

    /// Deletes key `key`: one the table has gets a card, a changed one gets
    /// it in place of its change, and an added one goes.
    pub fn remove_foreign_key(&mut self, key: &KeyRef) {
        let read = match key {
            KeyRef::Read(name) if self.foreign_key(key).is_some() => self.read_key(name).cloned(),
            KeyRef::Read(_) => None,
            KeyRef::New(id) => {
                let read = self.key_as_read(*id).cloned();
                self.cards.retain(|card| card.id != *id);
                read
            }
        };
        if let Some(read) = read {
            self.push(Pending::DropForeignKey(read));
        }
    }

    /// The key as read that card `id` changes; `None` for a new key.
    pub fn key_as_read(&self, id: CardId) -> Option<&ForeignKey> {
        match &self.card(id)?.pending {
            Pending::ChangeForeignKey { from, .. } => Some(from),
            _ => None,
        }
    }

    fn read_key(&self, name: &str) -> Option<&ForeignKey> {
        self.foreign_keys.iter().find(|key| key.name == name)
    }

    /// The indexes the draft adds, each with its columns' names as they
    /// will be.
    pub fn added_indexes(&self) -> Vec<(CardId, IndexInfo)> {
        self.cards
            .iter()
            .filter_map(|card| match &card.pending {
                Pending::AddIndex {
                    name,
                    columns,
                    unique,
                } => Some((
                    card.id,
                    IndexInfo {
                        name: name.clone(),
                        columns: self.names(columns)?,
                        unique: *unique,
                        primary: false,
                        constraint: false,
                    },
                )),
                _ => None,
            })
            .collect()
    }

    /// The foreign keys the draft adds or changes, each with our columns'
    /// names as they will be.
    pub fn added_keys(&self) -> Vec<(CardId, ForeignKey)> {
        self.cards
            .iter()
            .filter_map(|card| match &card.pending {
                Pending::AddForeignKey(key) | Pending::ChangeForeignKey { to: key, .. } => {
                    Some((card.id, self.named_key(key)?))
                }
                _ => None,
            })
            .collect()
    }

    /// The key that card `id` adds or changes, over the columns by the names
    /// they have now, before any change ran. `None` when one of them, or the
    /// table, does not exist yet.
    pub fn key_over_what_is_there(&self, id: CardId) -> Option<ForeignKey> {
        let key = self.foreign_key(&KeyRef::New(id))?;
        self.table.as_ref()?;
        let columns = key.columns.into_iter().map(|(ours, theirs)| match ours {
            ColumnKey::Read(column) => Some(ForeignKeyColumn {
                column,
                referenced_column: theirs,
            }),
            ColumnKey::New(_) => None,
        });
        Some(ForeignKey {
            name: key.name,
            columns: columns.collect::<Option<_>>()?,
            referenced_table: key.referenced_table,
            on_delete: key.on_delete,
            on_update: key.on_update,
            options: key.options,
        })
    }

    /// Deletes foreign key `name`, as [`Self::remove_foreign_key`] does.
    pub fn drop_foreign_key(&mut self, name: &str) {
        let added = self.cards.iter().find(|card| {
            matches!(
                &card.pending,
                Pending::AddForeignKey(key) | Pending::ChangeForeignKey { to: key, .. }
                    if key.name == name
            )
        });
        let key = match added {
            Some(card) => KeyRef::New(card.id),
            None => KeyRef::Read(name.to_owned()),
        };
        self.remove_foreign_key(&key);
    }

    /// The card that deletes index `name`.
    pub fn dropped_index(&self, name: &str) -> Option<CardId> {
        self.cards.iter().find_map(|card| match &card.pending {
            Pending::DropIndex(index) if index.name == name => Some(card.id),
            _ => None,
        })
    }

    /// The card that deletes foreign key `name`.
    pub fn dropped_key(&self, name: &str) -> Option<CardId> {
        self.cards.iter().find_map(|card| match &card.pending {
            Pending::DropForeignKey(key) if key.name == name => Some(card.id),
            _ => None,
        })
    }

    /// The card that changes foreign key `name` of the table.
    pub fn changed_key(&self, name: &str) -> Option<CardId> {
        self.cards.iter().find_map(|card| match &card.pending {
            Pending::ChangeForeignKey { from, .. } if from.name == name => Some(card.id),
            _ => None,
        })
    }

    /// Drops card `id`. On a new table, [`CardId::CREATE_TABLE`] stays. A
    /// new column takes the moves, indexes and keys that name it. The delete
    /// and the add of a changed key both take back the change.
    pub fn undo(&mut self, id: CardId) {
        let key = ColumnKey::New(id);
        if self.column(&key).is_some() {
            self.delete_column(&key);
        }
        self.cards.retain(|card| {
            card.id != id
                && !matches!(&card.pending, Pending::ChangeForeignKey { delete, .. } if *delete == id)
        });
        if let Some(primary_key) = &mut self.new_table {
            primary_key.retain(|key| key != &ColumnKey::New(id));
        }
    }

    /// Whether a server refuses `pending` while the table has key `from`:
    /// another type of a column in it, `NOT NULL` against its `SET NULL`, or
    /// a delete of a column in it or of an index that serves it. A column
    /// takes the indexes over it along, so its delete waits with theirs.
    fn waits_for_the_end_of(&self, pending: &Pending, from: &ForeignKey) -> bool {
        let ours = |name: &str| from.columns.iter().any(|pair| pair.column == name);
        let own = self.table.as_ref() == Some(&from.referenced_table);
        let theirs = |name: &str| {
            from.columns
                .iter()
                .any(|pair| pair.referenced_column == name)
        };
        let holds = |name: &str| ours(name) || own && theirs(name);
        match pending {
            Pending::AlterColumn { from: was, to: now } => {
                let sets_null = [from.on_delete, from.on_update];
                holds(&was.name) && was.data_type != now.data_type
                    || ours(&was.name)
                        && was.nullable
                        && !now.nullable
                        && sets_null.contains(&ReferentialAction::SetNull)
            }
            Pending::DropColumn(column) => {
                holds(&column.name)
                    || self.cards.iter().any(|card| {
                        matches!(&card.pending, Pending::DropIndex(index)
                            if serves(index, from) && index.columns.contains(&column.name))
                    })
            }
            Pending::DropIndex(index) => serves(index, from),
            _ => false,
        }
    }

    /// Whether the change of a foreign key on `card` has to run as a delete
    /// and an add with other changes between them. The old key must be gone
    /// before one of them can run, and the new key needs that one done: a
    /// column in both gets another type, or a delete frees a name that the
    /// draft takes again. A refused add then leaves the table without a key.
    fn runs_apart(&self, card: &Card) -> bool {
        let Pending::ChangeForeignKey { from, to, .. } = &card.pending else {
            return false;
        };
        let column_named = |name: &str| {
            let columns = self.columns();
            let mut kept = columns.iter().filter(|c| c.state != ColumnState::Deleted);
            kept.any(|column| same_name(&column.column.name, name))
        };
        let index_named = |name: &str| {
            let added = self.added_indexes();
            added.iter().any(|(_, index)| same_name(&index.name, name))
        };
        self.cards
            .iter()
            .map(|card| &card.pending)
            .filter(|pending| self.waits_for_the_end_of(pending, from))
            .any(|pending| match pending {
                Pending::AlterColumn { from: was, to: now } => {
                    let key = ColumnKey::Read(was.name.clone());
                    let own = self.table.as_ref() == Some(&to.referenced_table);
                    was.name != now.name
                        || was.data_type != now.data_type
                            && to
                                .columns
                                .iter()
                                .any(|(ours, theirs)| *ours == key || own && *theirs == was.name)
                }
                Pending::DropColumn(column) => column_named(&column.name),
                Pending::DropIndex(index) => {
                    index_named(&index.name)
                        || self
                            .named_key(to)
                            .is_some_and(|to| in_the_way(&self.renamed_index(index), &to))
                }
                _ => false,
            })
    }

    /// Column `name` of the table by its name once the draft's renames ran.
    fn renamed(&self, name: &str) -> String {
        self.name_of(&ColumnKey::Read(name.to_owned()))
            .unwrap_or_else(|| name.to_owned())
    }

    fn renamed_key(&self, read: &ForeignKey) -> ForeignKey {
        let mut key = read.clone();
        for name in names_in(&mut key, self.table.as_ref()) {
            *name = self.renamed(name);
        }
        key
    }

    fn renamed_index(&self, read: &IndexInfo) -> IndexInfo {
        let columns = read.columns.iter().map(|name| self.renamed(name));
        IndexInfo {
            columns: columns.collect(),
            ..read.clone()
        }
    }

    /// The changes in the order they run, each with its card. A new table
    /// runs one `CREATE TABLE` with every column, then its indexes and keys.
    ///
    /// A changed foreign key is one change, which the server takes or
    /// refuses as a whole, so what can only run without the old key comes
    /// after it. Only where nothing else works does it run as a delete and
    /// an add, [`Self::runs_apart`].
    pub fn changes(&self) -> Vec<(CardId, SchemaChange)> {
        let mut changes = Vec::new();
        if let Some(primary_key) = &self.new_table {
            let columns = self.columns();
            let name = |key: &ColumnKey| {
                columns
                    .iter()
                    .find(|column| &column.key == key)
                    .map(|column| column.column.name.clone())
            };
            changes.push((
                CardId::CREATE_TABLE,
                SchemaChange::CreateTable {
                    primary_key: primary_key.iter().filter_map(name).collect(),
                    columns: columns.into_iter().map(|column| column.column).collect(),
                },
            ));
        }
        let (apart, whole): (Vec<&Card>, Vec<&Card>) = self
            .cards
            .iter()
            .filter(|card| self.new_table.is_none() || !is_column(card))
            .partition(|card| self.runs_apart(card));
        // The deletes that run on their own come before everything else.
        changes.extend(apart.iter().filter_map(|card| match &card.pending {
            Pending::ChangeForeignKey { from, delete, .. } => {
                Some((*delete, SchemaChange::DropForeignKey(from.clone())))
            }
            _ => None,
        }));
        let after_a_key = |card: &Card| {
            // A move restates its column as edited, so it waits with the edit.
            let edit = |column: &ColumnKey| {
                self.cards.iter().find(|card| {
                    matches!((&card.pending, column),
                        (Pending::AlterColumn { from, .. }, ColumnKey::Read(name))
                            if from.name == *name)
                })
            };
            let waiting = match &card.pending {
                Pending::MoveColumn { column, .. } => edit(column).unwrap_or(card),
                _ => card,
            };
            whole.iter().any(|key| {
                matches!(&key.pending, Pending::ChangeForeignKey { from, .. }
                    if self.waits_for_the_end_of(&waiting.pending, from))
            })
        };
        // An added key may need what waited: another type of its column.
        let last = |card: &Card| {
            matches!(&card.pending, Pending::AddForeignKey(_))
                || apart.iter().any(|apart| apart.id == card.id)
        };
        let mut cards: Vec<&Card> = whole.iter().chain(&apart).copied().collect();
        cards.sort_by_key(|card| {
            (
                after_a_key(card) || last(card),
                card.pending.rank(),
                card.id,
            )
        });
        changes.extend(cards.into_iter().filter_map(|card| {
            let change = match &card.pending {
                Pending::AddColumn(column) => SchemaChange::AddColumn(column.clone()),
                Pending::AlterColumn { from, to } => SchemaChange::AlterColumn {
                    from: from.clone(),
                    to: to.clone(),
                    cast: None,
                },
                Pending::DropColumn(column) => SchemaChange::DropColumn {
                    name: column.name.clone(),
                },
                Pending::MoveColumn { column, after } => SchemaChange::MoveColumn {
                    column: self.column(column)?,
                    after: match after {
                        Some(after) => Some(self.column(after)?.name),
                        None => None,
                    },
                },
                Pending::AddIndex {
                    name,
                    columns,
                    unique,
                } => SchemaChange::AddIndex {
                    name: name.clone(),
                    columns: self.names(columns)?,
                    unique: *unique,
                },
                Pending::DropIndex(index) => SchemaChange::DropIndex(index.clone()),
                Pending::AddForeignKey(key) => SchemaChange::AddForeignKey(self.named_key(key)?),
                Pending::ChangeForeignKey { to, .. } if self.runs_apart(card) => {
                    SchemaChange::AddForeignKey(self.named_key(to)?)
                }
                Pending::ChangeForeignKey { from, to, .. } => {
                    let to = self.named_key(to)?;
                    let kept = self.indexes.iter();
                    let kept = kept.filter(|index| self.dropped_index(&index.name).is_none());
                    let added = self.added_indexes().into_iter().map(|(_, index)| index);
                    SchemaChange::ChangeForeignKey {
                        from: self.renamed_key(from),
                        takes_index: kept
                            .map(|index| self.renamed_index(index))
                            .chain(added)
                            .any(|index| in_the_way(&index, &to)),
                        to,
                    }
                }
                Pending::DropForeignKey(key) => SchemaChange::DropForeignKey(key.clone()),
            };
            Some((card.id, change))
        }));
        changes
    }

    /// What the cards of `ran` make of the columns as read.
    pub fn moved(&self, ran: &[CardId]) -> Vec<Moved> {
        let cards = self.cards.iter().filter(|card| ran.contains(&card.id));
        cards
            .filter_map(|card| match &card.pending {
                Pending::AlterColumn { from, to } if from.name != to.name => {
                    Some((from.name.clone(), Some(to.name.clone())))
                }
                Pending::DropColumn(column) => Some((column.name.clone(), None)),
                _ => None,
            })
            .collect()
    }

    /// The table once every card has run, when `primary_key` is its key as
    /// read. A key goes with a column of it.
    pub fn shape(&self, primary_key: &[String]) -> Shape {
        let every: Vec<CardId> = self.cards.iter().map(|card| card.id).collect();
        let moved = self.moved(&every);
        let now = |name: &String| match moved.iter().find(|(was, _)| was == name) {
            Some((_, now)) => now.clone(),
            None => Some(name.clone()),
        };
        let primary_key = primary_key.iter().map(now).collect::<Option<_>>();
        let columns = self.columns().into_iter();
        Shape {
            columns: columns
                .filter(|column| column.state != ColumnState::Deleted)
                .map(|column| column.column.name)
                .collect(),
            primary_key: primary_key.unwrap_or_default(),
            moved,
        }
    }

    /// Drops the cards in `ran`, whose changes are in the table now. Once a
    /// new table's `CREATE TABLE` ran, its columns are the table's. A column
    /// that was added or renamed is a column the table has, by its name now,
    /// in the cards that are left.
    pub fn applied(&mut self, ran: &[CardId]) {
        let created = ran.contains(&CardId::CREATE_TABLE);
        if created {
            self.read = self.columns().into_iter().map(|c| c.column).collect();
        }
        let mut now_read = Vec::new();
        for card in &self.cards {
            match &card.pending {
                Pending::AddColumn(column) if created || ran.contains(&card.id) => {
                    if !created {
                        self.read.push(column.clone());
                    }
                    now_read.push((
                        ColumnKey::New(card.id),
                        ColumnKey::Read(column.name.clone()),
                    ));
                }
                Pending::AlterColumn { from, to } if ran.contains(&card.id) => {
                    if let Some(read) = self.read.iter_mut().find(|read| *read == from) {
                        *read = to.clone();
                    }
                    now_read.push((
                        ColumnKey::Read(from.name.clone()),
                        ColumnKey::Read(to.name.clone()),
                    ));
                }
                _ => {}
            }
        }
        if created {
            self.new_table = None;
            self.cards.retain(|card| !is_column(card));
        }
        self.cards.retain(|card| !ran.contains(&card.id));
        for card in &mut self.cards {
            if let Pending::ChangeForeignKey { to, delete, .. } = &card.pending
                && ran.contains(delete)
            {
                card.pending = Pending::AddForeignKey(to.clone());
            }
            card.pending.follow_renames(&now_read, self.table.as_ref());
            for key in card.pending.keys_mut() {
                if let Some((_, read)) = now_read.iter().find(|(was, _)| was == key) {
                    *key = read.clone();
                }
            }
        }
    }

    /// Takes in the structure read again, and keeps each card whose column,
    /// index or key the table still has, and every new column. An edit stays
    /// what the user changed: the other parts are as the table has them now,
    /// and the card goes when nothing is left of it. A changed key that
    /// MariaDB left under its temporary name ([`temporary_key_name`]) keeps
    /// its card, which has only the name to change then. A new key that points
    /// at its own table follows the table to another name.
    pub fn rebase(&mut self, table: &TableRef, details: &TableDetails) {
        if self.new_table.is_some() {
            return;
        }
        let was = self.table.replace(table.clone());
        for card in &mut self.cards {
            if let Pending::AddForeignKey(key) | Pending::ChangeForeignKey { to: key, .. } =
                &mut card.pending
                && was.as_ref() == Some(&key.referenced_table)
            {
                key.referenced_table = table.clone();
            }
        }
        self.read = details.columns.iter().map(ColumnDef::from).collect();
        self.indexes = details.indexes.clone();
        self.foreign_keys = details.foreign_keys.clone();
        let mut cards = std::mem::take(&mut self.cards);
        cards.retain_mut(|card| self.still_fits(&mut card.pending));
        self.cards = cards;
        let keys: Vec<ColumnKey> = self
            .columns()
            .into_iter()
            .filter(|column| column.state != ColumnState::Deleted)
            .map(|column| column.key)
            .collect();
        self.cards.retain(|card| {
            card.pending
                .keys()
                .into_iter()
                .all(|key| keys.contains(key))
        });
    }

    /// Brings `pending` onto the structure read last. False when what it
    /// changes is gone, or has the change already.
    fn still_fits(&self, pending: &mut Pending) -> bool {
        let column = |name: &str| self.read.iter().find(|read| read.name == name);
        match pending {
            Pending::AlterColumn { from, to } => {
                let Some(now) = column(&from.name) else {
                    return false;
                };
                *to = edited_column(from, to, now);
                *from = now.clone();
                from != to
            }
            Pending::ChangeForeignKey { from, to, .. } => {
                if let Some(now) = self.read_key(&from.name) {
                    *to = edited_key(&(&*from).into(), to, &now.into());
                    *from = now.clone();
                } else if let Some(left) = self.read_key(&temporary_key_name(&from.name)) {
                    *from = left.clone();
                } else {
                    return false;
                }
                NewForeignKey::from(&*from) != *to
            }
            Pending::DropColumn(from) => renew(from, column(&from.name)),
            Pending::DropIndex(from) => {
                renew(from, self.indexes.iter().find(|now| now.name == from.name))
            }
            Pending::DropForeignKey(from) => renew(from, self.read_key(&from.name)),
            Pending::MoveColumn { .. }
            | Pending::AddColumn(_)
            | Pending::AddIndex { .. }
            | Pending::AddForeignKey(_) => true,
        }
    }

    fn new_id(&mut self) -> CardId {
        let id = CardId(self.next);
        self.next += 1;
        id
    }

    fn push(&mut self, pending: Pending) -> CardId {
        let id = self.new_id();
        self.cards.push(Card { id, pending });
        id
    }

    fn card(&self, id: CardId) -> Option<&Card> {
        self.cards.iter().find(|card| card.id == id)
    }

    fn card_mut(&mut self, id: CardId) -> Option<&mut Card> {
        self.cards.iter_mut().find(|card| card.id == id)
    }

    /// The name column `key` will have; `None` once it is deleted.
    fn name_of(&self, key: &ColumnKey) -> Option<String> {
        match key {
            ColumnKey::Read(name) if self.dropped(name).is_some() => None,
            key => self.column(key).map(|column| column.name),
        }
    }

    fn names(&self, keys: &[ColumnKey]) -> Option<Vec<String>> {
        keys.iter().map(|key| self.name_of(key)).collect()
    }

    /// `key` with the names that this table's columns will have, also where
    /// the key points at its own table.
    fn named_key(&self, key: &NewForeignKey) -> Option<ForeignKey> {
        let own = self.table.as_ref() == Some(&key.referenced_table);
        Some(ForeignKey {
            name: key.name.clone(),
            columns: key
                .columns
                .iter()
                .map(|(ours, theirs)| {
                    Some(ForeignKeyColumn {
                        column: self.name_of(ours)?,
                        referenced_column: if own {
                            self.renamed(theirs)
                        } else {
                            theirs.clone()
                        },
                    })
                })
                .collect::<Option<_>>()?,
            referenced_table: key.referenced_table.clone(),
            on_delete: key.on_delete,
            on_update: key.on_update,
            options: KeyOptions {
                delete_columns: key
                    .options
                    .delete_columns
                    .iter()
                    .map(|name| ColumnKey::Read(name.clone()))
                    .filter(|set| key.columns.iter().any(|(ours, _)| ours == set))
                    .map(|set| self.name_of(&set))
                    .collect::<Option<_>>()?,
                ..key.options.clone()
            },
        })
    }

    fn altered(&self, name: &str) -> Option<&ColumnDef> {
        self.cards.iter().find_map(|card| match &card.pending {
            Pending::AlterColumn { from, to } if from.name == name => Some(to),
            _ => None,
        })
    }

    fn dropped(&self, name: &str) -> Option<CardId> {
        self.cards.iter().find_map(|card| match &card.pending {
            Pending::DropColumn(column) if column.name == name => Some(card.id),
            _ => None,
        })
    }

    fn move_of(&self, key: &ColumnKey) -> Option<CardId> {
        self.cards.iter().find_map(|card| match &card.pending {
            Pending::MoveColumn { column, .. } if column == key => Some(card.id),
            _ => None,
        })
    }
}

/// Puts `now` in the place of `was`; false when there is none.
fn renew<T: Clone>(was: &mut T, now: Option<&T>) -> bool {
    if let Some(now) = now {
        was.clone_from(now);
    }
    now.is_some()
}

/// One part of an edit from `from` to `to`, made to `now` instead: what the
/// edit left alone is as in `now`.
fn edited<T: Clone + PartialEq>(from: &T, to: &T, now: &T) -> T {
    if from == to { now } else { to }.clone()
}

fn edited_column(from: &ColumnDef, to: &ColumnDef, now: &ColumnDef) -> ColumnDef {
    let mut column = ColumnDef {
        name: edited(&from.name, &to.name, &now.name),
        data_type: edited(&from.data_type, &to.data_type, &now.data_type),
        nullable: edited(&from.nullable, &to.nullable, &now.nullable),
        default: edited(&from.default, &to.default, &now.default),
        comment: edited(&from.comment, &to.comment, &now.comment),
        collation: edited(&from.collation, &to.collation, &now.collation),
        on_update: edited(&from.on_update, &to.on_update, &now.on_update),
        attributes: edited(&from.attributes, &to.attributes, &now.attributes),
        check: None,
    };
    column.check = check_after(now, &column);
    column
}

/// The check of column `read` once it is edited to `to`: it names the column
/// as it is then. `json` is `longtext` with a check of its own on MariaDB,
/// which goes with the type.
fn check_after(read: &ColumnDef, to: &ColumnDef) -> Option<String> {
    let check = read.check.as_ref()?;
    let quoted = |name: &str| Dialect::MariaDb.quote_ident(name);
    let (was, now) = (quoted(&read.name), quoted(&to.name));
    let json = format!("json_valid({was})");
    (to.data_type == read.data_type || *check != json).then(|| rename_ident(check, &was, &now))
}

/// `sql` with the quoted identifier `was` as `now`. Text in a string stays.
fn rename_ident(sql: &str, was: &str, now: &str) -> String {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = String::new();
    let mut at = 0;
    while at < chars.len() {
        let end = match chars[at] {
            quote @ ('\'' | '`') => close(&chars, at, quote, quote == '\''),
            _ => None,
        };
        let end = end.unwrap_or(at) + 1;
        let piece: String = chars[at..end].iter().collect();
        out += if piece == was { now } else { &piece };
        at = end;
    }
    out
}

fn edited_key(from: &NewForeignKey, to: &NewForeignKey, now: &NewForeignKey) -> NewForeignKey {
    NewForeignKey {
        name: edited(&from.name, &to.name, &now.name),
        columns: edited(&from.columns, &to.columns, &now.columns),
        referenced_table: edited(
            &from.referenced_table,
            &to.referenced_table,
            &now.referenced_table,
        ),
        on_delete: edited(&from.on_delete, &to.on_delete, &now.on_delete),
        on_update: edited(&from.on_update, &to.on_update, &now.on_update),
        options: edited(&from.options, &to.options, &now.options),
    }
}

/// Whether `card` adds or moves a column, which a new table's `CREATE TABLE`
/// holds.
fn is_column(card: &Card) -> bool {
    matches!(
        card.pending,
        Pending::AddColumn(_) | Pending::MoveColumn { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{Column, ColumnKind},
        sql::{
            ColumnDefault, ColumnInfo, ForeignKeyColumn, ReferentialAction, TableKind, TableRef,
        },
    };

    fn info(name: &str, db_type: &str, nullable: bool) -> ColumnInfo {
        ColumnInfo {
            column: Column {
                name: name.into(),
                db_type: db_type.into(),
                kind: ColumnKind::Text,
            },
            nullable,
            default: None,
            comment: None,
            collation: None,
            on_update: None,
            attributes: Vec::new(),
            check: None,
            generated: false,
        }
    }

    fn key(name: &str, column: &str) -> ForeignKey {
        ForeignKey {
            name: name.into(),
            columns: vec![ForeignKeyColumn {
                column: column.into(),
                referenced_column: "id".into(),
            }],
            referenced_table: TableRef::new("public", "customers"),
            on_delete: ReferentialAction::NoAction,
            on_update: ReferentialAction::NoAction,
            options: KeyOptions::default(),
        }
    }

    /// A new key from our column `ours` to `customers` . `id`.
    fn new_key(name: &str, ours: ColumnKey) -> NewForeignKey {
        NewForeignKey {
            name: name.into(),
            columns: vec![(ours, "id".into())],
            referenced_table: TableRef::new("public", "customers"),
            on_delete: ReferentialAction::NoAction,
            on_update: ReferentialAction::NoAction,
            options: KeyOptions::default(),
        }
    }

    fn index(name: &str, column: &str) -> IndexInfo {
        IndexInfo {
            name: name.into(),
            columns: vec![column.into()],
            unique: false,
            primary: false,
            constraint: false,
        }
    }

    /// `id bigint NOT NULL`, `customer_id bigint`, `note text`, with an
    /// index and a foreign key on `customer_id`.
    fn orders() -> TableDetails {
        TableDetails {
            columns: vec![
                info("id", "bigint", false),
                info("customer_id", "bigint", true),
                info("note", "text", true),
            ],
            primary_key: vec!["id".into()],
            foreign_keys: vec![key("orders_customer_fk", "customer_id")],
            indexes: vec![index("orders_customer_idx", "customer_id")],
            estimated_rows: None,
            kind: TableKind::Table,
        }
    }

    /// What [`orders`] describes.
    fn table() -> TableRef {
        TableRef::new("public", "orders")
    }

    fn read(name: &str) -> ColumnKey {
        ColumnKey::Read(name.into())
    }

    fn kinds(draft: &Draft) -> Vec<&'static str> {
        draft
            .changes()
            .iter()
            .map(|(_, change)| match change {
                SchemaChange::CreateTable { .. } => "create",
                SchemaChange::DropTable => "drop table",
                SchemaChange::RenameTable { .. } => "rename table",
                SchemaChange::AddColumn(_) => "add",
                SchemaChange::AlterColumn { .. } => "alter",
                SchemaChange::DropColumn { .. } => "drop",
                SchemaChange::MoveColumn { .. } => "move",
                SchemaChange::AddForeignKey(_) => "add key",
                SchemaChange::ChangeForeignKey { .. } => "change key",
                SchemaChange::DropForeignKey(_) => "drop key",
                SchemaChange::AddIndex { .. } => "add index",
                SchemaChange::DropIndex(_) => "drop index",
            })
            .collect()
    }

    #[test]
    fn an_edit_is_one_card_per_column_and_undoing_it_by_hand_drops_it() {
        let mut draft = Draft::of(&table(), &orders());
        draft.edit_column(&read("note"), |c| c.name = "remark".into());
        draft.edit_column(&read("note"), |c| c.data_type = "varchar(200)".into());
        draft.edit_column(&read("note"), |c| c.nullable = false);
        assert_eq!(draft.len(), 1, "three edits of one column are one card");
        let changes = draft.changes();
        let SchemaChange::AlterColumn { from, to, .. } = &changes[0].1 else {
            panic!("{changes:?}");
        };
        assert_eq!(from.name, "note");
        assert_eq!(
            (to.name.as_str(), to.data_type.as_str(), to.nullable),
            ("remark", "varchar(200)", false)
        );
        // The list keeps the column where it was, as changed.
        let columns = draft.columns();
        assert_eq!(columns[2].column.name, "remark");
        assert_eq!(columns[2].state, ColumnState::Changed);
        assert_eq!(columns[2].read.as_ref().unwrap().name, "note");

        // Typing each value back leaves nothing to review.
        draft.edit_column(&read("note"), |c| {
            c.name = "note".into();
            c.data_type = "text".into();
            c.nullable = true;
        });
        assert!(draft.is_empty());
        assert_eq!(draft.columns()[2].state, ColumnState::Unchanged);
    }

    #[test]
    fn the_check_of_a_column_follows_its_name_and_goes_with_json() {
        let mut details = orders();
        details.columns[1].check = Some("`customer_id` > 1".into());
        details.columns[2].check = Some("json_valid(`note`)".into());
        let mut draft = Draft::of(&table(), &details);
        let check = |draft: &Draft, name: &str| draft.column(&read(name)).unwrap().check;
        draft.edit_column(&read("customer_id"), |c| {
            c.name = "it`s".into();
            c.data_type = "integer".into();
        });
        assert_eq!(check(&draft, "customer_id").as_deref(), Some("`it``s` > 1"));
        draft.edit_column(&read("note"), |c| c.data_type = "integer".into());
        assert_eq!(check(&draft, "note"), None);
        draft.edit_column(&read("note"), |c| c.data_type = "text".into());
        assert_eq!(kinds(&draft), ["alter"], "the type is as it was");

        // Someone changes the check: the edit has the new one.
        details.columns[1].check = Some("`customer_id` <> '`customer_id`'".into());
        draft.rebase(&table(), &details);
        assert_eq!(
            check(&draft, "customer_id").as_deref(),
            Some("`it``s` <> '`customer_id`'")
        );
    }

    #[test]
    fn a_new_column_is_edited_in_its_card_and_deleting_it_drops_the_card() {
        let mut draft = Draft::of(&table(), &orders());
        let added = draft.add_column(ColumnDef::new("column_4", "text"));
        draft.edit_column(&added, |c| {
            c.name = "tier".into();
            c.default = Some(ColumnDefault::Value("gold".into()));
        });
        assert_eq!(draft.len(), 1);
        let columns = draft.columns();
        assert_eq!(columns.len(), 4);
        assert_eq!(columns[3].column.name, "tier");
        assert_eq!(columns[3].state, ColumnState::New);
        assert_eq!(kinds(&draft), ["add"]);
        draft.delete_column(&added);
        assert!(draft.is_empty());
        assert_eq!(draft.columns().len(), 3);
    }

    #[test]
    fn a_deleted_column_drops_its_edit_stays_listed_and_comes_back() {
        let mut draft = Draft::of(&table(), &orders());
        draft.edit_column(&read("note"), |c| c.comment = Some("x".into()));
        draft.delete_column(&read("note"));
        assert_eq!(kinds(&draft), ["drop"], "the edit went with the delete");
        assert_eq!(draft.columns()[2].state, ColumnState::Deleted);
        assert_eq!(draft.columns()[2].column.comment, None);
        // A deleted column takes no edits.
        draft.edit_column(&read("note"), |c| c.name = "y".into());
        assert_eq!(kinds(&draft), ["drop"]);
        draft.restore_column("note");
        assert!(draft.is_empty());
    }

    #[test]
    fn changes_run_drops_first_and_additions_last() {
        let mut draft = Draft::of(&table(), &orders());
        let added = draft.add_column(ColumnDef::new("zone_id", "bigint"));
        draft.add_foreign_key(new_key("orders_zone_fk", added.clone()));
        draft.add_index("orders_zone_idx".into(), vec![added.clone()], false);
        draft.move_column(&added, Some(read("id")));
        draft.edit_column(&read("note"), |c| c.data_type = "varchar(10)".into());
        draft.delete_column(&read("customer_id"));
        draft.drop_index("orders_customer_idx");
        draft.drop_foreign_key("orders_customer_fk");
        assert_eq!(
            kinds(&draft),
            [
                "drop key",
                "drop index",
                "drop",
                "alter",
                "add",
                "move",
                "add index",
                "add key"
            ]
        );
        // The move names the column after it by its name now.
        let moved = draft
            .changes()
            .into_iter()
            .find_map(|(_, change)| match change {
                SchemaChange::MoveColumn { column, after } => Some((column.name, after)),
                _ => None,
            });
        assert_eq!(moved, Some(("zone_id".into(), Some("id".into()))));
        let names: Vec<String> = draft.columns().into_iter().map(|c| c.column.name).collect();
        assert_eq!(names, ["id", "zone_id", "customer_id", "note"]);
    }

    #[test]
    fn undo_drops_one_card() {
        let mut draft = Draft::of(&table(), &orders());
        draft.edit_column(&read("note"), |c| c.nullable = false);
        draft.drop_index("orders_customer_idx");
        let index_card = draft.dropped_index("orders_customer_idx").unwrap();
        draft.undo(index_card);
        assert_eq!(kinds(&draft), ["alter"]);
        assert_eq!(draft.dropped_index("orders_customer_idx"), None);
    }

    #[test]
    fn dropping_an_added_index_or_key_takes_it_back() {
        let mut draft = Draft::of(&table(), &orders());
        draft.add_index("new_idx".into(), vec![read("note")], true);
        draft.add_foreign_key(new_key("new_fk", read("note")));
        draft.drop_index("new_idx");
        draft.drop_foreign_key("new_fk");
        assert!(draft.is_empty());
        // Neither exists as read nor as a draft: nothing to drop.
        draft.drop_index("no_such_index");
        draft.drop_foreign_key("no_such_key");
        assert!(draft.is_empty());
    }

    #[test]
    fn a_changed_key_is_one_change() {
        let mut draft = Draft::of(&table(), &orders());
        let read_key = KeyRef::Read("orders_customer_fk".into());
        let [(at, key)] = draft.keys_on(&read("customer_id")).try_into().unwrap();
        assert_eq!(at, read_key);
        assert_eq!(key.columns, [(read("customer_id"), "id".to_string())]);

        // An edit that changes nothing is no change.
        assert_eq!(draft.edit_foreign_key(&read_key, |_| {}), read_key);
        assert!(draft.is_empty());

        let cascade = |key: &mut NewForeignKey| key.on_delete = ReferentialAction::Cascade;
        let changed = draft.edit_foreign_key(&read_key, cascade);
        assert_eq!(kinds(&draft), ["change key"]);
        assert_eq!(draft.len(), 1);
        // The column has the new key only, and more edits stay in its card.
        assert_eq!(draft.foreign_key(&read_key), None);
        let again = draft.edit_foreign_key(&changed, |key| key.name = "customer_fk".into());
        assert_eq!(again, changed);
        let [(at, key)] = draft.keys_on(&read("customer_id")).try_into().unwrap();
        assert_eq!(at, changed);
        assert_eq!(
            (key.name.as_str(), key.on_delete),
            ("customer_fk", ReferentialAction::Cascade)
        );
        // Undo takes the change back.
        let mut undone = draft.clone();
        undone.undo(draft.changes()[0].0);
        assert!(undone.is_empty());
        assert!(undone.foreign_key(&read_key).is_some());
        // So does editing the key back to how it was read.
        let mut back = draft.clone();
        let at = back.edit_foreign_key(&changed, |key| {
            key.name = "orders_customer_fk".into();
            key.on_delete = ReferentialAction::NoAction;
        });
        assert_eq!(at, read_key);
        assert!(back.is_empty());

        // Removing the changed key leaves the delete.
        draft.remove_foreign_key(&changed);
        assert_eq!(kinds(&draft), ["drop key"]);
        assert!(draft.keys_on(&read("customer_id")).is_empty());
    }

    /// `orders` with its key set to `CASCADE` in the draft.
    fn cascading() -> Draft {
        let mut draft = Draft::of(&table(), &orders());
        let key = KeyRef::Read("orders_customer_fk".into());
        draft.edit_foreign_key(&key, |key| key.on_delete = ReferentialAction::Cascade);
        draft
    }

    #[test]
    fn a_changed_key_with_a_type_change_is_a_delete_and_an_add() {
        let mut draft = cascading();
        draft.edit_column(&read("customer_id"), |c| c.data_type = "uuid".into());
        assert_eq!(kinds(&draft), ["drop key", "alter", "add key"]);
        assert_eq!(draft.len(), 3, "the count is the cards on screen");
        let ids: Vec<CardId> = draft.changes().into_iter().map(|(id, _)| id).collect();

        // Undo on either half takes the change of the key back, not the type.
        for half in [ids[0], ids[2]] {
            let mut undone = draft.clone();
            undone.undo(half);
            assert_eq!(kinds(&undone), ["alter"]);
            assert_eq!(undone.len(), 1);
        }
        // Undo on the type makes the key one change again.
        let mut undone = draft.clone();
        undone.undo(ids[1]);
        assert_eq!(kinds(&undone), ["change key"]);

        // The delete ran and the type did not: the key is left to add.
        draft.applied(&ids[..1]);
        let mut details = orders();
        details.foreign_keys.clear();
        draft.rebase(&table(), &details);
        assert_eq!(kinds(&draft), ["alter", "add key"]);
        assert_eq!(draft.changes()[1].0, ids[2], "the add keeps its card");
    }

    #[test]
    fn what_needs_the_old_key_gone_runs_after_the_changed_key() {
        // The key moves to a new column, and its old column goes.
        let mut draft = Draft::of(&table(), &orders());
        let account = draft.add_column(ColumnDef::new("account_id", "bigint"));
        let key = KeyRef::Read("orders_customer_fk".into());
        draft.edit_foreign_key(&key, |key| key.columns[0].0 = account.clone());
        draft.delete_column(&read("customer_id"));
        draft.drop_index("orders_customer_idx");
        assert_eq!(kinds(&draft), ["add", "change key", "drop index", "drop"]);
        // The new column takes the name of the old one, which must go first.
        draft.edit_column(&account, |c| c.name = "Customer_ID".into());
        assert_eq!(
            kinds(&draft),
            ["drop key", "drop index", "drop", "add", "add key"]
        );

        // `NOT NULL` waits for the end of `SET NULL`, and so does a move.
        let mut details = orders();
        details.foreign_keys[0].on_delete = ReferentialAction::SetNull;
        let mut draft = Draft::of(&table(), &details);
        draft.edit_foreign_key(&key, |key| key.on_delete = ReferentialAction::Cascade);
        draft.edit_column(&read("customer_id"), |c| c.nullable = false);
        draft.move_column(&read("customer_id"), None);
        assert_eq!(kinds(&draft), ["change key", "alter", "move"]);
    }

    #[test]
    fn a_column_goes_with_the_index_that_serves_the_old_key() {
        let mut details = orders();
        details.indexes[0].columns.push("note".into());
        let mut draft = Draft::of(&table(), &details);
        let key = KeyRef::Read("orders_customer_fk".into());
        draft.edit_foreign_key(&key, |key| key.on_delete = ReferentialAction::Cascade);
        draft.delete_column(&read("note"));
        draft.drop_index("orders_customer_idx");
        assert_eq!(kinds(&draft), ["change key", "drop index", "drop"]);
        // A new column of that name needs the old one gone first.
        draft.add_column(ColumnDef::new("note", "integer"));
        assert_eq!(
            kinds(&draft),
            ["drop key", "drop index", "drop", "add", "add key"]
        );
    }

    #[test]
    fn an_added_key_runs_after_what_waits_for_a_changed_one() {
        let mut draft = Draft::of(&table(), &orders());
        let key = KeyRef::Read("orders_customer_fk".into());
        draft.edit_foreign_key(&key, |key| key.columns[0].0 = read("id"));
        draft.edit_column(&read("customer_id"), |c| c.data_type = "integer".into());
        draft.add_foreign_key(new_key("second_fk", read("customer_id")));
        assert_eq!(kinds(&draft), ["change key", "alter", "add key"]);
    }

    #[test]
    fn a_type_change_waits_for_a_key_to_its_own_table() {
        let at = KeyRef::Read("orders_parent_fk".into());
        let mut draft = Draft::of(&table(), &tree());
        draft.edit_column(&read("id"), |c| c.data_type = "integer".into());
        let away = draft.edit_foreign_key(&at, |key| {
            key.referenced_table = TableRef::new("public", "customers");
        });
        assert_eq!(kinds(&draft), ["change key", "alter"]);
        draft.edit_foreign_key(&away, |key| {
            key.referenced_table = table();
            key.on_delete = ReferentialAction::Cascade;
        });
        assert_eq!(kinds(&draft), ["drop key", "alter", "add key"]);
    }

    #[test]
    fn a_changed_key_follows_a_rename_and_its_columns() {
        let mut draft = cascading();
        draft.edit_column(&read("customer_id"), |c| c.name = "client_id".into());
        let changes = draft.changes();
        assert_eq!(kinds(&draft), ["alter", "change key"]);
        let SchemaChange::ChangeForeignKey { from, to, .. } = &changes[1].1 else {
            unreachable!()
        };
        assert_eq!(from.columns, to.columns, "the rename ran by then");
        assert_eq!(to.columns[0].column, "client_id");
        // The rename ran and the key did not: its card still fits.
        draft.applied(&[changes[0].0]);
        let mut details = orders();
        details.columns[1].column.name = "client_id".into();
        details.indexes[0].columns = vec!["client_id".into()];
        details.foreign_keys = vec![key("orders_customer_fk", "client_id")];
        draft.rebase(&table(), &details);
        assert_eq!(kinds(&draft), ["change key"]);

        // Each column has the name of the other one now.
        let mut pending = Pending::ChangeForeignKey {
            from: key("k", "a"),
            to: new_key("k", read("a")),
            delete: CardId(9),
        };
        pending.follow_renames(&[(read("a"), read("b")), (read("b"), read("a"))], None);
        assert!(matches!(&pending, Pending::ChangeForeignKey { from, .. }
                if from.columns[0].column == "b"));

        // A deleted column takes the key it is in as read.
        let mut draft = cascading();
        draft.delete_column(&read("customer_id"));
        assert_eq!(kinds(&draft), ["drop key", "drop"]);
        // The key goes back to its own column when the one it moved to goes.
        let mut draft = Draft::of(&table(), &orders());
        let account = draft.add_column(ColumnDef::new("account_id", "bigint"));
        let at = KeyRef::Read("orders_customer_fk".into());
        draft.edit_foreign_key(&at, |key| key.columns[0].0 = account.clone());
        draft.delete_column(&account);
        assert!(draft.is_empty());
        assert!(draft.foreign_key(&at).is_some());
    }

    /// `orders` with a key from `parent` to its own `id`.
    fn tree() -> TableDetails {
        let mut details = orders();
        details.columns.push(info("parent", "bigint", true));
        let mut own = key("orders_parent_fk", "parent");
        own.referenced_table = table();
        details.foreign_keys = vec![own];
        details
    }

    #[test]
    fn a_key_to_its_own_table_follows_a_rename_at_both_ends() {
        let ends = |key: &ForeignKey| {
            let [pair] = key.columns.as_slice() else {
                panic!("one pair: {key:?}")
            };
            (pair.column.clone(), pair.referenced_column.clone())
        };
        let now = ("parent".to_owned(), "node_id".to_owned());
        let mut draft = Draft::of(&table(), &tree());
        let at = KeyRef::Read("orders_parent_fk".into());
        draft.edit_foreign_key(&at, |key| key.on_delete = ReferentialAction::Cascade);
        let mut second = new_key("second_fk", read("note"));
        second.referenced_table = table();
        draft.add_foreign_key(second);
        // A key to another table has an `id` of its own.
        draft.add_foreign_key(new_key("other_fk", read("note")));
        draft.edit_column(&read("id"), |c| c.name = "node_id".into());
        let changes = draft.changes();
        let [
            (rename, SchemaChange::AlterColumn { .. }),
            (_, SchemaChange::ChangeForeignKey { from, to, .. }),
            (_, SchemaChange::AddForeignKey(second)),
            (_, SchemaChange::AddForeignKey(other)),
        ] = changes.as_slice()
        else {
            panic!("{changes:?}");
        };
        assert_eq!((ends(from), ends(to)), (now.clone(), now));
        assert_eq!(ends(second).1, "node_id");
        assert_eq!(ends(other).1, "id");

        // The rename ran and the keys did not: each keeps its card.
        draft.applied(&[*rename]);
        let mut details = tree();
        details.columns[0].column.name = "node_id".into();
        details.foreign_keys[0].columns[0].referenced_column = "node_id".into();
        draft.rebase(&table(), &details);
        let left: Vec<SchemaChange> = draft.changes().into_iter().map(|(_, c)| c).collect();
        let before: Vec<SchemaChange> = changes[1..].iter().map(|(_, c)| c.clone()).collect();
        assert_eq!(left, before);
    }

    #[test]
    fn a_key_left_under_its_temporary_name_has_its_name_to_change() {
        let mut draft = cascading();
        let card = draft.cards()[0].id;
        let mut details = orders();
        details.foreign_keys[0].name = temporary_key_name("orders_customer_fk");
        details.foreign_keys[0].on_delete = ReferentialAction::Cascade;
        draft.rebase(&table(), &details);
        let changes = draft.changes();
        let [(id, SchemaChange::ChangeForeignKey { from, to, .. })] = changes.as_slice() else {
            panic!("{changes:?}");
        };
        assert_eq!((*id, from), (card, &details.foreign_keys[0]));
        assert_eq!(to.name, "orders_customer_fk");
    }

    #[test]
    fn a_composite_key_is_on_each_of_its_columns() {
        let mut details = orders();
        details.foreign_keys[0].columns.push(ForeignKeyColumn {
            column: "note".into(),
            referenced_column: "region".into(),
        });
        let mut draft = Draft::of(&table(), &details);
        assert_eq!(draft.keys_on(&read("customer_id")).len(), 1);
        assert_eq!(
            draft.keys_on(&read("customer_id")),
            draft.keys_on(&read("note"))
        );
        assert!(draft.keys_on(&read("id")).is_empty());
        // The key follows a rename, and its Delete card names it as read.
        draft.edit_column(&read("note"), |c| c.name = "region".into());
        assert_eq!(draft.keys_on(&read("note")).len(), 1);
    }

    #[test]
    fn a_new_table_is_one_create_with_every_column_and_its_key() {
        let id = ColumnDef {
            nullable: false,
            default: Some(ColumnDefault::AutoIncrement),
            ..ColumnDef::new("id", "bigint")
        };
        let mut draft = Draft::new_table(id.clone());
        let name = draft.add_column(ColumnDef::new("column_2", "text"));
        draft.edit_column(&name, |c| c.name = "name".into());
        draft.add_index("t_name_idx".into(), vec![name.clone()], false);
        // A move only orders the create.
        draft.move_column(&name, None);
        assert_eq!(draft.len(), 2, "the create and the index");
        let changes = draft.changes();
        assert_eq!(changes[0].0, CardId::CREATE_TABLE);
        assert_eq!(
            changes[0].1,
            SchemaChange::CreateTable {
                columns: vec![ColumnDef::new("name", "text"), id],
                primary_key: vec!["id".into()],
            }
        );
        assert_eq!(kinds(&draft), ["create", "add index"]);
        // The key follows the columns it is made of.
        draft.toggle_primary_key(&name);
        assert!(draft.in_primary_key(&name));
        draft.delete_column(&ColumnKey::New(CardId(1)));
        let SchemaChange::CreateTable { primary_key, .. } = &draft.changes()[0].1 else {
            unreachable!()
        };
        assert_eq!(primary_key, &["name".to_string()]);
        // Once created, what is left is an ordinary draft of that table.
        let ran = [CardId::CREATE_TABLE];
        draft.applied(&ran);
        assert!(!draft.is_new_table());
        assert_eq!(kinds(&draft), ["add index"]);
    }

    #[test]
    fn rebase_keeps_the_cards_that_still_fit() {
        let mut draft = Draft::of(&table(), &orders());
        draft.edit_column(&read("note"), |c| c.comment = Some("ran".into()));
        let alter = draft.cards()[0].id;
        draft.delete_column(&read("customer_id"));
        draft.add_column(ColumnDef::new("extra", "text"));
        draft.drop_index("orders_customer_idx");
        // The alter ran; the rest did not.
        draft.applied(&[alter]);
        let mut details = orders();
        details.columns[2].comment = Some("ran".into());
        draft.rebase(&table(), &details);
        assert_eq!(kinds(&draft), ["drop index", "drop", "add"]);
        assert_eq!(draft.columns()[2].column.comment.as_deref(), Some("ran"));

        // Someone dropped the index meanwhile: its delete goes.
        details.indexes.clear();
        draft.rebase(&table(), &details);
        assert_eq!(kinds(&draft), ["drop", "add"]);
    }

    #[test]
    fn a_draft_follows_its_table_to_another_name() {
        let mut draft = Draft::of(&table(), &orders());
        draft.edit_column(&read("note"), |column| column.name = "remark".into());
        let mut own = new_key("orders_self_fk", read("customer_id"));
        own.referenced_table = table();
        draft.add_foreign_key(own);
        draft.add_foreign_key(new_key("orders_other_fk", read("customer_id")));
        let renamed = TableRef::new("public", "sales");
        draft.rebase(&renamed, &orders());
        let keys = draft.added_keys().into_iter();
        let targets: Vec<TableRef> = keys.map(|(_, key)| key.referenced_table).collect();
        assert_eq!(targets, [renamed, TableRef::new("public", "customers")]);
        assert_eq!(draft.len(), 3);
    }

    #[test]
    fn the_shape_of_the_table_after_the_draft() {
        let mut draft = Draft::of(&table(), &orders());
        assert_eq!(draft.shape(&["id".into()]).primary_key, ["id"]);
        draft.edit_column(&read("id"), |column| column.name = "code".into());
        draft.edit_column(&read("customer_id"), |column| column.nullable = false);
        draft.delete_column(&read("note"));
        draft.add_column(ColumnDef::new("note", "integer"));
        let moved = vec![
            ("id".to_owned(), Some("code".to_owned())),
            ("note".into(), None),
        ];
        assert_eq!(
            draft.shape(&["id".into()]),
            Shape {
                columns: vec!["code".into(), "customer_id".into(), "note".into()],
                primary_key: vec!["code".into()],
                moved: moved.clone(),
            }
        );
        assert_eq!(draft.moved(&[draft.cards()[0].id]), moved[..1]);
        assert!(
            draft
                .shape(&["id".into(), "note".into()])
                .primary_key
                .is_empty()
        );
    }

    #[test]
    fn rebase_makes_an_edit_to_what_the_table_has_now() {
        let mut draft = Draft::of(&table(), &orders());
        draft.edit_column(&read("note"), |c| c.comment = Some("mine".into()));
        draft.edit_column(&read("id"), |c| c.data_type = "integer".into());
        draft.move_column(&read("customer_id"), None);
        let at = KeyRef::Read("orders_customer_fk".into());
        draft.edit_foreign_key(&at, |key| key.on_update = ReferentialAction::Cascade);

        // Someone else changed the same column, key and type meanwhile.
        let mut details = orders();
        details.columns[0].column.db_type = "integer".into();
        details.columns[1].comment = Some("theirs".into());
        details.columns[2].column.db_type = "varchar(200)".into();
        details.columns[2].nullable = false;
        details.foreign_keys[0].on_delete = ReferentialAction::Cascade;
        draft.rebase(&table(), &details);
        assert_eq!(kinds(&draft), ["alter", "move", "change key"]);
        let note = ColumnDef::from(&details.columns[2]);
        let changes = draft.changes();
        assert_eq!(
            changes[0].1,
            SchemaChange::AlterColumn {
                to: ColumnDef {
                    comment: Some("mine".into()),
                    ..note.clone()
                },
                from: note,
                cast: None,
            }
        );
        let SchemaChange::MoveColumn { column, .. } = &changes[1].1 else {
            unreachable!()
        };
        assert_eq!(column.comment.as_deref(), Some("theirs"));
        let SchemaChange::ChangeForeignKey { from, to, .. } = &changes[2].1 else {
            unreachable!()
        };
        assert_eq!(from, &details.foreign_keys[0]);
        let cascade = ReferentialAction::Cascade;
        assert_eq!((to.on_delete, to.on_update), (cascade, cascade));

        // Both are gone now, and so are their cards.
        details.columns.pop();
        details.foreign_keys.clear();
        draft.rebase(&table(), &details);
        assert_eq!(kinds(&draft), ["move"]);
    }

    /// The columns of each added index and key, as `changes` runs them.
    fn added(draft: &Draft) -> Vec<(String, Vec<String>)> {
        draft
            .changes()
            .into_iter()
            .filter_map(|(_, change)| match change {
                SchemaChange::AddIndex { name, columns, .. } => Some((name, columns)),
                SchemaChange::AddForeignKey(key) => Some((
                    key.name,
                    key.columns.into_iter().map(|pair| pair.column).collect(),
                )),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_rename_carries_into_drafted_indexes_and_keys() {
        let mut draft = Draft::of(&table(), &orders());
        let zone = draft.add_column(ColumnDef::new("column_4", "bigint"));
        draft.add_index("zone_idx".into(), vec![zone.clone(), read("note")], false);
        draft.add_foreign_key(new_key("zone_fk", zone.clone()));
        // Both columns are renamed after the index and key name them.
        draft.edit_column(&zone, |c| c.name = "zone_id".into());
        draft.edit_column(&read("note"), |c| c.name = "remark".into());
        assert_eq!(
            added(&draft),
            [
                (
                    "zone_idx".to_string(),
                    vec!["zone_id".into(), "remark".into()]
                ),
                ("zone_fk".to_string(), vec!["zone_id".into()]),
            ]
        );
        // The rename runs before the index that names the column.
        assert_eq!(kinds(&draft), ["alter", "add", "add index", "add key"]);
        let (_, index) = &draft.added_indexes()[0];
        assert_eq!(index.columns, ["zone_id", "remark"]);
        let (_, key) = &draft.added_keys()[0];
        assert_eq!(key.columns[0].column, "zone_id");
        assert_eq!(key.columns[0].referenced_column, "id");

        // A new table's index follows its column too.
        let mut table = Draft::new_table(ColumnDef::new("id", "bigint"));
        let id = ColumnKey::New(CardId(1));
        table.add_index("t_idx".into(), vec![id.clone()], true);
        table.edit_column(&id, |c| c.name = "order_id".into());
        assert_eq!(
            added(&table),
            [("t_idx".to_string(), vec!["order_id".into()])]
        );
    }

    #[test]
    fn deleting_a_column_takes_the_indexes_and_keys_that_name_it() {
        let mut draft = Draft::of(&table(), &orders());
        let zone = draft.add_column(ColumnDef::new("zone_id", "bigint"));
        draft.add_index("zone_idx".into(), vec![zone.clone()], false);
        draft.add_foreign_key(new_key("zone_fk", zone.clone()));
        draft.add_index("note_idx".into(), vec![read("note")], false);
        draft.add_index("id_idx".into(), vec![read("id")], false);
        draft.delete_column(&zone);
        draft.delete_column(&read("note"));
        assert_eq!(kinds(&draft), ["drop", "add index"]);
        assert_eq!(added(&draft), [("id_idx".to_string(), vec!["id".into()])]);
        assert_eq!(draft.len(), draft.changes().len());

        // Undo on a new column's card in Review SQL does the same.
        let tier = draft.add_column(ColumnDef::new("tier", "text"));
        draft.add_index("tier_idx".into(), vec![tier.clone()], false);
        draft.move_column(&tier, None);
        let ColumnKey::New(card) = tier else {
            unreachable!()
        };
        draft.undo(card);
        assert_eq!(kinds(&draft), ["drop", "add index"]);
        assert_eq!(draft.len(), draft.changes().len());
    }

    #[test]
    fn what_is_left_after_a_partial_apply_names_the_columns_as_they_are() {
        let mut draft = Draft::of(&table(), &orders());
        let zone = draft.add_column(ColumnDef::new("zone_id", "bigint"));
        draft.add_index("zone_idx".into(), vec![zone.clone()], false);
        draft.edit_column(&read("note"), |c| c.name = "remark".into());
        draft.add_foreign_key(new_key("remark_fk", read("note")));
        // The add and the rename ran; the index and the key did not.
        let ran: Vec<CardId> = draft
            .changes()
            .into_iter()
            .filter(|(_, change)| {
                matches!(
                    change,
                    SchemaChange::AddColumn(_) | SchemaChange::AlterColumn { .. }
                )
            })
            .map(|(id, _)| id)
            .collect();
        draft.applied(&ran);
        let mut details = orders();
        details.columns[2].column.name = "remark".into();
        details.columns.push(info("zone_id", "bigint", true));
        draft.rebase(&table(), &details);
        assert_eq!(
            added(&draft),
            [
                ("zone_idx".to_string(), vec!["zone_id".into()]),
                ("remark_fk".to_string(), vec!["remark".into()]),
            ]
        );

        // Someone dropped `zone_id` meanwhile: its index goes.
        details.columns.pop();
        draft.rebase(&table(), &details);
        assert_eq!(kinds(&draft), ["add key"]);

        // Once a new table exists, its index names the column the table has.
        let mut table = Draft::new_table(ColumnDef::new("id", "bigint"));
        let id = ColumnKey::New(CardId(1));
        table.add_index("t_idx".into(), vec![id], true);
        table.applied(&[CardId::CREATE_TABLE]);
        table.rebase(
            &super::tests::table(),
            &TableDetails {
                columns: vec![info("id", "bigint", true)],
                primary_key: Vec::new(),
                foreign_keys: Vec::new(),
                indexes: Vec::new(),
                estimated_rows: None,
                kind: TableKind::Table,
            },
        );
        assert_eq!(added(&table), [("t_idx".to_string(), vec!["id".into()])]);
    }
}
