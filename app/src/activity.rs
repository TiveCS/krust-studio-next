//! The activity tray: uploads and downloads of every connection, in the
//! bottom-right corner. See "Activity tray" in the UI spec.

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    label::Label,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::{
    model::ConnectionId,
    s3::{S3Client, S3Error, Transfer, paths},
};

use crate::{
    s3::byte_size,
    theme::{Palette, lucide},
};

/// Files on their way at once. A big file also sends its parts side by side.
const AT_ONCE: usize = 3;
/// How often the bars move.
const TICK: Duration = Duration::from_millis(150);
/// The tray shrinks to a chip this long after the last file ends.
const SHRINK_AFTER: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Upload,
    Download,
}

/// A file to move. `key` is the object, `path` the local file.
#[derive(Clone, Debug)]
pub struct Job {
    pub direction: Direction,
    pub bucket: String,
    pub key: String,
    pub path: PathBuf,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobState {
    Waiting,
    Running,
    Done,
    Failed(SharedString),
}

pub struct Item {
    pub id: u64,
    pub connection: ConnectionId,
    pub job: Job,
    pub state: JobState,
    client: Arc<S3Client>,
    transfer: Arc<Transfer>,
}

impl Item {
    /// From 0 to 1.
    pub fn progress(&self) -> f32 {
        match (&self.state, self.job.size) {
            (JobState::Done, _) => 1.,
            (_, 0) => 0.,
            (_, size) => (self.transfer.done() as f32 / size as f32).min(1.),
        }
    }

