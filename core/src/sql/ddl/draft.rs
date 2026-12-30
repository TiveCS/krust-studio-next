//! The Structure tab's drafts: pending changes to one table over the
//! structure read last. Each [`Card`] is one card in Review SQL with its own
//! Undo, and [`Draft::changes`] lists their [`SchemaChange`]s in the order
//! they run. See "P11: table management" in `docs/plan.md`.
//!
//! A column the table has is keyed by the name it was read with, so an edit
//! follows it through a rename; a new column is keyed by its card. A drafted
//! index, key or move names its columns by key too, so a rename carries into
//! it, and the names it runs with are read when [`Draft::changes`] runs.

use super::{ColumnDef, SchemaChange};
use crate::sql::{
    ForeignKey, ForeignKeyColumn, IndexInfo, ReferentialAction, TableDetails, TableRef,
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
    /// A key the draft adds, by its card.
    New(CardId),
}

/// A foreign key the draft adds. Our columns are draft columns, by key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewForeignKey {
    pub name: String,
    /// Each column of ours with the column of theirs it points at, in key
    /// order.
    pub columns: Vec<(ColumnKey, String)>,
    pub referenced_table: TableRef,
    pub on_delete: ReferentialAction,
    pub on_update: ReferentialAction,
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
    AddForeignKey {
        key: NewForeignKey,
        /// The key of the table that this one stands in for. No store alters
        /// a foreign key, so a changed key is a delete and an add, and each
        /// goes with the other.
        replaces: Option<String>,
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
            Self::AddForeignKey { .. } => 7,
        }
    }

    /// The draft columns the change names by key.
    fn keys(&self) -> Vec<&ColumnKey> {
        match self {
            Self::MoveColumn { column, after } => std::iter::once(column).chain(after).collect(),
            Self::AddIndex { columns, .. } => columns.iter().collect(),
            Self::AddForeignKey { key, .. } => key.columns.iter().map(|(ours, _)| ours).collect(),
            _ => Vec::new(),
        }
    }

    fn keys_mut(&mut self) -> Vec<&mut ColumnKey> {
        match self {
            Self::MoveColumn { column, after } => {
                std::iter::once(column).chain(after.as_mut()).collect()
            }
            Self::AddIndex { columns, .. } => columns.iter_mut().collect(),
            Self::AddForeignKey { key, .. } => {
                key.columns.iter_mut().map(|(ours, _)| ours).collect()
            }
            _ => Vec::new(),
        }
    }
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
    /// No changes yet to the table `details` describes.
    pub fn of(details: &TableDetails) -> Self {
        Self {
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
            None => self.cards.len(),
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
    /// and keys that name it go too.
    pub fn delete_column(&mut self, key: &ColumnKey) {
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
        self.push(Pending::AddForeignKey {
            key,
            replaces: None,
        })
    }

    /// Key `key` as it will be; `None` once it is deleted or replaced.
    pub fn foreign_key(&self, key: &KeyRef) -> Option<NewForeignKey> {
        match key {
            KeyRef::Read(name) if self.dropped_key(name).is_some() => None,
            KeyRef::Read(name) => Some(self.read_key(name)?.into()),
            KeyRef::New(id) => match &self.card(*id)?.pending {
                Pending::AddForeignKey { key, .. } => Some(key.clone()),
                _ => None,
            },
        }
    }

    /// The keys that column `column` is in, as they will be: the table's,
    /// then the ones the draft adds.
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
    /// on. A key the table has gets a Delete card and an Add card; an edit
    /// that brings it back to how it was read drops both.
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
                let Some(read) = self.read_key(name).cloned() else {
                    return key.clone();
                };
                self.push(Pending::DropForeignKey(read));
                KeyRef::New(self.push(Pending::AddForeignKey {
                    key: now,
                    replaces: Some(name.clone()),
                }))
            }
            KeyRef::New(id) => {
                if let Some(name) = self.replaced_by(*id)
                    && self
                        .read_key(&name)
                        .is_some_and(|read| NewForeignKey::from(read) == now)
                {
                    self.undo(*id);
                    return KeyRef::Read(name);
                }
                if let Some(Card {
                    pending: Pending::AddForeignKey { key, .. },
                    ..
                }) = self.card_mut(*id)
                {
                    *key = now;
                }
                key.clone()
            }
        }
    }

    /// Deletes key `key`: one the table has gets a card, and an added one
    /// goes. The key that a changed one replaced stays deleted.
    pub fn remove_foreign_key(&mut self, key: &KeyRef) {
        match key {
            KeyRef::Read(name) => {
                if self.dropped_key(name).is_none()
                    && let Some(read) = self.read_key(name).cloned()
                {
                    self.push(Pending::DropForeignKey(read));
                }
            }
            KeyRef::New(id) => self.cards.retain(|card| card.id != *id),
        }
    }

    fn read_key(&self, name: &str) -> Option<&ForeignKey> {
        self.foreign_keys.iter().find(|key| key.name == name)
    }

    /// The key of the table that card `id`'s key stands in for.
    fn replaced_by(&self, id: CardId) -> Option<String> {
        match &self.card(id)?.pending {
            Pending::AddForeignKey { replaces, .. } => replaces.clone(),
            _ => None,
        }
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

    /// The foreign keys the draft adds, each with our columns' names as they
    /// will be.
    pub fn added_keys(&self) -> Vec<(CardId, ForeignKey)> {
        self.cards
            .iter()
            .filter_map(|card| match &card.pending {
                Pending::AddForeignKey { key, .. } => Some((card.id, self.named_key(key)?)),
                _ => None,
            })
            .collect()
    }

    /// Deletes foreign key `name`: one the table has gets a card, a new one
    /// goes.
    pub fn drop_foreign_key(&mut self, name: &str) {
        let added = self.cards.iter().find(
            |card| matches!(&card.pending, Pending::AddForeignKey { key, .. } if key.name == name),
        );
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

    /// Drops card `id`. On a new table, [`CardId::CREATE_TABLE`] stays. A
    /// new column takes the moves, indexes and keys that name it. The two
    /// cards of a changed foreign key go together.
    pub fn undo(&mut self, id: CardId) {
        let partner = match self.card(id).map(|card| &card.pending) {
            Some(Pending::AddForeignKey {
                replaces: Some(name),
                ..
            }) => self.dropped_key(name),
            Some(Pending::DropForeignKey(key)) => self.cards.iter().find_map(|card| {
                matches!(
                    &card.pending,
                    Pending::AddForeignKey { replaces: Some(name), .. } if *name == key.name
                )
                .then_some(card.id)
            }),
            _ => None,
        };
        self.cards.retain(|card| Some(card.id) != partner);
        let key = ColumnKey::New(id);
        if self.column(&key).is_some() {
            self.delete_column(&key);
        }
        self.cards.retain(|card| card.id != id);
        if let Some(primary_key) = &mut self.new_table {
            primary_key.retain(|key| key != &ColumnKey::New(id));
        }
    }

    /// The changes in the order they run, each with its card. A new table
    /// runs one `CREATE TABLE` with every column, then its indexes and keys.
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
        let mut cards: Vec<&Card> = self
            .cards
            .iter()
            .filter(|card| self.new_table.is_none() || !is_column(card))
            .collect();
        cards.sort_by_key(|card| card.pending.rank());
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
                Pending::AddForeignKey { key, .. } => {
                    SchemaChange::AddForeignKey(self.named_key(key)?)
                }
                Pending::DropForeignKey(key) => SchemaChange::DropForeignKey(key.clone()),
            };
            Some((card.id, change))
        }));
        changes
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
            for key in card.pending.keys_mut() {
                if let Some((_, read)) = now_read.iter().find(|(was, _)| was == key) {
                    *key = read.clone();
                }
            }
        }
    }

    /// Takes in the structure read again, and keeps each card that still
    /// fits it: an edit or delete of a column, index or key the table still
    /// has as it was, a move, index or key whose columns are there, and every
    /// new column.
    pub fn rebase(&mut self, details: &TableDetails) {
        if self.new_table.is_some() {
            return;
        }
        self.read = details.columns.iter().map(ColumnDef::from).collect();
        self.indexes = details.indexes.clone();
        self.foreign_keys = details.foreign_keys.clone();
        let cards = std::mem::take(&mut self.cards);
        self.cards = cards
            .into_iter()
            .filter(|card| match &card.pending {
                Pending::AlterColumn { from, .. } | Pending::DropColumn(from) => {
                    self.read.contains(from)
                }
                Pending::DropIndex(index) => self.indexes.contains(index),
                Pending::DropForeignKey(key) => self.foreign_keys.contains(key),
                Pending::MoveColumn { .. } => true,
                Pending::AddColumn(_)
                | Pending::AddIndex { .. }
                | Pending::AddForeignKey { .. } => true,
            })
            .collect();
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

    fn push(&mut self, pending: Pending) -> CardId {
        let id = CardId(self.next);
        self.next += 1;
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

    /// `key` with our columns' names as they will be.
    fn named_key(&self, key: &NewForeignKey) -> Option<ForeignKey> {
        Some(ForeignKey {
            name: key.name.clone(),
            columns: key
                .columns
                .iter()
                .map(|(ours, theirs)| {
                    Some(ForeignKeyColumn {
                        column: self.name_of(ours)?,
                        referenced_column: theirs.clone(),
                    })
                })
                .collect::<Option<_>>()?,
            referenced_table: key.referenced_table.clone(),
            on_delete: key.on_delete,
            on_update: key.on_update,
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
                SchemaChange::DropForeignKey(_) => "drop key",
                SchemaChange::AddIndex { .. } => "add index",
                SchemaChange::DropIndex(_) => "drop index",
            })
            .collect()
    }

    #[test]
    fn an_edit_is_one_card_per_column_and_undoing_it_by_hand_drops_it() {
        let mut draft = Draft::of(&orders());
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
    fn a_new_column_is_edited_in_its_card_and_deleting_it_drops_the_card() {
        let mut draft = Draft::of(&orders());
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
        let mut draft = Draft::of(&orders());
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
        let mut draft = Draft::of(&orders());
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
        let mut draft = Draft::of(&orders());
        draft.edit_column(&read("note"), |c| c.nullable = false);
        draft.drop_index("orders_customer_idx");
        let index_card = draft.dropped_index("orders_customer_idx").unwrap();
        draft.undo(index_card);
        assert_eq!(kinds(&draft), ["alter"]);
        assert_eq!(draft.dropped_index("orders_customer_idx"), None);
    }

    #[test]
    fn dropping_an_added_index_or_key_takes_it_back() {
        let mut draft = Draft::of(&orders());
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
    fn a_changed_key_is_a_delete_and_an_add_that_go_together() {
        let mut draft = Draft::of(&orders());
        let read_key = KeyRef::Read("orders_customer_fk".into());
        let [(at, key)] = draft.keys_on(&read("customer_id")).try_into().unwrap();
        assert_eq!(at, read_key);
        assert_eq!(key.columns, [(read("customer_id"), "id".to_string())]);

        // An edit that changes nothing is no change.
        assert_eq!(draft.edit_foreign_key(&read_key, |_| {}), read_key);
        assert!(draft.is_empty());

        let cascade = |key: &mut NewForeignKey| key.on_delete = ReferentialAction::Cascade;
        let changed = draft.edit_foreign_key(&read_key, cascade);
        assert_eq!(kinds(&draft), ["drop key", "add key"]);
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
        // The delete runs before a type change of the column, the add after.
        draft.edit_column(&read("customer_id"), |c| c.data_type = "uuid".into());
        assert_eq!(kinds(&draft), ["drop key", "alter", "add key"]);
        draft.edit_column(&read("customer_id"), |c| c.data_type = "bigint".into());

        // Undo on either card takes both back.
        for (card, _) in draft.changes() {
            let mut undone = draft.clone();
            undone.undo(card);
            assert!(undone.is_empty(), "{card:?}");
        }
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

    #[test]
    fn a_composite_key_is_on_each_of_its_columns() {
        let mut details = orders();
        details.foreign_keys[0].columns.push(ForeignKeyColumn {
            column: "note".into(),
            referenced_column: "region".into(),
        });
        let mut draft = Draft::of(&details);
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
        let mut draft = Draft::of(&orders());
        draft.edit_column(&read("note"), |c| c.comment = Some("ran".into()));
        let alter = draft.cards()[0].id;
        draft.delete_column(&read("customer_id"));
        draft.add_column(ColumnDef::new("extra", "text"));
        draft.drop_index("orders_customer_idx");
        // The alter ran; the rest did not.
        draft.applied(&[alter]);
        let mut details = orders();
        details.columns[2].comment = Some("ran".into());
        draft.rebase(&details);
        assert_eq!(kinds(&draft), ["drop index", "drop", "add"]);
        assert_eq!(draft.columns()[2].column.comment.as_deref(), Some("ran"));

        // Someone dropped the index meanwhile: its delete goes.
        details.indexes.clear();
        draft.rebase(&details);
        assert_eq!(kinds(&draft), ["drop", "add"]);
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
        let mut draft = Draft::of(&orders());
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
        let mut draft = Draft::of(&orders());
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
        let mut draft = Draft::of(&orders());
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
        draft.rebase(&details);
        assert_eq!(
            added(&draft),
            [
                ("zone_idx".to_string(), vec!["zone_id".into()]),
                ("remark_fk".to_string(), vec!["remark".into()]),
            ]
        );

        // Someone dropped `zone_id` meanwhile: its index goes.
        details.columns.pop();
        draft.rebase(&details);
        assert_eq!(kinds(&draft), ["add key"]);

        // Once a new table exists, its index names the column the table has.
        let mut table = Draft::new_table(ColumnDef::new("id", "bigint"));
        let id = ColumnKey::New(CardId(1));
        table.add_index("t_idx".into(), vec![id], true);
        table.applied(&[CardId::CREATE_TABLE]);
        table.rebase(&TableDetails {
            columns: vec![info("id", "bigint", true)],
            primary_key: Vec::new(),
            foreign_keys: Vec::new(),
            indexes: Vec::new(),
            estimated_rows: None,
            kind: TableKind::Table,
        });
        assert_eq!(added(&table), [("t_idx".to_string(), vec!["id".into()])]);
    }
}
