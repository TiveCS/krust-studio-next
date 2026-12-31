//! Sidebar key browser for an open Redis connection: database selector,
//! `SCAN MATCH` pattern filter, `:`-delimited key tree, and page-by-page
//! loading.

use std::{collections::HashSet, sync::Arc, time::Duration};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::redis::{KeyTree, KeyTreeRow, RedisDriver, RedisKey};

use crate::theme::{Palette, lucide};

const ROW_HEIGHT: Pixels = px(24.);
const INDENT: f32 = 14.;
const PAGE_SIZE: usize = 200;
const PATTERN_DELAY: Duration = Duration::from_millis(300);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RedisTreeEvent {
    OpenKey {
        database: u16,
        key: RedisKey,
    },
    /// Review and delete a key, from its right-click menu.
    DeleteKey {
        database: u16,
        key: RedisKey,
    },
    DatabaseChanged(u16),
}

enum Row {
    Tree(KeyTreeRow),
    Note { text: SharedString, error: bool },
}

pub struct RedisKeyTree {
    driver: Arc<RedisDriver>,
    database: u16,
    db_count: u16,
    dbsize: Option<u64>,
    db_picker_open: bool,
    pattern_input: Entity<InputState>,
    applied_pattern: String,
    pattern_delay: Task<()>,
    keys: Vec<RedisKey>,
    seen: HashSet<RedisKey>,
    tree: KeyTree,
    expanded: HashSet<String>,
    next_cursor: u64,
    loading: bool,
    loading_more: bool,
    error: Option<SharedString>,
    generation: u64,
    selected: Option<RedisKey>,
    scroll: UniformListScrollHandle,
    _pattern_events: Subscription,
}

impl EventEmitter<RedisTreeEvent> for RedisKeyTree {}

