//! A folder tab: what sits right under one prefix of a bucket, with a
//! details panel for the picked object. See "S3" in the UI spec.

use std::{
    cmp::Ordering,
    collections::BTreeSet,
    ops::Range,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Editor, EditorState, Input, InputEvent, InputState},
    label::Label,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    resizable::{h_resizable, resizable_panel},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::s3::{Details, Object, S3Client, Upload, paths, timestamp};

use super::{
    byte_size,
    dialogs::{Choice, DeleteDialog, Making, NameDialog, TakenDialog},
    grouped, icon,
    preview::{self, Preview},
    tree::{Place, joined},
    uri,
};
use crate::{
    activity::{Activity, ActivityEvent, Direction, Job},
    redis::quiet_danger_variant,
    shell::tree::Load,
    table_browser::Owner,
    theme::{Palette, lucide},
};

actions!(
    s3_browser,
    [
        PickUp,
        PickDown,
        StretchUp,
        StretchDown,
        PickFirst,
        PickLast,
        PickAll,
        OpenPicked,
        OpenParent,
        DeletePicked,
        CopyUri,
    ]
);

pub const CONTEXT: &str = "S3Browser";

const ROW_HEIGHT: Pixels = px(28.);
const SIZE_WIDTH: Pixels = px(92.);
const MODIFIED_WIDTH: Pixels = px(152.);
const CLASS_WIDTH: Pixels = px(112.);
/// The next page loads when this many rows are left below the view.
const LOAD_AHEAD: usize = 100;
/// Sorting by size or date reads the whole folder first, up to this many.
const SORT_LIMIT: usize = 100_000;
const FILTER_DELAY: Duration = Duration::from_millis(300);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum S3BrowserEvent {
    /// Show another folder in this tab.
    Navigate(Place),
    OpenInNewTab(Place),
    /// A folder came or went under this place.
    FoldersChanged(Place),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortBy {
    Name,
    Size,
    Modified,
}

#[derive(Clone, Debug)]
enum Row {
    Folder(String),
    Object(Object),
    /// An upload on its way into this folder.
    Uploading {
        id: u64,
        key: String,
        size: u64,
    },
}

impl Row {
    fn key(&self) -> &str {
        match self {
            Self::Folder(key) | Self::Uploading { key, .. } => key,
            Self::Object(object) => &object.key,
        }
    }
}

/// How long a copied link works.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Expiry(&'static str, Duration);

const HOUR: u64 = 3600;
const EXPIRIES: [Expiry; 4] = [
    Expiry("15 min", Duration::from_secs(HOUR / 4)),
    Expiry("1 hour", Duration::from_secs(HOUR)),
    Expiry("1 day", Duration::from_secs(24 * HOUR)),
    Expiry("7 days", Duration::from_secs(7 * 24 * HOUR)),
];

/// The details panel's object.
struct Shown {
    key: String,
    details: Load<Details>,
    preview: Load<Preview>,
    /// The link was just copied.
    copied: bool,
}

pub struct S3Browser {
    client: Arc<S3Client>,
    owner: Owner,
    activity: Entity<Activity>,
    place: Place,
    folders: Vec<String>,
    objects: Vec<Object>,
    /// Reads the next page; `None` when the folder is read to its end.
    next: Option<String>,
    loading: bool,
    /// The folder is read at least once.
    loaded: bool,
    took: Option<Duration>,
    error: Option<SharedString>,
    /// An action that failed, until it is dismissed.
    notice: Option<SharedString>,
    generation: u64,
    filter: Entity<InputState>,
    filter_delay: Task<()>,
    /// The filter's text that the rows show.
    filtered: String,
    /// A folder too long to load whole filters on the server, by prefix.
    by_prefix: bool,
    sort: (SortBy, bool),
    rows: Vec<Row>,
    uploads: Vec<u64>,
    picked: BTreeSet<String>,
    /// Where a Shift range starts, and where the keyboard is.
    anchor: Option<String>,
    cursor: Option<String>,
    versioning: Option<bool>,
    shown: Option<Shown>,
    /// The start of a text object.
    text: Entity<EditorState>,
    /// `text` still shows an earlier object.
    text_due: bool,
    expiry: Expiry,
    focus_handle: FocusHandle,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<S3BrowserEvent> for S3Browser {}

impl Focusable for S3Browser {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl S3Browser {
    pub fn new(
        client: Arc<S3Client>,
        owner: Owner,
        activity: Entity<Activity>,
        place: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter this folder by name"));
        let text = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .active_line_only_when_focused(true)
                .soft_wrap(true)
        });
        let subscriptions = vec![
            cx.subscribe(&filter, |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    this.filter_delay = cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(FILTER_DELAY).await;
                        this.update(cx, |this, cx| this.apply_filter(cx)).ok();
                    });
                }
                InputEvent::PressEnter { .. } => {
                    this.filter_delay = Task::ready(());
                    this.apply_filter(cx);
                }
                _ => {}
            }),
            cx.observe(&activity, |this, _, cx| this.sync_uploads(cx)),
            cx.subscribe(&activity, Self::on_activity),
        ];
        let mut browser = Self {
            client,
            owner,
            activity,
            place,
            folders: Vec::new(),
            objects: Vec::new(),
            next: None,
            loading: false,
            loaded: false,
            took: None,
            error: None,
            notice: None,
            generation: 0,
            filter,
            filter_delay: Task::ready(()),
            filtered: String::new(),
            by_prefix: false,
            sort: (SortBy::Name, false),
            rows: Vec::new(),
            uploads: Vec::new(),
            picked: BTreeSet::new(),
            anchor: None,
            cursor: None,
            versioning: None,
            shown: None,
            text,
            text_due: false,
            expiry: EXPIRIES[1],
            focus_handle: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        browser.read_versioning(cx);
        browser.reload(cx);
        browser
    }

    pub fn place(&self) -> &Place {
        &self.place
    }

    /// Shows `place` in this tab.
    pub fn show(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        if self.place == place {
            return;
        }
        // Going up lands on the folder it came from.
        let from = self
            .place
            .prefix
            .strip_prefix(&place.prefix)
            .filter(|_| self.place.bucket == place.bucket)
            .and_then(|below| below.split_once('/'))
            .map(|(folder, _)| format!("{}{folder}/", place.prefix));
        let other_bucket = self.place.bucket != place.bucket;
        self.place = place;
        self.folders.clear();
        self.objects.clear();
        self.next = None;
        self.loaded = false;
        self.notice = None;
        self.filtered.clear();
        self.by_prefix = false;
        self.filter
            .update(cx, |filter, cx| filter.set_value("", window, cx));
        self.pick_only(from, cx);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        if other_bucket {
            self.versioning = None;
            self.read_versioning(cx);
        }
        self.reload(cx);
    }

    fn read_versioning(&mut self, cx: &mut Context<Self>) {
        let (client, bucket) = (self.client.clone(), self.place.bucket.clone());
        let reading = {
            let bucket = bucket.clone();
            krust_core::spawn(async move { client.versioning(&bucket).await })
        };
        cx.spawn(async move |this, cx| {
            let versioning = reading.await.ok().flatten();
            this.update(cx, |this, cx| {
                if this.place.bucket == bucket {
                    this.versioning = versioning;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Reads the folder again from its start. The rows stay until the new
    /// ones are here.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.loading = false;
        self.read(None, cx);
    }

    fn read(&mut self, next: Option<String>, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        self.error = None;
        let generation = self.generation;
        let client = self.client.clone();
        let place = self.place.clone();
        let starts_with = if self.by_prefix {
            self.filtered.clone()
        } else {
            String::new()
        };
        let first = next.is_none();
        let reading = krust_core::spawn(async move {
            let started = Instant::now();
            client
                .list(&place.bucket, &place.prefix, &starts_with, next.as_deref())
                .await
                .map(|page| (page, started.elapsed()))
        });
        cx.spawn(async move |this, cx| {
            let result = joined(reading.await);
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading = false;
                match result {
                    Ok((page, took)) => {
                        this.loaded = true;
                        this.took = Some(took);
                        if first {
                            this.folders = page.folders;
                            this.objects = page.objects;
                        } else {
                            // An upload may have added a row that this page
                            // also has.
                            this.folders.extend(page.folders);
                            this.folders.sort();
                            this.folders.dedup();
                            let keys: BTreeSet<&str> =
                                page.objects.iter().map(|o| o.key.as_str()).collect();
                            this.objects.retain(|o| !keys.contains(o.key.as_str()));
                            this.objects.extend(page.objects);
                        }
                        this.next = page.next;
                        this.rebuild(cx);
                        this.read_on(cx);
                    }
                    Err(error) => {
                        this.error = Some(error);
                        this.rebuild(cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Reads the next page when the order needs every object.
    fn read_on(&mut self, cx: &mut Context<Self>) {
        if self.next.is_some()
            && self.sort != (SortBy::Name, false)
            && self.objects.len() < SORT_LIMIT
        {
            self.read(self.next.clone(), cx);
        }
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let typed = self.filter.read(cx).value().trim().to_owned();
        if typed == self.filtered {
            return;
        }
        self.filtered = typed;
        // S3 finds names only by how they start. A folder that is loaded
        // whole filters here, anywhere in the name.
        if self.by_prefix || self.next.is_some() {
            self.by_prefix = !self.filtered.is_empty();
            self.next = None;
            self.reload(cx);
        }
        self.rebuild(cx);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn sort_by(&mut self, by: SortBy, cx: &mut Context<Self>) {
        self.sort = match self.sort {
            (current, descending) if current == by => (by, !descending),
            // The newest and the largest are what people look for.
            _ => (by, by != SortBy::Name),
        };
        self.rebuild(cx);
        self.read_on(cx);
    }

    /// Recomputes the rows from the listing, the uploads, the filter and
    /// the order.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let needle = if self.by_prefix {
            String::new()
        } else {
            self.filtered.to_lowercase()
        };
        let matches =
            |key: &str| needle.is_empty() || paths::name(key).to_lowercase().contains(&needle);
        let uploading: Vec<Row> = self
            .activity
            .read(cx)
            .items()
            .iter()
            .filter(|item| self.uploads.contains(&item.id))
            .map(|item| Row::Uploading {
                id: item.id,
                key: item.job.key.clone(),
                size: item.job.size,
            })
            .collect();
        let replaced: BTreeSet<&str> = uploading.iter().map(Row::key).collect();
        let mut objects: Vec<Row> = self
            .objects
            .iter()
            .filter(|object| !replaced.contains(object.key.as_str()))
            .cloned()
            .map(Row::Object)
            .chain(uploading.iter().cloned())
            .filter(|row| matches(row.key()))
            .collect();
        let (by, descending) = self.sort;
        let size = |row: &Row| match row {
            Row::Object(object) => object.size,
            Row::Uploading { size, .. } => *size,
            Row::Folder(_) => 0,
        };
        let modified = |row: &Row| match row {
            Row::Object(object) => object.modified.unwrap_or_default(),
            _ => i64::MAX,
        };
        objects.sort_by(|a, b| {
            let order = match by {
                SortBy::Name => Ordering::Equal,
                SortBy::Size => size(a).cmp(&size(b)),
                SortBy::Modified => modified(a).cmp(&modified(b)),
            }
            .then_with(|| a.key().cmp(b.key()));
            if descending { order.reverse() } else { order }
        });
        let mut folders: Vec<Row> = self
            .folders
            .iter()
            .filter(|prefix| matches(prefix))
            .cloned()
            .map(Row::Folder)
            .collect();
        if by == SortBy::Name && descending {
            folders.reverse();
        }
        folders.extend(objects);
        self.rows = folders;

        if self.loaded && !self.loading {
            let keys: BTreeSet<&str> = self.rows.iter().map(Row::key).collect();
            let before = self.picked.len();
            self.picked.retain(|key| keys.contains(key.as_str()));
            if self.picked.len() != before {
                self.show_picked(cx);
            }
        }
        cx.notify();
    }

    /// Follows the uploads that go right into this folder.
    fn sync_uploads(&mut self, cx: &mut Context<Self>) {
        let uploads: Vec<u64> = self
            .activity
            .read(cx)
            .items()
            .iter()
            .filter(|item| {
                item.job.direction == Direction::Upload
                    && matches!(
                        item.state,
                        crate::activity::JobState::Waiting | crate::activity::JobState::Running
                    )
                    && item.connection == self.owner.id
                    && item.job.bucket == self.place.bucket
                    && paths::parent(&item.job.key) == self.place.prefix
            })
            .map(|item| item.id)
            .collect();
        if uploads != self.uploads {
            self.uploads = uploads;
            self.rebuild(cx);
        } else if !self.uploads.is_empty() {
            // The percentages move.
            cx.notify();
        }
    }

    /// An upload ended: its object shows without reading the folder again.
    fn on_activity(&mut self, _: Entity<Activity>, event: &ActivityEvent, cx: &mut Context<Self>) {
        let ActivityEvent::Uploaded {
            connection,
            bucket,
            key,
            size,
        } = event;
        if connection != &self.owner.id || bucket != &self.place.bucket || !self.loaded {
            return;
        }
        let Some(below) = key.strip_prefix(&self.place.prefix) else {
            return;
        };
        if let Some((folder, _)) = below.split_once('/') {
            let folder = format!("{}{folder}/", self.place.prefix);
            if let Err(index) = self.folders.binary_search(&folder) {
                self.folders.insert(index, folder);
                cx.emit(S3BrowserEvent::FoldersChanged(self.place.clone()));
            }
        } else {
            self.objects.retain(|object| &object.key != key);
            self.objects.push(Object {
                key: key.clone(),
                size: *size,
                modified: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .ok()
                    .map(|now| now.as_secs() as i64),
                // The class of an upload that names none.
                storage_class: Some("STANDARD".into()),
            });
            if self.shown.as_ref().is_some_and(|shown| &shown.key == key) {
                self.show_picked(cx);
            }
        }
        self.sync_uploads(cx);
        self.rebuild(cx);
    }

    fn go(&mut self, prefix: String, cx: &mut Context<Self>) {
        cx.emit(S3BrowserEvent::Navigate(Place {
            bucket: self.place.bucket.clone(),
            prefix,
        }));
    }

    fn index_of(&self, key: Option<&String>) -> Option<usize> {
        let key = key?;
        self.rows.iter().position(|row| row.key() == key)
    }

    fn pick_only(&mut self, key: Option<String>, cx: &mut Context<Self>) {
        self.picked = key.iter().cloned().collect();
        self.anchor.clone_from(&key);
        self.cursor = key;
        self.show_picked(cx);
    }

    /// Picks the rows from the anchor to `index`.
    fn stretch_to(&mut self, index: usize, cx: &mut Context<Self>) {
        let from = self.index_of(self.anchor.as_ref()).unwrap_or(index);
        let range = from.min(index)..=from.max(index);
        self.picked = self
            .rows
            .get(range)
            .unwrap_or_default()
            .iter()
            .map(|row| row.key().to_owned())
            .collect();
        self.cursor = self.rows.get(index).map(|row| row.key().to_owned());
        self.show_picked(cx);
    }

    fn click(&mut self, index: usize, event: &ClickEvent, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        let key = row.key().to_owned();
        let modifiers = event.modifiers();
        if modifiers.shift {
            self.stretch_to(index, cx);
        } else if modifiers.secondary(cx) {
            if !self.picked.remove(&key) {
                self.picked.insert(key.clone());
            }
            self.anchor = Some(key.clone());
            self.cursor = Some(key);
            self.show_picked(cx);
        } else if event.click_count() == 2
            && let Row::Folder(prefix) = row
        {
            self.go(prefix, cx);
        } else {
            self.pick_only(Some(key), cx);
        }
    }

    /// Moves the keyboard to row `index`, and stretches the pick with it
    /// when `stretch`.
    fn move_to(&mut self, index: usize, stretch: bool, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        if stretch {
            self.stretch_to(index, cx);
        } else {
            let key = row.key().to_owned();
            self.pick_only(Some(key), cx);
        }
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
    }

    fn step(&mut self, down: bool, stretch: bool, cx: &mut Context<Self>) {
        let index = match (self.index_of(self.cursor.as_ref()), down) {
            (None, _) => 0,
            (Some(index), true) => (index + 1).min(self.rows.len().saturating_sub(1)),
            (Some(index), false) => index.saturating_sub(1),
        };
        self.move_to(index, stretch, cx);
    }

    fn pick_all(&mut self, cx: &mut Context<Self>) {
        self.picked = self.rows.iter().map(|row| row.key().to_owned()).collect();
        self.show_picked(cx);
    }

    /// Reads the details and the preview when one object is picked.
    fn show_picked(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let object = match self.picked.len() {
            1 => self
                .picked
                .first()
                .and_then(|key| self.objects.iter().find(|object| &object.key == key)),
            _ => None,
        };
        let Some(object) = object else {
            self.shown = None;
            return;
        };
        let (key, size) = (object.key.clone(), object.size);
        self.shown = Some(Shown {
            key: key.clone(),
            details: Load::Loading,
            preview: Load::Loading,
            copied: false,
        });
        let bucket = self.place.bucket.clone();
        let details = {
            let (client, bucket, key) = (self.client.clone(), bucket.clone(), key.clone());
            krust_core::spawn(async move { client.details(&bucket, &key).await })
        };
        let preview = {
            let (client, key) = (self.client.clone(), key.clone());
            krust_core::spawn(async move { preview::read(&client, &bucket, &key, size).await })
        };
        let of = key.clone();
        cx.spawn(async move |this, cx| {
            let details = joined(details.await);
            this.update(cx, |this, cx| {
                if let Some(shown) = this.shown.as_mut().filter(|shown| shown.key == of) {
                    shown.details = match details {
                        Ok(details) => Load::Ready(details),
                        Err(error) => Load::Failed(error),
                    };
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let preview = joined(preview.await);
            this.update(cx, |this, cx| {
                if let Some(shown) = this.shown.as_mut().filter(|shown| shown.key == key) {
                    shown.preview = match preview {
                        Ok(preview) => Load::Ready(preview),
                        Err(error) => Load::Failed(error),
                    };
                    this.text_due = true;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn fail(&mut self, error: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice = Some(error.into());
        cx.notify();
    }

    /// Asks for files, or for folders, and uploads them here.
    fn pick_uploads(&mut self, folders: bool, window: &mut Window, cx: &mut Context<Self>) {
        let asking = cx.prompt_for_paths(PathPromptOptions {
            files: !folders,
            directories: folders,
            multiple: true,
            prompt: Some("Upload".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(answer) = asking.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| match answer {
                Ok(Some(paths)) => this.upload(paths, window, cx),
                Ok(None) => {}
                Err(error) => this.fail(format!("The file picker did not open: {error}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// Uploads files and folders into this folder. Asks about each name
    /// that is taken.
    pub fn upload(&mut self, picks: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if picks.is_empty() {
            return;
        }
        let place = self.place.clone();
        let planning = {
            let (client, place) = (self.client.clone(), place.clone());
            krust_core::spawn(async move {
                client
                    .plan_upload(&place.bucket, &place.prefix, picks)
                    .await
            })
        };
        cx.spawn_in(window, async move |this, cx| {
            let plan = joined(planning.await);
            this.update_in(cx, |this, window, cx| {
                let (uploads, taken) = match plan {
                    Ok(plan) => plan,
                    Err(error) => return this.fail(error, cx),
                };
                let (asked, free): (Vec<Upload>, Vec<Upload>) = uploads
                    .into_iter()
                    .partition(|upload| taken.contains(&upload.key));
                if asked.is_empty() {
                    return this.enqueue(&place.bucket, free, cx);
                }
                let browser = cx.entity().downgrade();
                TakenDialog::open(asked, window, cx, move |chosen, _, cx| {
                    let (bucket, free) = (place.bucket.clone(), free.clone());
                    browser
                        .update(cx, |this, cx| this.resolve(bucket, free, chosen, cx))
                        .ok();
                });
            })
            .ok();
        })
        .detach();
    }

    /// Finds a free name for each upload that keeps both, then starts them.
    fn resolve(
        &mut self,
        bucket: String,
        mut uploads: Vec<Upload>,
        chosen: Vec<(Upload, Choice)>,
        cx: &mut Context<Self>,
    ) {
        let client = self.client.clone();
        let naming = {
            let bucket = bucket.clone();
            krust_core::spawn(async move {
                let mut planned: BTreeSet<String> =
                    uploads.iter().map(|upload| upload.key.clone()).collect();
                for (mut upload, choice) in chosen {
                    match choice {
                        Choice::Skip => continue,
                        Choice::Replace => {}
                        Choice::KeepBoth => {
                            upload.key = client.free_key(&bucket, &upload.key, &planned).await?;
                        }
                    }
                    planned.insert(upload.key.clone());
                    uploads.push(upload);
                }
                Ok(uploads)
            })
        };
        cx.spawn(async move |this, cx| {
            let named = joined(naming.await);
            this.update(cx, |this, cx| match named {
                Ok(uploads) => this.enqueue(&bucket, uploads, cx),
                Err(error) => this.fail(error, cx),
            })
            .ok();
        })
        .detach();
    }

    fn enqueue(&mut self, bucket: &str, uploads: Vec<Upload>, cx: &mut Context<Self>) {
        let jobs = uploads
            .into_iter()
            .map(|upload| Job {
                direction: Direction::Upload,
                bucket: bucket.to_owned(),
                key: upload.key,
                path: upload.path,
                size: upload.size,
            })
            .collect();
        self.start(jobs, cx);
    }

    fn start(&mut self, jobs: Vec<Job>, cx: &mut Context<Self>) {
        let (id, client) = (self.owner.id.clone(), self.client.clone());
        self.activity
            .update(cx, |activity, cx| activity.add(&id, &client, jobs, cx));
    }

    /// Downloads what is picked: one object to a file the user names, and
    /// anything else into a folder.
    fn download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picks: Vec<String> = self.picked.iter().cloned().collect();
        let bucket = self.place.bucket.clone();
        let downloads = downloads_folder();
        if let [key] = &picks[..]
            && !key.ends_with('/')
        {
            let key = key.clone();
            let size = self
                .objects
                .iter()
                .find(|object| object.key == key)
                .map_or(0, |object| object.size);
            let name = paths::file_name(paths::name(&key));
            let asking = cx.prompt_for_new_path(&downloads, Some(&name));
            cx.spawn_in(window, async move |this, cx| {
                let Ok(answer) = asking.await else {
                    return;
                };
                this.update(cx, |this, cx| match answer {
                    Ok(Some(path)) => this.start(
                        vec![Job {
                            direction: Direction::Download,
                            bucket,
                            key,
                            path,
                            size,
                        }],
                        cx,
                    ),
                    Ok(None) => {}
                    Err(error) => this.fail(format!("The file picker did not open: {error}"), cx),
                })
                .ok();
            })
            .detach();
            return;
        }
        if picks.is_empty() {
            return;
        }
        let asking = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Download".into()),
        });
        let client = self.client.clone();
        cx.spawn_in(window, async move |this, cx| {
            let folder = match asking.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Ok(None)) | Err(_) => None,
                Ok(Err(error)) => {
                    this.update(cx, |this, cx| {
                        this.fail(format!("The file picker did not open: {error}"), cx)
                    })
                    .ok();
                    None
                }
            };
            let Some(folder) = folder else {
                return;
            };
            let planning = {
                let bucket = bucket.clone();
                krust_core::spawn(
                    async move { client.plan_download(&bucket, &picks, &folder).await },
                )
            };
            let plan = joined(planning.await);
            this.update(cx, |this, cx| match plan {
                Ok(plan) => {
                    let jobs = plan
                        .into_iter()
                        .map(|download| Job {
                            direction: Direction::Download,
                            bucket: bucket.clone(),
                            key: download.key,
                            path: download.path,
                            size: download.size,
                        })
                        .collect();
                    this.start(jobs, cx);
                }
                Err(error) => this.fail(error, cx),
            })
            .ok();
        })
        .detach();
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // An upload on its way is stopped from the tray, not deleted.
        let picks: Vec<String> = self
            .rows
            .iter()
            .filter(|row| !matches!(row, Row::Uploading { .. }))
            .map(|row| row.key().to_owned())
            .filter(|key| self.picked.contains(key))
            .collect();
        if picks.is_empty() {
            return;
        }
        let (name, production) = self.owner.name_and_production(cx);
        let browser = cx.entity().downgrade();
        let place = self.place.clone();
        DeleteDialog::open(
            self.client.clone(),
            self.place.bucket.clone(),
            picks,
            production.then_some(name),
            self.versioning == Some(true),
            window,
            cx,
            move |_, cx| {
                browser
                    .update(cx, |this, cx| {
                        this.reload(cx);
                        cx.emit(S3BrowserEvent::FoldersChanged(place.clone()));
                    })
                    .ok();
            },
        );
    }

    fn new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let browser = cx.entity().downgrade();
        let place = self.place.clone();
        NameDialog::open(
            self.client.clone(),
            Making::Folder {
                bucket: place.bucket.clone(),
                prefix: place.prefix.clone(),
            },
            window,
            cx,
            move |prefix, _, cx| {
                browser
                    .update(cx, |this, cx| {
                        // `a/b` made `a/` here.
                        let first = prefix
                            .strip_prefix(&place.prefix)
                            .and_then(|below| below.split_once('/'))
                            .map(|(folder, _)| format!("{}{folder}/", place.prefix));
                        this.pick_only(first, cx);
                        this.reload(cx);
                        cx.emit(S3BrowserEvent::FoldersChanged(place.clone()));
                    })
                    .ok();
            },
        );
    }

    fn copy_uri(&mut self, cx: &mut Context<Self>) {
        let uris: Vec<String> = self
            .rows
            .iter()
            .filter(|row| self.picked.contains(row.key()))
            .map(|row| uri(&self.place.bucket, row.key()))
            .collect();
        if !uris.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(uris.join("\n")));
        }
    }

    /// Copies a presigned URL of the object `key`.
    fn copy_link(&mut self, key: String, cx: &mut Context<Self>) {
        let (client, bucket) = (self.client.clone(), self.place.bucket.clone());
        let expires = self.expiry.1;
        let signing = {
            let key = key.clone();
            krust_core::spawn(async move { client.presigned_url(&bucket, &key, expires).await })
        };
        cx.spawn(async move |this, cx| {
            let link = joined(signing.await);
            this.update(cx, |this, cx| match link {
                Ok(link) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(link));
                    if let Some(shown) = this.shown.as_mut().filter(|shown| shown.key == key) {
                        shown.copied = true;
                    }
                    cx.notify();
                }
                Err(error) => this.fail(error, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Shows the image in a dialog as large as the window allows.
    fn open_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Shown {
            key,
            preview: Load::Ready(Preview::Image { image, .. }),
            ..
        }) = &self.shown
        else {
            return;
        };
        let (image, name) = (
            image.clone(),
            SharedString::from(paths::name(key).to_owned()),
        );
        window.open_dialog(cx, move |surface, window, _| {
            let viewport = window.viewport_size();
            surface.w(viewport.width * 0.9).title(name.clone()).child(
                div()
                    .id("s3-image")
                    .test_support()
                    .h(viewport.height * 0.75)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        img(image.clone())
                            .max_w_full()
                            .max_h_full()
                            .object_fit(ObjectFit::ScaleDown),
                    ),
            )
        });
    }
}

/// Where a save dialog starts.
fn downloads_folder() -> PathBuf {
    let home = std::env::home_dir().unwrap_or_default();
    let downloads = home.join("Downloads");
    if downloads.is_dir() { downloads } else { home }
}

impl S3Browser {
    /// The bucket and each folder of the path; a click goes there.
    fn render_path(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let above: Vec<&str> = paths::ancestors(&self.place.prefix).collect();
        // A deep path keeps its start and its end.
        let hidden = above.len().saturating_sub(3);
        let crumb = |index: usize, text: String, prefix: String, last: bool| {
            div()
                .id(("s3-crumb", index))
                .test_support()
                .role(Role::Link)
                .aria_label(SharedString::from(text.clone()))
                .max_w(px(200.))
                .px_1()
                .rounded(px(3.))
                .cursor_pointer()
                .hover(|crumb| crumb.bg(palette.hover))
                .child(Label::new(text).truncate().text_color(if last {
                    palette.text
                } else {
                    palette.muted
                }))
                .on_click(cx.listener(move |this, _, _, cx| this.go(prefix.clone(), cx)))
        };
        let slash = |index: usize| {
            Label::new("/")
                .id(("s3-slash", index))
                .text_color(palette.muted.opacity(0.6))
        };
        let mut path = h_flex()
            .min_w_0()
            .overflow_hidden()
            .font_family(mono)
            .text_size(px(12.))
            .child(crumb(
                0,
                self.place.bucket.clone(),
                String::new(),
                above.is_empty(),
            ));
        if hidden > 0 {
            path = path
                .child(slash(0))
                .child(Label::new(" … ").text_color(palette.muted));
        }
        let count = above.len();
        for (index, prefix) in above.into_iter().enumerate().skip(hidden) {
            path = path.child(slash(index + 1)).child(crumb(
                index + 1,
                paths::name(prefix).trim_end_matches('/').to_owned(),
                prefix.to_owned(),
                index + 1 == count,
            ));
        }
        path
    }

    fn render_toolbar(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let more = if self.next.is_some() { "+" } else { "" };
        let size: u64 = self.objects.iter().map(|object| object.size).sum();
        let mut counts = vec![format!(
            "{}{more} {}",
            grouped(self.objects.len() as u64),
            if self.objects.len() == 1 && more.is_empty() {
                "object"
            } else {
                "objects"
            }
        )];
        if size > 0 {
            counts.push(format!("{}{more}", byte_size(size)));
        }
        let counts = SharedString::from(counts.join("  ·  "));
        let none = self.picked.is_empty();
        let copied = uri(&self.place.bucket, &self.place.prefix);
        let browser = cx.entity().downgrade();
        h_flex()
            .id("s3-toolbar")
            .h(px(44.))
            .flex_none()
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.panel)
            .child(lucide("package").size(px(14.)).text_color(palette.muted))
            .child(self.render_path(palette, cx))
            .child(
                Button::new("s3-copy-path")
                    .ghost()
                    .xsmall()
                    .icon(lucide("copy"))
                    .tooltip("Copy S3 URI")
                    .accessibility_label("Copy S3 URI")
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
                    }),
            )
            .when(self.versioning == Some(true), |bar| {
                bar.child(
                    div()
                        .id("s3-versioning")
                        .test_support()
                        .aria_label("Versioning")
                        .flex_none()
                        .px(px(6.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(palette.border)
                        .child(
                            Label::new("Versioning")
                                .text_size(px(11.))
                                .text_color(palette.muted),
                        ),
                )
            })
            .child(div().flex_1())
            .when(self.loaded, |bar| {
                bar.child(
                    div()
                        .id("s3-counts")
                        .test_support()
                        .aria_label(counts.clone())
                        .flex_none()
                        .child(
                            Label::new(counts)
                                .text_size(px(12.))
                                .text_color(palette.muted),
                        ),
                )
            })
            .child(
                Button::new("s3-reload")
                    .ghost()
                    .xsmall()
                    .icon(lucide("refresh-cw"))
                    .tooltip(if cfg!(target_os = "macos") {
                        "Reload (Cmd+R)"
                    } else {
                        "Reload (Ctrl+R)"
                    })
                    .accessibility_label("Reload")
                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            )
            .child(
                Button::new("s3-new-folder")
                    .ghost()
                    .xsmall()
                    .icon(lucide("folder-plus"))
                    .tooltip("New folder")
                    .accessibility_label("New folder")
                    .on_click(cx.listener(|this, _, window, cx| this.new_folder(window, cx))),
            )
            .child(
                Button::new("s3-download")
                    .ghost()
                    .xsmall()
                    .icon(lucide("download"))
                    .tooltip("Download")
                    .accessibility_label("Download")
                    .disabled(none)
                    .on_click(cx.listener(|this, _, window, cx| this.download(window, cx))),
            )
            .child(
                Button::new("s3-delete")
                    .xsmall()
                    .custom(quiet_danger_variant(palette, cx))
                    .icon(lucide("trash"))
                    .tooltip("Delete (Delete)")
                    .accessibility_label("Delete")
                    .disabled(none)
                    .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx))),
            )
            .child(
                Button::new("s3-upload")
                    .primary()
                    .xsmall()
                    .icon(lucide("upload"))
                    .label("Upload")
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                        let item = |label: &'static str, folders: bool| {
                            let browser = browser.clone();
                            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                                browser
                                    .update(cx, |this, cx| this.pick_uploads(folders, window, cx))
                                    .ok();
                            })
                        };
                        menu.item(item("Files…", false)).item(item("Folder…", true))
                    }),
            )
    }

    fn render_head(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let (sorted, descending) = self.sort;
        let head = |id: &'static str, label: &'static str, by: Option<SortBy>| {
            h_flex()
                .id(id)
                .test_support()
                .role(Role::Button)
                .aria_label(label)
                .h_full()
                .px_3()
                .gap_1()
                .child(
                    Label::new(label)
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .truncate(),
                )
                .when(by == Some(sorted), |head| {
                    head.child(
                        lucide(if descending { "arrow-down" } else { "arrow-up" })
                            .size(px(12.))
                            .text_color(palette.accent),
                    )
                })
                .when_some(by, |head, by| {
                    head.cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| this.sort_by(by, cx)))
                })
        };
        h_flex()
            .h(ROW_HEIGHT)
            .flex_none()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.panel)
            .child(head("s3-by-name", "Name", Some(SortBy::Name)).flex_1())
            .child(
                head("s3-by-size", "Size", Some(SortBy::Size))
                    .w(SIZE_WIDTH)
                    .justify_end(),
            )
            .child(
                head("s3-by-modified", "Last modified", Some(SortBy::Modified))
                    .w(MODIFIED_WIDTH)
                    .tooltip(|window, cx| Tooltip::new("UTC").build(window, cx)),
            )
            .child(head("s3-class", "Storage class", None).w(CLASS_WIDTH))
    }

    fn render_row(&self, index: usize, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(index) else {
            return div().into_any_element();
        };
        let mono = cx.theme().mono_font_family.clone();
        let picked = self.picked.contains(row.key());
        let name = SharedString::from(paths::name(row.key()).to_owned());
        let muted = |id: &'static str, text: String| {
            Label::new(text)
                .id(id)
                .text_size(px(12.))
                .text_color(palette.muted)
        };
        let uploading = matches!(row, Row::Uploading { .. });
        let (symbol, size, modified, class, progress) = match row {
            Row::Folder(_) => ("folder", String::new(), String::new(), String::new(), None),
            Row::Object(object) => (
                icon(&object.key),
                byte_size(object.size),
                object
                    .modified
                    .map(|at| timestamp(at).chars().take(16).collect())
                    .unwrap_or_default(),
                object.storage_class.clone().unwrap_or_default(),
                None,
            ),
            Row::Uploading { id, key, .. } => {
                let progress = self
                    .activity
                    .read(cx)
                    .items()
                    .iter()
                    .find(|item| item.id == *id)
                    .map_or(0., |item| item.progress());
                (
                    icon(key),
                    format!("{:.0}%", progress * 100.),
                    "uploading…".to_owned(),
                    String::new(),
                    Some(progress),
                )
            }
        };
        let browser = cx.entity().downgrade();
        h_flex()
            .id(("s3-row", index))
            .test_support()
            .role(Role::Row)
            .aria_label(name.clone())
            .aria_selected(picked)
            .relative()
            .w_full()
            .h(ROW_HEIGHT)
            .border_b_1()
            .border_color(palette.border.opacity(0.5))
            .when(picked, |row| {
                row.bg(palette.accent.opacity(0.10)).child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(px(2.))
                        .bg(palette.accent),
                )
            })
            .when(!picked, |row| row.hover(|row| row.bg(palette.hover)))
            .when(uploading, |row| row.opacity(0.6))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .px_3()
                    .gap_2()
                    .child(
                        lucide(symbol)
                            .size(px(14.))
                            .flex_none()
                            .text_color(palette.muted),
                    )
                    .child(div().min_w_0().child(Label::new(name).truncate()))
                    .when_some(progress, |cell, progress| {
                        cell.child(
                            div()
                                .w(px(56.))
                                .h(px(3.))
                                .flex_none()
                                .rounded_full()
                                .bg(palette.border)
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(progress))
                                        .rounded_full()
                                        .bg(palette.accent),
                                ),
                        )
                    }),
            )
            .child(
                h_flex()
                    .w(SIZE_WIDTH)
                    .px_3()
                    .justify_end()
                    .font_family(mono.clone())
                    .child(muted("s3-row-size", size)),
            )
            .child(
                div()
                    .w(MODIFIED_WIDTH)
                    .px_3()
                    .font_family(mono)
                    .child(muted("s3-row-modified", modified)),
            )
            .child(
                div()
                    .w(CLASS_WIDTH)
                    .px_3()
                    .child(muted("s3-row-class", class).truncate()),
            )
            .on_click(
                cx.listener(move |this, event: &ClickEvent, _, cx| this.click(index, event, cx)),
            )
            .context_menu(move |menu, _, cx| row_menu(menu, browser.clone(), index, cx))
            .into_any_element()
    }

    fn render_list(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let empty: Option<SharedString> = if !self.rows.is_empty() {
            None
        } else if self.loading {
            Some("Reading…".into())
        } else if self.error.is_some() {
            None
        } else if self.filtered.is_empty() {
            Some("Empty folder".into())
        } else if self.by_prefix {
            Some("No name starts with this.".into())
        } else {
            Some("No name matches.".into())
        };
        let count = self.rows.len();
        div()
            .id("s3-list")
            .test_support()
            .role(Role::Grid)
            .aria_label("Objects")
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &PickUp, _, cx| this.step(false, false, cx)))
            .on_action(cx.listener(|this, _: &PickDown, _, cx| this.step(true, false, cx)))
            .on_action(cx.listener(|this, _: &StretchUp, _, cx| this.step(false, true, cx)))
            .on_action(cx.listener(|this, _: &StretchDown, _, cx| this.step(true, true, cx)))
            .on_action(cx.listener(|this, _: &PickFirst, _, cx| this.move_to(0, false, cx)))
            .on_action(cx.listener(|this, _: &PickLast, _, cx| {
                this.move_to(this.rows.len().saturating_sub(1), false, cx)
            }))
            .on_action(cx.listener(|this, _: &PickAll, _, cx| this.pick_all(cx)))
            .on_action(cx.listener(|this, _: &OpenPicked, _, cx| {
                if this.picked.len() == 1
                    && let Some(prefix) = this.picked.first().filter(|key| key.ends_with('/'))
                {
                    this.go(prefix.clone(), cx);
                }
            }))
            .on_action(cx.listener(|this, _: &OpenParent, _, cx| {
                if !this.place.prefix.is_empty() {
                    this.go(paths::parent(&this.place.prefix).to_owned(), cx);
                }
            }))
            .on_action(cx.listener(|this, _: &DeletePicked, window, cx| this.delete(window, cx)))
            .on_action(cx.listener(|this, _: &CopyUri, _, cx| this.copy_uri(cx)))
            .flex_1()
            .min_h_0()
            .when_some(empty, |list, text| {
                list.child(
                    h_flex()
                        .size_full()
                        .justify_center()
                        .child(Label::new(text).text_color(palette.muted)),
                )
            })
            .when(count > 0, |list| {
                list.child(
                    uniform_list(
                        "s3-rows",
                        count,
                        cx.processor(|this, range: Range<usize>, _, cx| {
                            if this.next.is_some()
                                && !this.loading
                                && this.error.is_none()
                                && range.end + LOAD_AHEAD >= this.rows.len()
                            {
                                this.read(this.next.clone(), cx);
                            }
                            let palette = Palette::of(cx);
                            range
                                .map(|index| this.render_row(index, &palette, cx))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&self.scroll)
                    .size_full(),
                )
            })
    }

    /// One line of the details panel.
    fn fact(
        id: &'static str,
        name: &'static str,
        value: SharedString,
        palette: &Palette,
        mono: SharedString,
        hint: Option<&'static str>,
    ) -> impl IntoElement + use<> {
        h_flex()
            .id(id)
            .when_some(hint, |fact, hint| {
                fact.tooltip(move |window, cx| Tooltip::new(hint).build(window, cx))
            })
            .test_support()
            .aria_label(value.clone())
            .items_start()
            .gap_2()
            .child(
                div().w(px(92.)).flex_none().child(
                    Label::new(name)
                        .text_size(px(12.))
                        .text_color(palette.muted),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_family(mono)
                    .child(Label::new(value).text_size(px(12.)).whitespace_normal()),
            )
    }

    fn render_details(
        &self,
        shown: &Shown,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let name = SharedString::from(paths::name(&shown.key).to_owned());
        let heading = |text: &'static str| {
            Label::new(text)
                .id(text)
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.muted)
        };
        let note = |text: SharedString, color: Hsla| {
            div()
                .id("s3-preview-note")
                .test_support()
                .aria_label(text.clone())
                .child(Label::new(text).text_size(px(12.)).text_color(color))
        };
        let preview = match &shown.preview {
            Load::Loading => note("Reading…".into(), palette.muted).into_any_element(),
            Load::Failed(error) => note(error.clone(), palette.danger).into_any_element(),
            Load::Ready(Preview::None(why)) => {
                note((*why).into(), palette.muted).into_any_element()
            }
            Load::Ready(Preview::Image {
                image,
                width,
                height,
            }) => v_flex()
                .gap_1()
                .child(
                    div()
                        .id("s3-preview-image")
                        .test_support()
                        .h(px(170.))
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.background)
                        .overflow_hidden()
                        .cursor_pointer()
                        .child(
                            img(image.clone())
                                .max_w_full()
                                .max_h_full()
                                .object_fit(ObjectFit::ScaleDown),
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.open_image(window, cx))),
                )
                .child(
                    h_flex()
                        .when(*width > 0, |line| {
                            line.child(
                                Label::new(format!("{width} × {height}"))
                                    .text_size(px(11.))
                                    .text_color(palette.muted),
                            )
                        })
                        .child(div().flex_1())
                        .child(
                            Button::new("s3-open-image")
                                .ghost()
                                .xsmall()
                                .label("Open full size")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.open_image(window, cx)),
                                ),
                        ),
                )
                .into_any_element(),
            Load::Ready(Preview::Text { cut, .. }) => v_flex()
                .gap_1()
                .child(
                    div()
                        .id("s3-preview-text")
                        .test_support()
                        .h(px(200.))
                        .w_full()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(palette.border)
                        .overflow_hidden()
                        .child(
                            Editor::new(&self.text)
                                .readonly(true)
                                .appearance(false)
                                .h_full()
                                .font_family(mono.clone())
                                .text_size(px(12.)),
                        ),
                )
                .when(*cut, |text| {
                    text.child(
                        Label::new("First 64 KB")
                            .text_size(px(11.))
                            .text_color(palette.muted),
                    )
                })
                .into_any_element(),
        };
        let fact = |id, name, value: SharedString| {
            Self::fact(id, name, value, palette, mono.clone(), None)
        };
        let facts: AnyElement = match &shown.details {
            Load::Loading => Label::new("Reading…")
                .text_size(px(12.))
                .text_color(palette.muted)
                .into_any_element(),
            Load::Failed(error) => Label::new(error.clone())
                .text_size(px(12.))
                .text_color(palette.danger)
                .into_any_element(),
            Load::Ready(details) => v_flex()
                .gap_2()
                .child(fact("s3-key", "Key", shown.key.clone().into()))
                .child(fact(
                    "s3-size",
                    "Size",
                    format!(
                        "{} ({} bytes)",
                        byte_size(details.size),
                        grouped(details.size)
                    )
                    .into(),
                ))
                .when_some(details.content_type.clone(), |facts, value| {
                    facts.child(fact("s3-content-type", "Content-Type", value.into()))
                })
                .when_some(details.modified, |facts, at| {
                    facts.child(fact(
                        "s3-modified",
                        "Last modified",
                        format!("{} UTC", timestamp(at)).into(),
                    ))
                })
                // S3 leaves the class out for the standard one.
                .child(fact(
                    "s3-storage-class",
                    "Storage class",
                    details
                        .storage_class
                        .clone()
                        .unwrap_or_else(|| "STANDARD".into())
                        .into(),
                ))
                .when_some(details.etag.clone(), |facts, value| {
                    facts.child(Self::fact(
                        "s3-etag",
                        "ETag",
                        value.into(),
                        palette,
                        mono.clone(),
                        Some("For a multipart upload this is not the MD5 of the object."),
                    ))
                })
                .when_some(details.version_id.clone(), |facts, value| {
                    facts.child(fact("s3-version", "Version ID", value.into()))
                })
                .into_any_element(),
        };
        let metadata: Vec<(String, String)> = match &shown.details {
            Load::Ready(details) => details
                .headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), value.clone()))
                .chain(details.metadata.clone())
                .collect(),
            _ => Vec::new(),
        };
        let expiry = self.expiry;
        let browser = cx.entity().downgrade();
        let link_key = shown.key.clone();
        v_flex()
            .id("s3-details")
            .test_support()
            .aria_label(name.clone())
            .size_full()
            .border_l_1()
            .border_color(palette.border)
            .bg(palette.panel)
            .child(
                h_flex()
                    .h(px(36.))
                    .flex_none()
                    .pl_3()
                    .pr_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Label::new(name).font_weight(FontWeight::MEDIUM).truncate()),
                    )
                    .child(
                        Button::new("s3-details-download")
                            .ghost()
                            .xsmall()
                            .icon(lucide("download"))
                            .tooltip("Download")
                            .accessibility_label("Download")
                            .on_click(cx.listener(|this, _, window, cx| this.download(window, cx))),
                    )
                    .child(
                        Button::new("s3-details-close")
                            .ghost()
                            .xsmall()
                            .icon(lucide("x"))
                            .tooltip("Close")
                            .accessibility_label("Close details")
                            .on_click(cx.listener(|this, _, _, cx| this.pick_only(None, cx))),
                    ),
            )
            .child(
                v_flex()
                    .id("s3-details-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_3()
                    .gap_4()
                    .child(preview)
                    .child(facts)
                    .when(!metadata.is_empty(), |body| {
                        body.child(v_flex().gap_2().child(heading("METADATA")).children(
                            metadata.into_iter().map(|(name, value)| {
                                h_flex()
                                    .id(SharedString::from(format!("s3-metadata:{name}")))
                                    .items_start()
                                    .gap_2()
                                    .font_family(mono.clone())
                                    .child(
                                        div().w(px(120.)).flex_none().child(
                                            Label::new(name)
                                                .text_size(px(12.))
                                                .text_color(palette.muted)
                                                .truncate(),
                                        ),
                                    )
                                    .child(div().flex_1().min_w_0().child(
                                        Label::new(value).text_size(px(12.)).whitespace_normal(),
                                    ))
                            }),
                        ))
                    })
                    .child(
                        v_flex().gap_2().child(heading("PRESIGNED URL")).child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Label::new("Expires in")
                                        .text_size(px(12.))
                                        .text_color(palette.muted),
                                )
                                .child(
                                    Button::new("s3-expiry")
                                        .xsmall()
                                        .outline()
                                        .label(expiry.0)
                                        .icon(lucide("chevron-down"))
                                        .dropdown_menu(move |menu, _, _| {
                                            EXPIRIES.iter().fold(menu, |menu, choice| {
                                                let (browser, choice) = (browser.clone(), *choice);
                                                menu.item(
                                                    PopupMenuItem::new(choice.0)
                                                        .checked(choice == expiry)
                                                        .on_click(move |_, _, cx| {
                                                            browser
                                                                .update(cx, |this, cx| {
                                                                    this.expiry = choice;
                                                                    if let Some(shown) =
                                                                        &mut this.shown
                                                                    {
                                                                        shown.copied = false;
                                                                    }
                                                                    cx.notify();
                                                                })
                                                                .ok();
                                                        }),
                                                )
                                            })
                                        }),
                                )
                                .child(div().flex_1())
                                .child(
                                    Button::new("s3-copy-link")
                                        .xsmall()
                                        .outline()
                                        .icon(lucide(if shown.copied {
                                            "circle-check"
                                        } else {
                                            "link"
                                        }))
                                        .label(if shown.copied { "Copied" } else { "Copy link" })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.copy_link(link_key.clone(), cx)
                                        })),
                                ),
                        ),
                    ),
            )
    }

    fn render_status(&self, palette: &Palette) -> impl IntoElement {
        let more = if self.next.is_some() { "+" } else { "" };
        let folders = self.folders.len();
        let mut parts = vec![format!(
            "{}{more} objects, {} {}",
            grouped(self.objects.len() as u64),
            grouped(folders as u64),
            if folders == 1 { "folder" } else { "folders" }
        )];
        if self.objects.len() == 1 && more.is_empty() {
            parts[0] = parts[0].replacen("objects", "object", 1);
        }
        if !self.picked.is_empty() {
            let size: u64 = self
                .objects
                .iter()
                .filter(|object| self.picked.contains(&object.key))
                .map(|object| object.size)
                .sum();
            parts.push(format!(
                "{} selected{}",
                grouped(self.picked.len() as u64),
                if size > 0 {
                    format!(" ({})", byte_size(size))
                } else {
                    String::new()
                }
            ));
        }
        if self.loading {
            parts.push("reading…".into());
        } else if let Some(took) = self.took {
            parts.push(format!("last page {} ms", took.as_millis()));
        }
        let text = SharedString::from(parts.join("  ·  "));
        h_flex()
            .id("s3-status")
            .test_support()
            .role(Role::Status)
            .aria_label(text.clone())
            .h(px(28.))
            .flex_none()
            .px_3()
            .border_t_1()
            .border_color(palette.border)
            .bg(palette.panel)
            .child(
                Label::new(text)
                    .text_size(px(11.))
                    .text_color(palette.muted),
            )
    }
}

