//! The S3 dialogs: New bucket and New folder, delete, and what to do with a
//! name that is taken.

use std::{collections::BTreeSet, rc::Rc, sync::Arc};

use gpui_kit::component::{
    Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    dialog::DialogId,
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::s3::{S3Client, S3Error, Upload, paths};

use super::{byte_size, objects};
use crate::theme::Palette;

/// The title, body and buttons of a small dialog.
fn frame(
    id: &'static str,
    title: SharedString,
    body: AnyElement,
    buttons: Vec<AnyElement>,
    palette: &Palette,
) -> impl IntoElement + use<> {
    v_flex()
        .id(id)
        .test_support()
        .aria_label(title.clone())
        .w_full()
        .text_size(px(13.))
        .child(
            v_flex()
                .px_5()
                .pt_5()
                .pb_4()
                .gap_2()
                .child(
                    Label::new(title)
                        .text_size(px(14.))
                        .font_weight(FontWeight::MEDIUM),
                )
                .child(body),
        )
        .child(
            h_flex()
                .px_5()
                .h(px(56.))
                .gap_2()
                .justify_end()
                .border_t_1()
                .border_color(palette.border)
                .children(buttons),
        )
}

fn problem(id: &'static str, error: SharedString, palette: &Palette) -> impl IntoElement + use<> {
    div().id(id).test_support().aria_label(error.clone()).child(
        Label::new(error)
            .text_size(px(12.))
            .text_color(palette.danger),
    )
}

/// What a [`NameDialog`] makes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Making {
    Bucket,
    /// A folder inside `prefix` of a bucket.
    Folder {
        bucket: String,
        prefix: String,
    },
}

/// Closes dialog `id` in the window it was opened in, if that is still there.
fn close(id: Option<DialogId>, cx: &mut AsyncWindowContext) {
    if let Some(id) = id {
        cx.update(|window, cx| window.close_dialog_by_id(id, cx))
            .ok();
    }
}

type OnMade = Rc<dyn Fn(String, &mut App)>;

/// Asks for the name of a new bucket or folder and makes it.
pub struct NameDialog {
    client: Arc<S3Client>,
    making: Making,
    name: Entity<InputState>,
    running: bool,
    error: Option<SharedString>,
    on_made: OnMade,
    id: Option<DialogId>,
    _events: Subscription,
}

