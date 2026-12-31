//! The object tree of one open SQL connection: schemas, then their tables
//! and views. A schema loads its objects the first time it opens. The tree
//! lists the connection's "Databases to show", and the filter box narrows
//! that list.

use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

use gpui_kit::component::{
    Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::sql::{Dialect, SqlDriver, TableInfo, TableKind, TableRef, query::CatalogTable};

use crate::theme::{Palette, lucide};

const ROW_HEIGHT: Pixels = px(24.);
const INDENT: f32 = 14.;

/// Data that a driver call fills in.
pub enum Load<T> {
    Loading,
    Ready(T),
    Failed(SharedString),
}

/// The bulk-loaded tables of the schemas that the tree lists.
#[derive(Default)]
pub struct Catalog<'a> {
    pub tables: Vec<&'a CatalogTable>,
    /// Some schemas are not read yet.
    pub loading: bool,
    /// Some schemas are not even asked for: nobody did, or their tables
    /// changed since.
    pub unread: bool,
    pub failed: Option<SharedString>,
}

struct Schema {
    name: String,
    open: bool,
    /// `None` until the schema first opens.
    objects: Option<Load<Vec<TableInfo>>>,
    /// Bulk-loaded columns and keys of the schema's tables, for Quick Open
    /// and the foreign key search (`None` until first requested).
    columns: Option<Load<Vec<CatalogTable>>>,
    tables_open: bool,
    views_open: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Tables,
    Views,
}

impl Group {
    fn holds(self, kind: TableKind) -> bool {
        match self {
            Self::Tables => matches!(kind, TableKind::Table | TableKind::ForeignTable),
            Self::Views => matches!(kind, TableKind::View | TableKind::MaterializedView),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Tables => "Tables",
            Self::Views => "Views",
        }
    }
}

/// One visible line of the tree.
enum Row {
    Schema(usize),
    Group {
        schema: usize,
        group: Group,
        count: usize,
    },
    Object {
        schema: usize,
        object: usize,
    },
    Note {
        depth: usize,
        text: SharedString,
        error: bool,
    },
    /// Ends the list while "Databases to show" hides some schemas.
    ShowAll {
        total: usize,
    },
}

/// Whether the tree lists `schema`, from the three inputs that decide it:
/// the connection's "Databases to show" (`shown`, `None` for all), the
/// session's "Show all", and the filter box's lowercased text (`needle`).
///
/// Returns `None` to hide the schema, or the text its objects must hold.
/// A schema whose name holds the needle lists all of its objects, so a
/// database found by name shows its tables when opened. Any other schema
/// shows only while it is open with a loaded object that matches.
fn object_filter<'a>(
    schema: &Schema,
    shown: Option<&BTreeSet<String>>,
    show_all: bool,
    needle: &'a str,
) -> Option<&'a str> {
    if !show_all && shown.is_some_and(|shown| !shown.contains(&schema.name)) {
        return None;
    }
    if schema.name.to_lowercase().contains(needle) {
        return Some("");
    }
    let object_matches = schema.open
        && matches!(&schema.objects, Some(Load::Ready(objects))
            if objects.iter().any(|object| object.name.to_lowercase().contains(needle)));
    object_matches.then_some(needle)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeEvent {
    OpenTable(TableRef),
    /// Open a new query tab that reads the table.
    OpenInEditor(TableRef),
    /// Open a New table tab in this schema.
    NewTable(String),
    RenameTable(TableRef),
    DeleteTable(TableRef),
}

/// The last read of each schema's columns, by the schema's name. A read
/// that began before the schema's tables changed is out of date when its
/// answer comes.
#[derive(Default)]
struct ColumnReads {
    last: HashMap<String, u64>,
    count: u64,
}

impl ColumnReads {
    /// Starts a read of `schemas`, and returns what names it.
    fn begin(&mut self, schemas: &[String]) -> u64 {
        self.count += 1;
        let read = schemas.iter().map(|name| (name.clone(), self.count));
        self.last.extend(read);
        self.count
    }

    /// The tables of `schema` changed.
    fn forget(&mut self, schema: &str) {
        self.last.remove(schema);
    }

    fn is_last(&self, schema: &str, read: u64) -> bool {
        self.last.get(schema) == Some(&read)
    }
}

pub struct ObjectTree {
    driver: Arc<dyn SqlDriver>,
    /// The schema to open when the schemas load.
    open: Option<String>,
    /// The connection's "Databases to show"; `None` lists every schema.
    shown: Option<BTreeSet<String>>,
    /// The user clicked "Show all": list every schema while the tree lives.
    show_all: bool,
    schemas: Load<Vec<Schema>>,
    generation: u64,
    column_reads: ColumnReads,
    load_visible_when_ready: bool,
    load_columns_when_ready: bool,
    filter: Entity<InputState>,
    selected: Option<TableRef>,
    scroll: UniformListScrollHandle,
    _filter_events: Subscription,
}

