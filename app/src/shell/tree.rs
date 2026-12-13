//! The object tree of one open SQL connection: schemas, then their tables
//! and views. A schema loads its objects the first time it opens.

use std::sync::Arc;

use gpui_kit::component::{
    Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::sql::{SqlDriver, TableInfo, TableKind, TableRef};

use crate::theme::{Palette, lucide};

const ROW_HEIGHT: Pixels = px(24.);
const INDENT: f32 = 14.;

/// Data that a driver call fills in.
pub enum Load<T> {
    Loading,
    Ready(T),
    Failed(SharedString),
}

struct Schema {
    name: String,
    open: bool,
    /// `None` until the schema first opens.
    objects: Option<Load<Vec<TableInfo>>>,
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeEvent {
    OpenTable(TableRef),
}

pub struct ObjectTree {
    driver: Arc<dyn SqlDriver>,
    /// The schema to open when the schemas load.
    open: Option<String>,
    schemas: Load<Vec<Schema>>,
    filter: Entity<InputState>,
    selected: Option<TableRef>,
    scroll: UniformListScrollHandle,
    _filter_events: Subscription,
}

impl EventEmitter<TreeEvent> for ObjectTree {}

impl ObjectTree {
    /// A tree over the schemas of `driver` that opens `open`, or the only
    /// schema.
    pub fn new(
        driver: Arc<dyn SqlDriver>,
        open: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter objects"));
        let filter_events = cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let mut tree = Self {
            driver,
            open,
            schemas: Load::Loading,
            filter,
            selected: None,
            scroll: UniformListScrollHandle::new(),
            _filter_events: filter_events,
        };
        tree.reload(cx);
        tree
    }

    /// Reads the schemas again. Opens the schema the tree was made to open,
    /// or the only schema.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.schemas = Load::Loading;
        cx.notify();
        let driver = self.driver.clone();
        let loading = krust_core::spawn(async move { driver.schemas().await });
        cx.spawn(async move |this, cx| {
            let result = loading.await;
            this.update(cx, |this, cx| {
                this.schemas = match result {
                    Ok(Ok(names)) => {
                        let first = names
                            .iter()
                            .position(|name| Some(name) == this.open.as_ref())
                            .or((names.len() == 1).then_some(0));
                        let schemas = names
                            .into_iter()
                            .map(|name| Schema {
                                name,
                                open: false,
                                objects: None,
                                tables_open: true,
                                views_open: false,
                            })
                            .collect();
                        this.schemas = Load::Ready(schemas);
                        if let Some(first) = first {
                            this.toggle_schema(first, cx);
                        }
                        return;
                    }
                    Ok(Err(error)) => Load::Failed(error.to_string().into()),
                    Err(error) => Load::Failed(error.to_string().into()),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn toggle_schema(&mut self, index: usize, cx: &mut Context<Self>) {
        let Load::Ready(schemas) = &mut self.schemas else {
            return;
        };
        let schema = &mut schemas[index];
        schema.open = !schema.open;
        if schema.open && !matches!(schema.objects, Some(Load::Loading | Load::Ready(_))) {
            schema.objects = Some(Load::Loading);
            let driver = self.driver.clone();
            let name = schema.name.clone();
            let loading = krust_core::spawn(async move { driver.tables(&name).await });
            cx.spawn(async move |this, cx| {
                let result = loading.await;
                this.update(cx, |this, cx| {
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
        }
        cx.notify();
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

    /// The visible rows, after the filter. A filter opens every group so
    /// matches show.
    fn rows(&self, cx: &App) -> Vec<Row> {
        let needle = self.filter.read(cx).value().trim().to_lowercase();
        let mut rows = Vec::new();
        let schemas = match &self.schemas {
            Load::Loading => {
                rows.push(note(0, "Loading schemas…", false));
                return rows;
            }
            Load::Failed(error) => {
                rows.push(note(0, error.clone(), true));
                return rows;
            }
            Load::Ready(schemas) => schemas,
        };
        if schemas.is_empty() {
            rows.push(note(0, "No schemas", false));
        }
        for (index, schema) in schemas.iter().enumerate() {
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
                        group.holds(object.kind) && object.name.to_lowercase().contains(&needle)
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
                let text = if needle.is_empty() {
                    "No tables or views"
                } else {
                    "No matches"
                };
                rows.push(note(1, text, false));
            }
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
                    palette,
                    cx.listener(move |this, _, _, cx| this.toggle_schema(index, cx)),
                )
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
                tree_row(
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
                    palette,
                    cx.listener(move |this, _, _, cx| this.toggle_group(schema, group, cx)),
                )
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
                    palette,
                    cx.listener(move |this, _, _, cx| this.open_object(schema, object, cx)),
                )
            }
            Row::Note {
                depth,
                ref text,
                error,
            } => self.render_note(depth, text, error, palette),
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

#[allow(clippy::too_many_arguments)]
fn tree_row(
    id: SharedString,
    depth: usize,
    open: Option<bool>,
    icon: gpui_kit::component::Icon,
    label: SharedString,
    count: Option<SharedString>,
    selected: bool,
    palette: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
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
        .into_any_element()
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
