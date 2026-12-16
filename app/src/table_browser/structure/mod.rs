//! The Structure view of a table tab: a left menu of sections (Columns,
//! Indexes, Foreign keys, Used by other tables) with counts, one filter box
//! for the open section, and virtual lists. See "P11: table management" in
//! `docs/plan.md`.

mod list;
pub mod words;

use std::sync::Arc;

use gpui_kit::component::{
    FocusableExt as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    menu::{PopupMenu, PopupMenuItem},
    table::{DataTable, TableState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::sql::{
    ReferencingKey, SqlDriver, TableDetails, TableRef,
    ddl::draft::{ColumnKey, ColumnState, Draft},
};

use self::list::{Line, List, ListKind, Mark, Style, Target, Text};
use self::words::{Whose, default_text, key_columns, key_target, rule_text, table_name};
use super::{TableBrowser, View, view_switch};
use crate::{shell::tree::Load, theme::Palette};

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
    ]);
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
            Self::UsedBy => "Used by other tables",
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

pub struct Structure {
    driver: Arc<dyn SqlDriver>,
    parent: WeakEntity<TableBrowser>,
    table: TableRef,
    details: TableDetails,
    used_by: Load<Vec<ReferencingKey>>,
    draft: Draft,
    section: Section,
    filter: Entity<InputState>,
    keys_only: bool,
    changed_only: bool,
    columns: Entity<TableState<List>>,
    indexes: Entity<TableState<List>>,
    points_to: Entity<TableState<List>>,
    used_by_list: Entity<TableState<List>>,
    _subscriptions: Vec<Subscription>,
}

