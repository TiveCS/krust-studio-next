//! The popover beside a cell of the Columns list, or under Add index. One is
//! open at a time, and [`Content`] says which. It reads and changes the
//! draft through the Structure view, and holds no copy of what is pending.

use gpui_kit::base::{Align, Placement, Positioner};
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::*;
use krust_core::sql::{
    ColumnDefault, Dialect, IndexInfo, NamedType, TableKind,
    ddl::draft::{ColumnKey, ColumnState, KeyRef},
};

use super::{
    COMMENT, DEFAULT, FOREIGN_KEY, KEY, NAME, Structure, TYPE,
    add_index::{AddIndex, AddIndexEvent, Offered},
    candidates::{Asking, Candidate, candidates},
    key_details::{KeyDetails, OpenPair},
    options::{self, KeyChoice, KeyKind},
    pick_list::{PickEvent, PickList, PickOption},
    words::{column_list, index_name},
};
use crate::{shell::tree::Load, theme::Palette};

/// The gap between the cell and the popover.
const GAP: Pixels = px(4.);
const WINDOW_MARGIN: Pixels = px(8.);
/// A popover opens below its cell when this fits there.
const WANTED_ROOM: Pixels = px(330.);

actions!(structure_popover, [ClosePopover]);

pub fn init(cx: &mut App) {
    for context in ["StructurePopover", "StructurePopover > Input"] {
        cx.bind_keys([KeyBinding::new("escape", ClosePopover, Some(context))]);
    }
}

/// What the popover hangs on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum At {
    /// This column's cell, in this column of the list.
    Cell(ColumnKey, usize),
    AddIndex,
}

/// A list, and what the view does with its picks.
pub struct Picker<T: 'static> {
    pub list: Entity<PickList<T>>,
    _events: Subscription,
}

pub enum Content {
    Type(Picker<String>),
    Default(Picker<Option<ColumnDefault>>),
    Key(Picker<KeyChoice>),
    /// What the column can point at.
    KeySearch(Picker<Candidate>),
    /// The column is in several keys: which one to open.
    Keys(Picker<KeyRef>),
    KeyDetails(Box<KeyDetails>),
    Index {
        card: Entity<AddIndex>,
        _events: Subscription,
    },
}

impl Content {
    fn width(&self) -> Pixels {
        match self {
            Self::Type(_) | Self::Default(_) | Self::Key(_) => px(320.),
            Self::KeySearch(_) | Self::Keys(_) | Self::KeyDetails(_) => px(460.),
            Self::Index { .. } => px(384.),
        }
    }

    fn focus(&self, window: &mut Window, cx: &mut App) {
        match self {
            Self::Type(picker) => focus(&picker.list, window, cx),
            Self::Default(picker) => focus(&picker.list, window, cx),
            Self::Key(picker) => focus(&picker.list, window, cx),
            Self::KeySearch(picker) => focus(&picker.list, window, cx),
            Self::Keys(picker) => focus(&picker.list, window, cx),
            Self::KeyDetails(details) => details.focus(window, cx),
            Self::Index { card, .. } => card.update(cx, |card, cx| card.focus(window, cx)),
        }
    }
}

pub struct Popover {
    pub at: At,
    pub content: Content,
    /// Where `at` was drawn last.
    pub anchor: Option<Bounds<Pixels>>,
}

/// The database's own types, for the Type list.
pub type NamedTypes = Option<Load<Vec<NamedType>>>;

impl Structure {
    /// Whether the popover is open on `at`.
    pub(super) fn popover_at(&self, at: &At) -> bool {
        self.popover.as_ref().is_some_and(|open| open.at == *at)
    }