    fn is_active(&self) -> bool {
        matches!(self.state, JobState::Waiting | JobState::Running)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActivityEvent {
    /// An object is in the bucket now.
    Uploaded {
        connection: ConnectionId,
        bucket: String,
        key: String,
        size: u64,
    },
}

#[derive(Default)]
pub struct Activity {
    items: Vec<Item>,
    next_id: u64,
    /// The tray is open; otherwise it is a chip.
    open: bool,
    /// When this run of transfers began, for the speed.
    started: Option<Instant>,
    /// Redraws the bars while files move.
    ticking: Option<Task<()>>,
    shrinking: Option<Task<()>>,
}

impl EventEmitter<ActivityEvent> for Activity {}

impl Activity {
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// How many files wait or move, on `connection` or on all.
    pub fn active(&self, connection: Option<&ConnectionId>) -> usize {
        self.items
            .iter()
            .filter(|item| item.is_active())
            .filter(|item| connection.is_none_or(|id| &item.connection == id))
            .count()
    }

    pub fn add(
        &mut self,
        connection: &ConnectionId,
        client: &Arc<S3Client>,
        jobs: Vec<Job>,
        cx: &mut Context<Self>,
    ) {
        if jobs.is_empty() {
            return;
        }
        if self.active(None) == 0 {
            // A new run: the finished files of the last one go.
            self.items.clear();
            self.started = Some(Instant::now());
        }
        for job in jobs {
            self.next_id += 1;
            self.items.push(Item {
                id: self.next_id,
                connection: connection.clone(),
                job,
                state: JobState::Waiting,
                client: client.clone(),
                transfer: Arc::default(),
            });
        }
        self.open = true;
        self.shrinking = None;
        self.tick(cx);
        self.pump(cx);
    }

    /// Starts files until [`AT_ONCE`] move.
    fn pump(&mut self, cx: &mut Context<Self>) {
        let mut running = self
            .items
            .iter()
            .filter(|item| item.state == JobState::Running)
            .count();
        for item in &mut self.items {
            if running >= AT_ONCE {
                break;
            }
            if item.state != JobState::Waiting {
                continue;
            }
            running += 1;
            item.state = JobState::Running;
            let id = item.id;
            let (client, job) = (item.client.clone(), item.job.clone());
            let transfer = item.transfer.clone();
            let moving = krust_core::spawn(async move {
                match job.direction {
                    Direction::Upload => {
                        client
                            .upload(&job.bucket, &job.key, &job.path, &transfer)
                            .await
                    }
                    Direction::Download => {
                        client
                            .download(&job.bucket, &job.key, &job.path, &transfer)
                            .await
                    }
                }
            });
            cx.spawn(async move |this, cx| {
                let result = match moving.await {
                    Ok(result) => result,
                    Err(error) => Err(S3Error::Connection(format!(
                        "the transfer stopped: {error}"
                    ))),
                };
                this.update(cx, |this, cx| this.ended(id, result, cx)).ok();
            })
            .detach();
        }
        cx.notify();
    }

    fn ended(&mut self, id: u64, result: Result<(), S3Error>, cx: &mut Context<Self>) {
        let Some(index) = self.items.iter().position(|item| item.id == id) else {
            // Cancelled: its row is gone, and its place is free.
            self.pump(cx);
            self.rest(cx);
            return;
        };
        let item = &mut self.items[index];
        match result {
            Ok(()) => {
                item.state = JobState::Done;
                if item.job.direction == Direction::Upload {
                    cx.emit(ActivityEvent::Uploaded {
                        connection: item.connection.clone(),
                        bucket: item.job.bucket.clone(),
                        key: item.job.key.clone(),
                        size: item.job.size,
                    });
                }
            }
            Err(error) => item.state = JobState::Failed(error.to_string().into()),
        }
        self.pump(cx);
        self.rest(cx);
    }

    /// Shrinks the tray a while after the last file ends. A failed file
    /// keeps it open: it may need Retry.
    fn rest(&mut self, cx: &mut Context<Self>) {
        if self.active(None) > 0 {
            return;
        }
        self.ticking = None;
        if self
            .items
            .iter()
            .any(|item| matches!(item.state, JobState::Failed(_)))
        {
            return;
        }
        self.shrinking = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SHRINK_AFTER).await;
            this.update(cx, |this, cx| {
                this.open = false;
                cx.notify();
            })
            .ok();
        }));
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        if self.ticking.is_some() {
            return;
        }
        self.ticking = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        }));
    }

    /// Stops a file, or takes an ended one off the list.
    pub fn remove(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(index) = self.items.iter().position(|item| item.id == id) {
            self.items.remove(index).transfer.cancel();
        }
        self.rest(cx);
        cx.notify();
    }

    fn retry(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.active(None) == 0 {
            self.started = Some(Instant::now());
        }
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
            item.state = JobState::Waiting;
            item.transfer = Arc::default();
        }
        self.shrinking = None;
        self.tick(cx);
        self.pump(cx);
    }

    /// Stops every file of `connection`, or of all.
    pub fn cancel_all(&mut self, connection: Option<&ConnectionId>, cx: &mut Context<Self>) {
        self.items.retain(|item| {
            let stops = item.is_active() && connection.is_none_or(|id| &item.connection == id);
            if stops {
                item.transfer.cancel();
            }
            !stops
        });
        self.rest(cx);
        cx.notify();
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.items.retain(Item::is_active);
        self.open = !self.items.is_empty();
        cx.notify();
    }

    fn set_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.open = open;
        self.shrinking = None;
        cx.notify();
    }

    /// `4 of 12 files · 86.4 of 214.0 MB · 12.1 MB/s · 1 min left`.
    fn summary(&self) -> String {
        let done = self
            .items
            .iter()
            .filter(|item| item.state == JobState::Done)
            .count();
        let total = self.items.len();
        let moved: u64 = self.items.iter().map(moved).sum();
        let size: u64 = self.items.iter().map(|item| item.job.size).sum();
        let mut parts = vec![
            format!("{done} of {total} {}", files(total)),
            format!("{} of {}", byte_size(moved), byte_size(size)),
        ];
        if self.active(None) > 0
            && let Some(started) = self.started
        {
            let seconds = started.elapsed().as_secs_f64();
            if seconds >= 1. && moved > 0 {
                let speed = moved as f64 / seconds;
                parts.push(format!("{}/s", byte_size(speed as u64)));
                parts.push(time_left((size.saturating_sub(moved)) as f64 / speed));
            }
        }
        parts.join("  ·  ")
    }

    /// `12 uploaded`, for the chip.
    fn outcome(&self) -> String {
        let count = |direction, done: bool| {
            self.items
                .iter()
                .filter(|item| item.job.direction == direction)
                .filter(|item| (item.state == JobState::Done) == done)
                .filter(|item| !item.is_active())
                .count()
        };
        let mut parts = Vec::new();
        for (direction, word) in [
            (Direction::Upload, "uploaded"),
            (Direction::Download, "downloaded"),
        ] {
            match count(direction, true) {
                0 => {}
                n => parts.push(format!("{n} {word}")),
            }
        }
        match count(Direction::Upload, false) + count(Direction::Download, false) {
            0 => {}
            n => parts.push(format!("{n} failed")),
        }
        match self.active(None) {
            0 => {}
            n => parts.push(format!("{n} in progress")),
        }
        parts.join("  ·  ")
    }
}