impl Structure {
    pub fn new(
        driver: Arc<dyn SqlDriver>,
        parent: WeakEntity<TableBrowser>,
        table: TableRef,
        details: TableDetails,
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
        let subscriptions = vec![cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.refresh(cx);
            }
        })];
        let mut structure = Self {
            draft: Draft::of(&details),
            driver,
            parent,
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
            _subscriptions: subscriptions,
        };
        structure.load_used_by(cx);
        structure.refresh(cx);
        structure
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

    fn set_section(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        if self.section == section {
            return;
        }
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
        self.refresh(cx);
    }

    fn focus_filter(&mut self, _: &FocusFilter, window: &mut Window, cx: &mut Context<Self>) {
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
            list.update(cx, |list, cx| {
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

    /// What the Key cell of column `name` says.
    fn key_text(&self, key: &ColumnKey, name: &str) -> Text {
        let details = &self.details;
        if self.draft.in_primary_key(key)
            || matches!(key, ColumnKey::Read(_)) && details.primary_key.iter().any(|c| c == name)
        {
            return Text::new("Primary key", Style::PrimaryKey);
        }
        if let ColumnKey::Read(read) = key {
            if let Some(fk) = details
                .foreign_keys
                .iter()
                .find(|fk| fk.columns.iter().any(|pair| &pair.column == read))
            {
                let pair = fk.columns.iter().find(|pair| &pair.column == read);
                let target = format!(
                    "FK → {}({})",
                    table_name(&fk.referenced_table, &self.table.schema),
                    pair.map_or("", |pair| pair.referenced_column.as_str())
                );
                return Text::new(target, Style::ForeignKey);
            }
            if details
                .indexes
                .iter()
                .any(|index| index.columns.iter().any(|column| column == read))
            {
                return Text::new("Indexed", Style::Plain);
            }
            return Text::default();
        }
        Text::new("New column", Style::Muted)
    }

    fn column_lines(&self, needle: &str) -> Vec<Line> {
        self.draft
            .columns()
            .into_iter()
            .filter_map(|column| {
                let mark = match column.state {
                    ColumnState::Unchanged => Mark::None,
                    ColumnState::Changed => Mark::Changed,
                    ColumnState::New => Mark::New,
                    ColumnState::Deleted => Mark::Deleted,
                };
                let def = &column.column;
                let key = self.key_text(&column.key, &def.name);
                if self.keys_only && key.text.is_empty() {
                    return None;
                }
                let comment = def.comment.clone().unwrap_or_default();
                if !self.shown(mark, needle, &[&def.name, &def.data_type, &comment]) {
                    return None;
                }
                // What an edited column was, cell by cell.
                let read = column.read.as_ref().filter(|_| mark == Mark::Changed);
                let was = |now: String, then: Option<String>| then.filter(|then| *then != now);
                let nullable = |nullable: bool| if nullable { "Yes" } else { "No" }.to_owned();
                let default = default_text(def.default.as_ref(), def.nullable);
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
                            read.map(|r| default_text(r.default.as_ref(), r.nullable)),
                        )),
                        key,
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
        self.draft
            .indexes()
            .iter()
            .map(|index| {
                let mark = if self.draft.dropped_index(&index.name).is_some() {
                    Mark::Deleted
                } else {
                    Mark::None
                };
                let kind = match (index.primary, index.unique) {
                    (true, _) => "Primary key",
                    (false, true) => "Unique",
                    (false, false) => "Index",
                };
                (index.name.clone(), index.columns.join(", "), kind, mark)
            })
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
        self.draft
            .foreign_keys()
            .iter()
            .filter_map(|key| {
                let mark = if self.draft.dropped_key(&key.name).is_some() {
                    Mark::Deleted
                } else {
                    Mark::None
                };
                let columns = key_columns(key);
                let target = key_target(key, schema);
                if !self.shown(mark, needle, &[&columns, &target, &key.name]) {
                    return None;
                }
                Some(Line {
                    cells: vec![
                        Text::new(columns, Style::Plain),
                        Text::new("→", Style::Muted),
                        Text::new(target, Style::Plain),
                        Text::new(rule_text(key.on_delete, true, Whose::Ours), Style::Plain),
                        Text::new(rule_text(key.on_update, false, Whose::Ours), Style::Plain),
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
                        Text::new(rule_text(key.on_delete, true, Whose::Theirs), Style::Plain),
                        Text::new(rule_text(key.on_update, false, Whose::Theirs), Style::Plain),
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
        _: Mark,
        _: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let structure = this.read(cx);
        let name = match &target {
            Target::Column(key) => structure.draft.column(key).map(|column| column.name),
            Target::Index(name) | Target::Key { name, .. } => Some(name.clone()),
            Target::UsedBy(table) => Some(table.name.clone()),
        };
        let opens = match &target {
            Target::Key { table, .. } | Target::UsedBy(table) => Some(table.clone()),
            Target::Column(_) | Target::Index(_) => None,
        };
        let weak = this.downgrade();
        menu.when_some(opens, |menu, table| {
            let label = format!("Open {}", table_name(&table, &structure.table.schema));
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

    /// The number of lines in `section`, before the filter.
    fn count(&self, section: Section) -> Option<usize> {
        Some(match section {
            Section::Columns => self.draft.columns().len(),
            Section::Indexes => self.draft.indexes().len(),
            Section::ForeignKeys => self.draft.foreign_keys().len(),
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        v_flex()
            .id("structure")
            .test_support()
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::focus_filter))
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
    }
}

impl Structure {
    fn render_toolbar(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let total = self.count(self.section).unwrap_or(0);
        let shown = self.list(self.section).read(cx).delegate().lines().len();
        let narrowed = shown != total;
        let count = SharedString::from(format!("{shown} of {total}"));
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
                true,
                palette,
            ))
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
            .child(div().flex_1())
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
            _ => None,
        };
        let body = match self.section {
            Section::Columns => div()
                .id("structure-columns")
                .test_support()
                .size_full()
                .child(table(&self.columns, "Columns"))
                .into_any_element(),
            Section::Indexes => div()
                .id("structure-indexes")
                .test_support()
                .size_full()
                .child(table(&self.indexes, "Indexes"))
                .into_any_element(),
            Section::ForeignKeys => v_flex()
                .size_full()
                .child(section_title("Points to other tables", palette))
                .child(
                    div()
                        .id("structure-points-to")
                        .test_support()
                        .flex_1()
                        .min_h_0()
                        .child(table(&self.points_to, "Points to other tables")),
                )
                .child(section_title("Used by other tables", palette))
                .child(
                    div()
                        .id("structure-used-by-keys")
                        .test_support()
                        .flex_1()
                        .min_h_0()
                        .child(table(&self.used_by_list, "Used by other tables")),
                )
                .into_any_element(),
            Section::UsedBy => div()
                .id("structure-used-by")
                .test_support()
                .size_full()
                .child(table(&self.used_by_list, "Used by other tables"))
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
        .child(Label::new(title).text_color(palette.text))
}
