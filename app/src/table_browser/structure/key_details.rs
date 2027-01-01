//! The foreign key popover once the key is there: its column pairs, the two
//! rules, the constraint's name, the rows without a match, and the way to
//! the other table. Every change goes into the draft at once. What the
//! popover holds itself is only the pairs that still lack a column, which
//! no key can have.

use std::sync::Arc;

use gpui_kit::base::{ElementExt as _, FocusTrapElement as _};
use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::sql::{
    ForeignKey, KeyOptions, ReferentialAction, SqlDriver, TableRef,
    ddl::draft::{CardId, ColumnKey, KeyRef, NewForeignKey},
};

use super::{
    Structure,
    candidates::same_type,
    pick_list::{PickEvent, PickList, PickOption},
    popover::{At, Content, Picker, Popover, focus, hang, side, surface},
    words::{free_name, new_name, rows, rule_help, table_name},
};
use crate::theme::{Palette, lucide};

actions!(key_details, [PrevControl, NextControl]);

pub fn init(cx: &mut App) {
    for context in ["KeyDetails", "KeyDetails > Input"] {
        cx.bind_keys([
            KeyBinding::new("up", PrevControl, Some(context)),
            KeyBinding::new("down", NextControl, Some(context)),
        ]);
    }
}

/// What is known about the rows a new key would refuse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
    /// The column or the table does not exist yet.
    NothingToCheck,
    /// On Production: waits for "Check data".
    NotChecked,
    Checking,
    /// This many rows have a value their table lacks.
    Unmatched(u64),
    Failed(SharedString),
}

/// Counts the rows of `table` that `key` would refuse.
fn count(
    driver: Arc<dyn SqlDriver>,
    table: TableRef,
    key: ForeignKey,
) -> impl Future<Output = Check> {
    let counting = krust_core::spawn(async move { driver.count_unmatched(&table, &key).await });
    async move {
        match counting.await {
            Ok(Ok(count)) => Check::Unmatched(count),
            Ok(Err(error)) => Check::Failed(error.to_string().into()),
            Err(error) => Check::Failed(error.to_string().into()),
        }
    }
}

/// A pair of the key that may still lack a column.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenPair {
    pub ours: Option<ColumnKey>,
    pub theirs: Option<String>,
}

/// A control of the popover that opens a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuAt {
    OnDelete,
    OnUpdate,
    /// Our column of this pair.
    Ours(usize),
    /// Their column of this pair.
    Theirs(usize),
}

#[derive(Clone)]
enum MenuPick {
    Rule(ReferentialAction),
    Ours(ColumnKey),
    Theirs(String),
}

struct KeyMenu {
    at: MenuAt,
    picker: Picker<MenuPick>,
    /// Where its control was drawn last.
    anchor: Option<Bounds<Pixels>>,
    /// What had the keyboard when it opened.
    back: Option<FocusHandle>,
}

pub struct KeyDetails {
    /// The key it shows. `None` while a new key of several columns lacks
    /// one of ours.
    key: Option<KeyRef>,
    /// The table that `open` points at, when it is not the key's: the key
    /// moves there once every open pair has both columns.
    table: Option<TableRef>,
    open: Vec<OpenPair>,
    name: Entity<InputState>,
    menu: Option<KeyMenu>,
    focus_handle: FocusHandle,
    _naming: Subscription,
}

impl KeyDetails {
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus_handle, cx);
    }

    /// Whether one of its lists is open.
    pub fn choosing(&self) -> bool {
        self.menu.is_some()
    }

    /// Starts over with `pairs` into `table`.
    pub fn point_at(&mut self, table: TableRef, pairs: Vec<OpenPair>) {
        self.table = Some(table);
        self.open = pairs;
    }
}

