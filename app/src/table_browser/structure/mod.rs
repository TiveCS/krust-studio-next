//! The Structure view of a table tab: a left menu of sections (Columns,
//! Indexes, Foreign keys, Used by other tables) with counts, one filter box
//! for the open section, and virtual lists. A column's type, default, key
//! and foreign key change in a popover beside its cell. See "P11: table
//! management" and "F14: Structure tab redesign" in `docs/plan.md`.

mod add_index;
mod candidates;
mod key_details;
mod list;
mod options;
mod pick_list;
mod popover;
pub mod review;
pub mod words;

use std::{collections::HashMap, rc::Rc, sync::Arc};

use gpui_kit::base::ElementExt as _;
use gpui_kit::component::{
    Disableable as _, FocusableExt as _, IndexPath, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    menu::{PopupMenu, PopupMenuItem},
    searchable_list::SearchableListItem,
    select::{SearchableVec, Select, SelectEvent, SelectState},
    table::{DataTable, TableEvent, TableState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::history::History;
use krust_core::sql::{
    ColumnDefault, ForeignKey, ReferencingKey, SqlDriver, TableDetails, TableKind, TableRef,
    ddl::{
        ColumnDef,
        draft::{
            CardId, ColumnKey, ColumnState, Draft, DraftColumn, KeyRef, NewForeignKey, Pending,
        },
    },
    edit::{Lost, Moved},
};

pub use self::key_details::Check;
use self::list::{CellEditor, Line, List, ListKind, Mark, Style, Target, Text};
use self::options::KeyKind;
use self::popover::{At, NamedTypes, Popover};
use self::review::{ReviewSql, Source, open_review_sql};
use self::words::{
    default_text, dropped as dropped_text, key_columns, key_target, new_column_type, new_name,
    table_name,
};
use super::{
    Owner, TableBrowser, View,
    edit::{EditCell, OpenReview, RedoEdit, UndoEdit, close_on_blur, discard_label},
    step_buttons,
    turn::{Turn, Work},
    view_switch,
};
use crate::{
    shell::tree::{Load, ObjectTree},
    theme::{Palette, lucide},
};

actions!(structure, [FocusFilter, CancelStructureEdit]);

const CONTEXT: &str = "Structure";

pub fn init(cx: &mut App) {
    cx.bind_keys([
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-f", FocusFilter, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-f", FocusFilter, Some(CONTEXT)),
        // Bound after the input's own Escape, so it wins inside the editor.
        KeyBinding::new(
            "escape",
            CancelStructureEdit,
            Some("StructureEditor > Input"),
        ),
        KeyBinding::new("enter", EditCell, Some("Structure > DataTable")),
        KeyBinding::new("f2", EditCell, Some("Structure > DataTable")),
    ]);
    popover::init(cx);
    key_details::init(cx);
    // Bound after the popover's Escape, so a list closes before it.
    pick_list::init(cx);
    add_index::init(cx);
}

/// A section of the left menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Columns,
    Indexes,
    ForeignKeys,
    UsedBy,
}

impl Section {
    const ALL: [Self; 4] = [
        Self::Columns,
        Self::Indexes,
        Self::ForeignKeys,
        Self::UsedBy,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Columns => "Columns",
            Self::Indexes => "Indexes",
            Self::ForeignKeys => "Foreign keys",
            Self::UsedBy => "Referenced by",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Columns => "section-columns",
            Self::Indexes => "section-indexes",
            Self::ForeignKeys => "section-foreign-keys",
            Self::UsedBy => "section-used-by",
        }
    }
}

/// The cell the inline editor is open on.
struct Editing {
    key: ColumnKey,
    /// The list column: Name or Comment.
    col: usize,
    input: Entity<InputState>,
    /// The user typed. Until then the editor writes nothing.
    touched: bool,
    _events: Subscription,
}

/// One schema/database entry in the new-table schema dropdown.
#[derive(Clone, PartialEq, Eq)]
struct SchemaOption {
    name: String,
}

impl SearchableListItem for SchemaOption {
    type Value = String;

    fn title(&self) -> SharedString {
        self.name.clone().into()
    }

    fn value(&self) -> &String {
        &self.name
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div()
            .id(SharedString::from(format!(
                "structure-table-schema-option:{}",
                self.name
            )))
            .test_support()
            .aria_label(self.name.clone())
            .child(self.name.clone())
    }
}

/// Orders `schemas` with `current` first (inserting `current` if absent).
fn schemas_current_first(schemas: &[String], current: &str) -> Vec<String> {
    let mut ordered = Vec::with_capacity(schemas.len() + 1);
    if !current.is_empty() {
        ordered.push(current.to_owned());
    }
    for schema in schemas {
        if schema != current {
            ordered.push(schema.clone());
        }
    }
    ordered
}

/// The name and schema of a table that does not exist yet.
struct Naming {
    name: Entity<InputState>,
    /// The schemas it can go in, once read.
    schemas: Vec<String>,
    /// Searchable dropdown for picking the schema/database.
    schema_select: Entity<SelectState<SearchableVec<SchemaOption>>>,
    /// Snapshot of `(ordered_schemas, selected)` already pushed into `schema_select`.
    synced_schemas: (Vec<String>, String),
    needs_name_focus: bool,
    _subscriptions: Vec<Subscription>,
}

/// A new table's draft: one column, `id`, a number the database counts
/// up, as its primary key.
fn first_draft() -> Draft {
    let mut id = ColumnDef::new("id", "bigint");
    id.nullable = false;
    id.default = Some(ColumnDefault::AutoIncrement);
    Draft::new_table(id)
}

/// What changed the table and the tab has not taken in. Nothing else knows
/// what became of the columns, so it stays when the read after an apply fails.
#[derive(Default)]
struct Behind {
    moved: Vec<Moved>,
    /// The pending changes to rows that the user agreed to lose.
    dropped: Lost,
    /// Why the read failed.
    error: Option<SharedString>,
}

/// What a column menu item does to the structure.
type RunOnStructure = dyn Fn(&mut Structure, &mut Window, &mut Context<Structure>);

/// List columns of the Columns list.
const NAME: usize = 0;
const TYPE: usize = 1;
const NULLABLE: usize = 2;
const DEFAULT: usize = 3;
const KEY: usize = 4;
const FOREIGN_KEY: usize = 5;
const COMMENT: usize = 6;

/// Whether the cells of list column `col` open a popover.
fn picks(col: usize) -> bool {
    [TYPE, DEFAULT, KEY, FOREIGN_KEY].contains(&col)
}

pub struct Structure {
    driver: Arc<dyn SqlDriver>,
    owner: Owner,
    parent: WeakEntity<TableBrowser>,
    sql_tree: Option<Entity<ObjectTree>>,
    _tree_changes: Option<Subscription>,
    table: TableRef,
    details: TableDetails,
    used_by: Load<Vec<ReferencingKey>>,
    draft: Draft,
    /// The steps of the draft that undo and redo can take.
    history: History<Draft>,
    section: Section,
    filter: Entity<InputState>,
    keys_only: bool,
    changed_only: bool,
    columns: Entity<TableState<List>>,
    indexes: Entity<TableState<List>>,
    points_to: Entity<TableState<List>>,
    used_by_list: Entity<TableState<List>>,
    editing: Option<Editing>,
    popover: Option<Popover>,
    named_types: NamedTypes,
    /// What is known about the rows each new foreign key would refuse.
    checks: HashMap<CardId, Check>,
    /// The apply that the tab runs, also one of its rows.
    turn: Turn,
    /// `Some` until the tab has the columns as they are now.
    behind: Option<Behind>,
    /// The last Review SQL; held so its apply outlives the close.
    pub(super) review: Option<Entity<ReviewSql>>,
    /// What the last apply lost, or why the draft did not change.
    notice: Option<SharedString>,
    /// `Some` in a New table tab until the table exists.
    naming: Option<Naming>,
    _subscriptions: Vec<Subscription>,
}

