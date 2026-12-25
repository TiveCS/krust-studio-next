//! The Add foreign key card above "Points to other tables": our columns,
//! their table (searched across every schema, the ones the first column
//! names first), their columns (their primary key unless picked), and the
//! two rules. A key of several columns is several pairs of our column and
//! their column; picking a table whose primary key has several columns
//! offers a pair for each. Before the key is added the card counts the rows
//! whose values have no match in their table; on a Production connection
//! the count waits for "Check data". "Add to changes" turns it into a draft
//! card.

use std::sync::Arc;

use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::sql::{
    ColumnInfo, ForeignKey, ForeignKeyColumn, ReferentialAction, SqlDriver, TableDetails,
    TableKind, TableRef,
    ddl::draft::{ColumnKey, NewForeignKey},
};

use super::words::{names_match, new_name, rows, table_name};
use crate::{
    shell::tree::{Load, ObjectTree},
    theme::{Palette, lucide},
};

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
pub fn count(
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

/// What the card asks of the Structure view.
pub enum AddKeyEvent {
    Add {
        key: NewForeignKey,
        check: Check,
    },
    /// Opens a query tab that lists the rows with no match.
    ShowRows(String),
    Cancel,
}

/// A column of ours the key can use.
#[derive(Clone)]
pub struct OurColumn {
    pub key: ColumnKey,
    /// Its name now.
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    /// The server has it under this name, so its rows can be counted.
    pub exists: bool,
}

/// The table the key points at.
struct Theirs {
    table: TableRef,
    columns: Load<Vec<ColumnInfo>>,
    primary_key: Vec<String>,
}

/// One column of the key: ours, by its place in the offered columns, and
/// the column of theirs it points at.
#[derive(Clone, Default)]
struct Pair {
    ours: Option<usize>,
    theirs: Option<String>,
}

pub struct AddKey {
    driver: Arc<dyn SqlDriver>,
    table: TableRef,
    production: bool,
    columns: Vec<OurColumn>,
    /// The key's columns in key order; never empty.
    pairs: Vec<Pair>,
    search: Entity<InputState>,
    /// Every table on the connection, read when the card opens.
    tables: Load<Vec<TableRef>>,
    /// The primary key type of the tables our first column names, for
    /// ranking.
    key_types: Vec<(TableRef, Option<String>)>,
    theirs: Option<Theirs>,
    on_delete: ReferentialAction,
    on_update: ReferentialAction,
    check: Check,
    _tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<AddKeyEvent> for AddKey {}

impl AddKey {
    pub fn new(
        driver: Arc<dyn SqlDriver>,
        table: TableRef,
        production: bool,
        columns: Vec<OurColumn>,
        sql_tree: Option<Entity<ObjectTree>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search tables"));
        let mut subscriptions = vec![cx.subscribe(&search, |_, _, _: &InputEvent, cx| cx.notify())];
        let mut tasks = Vec::new();
        let initial_tables = if let Some(tree) = sql_tree {
            tree.update(cx, |tree, cx| tree.load_visible_schemas(cx));
            subscriptions.push(cx.observe(&tree, |this, tree, cx| {
                this.sync_tables_from_tree(&tree, cx);
            }));
            tables_from_tree(tree.read(cx), &table.schema)
        } else {
            let reading = {
                let driver = driver.clone();
                let current_schema = table.schema.clone();
                krust_core::spawn(async move {
                    let mut tables = Vec::new();
                    for schema in driver.schemas().await? {
                        for info in driver.tables(&schema).await? {
                            if info.kind == TableKind::Table {
                                tables.push(TableRef::new(&schema, info.name));
                            }
                        }
                    }
                    sort_tables_current_first(&mut tables, &current_schema);
                    Ok::<_, krust_core::sql::SqlError>(tables)
                })
            };
            tasks.push(cx.spawn(async move |this, cx| {
                let result = reading.await;
                this.update(cx, |this, cx| {
                    this.tables = match result {
                        Ok(Ok(tables)) => Load::Ready(tables),
                        Ok(Err(error)) => Load::Failed(error.to_string().into()),
                        Err(error) => Load::Failed(error.to_string().into()),
                    };
                    this.read_key_types(cx);
                    cx.notify();
                })
                .ok();
            }));
            Load::Loading
        };
        let mut card = Self {
            driver,
            table,
            production,
            columns,
            pairs: vec![Pair::default()],
            search,
            tables: initial_tables,
            key_types: Vec::new(),
            theirs: None,
            on_delete: ReferentialAction::NoAction,
            on_update: ReferentialAction::NoAction,
            check: Check::NothingToCheck,
            _tasks: tasks,
            _subscriptions: subscriptions,
        };
        if matches!(card.tables, Load::Ready(_)) {
            card.read_key_types(cx);
        }
        card
    }

    fn sync_tables_from_tree(&mut self, tree: &Entity<ObjectTree>, cx: &mut Context<Self>) {
        let next = tables_from_tree(tree.read(cx), &self.table.schema);
        let became_ready = !matches!(self.tables, Load::Ready(_)) && matches!(next, Load::Ready(_));
        let changed = match (&self.tables, &next) {
            (Load::Ready(a), Load::Ready(b)) => a != b,
            _ => true,
        };
        self.tables = next;
        if became_ready || (changed && matches!(self.tables, Load::Ready(_))) {
            self.read_key_types(cx);
        }
        cx.notify();
    }

    /// Our column of pair `pair`, once picked.
    fn our_column(&self, pair: usize) -> Option<&OurColumn> {
        self.columns.get(self.pairs.get(pair)?.ours?)
    }

    fn pick_ours(&mut self, pair: usize, index: usize, cx: &mut Context<Self>) {
        if let Some(picked) = self.pairs.get_mut(pair) {
            picked.ours = Some(index);
        }
        if pair == 0 {
            self.read_key_types(cx);
        }
        self.recheck(cx);
    }

    /// Adds a pair; its column of theirs is the next column of their
    /// primary key, if it has one.
    fn add_pair(&mut self, cx: &mut Context<Self>) {
        let theirs = self
            .theirs
            .as_ref()
            .and_then(|theirs| theirs.primary_key.get(self.pairs.len()).cloned());
        self.pairs.push(Pair { ours: None, theirs });
        self.recheck(cx);
    }

    fn remove_pair(&mut self, pair: usize, cx: &mut Context<Self>) {
        if self.pairs.len() > 1 && pair < self.pairs.len() {
            self.pairs.remove(pair);
            self.recheck(cx);
        }
    }

    /// Reads the primary key type of each table our first column names, so
    /// the ones with the same type come first.
    fn read_key_types(&mut self, cx: &mut Context<Self>) {
        let (Some(ours), Load::Ready(tables)) = (self.our_column(0), &self.tables) else {
            return;
        };
        let named: Vec<TableRef> = tables
            .iter()
            .filter(|table| names_match(&ours.name, &table.name))
            .filter(|table| !self.key_types.iter().any(|(known, _)| known == *table))
            .take(8)
            .cloned()
            .collect();
        if named.is_empty() {
            return;
        }
        let driver = self.driver.clone();
        let reading = krust_core::spawn(async move {
            let mut types = Vec::new();
            for table in named {
                let key_type = driver.describe(&table).await.ok().and_then(|details| {
                    let [key] = details.primary_key.as_slice() else {
                        return None;
                    };
                    details
                        .columns
                        .iter()
                        .find(|info| &info.column.name == key)
                        .map(|info| info.column.db_type.to_lowercase())
                });
                types.push((table, key_type));
            }
            types
        });
        self._tasks.push(cx.spawn(async move |this, cx| {
            if let Ok(types) = reading.await {
                this.update(cx, |this, cx| {
                    this.key_types.extend(types);
                    cx.notify();
                })
                .ok();
            }
        }));
    }

    /// The tables to offer for the search text: the ones our first column
    /// names first (same key type before a different one), then this
    /// schema's, then the rest, at most eight.
    fn offered(&self, cx: &App) -> Vec<(TableRef, bool)> {
        let Load::Ready(tables) = &self.tables else {
            return Vec::new();
        };
        let needle = self.search.read(cx).value().trim().to_lowercase();
        let ours = self.our_column(0);
        let our_type = ours.map(|ours| ours.data_type.to_lowercase());
        let mut offered: Vec<(u8, &TableRef)> = tables
            .iter()
            .filter(|table| {
                needle.is_empty()
                    || table_name(table, &self.table.schema)
                        .to_lowercase()
                        .contains(&needle)
            })
            .map(|table| {
                let named = ours.is_some_and(|ours| names_match(&ours.name, &table.name));
                let key_type = self
                    .key_types
                    .iter()
                    .find(|(known, _)| known == table)
                    .and_then(|(_, key_type)| key_type.clone());
                let rank = match (named, key_type == our_type && key_type.is_some()) {
                    (true, true) => 0,
                    (true, false) => 1,
                    _ if table.schema == self.table.schema => 2,
                    _ => 3,
                };
                (rank, table)
            })
            .collect();
        offered.sort_by(|(a, left), (b, right)| a.cmp(b).then(left.name.cmp(&right.name)));
        offered
            .into_iter()
            .take(8)
            .map(|(rank, table)| (table.clone(), rank < 2))
            .collect()
    }

    fn pick_table(&mut self, table: TableRef, window: &mut Window, cx: &mut Context<Self>) {
        let shown = table_name(&table, &self.table.schema);
        self.search
            .update(cx, |search, cx| search.set_value(shown, window, cx));
        self.theirs = Some(Theirs {
            table: table.clone(),
            columns: Load::Loading,
            primary_key: Vec::new(),
        });
        for pair in &mut self.pairs {
            pair.theirs = None;
        }
        let driver = self.driver.clone();
        let describing = krust_core::spawn(async move { driver.describe(&table).await });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let result = describing.await;
            this.update(cx, |this, cx| {
                if this.theirs.is_none() {
                    return;
                }
                let (columns, primary_key) = match result {
                    Ok(Ok(TableDetails {
                        columns,
                        primary_key,
                        ..
                    })) => {
                        let first = primary_key
                            .first()
                            .or_else(|| columns.first().map(|info| &info.column.name))
                            .cloned();
                        this.pair_with_key(first, &primary_key);
                        (Load::Ready(columns), primary_key)
                    }
                    Ok(Err(error)) => (Load::Failed(error.to_string().into()), Vec::new()),
                    Err(error) => (Load::Failed(error.to_string().into()), Vec::new()),
                };
                if let Some(theirs) = &mut this.theirs {
                    theirs.columns = columns;
                    theirs.primary_key = primary_key;
                }
                this.recheck(cx);
            })
            .ok();
        }));
        self.recheck(cx);
    }

    /// Points each pair at the column of their primary key in its place,
    /// the first pair at `first` when the key has no column there, and adds
    /// a pair for each key column left, with our column of the same name if
    /// there is one.
    fn pair_with_key(&mut self, first: Option<String>, primary_key: &[String]) {
        while self.pairs.len() < primary_key.len() {
            let name = &primary_key[self.pairs.len()];
            let ours = self.columns.iter().position(|ours| &ours.name == name);
            self.pairs.push(Pair { ours, theirs: None });
        }
        for (place, pair) in self.pairs.iter_mut().enumerate() {
            pair.theirs = match place {
                0 => first.clone(),
                _ => primary_key.get(place).cloned(),
            };
        }
    }

    fn pick_their_column(&mut self, pair: usize, column: String, cx: &mut Context<Self>) {
        if let Some(picked) = self.pairs.get_mut(pair) {
            picked.theirs = Some(column);
        }
        self.recheck(cx);
    }

    /// Each pair's column of ours and column of theirs, once every pair has
    /// both.
    fn picked(&self) -> Option<Vec<(&OurColumn, &String)>> {
        (0..self.pairs.len())
            .map(|pair| Some((self.our_column(pair)?, self.pairs[pair].theirs.as_ref()?)))
            .collect()
    }

    /// The key as picked so far, by our columns' names now.
    fn key(&self) -> Option<ForeignKey> {
        let picked = self.picked()?;
        let theirs = self.theirs.as_ref()?;
        let mut name = vec![self.table.name.as_str()];
        name.extend(picked.iter().map(|(ours, _)| ours.name.as_str()));
        name.push("fkey");
        Some(ForeignKey {
            name: new_name(&name),
            columns: picked
                .iter()
                .map(|(ours, theirs)| ForeignKeyColumn {
                    column: ours.name.clone(),
                    referenced_column: (*theirs).clone(),
                })
                .collect(),
            referenced_table: theirs.table.clone(),
            on_delete: self.on_delete,
            on_update: self.on_update,
        })
    }

    /// Counts again after a pick, at once unless on Production. A key with
    /// a column the server does not have yet has nothing to count.
    fn recheck(&mut self, cx: &mut Context<Self>) {
        let exists = self
            .picked()
            .is_some_and(|picked| picked.iter().all(|(ours, _)| ours.exists));
        self.check = match (self.theirs.is_some(), exists) {
            (true, true) if self.production => Check::NotChecked,
            (true, true) => return self.run_check(cx),
            _ => Check::NothingToCheck,
        };
        cx.notify();
    }

    fn run_check(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.key() else {
            return;
        };
        self.check = Check::Checking;
        let counting = count(self.driver.clone(), self.table.clone(), key.clone());
        self._tasks.push(cx.spawn(async move |this, cx| {
            let check = counting.await;
            this.update(cx, |this, cx| {
                // A later pick has its own count.
                if this.key().is_some_and(|now| now.columns == key.columns)
                    && this.theirs.as_ref().map(|theirs| &theirs.table)
                        == Some(&key.referenced_table)
                {
                    this.check = check;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    fn show_rows(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.key() {
            let sql = self.driver.dialect().select_unmatched(&self.table, &key);
            cx.emit(AddKeyEvent::ShowRows(format!("{sql};")));
        }
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let (Some(key), Some(picked)) = (self.key(), self.picked()) else {
            return;
        };
        let check = match &self.check {
            Check::Checking => Check::NotChecked,
            check => check.clone(),
        };
        let key = NewForeignKey {
            name: key.name,
            columns: picked
                .into_iter()
                .map(|(ours, theirs)| (ours.key.clone(), theirs.clone()))
                .collect(),
            referenced_table: key.referenced_table,
            on_delete: key.on_delete,
            on_update: key.on_update,
        };
        cx.emit(AddKeyEvent::Add { key, check });
    }

    /// The type of pair `pair`'s column of theirs, once read.
    fn their_type(&self, pair: usize) -> Option<String> {
        let theirs = self.theirs.as_ref()?;
        let Load::Ready(columns) = &theirs.columns else {
            return None;
        };
        let column = self.pairs.get(pair)?.theirs.as_ref()?;
        columns
            .iter()
            .find(|info| &info.column.name == column)
            .map(|info| info.column.db_type.clone())
    }

    /// "Types differ" for each pair whose two columns have different types.
    fn mismatches(&self) -> Vec<String> {
        (0..self.pairs.len())
            .filter_map(|pair| {
                let ours = self.our_column(pair)?;
                let theirs = self.their_type(pair)?;
                if ours.data_type.eq_ignore_ascii_case(&theirs) {
                    return None;
                }
                Some(match (self.pairs.len(), &self.pairs[pair].theirs) {
                    (1, _) | (_, None) => format!("Types differ: {} and {theirs}", ours.data_type),
                    (_, Some(their_name)) => format!(
                        "Types differ: {} {} and {their_name} {theirs}",
                        ours.name, ours.data_type
                    ),
                })
            })
            .collect()
    }
}

impl Render for AddKey {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let this = cx.entity().downgrade();
        let dialect = self.driver.dialect();
        let mismatches = self.mismatches();
        let picked_text = self
            .theirs
            .as_ref()
            .map(|theirs| table_name(&theirs.table, &self.table.schema));
        let searching = picked_text.as_deref() != Some(self.search.read(cx).value().as_ref());
        let offered = if searching {
            self.offered(cx)
        } else {
            Vec::new()
        };
        let field = |label: &'static str| {
            Label::new(label)
                .id(label)
                .text_size(px(11.))
                .text_color(palette.muted)
        };
        let ours_menu = |pair: usize| {
            let (this, columns) = (this.clone(), self.columns.clone());
            move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                columns.iter().enumerate().fold(
                    menu.scrollable(true).max_h(px(360.)),
                    |menu, (index, column)| {
                        let this = this.clone();
                        menu.item(PopupMenuItem::new(column.name.clone()).on_click(
                            move |_, _, cx| {
                                this.update(cx, |this, cx| this.pick_ours(pair, index, cx))
                                    .ok();
                            },
                        ))
                    },
                )
            }
        };
        let their_columns: Vec<(String, String)> = match self.theirs.as_ref().map(|t| &t.columns) {
            Some(Load::Ready(columns)) => columns
                .iter()
                .map(|info| (info.column.name.clone(), info.column.db_type.clone()))
                .collect(),
            _ => Vec::new(),
        };
        let theirs_menu = |pair: usize| {
            let (this, columns) = (this.clone(), their_columns.clone());
            move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                columns.iter().fold(
                    menu.scrollable(true).max_h(px(360.)),
                    |menu, (name, data_type)| {
                        let (this, name) = (this.clone(), name.clone());
                        menu.item(
                            PopupMenuItem::new(format!("{name}  ·  {data_type}")).on_click(
                                move |_, _, cx| {
                                    this.update(cx, |this, cx| {
                                        this.pick_their_column(pair, name.clone(), cx)
                                    })
                                    .ok();
                                },
                            ),
                        )
                    },
                )
            }
        };
        let several = self.pairs.len() > 1;
        let our_buttons: Vec<AnyElement> = (0..self.pairs.len())
            .map(|pair| {
                Button::new(("structure-key-ours", pair))
                    .outline()
                    .small()
                    .label(match self.our_column(pair) {
                        Some(ours) => format!("{}  ·  {}", ours.name, ours.data_type),
                        None => "Pick a column".to_owned(),
                    })
                    .dropdown_menu(ours_menu(pair))
                    .into_any_element()
            })
            .collect();
        let their_buttons: Vec<AnyElement> = (0..self.pairs.len())
            .map(|pair| {
                let label = match (&self.pairs[pair].theirs, self.their_type(pair)) {
                    (Some(column), Some(data_type)) => format!("{column}  ·  {data_type}"),
                    (Some(column), None) => column.clone(),
                    (None, _) if self.theirs.is_none() => "Pick a table".to_owned(),
                    (None, _) => "Pick a column".to_owned(),
                };
                h_flex()
                    .gap_1()
                    .child(
                        Button::new(("structure-key-their-column", pair))
                            .outline()
                            .small()
                            .disabled(self.theirs.is_none())
                            .label(label)
                            .dropdown_menu(theirs_menu(pair)),
                    )
                    .when(several, |row| {
                        row.child(
                            Button::new(("structure-key-remove-pair", pair))
                                .ghost()
                                .xsmall()
                                .icon(lucide("x"))
                                .tooltip("Remove this pair")
                                .accessibility_label("Remove column pair")
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.remove_pair(pair, cx)),
                                ),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        let any_not_null = self
            .pairs
            .iter()
            .filter_map(|pair| pair.ours.and_then(|i| self.columns.get(i)))
            .any(|col| !col.nullable);
        let rule_menu = |delete: bool| {
            let (this, current) = (
                this.clone(),
                if delete {
                    self.on_delete
                } else {
                    self.on_update
                },
            );
            let actions = dialect.referential_actions();
            move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                actions.iter().fold(menu, |menu, action| {
                    let (this, action) = (this.clone(), *action);
                    let disabled = action == ReferentialAction::SetNull && any_not_null;
                    menu.item(
                        PopupMenuItem::new(action.sql())
                            .checked(action == current)
                            .disabled(disabled)
                            .on_click(move |_, _, cx| {
                                this.update(cx, |this, cx| {
                                    if delete {
                                        this.on_delete = action;
                                    } else {
                                        this.on_update = action;
                                    }
                                    cx.notify();
                                })
                                .ok();
                            }),
                    )
                })
            }
        };
        let column_box = |id: &'static str, label: &'static str, button: AnyElement| {
            v_flex().id(id).gap_1().child(field(label)).child(button)
        };
        let add_pair = Button::new("structure-key-add-pair")
            .ghost()
            .xsmall()
            .icon(lucide("plus"))
            .label("Add column pair")
            .on_click(cx.listener(|this, _, _, cx| this.add_pair(cx)));
        let their_table = picked_text.clone().unwrap_or_default();
        let ready = self.key().is_some();
        v_flex()
            .id("structure-key-card")
            .test_support()
            .m_2()
            .p_3()
            .gap_2()
            .rounded(px(6.))
            .border_1()
            .border_color(palette.accent.opacity(0.6))
            .bg(palette.elevated)
            .child(
                Label::new("New foreign key")
                    .text_color(palette.text)
                    .font_weight(FontWeight::MEDIUM),
            )
            .child(
                h_flex()
                    .gap_3()
                    .items_start()
                    .child(
                        v_flex()
                            .id("structure-key-ours-box")
                            .gap_1()
                            .child(field("Our column"))
                            .children(our_buttons)
                            .child(add_pair),
                    )
                    .child(div().pt(px(20.)).text_color(palette.muted).child("→"))
                    .child(
                        v_flex()
                            .gap_1()
                            .w(px(260.))
                            .child(field("Their table"))
                            .child(
                                Input::new(&self.search)
                                    .id("structure-key-table-search")
                                    .small()
                                    .prefix(
                                        lucide("search").size(px(13.)).text_color(palette.muted),
                                    ),
                            )
                            .when(searching, |column| {
                                column.child(
                                    v_flex()
                                        .id("structure-key-tables")
                                        .test_support()
                                        .gap(px(1.))
                                        .children(match &self.tables {
                                            Load::Loading => vec![
                                                Label::new("Reading tables…")
                                                    .text_size(px(12.))
                                                    .text_color(palette.muted)
                                                    .into_any_element(),
                                            ],
                                            Load::Failed(error) => vec![
                                                Label::new(error.clone())
                                                    .text_size(px(12.))
                                                    .text_color(palette.danger)
                                                    .into_any_element(),
                                            ],
                                            Load::Ready(_) => offered
                                                .iter()
                                                .enumerate()
                                                .map(|(i, (table, named))| {
                                                    let shown =
                                                        table_name(table, &self.table.schema);
                                                    let table = table.clone();
                                                    h_flex()
                                                        .id(("structure-key-table", i))
                                                        .test_support()
                                                        .role(Role::Button)
                                                        .aria_label(SharedString::from(
                                                            shown.clone(),
                                                        ))
                                                        .h(px(24.))
                                                        .px_2()
                                                        .gap_2()
                                                        .rounded(px(4.))
                                                        .cursor_pointer()
                                                        .hover(|row| row.bg(palette.hover))
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .overflow_hidden()
                                                                .whitespace_nowrap()
                                                                .text_ellipsis_middle()
                                                                .text_size(px(13.))
                                                                .child(
                                                                    Label::new(shown)
                                                                        .text_color(palette.text),
                                                                ),
                                                        )
                                                        .when(*named, |row| {
                                                            row.child(
                                                                lucide("sparkles")
                                                                    .size(px(12.))
                                                                    .text_color(palette.accent),
                                                            )
                                                        })
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.pick_table(
                                                                    table.clone(),
                                                                    window,
                                                                    cx,
                                                                )
                                                            },
                                                        ))
                                                        .into_any_element()
                                                })
                                                .collect(),
                                        }),
                                )
                            }),
                    )
                    .child(
                        v_flex()
                            .id("structure-key-their-column-box")
                            .gap_1()
                            .child(field("Their column"))
                            .children(their_buttons),
                    )
                    .child(column_box(
                        "structure-key-on-delete-box",
                        "ON DELETE",
                        Button::new("structure-key-on-delete")
                            .outline()
                            .small()
                            .label(self.on_delete.sql())
                            .dropdown_menu(rule_menu(true))
                            .into_any_element(),
                    ))
                    .child(column_box(
                        "structure-key-on-update-box",
                        "ON UPDATE",
                        Button::new("structure-key-on-update")
                            .outline()
                            .small()
                            .label(self.on_update.sql())
                            .dropdown_menu(rule_menu(false))
                            .into_any_element(),
                    )),
            )
            .children(mismatches.into_iter().enumerate().map(|(i, mismatch)| {
                h_flex()
                    .id(("structure-key-mismatch", i))
                    .test_support()
                    .aria_label(SharedString::from(mismatch.clone()))
                    .gap_1()
                    .text_size(px(12.))
                    .text_color(palette.warning)
                    .child(lucide("triangle-alert").size(px(13.)))
                    .child(mismatch)
            }))
            .child(
                h_flex()
                    .gap_2()
                    .pt_2()
                    .border_t_1()
                    .border_color(palette.border)
                    .child(self.render_check(&their_table, &palette, cx))
                    .child(div().flex_1())
                    .child(
                        Button::new("structure-key-cancel")
                            .ghost()
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(AddKeyEvent::Cancel))),
                    )
                    .child(
                        Button::new("structure-key-add")
                            .primary()
                            .small()
                            .label("Add to changes")
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, _, cx| this.add(cx))),
                    ),
            )
    }
}

