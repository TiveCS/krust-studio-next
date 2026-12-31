use std::sync::Arc;

use gpui_kit::component::{
    Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    label::Label,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::redis::{RedisDriver, RedisKey};

use crate::theme::{Palette, lucide};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NewKeyKind {
    String,
    Hash,
    List,
    Set,
    ZSet,
    Stream,
}

impl NewKeyKind {
    const ALL: [Self; 6] = [
        Self::String,
        Self::Hash,
        Self::List,
        Self::Set,
        Self::ZSet,
        Self::Stream,
    ];

    const fn id(self) -> &'static str {
        match self {
            Self::String => "redis-new-type-string",
            Self::Hash => "redis-new-type-hash",
            Self::List => "redis-new-type-list",
            Self::Set => "redis-new-type-set",
            Self::ZSet => "redis-new-type-zset",
            Self::Stream => "redis-new-type-stream",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::String => "String",
            Self::Hash => "Hash",
            Self::List => "List",
            Self::Set => "Set",
            Self::ZSet => "Sorted set",
            Self::Stream => "Stream",
        }
    }

    const fn needs_field(self) -> bool {
        matches!(self, Self::Hash | Self::Stream)
    }

    const fn needs_score(self) -> bool {
        matches!(self, Self::ZSet)
    }

    const fn value_label(self) -> &'static str {
        match self {
            Self::String | Self::Hash | Self::Stream => "Value",
            Self::List => "First item",
            Self::Set | Self::ZSet => "First member",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NewKeyEvent {
    Created { database: u16, key: RedisKey },
}

pub struct NewKeyDialog {
    driver: Arc<RedisDriver>,
    /// The key goes here, or nowhere once another window switched.
    database: u16,
    kind: NewKeyKind,
    key_input: Entity<InputState>,
    field_input: Entity<InputState>,
    value_input: Entity<InputState>,
    score_input: Entity<InputState>,
    ttl_input: Entity<InputState>,
    saving: bool,
    error: Option<SharedString>,
}

impl EventEmitter<NewKeyEvent> for NewKeyDialog {}

pub fn open_new_key_dialog(
    driver: Arc<RedisDriver>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<NewKeyDialog> {
    let dialog = cx.new(|cx| NewKeyDialog::new(driver, window, cx));
    let content = dialog.clone();
    let first_build = std::cell::Cell::new(true);
    window.open_dialog(cx, move |surface, window, cx| {
        if first_build.replace(false) {
            let input = content.read(cx).key_input.clone();
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        surface
            .w(px(540.))
            .p_0()
            .close_button(false)
            .child(content.clone())
    });
    dialog
}

impl NewKeyDialog {
    fn new(driver: Arc<RedisDriver>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let key_input = cx.new(|cx| InputState::new(window, cx).placeholder("session:123"));
        let field_input = cx.new(|cx| InputState::new(window, cx).placeholder("field"));
        let value_input = cx.new(|cx| InputState::new(window, cx).placeholder("value"));
        let score_input = cx.new(|cx| InputState::new(window, cx).default_value("0"));
        let ttl_input = cx.new(|cx| InputState::new(window, cx).placeholder("No expiry"));
        Self {
            database: driver.current_db(),
            driver,
            kind: NewKeyKind::String,
            key_input,
            field_input,
            value_input,
            score_input,
            ttl_input,
            saving: false,
            error: None,
        }
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let key_text = self.key_input.read(cx).value().trim().to_owned();
        if key_text.is_empty() {
            self.error = Some("Key name is required".into());
            cx.notify();
            return;
        }
        let key = RedisKey::from(key_text);
        let field = self.field_input.read(cx).value().to_string();
        if self.kind.needs_field() && field.trim().is_empty() {
            self.error = Some("Field name is required".into());
            cx.notify();
            return;
        }
        let value = self.value_input.read(cx).value().to_string();
        if matches!(self.kind, NewKeyKind::Set | NewKeyKind::ZSet) && value.is_empty() {
            self.error = Some("Member cannot be empty".into());
            cx.notify();
            return;
        }
        let score = if self.kind.needs_score() {
            match self.score_input.read(cx).value().trim().parse::<f64>() {
                Ok(score) if !score.is_nan() => score,
                _ => {
                    self.error = Some("Score must be a valid number".into());
                    cx.notify();
                    return;
                }
            }
        } else {
            0.0
        };
        let ttl_raw = self.ttl_input.read(cx).value().trim().to_owned();
        let ttl = if ttl_raw.is_empty() {
            None
        } else {
            match ttl_raw.parse::<u64>() {
                Ok(secs) if secs > 0 => Some(secs),
                _ => {
                    self.error = Some("Expiry must be a positive number of seconds".into());
                    cx.notify();
                    return;
                }
            }
        };

        self.saving = true;
        self.error = None;
        cx.notify();

        let driver = self.driver.clone();
        let kind = self.kind;
        let database = self.database;
        let key_out = key.clone();
        let writing = krust_core::spawn(async move {
            let db = driver.on_db(database);
            match kind {
                NewKeyKind::String => db.set_string(&key, &value, false).await?,
                NewKeyKind::Hash => db.hash_set(&key, &field, &value).await?,
                NewKeyKind::List => db.list_push(&key, &value, false).await?,
                NewKeyKind::Set => db.set_add(&key, &value).await?,
                NewKeyKind::ZSet => db.zset_add(&key, &value, score).await?,
                NewKeyKind::Stream => {
                    db.stream_add(&key, "*", &[(field, value)]).await?;
                }
            }
            if let Some(secs) = ttl {
                db.set_ttl(&key, Some(secs)).await?;
            }
            Ok::<(), krust_core::redis::RedisError>(())
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = writing.await;
            this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match result {
                    Ok(Ok(())) => {
                        window.close_dialog(cx);
                        cx.emit(NewKeyEvent::Created {
                            database,
                            key: key_out,
                        });
                    }
                    Ok(Err(error)) => {
                        this.error = Some(error.to_string().into());
                    }
                    Err(error) => {
                        this.error = Some(format!("create task stopped: {error}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for NewKeyDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let db = self.database;

        v_flex()
            .id("redis-new-key-dialog")
            .test_support()
            .w_full()
            .text_color(palette.text)
            .text_size(px(13.))
            .child(
                h_flex()
                    .px_5()
                    .h(px(48.))
                    .gap_2()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        Label::new(format!("Add new key · DB {db}"))
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("redis-new-key-close")
                            .ghost()
                            .xsmall()
                            .icon(lucide("x"))
                            .tooltip("Close")
                            .accessibility_label("Close")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
            .child(
                v_flex()
                    .px_5()
                    .py_4()
                    .gap_3()
                    .min_w_0()
                    .child(field_row(
                        "Key name",
                        Input::new(&self.key_input).id("redis-new-key-name").small(),
                        &palette,
                    ))
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                Label::new("Type")
                                    .text_size(px(12.))
                                    .text_color(palette.muted),
                            )
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .p(px(2.))
                                    .gap(px(2.))
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(palette.border)
                                    .children(NewKeyKind::ALL.into_iter().map(|kind| {
                                        let selected = self.kind == kind;
                                        div()
                                            .id(kind.id())
                                            .test_support()
                                            .role(Role::RadioButton)
                                            .aria_label(kind.label())
                                            .aria_selected(selected)
                                            .px_2()
                                            .py(px(4.))
                                            .rounded(px(4.))
                                            .cursor_pointer()
                                            .when(selected, |el| el.bg(palette.elevated))
                                            .hover(|el| el.bg(palette.hover))
                                            .child(
                                                Label::new(kind.label())
                                                    .text_size(px(12.))
                                                    .text_color(if selected {
                                                        palette.text
                                                    } else {
                                                        palette.muted
                                                    }),
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.kind = kind;
                                                this.error = None;
                                                cx.notify();
                                            }))
                                    })),
                            ),
                    )
                    .when(self.kind.needs_field(), |body| {
                        body.child(field_row(
                            "Field",
                            Input::new(&self.field_input)
                                .id("redis-new-key-field")
                                .small(),
                            &palette,
                        ))
                    })
                    .child(field_row(
                        self.kind.value_label(),
                        Input::new(&self.value_input)
                            .id("redis-new-key-value")
                            .small(),
                        &palette,
                    ))
                    .when(self.kind.needs_score(), |body| {
                        body.child(field_row(
                            "Score",
                            Input::new(&self.score_input)
                                .id("redis-new-key-score")
                                .small(),
                            &palette,
                        ))
                    })
                    .child(field_row(
                        "Expiry in seconds (optional)",
                        Input::new(&self.ttl_input).id("redis-new-key-ttl").small(),
                        &palette,
                    ))
                    .when_some(self.error.clone(), |body, error| {
                        body.child(
                            h_flex()
                                .id("redis-new-key-error")
                                .test_support()
                                .aria_label(error.clone())
                                .gap_2()
                                .p_2()
                                .rounded(px(6.))
                                .bg(palette.danger.opacity(0.09))
                                .border_1()
                                .border_color(palette.danger.opacity(0.4))
                                .child(
                                    lucide("circle-alert")
                                        .size(px(14.))
                                        .text_color(palette.danger),
                                )
                                .child(
                                    Label::new(error)
                                        .text_size(px(12.))
                                        .text_color(palette.danger),
                                ),
                        )
                    }),
            )
            .child(
                h_flex()
                    .px_5()
                    .h(px(56.))
                    .gap_2()
                    .justify_end()
                    .border_t_1()
                    .border_color(palette.border)
                    .child(
                        Button::new("redis-new-key-cancel")
                            .label("Cancel")
                            .small()
                            .ghost()
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("redis-new-key-create")
                            .label(if self.saving {
                                "Creating…"
                            } else {
                                "Create key"
                            })
                            .small()
                            .primary()
                            .disabled(self.saving)
                            .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
                    ),
            )
    }
}

fn field_row(label: &'static str, input: impl IntoElement, palette: &Palette) -> Div {
    v_flex()
        .min_w_0()
        .gap_1()
        .child(
            Label::new(label)
                .id(label)
                .text_size(px(12.))
                .text_color(palette.muted),
        )
        .child(div().min_w_0().child(input))
}