fn moved(item: &Item) -> u64 {
    match item.state {
        JobState::Done => item.job.size,
        JobState::Running => item.transfer.done().min(item.job.size),
        JobState::Waiting | JobState::Failed(_) => 0,
    }
}

fn files(count: usize) -> &'static str {
    if count == 1 { "file" } else { "files" }
}

fn time_left(seconds: f64) -> String {
    match seconds.ceil() as u64 {
        s @ 0..60 => format!("{} s left", s.max(1)),
        s @ 60..3600 => format!("{} min left", s.div_ceil(60)),
        s => format!("{} h left", s.div_ceil(3600)),
    }
}

fn bar(progress: f32, palette: &Palette) -> Div {
    div()
        .w_full()
        .h(px(3.))
        .rounded_full()
        .bg(palette.border)
        .child(
            div()
                .h_full()
                .w(relative(progress))
                .rounded_full()
                .bg(palette.accent),
        )
}

impl Activity {
    fn render_item(&self, item: &Item, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let id = item.id;
        let name = SharedString::from(paths::name(&item.job.key).to_owned());
        let size = byte_size(item.job.size);
        let (status, color): (SharedString, Hsla) = match &item.state {
            JobState::Waiting => ("Waiting".into(), palette.muted),
            JobState::Running => (
                format!("{:.0}%", item.progress() * 100.).into(),
                palette.text,
            ),
            JobState::Done => ("Done".into(), palette.success),
            JobState::Failed(_) => ("Failed".into(), palette.danger),
        };
        let detail: SharedString = match &item.state {
            JobState::Running => format!("{} of {size}", byte_size(item.transfer.done())).into(),
            JobState::Failed(error) => error.clone(),
            JobState::Waiting | JobState::Done => size.into(),
        };
        let failed = matches!(item.state, JobState::Failed(_));
        h_flex()
            .id(("activity-item", id))
            .test_support()
            .aria_label(SharedString::from(format!("{name}: {status}")))
            .px_3()
            .py(px(6.))
            .gap_2()
            .items_center()
            .child(
                lucide(match item.job.direction {
                    Direction::Upload => "upload",
                    Direction::Download => "download",
                })
                .size(px(14.))
                .flex_none()
                .text_color(palette.muted),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Label::new(name).text_size(px(12.)).truncate()),
                            )
                            .child(Label::new(status).text_size(px(11.)).text_color(color)),
                    )
                    .child(Label::new(detail).text_size(px(11.)).text_color(if failed {
                        palette.danger
                    } else {
                        palette.muted
                    }))
                    .when(item.state == JobState::Running, |body| {
                        body.child(bar(item.progress(), palette))
                    }),
            )
            .when(failed, |row| {
                row.child(
                    Button::new(("activity-retry", id))
                        .ghost()
                        .xsmall()
                        .icon(lucide("refresh-cw"))
                        .tooltip("Retry")
                        .accessibility_label("Retry")
                        .on_click(cx.listener(move |this, _, _, cx| this.retry(id, cx))),
                )
            })
            .child(if item.state == JobState::Done {
                div()
                    .w(px(24.))
                    .flex()
                    .justify_center()
                    .child(
                        lucide("circle-check")
                            .size(px(14.))
                            .text_color(palette.success),
                    )
                    .into_any_element()
            } else {
                let tip = if failed { "Remove" } else { "Cancel" };
                Button::new(("activity-cancel", id))
                    .ghost()
                    .xsmall()
                    .icon(lucide("x"))
                    .tooltip(tip)
                    .accessibility_label(tip)
                    .on_click(cx.listener(move |this, _, _, cx| this.remove(id, cx)))
                    .into_any_element()
            })
            .into_any_element()
    }
}

