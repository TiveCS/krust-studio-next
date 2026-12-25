//! Sidebar tree of an S3 connection: buckets and their folders, read one
//! folder at a time.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
};

use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::s3::{S3Client, S3Error, paths};

use super::{
    dialogs::{Making, NameDialog},
    grouped, uri,
};
use crate::{
    shell::tree::Load,
    theme::{Palette, lucide},
};

const ROW_HEIGHT: Pixels = px(24.);
const INDENT: f32 = 14.;

/// A folder of a bucket; the bucket itself has the prefix `""`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Place {
    pub bucket: String,
    pub prefix: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum S3TreeEvent {
    Open { place: Place, new_tab: bool },
}

/// The folders right under a place that are read so far.
#[derive(Default)]
struct Folders {
    prefixes: Vec<String>,
    next: Option<String>,
}

enum Row {
    Place {
        place: Place,
        name: String,
        depth: usize,
        open: bool,
    },
    /// Reads more folders under a place.
    More { place: Place, depth: usize },
    Note {
        text: SharedString,
        error: bool,
        depth: usize,
    },
}

pub struct S3Tree {
    client: Arc<S3Client>,
    buckets: Load<Vec<String>>,
    folders: HashMap<Place, Load<Folders>>,
    expanded: HashSet<Place>,
    /// The folder the active tab shows.
    current: Option<Place>,
    filter: Entity<InputState>,
    scroll: UniformListScrollHandle,
    /// Answers of an older reload are dropped.
    generation: u64,
    _filter_events: Subscription,
}

impl EventEmitter<S3TreeEvent> for S3Tree {}

impl S3Tree {
    pub fn new(client: Arc<S3Client>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter buckets and folders"));
        let events = cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let mut tree = Self {
            client,
            buckets: Load::Loading,
            folders: HashMap::new(),
            expanded: HashSet::new(),
            current: None,
            filter,
            scroll: UniformListScrollHandle::new(),
            generation: 0,
            _filter_events: events,
        };
        tree.reload(cx);
        tree
    }

    /// Every bucket and folder that is read, for quick open.
    pub fn loaded(&self) -> Vec<Place> {
        let Load::Ready(buckets) = &self.buckets else {
            return Vec::new();
        };
        let mut places: Vec<Place> = buckets
            .iter()
            .map(|bucket| Place {
                bucket: bucket.clone(),
                prefix: String::new(),
            })
            .collect();
        for (place, folders) in &self.folders {
            if let Load::Ready(folders) = folders {
                places.extend(folders.prefixes.iter().map(|prefix| Place {
                    bucket: place.bucket.clone(),
                    prefix: prefix.clone(),
                }));
            }
        }
        places.sort_by(|a, b| (&a.bucket, &a.prefix).cmp(&(&b.bucket, &b.prefix)));
        places
    }