impl Render for S3Browser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        // The editor takes its text with a window, which the read has not.
        if std::mem::take(&mut self.text_due)
            && let Some(Shown {
                preview: Load::Ready(Preview::Text { text, .. }),
                ..
            }) = &self.shown
        {
            let text = text.clone();
            self.text
                .update(cx, |editor, cx| editor.set_value(text, window, cx));
        }
        let long = self.by_prefix || self.next.is_some();
        self.filter.update(cx, |filter, cx| {
            filter.set_placeholder(
                if long {
                    "Filter this folder by prefix"
                } else {
                    "Filter this folder by name"
                },
                window,
                cx,
            )
        });
        let problem = self.error.clone().or_else(|| self.notice.clone());
        let retry = self.error.is_some();
        let list = v_flex()
            .size_full()
            .child(
                div().px_2().py(px(6.)).flex_none().child(
                    Input::new(&self.filter)
                        .id("s3-filter")
                        .small()
                        .cleanable(true)
                        .prefix(lucide("search").size(px(13.)).text_color(palette.muted)),
                ),
            )
            .child(self.render_head(&palette, cx))
            .child(self.render_list(&palette, cx));
        let details = self
            .shown
            .as_ref()
            .map(|shown| self.render_details(shown, &palette, cx).into_any_element());
        v_flex()
            .id("s3-browser")
            .test_support()
            .size_full()
            .bg(palette.background)
            .text_size(px(13.))
            .drag_over::<ExternalPaths>({
                let accent = palette.accent;
                move |style, _, _, _| style.bg(accent.opacity(0.08))
            })
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.upload(paths.paths().to_vec(), window, cx)
            }))
            .child(self.render_toolbar(&palette, cx))
            .when_some(problem, |browser, error| {
                browser.child(
                    h_flex()
                        .id("s3-error")
                        .test_support()
                        .aria_label(error.clone())
                        .flex_none()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .bg(palette.danger.opacity(0.1))
                        .border_b_1()
                        .border_color(palette.danger.opacity(0.4))
                        .child(
                            lucide("circle-alert")
                                .size(px(14.))
                                .text_color(palette.danger),
                        )
                        .child(
                            div().flex_1().min_w_0().child(
                                Label::new(error)
                                    .text_size(px(12.))
                                    .text_color(palette.danger),
                            ),
                        )
                        .child(if retry {
                            Button::new("s3-retry")
                                .ghost()
                                .xsmall()
                                .label("Try again")
                                .on_click(cx.listener(|this, _, _, cx| this.reload(cx)))
                        } else {
                            Button::new("s3-dismiss")
                                .ghost()
                                .xsmall()
                                .icon(lucide("x"))
                                .tooltip("Dismiss")
                                .accessibility_label("Dismiss")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.notice = None;
                                    cx.notify();
                                }))
                        }),
                )
            })
            .child(
                div().flex_1().min_h_0().child(match details {
                    None => list.into_any_element(),
                    Some(details) => h_resizable("s3-split")
                        .child(resizable_panel().child(list))
                        .child(
                            resizable_panel()
                                .size(px(320.))
                                .size_range(px(260.)..px(560.))
                                .child(details),
                        )
                        .into_any_element(),
                }),
            )
            .child(self.render_status(&palette))
    }
}