impl NameDialog {
    /// Opens the dialog. `on_made` gets the bucket's name, or the folder's
    /// whole prefix.
    pub fn open(
        client: Arc<S3Client>,
        making: Making,
        window: &mut Window,
        cx: &mut App,
        on_made: impl Fn(String, &mut App) + 'static,
    ) {
        let dialog = cx.new(|cx| {
            let name = cx.new(|cx| {
                InputState::new(window, cx).placeholder(match making {
                    Making::Bucket => "my-bucket",
                    Making::Folder { .. } => "Folder name",
                })
            });
            let events = cx.subscribe(&name, |this: &mut Self, _, event, cx| {
                if matches!(event, InputEvent::Change) && this.error.take().is_some() {
                    cx.notify();
                }
            });
            Self {
                client,
                making,
                name,
                running: false,
                error: None,
                on_made: Rc::new(on_made),
                id: None,
                _events: events,
            }
        });
        let first_build = std::cell::Cell::new(true);
        let opened = dialog.clone();
        let id = window.open_dialog(cx, move |surface, window, cx| {
            if first_build.replace(false) {
                let name = dialog.read(cx).name.clone();
                name.update(cx, |name, cx| name.focus(window, cx));
            }
            let enter = dialog.clone();
            surface
                .w(px(400.))
                .p_0()
                .close_button(false)
                // Enter. The dialog closes itself once the store answers.
                .on_ok(move |_, window, cx| {
                    enter.update(cx, |this, cx| this.create(window, cx));
                    false
                })
                .child(dialog.clone())
        });
        opened.update(cx, |this, _| this.id = Some(id));
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let typed = self.name.read(cx).value().trim().to_owned();
        let name = typed.trim_matches('/').to_owned();
        if name.is_empty() {
            self.error = Some("Enter a name".into());
            cx.notify();
            return;
        }
        let client = self.client.clone();
        let made = match &self.making {
            Making::Bucket => name.clone(),
            Making::Folder { prefix, .. } => format!("{prefix}{name}/"),
        };
        let making = {
            let (making, made) = (self.making.clone(), made.clone());
            krust_core::spawn(async move {
                match making {
                    Making::Bucket => client.create_bucket(&made).await,
                    Making::Folder { bucket, .. } => client.create_folder(&bucket, &made).await,
                }
            })
        };
        self.running = true;
        // Held until the answer, also when Escape closes the dialog first.
        let this = cx.entity();
        cx.spawn_in(window, async move |_, cx| {
            let result = making.await;
            // The folder is there, whether or not this window still is.
            let id = this.update(cx, |this, cx| {
                this.running = false;
                cx.notify();
                match result {
                    Ok(Ok(())) => {
                        (this.on_made.clone())(made, cx);
                        return this.id;
                    }
                    Ok(Err(error)) => this.error = Some(error.to_string().into()),
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                None
            });
            close(id, cx);
        })
        .detach();
        cx.notify();
    }
}

impl Render for NameDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let title = match self.making {
            Making::Bucket => "New bucket",
            Making::Folder { .. } => "New folder",
        };
        frame(
            "s3-name-dialog",
            title.into(),
            v_flex()
                .gap_2()
                .child(Input::new(&self.name).id("s3-name").small())
                .when_some(self.error.clone(), |body, error| {
                    body.child(problem("s3-name-error", error, &palette))
                })
                .into_any_element(),
            vec![
                Button::new("s3-name-cancel")
                    .label("Cancel")
                    .small()
                    .ghost()
                    .on_click(|_, window, cx| window.close_dialog(cx))
                    .into_any_element(),
                Button::new("s3-name-create")
                    .label("Create")
                    .small()
                    .primary()
                    .loading(self.running)
                    .on_click(cx.listener(|this, _, window, cx| this.create(window, cx)))
                    .into_any_element(),
            ],
            &palette,
        )
    }
}

enum DeleteState {
    /// Reading what the folders hold.
    Counting,
    Ready,
    Deleting,
    Failed(SharedString),
}

type OnDeleted = Rc<dyn Fn(&mut App)>;

/// Asks before objects go, and deletes them.
pub struct DeleteDialog {
    client: Arc<S3Client>,
    bucket: String,
    /// The connection's name, on a Production connection: Delete then waits
    /// for a tick.
    production: Option<SharedString>,
    ticked: bool,
    /// The bucket keeps old versions.
    versioned: bool,
    /// What the user picked: keys and folder prefixes.
    picks: Vec<String>,
    /// Every key that goes, once the folders are read.
    keys: Vec<String>,
    size: u64,
    state: DeleteState,
    on_deleted: OnDeleted,
    id: Option<DialogId>,
}