impl EventEmitter<TreeEvent> for ObjectTree {}

impl ObjectTree {
    /// A tree over the schemas of `driver` that lists `shown` (all when
    /// `None`) and opens `open`, or the only schema.
    pub fn new(
        driver: Arc<dyn SqlDriver>,
        open: Option<String>,
        shown: Option<BTreeSet<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = format!("Filter {} and tables", schemas_word(driver.dialect()));
        let filter = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .clean_on_escape()
        });
        let filter_events = cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let mut tree = Self {
            driver,
            open,
            shown,
            show_all: false,
            schemas: Load::Loading,
            generation: 0,
            column_reads: ColumnReads::default(),
            load_visible_when_ready: false,
            load_columns_when_ready: false,
            filter,
            selected: None,
            scroll: UniformListScrollHandle::new(),
            _filter_events: filter_events,
        };
        tree.reload(cx);
        tree
    }

    pub fn show_all(&self) -> bool {
        self.show_all
    }

    pub fn loaded_tables(&self) -> Vec<(TableRef, TableKind)> {
        let Load::Ready(schemas) = &self.schemas else {
            return Vec::new();
        };
        loaded_tables_from(schemas, self.shown.as_ref(), self.show_all)
    }

    /// Loaded `(table, column_name)` pairs across visible schemas for Quick Open.
    pub fn loaded_columns(&self) -> Vec<(TableRef, String)> {
        let Load::Ready(schemas) = &self.schemas else {
            return Vec::new();
        };
        loaded_columns_from(schemas, self.shown.as_ref(), self.show_all)
    }

    /// The columns and keys of the listed tables, as far as
    /// [`Self::load_visible_columns`] has read them.
    pub fn catalog(&self) -> Catalog<'_> {
        let schemas = match &self.schemas {
            Load::Ready(schemas) => schemas.as_slice(),
            Load::Loading => {
                return Catalog {
                    loading: true,
                    ..Catalog::default()
                };
            }
            Load::Failed(error) => {
                return Catalog {
                    failed: Some(error.clone()),
                    ..Catalog::default()
                };
            }
        };
        let mut catalog = Catalog::default();
        for schema in schemas {
            if object_filter(schema, self.shown.as_ref(), self.show_all, "").is_none() {
                continue;
            }
            match &schema.columns {
                Some(Load::Ready(tables)) => catalog.tables.extend(tables),
                Some(Load::Loading) => catalog.loading = true,
                Some(Load::Failed(error)) => catalog.failed = Some(error.clone()),
                None => (catalog.loading, catalog.unread) = (true, true),
            }
        }
        catalog
    }

    /// Names of schemas currently visible under the connection's database filter.
    pub fn visible_schemas(&self) -> Vec<String> {
        let Load::Ready(schemas) = &self.schemas else {
            return Vec::new();
        };
        schemas
            .iter()
            .filter(|schema| {
                object_filter(schema, self.shown.as_ref(), self.show_all, "").is_some()
            })
            .map(|schema| schema.name.clone())
            .collect()
    }

    /// The schema a new table goes in when nothing else picks one: the
    /// schema the tree opened, or else the first it lists.
    pub fn default_schema(&self) -> Option<String> {
        let Load::Ready(schemas) = &self.schemas else {
            return None;
        };
        default_schema_from(
            schemas,
            self.open.as_deref(),
            self.shown.as_ref(),
            self.show_all,
        )
    }

    pub fn load_visible_schemas(&mut self, cx: &mut Context<Self>) {
        match &self.schemas {
            Load::Loading => {
                self.load_visible_when_ready = true;
            }
            Load::Failed(_) => {}
            Load::Ready(schemas) => {
                let indices = unloaded_visible_schemas(schemas, self.shown.as_ref(), self.show_all);
                for index in indices {
                    self.load_schema(index, cx);
                }
            }
        }
    }

    /// Lazily bulk-loads the columns and keys of every visible schema not yet
    /// cached, using one `catalog_tables` call per batch.
    pub fn load_visible_columns(&mut self, cx: &mut Context<Self>) {
        let Load::Ready(schemas) = &mut self.schemas else {
            if matches!(self.schemas, Load::Loading) {
                self.load_columns_when_ready = true;
            }
            return;
        };
        let mut requested = Vec::new();
        for schema in schemas.iter_mut() {
            let visible = object_filter(schema, self.shown.as_ref(), self.show_all, "").is_some();
            if visible && matches!(schema.columns, None | Some(Load::Failed(_))) {
                schema.columns = Some(Load::Loading);
                requested.push(schema.name.clone());
            }
        }
        if requested.is_empty() {
            return;
        }
        let generation = self.generation;
        let read = self.column_reads.begin(&requested);
        let driver = self.driver.clone();
        let names = requested.clone();
        let loading = krust_core::spawn(async move { driver.catalog_tables(&names).await });
        cx.spawn(async move |this, cx| {
            let result = loading.await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                let Load::Ready(schemas) = &mut this.schemas else {
                    return;
                };
                requested.retain(|name| this.column_reads.is_last(name, read));
                match result {
                    Ok(Ok(catalog_tables)) => {
                        let mut by_schema: HashMap<String, Vec<CatalogTable>> = requested
                            .into_iter()
                            .map(|name| (name, Vec::new()))
                            .collect();
                        for table in catalog_tables {
                            if let Some(list) = by_schema.get_mut(&table.schema) {
                                list.push(table);
                            }
                        }
                        for schema in schemas.iter_mut() {
                            if let Some(tables) = by_schema.remove(&schema.name) {
                                schema.columns = Some(Load::Ready(tables));
                            }
                        }
                    }
                    Ok(Err(error)) => {
                        let msg: SharedString = error.to_string().into();
                        for schema in schemas.iter_mut() {
                            if requested.iter().any(|name| name == &schema.name) {
                                schema.columns = Some(Load::Failed(msg.clone()));
                            }
                        }
                    }
                    Err(error) => {
                        let msg: SharedString = format!("the call stopped: {error}").into();
                        for schema in schemas.iter_mut() {
                            if requested.iter().any(|name| name == &schema.name) {
                                schema.columns = Some(Load::Failed(msg.clone()));
                            }
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn loading_visible_schemas(&self) -> usize {
        let Load::Ready(schemas) = &self.schemas else {
            return 0;
        };
        loading_visible_schema_count(schemas, self.shown.as_ref(), self.show_all)
    }

    pub fn is_loading_schemas(&self) -> bool {
        matches!(self.schemas, Load::Loading)
    }

    /// Reads the schemas again. Opens the schema the tree was made to open,
    /// or the only schema.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.schemas = Load::Loading;
        cx.notify();
        let driver = self.driver.clone();
        let loading = krust_core::spawn(async move { driver.schemas().await });
        cx.spawn(async move |this, cx| {
            let result = loading.await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.schemas = match result {
                    Ok(Ok(names)) => {
                        let first = names
                            .iter()
                            .position(|name| Some(name) == this.open.as_ref())
                            .or((names.len() == 1).then_some(0));
                        let schemas: Vec<Schema> = names
                            .into_iter()
                            .map(|name| Schema {
                                name,
                                open: false,
                                objects: None,
                                columns: None,
                                tables_open: true,
                                views_open: false,
                            })
                            .collect();
                        let first = first.filter(|&index| {
                            object_filter(&schemas[index], this.shown.as_ref(), this.show_all, "")
                                .is_some()
                        });
                        this.schemas = Load::Ready(schemas);
                        if let Some(first) = first {
                            this.toggle_schema(first, cx);
                        }
                        if std::mem::take(&mut this.load_visible_when_ready) {
                            this.load_visible_schemas(cx);
                        }
                        if std::mem::take(&mut this.load_columns_when_ready) {
                            this.load_visible_columns(cx);
                        }
                        cx.notify();
                        return;
                    }
                    Ok(Err(error)) => Load::Failed(error.to_string().into()),
                    Err(error) => Load::Failed(error.to_string().into()),
                };
                this.load_visible_when_ready = false;
                this.load_columns_when_ready = false;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Reads the tables of schema `name` again, once a table in it was
    /// created, renamed or deleted. A closed schema reads them when it opens.
    pub fn reload_schema(&mut self, name: &str, cx: &mut Context<Self>) {
        let Load::Ready(schemas) = &mut self.schemas else {
            return;
        };
        let Some(index) = schemas.iter().position(|schema| schema.name == name) else {
            return;
        };
        schemas[index].objects = None;
        schemas[index].columns = None;
        self.column_reads.forget(name);
        if schemas[index].open {
            self.load_schema(index, cx);
        }
        cx.notify();
    }

    fn load_schema(&mut self, index: usize, cx: &mut Context<Self>) {
        let Load::Ready(schemas) = &mut self.schemas else {
            return;
        };
        let Some(schema) = schemas.get_mut(index) else {
            return;
        };
        if matches!(schema.objects, Some(Load::Loading | Load::Ready(_))) {
            return;
        }
        schema.objects = Some(Load::Loading);
        let generation = self.generation;
        let driver = self.driver.clone();
        let name = schema.name.clone();
        let loading = krust_core::spawn(async move { driver.tables(&name).await });
        cx.spawn(async move |this, cx| {
            let result = loading.await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                if let Load::Ready(schemas) = &mut this.schemas
                    && let Some(schema) = schemas.get_mut(index)
                {
                    schema.objects = Some(match result {
                        Ok(Ok(objects)) => Load::Ready(objects),
                        Ok(Err(error)) => Load::Failed(error.to_string().into()),
                        Err(error) => Load::Failed(error.to_string().into()),
                    });
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn toggle_schema(&mut self, index: usize, cx: &mut Context<Self>) {
        let Load::Ready(schemas) = &mut self.schemas else {
            return;
        };
        let schema = &mut schemas[index];
        schema.open = !schema.open;
        let should_load = schema.open;
        if should_load {
            self.load_schema(index, cx);
        } else {
            cx.notify();
        }
    }

    fn toggle_group(&mut self, index: usize, group: Group, cx: &mut Context<Self>) {
        if let Load::Ready(schemas) = &mut self.schemas {
            let open = match group {
                Group::Tables => &mut schemas[index].tables_open,
                Group::Views => &mut schemas[index].views_open,
            };
            *open = !*open;
            cx.notify();
        }
    }

    fn open_object(&mut self, schema: usize, object: usize, cx: &mut Context<Self>) {
        if let Load::Ready(schemas) = &self.schemas
            && let Some(Load::Ready(objects)) = &schemas[schema].objects
        {
            let table = TableRef::new(&schemas[schema].name, &objects[object].name);
            self.selected = Some(table.clone());
            cx.emit(TreeEvent::OpenTable(table));
            cx.notify();
        }
    }

    /// The visible rows, after "Databases to show" and the filter box
    /// ([`object_filter`]). Filter text opens every group so matches show.
    fn rows(&self, cx: &App) -> Vec<Row> {
        let filter_text = self.filter.read(cx).value().trim().to_lowercase();
        let word = schemas_word(self.driver.dialect());
        let mut rows = Vec::new();
        let schemas = match &self.schemas {
            Load::Loading => {
                rows.push(note(0, format!("Loading {word}…"), false));
                return rows;
            }
            Load::Failed(error) => {
                rows.push(note(0, error.clone(), true));
                return rows;
            }
            Load::Ready(schemas) => schemas,
        };
        if schemas.is_empty() {
            rows.push(note(0, format!("No {word}"), false));
        }
        let shown = self.shown.as_ref();
        for (index, schema) in schemas.iter().enumerate() {
            let Some(needle) = object_filter(schema, shown, self.show_all, &filter_text) else {
                continue;
            };
            rows.push(Row::Schema(index));
            if !schema.open {
                continue;
            }
            let objects = match &schema.objects {
                None | Some(Load::Loading) => {
                    rows.push(note(1, "Loading…", false));
                    continue;
                }
                Some(Load::Failed(error)) => {
                    rows.push(note(1, error.clone(), true));
                    continue;
                }
                Some(Load::Ready(objects)) => objects,
            };
            let mut any = false;
            for group in [Group::Tables, Group::Views] {
                let members: Vec<usize> = objects
                    .iter()
                    .enumerate()
                    .filter(|(_, object)| {
                        group.holds(object.kind) && object.name.to_lowercase().contains(needle)
                    })
                    .map(|(index, _)| index)
                    .collect();
                if members.is_empty() {
                    continue;
                }
                any = true;
                rows.push(Row::Group {
                    schema: index,
                    group,
                    count: members.len(),
                });
                let open = !needle.is_empty()
                    || match group {
                        Group::Tables => schema.tables_open,
                        Group::Views => schema.views_open,
                    };
                if open {
                    rows.extend(members.into_iter().map(|object| Row::Object {
                        schema: index,
                        object,
                    }));
                }
            }
            if !any {
                rows.push(note(1, "No tables or views", false));
            }
        }
        if rows.is_empty() && !filter_text.is_empty() {
            rows.push(note(0, "No matches", false));
        }
        if schemas
            .iter()
            .any(|schema| object_filter(schema, shown, self.show_all, "").is_none())
        {
            rows.push(Row::ShowAll {
                total: schemas.len(),
            });
        }
        rows
    }

    fn render_row(&self, row: &Row, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Load::Ready(schemas) = &self.schemas else {
            return self.render_note(0, &note_text(row), false, palette);
        };
        match *row {
            Row::Schema(index) => {
                let schema = &schemas[index];
                tree_row(
                    SharedString::from(format!("schema:{}", schema.name)),
                    0,
                    Some(schema.open),
                    lucide("folder").text_color(palette.muted),
                    schema.name.clone().into(),
                    None,
                    false,
                    *palette,
                    cx.listener(move |this, _, _, cx| this.toggle_schema(index, cx)),
                )
                .context_menu({
                    let tree = cx.entity().downgrade();
                    let schema = schema.name.clone();
                    move |menu, _, _| schema_menu(menu, tree.clone(), schema.clone())
                })
                .into_any_element()
            }
            Row::Group {
                schema,
                group,
                count,
            } => {
                let open = match group {
                    Group::Tables => schemas[schema].tables_open,
                    Group::Views => schemas[schema].views_open,
                };
                let icon = match group {
                    Group::Tables => "table",
                    Group::Views => "eye",
                };
                let row = tree_row(
                    SharedString::from(format!(
                        "group:{}:{}",
                        schemas[schema].name,
                        group.label().to_lowercase()
                    )),
                    1,
                    Some(open),
                    lucide(icon).text_color(palette.muted),
                    group.label().into(),
                    Some(count.to_string().into()),
                    false,
                    *palette,
                    cx.listener(move |this, _, _, cx| this.toggle_group(schema, group, cx)),
                );
                if group == Group::Views {
                    return row.into_any_element();
                }
                row.context_menu({
                    let tree = cx.entity().downgrade();
                    let schema = schemas[schema].name.clone();
                    move |menu, _, _| schema_menu(menu, tree.clone(), schema.clone())
                })
                .into_any_element()
            }
            Row::Object { schema, object } => {
                let Some(Load::Ready(objects)) = &schemas[schema].objects else {
                    return div().into_any_element();
                };
                let info = &objects[object];
                let selected = self.selected.as_ref().is_some_and(|table| {
                    table.schema == schemas[schema].name && table.name == info.name
                });
                let icon = match info.kind {
                    TableKind::Table | TableKind::ForeignTable => "table",
                    TableKind::View | TableKind::MaterializedView => "eye",
                };
                tree_row(
                    SharedString::from(format!("table:{}.{}", schemas[schema].name, info.name)),
                    2,
                    None,
                    lucide(icon).text_color(if selected {
                        palette.accent
                    } else {
                        palette.muted
                    }),
                    info.name.clone().into(),
                    None,
                    selected,
                    *palette,
                    cx.listener(move |this, _, _, cx| this.open_object(schema, object, cx)),
                )
                .context_menu({
                    let tree = cx.entity().downgrade();
                    let table = TableRef::new(&schemas[schema].name, &info.name);
                    let kind = info.kind;
                    move |menu, _, _| table_menu(menu, tree.clone(), table.clone(), kind)
                })
                .into_any_element()
            }
            Row::Note {
                depth,
                ref text,
                error,
            } => self.render_note(depth, text, error, palette),
            Row::ShowAll { total } => {
                let label = SharedString::from(format!(
                    "Show all {total} {}",
                    schemas_word(self.driver.dialect())
                ));
                h_flex()
                    .id("tree-show-all")
                    .test_support()
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .h(ROW_HEIGHT)
                    .mx_1()
                    // Under the schema names, past the chevron column.
                    .pl(px(24.))
                    .pr_2()
                    .gap(px(6.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .text_color(palette.muted)
                    .hover(|row| row.bg(palette.hover).text_color(palette.text))
                    .child(
                        lucide("list")
                            .size(px(14.))
                            .flex_none()
                            .text_color(palette.muted),
                    )
                    .child(label)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_all = true;
                        cx.notify();
                    }))
                    .into_any_element()
            }
        }
    }

    fn render_note(
        &self,
        depth: usize,
        text: &SharedString,
        error: bool,
        palette: &Palette,
    ) -> AnyElement {
        div()
            .h(ROW_HEIGHT)
            .flex()
            .items_center()
            .pl(px(28. + depth as f32 * INDENT))
            .pr_2()
            .text_size(px(12.))
            .text_color(if error { palette.danger } else { palette.muted })
            .overflow_hidden()
            .child(text.clone())
            .into_any_element()
    }
}

fn default_schema_from(
    schemas: &[Schema],
    open: Option<&str>,
    shown: Option<&BTreeSet<String>>,
    show_all: bool,
) -> Option<String> {
    let mut visible = schemas
        .iter()
        .filter(|schema| object_filter(schema, shown, show_all, "").is_some());
    let first = visible.clone().next();
    visible
        .find(|schema| Some(schema.name.as_str()) == open)
        .or(first)
        .map(|schema| schema.name.clone())
}

fn loaded_tables_from(
    schemas: &[Schema],
    shown: Option<&BTreeSet<String>>,
    show_all: bool,
) -> Vec<(TableRef, TableKind)> {
    schemas
        .iter()
        .filter(|schema| object_filter(schema, shown, show_all, "").is_some())
        .filter_map(|schema| match &schema.objects {
            Some(Load::Ready(objects)) => Some((&schema.name, objects)),
            _ => None,
        })
        .flat_map(|(schema_name, objects)| {
            objects
                .iter()
                .map(move |info| (TableRef::new(schema_name, &info.name), info.kind))
        })
        .collect()
}

fn loaded_columns_from(
    schemas: &[Schema],
    shown: Option<&BTreeSet<String>>,
    show_all: bool,
) -> Vec<(TableRef, String)> {
    schemas
        .iter()
        .filter(|schema| object_filter(schema, shown, show_all, "").is_some())
        .filter_map(|schema| match &schema.columns {
            Some(Load::Ready(tables)) => Some(tables),
            _ => None,
        })
        .flat_map(|tables| {
            tables.iter().flat_map(|table| {
                let at = TableRef::new(&table.schema, &table.name);
                let columns = table.columns.iter();
                columns.map(move |info| (at.clone(), info.column.name.clone()))
            })
        })
        .collect()
}

fn unloaded_visible_schemas(
    schemas: &[Schema],
    shown: Option<&BTreeSet<String>>,
    show_all: bool,
) -> Vec<usize> {
    schemas
        .iter()
        .enumerate()
        .filter(|(_, schema)| {
            schema.objects.is_none() && object_filter(schema, shown, show_all, "").is_some()
        })
        .map(|(index, _)| index)
        .collect()
}

fn loading_visible_schema_count(
    schemas: &[Schema],
    shown: Option<&BTreeSet<String>>,
    show_all: bool,
) -> usize {
    schemas
        .iter()
        .filter(|schema| {
            matches!(schema.objects, Some(Load::Loading))
                && object_filter(schema, shown, show_all, "").is_some()
        })
        .count()
}

/// What the tree's top level is called: a MariaDB schema is a database.
fn schemas_word(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::Postgres => "schemas",
        Dialect::MariaDb => "databases",
    }
}

fn note(depth: usize, text: impl Into<SharedString>, error: bool) -> Row {
    Row::Note {
        depth,
        text: text.into(),
        error,
    }
}

fn note_text(row: &Row) -> SharedString {
    match row {
        Row::Note { text, .. } => text.clone(),
        _ => SharedString::default(),
    }
}

/// The right-click menu of a schema row and its Tables group.
fn schema_menu(menu: PopupMenu, tree: WeakEntity<ObjectTree>, schema: String) -> PopupMenu {
    menu.item(PopupMenuItem::new("New table").on_click(move |_, _, cx| {
        tree.update(cx, |_, cx| cx.emit(TreeEvent::NewTable(schema.clone())))
            .ok();
    }))
}

/// The right-click menu of a table or view row (`F4b`). A table also
/// renames and deletes (`P11`).
fn table_menu(
    menu: PopupMenu,
    tree: WeakEntity<ObjectTree>,
    table: TableRef,
    kind: TableKind,
) -> PopupMenu {
    let item = |label: &'static str,
                run: fn(&mut ObjectTree, TableRef, &mut Context<ObjectTree>)| {
        let tree = tree.clone();
        let table = table.clone();
        PopupMenuItem::new(label).on_click(move |_, _, cx| {
            tree.update(cx, |tree, cx| run(tree, table.clone(), cx))
                .ok();
        })
    };
    menu.item(item("Open", |tree, table, cx| {
        tree.selected = Some(table.clone());
        cx.emit(TreeEvent::OpenTable(table));
        cx.notify();
    }))
    .item(item("Open in SQL editor", |_, table, cx| {
        cx.emit(TreeEvent::OpenInEditor(table));
    }))
    .separator()
    .item(item("Copy name", |_, table, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(table.name));
    }))
    .when(kind == TableKind::Table, |menu| {
        menu.separator()
            .item(item("Rename table", |_, table, cx| {
                cx.emit(TreeEvent::RenameTable(table));
            }))
            .item(item("Delete table", |_, table, cx| {
                cx.emit(TreeEvent::DeleteTable(table));
            }))
    })
}

#[allow(clippy::too_many_arguments)]
fn tree_row<F: Fn(&ClickEvent, &mut Window, &mut App) + 'static>(
    id: SharedString,
    depth: usize,
    open: Option<bool>,
    icon: gpui_kit::component::Icon,
    label: SharedString,
    count: Option<SharedString>,
    selected: bool,
    palette: Palette,
    on_click: F,
) -> impl IntoElement + InteractiveElement + ParentElement + Styled {
    h_flex()
        .id(id)
        .on_click(on_click)
        .test_support()
        .role(Role::TreeItem)
        .aria_label(label.clone())
        .aria_selected(selected)
        .when_some(open, |row, open| row.aria_expanded(open))
        .h(ROW_HEIGHT)
        .mx_1()
        .pl(px(6. + depth as f32 * INDENT))
        .pr_2()
        .gap(px(6.))
        .rounded(px(4.))
        .cursor_pointer()
        .text_size(px(13.))
        .when(selected, |row| row.bg(palette.accent.opacity(0.14)))
        .when(!selected, |row| row.hover(|row| row.bg(palette.hover)))
        .child(div().w(px(12.)).flex_none().when_some(open, |slot, open| {
            slot.child(
                lucide(if open {
                    "chevron-down"
                } else {
                    "chevron-right"
                })
                .size(px(12.))
                .text_color(palette.muted),
            )
        }))
        .child(icon.size(px(14.)).flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(label),
        )
        .when_some(count, |row, count| {
            row.child(
                div()
                    .text_size(px(11.))
                    .text_color(palette.muted)
                    .child(count),
            )
        })
}

impl Render for ObjectTree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let count = self.rows(cx).len();
        v_flex()
            .size_full()
            .child(
                div().px_2().pb_2().child(
                    Input::new(&self.filter)
                        .id("tree-filter")
                        .small()
                        .cleanable(true)
                        .prefix(lucide("search").size(px(13.)).text_color(palette.muted)),
                ),
            )
            .child(
                uniform_list(
                    "object-tree",
                    count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        let palette = Palette::of(cx);
                        let rows = this.rows(cx);
                        range
                            .filter_map(|index| rows.get(index))
                            .map(|row| this.render_row(row, &palette, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.scroll)
                .flex_1(),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use krust_core::{
        model::{Column, ColumnKind},
        sql::{ColumnInfo, TableInfo, TableKind, TableRef, query::CatalogTable},
    };

    use super::{
        ColumnReads, Load, Schema, default_schema_from, loaded_columns_from, loaded_tables_from,
        loading_visible_schema_count, unloaded_visible_schemas,
    };

    #[test]
    fn a_read_from_before_a_change_is_out_of_date() {
        let mut reads = ColumnReads::default();
        let first = reads.begin(&["app".into(), "crm".into()]);
        assert!(reads.is_last("app", first));
        reads.forget("app");
        assert!(!reads.is_last("app", first));
        // The next one does not bring the first back.
        let second = reads.begin(&["app".into()]);
        assert!(!reads.is_last("app", first) && reads.is_last("app", second));
        assert!(reads.is_last("crm", first));
    }

    fn ready_schema(name: &str, open: bool, objects: Vec<(&str, TableKind)>) -> Schema {
        Schema {
            name: name.into(),
            open,
            objects: Some(Load::Ready(
                objects
                    .into_iter()
                    .map(|(table, kind)| TableInfo {
                        name: table.into(),
                        kind,
                    })
                    .collect(),
            )),
            columns: None,
            tables_open: true,
            views_open: false,
        }
    }

    fn catalog_table(schema: &str, name: &str, columns: &[&str]) -> CatalogTable {
        CatalogTable {
            schema: schema.into(),
            name: name.into(),
            kind: TableKind::Table,
            columns: columns
                .iter()
                .map(|name| ColumnInfo {
                    column: Column {
                        name: name.to_string(),
                        db_type: "integer".into(),
                        kind: ColumnKind::Integer,
                    },
                    nullable: false,
                    default: None,
                    comment: None,
                    collation: None,
                    on_update: None,
                    attributes: Vec::new(),
                    check: None,
                    generated: false,
                })
                .collect(),
            keys: Vec::new(),
        }
    }

    #[test]
    fn loaded_tables_excludes_databases_hidden_by_shown_schemas() {
        let schemas = vec![
            ready_schema("billing", true, vec![("invoices", TableKind::Table)]),
            ready_schema(
                "internal",
                true,
                vec![
                    ("audit_log", TableKind::Table),
                    ("active_users", TableKind::View),
                ],
            ),
            Schema {
                name: "unloaded".into(),
                open: false,
                objects: None,
                columns: None,
                tables_open: true,
                views_open: false,
            },
        ];
        let shown = BTreeSet::from(["billing".to_owned()]);

        let filtered = loaded_tables_from(&schemas, Some(&shown), false);
        assert_eq!(
            filtered,
            vec![(TableRef::new("billing", "invoices"), TableKind::Table)]
        );

        let revealed = loaded_tables_from(&schemas, Some(&shown), true);
        assert_eq!(
            revealed,
            vec![
                (TableRef::new("billing", "invoices"), TableKind::Table),
                (TableRef::new("internal", "audit_log"), TableKind::Table),
                (TableRef::new("internal", "active_users"), TableKind::View),
            ]
        );

        let all = loaded_tables_from(&schemas, None, false);
        assert_eq!(all, revealed);
    }

    #[test]
    fn loaded_columns_excludes_hidden_schemas_and_reveals_on_show_all() {
        let mut visible = ready_schema("billing", true, vec![("invoices", TableKind::Table)]);
        visible.columns = Some(Load::Ready(vec![catalog_table(
            "billing",
            "invoices",
            &["id", "total_cents"],
        )]));
        let mut hidden = ready_schema("internal", false, vec![("audit", TableKind::Table)]);
        hidden.columns = Some(Load::Ready(vec![catalog_table(
            "internal",
            "audit",
            &["secret_token"],
        )]));
        let schemas = vec![visible, hidden];
        let shown = BTreeSet::from(["billing".to_owned()]);

        assert_eq!(
            loaded_columns_from(&schemas, Some(&shown), false),
            vec![
                (TableRef::new("billing", "invoices"), "id".into()),
                (TableRef::new("billing", "invoices"), "total_cents".into()),
            ]
        );
        assert_eq!(
            loaded_columns_from(&schemas, Some(&shown), true),
            vec![
                (TableRef::new("billing", "invoices"), "id".into()),
                (TableRef::new("billing", "invoices"), "total_cents".into()),
                (TableRef::new("internal", "audit"), "secret_token".into()),
            ]
        );
    }

    #[test]
    fn loaded_tables_keeps_tables_from_collapsed_visible_schema() {
        let schemas = vec![ready_schema(
            "public",
            false,
            vec![("big_table", TableKind::Table)],
        )];

        let tables = loaded_tables_from(&schemas, None, false);
        assert_eq!(
            tables,
            vec![(TableRef::new("public", "big_table"), TableKind::Table)]
        );
    }

    #[test]
    fn unloaded_visible_schemas_skips_hidden_loading_ready_and_failed() {
        let schemas = vec![
            ready_schema("ready_db", true, vec![("a", TableKind::Table)]),
            Schema {
                name: "closed_visible".into(),
                open: false,
                objects: None,
                columns: None,
                tables_open: true,
                views_open: false,
            },
            Schema {
                name: "loading_visible".into(),
                open: false,
                objects: Some(Load::Loading),
                columns: None,
                tables_open: true,
                views_open: false,
            },
            Schema {
                name: "failed_visible".into(),
                open: false,
                objects: Some(Load::Failed("permission denied".into())),
                columns: None,
                tables_open: true,
                views_open: false,
            },
            Schema {
                name: "hidden_unloaded".into(),
                open: false,
                objects: None,
                columns: None,
                tables_open: true,
                views_open: false,
            },
            Schema {
                name: "hidden_loading".into(),
                open: false,
                objects: Some(Load::Loading),
                columns: None,
                tables_open: true,
                views_open: false,
            },
        ];
        let shown = BTreeSet::from([
            "ready_db".to_owned(),
            "closed_visible".to_owned(),
            "loading_visible".to_owned(),
            "failed_visible".to_owned(),
        ]);

        assert_eq!(
            unloaded_visible_schemas(&schemas, Some(&shown), false),
            vec![1]
        );
        assert_eq!(
            loading_visible_schema_count(&schemas, Some(&shown), false),
            1
        );

        assert_eq!(
            unloaded_visible_schemas(&schemas, Some(&shown), true),
            vec![1, 4]
        );
        assert_eq!(
            loading_visible_schema_count(&schemas, Some(&shown), true),
            2
        );
    }

    #[test]
    fn default_schema_is_the_opened_one_or_the_first_shown() {
        let schemas = vec![
            ready_schema("analytics", false, vec![]),
            ready_schema("billing", false, vec![]),
            ready_schema("public", true, vec![]),
        ];
        let shown = BTreeSet::from(["billing".to_owned(), "public".to_owned()]);

        assert_eq!(
            default_schema_from(&schemas, Some("public"), None, false).as_deref(),
            Some("public")
        );
        assert_eq!(
            default_schema_from(&schemas, None, None, false).as_deref(),
            Some("analytics")
        );
        assert_eq!(
            default_schema_from(&schemas, None, Some(&shown), false).as_deref(),
            Some("billing")
        );
        assert_eq!(
            default_schema_from(&schemas, Some("analytics"), Some(&shown), false).as_deref(),
            Some("billing")
        );
        assert_eq!(default_schema_from(&[], Some("public"), None, false), None);
    }
}