    /// Wires the picks of `list` to the view.
    pub(super) fn picker<T: Clone + 'static>(
        list: Entity<PickList<T>>,
        window: &mut Window,
        cx: &mut Context<Self>,
        picked: impl Fn(&mut Self, &PickEvent<T>, &mut Window, &mut Context<Self>) + 'static,
    ) -> Picker<T> {
        let events = cx.subscribe_in(&list, window, move |this, _, event, window, cx| {
            picked(this, event, window, cx)
        });
        Picker {
            list,
            _events: events,
        }
    }

    /// Opens the popover of `column`'s cell in list column `col`, or gives
    /// the keyboard back to it when it is open there.
    pub(super) fn open_popover(
        &mut self,
        column: &ColumnKey,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_held() {
            return cx.notify();
        }
        let at = At::Cell(column.clone(), col);
        if let Some(open) = self.popover.as_ref().filter(|open| open.at == at) {
            open.content.focus(window, cx);
            return;
        }
        self.commit_edit(window, cx);
        self.close_popover(window, cx);
        let content = match col {
            TYPE => self.type_content(column, window, cx),
            DEFAULT => self.default_content(column, window, cx),
            KEY => Some(self.key_content(column, window, cx)),
            FOREIGN_KEY => Some(self.foreign_key_content(column, window, cx)),
            _ => None,
        };
        if let Some(content) = content {
            self.show(at, content, window, cx);
        }
    }

    /// Shows `content` at `at`. It keeps its place when the popover was open
    /// there.
    pub(super) fn show(
        &mut self,
        at: At,
        content: Content,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let anchor = self
            .popover
            .take()
            .filter(|open| open.at == at)
            .and_then(|open| open.anchor);
        content.focus(window, cx);
        let hung = match &at {
            At::Cell(column, col) => Some((column.clone(), *col)),
            At::AddIndex => None,
        };
        self.columns.update(cx, |list, cx| {
            list.delegate_mut().hung = hung;
            cx.notify();
        });
        self.popover = Some(Popover {
            at,
            content,
            anchor,
        });
        cx.notify();
    }

    /// Replaces what the open popover shows.
    pub(super) fn swap(&mut self, content: Content, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.popover.as_ref().map(|open| open.at.clone()) {
            self.show(at, content, window, cx);
        }
    }

    /// Closes the popover, and gives the keyboard to the list.
    pub(super) fn close_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.popover.is_none() {
            return;
        }
        self.commit_key_name(window, cx);
        self.drop_popover(cx);
        window.focus(&self.rows_focus(cx), cx);
    }

    pub(super) fn drop_popover(&mut self, cx: &mut Context<Self>) {
        self.popover = None;
        self.columns.update(cx, |list, cx| {
            list.delegate_mut().hung = None;
            cx.notify();
        });
        cx.notify();
    }

    /// Notes where `at` is drawn. The frame that finds out is drawn already,
    /// so another one follows it.
    pub(super) fn set_anchor(
        &mut self,
        at: &At,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(open) = &mut self.popover
            && open.at == *at
            && open.anchor != Some(bounds)
        {
            open.anchor = Some(bounds);
            cx.defer_in(window, |_, _, cx| cx.notify());
        }
    }

    fn type_content(
        &mut self,
        column: &ColumnKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Content> {
        self.load_named_types(cx);
        let options = self.type_options(column, cx)?;
        let list = cx.new(|cx| {
            PickList::new("structure-type", "Type", options, cx)
                .searchable("Search or type a type", window, cx)
                .free()
                .mono()
        });
        let column = column.clone();
        Some(Content::Type(Self::picker(
            list,
            window,
            cx,
            move |this, event, window, cx| {
                match event {
                    PickEvent::Picked(sql) | PickEvent::Typed(sql) => {
                        let label = format!("edit type of {}", this.column_name(&column));
                        this.step(label, |draft| {
                            draft.edit_column(&column, |column| column.data_type = sql.clone())
                        });
                    }
                    PickEvent::Close => {}
                }
                this.close_popover(window, cx);
                this.refresh(cx);
            },
        )))
    }

    fn type_options(&self, column: &ColumnKey, cx: &App) -> Option<Vec<PickOption<String>>> {
        let named = match &self.named_types {
            Some(Load::Ready(named)) => named.as_slice(),
            _ => &[],
        };
        let shown = self
            .sql_tree
            .as_ref()
            .map(|tree| tree.read(cx).visible_schemas())
            .unwrap_or_default();
        let current = self.draft.column(column)?.data_type;
        let dialect = self.driver.dialect();
        Some(options::types(&current, dialect, named, &shown))
    }

    /// Reads the database's own types once, for the open Type list and the
    /// ones after it.
    fn load_named_types(&mut self, cx: &mut Context<Self>) {
        if self.driver.dialect() != Dialect::Postgres
            || matches!(self.named_types, Some(Load::Ready(_) | Load::Loading))
        {
            return;
        }
        self.named_types = Some(Load::Loading);
        let driver = self.driver.clone();
        let reading = krust_core::spawn(async move { driver.named_types().await });
        cx.spawn(async move |this, cx| {
            let result = reading.await;
            this.update(cx, |this, cx| {
                // The built-in types are still there to pick, and the next
                // open asks again.
                this.named_types = Some(match result {
                    Ok(Ok(named)) => Load::Ready(named),
                    Ok(Err(error)) => Load::Failed(error.to_string().into()),
                    Err(error) => Load::Failed(error.to_string().into()),
                });
                if let Some(Popover {
                    at: At::Cell(column, _),
                    content: Content::Type(picker),
                    ..
                }) = &this.popover
                    && let Some(options) = this.type_options(column, cx)
                {
                    picker
                        .list
                        .clone()
                        .update(cx, |list, cx| list.set_options(options, cx));
                }
            })
            .ok();
        })
        .detach();
    }

    fn default_content(
        &mut self,
        column: &ColumnKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Content> {
        let def = self.draft.column(column)?;
        let dialect = self.driver.dialect();
        let no_auto =
            options::no_auto_increment(dialect, self.leads_a_key(column), self.counts_up(column));
        let options = options::defaults(&def, dialect, no_auto);
        let list = cx.new(|cx| {
            PickList::new("structure-default", "Default", options, cx)
                .searchable("Value or expression", window, cx)
                .free()
                .mono()
        });
        let column = column.clone();
        Some(Content::Default(Self::picker(
            list,
            window,
            cx,
            move |this, event, window, cx| {
                let default = match event {
                    PickEvent::Picked(default) => Some(default.clone()),
                    PickEvent::Typed(text) => Some(super::words::parse_default(text)),
                    PickEvent::Close => None,
                };
                if let Some(default) = default {
                    let label = format!("edit default of {}", this.column_name(&column));
                    this.step(label, |draft| {
                        draft.edit_column(&column, |column| {
                            // Both stores number a NOT NULL column only.
                            if default == Some(ColumnDefault::AutoIncrement) {
                                column.nullable = false;
                            }
                            column.default = default;
                        })
                    });
                }
                this.close_popover(window, cx);
                this.refresh(cx);
            },
        )))
    }

    /// Whether `column` is the first column of a key or index that exists
    /// when its default changes.
    fn leads_a_key(&self, column: &ColumnKey) -> bool {
        match column {
            _ if self.draft.is_new_table() => self.draft.in_primary_key(column),
            ColumnKey::Read(read) => self
                .draft
                .indexes()
                .iter()
                .filter(|index| self.draft.dropped_index(&index.name).is_none())
                .any(|index| index.columns.first() == Some(read)),
            ColumnKey::New(_) => false,
        }
    }

    /// Whether another column numbers the rows.
    fn counts_up(&self, column: &ColumnKey) -> bool {
        self.draft.columns().iter().any(|other| {
            other.key != *column
                && other.state != ColumnState::Deleted
                && other.column.default == Some(ColumnDefault::AutoIncrement)
        })
    }

    /// What the Key cell of `column` says: as the draft has it, and as read.
    pub(super) fn key_kinds(&self, column: &ColumnKey) -> (Option<KeyKind>, Option<KeyKind>) {
        let primary = self
            .draft
            .in_primary_key(column)
            .then_some(KeyKind::Primary);
        let indexes = self.draft.indexes();
        let (kept, read) = match column {
            ColumnKey::Read(name) => {
                let kept = indexes
                    .iter()
                    .filter(|index| self.draft.dropped_index(&index.name).is_none());
                (KeyKind::of(name, kept), KeyKind::of(name, indexes.iter()))
            }
            ColumnKey::New(_) => (None, None),
        };
        let name = self.column_name(column);
        let added = self.draft.added_indexes();
        let added = KeyKind::of(&name, added.iter().map(|(_, index)| index));
        let now = [primary, kept, added]
            .into_iter()
            .flatten()
            .min_by_key(|kind| *kind as u8);
        (now, read)
    }

    fn key_content(
        &mut self,
        column: &ColumnKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Content {
        let ours = [self.column_name(column)];
        let added = self
            .draft
            .added_indexes()
            .into_iter()
            .map(|(_, index)| index);
        let read = self.draft.indexes().iter();
        let read = read.filter(|index| {
            matches!(column, ColumnKey::Read(name) if index.columns == [name.as_str()])
                && !index.primary
                && self.draft.dropped_index(&index.name).is_none()
        });
        let alone: Vec<IndexInfo> = added
            .filter(|index| index.columns == ours)
            .chain(read.cloned())
            .collect();
        let has = |unique| alone.iter().any(|index| index.unique == unique);
        let options = options::keys(has(false), has(true));
        let list = cx.new(|cx| PickList::new("structure-key", "Key", options, cx));
        let column = column.clone();
        Content::Key(Self::picker(
            list,
            window,
            cx,
            move |this, event, window, cx| match event {
                PickEvent::Picked(KeyChoice::MoreColumns) => {
                    let content = this.index_content(Some(column.clone()), window, cx);
                    this.swap(content, window, cx);
                }
                PickEvent::Picked(choice) => {
                    this.index_column(&column, *choice == KeyChoice::Unique, cx);
                    this.close_popover(window, cx);
                    this.refresh(cx);
                }
                PickEvent::Typed(_) | PickEvent::Close => this.close_popover(window, cx),
            },
        ))
    }

    /// Drafts an index over `column` alone, in place of one the draft
    /// already has over it.
    fn index_column(&mut self, column: &ColumnKey, unique: bool, cx: &App) {
        let ours = self.column_name(column);
        let drafted: Vec<String> = self
            .draft
            .added_indexes()
            .into_iter()
            .filter(|(_, index)| index.columns == [ours.as_str()])
            .map(|(_, index)| index.name)
            .collect();
        let mut taken = self.index_names();
        taken.retain(|name| !drafted.contains(name));
        let name = index_name(&self.name_now(cx), &[&ours], unique, &taken);
        self.step(format!("add index {name}"), |draft| {
            for drafted in &drafted {
                draft.drop_index(drafted);
            }
            draft.add_index(name.clone(), vec![column.clone()], unique);
        });
    }

    /// The names of the indexes that the table has and the draft adds.
    fn index_names(&self) -> Vec<String> {
        let read = self.draft.indexes().iter().map(|index| index.name.clone());
        let added = self.draft.added_indexes().into_iter();
        read.chain(added.map(|(_, index)| index.name)).collect()
    }

    /// Add index, with `first` as its first column.
    fn index_content(
        &mut self,
        first: Option<ColumnKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Content {
        let table = self.name_now(cx);
        let (taken, offered) = (self.index_names(), self.live_columns());
        let card = cx.new(|cx| AddIndex::new(table, taken, offered, first, window, cx));
        let events = cx.subscribe_in(
            &card,
            window,
            |this, _, event: &AddIndexEvent, window, cx| {
                if let AddIndexEvent::Add {
                    name,
                    columns,
                    unique,
                } = event
                {
                    this.step(format!("add index {name}"), |draft| {
                        draft.add_index(name.clone(), columns.clone(), *unique)
                    });
                }
                this.close_popover(window, cx);
                this.refresh(cx);
            },
        );
        Content::Index {
            card,
            _events: events,
        }
    }

    /// Opens Add index under its button, or closes it.
    pub(super) fn toggle_add_index(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_held() {
            return cx.notify();
        }
        let open = self.popover_at(&At::AddIndex);
        self.commit_edit(window, cx);
        self.close_popover(window, cx);
        if !open {
            let content = self.index_content(None, window, cx);
            self.show(At::AddIndex, content, window, cx);
        }
    }

    /// The columns that are not deleted, in list order.
    pub(super) fn live_columns(&self) -> Vec<Offered> {
        self.draft
            .columns()
            .into_iter()
            .filter(|column| column.state != ColumnState::Deleted)
            .map(|column| Offered {
                key: column.key,
                name: column.column.name,
                data_type: column.column.data_type,
            })
            .collect()
    }

    /// The column's key, a choice between its keys, or the search for what
    /// it can point at.
    fn foreign_key_content(
        &mut self,
        column: &ColumnKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Content {
        let keys = self.draft.keys_on(column);
        match keys.as_slice() {
            [] => self.key_search(column, None, window, cx),
            [(key, _)] => Content::KeyDetails(self.key_details(Some(key.clone()), window, cx)),
            _ => {
                let schema = &self.table.schema;
                let options = keys
                    .iter()
                    .map(|(at, key)| {
                        let table = super::words::table_name(&key.referenced_table, schema);
                        let theirs = column_list(key.columns.iter().map(|(_, theirs)| theirs));
                        PickOption::new(format!("{table}.{theirs}"), at.clone())
                            .note(key.name.clone(), false)
                    })
                    .collect();
                let list =
                    cx.new(|cx| PickList::new("structure-keys", "Foreign keys", options, cx));
                Content::Keys(Self::picker(
                    list,
                    window,
                    cx,
                    |this, event, window, cx| match event {
                        PickEvent::Picked(key) => {
                            let details = this.key_details(Some(key.clone()), window, cx);
                            this.swap(Content::KeyDetails(details), window, cx);
                        }
                        PickEvent::Typed(_) | PickEvent::Close => this.close_popover(window, cx),
                    },
                ))
            }
        }
    }

    /// The search over the keys that `column` can point at. A pick changes
    /// the key `changes`, or drafts one.
    pub(super) fn key_search(
        &mut self,
        column: &ColumnKey,
        changes: Option<KeyRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Content {
        self.load_catalog(cx);
        let (options, status) = self.candidate_options(column, cx);
        let list = cx.new(|cx| {
            let mut list = PickList::new("structure-fk", "Foreign key", options, cx)
                .searchable("Search table.column", window, cx)
                .count(|count| match count {
                    1 => "1 PRIMARY KEY or UNIQUE column".to_owned(),
                    count => format!("{count} PRIMARY KEY or UNIQUE columns"),
                });
            list.set_status(status, cx);
            list
        });
        let column = column.clone();
        Content::KeySearch(Self::picker(
            list,
            window,
            cx,
            move |this, event, window, cx| match event {
                PickEvent::Picked(candidate) => {
                    this.point_at(&column, candidate, changes.clone(), window, cx)
                }
                PickEvent::Typed(_) => {}
                PickEvent::Close => match &changes {
                    Some(key) => {
                        let details = this.key_details(Some(key.clone()), window, cx);
                        this.swap(Content::KeyDetails(details), window, cx);
                    }
                    None => this.close_popover(window, cx),
                },
            },
        ))
    }

    /// The options of the foreign key search, and what stands under them
    /// while the catalog is read.
    fn candidate_options(
        &self,
        column: &ColumnKey,
        cx: &App,
    ) -> (Vec<PickOption<Candidate>>, Option<SharedString>) {
        let (Some(tree), Some(def)) = (&self.sql_tree, self.draft.column(column)) else {
            return (Vec::new(), None);
        };
        let catalog = tree.read(cx).catalog();
        let asking = Asking {
            table: &self.table,
            column: &def.name,
            data_type: &def.data_type,
            dialect: self.driver.dialect(),
        };
        let options = candidates(&asking, catalog.tables)
            .into_iter()
            .map(|candidate| {
                PickOption::new(candidate.label(), candidate.clone())
                    .note(candidate.note(&def.data_type), candidate.mismatch)
            })
            .collect();
        let status = match catalog.failed {
            Some(error) => Some(error),
            None => catalog.loading.then(|| "Reading tables…".into()),
        };
        (options, status)
    }

    /// The tree read more tables, or forgot some that changed: the open
    /// search lists them, once they are read again.
    pub(super) fn sync_candidates(&mut self, cx: &mut Context<Self>) {
        let Some(Popover {
            at: At::Cell(column, _),
            content: Content::KeySearch(picker),
            ..
        }) = &self.popover
        else {
            return;
        };
        let tree = self.sql_tree.as_ref().map(|tree| tree.read(cx));
        if tree.is_some_and(|tree| tree.catalog().unread) {
            self.load_catalog(cx);
        }
        let (options, status) = self.candidate_options(column, cx);
        picker.list.clone().update(cx, |list, cx| {
            list.set_options(options, cx);
            list.set_status(status, cx);
        });
    }

    /// Points `column` at `candidate`: drafts a key, or changes the key
    /// `changes`. A key of several columns fills our other columns by name,
    /// and waits in the popover for the ones no name fits.
    fn point_at(
        &mut self,
        column: &ColumnKey,
        candidate: &Candidate,
        changes: Option<KeyRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pairs = self.pairs_for(column, candidate);
        let mut details = self.key_details(changes, window, cx);
        details.point_at(candidate.table.clone(), pairs);
        self.swap(Content::KeyDetails(details), window, cx);
        self.join_open_pairs(window, cx);
    }

    /// Our column for each column of `candidate`: `column` in its place, and
    /// the columns named like the others, such as `region` or
    /// `warehouse_region` beside `warehouse_id`.
    fn pairs_for(&self, column: &ColumnKey, candidate: &Candidate) -> Vec<OpenPair> {
        let live = self.live_columns();
        let asking = self.column_name(column).to_lowercase();
        let place = candidate.columns[candidate.place].0.to_lowercase();
        let prefix = asking.strip_suffix(&place).unwrap_or_default();
        let mut used = vec![column.clone()];
        candidate
            .columns
            .iter()
            .enumerate()
            .map(|(at, (theirs, _))| {
                let ours = if at == candidate.place {
                    Some(column.clone())
                } else {
                    let theirs = theirs.to_lowercase();
                    [format!("{prefix}{theirs}"), theirs]
                        .iter()
                        .find_map(|name| {
                            live.iter().find(|ours| {
                                ours.name.to_lowercase() == *name && !used.contains(&ours.key)
                            })
                        })
                        .map(|ours| ours.key.clone())
                };
                used.extend(ours.clone());
                OpenPair {
                    ours,
                    theirs: Some(theirs.clone()),
                }
            })
            .collect()
    }

    /// The popover, once its place is known.
    pub(super) fn render_popover(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(open) = &self.popover else {
            return Vec::new();
        };
        let Some(anchor) = open.anchor else {
            return Vec::new();
        };
        let palette = Palette::of(cx);
        let (side, room) = side(anchor, window.viewport_size());
        let body = match &open.content {
            Content::Type(picker) => fitted(&picker.list, room, cx),
            Content::Default(picker) => fitted(&picker.list, room, cx),
            Content::Key(picker) => fitted(&picker.list, room, cx),
            Content::KeySearch(picker) => fitted(&picker.list, room, cx),
            Content::Keys(picker) => fitted(&picker.list, room, cx),
            Content::KeyDetails(details) => self.render_key_details(open, details, &palette, cx),
            Content::Index { card, .. } => {
                card.update(cx, |card, cx| card.set_room(room, cx));
                card.clone().into_any_element()
            }
        };
        let details = match &open.content {
            Content::KeyDetails(details) => Some(details),
            _ => None,
        };
        let panel = surface(&palette, cx)
            .id("structure-popover")
            .test_support()
            .key_context("StructurePopover")
            .w(open.content.width())
            .max_h(room)
            .overflow_y_scroll()
            .on_action(cx.listener(|this, _: &ClosePopover, window, cx| {
                this.forget_key_name(window, cx);
                this.close_popover(window, cx)
            }))
            .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                this.press_outside(event, window, cx)
            }))
            .child(body)
            .into_any_element();
        let menu = details.and_then(|details| self.render_key_menu(details, window, &palette, cx));
        [Some(hang(anchor, side, panel, 1)), menu]
            .into_iter()
            .flatten()
            .collect()
    }

    /// A press outside closes the popover, except on its own cell or button,
    /// whose click answers, and on a menu it opened, which reaches past it.
    fn press_outside(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.popover else {
            return;
        };
        let own = open
            .anchor
            .is_some_and(|anchor| anchor.contains(&event.position));
        let menu = matches!(&open.content, Content::KeyDetails(details) if details.choosing());
        if !own && !menu {
            self.close_popover(window, cx);
        }
    }

    /// Whether the cells in list column `col` can change, by what the object
    /// is. A view has no columns of its own, only Postgres renames and
    /// comments them, and only a table has foreign keys.
    pub(super) fn offers(&self, col: usize) -> bool {
        match (self.details.kind, col) {
            (TableKind::Table, _) => true,
            (TableKind::View | TableKind::MaterializedView, NAME | COMMENT) => {
                self.driver.dialect() == Dialect::Postgres
            }
            (TableKind::ForeignTable, col) => ![KEY, FOREIGN_KEY].contains(&col),
            (TableKind::MaterializedView, KEY) => true,
            (TableKind::MaterializedView | TableKind::View, _) => false,
        }
    }
}

/// Gives the keyboard to `list`.
pub(super) fn focus<T: Clone + 'static>(
    list: &Entity<PickList<T>>,
    window: &mut Window,
    cx: &mut App,
) {
    list.update(cx, |list, cx| list.focus(window, cx));
}

/// `list`, no taller than `room`.
fn fitted<T: Clone + 'static>(
    list: &Entity<PickList<T>>,
    room: Pixels,
    cx: &mut Context<Structure>,
) -> AnyElement {
    list.update(cx, |list, _| list.set_room(room));
    list.clone().into_any_element()
}