impl Structure {
    pub(super) fn key_details(
        &mut self,
        key: Option<KeyRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Box<KeyDetails> {
        let name = key.as_ref().and_then(|key| self.draft.foreign_key(key));
        let name = name.map(|key| key.name).unwrap_or_default();
        let name = cx.new(|cx| InputState::new(window, cx).default_value(name));
        let naming = cx.subscribe_in(&name, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.commit_key_name(window, cx);
            }
        });
        Box::new(KeyDetails {
            key,
            table: None,
            open: Vec::new(),
            name,
            menu: None,
            focus_handle: cx.focus_handle(),
            _naming: naming,
        })
    }

    /// The open foreign key popover and the column it hangs on.
    fn details(&self) -> Option<(&ColumnKey, &KeyDetails)> {
        match &self.popover {
            Some(Popover {
                at: At::Cell(column, _),
                content: Content::KeyDetails(details),
                ..
            }) => Some((column, details)),
            _ => None,
        }
    }

    fn details_mut(&mut self) -> Option<&mut KeyDetails> {
        match &mut self.popover {
            Some(Popover {
                content: Content::KeyDetails(details),
                ..
            }) => Some(details),
            _ => None,
        }
    }

    /// The key of `details` as the draft has it.
    fn key_of(&self, details: &KeyDetails) -> Option<NewForeignKey> {
        self.draft.foreign_key(details.key.as_ref()?)
    }

    /// The table that the shown pairs point at.
    fn theirs(&self, details: &KeyDetails) -> Option<TableRef> {
        details
            .table
            .clone()
            .or_else(|| Some(self.key_of(details)?.referenced_table))
    }

    /// The pairs on screen, and how many of them the key has.
    fn pairs(&self, details: &KeyDetails) -> (Vec<OpenPair>, usize) {
        let key = self.key_of(details).filter(|_| details.table.is_none());
        let mut pairs: Vec<OpenPair> = key
            .into_iter()
            .flat_map(|key| key.columns)
            .map(|(ours, theirs)| OpenPair {
                ours: Some(ours),
                theirs: Some(theirs),
            })
            .collect();
        let whole = pairs.len();
        pairs.extend(details.open.iter().cloned());
        (pairs, whole)
    }

    /// The name krust gives a key over `columns`.
    fn made_up_key_name(&self, columns: &[(ColumnKey, String)], cx: &App) -> String {
        let table = self.name_now(cx);
        let ours: Vec<String> = columns
            .iter()
            .map(|(ours, _)| self.column_name(ours))
            .collect();
        let mut parts = vec![table.as_str()];
        parts.extend(ours.iter().map(String::as_str));
        parts.push("fkey");
        new_name(&parts)
    }

    /// The names of the keys the table will have, without `key`'s.
    fn other_key_names(&self, key: Option<&KeyRef>) -> Vec<String> {
        let read = self.draft.foreign_keys().iter();
        let read = read.map(|key| KeyRef::Read(key.name.clone()));
        let added = self.draft.added_keys().into_iter();
        read.chain(added.map(|(id, _)| KeyRef::New(id)))
            .filter(|other| Some(other) != key)
            .filter_map(|other| Some(self.draft.foreign_key(&other)?.name))
            .collect()
    }

    /// Changes the shown key with `edit`, as one step of undo. A name that
    /// krust made up follows the columns.
    fn change_key(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut NewForeignKey),
    ) {
        let Some((_, details)) = self.details() else {
            return;
        };
        let (Some(at), Some(was)) = (details.key.clone(), self.key_of(details)) else {
            return;
        };
        let mut now = was.clone();
        edit(&mut now);
        if now.name == was.name
            && now.columns != was.columns
            && was.name == self.made_up_key_name(&was.columns, cx)
        {
            let name = self.made_up_key_name(&now.columns, cx);
            now.name = free_name(name, &self.other_key_names(Some(&at)));
        }
        if now == was {
            return;
        }
        let recount = now.columns != was.columns || now.referenced_table != was.referenced_table;
        let checked = self.check_of(&at).cloned();
        let label = format!("change foreign key {}", was.name);
        let changed = self.step(label, |draft| draft.edit_foreign_key(&at, |key| *key = now));
        let Some(key) = changed else {
            return;
        };
        self.show_key(key.clone(), window, cx);
        match (&key, checked) {
            (KeyRef::New(id), Some(check)) if !recount => {
                self.checks.insert(*id, check);
            }
            _ => self.recheck(&key, cx),
        }
        self.refresh(cx);
    }

    /// Shows `key` in the open popover.
    fn show_key(&mut self, key: KeyRef, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.draft.foreign_key(&key).map(|key| key.name);
        if let Some(details) = self.details_mut() {
            details.key = Some(key);
            details.name.clone().update(cx, |input, cx| {
                input.set_value(name.unwrap_or_default(), window, cx)
            });
        }
    }

    /// Moves the open pairs into the key once each has both columns: drafts
    /// the key, or changes it.
    pub(super) fn join_open_pairs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let Some((_, details)) = self.details() else {
            return;
        };
        let pairs: Option<Vec<(ColumnKey, String)>> = details
            .open
            .iter()
            .map(|pair| Some((pair.ours.clone()?, pair.theirs.clone()?)))
            .collect();
        let Some(pairs) = pairs.filter(|pairs| !pairs.is_empty()) else {
            return;
        };
        let (key, table) = (details.key.clone(), details.table.clone());
        if let Some(details) = self.details_mut() {
            details.open.clear();
            details.table = None;
        }
        match (key, table) {
            (Some(_), Some(table)) => self.change_key(window, cx, |key| {
                key.columns = pairs;
                key.referenced_table = table;
            }),
            (Some(_), None) => self.change_key(window, cx, |key| key.columns.extend(pairs)),
            (None, Some(referenced_table)) => {
                let name = self.made_up_key_name(&pairs, cx);
                let name = free_name(name, &self.other_key_names(None));
                let key = NewForeignKey {
                    name: name.clone(),
                    columns: pairs,
                    referenced_table,
                    on_delete: ReferentialAction::NoAction,
                    on_update: ReferentialAction::NoAction,
                    options: KeyOptions::default(),
                };
                let added = self.step(format!("add foreign key {name}"), |draft| {
                    draft.add_foreign_key(key)
                });
                let Some(id) = added else {
                    return;
                };
                self.show_key(KeyRef::New(id), window, cx);
                self.recheck(&KeyRef::New(id), cx);
                self.refresh(cx);
            }
            (None, None) => {}
        }
    }

    /// Writes the name in the popover's input to the key. An empty one goes
    /// back to the key's.
    pub(super) fn commit_key_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, details)) = self.details() else {
            return;
        };
        let Some(key) = self.key_of(details) else {
            return;
        };
        let input = details.name.clone();
        let typed = input.read(cx).value().trim().to_owned();
        if typed.is_empty() {
            input.update(cx, |input, cx| input.set_value(key.name, window, cx));
        } else if typed != key.name {
            self.change_key(window, cx, |key| key.name = typed);
        }
    }

    /// Escape in the name's input takes back what was typed.
    pub(super) fn forget_key_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, details)) = self.details() else {
            return;
        };
        let input = details.name.clone();
        if input.read(cx).focus_handle(cx).is_focused(window)
            && let Some(key) = self.key_of(details)
        {
            input.update(cx, |input, cx| input.set_value(key.name, window, cx));
        }
    }

    /// Changes the shown pair `at`.
    fn set_pair(
        &mut self,
        at: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
        set: impl FnOnce(&mut OpenPair),
    ) {
        let Some((_, details)) = self.details() else {
            return;
        };
        let (mut pairs, whole) = self.pairs(details);
        let Some(pair) = pairs.get_mut(at) else {
            return;
        };
        let was = pair.theirs.clone();
        set(pair);
        let (ours, theirs) = (pair.ours.clone(), pair.theirs.clone());
        // Their column belongs to one pair: the pair that had it takes this
        // one's.
        if theirs != was {
            for (other, pair) in pairs.iter_mut().enumerate() {
                if other != at && pair.theirs == theirs {
                    pair.theirs = was.clone();
                }
            }
        }
        // A new pair takes their column of the same name.
        if theirs.is_none()
            && let Some(ours) = ours
        {
            let name = self.column_name(&ours);
            let same = self
                .their_columns(cx)
                .into_iter()
                .map(|(theirs, _)| theirs)
                .find(|theirs| {
                    theirs.eq_ignore_ascii_case(&name)
                        && !pairs
                            .iter()
                            .any(|pair| pair.theirs.as_ref() == Some(theirs))
                });
            pairs[at].theirs = same;
        }
        let lacks_theirs = pairs[at].theirs.is_none();
        // A pair of the key lost its column to one that had none. The key
        // stays as it is until every pair is whole again.
        if pairs[..whole].iter().any(|pair| pair.theirs.is_none()) {
            let table = self.theirs(details);
            if let Some(details) = self.details_mut() {
                details.table = table;
                details.open = pairs;
            }
            cx.notify();
            return;
        }
        let open = pairs.split_off(whole);
        if let Some(details) = self.details_mut() {
            details.open = open;
        }
        let columns: Vec<(ColumnKey, String)> = pairs
            .into_iter()
            .filter_map(|pair| Some((pair.ours?, pair.theirs?)))
            .collect();
        if whole > 0 {
            self.change_key(window, cx, |key| key.columns = columns);
        }
        self.join_open_pairs(window, cx);
        if lacks_theirs {
            self.toggle_menu(MenuAt::Theirs(at), window, cx);
        }
    }

    /// Adds a pair and asks for our column of it.
    fn add_pair(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_catalog(cx);
        let Some((_, details)) = self.details() else {
            return;
        };
        let at = self.pairs(details).0.len();
        if let Some(details) = self.details_mut() {
            details.open.push(OpenPair::default());
        }
        self.toggle_menu(MenuAt::Ours(at), window, cx);
    }

    fn remove_pair(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, details)) = self.details() else {
            return;
        };
        let whole = self.pairs(details).1;
        if at < whole {
            self.change_key(window, cx, |key| {
                key.columns.remove(at);
            });
        } else if let Some(details) = self.details_mut() {
            details.open.remove(at - whole);
        }
        self.join_open_pairs(window, cx);
    }

    fn remove_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, details)) = self.details() else {
            return;
        };
        if let (Some(at), Some(key)) = (details.key.clone(), self.key_of(details)) {
            self.step(format!("delete foreign key {}", key.name), |draft| {
                draft.remove_foreign_key(&at)
            });
        }
        self.close_popover(window, cx);
        self.refresh(cx);
    }

    pub(super) fn load_catalog(&self, cx: &mut Context<Self>) {
        if let Some(tree) = &self.sql_tree {
            tree.update(cx, |tree, cx| tree.load_visible_columns(cx));
        }
    }

    /// The columns of the other table with their types, as far as the
    /// catalog is read; or else the ones the pairs name.
    fn their_columns(&self, cx: &App) -> Vec<(String, String)> {
        let Some((_, details)) = self.details() else {
            return Vec::new();
        };
        let Some(theirs) = self.theirs(details) else {
            return Vec::new();
        };
        let tree = self.sql_tree.as_ref().map(|tree| tree.read(cx));
        let read = tree.and_then(|tree| {
            let mut tables = tree.catalog().tables.into_iter();
            tables.find(|table| table.schema == theirs.schema && table.name == theirs.name)
        });
        match read {
            Some(table) => table
                .columns
                .iter()
                .map(|info| (info.column.name.clone(), info.column.db_type.clone()))
                .collect(),
            None => {
                let pairs = self.pairs(details).0.into_iter();
                pairs
                    .filter_map(|pair| Some((pair.theirs?, String::new())))
                    .collect()
            }
        }
    }

    /// Opens the list of control `at`, or closes it.
    fn toggle_menu(&mut self, at: MenuAt, window: &mut Window, cx: &mut Context<Self>) {
        let open = self
            .details()
            .and_then(|(_, details)| details.menu.as_ref())
            .is_some_and(|menu| menu.at == at);
        self.close_menu(window, cx);
        if open {
            return;
        }
        let (id, title, options) = match at {
            MenuAt::OnDelete => ("structure-key-rule", "ON DELETE", self.rule_options(true)),
            MenuAt::OnUpdate => ("structure-key-rule", "ON UPDATE", self.rule_options(false)),
            MenuAt::Ours(pair) => ("structure-key-column", "Our column", self.our_options(pair)),
            MenuAt::Theirs(pair) => {
                self.load_catalog(cx);
                (
                    "structure-key-column",
                    "Referenced column",
                    self.their_options(pair, cx),
                )
            }
        };
        let searches = matches!(at, MenuAt::Ours(_) | MenuAt::Theirs(_));
        let list = cx.new(|cx| {
            let list = PickList::new(id, title, options, cx);
            let list = if searches {
                list.searchable("Search columns", window, cx)
            } else {
                list
            };
            list.at_current()
        });
        let picker = Self::picker(list, window, cx, move |this, event, window, cx| {
            this.close_menu(window, cx);
            let PickEvent::Picked(pick) = event else {
                return;
            };
            match (at, pick.clone()) {
                (MenuAt::OnDelete, MenuPick::Rule(rule)) => {
                    this.change_key(window, cx, |key| key.on_delete = rule)
                }
                (MenuAt::OnUpdate, MenuPick::Rule(rule)) => {
                    this.change_key(window, cx, |key| key.on_update = rule)
                }
                (MenuAt::Ours(pair), MenuPick::Ours(ours)) => {
                    this.set_pair(pair, window, cx, |pair| pair.ours = Some(ours))
                }
                (MenuAt::Theirs(pair), MenuPick::Theirs(theirs)) => {
                    this.set_pair(pair, window, cx, |pair| pair.theirs = Some(theirs))
                }
                _ => {}
            }
        });
        let back = window.focused(cx);
        focus(&picker.list, window, cx);
        if let Some(details) = self.details_mut() {
            details.menu = Some(KeyMenu {
                at,
                picker,
                anchor: None,
                back,
            });
        }
        cx.notify();
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(details) = self.details_mut() else {
            return;
        };
        if let Some(menu) = details.menu.take() {
            let back = menu.back.unwrap_or_else(|| details.focus_handle.clone());
            window.focus(&back, cx);
            cx.notify();
        }
    }

    fn rule_options(&self, delete: bool) -> Vec<PickOption<MenuPick>> {
        let Some(key) = self.details().and_then(|(_, details)| self.key_of(details)) else {
            return Vec::new();
        };
        let not_null = key
            .columns
            .iter()
            .filter_map(|(ours, _)| self.draft.column(ours))
            .any(|column| !column.nullable);
        let now = if delete { key.on_delete } else { key.on_update };
        let dialect = self.driver.dialect();
        dialect
            .referential_actions()
            .iter()
            .map(|&rule| {
                let off = rule == ReferentialAction::SetNull && not_null;
                let option = PickOption::new(rule.sql(), MenuPick::Rule(rule))
                    .help(rule_help(rule, delete, dialect))
                    .disabled(off.then_some("FK column is NOT NULL"));
                option.current(rule == now)
            })
            .collect()
    }

    /// Our columns that no other pair has.
    fn our_options(&self, at: usize) -> Vec<PickOption<MenuPick>> {
        let Some((_, details)) = self.details() else {
            return Vec::new();
        };
        let (pairs, _) = self.pairs(details);
        let now = pairs.get(at).and_then(|pair| pair.ours.clone());
        self.live_columns()
            .into_iter()
            .filter(|ours| {
                now.as_ref() == Some(&ours.key)
                    || !pairs
                        .iter()
                        .any(|pair| pair.ours.as_ref() == Some(&ours.key))
            })
            .map(|ours| {
                let current = now.as_ref() == Some(&ours.key);
                PickOption::new(ours.name, MenuPick::Ours(ours.key))
                    .note(ours.data_type, false)
                    .current(current)
            })
            .collect()
    }

    fn their_options(&self, at: usize, cx: &App) -> Vec<PickOption<MenuPick>> {
        let Some((_, details)) = self.details() else {
            return Vec::new();
        };
        let (pairs, _) = self.pairs(details);
        let now = pairs.get(at).and_then(|pair| pair.theirs.clone());
        self.their_columns(cx)
            .into_iter()
            .map(|(name, data_type)| {
                let current = now.as_ref() == Some(&name);
                PickOption::new(name.clone(), MenuPick::Theirs(name))
                    .note(data_type, false)
                    .current(current)
            })
            .collect()
    }

    /// The tree read more tables: an open list of their columns shows them.
    pub(super) fn sync_their_columns(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self
            .details()
            .and_then(|(_, details)| details.menu.as_ref())
        else {
            return;
        };
        let MenuAt::Theirs(pair) = menu.at else {
            return;
        };
        let list = menu.picker.list.clone();
        let options = self.their_options(pair, cx);
        list.update(cx, |list, cx| list.set_options(options, cx));
    }

    /// What is known about the rows card `id`'s new key would refuse.
    pub fn check(&self, id: CardId) -> Option<&Check> {
        self.checks.get(&id)
    }

    fn check_of(&self, key: &KeyRef) -> Option<&Check> {
        match key {
            KeyRef::New(id) => self.check(*id),
            KeyRef::Read(_) => None,
        }
    }

    /// Counts again after a change of the key's ends, at once unless on
    /// Production. A key with a new column has nothing to count, and neither
    /// has one with the ends it was read with: its rows match already.
    fn recheck(&mut self, key: &KeyRef, cx: &mut Context<Self>) {
        let KeyRef::New(id) = key else {
            return;
        };
        let countable = self.draft.key_over_what_is_there(*id).is_some_and(|key| {
            self.draft.key_as_read(*id).is_none_or(|read| {
                (&read.columns, &read.referenced_table) != (&key.columns, &key.referenced_table)
            })
        });
        let (_, production) = self.owner.name_and_production(cx);
        match (countable, production) {
            (true, false) => self.check_key(*id, cx),
            (true, true) => {
                self.checks.insert(*id, Check::NotChecked);
            }
            (false, _) => {
                self.checks.insert(*id, Check::NothingToCheck);
            }
        }
        cx.notify();
    }

    /// Counts the rows card `id`'s new key would refuse.
    pub(super) fn check_key(&mut self, id: CardId, cx: &mut Context<Self>) {
        let Some(key) = self.draft.key_over_what_is_there(id) else {
            return;
        };
        self.checks.insert(id, Check::Checking);
        let counting = count(self.driver.clone(), self.table.clone(), key.clone());
        cx.spawn(async move |this, cx| {
            let check = counting.await;
            this.update(cx, |this, cx| {
                // A later change of the key has its own count.
                let same = this.draft.key_over_what_is_there(id).is_none_or(|now| {
                    now.columns == key.columns && now.referenced_table == key.referenced_table
                });
                if same {
                    this.checks.insert(id, check);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Opens a query tab that lists the rows the shown key would refuse.
    fn show_unmatched(&mut self, cx: &mut Context<Self>) {
        let Some(KeyRef::New(id)) = self.details().and_then(|(_, details)| details.key.clone())
        else {
            return;
        };
        let Some(key) = self.draft.key_over_what_is_there(id) else {
            return;
        };
        let sql = self.driver.dialect().select_unmatched(&self.table, &key);
        self.parent
            .update(cx, |parent, cx| parent.show_sql(format!("{sql};"), cx))
            .ok();
    }

    /// "Types differ" for each pair whose two columns have different types.
    fn mismatches(&self, pairs: &[OpenPair], cx: &App) -> Vec<String> {
        let theirs = self.their_columns(cx);
        let dialect = self.driver.dialect();
        pairs
            .iter()
            .filter_map(|pair| {
                let ours = self.draft.column(pair.ours.as_ref()?)?;
                let name = pair.theirs.as_ref()?;
                let (_, their_type) = theirs.iter().find(|(theirs, _)| theirs == name)?;
                if their_type.is_empty() || same_type(dialect, &ours.data_type, their_type) {
                    return None;
                }
                Some(if pairs.len() == 1 {
                    format!("Types differ: {} and {their_type}", ours.data_type)
                } else {
                    format!(
                        "Types differ: {} {} and {name} {their_type}",
                        ours.name, ours.data_type
                    )
                })
            })
            .collect()
    }

    /// Down and Up go through the controls, and stop at the ends.
    fn step_control(&mut self, next: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, details)) = self.details() else {
            return;
        };
        let panel = details.focus_handle.clone();
        let from = window.focused(cx);
        if next {
            window.focus_next(cx);
        } else {
            window.focus_prev(cx);
        }
        if !panel.contains_focused(window, cx)
            && let Some(from) = from
        {
            window.focus(&from, cx);
        }
    }

    /// A control that opens the list `at`.
    fn render_choice(
        &self,
        id: impl Into<ElementId>,
        at: MenuAt,
        label: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let open = self
            .details()
            .and_then(|(_, details)| details.menu.as_ref())
            .is_some_and(|menu| menu.at == at);
        let this = cx.entity().downgrade();
        div()
            .flex_1()
            .min_w_0()
            .child(
                choice(id, label).on_click(
                    cx.listener(move |this, _, window, cx| this.toggle_menu(at, window, cx)),
                ),
            )
            .when(open, |control| {
                control.on_prepaint(move |bounds, window, cx| {
                    this.update(cx, |this, cx| this.set_menu_anchor(bounds, window, cx))
                        .ok();
                })
            })
    }

    fn set_menu_anchor(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(menu) = self.details_mut().and_then(|details| details.menu.as_mut())
            && menu.anchor != Some(bounds)
        {
            menu.anchor = Some(bounds);
            cx.defer_in(window, |_, _, cx| cx.notify());
        }
    }

    /// The open list of a control, once its place is known.
    pub(super) fn render_key_menu(
        &self,
        details: &KeyDetails,
        window: &Window,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = details.menu.as_ref()?;
        let anchor = menu.anchor?;
        let (side, room) = side(anchor, window.viewport_size());
        menu.picker.list.update(cx, |list, _| list.set_room(room));
        let rule = matches!(menu.at, MenuAt::OnDelete | MenuAt::OnUpdate);
        let panel = surface(palette, cx)
            .id("structure-key-menu")
            .test_support()
            .w(px(if rule { 520. } else { 320. }))
            .on_mouse_down_out(
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    // A click on its own control closes it there.
                    if !anchor.contains(&event.position) {
                        this.close_menu(window, cx);
                    }
                }),
            )
            .child(menu.picker.list.clone())
            .into_any_element();
        Some(hang(anchor, side, panel, 2))
    }

    pub(super) fn render_key_details(
        &self,
        open: &Popover,
        details: &KeyDetails,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (At::Cell(column, _), Some(theirs)) = (&open.at, self.theirs(details)) else {
            return Empty.into_any_element();
        };
        let (pairs, whole) = self.pairs(details);
        let key = self.key_of(details).filter(|_| details.table.is_none());
        let shown = SharedString::from(table_name(&theirs, &self.table.schema));
        let rows: Vec<AnyElement> = pairs
            .iter()
            .enumerate()
            .map(|(at, pair)| self.render_pair(at, pair, column, &theirs, palette, cx))
            .collect();
        let mismatches = self.mismatches(&pairs, cx);
        let differ = !mismatches.is_empty();
        let body = v_flex()
            .id("structure-key-details")
            .test_support()
            .role(Role::Dialog)
            .aria_label("Foreign key")
            .w_full()
            .p(px(6.))
            .gap(px(10.))
            .child(
                Label::new("REFERENCES")
                    .id("structure-key-references")
                    .text_size(px(11.))
                    .text_color(palette.muted),
            )
            .child(v_flex().gap_2().children(rows))
            .child(
                h_flex().child(
                    Button::new("structure-key-add-pair")
                        .ghost()
                        .xsmall()
                        .icon(lucide("plus"))
                        .label("Add column pair")
                        .on_click(cx.listener(|this, _, window, cx| this.add_pair(window, cx))),
                ),
            )
            .children(mismatches.into_iter().enumerate().map(|(at, mismatch)| {
                h_flex()
                    .id(("structure-key-mismatch", at))
                    .test_support()
                    .aria_label(SharedString::from(mismatch.clone()))
                    .gap_1()
                    .text_size(px(12.))
                    .text_color(palette.warning)
                    .child(lucide("triangle-alert").size(px(13.)))
                    .child(mismatch)
            }))
            .when_some(key, |body, key| {
                body.child(
                    h_flex()
                        .gap_2()
                        .child(self.render_choice(
                            "structure-key-on-delete",
                            MenuAt::OnDelete,
                            format!("ON DELETE {}", key.on_delete.sql()),
                            cx,
                        ))
                        .child(self.render_choice(
                            "structure-key-on-update",
                            MenuAt::OnUpdate,
                            format!("ON UPDATE {}", key.on_update.sql()),
                            cx,
                        )),
                )
                .child(
                    Input::new(&details.name)
                        .id("structure-key-name")
                        .small()
                        .suffix(
                            div()
                                .text_size(px(11.))
                                .text_color(palette.muted)
                                .child("CONSTRAINT"),
                        ),
                )
            })
            .children(
                details
                    .key
                    .as_ref()
                    .filter(|_| whole == pairs.len())
                    .and_then(|key| self.check_of(key))
                    // The server cannot compare the two types either.
                    .filter(|check| !(differ && matches!(check, Check::Failed(_))))
                    .and_then(|check| self.render_check(check, &shown, palette, cx)),
            )
            .child(
                h_flex()
                    .pt_2()
                    .border_t_1()
                    .border_color(palette.border)
                    .justify_between()
                    .child(
                        Button::new("structure-key-open")
                            .ghost()
                            .small()
                            .label(format!("Open {shown}"))
                            .child(lucide("arrow-up-right").size(px(12.)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_popover(window, cx);
                                this.open_table(theirs.clone(), cx);
                            })),
                    )
                    .when(details.key.is_some(), |footer| {
                        footer.child(
                            Button::new("structure-key-remove")
                                .ghost()
                                .small()
                                .label("Remove foreign key")
                                .text_color(palette.muted)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.remove_key(window, cx)),
                                ),
                        )
                    }),
            );
        div()
            .key_context("KeyDetails")
            .on_action(
                cx.listener(|this, _: &PrevControl, window, cx| {
                    this.step_control(false, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &NextControl, window, cx| {
                    this.step_control(true, window, cx)
                }),
            )
            .child(body)
            .focus_trap("structure-key-trap", &details.focus_handle)
            .into_any_element()
    }

    /// `customer_zone_id → public.zones.id ▾`. The pair of the popover's own
    /// column keeps that column, and its other end searches all tables; the
    /// other pairs pick a column on each side.
    fn render_pair(
        &self,
        at: usize,
        pair: &OpenPair,
        column: &ColumnKey,
        theirs: &TableRef,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let own = pair.ours.as_ref() == Some(column);
        let name = |pair: &OpenPair| pair.ours.as_ref().map(|ours| self.column_name(ours));
        let pick = || "Pick a column".to_owned();
        let row = h_flex()
            .id(("structure-key-pair", at))
            .w_full()
            .gap_2()
            .child(if own {
                div()
                    .min_w_0()
                    .max_w(relative(0.45))
                    .truncate()
                    .child(name(pair).unwrap_or_default())
                    .into_any_element()
            } else {
                self.render_choice(
                    ("structure-key-ours", at),
                    MenuAt::Ours(at),
                    name(pair).unwrap_or_else(pick),
                    cx,
                )
                .into_any_element()
            })
            .child(div().flex_none().text_color(palette.muted).child("→"));
        if let (true, Some(their_column)) = (own, &pair.theirs) {
            let target = format!("{}.{}.{}", theirs.schema, theirs.name, their_column);
            return row
                .child(div().flex_1().min_w_0().child(
                    choice("structure-key-target", target).on_click(cx.listener(
                        |this, _, window, cx| {
                            let Some((column, details)) = this.details() else {
                                return;
                            };
                            let (column, key) = (column.clone(), details.key.clone());
                            // The button takes no focus, so the name's input
                            // goes without a blur.
                            this.commit_key_name(window, cx);
                            let key = this.details().map_or(key, |(_, now)| now.key.clone());
                            let search = this.key_search(&column, key, window, cx);
                            this.swap(search, window, cx);
                        },
                    )),
                ))
                .into_any_element();
        }
        row.child(self.render_choice(
            ("structure-key-theirs", at),
            MenuAt::Theirs(at),
            pair.theirs.clone().unwrap_or_else(pick),
            cx,
        ))
        .when(!own, |row| {
            row.child(
                Button::new(("structure-key-remove-pair", at))
                    .ghost()
                    .xsmall()
                    .icon(lucide("x"))
                    .accessibility_label("Remove column pair")
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.remove_pair(at, window, cx)),
                    ),
            )
        })
        .into_any_element()
    }

    /// The rows the key would refuse, and the way to see them.
    fn render_check(
        &self,
        check: &Check,
        theirs: &str,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (text, color) = match check {
            Check::NothingToCheck => return None,
            Check::NotChecked => ("Not checked yet".to_owned(), palette.muted),
            Check::Checking => ("Checking…".to_owned(), palette.muted),
            Check::Unmatched(0) => (
                format!("Every row has a match in {theirs}"),
                palette.success,
            ),
            Check::Unmatched(count) => (
                format!(
                    "{} {} no match in {theirs}",
                    rows(*count),
                    if *count == 1 { "has" } else { "have" }
                ),
                palette.warning,
            ),
            Check::Failed(error) => (error.to_string(), palette.danger),
        };
        let button = match check {
            Check::NotChecked => Some(
                Button::new("structure-key-check")
                    .ghost()
                    .xsmall()
                    .label("Check data")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let key = this.details().and_then(|(_, details)| details.key.clone());
                        if let Some(KeyRef::New(id)) = key {
                            this.check_key(id, cx);
                        }
                    })),
            ),
            Check::Unmatched(count) if *count > 0 => Some(
                Button::new("structure-key-show-rows")
                    .ghost()
                    .xsmall()
                    .label(format!("Show {}", rows(*count)))
                    .child(lucide("arrow-up-right").size(px(12.)))
                    .on_click(cx.listener(|this, _, _, cx| this.show_unmatched(cx))),
            ),
            _ => None,
        };
        Some(
            h_flex()
                .gap_2()
                .justify_between()
                .child(
                    div()
                        .id("structure-key-check-result")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(SharedString::from(text.clone()))
                        .min_w_0()
                        .text_size(px(12.))
                        .child(Label::new(text).text_color(color)),
                )
                .children(button)
                .into_any_element(),
        )
    }
}

/// A button that reads as a dropdown and fills its place.
fn choice(id: impl Into<ElementId>, label: String) -> Button {
    Button::new(id)
        .outline()
        .small()
        .w_full()
        .label(label)
        .dropdown_caret(true)
}