impl Structure {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        driver: Arc<dyn SqlDriver>,
        owner: Owner,
        parent: WeakEntity<TableBrowser>,
        table: TableRef,
        details: TableDetails,
        sql_tree: Option<Entity<ObjectTree>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let this = cx.entity().downgrade();
        let mut list = |kind| {
            cx.new(|cx| {
                TableState::new(List::new(kind, this.clone()), window, cx)
                    .cell_selectable(true)
                    .row_header(false)
                    .col_selectable(false)
                    .col_movable(false)
                    .sortable(false)
                    // A second click on a cell opens it again.
                    .row_selectable(false)
            })
        };
        let columns = list(ListKind::Columns);
        let indexes = list(ListKind::Indexes);
        let points_to = list(ListKind::PointsTo);
        let used_by_list = list(ListKind::UsedBy);
        let filter = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Filter columns")
                .clean_on_escape()
        });
        let subscriptions = vec![
            cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.refresh(cx);
                }
            }),
            cx.subscribe_in(
                &columns,
                window,
                |this, _, event: &TableEvent, window, cx| {
                    if let &TableEvent::DoubleClickedCell(row, col) = event {
                        this.begin_edit(row, col, window, cx);
                    }
                },
            ),
        ];
        let mut structure = Self {
            draft: Draft::of(&table, &details),
            history: History::default(),
            driver,
            owner,
            parent,
            sql_tree: None,
            _tree_changes: None,
            table,
            details,
            used_by: Load::Loading,
            section: Section::Columns,
            filter,
            keys_only: false,
            changed_only: false,
            columns,
            indexes,
            points_to,
            used_by_list,
            editing: None,
            popover: None,
            named_types: None,
            checks: HashMap::new(),
            turn: Turn::default(),
            behind: None,
            review: None,
            notice: None,
            naming: None,
            _subscriptions: subscriptions,
        };
        structure.set_tree(sql_tree, cx);
        if structure.table.name.is_empty() {
            structure.used_by = Load::Ready(Vec::new());
        } else {
            structure.load_used_by(cx);
        }
        structure.refresh(cx);
        structure
    }

    /// A table in `schema` that does not exist yet, with one column: `id`,
    /// a number the database counts up, as its primary key.
    pub fn new_table(
        driver: Arc<dyn SqlDriver>,
        owner: Owner,
        parent: WeakEntity<TableBrowser>,
        schema: String,
        sql_tree: Option<Entity<ObjectTree>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let details = TableDetails {
            kind: TableKind::Table,
            columns: Vec::new(),
            primary_key: Vec::new(),
            foreign_keys: Vec::new(),
            indexes: Vec::new(),
            estimated_rows: None,
        };
        let table = TableRef::new(schema.clone(), "");
        let mut structure = Self::new(
            driver.clone(),
            owner,
            parent,
            table,
            details,
            sql_tree,
            window,
            cx,
        );
        structure.draft = first_draft();
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Table name"));
        let typing = cx.subscribe(&name, |_, _, _: &InputEvent, cx| cx.notify());
        let initial_schemas = structure
            .sql_tree
            .as_ref()
            .map(|tree| tree.read(cx).visible_schemas())
            .filter(|list| !list.is_empty())
            .unwrap_or_else(|| vec![schema.clone()]);
        let ordered = schemas_current_first(&initial_schemas, &schema);
        let options: Vec<SchemaOption> = ordered
            .iter()
            .cloned()
            .map(|name| SchemaOption { name })
            .collect();
        let selected_index = ordered
            .iter()
            .position(|item| item == &schema)
            .map(|row| IndexPath::default().row(row));
        let schema_select = cx.new(|cx| {
            SelectState::new(SearchableVec::new(options), selected_index, window, cx)
                .searchable(true)
        });
        let pick_schema = cx.subscribe(&schema_select, |this, _, event, cx| {
            if let SelectEvent::Confirm(Some(picked)) = event {
                this.set_schema(picked.clone(), cx);
            }
        });
        let subscriptions = vec![typing, pick_schema];
        if structure.sql_tree.is_none() {
            let reading = krust_core::spawn(async move { driver.schemas().await });
            cx.spawn(async move |this, cx| {
                if let Ok(Ok(schemas)) = reading.await {
                    this.update(cx, |this, cx| {
                        if let Some(naming) = &mut this.naming
                            && !schemas.is_empty()
                        {
                            naming.schemas = schemas;
                            cx.notify();
                        }
                    })
                    .ok();
                }
            })
            .detach();
        }
        structure.naming = Some(Naming {
            name: name.clone(),
            schemas: initial_schemas,
            schema_select,
            synced_schemas: (ordered, schema),
            needs_name_focus: true,
            _subscriptions: subscriptions,
        });
        name.update(cx, |name, cx| name.focus(window, cx));
        structure.refresh(cx);
        structure
    }

    /// The name typed for a new table.
    fn new_name(&self, cx: &App) -> Option<String> {
        let naming = self.naming.as_ref()?;
        Some(naming.name.read(cx).value().trim().to_owned())
    }

    /// The table's name, as typed for a new one.
    fn name_now(&self, cx: &App) -> String {
        self.new_name(cx).unwrap_or_else(|| self.table.name.clone())
    }

    fn set_schema(&mut self, schema: String, cx: &mut Context<Self>) {
        self.table.schema = schema;
        cx.notify();
    }

    /// Reads the keys of other tables that point here.
    fn load_used_by(&mut self, cx: &mut Context<Self>) {
        self.used_by = Load::Loading;
        let driver = self.driver.clone();
        let table = self.table.clone();
        let reading = krust_core::spawn(async move { driver.referenced_by(&table).await });
        cx.spawn(async move |this, cx| {
            let result = reading.await;
            this.update(cx, |this, cx| {
                this.used_by = match result {
                    Ok(Ok(keys)) => Load::Ready(keys),
                    Ok(Err(error)) => Load::Failed(error.to_string().into()),
                    Err(error) => Load::Failed(error.to_string().into()),
                };
                this.refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn section(&self) -> Section {
        self.section
    }

    pub fn draft(&self) -> &Draft {
        &self.draft
    }

    /// Follows `tree`, the object tree of the window that the tab is in. An
    /// open popover goes: it hangs where the window before drew its cell.
    pub fn set_tree(&mut self, tree: Option<Entity<ObjectTree>>, cx: &mut Context<Self>) {
        self._tree_changes = tree
            .as_ref()
            .map(|tree| cx.observe(tree, Self::on_tree_changed));
        self.sql_tree = tree;
        self.drop_popover(cx);
    }

    fn on_tree_changed(&mut self, tree: Entity<ObjectTree>, cx: &mut Context<Self>) {
        self.sync_candidates(cx);
        self.sync_their_columns(cx);
        let visible = tree.read(cx).visible_schemas();
        if let Some(naming) = &mut self.naming
            && !visible.is_empty()
        {
            naming.schemas = visible;
            cx.notify();
        }
    }

    /// How many changes wait for Review SQL.
    pub fn pending(&self) -> usize {
        self.draft.len()
    }

    /// Runs one user action that changes the draft, as one step of undo
    /// named `label` (`delete column note`). An action that changes nothing
    /// is no step. `None` when the draft cannot change now.
    fn step<R>(
        &mut self,
        label: impl Into<String>,
        act: impl FnOnce(&mut Draft) -> R,
    ) -> Option<R> {
        if self.is_held() {
            return None;
        }
        let before = self.draft.clone();
        let result = act(&mut self.draft);
        if self.draft != before {
            self.history.record(label, before);
        }
        Some(result)
    }

    /// Whether an apply of the draft runs, so the draft has to stay as it is.
    /// Says so then.
    fn is_held(&mut self) -> bool {
        let held = self.turn.now() == Some(Work::Structure);
        if held {
            self.notice = Some("The draft did not change: an apply of it still ran.".into());
        }
        held
    }

    /// The apply that runs in this tab.
    pub(super) fn applying(&self) -> Option<Work> {
        self.turn.now()
    }

    /// Gives the turn to apply to `work`: see [`Turn`].
    pub(super) fn begin(
        &mut self,
        work: Work,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Rc<Work>, Work> {
        if self.turn.now().is_none() && self.behind.is_some() {
            self.catch_up(window, cx);
            return Err(Work::Reading);
        }
        self.turn.take(work)
    }

    /// Reads the structure again when the last read of it failed.
    pub(super) fn catch_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let failed = |behind: &Behind| behind.error.is_some();
        if self.behind.as_ref().is_some_and(failed) {
            self.reload(window, cx).detach();
        }
    }

    /// Takes back the last step (`back`), or does the last one taken back
    /// again. An open editor keeps its own undo, so nothing happens then.
    fn cross_step(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        if self.is_held() {
            return cx.notify();
        }
        // An open popover shows the draft it opened on.
        self.close_popover(window, cx);
        let history = &mut self.history;
        self.draft.become_step(|draft| {
            if back {
                history.undo(draft)
            } else {
                history.redo(draft)
            }
        });
        self.refresh(cx);
    }

    /// Column `key`'s name, for a step's label.
    fn column_name(&self, key: &ColumnKey) -> String {
        self.draft
            .column(key)
            .map(|column| column.name)
            .unwrap_or_default()
    }

    /// The keyboard of the open section's list.
    pub(super) fn rows_focus(&self, cx: &App) -> FocusHandle {
        self.list(self.section).focus_handle(cx)
    }

    /// The open inline cell editor's input state, while one is open.
    pub fn active_inline_input(&self) -> Option<Entity<InputState>> {
        self.editing.as_ref().map(|editing| editing.input.clone())
    }

    /// The open Structure Review dialog's SQL preview editor state, if any.
    pub fn active_review_sql_editor(
        &self,
        cx: &App,
    ) -> Option<Entity<gpui_kit::component::input::EditorState>> {
        self.review
            .as_ref()
            .map(|review| review.read(cx).sql_editor())
    }

    /// Edits row `row`, column `col` of the Columns list: Name and Comment
    /// in place, Nullable at once, and the others in a popover.
    fn begin_edit(&mut self, row: usize, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(line) = self.columns.read(cx).delegate().lines().get(row) else {
            return;
        };
        let (Target::Column(key), false) = (line.target.clone(), line.mark == Mark::Deleted) else {
            return;
        };
        if !self.offers(col) {
            return;
        }
        if self.is_held() {
            return cx.notify();
        }
        if picks(col) {
            self.open_popover(&key, col, window, cx);
            return;
        }
        self.close_popover(window, cx);
        if col == NULLABLE {
            self.commit_edit(window, cx);
            let label = format!("change Nullable of {}", self.column_name(&key));
            self.step(label, |draft| {
                draft.edit_column(&key, |column| column.nullable = !column.nullable)
            });
            self.refresh(cx);
            return;
        }
        if self
            .editing
            .as_ref()
            .is_some_and(|editing| editing.key == key && editing.col == col)
        {
            return;
        }
        self.commit_edit(window, cx);
        let Some(column) = self.draft.column(&key) else {
            return;
        };
        let (text, placeholder) = match col {
            NAME => (column.name, ""),
            _ => (column.comment.unwrap_or_default(), "No comment"),
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(text)
        });
        let events = cx.subscribe_in(
            &input,
            window,
            |this, input, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.commit_edit(window, cx),
                InputEvent::Blur => {
                    if !input.read(cx).has_selection_focus(window, cx) {
                        close_on_blur(window, cx, |window, cx| this.commit_edit(window, cx));
                    }
                }
                InputEvent::Change => {
                    if let Some(editing) = &mut this.editing {
                        editing.touched = true;
                    }
                }
                InputEvent::Focus => {}
            },
        );
        self.editing = Some(Editing {
            key,
            col,
            input: input.clone(),
            touched: false,
            _events: events,
        });
        self.columns.update(cx, |list, cx| {
            list.delegate_mut().editor = Some(CellEditor {
                row,
                col,
                input: input.clone(),
            });
            list.set_selected_cell(row, col, cx);
            list.scroll_to_row(row, cx);
            cx.notify();
        });
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
    }

    /// Writes what the open editor holds, if the user typed, and closes it.
    fn commit_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.take() else {
            return;
        };
        if editing.touched {
            let text = editing.input.read(cx).value().to_string();
            let trimmed = text.trim().to_string();
            let name = self.column_name(&editing.key);
            let label = match editing.col {
                NAME => format!("rename {name}"),
                _ => format!("edit comment of {name}"),
            };
            self.step(label, |draft| {
                draft.edit_column(&editing.key, |column| match editing.col {
                    NAME if !trimmed.is_empty() => column.name = trimmed,
                    COMMENT => column.comment = (!text.is_empty()).then_some(text),
                    _ => {}
                })
            });
        }
        self.close_editor(window, cx);
    }

    /// Closes the editor without writing.
    pub(super) fn close_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = None;
        self.columns.update(cx, |list, cx| {
            list.delegate_mut().editor = None;
            list.focus_handle(cx).focus(window, cx);
        });
        self.refresh(cx);
    }

    /// Opens the editor on `key`'s cell in list column `col`, showing every
    /// column first if the filter hides it.
    fn edit_cell(
        &mut self,
        key: &ColumnKey,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = |this: &Self, cx: &App| {
            this.columns
                .read(cx)
                .delegate()
                .lines()
                .iter()
                .position(|line| line.target == Target::Column(key.clone()))
        };
        let row = match row(self, cx) {
            Some(row) => row,
            None => {
                self.keys_only = false;
                self.changed_only = false;
                self.filter
                    .update(cx, |filter, cx| filter.set_value("", window, cx));
                self.refresh(cx);
                let Some(row) = row(self, cx) else {
                    return;
                };
                row
            }
        };
        self.begin_edit(row, col, window, cx);
    }

    /// Adds a column at the end and opens its name.
    fn add_column(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_edit(window, cx);
        let names: Vec<String> = self
            .draft
            .columns()
            .into_iter()
            .map(|column| column.column.name)
            .collect();
        let name = (names.len() + 1..)
            .map(|n| format!("column_{n}"))
            .find(|name| !names.contains(name))
            .unwrap_or_default();
        let column = ColumnDef::new(name, new_column_type(self.driver.dialect()));
        let Some(key) = self.step("add column", |draft| draft.add_column(column)) else {
            return cx.notify();
        };
        self.set_section(Section::Columns, window, cx);
        self.refresh(cx);
        self.edit_cell(&key, NAME, window, cx);
    }

    fn delete_column(&mut self, key: &ColumnKey, window: &mut Window, cx: &mut Context<Self>) {
        self.close_popover(window, cx);
        self.close_editor(window, cx);
        let label = format!("delete column {}", self.column_name(key));
        self.step(label, |draft| draft.delete_column(key));
        self.refresh(cx);
    }

    fn restore_column(&mut self, name: &str, cx: &mut Context<Self>) {
        self.step(format!("restore column {name}"), |draft| {
            draft.restore_column(name)
        });
        self.refresh(cx);
    }

    fn move_column(&mut self, key: &ColumnKey, after: Option<ColumnKey>, cx: &mut Context<Self>) {
        let label = format!("move column {}", self.column_name(key));
        self.step(label, |draft| draft.move_column(key, after));
        self.refresh(cx);
    }

    /// Enter or F2 on the selected cell of the Columns list.
    fn edit_selected(&mut self, _: &EditCell, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.columns.read(cx).selected_cell();
        if let (Section::Columns, Some((row, col))) = (self.section, selected) {
            self.begin_edit(row, col, window, cx);
        }
    }

    /// Gives the indexes and keys that were drafted before the table had a
    /// name the names they have with it: a store keeps these names once per
    /// schema.
    fn name_after_table(&mut self) {
        let table = self.table.name.clone();
        let named = |ours: Vec<&str>, end: &str, table: &str| {
            let parts: Vec<&str> = [table].into_iter().chain(ours).chain([end]).collect();
            new_name(&parts)
        };
        for (id, index) in self.draft.added_indexes() {
            let ours = || index.columns.iter().map(String::as_str).collect();
            let end = if index.unique { "key" } else { "idx" };
            if index.name == named(ours(), end, "") {
                self.draft.rename_index(id, named(ours(), end, &table));
            }
        }
        for (id, key) in self.draft.added_keys() {
            let ours = || {
                key.columns
                    .iter()
                    .map(|pair| pair.column.as_str())
                    .collect()
            };
            if key.name == named(ours(), "fkey", "") {
                let name = named(ours(), "fkey", &table);
                self.draft
                    .edit_foreign_key(&KeyRef::New(id), |key| key.name = name);
            }
        }
    }

    fn drop_key(&mut self, name: &str, cx: &mut Context<Self>) {
        self.step(format!("delete foreign key {name}"), |draft| {
            draft.drop_foreign_key(name)
        });
        self.refresh(cx);
    }

    /// Drops the checks of cards that are gone for good. A card that undo or
    /// redo can bring back keeps its check.
    fn forget_checks(&mut self) {
        let cards = self.draft.cards();
        self.checks
            .retain(|id, _| cards.iter().any(|card| card.id == *id));
    }

    fn drop_index(&mut self, name: &str, cx: &mut Context<Self>) {
        self.step(format!("delete index {name}"), |draft| {
            draft.drop_index(name)
        });
        self.refresh(cx);
    }

    /// Drops every pending change. Undo brings them back.
    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_popover(window, cx);
        self.close_editor(window, cx);
        let empty = if self.draft.is_new_table() {
            first_draft()
        } else {
            Draft::of(&self.table, &self.details)
        };
        self.step(discard_label(self.draft.len()), |draft| {
            draft.become_step(|draft| {
                *draft = empty;
                true
            })
        });
        self.refresh(cx);
    }

    pub(super) fn undo(&mut self, id: CardId, cx: &mut Context<Self>) {
        self.step("revert change", |draft| draft.undo(id));
        self.refresh(cx);
    }

    fn open_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_edit(window, cx);
        self.close_popover(window, cx);
        if self.draft.is_empty() {
            return;
        }
        // An apply goes on after its dialog closes.
        if let Some(review) = &self.review
            && review.read(cx).applying()
        {
            return ReviewSql::show(review, window, cx);
        }
        if self.draft.is_new_table() {
            match self.new_name(cx) {
                Some(name) if !name.is_empty() => {
                    self.table.name = name;
                    self.name_after_table();
                }
                _ => {
                    if let Some(naming) = &self.naming {
                        naming.name.update(cx, |name, cx| name.focus(window, cx));
                    }
                    return;
                }
            }
        }
        let (name, production) = self.owner.name_and_production(cx);
        self.review = Some(open_review_sql(
            Source::Draft(cx.entity()),
            self.driver.clone(),
            self.table.clone(),
            name,
            production,
            window,
            cx,
        ));
    }

    /// The pending changes to rows that the table has no place for once the
    /// draft is applied.
    fn lost_rows(&self, cx: &App) -> Lost {
        let shape = self.draft.shape(&self.details.primary_key);
        let parent = self.parent.upgrade();
        parent.map_or_else(Lost::default, |parent| parent.read(cx).lost_in(&shape, cx))
    }

    /// Takes in the changes that ran, which made `moved` of the columns, then
    /// reads the structure again. A change of which only a part ran is not in
    /// `ran`. The user agreed to lose `dropped`.
    pub(super) fn applied(
        &mut self,
        ran: &[CardId],
        moved: Vec<Moved>,
        dropped: Lost,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        self.draft.applied(ran);
        // Undo must not bring back a change that the table already has.
        self.history.clear();
        self.forget_checks();
        self.behind = Some(Behind {
            moved,
            dropped,
            error: None,
        });
        self.reload(window, cx)
    }

    /// The table has the name `table` now.
    pub(super) fn retarget(
        &mut self,
        table: TableRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.table = table;
        self.behind.get_or_insert_default();
        self.reload(window, cx).detach();
    }

    /// Reads the table's structure again, keeps the drafts that still fit it,
    /// and has the Data view follow. Says which changes to rows did not fit,
    /// except those that the user agreed to lose.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        if let Some(behind) = &mut self.behind {
            behind.error = None;
        }
        let driver = self.driver.clone();
        let table = self.table.clone();
        let describing = krust_core::spawn(async move { driver.describe(&table).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = describing.await;
            this.update_in(cx, |this, window, cx| {
                let error: SharedString = match result {
                    Ok(Ok(details)) if !details.columns.is_empty() => {
                        let Behind { moved, dropped, .. } = this.behind.take().unwrap_or_default();
                        this.take_in(details.clone(), window, cx);
                        if !this.draft.is_new_table() {
                            this.naming = None;
                        }
                        this.load_used_by(cx);
                        let table = this.table.clone();
                        let lost = this.parent.update(cx, |parent, cx| {
                            parent.structure_changed(table, details, moved, window, cx)
                        });
                        let lost = lost.unwrap_or_default();
                        if !lost.changes.is_empty() && lost != dropped {
                            let text = dropped_text(&lost);
                            this.notice = Some(text.clone().into());
                            this.parent
                                .update(cx, |parent, cx| parent.say(text, cx))
                                .ok();
                        }
                        return this.refresh(cx);
                    }
                    Ok(Ok(_)) => "The table has no columns, or it no longer exists.".into(),
                    Ok(Err(error)) => error.to_string().into(),
                    Err(error) => error.to_string().into(),
                };
                if let Some(behind) = &mut this.behind {
                    behind.error = Some(error);
                }
                this.refresh(cx);
            })
            .ok();
        })
    }

    /// Takes in the table's structure as the server has it now, with the
    /// drafts that still fit it. False when that changes what Review SQL
    /// showed.
    pub(super) fn take_in(
        &mut self,
        details: TableDetails,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let shown = self.draft.clone();
        self.notice = None;
        self.draft.rebase(&self.table, &details);
        self.details = details;
        if self.draft != shown {
            // An older step has the structure as it was read then.
            self.history.clear();
            self.forget_checks();
            self.close_popover(window, cx);
        }
        self.refresh(cx);
        self.draft.changes() == shown.changes()
    }

    fn set_section(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        if self.section == section {
            return;
        }
        self.commit_edit(window, cx);
        self.close_popover(window, cx);
        self.section = section;
        let placeholder = match section {
            Section::Columns => "Filter columns",
            Section::Indexes => "Filter indexes",
            Section::ForeignKeys => "Filter foreign keys",
            Section::UsedBy => "Filter tables",
        };
        self.filter.update(cx, |filter, cx| {
            filter.set_placeholder(placeholder, window, cx);
        });
        // The list that had the keyboard may leave the screen.
        window.focus(&self.rows_focus(cx), cx);
        self.refresh(cx);
    }

    fn focus_filter(&mut self, _: &FocusFilter, window: &mut Window, cx: &mut Context<Self>) {
        self.close_popover(window, cx);
        self.filter.update(cx, |filter, cx| {
            filter.focus(window, cx);
            filter.select_all(window, cx);
        });
    }

    /// Opens `table`'s tab in Structure.
    pub(super) fn open_table(&mut self, table: TableRef, cx: &mut Context<Self>) {
        self.parent
            .update(cx, |parent, cx| parent.open_structure(table, cx))
            .ok();
    }

    /// The filter's text, lowercased.
    fn needle(&self, cx: &App) -> String {
        self.filter.read(cx).value().trim().to_lowercase()
    }

    /// Recomputes every list from the draft and the filter.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let needle = self.needle(cx);
        let columns = self.column_lines(&needle);
        let indexes = self.index_lines(&needle);
        let points_to = self.key_lines(&needle);
        let used_by = self.used_by_lines(&needle);
        for (list, lines) in [
            (&self.columns, columns),
            (&self.indexes, indexes),
            (&self.points_to, points_to),
            (&self.used_by_list, used_by),
        ] {
            let popovers = (0..=COMMENT).filter(|col| picks(*col) && self.offers(*col));
            list.update(cx, |list, cx| {
                list.delegate_mut().popovers = popovers.collect();
                list.delegate_mut().set_lines(lines);
                cx.notify();
            });
        }
        cx.notify();
    }

    /// Whether a line passes "Changed" and the filter text.
    fn shown(&self, mark: Mark, needle: &str, texts: &[&str]) -> bool {
        (!self.changed_only || mark != Mark::None)
            && (needle.is_empty()
                || texts
                    .iter()
                    .any(|text| text.to_lowercase().contains(needle)))
    }

    /// What the Key cell of `column` says.
    fn key_text(&self, column: &DraftColumn) -> Text {
        let (now, read) = self.key_kinds(&column.key);
        let text = |kind: Option<KeyKind>| kind.map_or("", KeyKind::text);
        let style = match now {
            Some(KeyKind::Primary) => Style::PrimaryKey,
            _ => Style::Plain,
        };
        Text::new(text(now), style)
            .was((now != read && column.read.is_some()).then(|| text(read).to_owned()))
    }

    /// What the Foreign key cell of `column` says: what this column points
    /// at, and the `ON DELETE` rule, or each target when it is in several
    /// keys.
    fn foreign_key_text(&self, column: &DraftColumn) -> Text {
        let schema = &self.table.schema;
        let shown = |keys: &[NewForeignKey]| {
            let target = |key: &NewForeignKey| {
                let table = table_name(&key.referenced_table, schema);
                let own = key.columns.iter().find(|(ours, _)| *ours == column.key);
                format!("{table}.{}", own.map_or("", |(_, theirs)| theirs))
            };
            match keys {
                [] => (String::new(), String::new()),
                [key] => (target(key), key.on_delete.sql().to_owned()),
                keys => (
                    keys.iter().map(target).collect::<Vec<_>>().join(", "),
                    String::new(),
                ),
            }
        };
        let keys = self.draft.keys_on(&column.key);
        let changed = keys.iter().any(|(at, _)| matches!(at, KeyRef::New(_)));
        let keys: Vec<NewForeignKey> = keys.into_iter().map(|(_, key)| key).collect();
        let read: Vec<NewForeignKey> = self
            .draft
            .foreign_keys()
            .iter()
            .map(NewForeignKey::from)
            .filter(|key| key.columns.iter().any(|(ours, _)| *ours == column.key))
            .collect();
        let (target, rule) = shown(&keys);
        let was = (column.read.is_some() && (changed || keys.len() != read.len())).then(|| {
            let (target, rule) = shown(&read);
            format!("{target} {rule}").trim().to_owned()
        });
        Text::new(target, Style::ForeignKey).note(rule).was(was)
    }

    fn column_lines(&self, needle: &str) -> Vec<Line> {
        self.draft
            .columns()
            .into_iter()
            .filter_map(|column| {
                let key = self.key_text(&column);
                // The cell names the strongest key alone, so another index
                // can change under it.
                let indexed = self.draft.cards().iter().any(|card| match &card.pending {
                    Pending::AddIndex { columns, .. } => columns.contains(&column.key),
                    Pending::DropIndex(index) => {
                        let read = |name: &String| column.key == ColumnKey::Read(name.clone());
                        index.columns.iter().any(read)
                    }
                    _ => false,
                });
                let foreign_key = self.foreign_key_text(&column);
                let mark = match column.state {
                    ColumnState::Unchanged if indexed || foreign_key.was.is_some() => Mark::Changed,
                    ColumnState::Unchanged => Mark::None,
                    ColumnState::Changed => Mark::Changed,
                    ColumnState::New => Mark::New,
                    ColumnState::Deleted => Mark::Deleted,
                };
                let def = &column.column;
                if self.keys_only && key.text.is_empty() && foreign_key.text.is_empty() {
                    return None;
                }
                let comment = def.comment.clone().unwrap_or_default();
                let texts = [&def.name, &def.data_type, &comment].map(String::as_str);
                if !self.shown(mark, needle, &texts) {
                    return None;
                }
                // What an edited column was, cell by cell.
                let read = column.read.as_ref().filter(|_| mark == Mark::Changed);
                let was = |now: String, then: Option<String>| then.filter(|then| *then != now);
                let nullable = |nullable: bool| if nullable { "Yes" } else { "No" }.to_owned();
                let dialect = self.driver.dialect();
                let default = default_text(def.default.as_ref(), def.nullable, dialect);
                let default_style = if def.default.is_none() {
                    Style::Muted
                } else {
                    Style::Code
                };
                Some(Line {
                    cells: vec![
                        Text::new(def.name.clone(), Style::Plain)
                            .was(was(def.name.clone(), read.map(|r| r.name.clone()))),
                        Text::new(def.data_type.clone(), Style::Code).was(was(
                            def.data_type.clone(),
                            read.map(|r| r.data_type.clone()),
                        )),
                        Text::new(nullable(def.nullable), Style::Plain).was(was(
                            nullable(def.nullable),
                            read.map(|r| nullable(r.nullable)),
                        )),
                        Text::new(default.clone(), default_style).was(was(
                            default,
                            read.map(|r| default_text(r.default.as_ref(), r.nullable, dialect)),
                        )),
                        key,
                        foreign_key,
                        Text::new(comment.clone(), Style::Plain).was(was(
                            comment,
                            read.map(|r| r.comment.clone().unwrap_or_default()),
                        )),
                    ],
                    mark,
                    target: Target::Column(column.key),
                })
            })
            .collect()
    }

    fn index_lines(&self, needle: &str) -> Vec<Line> {
        let kind = |primary: bool, unique: bool| match (primary, unique) {
            (true, _) => "Primary key",
            (false, true) => "Unique",
            (false, false) => "Index",
        };
        let read = self.draft.indexes().iter().map(|index| {
            let mark = if self.draft.dropped_index(&index.name).is_some() {
                Mark::Deleted
            } else {
                Mark::None
            };
            let kind = kind(index.primary, index.unique);
            (index.name.clone(), index.columns.join(", "), kind, mark)
        });
        let added = self.draft.added_indexes().into_iter().map(|(_, index)| {
            (
                index.name,
                index.columns.join(", "),
                kind(false, index.unique),
                Mark::New,
            )
        });
        read.chain(added)
            .filter(|(name, columns, _, mark)| self.shown(*mark, needle, &[name, columns]))
            .map(|(name, columns, kind, mark)| Line {
                cells: vec![
                    Text::new(name.clone(), Style::Plain),
                    Text::new(columns, Style::Plain),
                    Text::new(kind, Style::Plain),
                ],
                mark,
                target: Target::Index(name),
            })
            .collect()
    }

    fn key_lines(&self, needle: &str) -> Vec<Line> {
        let schema = &self.table.schema;
        let mut drafted = self.draft.added_keys();
        let read = self.draft.foreign_keys().iter().map(|key| {
            if self.draft.dropped_key(&key.name).is_some() {
                return (key.clone(), Mark::Deleted, None);
            }
            let changed = self.draft.changed_key(&key.name);
            match drafted.iter().position(|(id, _)| Some(*id) == changed) {
                Some(at) => (drafted.remove(at).1, Mark::Changed, Some(key)),
                None => (key.clone(), Mark::None, None),
            }
        });
        let read: Vec<_> = read.collect();
        let added = drafted.into_iter().map(|(_, key)| (key, Mark::New, None));
        read.into_iter()
            .chain(added)
            .filter_map(|(key, mark, read)| {
                let columns = key_columns(&key);
                let target = key_target(&key, schema);
                let was = |text: fn(&ForeignKey, &str) -> String| {
                    read.map(|read| text(read, schema))
                        .filter(|was| *was != text(&key, schema))
                };
                if !self.shown(mark, needle, &[&columns, &target, &key.name]) {
                    return None;
                }
                Some(Line {
                    cells: vec![
                        Text::new(columns, Style::Plain).was(was(|key, _| key_columns(key))),
                        Text::new("→", Style::Muted),
                        Text::new(target, Style::Plain).was(was(key_target)),
                        Text::new(key.on_delete.sql(), Style::Code)
                            .was(was(|key, _| key.on_delete.sql().to_owned())),
                        Text::new(key.on_update.sql(), Style::Code)
                            .was(was(|key, _| key.on_update.sql().to_owned())),
                        Text::new("", Style::Open),
                    ],
                    mark,
                    target: Target::Key {
                        name: key.name.clone(),
                        table: key.referenced_table.clone(),
                    },
                })
            })
            .collect()
    }

    fn used_by_lines(&self, needle: &str) -> Vec<Line> {
        let Load::Ready(keys) = &self.used_by else {
            return Vec::new();
        };
        let schema = &self.table.schema;
        keys.iter()
            .filter_map(|ReferencingKey { table, key }| {
                let theirs = format!("{} . {}", table_name(table, schema), key_columns(key));
                let ours = key_target(key, schema);
                if !self.shown(Mark::None, needle, &[&theirs, &key.name]) {
                    return None;
                }
                Some(Line {
                    cells: vec![
                        Text::new(theirs, Style::Plain),
                        Text::new("→", Style::Muted),
                        Text::new(ours, Style::Plain),
                        Text::new(key.on_delete.sql(), Style::Code),
                        Text::new(key.on_update.sql(), Style::Code),
                        Text::new("", Style::Open),
                    ],
                    mark: Mark::None,
                    target: Target::UsedBy(table.clone()),
                })
            })
            .collect()
    }

    /// The right-click menu of a line.
    pub(super) fn line_menu(
        this: &Entity<Self>,
        menu: PopupMenu,
        target: Target,
        mark: Mark,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let weak = this.downgrade();
        let (name, schema) = {
            let structure = this.read(cx);
            let name = match &target {
                Target::Column(key) => structure.draft.column(key).map(|column| column.name),
                Target::Index(name) | Target::Key { name, .. } => Some(name.clone()),
                Target::UsedBy(table) => Some(table.name.clone()),
            };
            (name, structure.table.schema.clone())
        };
        let opens = match &target {
            Target::Key { table, .. } | Target::UsedBy(table) => Some(table.clone()),
            Target::Column(_) | Target::Index(_) => None,
        };
        let menu = match &target {
            Target::Column(key) => Self::column_menu(this, menu, key, mark, window, cx),
            Target::Index(name) => Self::index_menu(this, menu, name, mark, cx),
            Target::Key { name, .. } => Self::key_menu(this, menu, name, mark, cx),
            Target::UsedBy(_) => menu,
        };
        menu.when_some(opens, |menu, table| {
            let label = format!("Open {}", table_name(&table, &schema));
            let weak = weak.clone();
            menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                weak.update(cx, |this, cx| this.open_table(table.clone(), cx))
                    .ok();
            }))
        })
        .when_some(name, |menu, name| {
            menu.item(PopupMenuItem::new("Copy name").on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(name.clone()))
            }))
        })
    }

    /// Rename, Nullable, Primary key (a new table), Move (where the
    /// store moves columns), and Delete column, or Undo delete.
    fn column_menu(
        this: &Entity<Self>,
        menu: PopupMenu,
        key: &ColumnKey,
        mark: Mark,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let weak = this.downgrade();
        let structure = this.read(cx);
        let column = structure.draft.column(key);
        let new_table = structure.draft.is_new_table();
        let in_key = structure.draft.in_primary_key(key);
        let moves = new_table || structure.driver.dialect().moves_columns();
        let others: Vec<(ColumnKey, String)> = structure
            .draft
            .columns()
            .into_iter()
            .filter(|other| &other.key != key && other.state != ColumnState::Deleted)
            .map(|other| (other.key, other.column.name))
            .collect();
        let item = |label: &str, run: Box<RunOnStructure>| {
            let weak = weak.clone();
            PopupMenuItem::new(label.to_string()).on_click(move |_, window, cx| {
                weak.update(cx, |this, cx| run(this, window, cx)).ok();
            })
        };
        if mark == Mark::Deleted {
            let name = column.map(|column| column.name).unwrap_or_default();
            return menu
                .item(item(
                    "Undo delete",
                    Box::new(move |this, _, cx| this.restore_column(&name, cx)),
                ))
                .separator();
        }
        let Some(column) = column else {
            return menu;
        };
        let menu = if structure.offers(NAME) {
            let key = key.clone();
            menu.item(item(
                "Rename",
                Box::new(move |this, window, cx| this.edit_cell(&key, NAME, window, cx)),
            ))
        } else {
            menu
        };
        if !structure.offers(NULLABLE) {
            return menu;
        }
        let menu = {
            let key = key.clone();
            menu.item(
                item(
                    "Nullable",
                    Box::new(move |this, _, cx| {
                        let label = format!("change Nullable of {}", this.column_name(&key));
                        this.step(label, |draft| {
                            draft.edit_column(&key, |column| column.nullable = !column.nullable)
                        });
                        this.refresh(cx);
                    }),
                )
                .checked(column.nullable),
            )
        };
        let menu = menu.when(new_table, |menu| {
            let key = key.clone();
            menu.item(
                item(
                    "Primary key",
                    Box::new(move |this, _, cx| {
                        this.step("change primary key", |draft| draft.toggle_primary_key(&key));
                        this.refresh(cx);
                    }),
                )
                .checked(in_key),
            )
        });
        let menu = if moves {
            let (key, weak) = (key.clone(), weak.clone());
            menu.submenu("Move", window, cx, move |menu, _, _| {
                let entry = |label: String, after: Option<ColumnKey>| {
                    let (key, weak) = (key.clone(), weak.clone());
                    PopupMenuItem::new(label).on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.move_column(&key, after.clone(), cx))
                            .ok();
                    })
                };
                let menu = menu
                    .scrollable(true)
                    .max_h(px(360.))
                    .item(entry("First".into(), None));
                others.iter().fold(menu, |menu, (other, name)| {
                    menu.item(entry(format!("After {name}"), Some(other.clone())))
                })
            })
        } else {
            menu
        };
        let key = key.clone();
        menu.separator()
            .item(item(
                "Delete column",
                Box::new(move |this, window, cx| this.delete_column(&key, window, cx)),
            ))
            .separator()
    }

    /// Delete index, or Undo delete. The primary key's index stays.
    fn index_menu(
        this: &Entity<Self>,
        menu: PopupMenu,
        name: &str,
        mark: Mark,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let weak = this.downgrade();
        let draft = &this.read(cx).draft;
        let primary = draft
            .indexes()
            .iter()
            .any(|index| index.name == name && index.primary);
        let name = name.to_owned();
        match (mark, draft.dropped_index(&name)) {
            (Mark::Deleted, Some(card)) => menu
                .item(PopupMenuItem::new("Undo delete").on_click(move |_, _, cx| {
                    weak.update(cx, |this, cx| this.undo(card, cx)).ok();
                }))
                .separator(),
            _ if primary => menu,
            _ => menu
                .item(
                    PopupMenuItem::new("Delete index").on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.drop_index(&name, cx)).ok();
                    }),
                )
                .separator(),
        }
    }

    /// Delete foreign key, or Undo delete.
    fn key_menu(
        this: &Entity<Self>,
        menu: PopupMenu,
        name: &str,
        mark: Mark,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let weak = this.downgrade();
        let name = name.to_owned();
        match (mark, this.read(cx).draft.dropped_key(&name)) {
            (Mark::Deleted, Some(card)) => menu
                .item(PopupMenuItem::new("Undo delete").on_click(move |_, _, cx| {
                    weak.update(cx, |this, cx| this.undo(card, cx)).ok();
                }))
                .separator(),
            _ => menu
                .item(
                    PopupMenuItem::new("Delete foreign key").on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.drop_key(&name, cx)).ok();
                    }),
                )
                .separator(),
        }
    }

    /// The number of lines in `section`, before the filter.
    fn count(&self, section: Section) -> Option<usize> {
        Some(match section {
            Section::Columns => self.draft.columns().len(),
            Section::Indexes => self.draft.indexes().len() + self.draft.added_indexes().len(),
            Section::ForeignKeys => {
                let drafted = self.draft.added_keys();
                let new = drafted
                    .iter()
                    .filter(|(id, _)| self.draft.key_as_read(*id).is_none());
                self.draft.foreign_keys().len() + new.count()
            }
            Section::UsedBy => match &self.used_by {
                Load::Ready(keys) => keys.len(),
                Load::Loading | Load::Failed(_) => return None,
            },
        })
    }

    /// The list of `section`.
    fn list(&self, section: Section) -> &Entity<TableState<List>> {
        match section {
            Section::Columns => &self.columns,
            Section::Indexes => &self.indexes,
            Section::ForeignKeys => &self.points_to,
            Section::UsedBy => &self.used_by_list,
        }
    }
}