impl AddKey {
    fn render_check(
        &self,
        their_table: &str,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (text, color) = match &self.check {
            Check::NothingToCheck => (String::new(), palette.muted),
            Check::NotChecked => ("Not checked yet".to_owned(), palette.muted),
            Check::Checking => ("Checking…".to_owned(), palette.muted),
            Check::Unmatched(0) => (
                "Checked just now: every row has a match".to_owned(),
                palette.success,
            ),
            Check::Unmatched(count) => (
                format!(
                    "Checked just now: {} {} no match in {their_table}",
                    rows(*count),
                    if *count == 1 { "has" } else { "have" }
                ),
                palette.warning,
            ),
            Check::Failed(error) => (error.to_string(), palette.danger),
        };
        h_flex()
            .gap_2()
            .min_w_0()
            .child(
                div()
                    .id("structure-key-check-result")
                    .test_support()
                    .aria_label(SharedString::from(text.clone()))
                    .min_w_0()
                    .text_size(px(12.))
                    .child(Label::new(text).text_color(color)),
            )
            .when(self.check == Check::NotChecked, |footer| {
                footer.child(
                    Button::new("structure-key-check")
                        .ghost()
                        .xsmall()
                        .label("Check data")
                        .on_click(cx.listener(|this, _, _, cx| this.run_check(cx))),
                )
            })
            .when_some(
                match self.check {
                    Check::Unmatched(count) if count > 0 => Some(count),
                    _ => None,
                },
                |footer, count| {
                    footer.child(
                        Button::new("structure-key-show-rows")
                            .ghost()
                            .xsmall()
                            .label(format!("Show the {} ↗", rows(count)))
                            .on_click(cx.listener(|this, _, _, cx| this.show_rows(cx))),
                    )
                },
            )
    }
}

fn tables_from_tree(tree: &ObjectTree, current_schema: &str) -> Load<Vec<TableRef>> {
    let mut tables: Vec<TableRef> = tree
        .loaded_tables()
        .into_iter()
        .filter_map(|(table, kind)| (kind == TableKind::Table).then_some(table))
        .collect();
    if tables.is_empty() && (tree.is_loading_schemas() || tree.loading_visible_schemas() > 0) {
        return Load::Loading;
    }
    sort_tables_current_first(&mut tables, current_schema);
    Load::Ready(tables)
}

fn sort_tables_current_first(tables: &mut [TableRef], current_schema: &str) {
    tables.sort_by(|a, b| {
        let a_here = a.schema == current_schema;
        let b_here = b.schema == current_schema;
        b_here
            .cmp(&a_here)
            .then_with(|| a.schema.cmp(&b.schema))
            .then_with(|| a.name.cmp(&b.name))
    });
}
