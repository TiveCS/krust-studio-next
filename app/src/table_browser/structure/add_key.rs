//! The Add foreign key card above "Points to other tables": our column,
//! their table (searched across every schema, the ones the column names
//! first), their column (their primary key unless picked), and the two
//! rules. Before the key is added the card counts the rows whose value has
//! no match in their table; on a Production connection the count waits
//! for "Check data". "Add to changes" turns it into a draft card.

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

use super::words::{Whose, names_match, new_name, rows, rule_text, table_name};
use crate::{
    shell::tree::Load,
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
    /// The server has it under this name, so its rows can be counted.
    pub exists: bool,
}

/// The table the key points at.
struct Theirs {
    table: TableRef,
    columns: Load<Vec<ColumnInfo>>,
    column: Option<String>,
}

pub struct AddKey {
    driver: Arc<dyn SqlDriver>,
    table: TableRef,
    production: bool,
    columns: Vec<OurColumn>,
    ours: Option<usize>,
    search: Entity<InputState>,
    /// Every table on the connection, read when the card opens.
    tables: Load<Vec<TableRef>>,
    /// The primary key type of the tables our column names, for ranking.
    key_types: Vec<(TableRef, Option<String>)>,
    theirs: Option<Theirs>,
    on_delete: ReferentialAction,
    on_update: ReferentialAction,
    check: Check,
    _tasks: Vec<Task<()>>,
    _search: Subscription,
}

impl EventEmitter<AddKeyEvent> for AddKey {}

impl AddKey {
    pub fn new(
        driver: Arc<dyn SqlDriver>,
        table: TableRef,
        production: bool,
        columns: Vec<OurColumn>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search tables"));
        let search_events = cx.subscribe(&search, |_, _, _: &InputEvent, cx| cx.notify());
        let reading = {
            let driver = driver.clone();
            krust_core::spawn(async move {
                let mut tables = Vec::new();
                for schema in driver.schemas().await? {
                    for info in driver.tables(&schema).await? {
                        if info.kind == TableKind::Table {
                            tables.push(TableRef::new(&schema, info.name));
                        }
                    }
                }
                Ok::<_, krust_core::sql::SqlError>(tables)
            })
        };
        let task = cx.spawn(async move |this, cx| {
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
        });
        Self {
            driver,
            table,
            production,
            columns,
            ours: None,
            search,
            tables: Load::Loading,
            key_types: Vec::new(),
            theirs: None,
            on_delete: ReferentialAction::NoAction,
            on_update: ReferentialAction::NoAction,
            check: Check::NothingToCheck,
            _tasks: vec![task],
            _search: search_events,
        }
    }

    fn our_column(&self) -> Option<&OurColumn> {
        self.ours.and_then(|ours| self.columns.get(ours))
    }

    fn pick_ours(&mut self, index: usize, cx: &mut Context<Self>) {
        self.ours = Some(index);
        self.read_key_types(cx);
        self.recheck(cx);
    }

    /// Reads the primary key type of each table our column names, so the
    /// ones with the same type come first.
    fn read_key_types(&mut self, cx: &mut Context<Self>) {
        let (Some(ours), Load::Ready(tables)) = (self.our_column(), &self.tables) else {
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

    /// The tables to offer for the search text: the ones our column names
    /// first (same key type before a different one), then this schema's,
    /// then the rest, at most eight.
    fn offered(&self, cx: &App) -> Vec<(TableRef, bool)> {
        let Load::Ready(tables) = &self.tables else {
            return Vec::new();
        };
        let needle = self.search.read(cx).value().trim().to_lowercase();
        let ours = self.our_column();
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
            column: None,
        });
        let driver = self.driver.clone();
        let describing = krust_core::spawn(async move { driver.describe(&table).await });
        self._tasks.push(cx.spawn(async move |this, cx| {
            let result = describing.await;
            this.update(cx, |this, cx| {
                let Some(theirs) = &mut this.theirs else {
                    return;
                };
                match result {
                    Ok(Ok(TableDetails {
                        columns,
                        primary_key,
                        ..
                    })) => {
                        theirs.column = primary_key
                            .first()
                            .or_else(|| columns.first().map(|info| &info.column.name))
                            .cloned();
                        theirs.columns = Load::Ready(columns);
                    }
                    Ok(Err(error)) => theirs.columns = Load::Failed(error.to_string().into()),
                    Err(error) => theirs.columns = Load::Failed(error.to_string().into()),
                }
                this.recheck(cx);
            })
            .ok();
        }));
        self.recheck(cx);
    }

    fn pick_their_column(&mut self, column: String, cx: &mut Context<Self>) {
        if let Some(theirs) = &mut self.theirs {
            theirs.column = Some(column);
        }
        self.recheck(cx);
    }

    /// The key as picked so far.
    fn key(&self) -> Option<ForeignKey> {
        let ours = self.our_column()?;
        let theirs = self.theirs.as_ref()?;
        Some(ForeignKey {
            name: new_name(&[&self.table.name, &ours.name, "fkey"]),
            columns: vec![ForeignKeyColumn {
                column: ours.name.clone(),
                referenced_column: theirs.column.clone()?,
            }],
            referenced_table: theirs.table.clone(),
            on_delete: self.on_delete,
            on_update: self.on_update,
        })
    }