impl Render for Structure {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(naming) = &mut self.naming {
            if naming.needs_name_focus {
                naming.needs_name_focus = false;
                naming.name.update(cx, |name, cx| name.focus(window, cx));
            }
            let ordered = schemas_current_first(&naming.schemas, &self.table.schema);
            let current = self.table.schema.clone();
            if naming.synced_schemas.0 != ordered || naming.synced_schemas.1 != current {
                let options: Vec<SchemaOption> = ordered
                    .iter()
                    .cloned()
                    .map(|name| SchemaOption { name })
                    .collect();
                let selected_index = ordered
                    .iter()
                    .position(|item| item == &current)
                    .map(|row| IndexPath::default().row(row));
                naming.schema_select.update(cx, |select, cx| {
                    select.set_items(SearchableVec::new(options), window, cx);
                    select.set_selected_index(selected_index, window, cx);
                });
                naming.synced_schemas = (ordered, current);
            }
        }
        let palette = Palette::of(cx);
        v_flex()
            .id("structure")
            .test_support()
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::focus_filter))
            .on_action(cx.listener(|this, _: &OpenReview, window, cx| this.open_review(window, cx)))
            .on_action(cx.listener(Self::edit_selected))
            .on_action(
                cx.listener(|this, _: &UndoEdit, window, cx| this.cross_step(true, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &RedoEdit, window, cx| this.cross_step(false, window, cx)),
            )
            .size_full()
            .bg(palette.background)
            .text_size(px(13.))
            .child(self.render_toolbar(&palette, cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(self.render_menu(&palette, cx))
                    .child(self.render_pane(&palette, cx)),
            )
            .children(self.render_popover(window, cx))
    }
}