/// The box that a popover and its menus are drawn on.
pub(super) fn surface(palette: &Palette, cx: &App) -> Div {
    v_flex()
        .p_2()
        .bg(cx.theme().popover)
        .border_1()
        .border_color(palette.border)
        .rounded(px(8.))
        .shadow_lg()
        .text_size(px(13.))
        .text_color(palette.text)
}

/// `panel` on `side` of `anchor`, inside the window.
pub(super) fn hang(
    anchor: Bounds<Pixels>,
    side: Placement,
    panel: AnyElement,
    priority: usize,
) -> AnyElement {
    deferred(
        Positioner::side(anchor)
            .placement(side)
            .align(Align::Start)
            .offset(GAP)
            .margin(WINDOW_MARGIN)
            .occlude()
            .child(panel),
    )
    .with_priority(priority)
    .into_any_element()
}

/// The side of `anchor` to open on, and the height it has there: below,
/// unless a popover needs more and there is more above. Both hold while a
/// search changes how many rows show.
pub(super) fn side(anchor: Bounds<Pixels>, viewport: Size<Pixels>) -> (Placement, Pixels) {
    let below = viewport.height - WINDOW_MARGIN - anchor.bottom() - GAP;
    let above = anchor.top() - WINDOW_MARGIN - GAP;
    if below >= WANTED_ROOM || below >= above {
        (Placement::Bottom, below)
    } else {
        (Placement::Top, above)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Bounds, base::Placement, point, px, size};

    use super::side;

    #[test]
    fn a_popover_opens_where_it_has_room() {
        let cell = |top: f32| Bounds::new(point(px(400.), px(top)), size(px(196.), px(28.)));
        let window = size(px(1440.), px(900.));
        assert_eq!(side(cell(100.), window), (Placement::Bottom, px(760.)));
        assert_eq!(side(cell(800.), window), (Placement::Top, px(788.)));
        // Too low for either: the roomier side.
        let low = size(px(900.), px(400.));
        assert_eq!(side(cell(120.), low), (Placement::Bottom, px(240.)));
        assert_eq!(side(cell(260.), low).0, Placement::Top);
    }
}