impl Render for Activity {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        if self.items.is_empty() {
            return div().into_any_element();
        }
        let active = self.active(None);
        if !self.open {
            let outcome = SharedString::from(self.outcome());
            let failed = self
                .items
                .iter()
                .any(|item| matches!(item.state, JobState::Failed(_)));
            let (icon, color) = match (active, failed) {
                (1.., _) => ("loader", palette.accent),
                (0, true) => ("circle-alert", palette.danger),
                (0, false) => ("circle-check", palette.success),
            };
            return h_flex()
                .id("activity-chip")
                .test_support()
                .role(Role::Button)
                .aria_label(outcome.clone())
                .occlude()
                .h(px(32.))
                .pl_3()
                .pr_1()
                .gap_2()
                .rounded_full()
                .border_1()
                .border_color(palette.border)
                .bg(palette.elevated)
                .shadow_lg()
                .cursor_pointer()
                .child(lucide(icon).size(px(14.)).text_color(color))
                .child(Label::new(outcome).text_size(px(12.)))
                .when(active == 0, |chip| {
                    chip.child(
                        Button::new("activity-clear")
                            .ghost()
                            .xsmall()
                            .icon(lucide("x"))
                            .tooltip("Clear")
                            .accessibility_label("Clear")
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.clear(cx);
                            })),
                    )
                })
                .on_click(cx.listener(|this, _, _, cx| this.set_open(true, cx)))
                .into_any_element();
        }
        let summary = SharedString::from(self.summary());
        let size: u64 = self.items.iter().map(|item| item.job.size).sum();
        let progress = match size {
            0 => 0.,
            size => self.items.iter().map(moved).sum::<u64>() as f32 / size as f32,
        };
        // What moves comes first, then what needs the user, then the rest.
        let mut order: Vec<&Item> = self.items.iter().collect();
        order.sort_by_key(|item| match item.state {
            JobState::Running => 0,
            JobState::Failed(_) => 1,
            JobState::Waiting => 2,
            JobState::Done => 3,
        });
        const SHOWN: usize = 50;
        let hidden = order.len().saturating_sub(SHOWN);
        let rows: Vec<AnyElement> = order
            .into_iter()
            .take(SHOWN)
            .map(|item| self.render_item(item, &palette, cx))
            .collect();
        v_flex()
            .id("activity")
            .test_support()
            .aria_label(summary.clone())
            .occlude()
            .w(px(404.))
            .rounded(px(10.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.elevated)
            .shadow_lg()
            .child(
                v_flex()
                    .px_3()
                    .pt_2()
                    .pb_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Label::new("Activity")
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM),
                            )
                            .child(div().flex_1())
                            .child(
                                Button::new("activity-shrink")
                                    .ghost()
                                    .xsmall()
                                    .icon(lucide("chevron-down"))
                                    .tooltip("Collapse")
                                    .accessibility_label("Collapse")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.set_open(false, cx)),
                                    ),
                            ),
                    )
                    .child(
                        Label::new(summary)
                            .text_size(px(11.))
                            .text_color(palette.muted),
                    )
                    .child(bar(progress, &palette)),
            )
            .child(
                v_flex()
                    .id("activity-items")
                    .py_1()
                    .max_h(px(300.))
                    .overflow_y_scroll()
                    .children(rows)
                    .when(hidden > 0, |list| {
                        list.child(
                            div().px_3().py_1().child(
                                Label::new(format!("{hidden} more"))
                                    .text_size(px(11.))
                                    .text_color(palette.muted),
                            ),
                        )
                    }),
            )
            .child(
                h_flex()
                    .px_2()
                    .h(px(36.))
                    .justify_end()
                    .border_t_1()
                    .border_color(palette.border)
                    .child(if active > 0 {
                        Button::new("activity-cancel-all")
                            .ghost()
                            .xsmall()
                            .label("Cancel all")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_all(None, cx)))
                    } else {
                        Button::new("activity-clear")
                            .ghost()
                            .xsmall()
                            .label("Clear")
                            .on_click(cx.listener(|this, _, _, cx| this.clear(cx)))
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::time_left;

    #[test]
    fn the_time_left_rounds_up() {
        assert_eq!(time_left(0.2), "1 s left");
        assert_eq!(time_left(59.), "59 s left");
        assert_eq!(time_left(61.), "2 min left");
        assert_eq!(time_left(3601.), "2 h left");
    }
}