impl Structure {
    fn render_toolbar(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let total = self.count(self.section).unwrap_or(0);
        let shown = self.list(self.section).read(cx).delegate().lines().len();
        let narrowed = shown != total;
        let count = SharedString::from(format!("{shown} of {total}"));
        let pending = self.draft.len();
        h_flex()
            .id("structure-toolbar")
            .min_h(px(40.))
            .flex_none()
            .px_2()
            .gap_2()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.panel)
            .child(view_switch(
                self.parent.clone(),
                View::Structure,
                !self.draft.is_new_table(),
                palette,
            ))
            .when_some(self.naming.as_ref(), |toolbar, naming| {
                toolbar
                    .child(
                        div()
                            .w(px(220.))
                            .child(Input::new(&naming.name).id("structure-table-name").small()),
                    )
                    .child(
                        div().w(px(170.)).child(
                            Select::new(&naming.schema_select)
                                .id("structure-table-schema")
                                .small()
                                .title_prefix("in ")
                                .accessibility_label("Schema")
                                .search_placeholder("Search schemas")
                                .menu_width(px(240.))
                                .menu_max_h(px(360.)),
                        ),
                    )
            })
            .child(
                div().w(px(280.)).child(
                    Input::new(&self.filter)
                        .id("structure-filter")
                        .small()
                        .cleanable(true)
                        .prefix(
                            crate::theme::lucide("search")
                                .size(px(13.))
                                .text_color(palette.muted),
                        )
                        .when(narrowed, |input| {
                            input.suffix(
                                div()
                                    .id("structure-filter-count")
                                    .test_support()
                                    .aria_label(count.clone())
                                    .text_size(px(11.))
                                    .text_color(palette.muted)
                                    .child(count.clone()),
                            )
                        }),
                ),
            )
            .when(self.section == Section::Columns, |toolbar| {
                toolbar.child(
                    Button::new("structure-keys-only")
                        .ghost()
                        .small()
                        .label("Keys only")
                        .selected(self.keys_only)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.keys_only = !this.keys_only;
                            this.refresh(cx);
                        })),
                )
            })
            .child(
                Button::new("structure-changed")
                    .ghost()
                    .small()
                    .label(match self.draft.len() {
                        0 => "Changed".to_string(),
                        n => format!("Changed  {n}"),
                    })
                    .selected(self.changed_only)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.changed_only = !this.changed_only;
                        this.refresh(cx);
                    })),
            )
            .when(
                self.section == Section::Columns && self.offers(TYPE),
                |toolbar| {
                    toolbar.child(
                        Button::new("structure-add-column")
                            .ghost()
                            .small()
                            .icon(lucide("plus"))
                            .label("Add column")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add_column(window, cx)),
                            ),
                    )
                },
            )
            .when(
                self.section == Section::Indexes && self.offers(KEY),
                |toolbar| {
                    let this = cx.entity().downgrade();
                    toolbar.child(
                        div()
                            .child(
                                Button::new("structure-add-index")
                                    .ghost()
                                    .small()
                                    .icon(lucide("plus"))
                                    .label("Add index")
                                    .selected(self.popover_at(&At::AddIndex))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_add_index(window, cx)
                                    })),
                            )
                            .on_prepaint(move |bounds, window, cx| {
                                this.update(cx, |this, cx| {
                                    this.set_anchor(&At::AddIndex, bounds, window, cx)
                                })
                                .ok();
                            }),
                    )
                },
            )
            .child(div().flex_1())
            .children((!self.history.is_empty()).then(|| {
                step_buttons(
                    self.history.undo_label(),
                    self.history.redo_label(),
                    cx.listener(|this, back: &bool, window, cx| {
                        this.commit_edit(window, cx);
                        this.cross_step(*back, window, cx);
                    }),
                )
            }))
            .when(pending > 0, |toolbar| {
                let count = SharedString::from(format!(
                    "{pending} {}",
                    if pending == 1 { "change" } else { "changes" }
                ));
                toolbar
                    .child(
                        div()
                            .id("structure-pending")
                            .test_support()
                            .aria_label(count.clone())
                            .text_size(px(12.))
                            .child(Label::new(count)),
                    )
                    .child(
                        Button::new("structure-discard")
                            .ghost()
                            .xsmall()
                            .label("Discard")
                            .on_click(cx.listener(|this, _, window, cx| this.discard(window, cx))),
                    )
            })
            .child(
                Button::new("structure-review-open")
                    .primary()
                    .xsmall()
                    .label("Review SQL")
                    .disabled(pending == 0 || self.new_name(cx).is_some_and(|name| name.is_empty()))
                    .on_click(cx.listener(|this, _, window, cx| this.open_review(window, cx))),
            )
    }

    fn render_menu(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("structure-sections")
            .w(px(200.))
            .h_full()
            .flex_none()
            .p_2()
            .gap(px(2.))
            .border_r_1()
            .border_color(palette.border)
            .bg(palette.panel)
            .children(Section::ALL.into_iter().map(|section| {
                let active = section == self.section;
                let count = self
                    .count(section)
                    .map_or_else(|| "…".to_string(), |count| count.to_string());
                h_flex()
                    .id(section.id())
                    .test_support()
                    .role(Role::Tab)
                    .aria_label(SharedString::from(format!("{} {count}", section.label())))
                    .aria_selected(active)
                    .h(px(28.))
                    .px_2()
                    .gap_2()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .when(active, |row| row.bg(palette.elevated))
                    .when(!active, |row| row.hover(|row| row.bg(palette.hover)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(if active { palette.text } else { palette.muted })
                            .child(section.label()),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(palette.muted)
                            .child(count),
                    )
                    .on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.set_section(section, window, cx)
                        }),
                    )
            }))
    }

    fn render_pane(&self, palette: &Palette, _: &mut Context<Self>) -> impl IntoElement {
        let table = |list: &Entity<TableState<List>>, label: &'static str| {
            DataTable::new(list)
                .focus_ring(false)
                .with_size(px(28.))
                .bordered(false)
                .accessibility_label(label)
        };
        let failed = match (&self.used_by, self.section) {
            (Load::Failed(error), Section::UsedBy) => Some(error.clone()),
            _ => {
                let unread = self.behind.as_ref().and_then(|behind| behind.error.clone());
                unread.or_else(|| self.notice.clone())
            }
        };
        let body = match self.section {
            Section::Columns => div()
                .id("structure-columns")
                .test_support()
                .size_full()
                .child(table(&self.columns, "Columns"))
                .into_any_element(),
            Section::Indexes => v_flex()
                .size_full()
                .child(
                    div()
                        .id("structure-indexes")
                        .test_support()
                        .flex_1()
                        .min_h_0()
                        .child(table(&self.indexes, "Indexes")),
                )
                .into_any_element(),
            Section::ForeignKeys => v_flex()
                .size_full()
                .child(section_title("Foreign keys", palette))
                .child(
                    div()
                        .id("structure-points-to")
                        .test_support()
                        .flex_1()
                        .min_h_0()
                        .child(table(&self.points_to, "Foreign keys")),
                )
                .child(section_title("Referenced by", palette))
                .child(
                    div()
                        .id("structure-used-by-keys")
                        .test_support()
                        .flex_1()
                        .min_h_0()
                        .child(table(&self.used_by_list, "Referenced by")),
                )
                .into_any_element(),
            Section::UsedBy => div()
                .id("structure-used-by")
                .test_support()
                .size_full()
                .child(table(&self.used_by_list, "Referenced by"))
                .into_any_element(),
        };
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .when_some(failed, |pane, error| {
                pane.child(
                    div()
                        .id("structure-error")
                        .test_support()
                        .aria_label(error.clone())
                        .px_3()
                        .py_2()
                        .text_size(px(12.))
                        .child(Label::new(error).text_color(palette.danger)),
                )
            })
            .child(div().flex_1().min_h_0().child(body))
    }
}

fn section_title(title: &'static str, palette: &Palette) -> impl IntoElement {
    h_flex()
        .h(px(32.))
        .flex_none()
        .px_3()
        .border_b_1()
        .border_color(palette.border)
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .child(Label::new(title).id(title).text_color(palette.text))
}