    /// Counts again after a pick, at once unless on Production.
    fn recheck(&mut self, cx: &mut Context<Self>) {
        self.check = match (self.key(), self.our_column()) {
            (Some(_), Some(ours)) if ours.exists => {
                if self.production {
                    Check::NotChecked
                } else {
                    return self.run_check(cx);
                }
            }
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
        let (Some(key), Some(ours)) = (self.key(), self.our_column()) else {
            return;
        };
        let check = match &self.check {
            Check::Checking => Check::NotChecked,
            check => check.clone(),
        };
        let key = NewForeignKey {
            name: key.name,
            columns: vec![(ours.key.clone(), key.columns[0].referenced_column.clone())],
            referenced_table: key.referenced_table,
            on_delete: key.on_delete,
            on_update: key.on_update,
        };
        cx.emit(AddKeyEvent::Add { key, check });
    }

    /// Their column's type, once read.
    fn their_type(&self) -> Option<String> {
        let theirs = self.theirs.as_ref()?;
        let Load::Ready(columns) = &theirs.columns else {
            return None;
        };
        let column = theirs.column.as_ref()?;
        columns
            .iter()
            .find(|info| &info.column.name == column)
            .map(|info| info.column.db_type.clone())
    }
}

impl Render for AddKey {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let this = cx.entity().downgrade();
        let dialect = self.driver.dialect();
        let ours = self.our_column().cloned();
        let their_type = self.their_type();
        let mismatch = match (&ours, &their_type) {
            (Some(ours), Some(theirs)) if !ours.data_type.eq_ignore_ascii_case(theirs) => {
                Some(format!("Types differ: {} and {theirs}", ours.data_type))
            }
            _ => None,
        };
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
                .text_size(px(11.))
                .text_color(palette.muted)
        };
        let ours_menu = {
            let (this, columns) = (this.clone(), self.columns.clone());
            move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                columns.iter().enumerate().fold(
                    menu.scrollable(true).max_h(px(360.)),
                    |menu, (index, column)| {
                        let this = this.clone();
                        menu.item(PopupMenuItem::new(column.name.clone()).on_click(
                            move |_, _, cx| {
                                this.update(cx, |this, cx| this.pick_ours(index, cx)).ok();
                            },
                        ))
                    },
                )
            }
        };
        let theirs_menu = {
            let this = this.clone();
            let columns: Vec<(String, String)> = match self.theirs.as_ref().map(|t| &t.columns) {
                Some(Load::Ready(columns)) => columns
                    .iter()
                    .map(|info| (info.column.name.clone(), info.column.db_type.clone()))
                    .collect(),
                _ => Vec::new(),
            };
            move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                columns.iter().fold(
                    menu.scrollable(true).max_h(px(360.)),
                    |menu, (name, data_type)| {
                        let (this, name) = (this.clone(), name.clone());
                        menu.item(
                            PopupMenuItem::new(format!("{name}  ·  {data_type}")).on_click(
                                move |_, _, cx| {
                                    this.update(cx, |this, cx| {
                                        this.pick_their_column(name.clone(), cx)
                                    })
                                    .ok();
                                },
                            ),
                        )
                    },
                )
            }
        };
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
                    menu.item(
                        PopupMenuItem::new(rule_text(action, delete, Whose::Ours))
                            .checked(action == current)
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
                    .child(column_box(
                        "structure-key-ours-box",
                        "Our column",
                        Button::new("structure-key-ours")
                            .outline()
                            .small()
                            .label(match &ours {
                                Some(ours) => format!("{}  ·  {}", ours.name, ours.data_type),
                                None => "Pick a column".to_owned(),
                            })
                            .dropdown_menu(ours_menu)
                            .into_any_element(),
                    ))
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
                    .child(column_box(
                        "structure-key-their-column-box",
                        "Their column",
                        Button::new("structure-key-their-column")
                            .outline()
                            .small()
                            .disabled(self.theirs.is_none())
                            .label(
                                match (
                                    self.theirs.as_ref().and_then(|t| t.column.clone()),
                                    &their_type,
                                ) {
                                    (Some(column), Some(data_type)) => {
                                        format!("{column}  ·  {data_type}")
                                    }
                                    (Some(column), None) => column,
                                    (None, _) => "Pick a table".to_owned(),
                                },
                            )
                            .dropdown_menu(theirs_menu)
                            .into_any_element(),
                    ))
                    .child(column_box(
                        "structure-key-on-delete-box",
                        "When theirs is deleted",
                        Button::new("structure-key-on-delete")
                            .outline()
                            .small()
                            .label(rule_text(self.on_delete, true, Whose::Ours))
                            .dropdown_menu(rule_menu(true))
                            .into_any_element(),
                    ))
                    .child(column_box(
                        "structure-key-on-update-box",
                        "When their key changes",
                        Button::new("structure-key-on-update")
                            .outline()
                            .small()
                            .label(rule_text(self.on_update, false, Whose::Ours))
                            .dropdown_menu(rule_menu(false))
                            .into_any_element(),
                    )),
            )
            .when_some(mismatch, |card, mismatch| {
                card.child(
                    h_flex()
                        .id("structure-key-mismatch")
                        .test_support()
                        .aria_label(SharedString::from(mismatch.clone()))
                        .gap_1()
                        .text_size(px(12.))
                        .text_color(palette.warning)
                        .child(lucide("triangle-alert").size(px(13.)))
                        .child(mismatch),
                )
            })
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