impl DeleteDialog {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        client: Arc<S3Client>,
        bucket: String,
        picks: Vec<String>,
        production: Option<SharedString>,
        versioned: bool,
        window: &mut Window,
        cx: &mut App,
        on_deleted: impl Fn(&mut App) + 'static,
    ) {
        let dialog = cx.new(|cx| {
            let mut dialog = Self {
                client,
                bucket,
                production,
                ticked: false,
                versioned,
                picks,
                keys: Vec::new(),
                size: 0,
                state: DeleteState::Counting,
                on_deleted: Rc::new(on_deleted),
                id: None,
            };
            dialog.count(cx);
            dialog
        });
        let opened = dialog.clone();
        let id = window.open_dialog(cx, move |surface, _, _| {
            let enter = dialog.clone();
            surface
                .w(px(520.))
                .p_0()
                .close_button(false)
                .on_ok(move |_, window, cx| {
                    enter.update(cx, |this, cx| this.delete(window, cx));
                    false
                })
                .child(dialog.clone())
        });
        opened.update(cx, |this, _| this.id = Some(id));
    }

    fn count(&mut self, cx: &mut Context<Self>) {
        let (client, bucket) = (self.client.clone(), self.bucket.clone());
        let picks = self.picks.clone();
        let counting = krust_core::spawn(async move {
            let mut keys = BTreeSet::new();
            let mut size = 0;
            for pick in picks {
                if pick.ends_with('/') {
                    for object in client.list_all(&bucket, &pick).await? {
                        size += object.size;
                        keys.insert(object.key);
                    }
                } else {
                    keys.insert(pick);
                }
            }
            Ok::<_, S3Error>((keys, size))
        });
        cx.spawn(async move |this, cx| {
            let result = counting.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(Ok((keys, size))) => {
                        this.keys = keys.into_iter().collect();
                        this.size = size;
                        this.state = DeleteState::Ready;
                    }
                    Ok(Err(error)) => this.state = DeleteState::Failed(error.to_string().into()),
                    Err(error) => this.state = DeleteState::Failed(error.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn can_delete(&self) -> bool {
        !self.keys.is_empty()
            && (self.production.is_none() || self.ticked)
            && matches!(self.state, DeleteState::Ready | DeleteState::Failed(_))
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_delete() {
            return;
        }
        let (client, bucket) = (self.client.clone(), self.bucket.clone());
        let keys = self.keys.clone();
        let deleting = krust_core::spawn(async move { client.delete(&bucket, &keys).await });
        self.state = DeleteState::Deleting;
        // Held until the answer, also when Escape closes the dialog first.
        let this = cx.entity();
        cx.spawn_in(window, async move |_, cx| {
            let result = deleting.await;
            let id = this.update(cx, |this, cx| {
                // Also after a failure: some objects may be gone.
                (this.on_deleted.clone())(cx);
                cx.notify();
                match result {
                    Ok(Ok(())) => return this.id,
                    Ok(Err(error)) => this.state = DeleteState::Failed(error.to_string().into()),
                    Err(error) => this.state = DeleteState::Failed(error.to_string().into()),
                }
                None
            });
            close(id, cx);
        })
        .detach();
        cx.notify();
    }
}

impl Render for DeleteDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let folders = self.picks.iter().any(|pick| pick.ends_with('/'));
        let count = self.keys.len();
        let title: SharedString = match (&self.state, &self.picks[..]) {
            (DeleteState::Counting, _) => "Delete…".into(),
            (_, [one]) if folders => {
                format!("Delete {} and {} in it?", paths::name(one), objects(count)).into()
            }
            (_, [one]) => format!("Delete {}?", paths::name(one)).into(),
            _ => format!("Delete {}?", objects(count)).into(),
        };
        let detail: SharedString = match &self.state {
            DeleteState::Counting => "Counting objects…".into(),
            _ if self.versioned => {
                "Versioning is on: this adds delete markers, and old versions stay.".into()
            }
            _ if self.size > 0 => format!("{} in {}.", byte_size(self.size), self.bucket).into(),
            _ => format!("In {}.", self.bucket).into(),
        };
        let can_delete = self.can_delete();
        let mono = gpui_kit::component::ActiveTheme::theme(&**cx)
            .mono_font_family
            .clone();
        const SHOWN: usize = 100;
        let more = self.picks.len().saturating_sub(SHOWN);
        frame(
            "s3-delete-dialog",
            title,
            v_flex()
                .gap_3()
                .child(Label::new(detail).text_color(palette.muted))
                .when(self.picks.len() > 1, |body| {
                    body.child(
                        v_flex()
                            .id("s3-delete-picks")
                            .max_h(px(200.))
                            .overflow_y_scroll()
                            .p_2()
                            .gap(px(2.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(palette.border)
                            .bg(palette.background)
                            .font_family(mono)
                            .children(self.picks.iter().take(SHOWN).map(|pick| {
                                Label::new(pick.clone())
                                    .id(SharedString::from(pick.clone()))
                                    .text_size(px(12.))
                                    .truncate()
                            }))
                            .when(more > 0, |list| {
                                list.child(
                                    Label::new(format!("{more} more"))
                                        .text_size(px(12.))
                                        .text_color(palette.muted),
                                )
                            }),
                    )
                })
                .when_some(
                    self.production
                        .clone()
                        .filter(|_| !matches!(self.state, DeleteState::Counting)),
                    |body, name| {
                        body.child(
                            Checkbox::new("s3-delete-tick")
                                .checked(self.ticked)
                                .label(format!("Yes, delete {} on {name}", objects(count)))
                                .on_click(cx.listener(|this, ticked: &bool, _, cx| {
                                    this.ticked = *ticked;
                                    cx.notify();
                                })),
                        )
                    },
                )
                .when_some(
                    match &self.state {
                        DeleteState::Failed(error) => Some(error.clone()),
                        _ => None,
                    },
                    |body, error| body.child(problem("s3-delete-error", error, &palette)),
                )
                .into_any_element(),
            vec![
                Button::new("s3-delete-cancel")
                    .label("Cancel")
                    .small()
                    .ghost()
                    .on_click(|_, window, cx| window.close_dialog(cx))
                    .into_any_element(),
                Button::new("s3-delete-confirm")
                    .label("Delete")
                    .small()
                    .danger()
                    .disabled(!can_delete)
                    .loading(matches!(self.state, DeleteState::Deleting))
                    .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx)))
                    .into_any_element(),
            ],
            &palette,
        )
    }
}