impl RedisKeyTree {
    pub fn new(driver: Arc<RedisDriver>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let database = driver.current_db();
        let pattern_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Pattern (e.g. user:*)"));
        let pattern_events =
            cx.subscribe(
                &pattern_input,
                |this, _, event: &InputEvent, cx| match event {
                    InputEvent::Change => {
                        this.pattern_delay = cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(PATTERN_DELAY).await;
                            this.update(cx, |this, cx| this.apply_pattern(false, cx))
                                .ok();
                        });
                    }
                    InputEvent::PressEnter { .. } => {
                        this.pattern_delay = Task::ready(());
                        this.apply_pattern(true, cx);
                    }
                    _ => {}
                },
            );

        let mut tree = Self {
            driver: driver.clone(),
            database,
            db_count: 16,
            dbsize: None,
            db_picker_open: false,
            pattern_input,
            applied_pattern: String::new(),
            pattern_delay: Task::ready(()),
            keys: Vec::new(),
            seen: HashSet::new(),
            tree: KeyTree::default(),
            expanded: HashSet::new(),
            next_cursor: 0,
            loading: true,
            loading_more: false,
            error: None,
            generation: 0,
            selected: None,
            scroll: UniformListScrollHandle::new(),
            _pattern_events: pattern_events,
        };

        let db_count_task = krust_core::spawn(async move { driver.db_count().await });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(count)) = db_count_task.await {
                this.update(cx, |this, cx| {
                    this.db_count = count.max(1);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();

        tree.reload(cx);
        tree
    }

    pub fn database(&self) -> u16 {
        self.database
    }

    pub fn loaded_keys(&self) -> &[RedisKey] {
        &self.keys
    }

    /// Syncs the sidebar when the database changed externally (for example via
    /// `SELECT` in the command console).
    pub fn sync_database(&mut self, database: u16, cx: &mut Context<Self>) {
        if self.database == database {
            return;
        }
        self.database = database;
        self.db_picker_open = false;
        self.selected = None;
        self.expanded.clear();
        self.reload(cx);
    }

    /// Inserts a newly created key into the visible tree without losing the
    /// user's current expanded folders.
    pub fn insert_key(&mut self, database: u16, key: RedisKey, cx: &mut Context<Self>) {
        if self.database != database {
            return;
        }
        if self.seen.insert(key.clone()) {
            self.keys.push(key.clone());
            self.tree = KeyTree::build(&self.keys);
            if let Some(size) = &mut self.dbsize {
                *size = size.saturating_add(1);
            }
        }
        self.selected = Some(key);
        cx.notify();
    }

    /// Removes a deleted key from the visible tree immediately.
    pub fn remove_key(&mut self, database: u16, key: &RedisKey, cx: &mut Context<Self>) {
        if self.database != database {
            return;
        }
        if self.seen.remove(key) {
            self.keys.retain(|k| k != key);
            self.tree = KeyTree::build(&self.keys);
            if let Some(size) = &mut self.dbsize {
                *size = size.saturating_sub(1);
            }
        }
        if self.selected.as_ref() == Some(key) {
            self.selected = None;
        }
        cx.notify();
    }

    fn apply_pattern(&mut self, force: bool, cx: &mut Context<Self>) {
        let next = self.pattern_input.read(cx).value().trim().to_owned();
        if !force && next == self.applied_pattern {
            return;
        }
        self.applied_pattern = next;
        self.reload(cx);
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.loading = true;
        self.loading_more = false;
        self.error = None;
        self.keys.clear();
        self.seen.clear();
        self.tree = KeyTree::default();
        self.next_cursor = 0;
        cx.notify();

        let (driver, database) = (self.driver.clone(), self.database);
        let pattern = if self.applied_pattern.is_empty() {
            "*".to_owned()
        } else {
            self.applied_pattern.clone()
        };
        let scanning = krust_core::spawn(async move {
            let db = driver.on_db(database);
            let page = db.scan_page(&pattern, 0, PAGE_SIZE).await?;
            let dbsize = db.dbsize().await.ok();
            Ok::<_, krust_core::redis::RedisError>((page, dbsize))
        });

        cx.spawn(async move |this, cx| {
            let result = scanning.await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(Ok((page, dbsize))) => {
                        this.dbsize = dbsize;
                        this.next_cursor = page.next_cursor;
                        for key in page.keys {
                            if this.seen.insert(key.clone()) {
                                this.keys.push(key);
                            }
                        }
                        this.tree = KeyTree::build(&this.keys);
                    }
                    Ok(Err(error)) => {
                        this.error = Some(error.to_string().into());
                    }
                    Err(error) => {
                        this.error = Some(format!("scan task stopped: {error}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.loading_more || self.next_cursor == 0 {
            return;
        }
        let generation = self.generation;
        let cursor = self.next_cursor;
        self.loading_more = true;
        self.error = None;
        cx.notify();

        let driver = self.driver.clone();
        let pattern = if self.applied_pattern.is_empty() {
            "*".to_owned()
        } else {
            self.applied_pattern.clone()
        };
        let database = self.database;
        let scanning = krust_core::spawn(async move {
            let db = driver.on_db(database);
            db.scan_page(&pattern, cursor, PAGE_SIZE).await
        });

        cx.spawn(async move |this, cx| {
            let result = scanning.await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading_more = false;
                match result {
                    Ok(Ok(page)) => {
                        this.next_cursor = page.next_cursor;
                        for key in page.keys {
                            if this.seen.insert(key.clone()) {
                                this.keys.push(key);
                            }
                        }
                        this.tree = KeyTree::build(&this.keys);
                    }
                    Ok(Err(error)) => {
                        this.error = Some(error.to_string().into());
                    }
                    Err(error) => {
                        this.error = Some(format!("scan task stopped: {error}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn select_db(&mut self, db: u16, cx: &mut Context<Self>) {
        self.db_picker_open = false;
        if db == self.database && db == self.driver.current_db() {
            cx.notify();
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.loading = true;
        self.error = None;
        cx.notify();

        let driver = self.driver.clone();
        let switching = krust_core::spawn(async move { driver.select_db(db).await });
        cx.spawn(async move |this, cx| {
            let result = switching.await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match result {
                    Ok(Ok(())) => {
                        this.database = db;
                        this.selected = None;
                        this.expanded.clear();
                        cx.emit(RedisTreeEvent::DatabaseChanged(db));
                        this.reload(cx);
                    }
                    Ok(Err(error)) => {
                        this.loading = false;
                        this.error = Some(error.to_string().into());
                        cx.notify();
                    }
                    Err(error) => {
                        this.loading = false;
                        this.error = Some(format!("switch database stopped: {error}").into());
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn toggle_folder(&mut self, prefix: String, cx: &mut Context<Self>) {
        if !self.expanded.remove(&prefix) {
            self.expanded.insert(prefix);
        }
        cx.notify();
    }

    fn open_key(&mut self, key: RedisKey, cx: &mut Context<Self>) {
        self.selected = Some(key.clone());
        cx.emit(RedisTreeEvent::OpenKey {
            database: self.database,
            key,
        });
        cx.notify();
    }

    fn rows(&self) -> Vec<Row> {
        if self.loading {
            return vec![Row::Note {
                text: "Scanning keys…".into(),
                error: false,
            }];
        }
        if let Some(error) = &self.error {
            return vec![Row::Note {
                text: error.clone(),
                error: true,
            }];
        }
        let tree_rows = self.tree.flatten(&self.expanded);
        if tree_rows.is_empty() {
            let text = if self.applied_pattern.is_empty() {
                "No keys in this database"
            } else {
                "No keys match this pattern"
            };
            return vec![Row::Note {
                text: text.into(),
                error: false,
            }];
        }
        tree_rows.into_iter().map(Row::Tree).collect()
    }

    fn render_row(&self, row: &Row, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        match row {
            Row::Note { text, error } => div()
                .h(ROW_HEIGHT)
                .flex()
                .items_center()
                .px_3()
                .text_size(px(12.))
                .overflow_hidden()
                .child(Label::new(text.clone()).text_color(if *error {
                    palette.danger
                } else {
                    palette.muted
                }))
                .into_any_element(),
            Row::Tree(KeyTreeRow::Folder {
                prefix,
                name,
                depth,
                open,
                count,
            }) => {
                let prefix_click = prefix.clone();
                let id = SharedString::from(format!("redis-folder:{prefix}"));
                let label: SharedString = name.clone().into();
                let count_text: SharedString = count.to_string().into();
                h_flex()
                    .id(id)
                    .test_support()
                    .role(Role::TreeItem)
                    .aria_label(label.clone())
                    .aria_expanded(*open)
                    .h(ROW_HEIGHT)
                    .mx_1()
                    .pl(px(6. + *depth as f32 * INDENT))
                    .pr_2()
                    .gap(px(6.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(|row| row.bg(palette.hover))
                    .child(
                        div().w(px(12.)).flex_none().child(
                            lucide(if *open {
                                "chevron-down"
                            } else {
                                "chevron-right"
                            })
                            .size(px(12.))
                            .text_color(palette.muted),
                        ),
                    )
                    .child(
                        lucide("folder")
                            .size(px(14.))
                            .flex_none()
                            .text_color(palette.muted),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .font_family(mono)
                            .child(
                                Label::new(label)
                                    .text_size(px(12.))
                                    .text_color(palette.text),
                            ),
                    )
                    .child(
                        Label::new(count_text)
                            .text_size(px(11.))
                            .text_color(palette.muted),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_folder(prefix_click.clone(), cx);
                    }))
                    .into_any_element()
            }
            Row::Tree(KeyTreeRow::Key {
                full_key,
                name,
                depth,
            }) => {
                let selected = self.selected.as_ref() == Some(full_key);
                let key_click = full_key.clone();
                let display_key = full_key.display();
                let id = SharedString::from(format!("redis-key:{display_key}"));
                let aria = display_key.into_owned();
                let label: SharedString = name.clone().into();
                h_flex()
                    .id(id)
                    .test_support()
                    .role(Role::TreeItem)
                    .aria_label(aria)
                    .aria_selected(selected)
                    .h(ROW_HEIGHT)
                    .mx_1()
                    .pl(px(6. + *depth as f32 * INDENT))
                    .pr_2()
                    .gap(px(6.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .when(selected, |row| row.bg(palette.accent.opacity(0.14)))
                    .when(!selected, |row| row.hover(|row| row.bg(palette.hover)))
                    .child(div().w(px(12.)).flex_none())
                    .child(
                        lucide("key-round")
                            .size(px(13.))
                            .flex_none()
                            .text_color(if selected {
                                palette.accent
                            } else {
                                palette.muted
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .font_family(mono)
                            .child(
                                Label::new(label)
                                    .text_size(px(12.))
                                    .text_color(palette.text),
                            ),
                    )
                    .on_click({
                        let key = key_click.clone();
                        cx.listener(move |this, _, _, cx| this.open_key(key.clone(), cx))
                    })
                    .context_menu({
                        let tree = cx.entity().downgrade();
                        move |menu, _, _| key_menu(menu, tree.clone(), key_click.clone())
                    })
                    .into_any_element()
            }
        }
    }

    fn summary_text(&self) -> String {
        let loaded = self.tree.len();
        if self.loading {
            return "Scanning…".into();
        }
        if !self.applied_pattern.is_empty() {
            return format!("{loaded} matched");
        }
        match self.dbsize {
            Some(total) if total > loaded as u64 => format!("{loaded} of {total}"),
            Some(total) => format!("{total} {}", if total == 1 { "key" } else { "keys" }),
            None => format!("{loaded} {}", if loaded == 1 { "key" } else { "keys" }),
        }
    }
}

impl Render for RedisKeyTree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let mono = cx.theme().mono_font_family.clone();
        let count = self.rows().len();
        let db_label = format!("DB {}", self.database);
        let summary = self.summary_text();
        let show_load_more = !self.loading && self.next_cursor != 0;

        v_flex()
            .size_full()
            .min_w_0()
            .child(
                h_flex()
                    .px_2()
                    .pb_2()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("redis-db-select")
                            .small()
                            .ghost()
                            .icon(lucide("database"))
                            .label(db_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.db_picker_open = !this.db_picker_open;
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Label::new(summary)
                            .text_size(px(11.))
                            .text_color(palette.muted),
                    )
                    .child(
                        Button::new("redis-reload-keys")
                            .ghost()
                            .xsmall()
                            .icon(lucide("refresh-cw"))
                            .tooltip("Reload keys")
                            .accessibility_label("Reload keys")
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    ),
            )
            .when(self.db_picker_open, |tree| {
                let db_count = self.db_count;
                let current_db = self.database;
                tree.child(
                    div()
                        .id("redis-db-picker")
                        .mx_2()
                        .mb_2()
                        .p_2()
                        .max_h(px(140.))
                        .overflow_y_scroll()
                        .rounded(px(6.))
                        .bg(palette.elevated)
                        .border_1()
                        .border_color(palette.border)
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_1()
                                .children((0..db_count).map(|db| {
                                    let active = db == current_db;
                                    let label = format!("DB {db}");
                                    div()
                                        .id(SharedString::from(format!("redis-db:{db}")))
                                        .test_support()
                                        .role(Role::Button)
                                        .aria_label(label.clone())
                                        .aria_selected(active)
                                        .px_2()
                                        .py(px(3.))
                                        .rounded(px(4.))
                                        .cursor_pointer()
                                        .border_1()
                                        .border_color(if active {
                                            palette.accent
                                        } else {
                                            palette.border
                                        })
                                        .when(active, |el| el.bg(palette.accent.opacity(0.16)))
                                        .when(!active, |el| el.hover(|el| el.bg(palette.hover)))
                                        .font_family(mono.clone())
                                        .child(Label::new(label).text_size(px(11.)).text_color(
                                            if active { palette.accent } else { palette.text },
                                        ))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.select_db(db, cx);
                                        }))
                                })),
                        ),
                )
            })
            .child(
                div().px_2().pb_2().min_w_0().child(
                    Input::new(&self.pattern_input)
                        .id("redis-pattern")
                        .small()
                        .cleanable(true)
                        .prefix(lucide("search").size(px(13.)).text_color(palette.muted)),
                ),
            )
            .child(
                uniform_list(
                    "redis-key-tree",
                    count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        let palette = Palette::of(cx);
                        let rows = this.rows();
                        range
                            .filter_map(|index| rows.get(index))
                            .map(|row| this.render_row(row, &palette, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.scroll)
                .flex_1(),
            )
            .when(show_load_more, |tree| {
                tree.child(
                    div()
                        .px_2()
                        .py_2()
                        .border_t_1()
                        .border_color(palette.border)
                        .child(
                            Button::new("redis-load-more")
                                .w_full()
                                .small()
                                .ghost()
                                .label(if self.loading_more {
                                    "Loading…"
                                } else {
                                    "Load more keys"
                                })
                                .disabled(self.loading_more)
                                .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
                        ),
                )
            })
    }
}

/// The right-click menu of a key row (`F4b`).
fn key_menu(menu: PopupMenu, tree: WeakEntity<RedisKeyTree>, key: RedisKey) -> PopupMenu {
    let item = |label: &'static str,
                run: fn(&mut RedisKeyTree, RedisKey, &mut Context<RedisKeyTree>)| {
        let tree = tree.clone();
        let key = key.clone();
        PopupMenuItem::new(label).on_click(move |_, _, cx| {
            tree.update(cx, |tree, cx| run(tree, key.clone(), cx)).ok();
        })
    };
    menu.item(item("Open", |tree, key, cx| tree.open_key(key, cx)))
        .item(item("Copy key", |_, key, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(key.display().into_owned()));
        }))
        .separator()
        .item(item("Delete", |tree, key, cx| {
            cx.emit(RedisTreeEvent::DeleteKey {
                database: tree.database,
                key,
            });
        }))
}