/// The right-click menu of a row. It acts on the picked rows; a row that is
/// not picked becomes the pick.
fn row_menu(
    menu: PopupMenu,
    browser: WeakEntity<S3Browser>,
    index: usize,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(state) = browser.upgrade() else {
        return menu;
    };
    let Some(row) = state.read(cx).rows.get(index).cloned() else {
        return menu;
    };
    if matches!(row, Row::Uploading { .. }) {
        return menu;
    }
    let key = row.key().to_owned();
    if !state.read(cx).picked.contains(&key) {
        state.update(cx, |this, cx| this.pick_only(Some(key.clone()), cx));
    }
    let one = state.read(cx).picked.len() == 1;
    let folder = matches!(row, Row::Folder(_));
    let item =
        |label: &'static str,
         run: fn(&mut S3Browser, String, &mut Window, &mut Context<S3Browser>)| {
            let (browser, key) = (browser.clone(), key.clone());
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                browser
                    .update(cx, |this, cx| run(this, key.clone(), window, cx))
                    .ok();
            })
        };
    menu.when(one && folder, |menu| {
        menu.item(item("Open", |this, prefix, _, cx| this.go(prefix, cx)))
            .item(item("Open in new tab", |this, prefix, _, cx| {
                cx.emit(S3BrowserEvent::OpenInNewTab(Place {
                    bucket: this.place.bucket.clone(),
                    prefix,
                }))
            }))
            .separator()
    })
    .item(item("Download…", |this, _, window, cx| {
        this.download(window, cx)
    }))
    .item(item("Copy S3 URI", |this, _, _, cx| this.copy_uri(cx)))
    .when(one && !folder, |menu| {
        menu.item(item("Copy presigned URL", |this, key, _, cx| {
            this.copy_link(key, cx)
        }))
    })
    .separator()
    .item(item("Delete…", |this, _, window, cx| {
        this.delete(window, cx)
    }))
}