/// What to do with an upload whose key is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Replace,
    KeepBoth,
    Skip,
}

type OnChosen = Rc<dyn Fn(Vec<(Upload, Choice)>, &mut Window, &mut App)>;

/// Asks Replace, Keep both or Skip for each upload whose key is taken.
pub struct TakenDialog {
    taken: Vec<Upload>,
    chosen: Vec<(Upload, Choice)>,
    all: bool,
    on_chosen: OnChosen,
}

impl TakenDialog {
    /// Opens the dialog for `taken`, which is not empty. Cancel uploads
    /// nothing.
    pub fn open(
        mut taken: Vec<Upload>,
        window: &mut Window,
        cx: &mut App,
        on_chosen: impl Fn(Vec<(Upload, Choice)>, &mut Window, &mut App) + 'static,
    ) {
        // `pop` takes the next one.
        taken.reverse();
        let dialog = cx.new(|_| Self {
            taken,
            chosen: Vec::new(),
            all: false,
            on_chosen: Rc::new(on_chosen),
        });
        window.open_dialog(cx, move |surface, _, _| {
            surface
                .w(px(460.))
                .p_0()
                .close_button(false)
                // Enter picks nothing: Replace must be a choice.
                .on_ok(|_, _, _| false)
                .child(dialog.clone())
        });
    }

    fn choose(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        while let Some(upload) = self.taken.pop() {
            self.chosen.push((upload, choice));
            if !self.all {
                break;
            }
        }
        if self.taken.is_empty() {
            window.close_dialog(cx);
            (self.on_chosen.clone())(std::mem::take(&mut self.chosen), window, cx);
        }
        cx.notify();
    }
}

impl Render for TakenDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let key = self
            .taken
            .last()
            .map(|upload| upload.key.clone())
            .unwrap_or_default();
        let left = self.taken.len();
        let button = |id: &'static str, label: &'static str, choice: Choice| {
            Button::new(id)
                .label(label)
                .small()
                .on_click(cx.listener(move |this, _, window, cx| this.choose(choice, window, cx)))
        };
        frame(
            "s3-taken-dialog",
            format!("{} already exists", paths::name(&key)).into(),
            v_flex()
                .gap_3()
                .child(Label::new(key).text_color(palette.muted))
                .when(left > 1, |body| {
                    body.child(
                        Checkbox::new("s3-taken-all")
                            .checked(self.all)
                            .label(format!("Apply to all {left}"))
                            .on_click(cx.listener(|this, all: &bool, _, cx| {
                                this.all = *all;
                                cx.notify();
                            })),
                    )
                })
                .into_any_element(),
            vec![
                Button::new("s3-taken-cancel")
                    .label("Cancel")
                    .small()
                    .ghost()
                    .on_click(|_, window, cx| window.close_dialog(cx))
                    .into_any_element(),
                div().flex_1().into_any_element(),
                button("s3-taken-skip", "Skip", Choice::Skip).into_any_element(),
                button("s3-taken-keep", "Keep both", Choice::KeepBoth).into_any_element(),
                button("s3-taken-replace", "Replace", Choice::Replace)
                    .primary()
                    .into_any_element(),
            ],
            &palette,
        )
    }
}