    /// Reads the buckets and the open folders again.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.folders.clear();
        let client = self.client.clone();
        let reading = krust_core::spawn(async move { client.buckets().await });
        cx.spawn(async move |this, cx| {
            let result = joined(reading.await);
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.buckets = match result {
                    Ok(buckets) => Load::Ready(buckets.into_iter().map(|b| b.name).collect()),
                    Err(error) => Load::Failed(error),
                };
                // One bucket has nothing to choose from: show its folders.
                if let Load::Ready(buckets) = &this.buckets
                    && let [only] = &buckets[..]
                {
                    this.expanded.insert(Place {
                        bucket: only.clone(),
                        prefix: String::new(),
                    });
                }
                for place in this.expanded.clone() {
                    this.read(&place, None, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Reads the folders under `place`, from the start or from `next` on.
    fn read(&mut self, place: &Place, next: Option<String>, cx: &mut Context<Self>) {
        let generation = self.generation;
        if next.is_none() {
            self.folders.insert(place.clone(), Load::Loading);
        }
        let client = self.client.clone();
        let reading = {
            let (place, next) = (place.clone(), next.clone());
            krust_core::spawn(async move {
                client
                    .list(&place.bucket, &place.prefix, "", next.as_deref())
                    .await
            })
        };
        let place = place.clone();
        cx.spawn(async move |this, cx| {
            let result = joined(reading.await);
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match (result, this.folders.get_mut(&place)) {
                    (Ok(page), Some(Load::Ready(folders))) if next.is_some() => {
                        // A second click on Load more reads the same page.
                        if folders.next == next {
                            folders.prefixes.extend(page.folders);
                            folders.next = page.next;
                        }
                    }
                    (Ok(page), _) => {
                        this.folders.insert(
                            place,
                            Load::Ready(Folders {
                                prefixes: page.folders,
                                next: page.next,
                            }),
                        );
                    }
                    (Err(error), _) => {
                        this.folders.insert(place, Load::Failed(error));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The folders under `place` changed: reads them again if they show.
    pub fn refresh(&mut self, place: &Place, cx: &mut Context<Self>) {
        if self.expanded.contains(place) {
            self.read(place, None, cx);
        } else {
            self.folders.remove(place);
        }
        cx.notify();
    }

    /// Marks the folder the active tab shows, and opens the folders above
    /// it.
    pub fn set_current(&mut self, place: Option<Place>, cx: &mut Context<Self>) {
        if self.current == place {
            return;
        }
        if let Some(place) = &place
            && !place.prefix.is_empty()
        {
            let above = std::iter::once("").chain(paths::ancestors(&place.prefix));
            for prefix in above.filter(|prefix| *prefix != place.prefix) {
                self.expand(
                    Place {
                        bucket: place.bucket.clone(),
                        prefix: prefix.to_owned(),
                    },
                    cx,
                );
            }
        }
        self.current = place;
        cx.notify();
    }

    fn expand(&mut self, place: Place, cx: &mut Context<Self>) {
        if self.expanded.insert(place.clone()) && !self.folders.contains_key(&place) {
            self.read(&place, None, cx);
        }
    }

    fn toggle(&mut self, place: Place, cx: &mut Context<Self>) {
        if !self.expanded.remove(&place) {
            // A folder that failed to load tries again.
            if matches!(self.folders.get(&place), Some(Load::Failed(_))) {
                self.folders.remove(&place);
            }
            self.expand(place, cx);
        }
        cx.notify();
    }

    fn open(&mut self, place: Place, new_tab: bool, cx: &mut Context<Self>) {
        cx.emit(S3TreeEvent::Open { place, new_tab });
    }

    fn new_bucket(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tree = cx.entity().downgrade();
        NameDialog::open(
            self.client.clone(),
            Making::Bucket,
            window,
            cx,
            move |bucket, _, cx| {
                tree.update(cx, |tree, cx| {
                    tree.reload(cx);
                    let prefix = String::new();
                    tree.open(Place { bucket, prefix }, false, cx);
                })
                .ok();
            },
        );
    }

    fn rows(&self, cx: &App) -> Vec<Row> {
        let note = |text: SharedString, error| {
            vec![Row::Note {
                text,
                error,
                depth: 0,
            }]
        };
        let buckets = match &self.buckets {
            Load::Loading => return note("Reading buckets…".into(), false),
            Load::Failed(error) => return note(error.clone(), true),
            Load::Ready(buckets) if buckets.is_empty() => return note("No buckets".into(), false),
            Load::Ready(buckets) => buckets,
        };
        let needle = self.filter.read(cx).value().trim().to_lowercase();
        if !needle.is_empty() {
            // Matches show as a flat list with their whole path.
            let found: Vec<Row> = self
                .loaded()
                .into_iter()
                .filter(|place| {
                    let name = match place.prefix.as_str() {
                        "" => &place.bucket,
                        prefix => paths::name(prefix),
                    };
                    name.to_lowercase().contains(&needle)
                })
                .map(|place| Row::Place {
                    name: match place.prefix.as_str() {
                        "" => place.bucket.clone(),
                        prefix => format!("{}/{prefix}", place.bucket),
                    },
                    open: false,
                    depth: 0,
                    place,
                })
                .collect();
            return if found.is_empty() {
                note("No match in the loaded folders".into(), false)
            } else {
                found
            };
        }
        let mut rows = Vec::new();
        for bucket in buckets {
            self.push(
                Place {
                    bucket: bucket.clone(),
                    prefix: String::new(),
                },
                0,
                &mut rows,
            );
        }
        rows
    }

    fn push(&self, place: Place, depth: usize, rows: &mut Vec<Row>) {
        let open = self.expanded.contains(&place);
        rows.push(Row::Place {
            name: match place.prefix.as_str() {
                "" => place.bucket.clone(),
                prefix => paths::name(prefix).to_owned(),
            },
            place: place.clone(),
            depth,
            open,
        });
        if !open {
            return;
        }
        let depth = depth + 1;
        let note = |text: SharedString, error| Row::Note { text, error, depth };
        match self.folders.get(&place) {
            None | Some(Load::Loading) => rows.push(note("Reading folders…".into(), false)),
            Some(Load::Failed(error)) => rows.push(note(error.clone(), true)),
            Some(Load::Ready(folders)) => {
                for prefix in &folders.prefixes {
                    let place = Place {
                        bucket: place.bucket.clone(),
                        prefix: prefix.clone(),
                    };
                    self.push(place, depth, rows);
                }
                if folders.next.is_some() {
                    rows.push(Row::More { place, depth });
                } else if folders.prefixes.is_empty() {
                    rows.push(note("No folders".into(), false));
                }
            }
        }
    }

    fn render_row(
        &self,
        index: usize,
        row: &Row,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let indent = |depth: usize| px(6. + depth as f32 * INDENT);
        match row {
            Row::Note { text, error, depth } => h_flex()
                .h(ROW_HEIGHT)
                .mx_1()
                .pl(indent(*depth) + px(18.))
                .overflow_hidden()
                .child(
                    Label::new(text.clone())
                        .id(("s3-note", index))
                        .text_size(px(12.))
                        .text_color(if *error {
                            palette.danger
                        } else {
                            palette.muted
                        }),
                )
                .into_any_element(),
            Row::More { place, depth } => {
                let place = place.clone();
                let next = match self.folders.get(&place) {
                    Some(Load::Ready(folders)) => folders.next.clone(),
                    _ => None,
                };
                h_flex()
                    .id(SharedString::from(format!(
                        "s3-more:{}/{}",
                        place.bucket, place.prefix
                    )))
                    .test_support()
                    .role(Role::Button)
                    .aria_label("Load more folders")
                    .h(ROW_HEIGHT)
                    .mx_1()
                    .pl(indent(*depth) + px(18.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(|row| row.bg(palette.hover))
                    .child(
                        Label::new("Load more folders")
                            .text_size(px(12.))
                            .text_color(palette.accent),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.read(&place, next.clone(), cx);
                    }))
                    .into_any_element()
            }
            Row::Place {
                place,
                name,
                depth,
                open,
            } => {
                let selected = self.current.as_ref() == Some(place);
                let bucket = place.prefix.is_empty();
                let id = format!("s3-place:{}/{}", place.bucket, place.prefix);
                let (toggled, opened, menu_place) = (place.clone(), place.clone(), place.clone());
                h_flex()
                    .id(SharedString::from(id.clone()))
                    .test_support()
                    .role(Role::TreeItem)
                    .aria_label(SharedString::from(name.clone()))
                    .aria_expanded(*open)
                    .aria_selected(selected)
                    .h(ROW_HEIGHT)
                    .mx_1()
                    .pl(indent(*depth))
                    .pr_2()
                    .gap(px(6.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .when(selected, |row| row.bg(palette.accent.opacity(0.14)))
                    .when(!selected, |row| row.hover(|row| row.bg(palette.hover)))
                    .child(
                        div()
                            .id(SharedString::from(format!("s3-toggle:{id}")))
                            .test_support()
                            .w(px(12.))
                            .flex_none()
                            .child(
                                lucide(if *open {
                                    "chevron-down"
                                } else {
                                    "chevron-right"
                                })
                                .size(px(12.))
                                .text_color(palette.muted),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle(toggled.clone(), cx);
                            })),
                    )
                    .child(
                        lucide(if bucket { "package" } else { "folder" })
                            .size(px(14.))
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
                            .child(Label::new(name.clone()).truncate()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.expand(opened.clone(), cx);
                        this.open(opened.clone(), false, cx);
                    }))
                    .context_menu({
                        let tree = cx.entity().downgrade();
                        move |menu, _, _| place_menu(menu, tree.clone(), menu_place.clone())
                    })
                    .into_any_element()
            }
        }
    }
}

impl Render for S3Tree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let count = self.rows(cx).len();
        let buckets = match &self.buckets {
            Load::Ready(buckets) => SharedString::from(format!(
                "{} {}",
                grouped(buckets.len() as u64),
                if buckets.len() == 1 {
                    "bucket"
                } else {
                    "buckets"
                }
            )),
            _ => "".into(),
        };
        v_flex()
            .size_full()
            .min_w_0()
            .child(
                div().px_2().pb_2().min_w_0().child(
                    Input::new(&self.filter)
                        .id("s3-tree-filter")
                        .small()
                        .cleanable(true)
                        .prefix(lucide("search").size(px(13.)).text_color(palette.muted)),
                ),
            )
            .child(
                uniform_list(
                    "s3-tree",
                    count,
                    cx.processor(|this, range: Range<usize>, _, cx| {
                        let palette = Palette::of(cx);
                        let rows = this.rows(cx);
                        range
                            .filter_map(|index| Some((index, rows.get(index)?)))
                            .map(|(index, row)| this.render_row(index, row, &palette, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.scroll)
                .flex_1(),
            )
            .child(
                h_flex()
                    .h(px(36.))
                    .flex_none()
                    .pl_3()
                    .pr_1()
                    .border_t_1()
                    .border_color(palette.border)
                    .child(
                        Label::new(buckets)
                            .text_size(px(11.))
                            .text_color(palette.muted),
                    )
                    .child(div().flex_1())
                    // A key limited to one bucket cannot make another.
                    .when(self.client.only_bucket().is_none(), |footer| {
                        footer.child(
                            Button::new("s3-new-bucket")
                                .ghost()
                                .xsmall()
                                .icon(lucide("plus"))
                                .label("New bucket")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.new_bucket(window, cx)),
                                ),
                        )
                    }),
            )
    }
}

/// The right-click menu of a bucket or folder.
fn place_menu(menu: PopupMenu, tree: WeakEntity<S3Tree>, place: Place) -> PopupMenu {
    let item = |label: &'static str,
                run: fn(&mut S3Tree, Place, &mut Window, &mut Context<S3Tree>)| {
        let (tree, place) = (tree.clone(), place.clone());
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            tree.update(cx, |tree, cx| run(tree, place.clone(), window, cx))
                .ok();
        })
    };
    menu.item(item("Open", |tree, place, _, cx| {
        tree.open(place, false, cx)
    }))
    .item(item("Open in new tab", |tree, place, _, cx| {
        tree.open(place, true, cx)
    }))
    .separator()
    .item(item("Copy S3 URI", |_, place, _, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(uri(&place.bucket, &place.prefix)));
    }))
    .item(item("New folder…", |tree, place, window, cx| {
        let this = cx.entity().downgrade();
        NameDialog::open(
            tree.client.clone(),
            Making::Folder {
                bucket: place.bucket.clone(),
                prefix: place.prefix.clone(),
            },
            window,
            cx,
            move |_, _, cx| {
                this.update(cx, |tree, cx| {
                    tree.refresh(&place, cx);
                    tree.expand(place.clone(), cx);
                })
                .ok();
            },
        );
    }))
    .item(item("Refresh", |tree, place, _, cx| {
        tree.refresh(&place, cx)
    }))
}

/// The outcome of a core call that ran on tokio, with its error as text.
pub(super) fn joined<T>(
    result: Result<Result<T, S3Error>, impl std::fmt::Display>,
) -> Result<T, SharedString> {
    match result {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(error.to_string().into()),
        Err(error) => Err(format!("the call stopped: {error}").into()),
    }
}
