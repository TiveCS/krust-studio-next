use std::{future::Future, sync::Arc};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    label::Label,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::redis::{
    KeyDetails, KeyType, RedisBytes, RedisDriver, RedisError, RedisKey, RedisValue, StreamEntry,
    Ttl,
};

use super::{key_type_color, quiet_danger_variant};
use crate::{
    shell::{opened_dialog::OpenedDialog, production_tag, tree::Load},
    table_browser::{Owner, one_line},
    theme::{Palette, lucide},
    value_editor::{Access, OpenValue, ValueEditor, ValueEditorEvent, needs_value_editor},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RedisKeyEvent {
    Deleted { database: u16, key: RedisKey },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProdDeleteEvent {
    Deleted,
}

/// Reviews a key delete before it runs. On a Production connection, Apply
/// stays off until the user ticks the confirmation.
pub(crate) struct ProdDeleteDialog {
    driver: Arc<RedisDriver>,
    database: u16,
    key: RedisKey,
    connection: SharedString,
    production: bool,
    confirmed: bool,
    applying: bool,
    error: Option<SharedString>,
    dialog: Option<OpenedDialog>,
}

impl EventEmitter<ProdDeleteEvent> for ProdDeleteDialog {}

impl ProdDeleteDialog {
    pub(crate) fn open(
        driver: Arc<RedisDriver>,
        database: u16,
        key: RedisKey,
        connection: SharedString,
        production: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let dialog = cx.new(|_| Self {
            driver,
            database,
            key,
            connection,
            production,
            confirmed: !production,
            applying: false,
            error: None,
            dialog: None,
        });
        let content = dialog.clone();
        let id = window.open_dialog(cx, move |surface, _, _| {
            surface
                .w(px(560.))
                .p_0()
                .close_button(false)
                .child(content.clone())
        });
        let opened = OpenedDialog::new(id, window);
        dialog.update(cx, |this, _| this.dialog = Some(opened));
        dialog
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.confirmed || self.applying {
            return;
        }
        self.applying = true;
        self.error = None;
        cx.notify();

        let driver = self.driver.clone();
        let database = self.database;
        let key = self.key.clone();
        let deleting =
            krust_core::spawn(async move { driver.on_db(database).delete_key(&key).await });

        cx.spawn_in(window, async move |this, cx| {
            let result = deleting.await;
            this.update_in(cx, |this, window, cx| {
                this.applying = false;
                match result {
                    Ok(Ok(_)) => {
                        if let Some(dialog) = this.dialog.take() {
                            dialog.close(window, cx);
                        }
                        cx.emit(ProdDeleteEvent::Deleted);
                    }
                    Ok(Err(error)) => {
                        this.error = Some(error.to_string().into());
                    }
                    Err(error) => {
                        this.error = Some(format!("delete task stopped: {error}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for ProdDeleteDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let mono = cx.theme().mono_font_family.clone();
        let this = cx.entity().downgrade();
        let preview = format!("DEL {}", self.key);

        v_flex()
            .id("redis-prod-delete-dialog")
            .test_support()
            .w_full()
            .text_color(palette.text)
            .text_size(px(13.))
            .child(
                h_flex()
                    .px_5()
                    .h(px(56.))
                    .gap_3()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                Label::new("Review & apply")
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        Label::new(format!(
                                            "DB {}  ·  {}",
                                            self.database, self.connection
                                        ))
                                        .text_size(px(12.))
                                        .text_color(palette.muted),
                                    )
                                    .when(self.production, |row| {
                                        row.child(production_tag(&palette))
                                    }),
                            ),
                    )
                    .child(
                        Button::new("redis-prod-delete-close")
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
                    .child(
                        v_flex()
                            .gap_2()
                            .p_3()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(palette.border)
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_none()
                                            .px(px(6.))
                                            .py(px(1.))
                                            .rounded(px(3.))
                                            .bg(palette.danger.opacity(0.14))
                                            .child(
                                                Label::new("Delete")
                                                    .text_size(px(11.))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(palette.danger),
                                            ),
                                    )
                                    .child(
                                        div().flex_1().min_w_0().font_family(mono.clone()).child(
                                            Label::new(self.key.to_string())
                                                .text_size(px(12.))
                                                .text_color(palette.text)
                                                .truncate(),
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .p_2()
                                    .rounded(px(4.))
                                    .bg(palette.background)
                                    .border_1()
                                    .border_color(palette.border)
                                    .font_family(mono)
                                    .child(
                                        Label::new(preview)
                                            .text_size(px(12.))
                                            .text_color(palette.muted),
                                    ),
                            ),
                    )
                    .when(self.production, |body| body.child(
                        v_flex()
                            .gap_1()
                            .p_3()
                            .rounded(px(6.))
                            .bg(palette.danger.opacity(0.09))
                            .border_1()
                            .border_color(palette.danger.opacity(0.4))
                            .child(
                                Checkbox::new("redis-prod-delete-check")
                                    .checked(self.confirmed)
                                    .disabled(self.applying)
                                    .label(format!(
                                        "Yes, delete key {} on {}",
                                        self.key, self.connection
                                    ))
                                    .on_click(move |checked, _, cx| {
                                        let checked = *checked;
                                        this.update(cx, |this, cx| {
                                            this.confirmed = checked;
                                            cx.notify();
                                        })
                                        .ok();
                                    }),
                            )
                            .child(
                                div().pl_6().child(
                                    Label::new(
                                        "This is a Production connection. Apply stays off until you tick this.",
                                    )
                                    .text_size(px(12.))
                                    .text_color(palette.muted),
                                ),
                            ),
                    ))
                    .when_some(self.error.clone(), |body, error| {
                        body.child(
                            h_flex()
                                .id("redis-prod-delete-error")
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
                        Button::new("redis-prod-delete-cancel")
                            .label("Cancel")
                            .small()
                            .ghost()
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("redis-prod-delete-apply")
                            .label(if self.applying { "Applying…" } else { "Apply" })
                            .small()
                            .primary()
                            .disabled(!self.confirmed || self.applying)
                            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                    ),
            )
    }
}

/// One text inside a key, to open in the value editor.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    String,
    HashField(RedisBytes),
    ListItem(usize),
    SetMember(RedisBytes),
    ZSetMember(RedisBytes),
    StreamField { entry: String, index: usize },
}

pub struct RedisKeyView {
    driver: Arc<RedisDriver>,
    owner: Owner,
    database: u16,
    key: RedisKey,
    details: Load<Option<KeyDetails>>,
    busy: bool,
    status: Option<SharedString>,
    error: Option<SharedString>,
    confirm_delete: bool,
    prod_delete_dialog: Option<(Entity<ProdDeleteDialog>, Subscription)>,
    ttl_input: Entity<InputState>,
    string_input: Entity<TextareaState>,
    hash_new_field: Entity<InputState>,
    hash_new_value: Entity<InputState>,
    editing_hash: Option<(RedisBytes, Entity<InputState>)>,
    list_new_value: Entity<InputState>,
    editing_list: Option<(usize, Entity<InputState>)>,
    set_new_member: Entity<InputState>,
    zset_new_member: Entity<InputState>,
    zset_new_score: Entity<InputState>,
    editing_zset: Option<(RedisBytes, Entity<InputState>)>,
    stream_new_field: Entity<InputState>,
    stream_new_value: Entity<InputState>,
    /// The last value editor; held so its events outlive the close.
    value_editor: Option<(Entity<ValueEditor>, Subscription)>,
    /// The value editor that waits for the running save.
    saving: Option<Entity<ValueEditor>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RedisKeyEvent> for RedisKeyView {}

const INLINE_VALUE_FONT_SIZE: Pixels = px(12.);

/// Builds an in-place Redis value or score input matching the 12 px mono
/// display labels while keeping `.small()`'s compact height and border.
pub(crate) fn inline_value_input(
    input: &Entity<InputState>,
    id: &'static str,
    aria_label: String,
    mono: SharedString,
) -> Input {
    Input::new(input)
        .id(id)
        .aria_label(aria_label)
        .small()
        .font_family(mono)
        .text_size(INLINE_VALUE_FONT_SIZE)
}

impl RedisKeyView {
    /// Reads the dialog that runs callbacks in the window of the tab, for
    /// [`TabBody::claim`](crate::shell::tabs::TabBody::claim).
    pub fn claim(&self, cx: &App) {
        if let Some((dialog, _)) = &self.prod_delete_dialog {
            dialog.read(cx);
        }
    }

    pub fn active_inline_input(&self) -> Option<Entity<InputState>> {
        self.editing_hash
            .as_ref()
            .map(|(_, input)| input.clone())
            .or_else(|| self.editing_list.as_ref().map(|(_, input)| input.clone()))
            .or_else(|| self.editing_zset.as_ref().map(|(_, input)| input.clone()))
    }

    pub fn new(
        driver: Arc<RedisDriver>,
        owner: Owner,
        database: u16,
        key: RedisKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let ttl_input = cx.new(|cx| InputState::new(window, cx).placeholder("Seconds"));
        let string_input = cx.new(|cx| TextareaState::new(window, cx).placeholder("Empty string"));
        let hash_new_field = cx.new(|cx| InputState::new(window, cx).placeholder("Field"));
        let hash_new_value = cx.new(|cx| InputState::new(window, cx).placeholder("Value"));
        let list_new_value = cx.new(|cx| InputState::new(window, cx).placeholder("Item value"));
        let set_new_member = cx.new(|cx| InputState::new(window, cx).placeholder("Member"));
        let zset_new_member = cx.new(|cx| InputState::new(window, cx).placeholder("Member"));
        let zset_new_score = cx.new(|cx| InputState::new(window, cx).placeholder("Score"));
        let stream_new_field = cx.new(|cx| InputState::new(window, cx).placeholder("Field"));
        let stream_new_value = cx.new(|cx| InputState::new(window, cx).placeholder("Value"));

        let subscriptions = vec![
            cx.subscribe_in(&ttl_input, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.save_ttl(window, cx);
                }
            }),
            cx.subscribe_in(&set_new_member, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.add_set_member(window, cx);
                }
            }),
        ];

        let mut view = Self {
            driver,
            owner,
            database,
            key,
            details: Load::Loading,
            busy: false,
            status: None,
            error: None,
            confirm_delete: false,
            prod_delete_dialog: None,
            ttl_input,
            string_input,
            hash_new_field,
            hash_new_value,
            editing_hash: None,
            list_new_value,
            editing_list: None,
            set_new_member,
            zset_new_member,
            zset_new_score,
            editing_zset: None,
            stream_new_field,
            stream_new_value,
            value_editor: None,
            saving: None,
            _subscriptions: subscriptions,
        };
        view.reload(window, cx);
        view
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let driver = self.driver.clone();
        let database = self.database;
        let key = self.key.clone();
        let loading = krust_core::spawn(async move { driver.on_db(database).inspect(&key).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = match loading.await {
                Ok(Ok(details)) => Ok(details),
                Ok(Err(error)) => Err(error.to_string()),
                Err(error) => Err(format!("inspect task stopped: {error}")),
            };
            this.update_in(cx, |this, window, cx| {
                this.apply_load_result(result, window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn apply_load_result(
        &mut self,
        result: Result<Option<KeyDetails>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        self.editing_hash = None;
        self.editing_list = None;
        self.editing_zset = None;
        match result {
            Ok(Some(details)) => {
                if let RedisValue::String(ref value) = details.value {
                    let text = value.as_text().unwrap_or_default().to_owned();
                    self.string_input
                        .update(cx, |input, cx| input.set_value(text, window, cx));
                }
                self.details = Load::Ready(Some(details));
            }
            Ok(None) => {
                self.details = Load::Ready(None);
            }
            Err(error) => {
                self.details = Load::Failed(error.into());
            }
        }
        cx.notify();
    }

    fn run_mutation<Fut>(
        &mut self,
        ok_status: impl Into<SharedString>,
        op: impl FnOnce(Arc<RedisDriver>, u16, RedisKey) -> Fut + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        Fut: Future<Output = Result<(), RedisError>> + Send + 'static,
    {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        self.status = None;
        cx.notify();

        let driver = self.driver.clone();
        let database = self.database;
        let key = self.key.clone();
        let ok_status: SharedString = ok_status.into();
        let running = krust_core::spawn(async move {
            op(driver.clone(), database, key.clone()).await?;
            driver.on_db(database).inspect(&key).await
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = running.await;
            this.update_in(cx, |this, window, cx| {
                let editor = this.saving.take();
                let error: SharedString = match result {
                    Ok(Ok(details)) => {
                        this.status = Some(ok_status);
                        this.apply_load_result(Ok(details), window, cx);
                        if let Some(editor) = editor {
                            editor.update(cx, |editor, cx| editor.saved(window, cx));
                        }
                        return;
                    }
                    Ok(Err(error)) => error.to_string().into(),
                    Err(error) => format!("save task stopped: {error}").into(),
                };
                this.busy = false;
                match editor {
                    Some(editor) => editor.update(cx, |editor, cx| editor.failed(error, cx)),
                    None => this.error = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn save_string(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.string_input.read(cx).value().to_string();
        self.write_string(value, window, cx);
    }

    fn write_string(&mut self, value: String, window: &mut Window, cx: &mut Context<Self>) {
        self.run_mutation(
            "Saved value",
            move |driver, db, key| async move {
                driver.on_db(db).set_string(&key, &value, true).await
            },
            window,
            cx,
        );
    }

    /// Opens the value editor on one text of the key: to edit what this view
    /// can change in place, and only to read the rest.
    fn open_part(&mut self, part: Part, window: &mut Window, cx: &mut Context<Self>) {
        let Load::Ready(Some(details)) = &self.details else {
            return;
        };
        let read_only = |why: &'static str| Access::ReadOnly(why.into());
        let found = match (&part, &details.value) {
            (Part::String, RedisValue::String(value)) => {
                Some(("Value".to_owned(), value, Access::Edit))
            }
            (Part::HashField(field), RedisValue::Hash(entries)) => entries
                .iter()
                .find(|(name, _)| name == field)
                .map(|(name, value)| (format!("Field {}", name.display()), value, Access::Edit)),
            (Part::ListItem(index), RedisValue::List(items)) => items
                .get(*index)
                .map(|value| (format!("Item {index}"), value, Access::Edit)),
            (Part::SetMember(member), RedisValue::Set(_)) => Some((
                "Member".to_owned(),
                member,
                read_only("A set member cannot be changed in place"),
            )),
            (Part::ZSetMember(member), RedisValue::ZSet(_)) => Some((
                "Member".to_owned(),
                member,
                read_only("A sorted set member cannot be changed in place"),
            )),
            (Part::StreamField { entry, index }, RedisValue::Stream(entries)) => entries
                .iter()
                .find(|found| found.id == *entry)
                .and_then(|found| found.fields.get(*index))
                .map(|(name, value)| {
                    (
                        format!("Field {} · entry {entry}", name.display()),
                        value,
                        read_only("Redis cannot change a stream entry"),
                    )
                }),
            _ => None,
        };
        let Some((title, value, access)) = found else {
            return;
        };
        let access = if value.is_text() {
            access
        } else {
            read_only("Binary value: it is not UTF-8 text")
        };
        let typed = (part == Part::String && access == Access::Edit)
            .then(|| self.string_input.read(cx).value().to_string())
            .filter(|typed| Some(typed.as_str()) != value.as_text());
        let (connection, production) = self.owner.name_and_production(cx);
        let value = OpenValue {
            title: title.into(),
            subtitle: format!(
                "{} · {} · {connection}",
                self.key,
                details.kind.label().to_lowercase()
            )
            .into(),
            production,
            text: value.display().into_owned(),
            typed,
            placeholder: "Empty string",
            json: false,
            access,
        };
        let editor = ValueEditor::open(value, window, cx);
        let events = cx.subscribe_in(&editor, window, move |this, editor, event, window, cx| {
            let ValueEditorEvent::Save(text) = event;
            this.save_part(&part, text.clone(), editor, window, cx);
        });
        self.value_editor = Some((editor, events));
    }

    /// Writes what the value editor holds, through the same calls as the
    /// inline editors. The editor hears how it went.
    fn save_part(
        &mut self,
        part: &Part,
        text: String,
        editor: &Entity<ValueEditor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            editor.update(cx, |editor, cx| {
                editor.failed("Another change to this key is still running", cx)
            });
            return;
        }
        self.saving = Some(editor.clone());
        match part {
            Part::String => self.write_string(text, window, cx),
            Part::HashField(field) => self.write_hash_field(field.clone(), text, window, cx),
            Part::ListItem(index) => self.write_list_item(*index, text, window, cx),
            Part::SetMember(_) | Part::ZSetMember(_) | Part::StreamField { .. } => {
                unreachable!("these open read-only")
            }
        }
    }

    fn open_button(&self, id: String, part: Part, cx: &mut Context<Self>) -> Button {
        Button::new(SharedString::from(id))
            .ghost()
            .xsmall()
            .icon(lucide("maximize-2"))
            .tooltip("Open in editor")
            .accessibility_label("Open in editor")
            .on_click(
                cx.listener(move |this, _, window, cx| this.open_part(part.clone(), window, cx)),
            )
    }

    /// A value in its row, cut to one line: laying out a large value whole
    /// stalls the window. A double-click opens it in the value editor.
    fn value_label(
        &self,
        id: String,
        text: &str,
        color: Hsla,
        part: Part,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + Styled + use<> {
        div()
            .id(SharedString::from(id))
            .test_support()
            .min_w_0()
            .font_family(cx.theme().mono_font_family.clone())
            .child(
                Label::new(one_line(text))
                    .text_size(px(12.))
                    .text_color(color)
                    .truncate(),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if event.click_count() == 2 {
                    this.open_part(part.clone(), window, cx);
                }
            }))
    }

    fn save_ttl(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.ttl_input.read(cx).value().trim().to_owned();
        let Ok(secs) = raw.parse::<u64>() else {
            self.error = Some("Expiry must be a positive number of seconds".into());
            self.status = None;
            cx.notify();
            return;
        };
        if secs == 0 {
            self.error = Some("Expiry must be a positive number of seconds".into());
            self.status = None;
            cx.notify();
            return;
        }
        self.ttl_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.run_mutation(
            format!("Expiry set to {secs} s"),
            move |driver, db, key| async move { driver.on_db(db).set_ttl(&key, Some(secs)).await },
            window,
            cx,
        );
    }

    fn clear_ttl(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ttl_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.run_mutation(
            "Removed expiry",
            move |driver, db, key| async move { driver.on_db(db).set_ttl(&key, None).await },
            window,
            cx,
        );
    }

    fn add_hash_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = self.hash_new_field.read(cx).value().to_string();
        if field.trim().is_empty() {
            self.error = Some("Field name is required".into());
            self.status = None;
            cx.notify();
            return;
        }
        let value = self.hash_new_value.read(cx).value().to_string();
        self.hash_new_field
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.hash_new_value
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.run_mutation(
            "Saved field",
            move |driver, db, key| async move {
                driver.on_db(db).hash_set(&key, &field, &value).await
            },
            window,
            cx,
        );
    }

    fn start_edit_hash(
        &mut self,
        field: RedisBytes,
        current_value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if needs_value_editor(&current_value) {
            return self.open_part(Part::HashField(field), window, cx);
        }
        let input = cx.new(|cx| InputState::new(window, cx).default_value(current_value));
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.editing_hash = Some((field, input));
        cx.notify();
    }

    fn save_edit_hash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((field, input)) = self.editing_hash.as_ref() else {
            return;
        };
        let (field, value) = (field.clone(), input.read(cx).value().to_string());
        self.write_hash_field(field, value, window, cx);
    }

    fn write_hash_field(
        &mut self,
        field: RedisBytes,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_mutation(
            "Saved field",
            move |driver, db, key| async move {
                driver.on_db(db).hash_set(&key, &field, &value).await
            },
            window,
            cx,
        );
    }

    fn remove_hash_field(
        &mut self,
        field: RedisBytes,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_mutation(
            "Removed field",
            move |driver, db, key| async move { driver.on_db(db).hash_del(&key, &field).await },
            window,
            cx,
        );
    }

    fn push_list_item(&mut self, head: bool, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.list_new_value.read(cx).value().to_string();
        self.list_new_value
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.run_mutation(
            "Added item",
            move |driver, db, key| async move {
                driver.on_db(db).list_push(&key, &value, head).await
            },
            window,
            cx,
        );
    }

    fn start_edit_list(
        &mut self,
        index: usize,
        current_value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if needs_value_editor(&current_value) {
            return self.open_part(Part::ListItem(index), window, cx);
        }
        let input = cx.new(|cx| InputState::new(window, cx).default_value(current_value));
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.editing_list = Some((index, input));
        cx.notify();
    }

    fn save_edit_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((index, input)) = self.editing_list.as_ref() else {
            return;
        };
        let (index, value) = (*index, input.read(cx).value().to_string());
        self.write_list_item(index, value, window, cx);
    }

    fn write_list_item(
        &mut self,
        index: usize,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = index as i64;
        self.run_mutation(
            "Saved item",
            move |driver, db, key| async move {
                driver.on_db(db).list_set(&key, index, &value).await
            },
            window,
            cx,
        );
    }

    fn remove_list_item(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.run_mutation(
            "Removed item",
            move |driver, db, key| async move { driver.on_db(db).list_remove_at(&key, index).await },
            window,
            cx,
        );
    }

    fn add_set_member(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let member = self.set_new_member.read(cx).value().to_string();
        if member.is_empty() {
            self.error = Some("Member cannot be empty".into());
            self.status = None;
            cx.notify();
            return;
        }
        self.set_new_member
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.run_mutation(
            "Added member",
            move |driver, db, key| async move { driver.on_db(db).set_add(&key, &member).await },
            window,
            cx,
        );
    }

    fn remove_set_member(
        &mut self,
        member: RedisBytes,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_mutation(
            "Removed member",
            move |driver, db, key| async move { driver.on_db(db).set_remove(&key, &member).await },
            window,
            cx,
        );
    }

    fn add_zset_member(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let member = self.zset_new_member.read(cx).value().to_string();
        if member.is_empty() {
            self.error = Some("Member cannot be empty".into());
            self.status = None;
            cx.notify();
            return;
        }
        let Ok(score) = self.zset_new_score.read(cx).value().trim().parse::<f64>() else {
            self.error = Some("Score must be a valid number".into());
            self.status = None;
            cx.notify();
            return;
        };
        if score.is_nan() {
            self.error = Some("Score must be a valid number".into());
            self.status = None;
            cx.notify();
            return;
        }
        self.zset_new_member
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.zset_new_score
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.run_mutation(
            "Saved member",
            move |driver, db, key| async move {
                driver.on_db(db).zset_add(&key, &member, score).await
            },
            window,
            cx,
        );
    }

    fn start_edit_zset(
        &mut self,
        member: RedisBytes,
        current_score: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input =
            cx.new(|cx| InputState::new(window, cx).default_value(format_score(current_score)));
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.editing_zset = Some((member, input));
        cx.notify();
    }

    fn save_edit_zset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((member, input)) = self.editing_zset.as_ref() else {
            return;
        };
        let member = member.clone();
        let Ok(score) = input.read(cx).value().trim().parse::<f64>() else {
            self.error = Some("Score must be a valid number".into());
            self.status = None;
            cx.notify();
            return;
        };
        if score.is_nan() {
            self.error = Some("Score must be a valid number".into());
            self.status = None;
            cx.notify();
            return;
        }
        self.run_mutation(
            "Updated score",
            move |driver, db, key| async move {
                driver.on_db(db).zset_add(&key, &member, score).await
            },
            window,
            cx,
        );
    }

    fn remove_zset_member(
        &mut self,
        member: RedisBytes,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_mutation(
            "Removed member",
            move |driver, db, key| async move { driver.on_db(db).zset_remove(&key, &member).await },
            window,
            cx,
        );
    }

    fn add_stream_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = self.stream_new_field.read(cx).value().to_string();
        if field.trim().is_empty() {
            self.error = Some("Field name is required".into());
            self.status = None;
            cx.notify();
            return;
        }
        let value = self.stream_new_value.read(cx).value().to_string();
        self.stream_new_field
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.stream_new_value
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.run_mutation(
            "Added entry",
            move |driver, db, key| async move {
                driver
                    .on_db(db)
                    .stream_add(&key, "*", &[(field, value)])
                    .await?;
                Ok(())
            },
            window,
            cx,
        );
    }

    fn remove_stream_entry(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.run_mutation(
            "Removed entry",
            move |driver, db, key| async move { driver.on_db(db).stream_del(&key, &id).await },
            window,
            cx,
        );
    }

    fn request_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (connection, production) = self.owner.name_and_production(cx);
        if production {
            self.confirm_delete = false;
            let dialog = ProdDeleteDialog::open(
                self.driver.clone(),
                self.database,
                self.key.clone(),
                connection,
                true,
                window,
                cx,
            );
            let database = self.database;
            let key = self.key.clone();
            let sub = cx.subscribe(&dialog, move |_, _, event: &ProdDeleteEvent, cx| {
                let ProdDeleteEvent::Deleted = event;
                cx.emit(RedisKeyEvent::Deleted {
                    database,
                    key: key.clone(),
                });
            });
            self.prod_delete_dialog = Some((dialog, sub));
        } else {
            self.confirm_delete = true;
        }
        cx.notify();
    }

    fn confirm_delete_in_place(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();

        let driver = self.driver.clone();
        let database = self.database;
        let key = self.key.clone();
        let deleting =
            krust_core::spawn(async move { driver.on_db(database).delete_key(&key).await });

        cx.spawn(async move |this, cx| {
            let result = deleting.await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(Ok(_)) => {
                        this.confirm_delete = false;
                        cx.emit(RedisKeyEvent::Deleted {
                            database: this.database,
                            key: this.key.clone(),
                        });
                    }
                    Ok(Err(error)) => {
                        this.error = Some(error.to_string().into());
                    }
                    Err(error) => {
                        this.error = Some(format!("delete task stopped: {error}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for RedisKeyView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let mono = cx.theme().mono_font_family.clone();
        let (_, production) = self.owner.name_and_production(cx);
        let quiet_danger = quiet_danger_variant(&palette, cx);

        let (kind_badge, len_text, ttl_opt) = match &self.details {
            Load::Ready(Some(details)) => (
                Some(details.kind.clone()),
                Some(length_summary(&details.kind, details.total_len)),
                Some(details.ttl),
            ),
            _ => (None, None, None),
        };

        let key_display: SharedString = self.key.to_string().into();

        let header = h_flex()
            .min_h(px(40.))
            .flex_none()
            .px_3()
            .py_1()
            .gap_2()
            .items_center()
            .bg(palette.panel)
            .border_b_1()
            .border_color(palette.border)
            .child(lucide("key-round").size(px(14.)).text_color(palette.accent))
            .child(
                div()
                    .id("redis-key-name")
                    .test_support()
                    .aria_label(key_display.clone())
                    .flex_1()
                    .min_w_0()
                    .font_family(mono.clone())
                    .child(
                        Label::new(key_display)
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text)
                            .truncate(),
                    ),
            )
            .when_some(kind_badge, |bar, kind| {
                let color = key_type_color(&kind, &palette);
                let label: SharedString = kind.label().to_owned().into();
                bar.child(
                    div()
                        .id("redis-key-type")
                        .test_support()
                        .aria_label(label.clone())
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(4.))
                        .bg(color.opacity(0.14))
                        .child(
                            Label::new(label)
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(color),
                        ),
                )
            })
            .when_some(len_text, |bar, text| {
                bar.child(
                    Label::new(text)
                        .text_size(px(12.))
                        .text_color(palette.muted),
                )
            })
            .when(production, |bar| bar.child(production_tag(&palette)))
            .child({
                #[cfg(target_os = "macos")]
                let reload_tip = "Reload key (Cmd+R)";
                #[cfg(not(target_os = "macos"))]
                let reload_tip = "Reload key (Ctrl+R)";
                Button::new("redis-key-reload")
                    .ghost()
                    .xsmall()
                    .icon(lucide("refresh-cw"))
                    .tooltip(reload_tip)
                    .accessibility_label("Reload key")
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx)))
            })
            .child(
                Button::new("redis-delete-key")
                    .xsmall()
                    .custom(quiet_danger)
                    .icon(lucide("trash"))
                    .label("Delete key")
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.request_delete(window, cx))),
            );

        v_flex()
            .id("redis-key-view")
            .size_full()
            .min_w_0()
            .bg(palette.background)
            .text_size(px(13.))
            .child(header)
            .when_some(ttl_opt, |view, ttl| {
                view.child(self.render_ttl_bar(ttl, &palette, mono.clone(), cx))
            })
            .when(self.confirm_delete, |view| {
                view.child(
                    h_flex()
                        .id("redis-delete-confirm-bar")
                        .test_support()
                        .flex_none()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .items_center()
                        .bg(palette.danger.opacity(0.09))
                        .border_b_1()
                        .border_color(palette.danger.opacity(0.4))
                        .child(
                            lucide("circle-alert")
                                .size(px(14.))
                                .text_color(palette.danger),
                        )
                        .child(
                            div().flex_1().min_w_0().child(
                                Label::new(format!("Delete key {}?", self.key))
                                    .text_size(px(12.))
                                    .text_color(palette.text)
                                    .truncate(),
                            ),
                        )
                        .child(
                            Button::new("redis-delete-cancel")
                                .ghost()
                                .xsmall()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_delete = false;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("redis-delete-confirm")
                                .danger()
                                .xsmall()
                                .label("Delete key")
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_delete_in_place(cx);
                                })),
                        ),
                )
            })
            .when_some(self.error.clone(), |view, error| {
                view.child(
                    h_flex()
                        .id("redis-key-error")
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
                            Label::new(error)
                                .text_size(px(12.))
                                .text_color(palette.danger),
                        ),
                )
            })
            .when_some(self.status.clone(), |view, status| {
                view.child(
                    h_flex()
                        .id("redis-key-status")
                        .test_support()
                        .aria_label(status.clone())
                        .flex_none()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .bg(palette.success.opacity(0.08))
                        .border_b_1()
                        .border_color(palette.success.opacity(0.3))
                        .child(
                            lucide("circle-check")
                                .size(px(13.))
                                .text_color(palette.success),
                        )
                        .child(
                            Label::new(status)
                                .text_size(px(12.))
                                .text_color(palette.success),
                        ),
                )
            })
            .child(self.render_body(&palette, mono, cx))
    }
}

impl RedisKeyView {
    fn render_ttl_bar(
        &self,
        ttl: Ttl,
        palette: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let ttl_text: SharedString = match ttl {
            Ttl::NoExpiry => "No expiry".into(),
            Ttl::Seconds(secs) => format!("{secs} s").into(),
            Ttl::Missing => "Expired".into(),
        };
        let has_expiry = matches!(ttl, Ttl::Seconds(_));
        h_flex()
            .flex_none()
            .px_3()
            .py(px(6.))
            .gap_2()
            .items_center()
            .bg(palette.panel)
            .border_b_1()
            .border_color(palette.border)
            .child(lucide("clock").size(px(13.)).text_color(palette.muted))
            .child(
                Label::new("Expiry")
                    .text_size(px(12.))
                    .text_color(palette.muted),
            )
            .child(
                div()
                    .id("redis-ttl-display")
                    .test_support()
                    .aria_label(ttl_text.clone())
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(4.))
                    .bg(palette.elevated)
                    .font_family(mono)
                    .child(
                        Label::new(ttl_text)
                            .text_size(px(12.))
                            .text_color(palette.text),
                    ),
            )
            .child(
                div()
                    .w(px(110.))
                    .min_w_0()
                    .child(Input::new(&self.ttl_input).id("redis-ttl-input").small()),
            )
            .child(
                Button::new("redis-ttl-save")
                    .small()
                    .label("Set expiry")
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.save_ttl(window, cx))),
            )
            .child(
                Button::new("redis-ttl-clear")
                    .small()
                    .ghost()
                    .label("Remove expiry")
                    .disabled(self.busy || !has_expiry)
                    .on_click(cx.listener(|this, _, window, cx| this.clear_ttl(window, cx))),
            )
    }

    fn render_body(
        &self,
        palette: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let content = match &self.details {
            Load::Loading => div()
                .p_4()
                .child(Label::new("Loading key…").text_color(palette.muted))
                .into_any_element(),
            Load::Failed(error) => div()
                .p_4()
                .child(Label::new(error.clone()).text_color(palette.danger))
                .into_any_element(),
            Load::Ready(None) => div()
                .p_4()
                .child(
                    Label::new("This key no longer exists in this database.")
                        .text_color(palette.muted),
                )
                .into_any_element(),
            Load::Ready(Some(details)) => match &details.value {
                RedisValue::String(_) => self.render_string_editor(palette, mono, cx),
                RedisValue::Hash(entries) => {
                    self.render_hash_editor(entries, details.total_len, palette, mono, cx)
                }
                RedisValue::List(items) => {
                    self.render_list_editor(items, details.total_len, palette, mono, cx)
                }
                RedisValue::Set(members) => {
                    self.render_set_editor(members, details.total_len, palette, cx)
                }
                RedisValue::ZSet(entries) => {
                    self.render_zset_editor(entries, details.total_len, palette, mono, cx)
                }
                RedisValue::Stream(entries) => {
                    self.render_stream_editor(entries, details.total_len, palette, mono, cx)
                }
                RedisValue::Unsupported(kind) => div()
                    .p_4()
                    .child(
                        Label::new(format!(
                            "Viewing and editing {kind} keys is not supported yet. Use the command console to work with this key."
                        ))
                        .text_color(palette.muted),
                    )
                    .into_any_element(),
            },
        };

        div()
            .id("redis-key-body")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .child(content)
            .into_any_element()
    }

    fn render_string_editor(
        &self,
        palette: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Load::Ready(Some(KeyDetails {
            value: RedisValue::String(value),
            ..
        })) = &self.details
            && !value.is_text()
        {
            return render_binary_string(value, palette, mono);
        }
        let current = self.string_input.read(cx).value();
        v_flex()
            .p_4()
            .gap_3()
            .min_w_0()
            .child(
                div()
                    .id("redis-string-value")
                    .test_support()
                    .aria_label(current)
                    .w_full()
                    .min_w_0()
                    .h(px(260.))
                    .font_family(mono)
                    .child(Textarea::new(&self.string_input).h(px(260.)).w_full()),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("redis-string-save")
                            .primary()
                            .small()
                            .label("Save value")
                            .disabled(self.busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_string(window, cx)),
                            ),
                    )
                    .child(self.open_button("redis-string-open".into(), Part::String, cx))
                    .child(
                        Label::new("Existing expiry is preserved when saving.")
                            .text_size(px(12.))
                            .text_color(palette.muted),
                    ),
            )
            .into_any_element()
    }

    fn render_hash_editor(
        &self,
        entries: &[(RedisBytes, RedisBytes)],
        total_len: u64,
        palette: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let quiet = quiet_danger_variant(palette, cx);
        v_flex()
            .p_3()
            .gap_3()
            .min_w_0()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .min_w_0()
                    .child(
                        div().w(px(200.)).min_w_0().child(
                            Input::new(&self.hash_new_field)
                                .id("redis-hash-new-field")
                                .small(),
                        ),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.hash_new_value)
                                .id("redis-hash-new-value")
                                .small(),
                        ),
                    )
                    .child(
                        Button::new("redis-hash-add")
                            .primary()
                            .small()
                            .label("Add field")
                            .disabled(self.busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add_hash_field(window, cx)),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.panel)
                    .min_w_0()
                    .when(entries.is_empty(), |list| {
                        list.p_3().child(
                            Label::new("No fields in this hash.")
                                .text_size(px(12.))
                                .text_color(palette.muted),
                        )
                    })
                    .children(entries.iter().enumerate().map(|(row_idx, (field, value))| {
                        let field_text = field.display().into_owned();
                        let value_text = value.display().into_owned();
                        let value_is_text = value.is_text();
                        let editing = self
                            .editing_hash
                            .as_ref()
                            .filter(|(f, _)| f == field)
                            .map(|(_, input)| input.clone());
                        let field_edit = field.clone();
                        let val_edit = value_text.clone();
                        let field_remove = field.clone();
                        h_flex()
                            .id(SharedString::from(format!("redis-hash-row:{field_text}")))
                            .test_support()
                            .min_h(px(28.))
                            .px_3()
                            .py(px(4.))
                            .gap_2()
                            .items_center()
                            .when(row_idx > 0, |row| {
                                row.border_t_1().border_color(palette.border)
                            })
                            .child(
                                div()
                                    .w(px(200.))
                                    .flex_none()
                                    .min_w_0()
                                    .font_family(mono.clone())
                                    .child(
                                        Label::new(field_text.clone())
                                            .text_size(px(12.))
                                            .text_color(palette.text)
                                            .truncate(),
                                    ),
                            )
                            .child(match editing {
                                Some(edit_input) => div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(inline_value_input(
                                        &edit_input,
                                        "redis-hash-edit-input",
                                        format!("Value of {field_text}"),
                                        mono.clone(),
                                    ))
                                    .into_any_element(),
                                None => self
                                    .value_label(
                                        format!("redis-hash-value:{field_text}"),
                                        &value_text,
                                        palette.muted,
                                        Part::HashField(field.clone()),
                                        cx,
                                    )
                                    .flex_1()
                                    .into_any_element(),
                            })
                            .child(self.open_button(
                                format!("redis-hash-open:{field_text}"),
                                Part::HashField(field.clone()),
                                cx,
                            ))
                            .child(
                                if self.editing_hash.as_ref().is_some_and(|(f, _)| f == field) {
                                    h_flex()
                                        .gap_1()
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "redis-hash-save:{field_text}"
                                            )))
                                            .primary()
                                            .xsmall()
                                            .label("Save")
                                            .disabled(self.busy)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.save_edit_hash(window, cx)
                                            })),
                                        )
                                        .child(
                                            Button::new("redis-hash-edit-cancel")
                                                .ghost()
                                                .xsmall()
                                                .label("Cancel")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.editing_hash = None;
                                                    cx.notify();
                                                })),
                                        )
                                        .into_any_element()
                                } else {
                                    Button::new(SharedString::from(format!(
                                        "redis-hash-edit:{field_text}"
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .label("Edit")
                                    .disabled(self.busy || !value_is_text)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.start_edit_hash(
                                            field_edit.clone(),
                                            val_edit.clone(),
                                            window,
                                            cx,
                                        )
                                    }))
                                    .into_any_element()
                                },
                            )
                            .child(
                                Button::new(SharedString::from(format!(
                                    "redis-hash-remove:{field_text}"
                                )))
                                .xsmall()
                                .custom(quiet)
                                .label("Remove field")
                                .disabled(self.busy)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.remove_hash_field(field_remove.clone(), window, cx)
                                    },
                                )),
                            )
                    })),
            )
            .when(total_len > entries.len() as u64, |col| {
                col.child(
                    Label::new(format!(
                        "Showing first {} of {total_len} fields.",
                        entries.len()
                    ))
                    .text_size(px(12.))
                    .text_color(palette.muted),
                )
            })
            .into_any_element()
    }

    fn render_list_editor(
        &self,
        items: &[RedisBytes],
        total_len: u64,
        palette: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let quiet = quiet_danger_variant(palette, cx);
        v_flex()
            .p_3()
            .gap_3()
            .min_w_0()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .min_w_0()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.list_new_value)
                                .id("redis-list-new-value")
                                .small(),
                        ),
                    )
                    .child(
                        Button::new("redis-list-push-head")
                            .small()
                            .label("Add to start")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.push_list_item(true, window, cx)
                            })),
                    )
                    .child(
                        Button::new("redis-list-push-tail")
                            .primary()
                            .small()
                            .label("Add to end")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.push_list_item(false, window, cx)
                            })),
                    ),
            )
            .child(
                v_flex()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.panel)
                    .min_w_0()
                    .when(items.is_empty(), |list| {
                        list.p_3().child(
                            Label::new("No items in this list.")
                                .text_size(px(12.))
                                .text_color(palette.muted),
                        )
                    })
                    .children(items.iter().enumerate().map(|(idx, value)| {
                        let value_text = value.display().into_owned();
                        let value_is_text = value.is_text();
                        let editing = self
                            .editing_list
                            .as_ref()
                            .filter(|(i, _)| *i == idx)
                            .map(|(_, input)| input.clone());
                        let val_edit = value_text.clone();
                        h_flex()
                            .id(SharedString::from(format!("redis-list-row:{idx}")))
                            .test_support()
                            .min_h(px(28.))
                            .px_3()
                            .py(px(4.))
                            .gap_2()
                            .items_center()
                            .when(idx > 0, |row| row.border_t_1().border_color(palette.border))
                            .child(
                                div()
                                    .w(px(44.))
                                    .flex_none()
                                    .font_family(mono.clone())
                                    .child(
                                        Label::new(format!("#{idx}"))
                                            .text_size(px(11.))
                                            .text_color(palette.muted),
                                    ),
                            )
                            .child(match editing {
                                Some(edit_input) => div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(inline_value_input(
                                        &edit_input,
                                        "redis-list-edit-input",
                                        format!("Item #{idx}"),
                                        mono.clone(),
                                    ))
                                    .into_any_element(),
                                None => self
                                    .value_label(
                                        format!("redis-list-value:{idx}"),
                                        &value_text,
                                        palette.text,
                                        Part::ListItem(idx),
                                        cx,
                                    )
                                    .flex_1()
                                    .into_any_element(),
                            })
                            .child(self.open_button(
                                format!("redis-list-open:{idx}"),
                                Part::ListItem(idx),
                                cx,
                            ))
                            .child(
                                if self.editing_list.as_ref().is_some_and(|(i, _)| *i == idx) {
                                    h_flex()
                                        .gap_1()
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "redis-list-save:{idx}"
                                            )))
                                            .primary()
                                            .xsmall()
                                            .label("Save item")
                                            .disabled(self.busy)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.save_edit_list(window, cx)
                                            })),
                                        )
                                        .child(
                                            Button::new("redis-list-edit-cancel")
                                                .ghost()
                                                .xsmall()
                                                .label("Cancel")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.editing_list = None;
                                                    cx.notify();
                                                })),
                                        )
                                        .into_any_element()
                                } else {
                                    Button::new(SharedString::from(format!(
                                        "redis-list-edit:{idx}"
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .label("Edit")
                                    .disabled(self.busy || !value_is_text)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.start_edit_list(idx, val_edit.clone(), window, cx)
                                    }))
                                    .into_any_element()
                                },
                            )
                            .child(
                                Button::new(SharedString::from(format!("redis-list-remove:{idx}")))
                                    .xsmall()
                                    .custom(quiet)
                                    .label("Remove item")
                                    .disabled(self.busy)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.remove_list_item(idx, window, cx)
                                    })),
                            )
                    })),
            )
            .when(total_len > items.len() as u64, |col| {
                col.child(
                    Label::new(format!(
                        "Showing first {} of {total_len} items.",
                        items.len()
                    ))
                    .text_size(px(12.))
                    .text_color(palette.muted),
                )
            })
            .into_any_element()
    }

    fn render_set_editor(
        &self,
        members: &[RedisBytes],
        total_len: u64,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let quiet = quiet_danger_variant(palette, cx);
        v_flex()
            .p_3()
            .gap_3()
            .min_w_0()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .min_w_0()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.set_new_member)
                                .id("redis-set-new-member")
                                .small(),
                        ),
                    )
                    .child(
                        Button::new("redis-set-add")
                            .primary()
                            .small()
                            .label("Add member")
                            .disabled(self.busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add_set_member(window, cx)),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.panel)
                    .min_w_0()
                    .when(members.is_empty(), |list| {
                        list.p_3().child(
                            Label::new("No members in this set.")
                                .text_size(px(12.))
                                .text_color(palette.muted),
                        )
                    })
                    .children(members.iter().enumerate().map(|(idx, member)| {
                        let member_text = member.display().into_owned();
                        let member_remove = member.clone();
                        h_flex()
                            .id(SharedString::from(format!("redis-set-row:{member_text}")))
                            .test_support()
                            .min_h(px(28.))
                            .px_3()
                            .py(px(4.))
                            .gap_2()
                            .items_center()
                            .when(idx > 0, |row| row.border_t_1().border_color(palette.border))
                            .child(
                                self.value_label(
                                    format!("redis-set-value:{member_text}"),
                                    &member_text,
                                    palette.text,
                                    Part::SetMember(member.clone()),
                                    cx,
                                )
                                .flex_1(),
                            )
                            .child(self.open_button(
                                format!("redis-set-open:{member_text}"),
                                Part::SetMember(member.clone()),
                                cx,
                            ))
                            .child(
                                Button::new(SharedString::from(format!(
                                    "redis-set-remove:{member_text}"
                                )))
                                .xsmall()
                                .custom(quiet)
                                .label("Remove member")
                                .disabled(self.busy)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.remove_set_member(member_remove.clone(), window, cx)
                                    },
                                )),
                            )
                    })),
            )
            .when(total_len > members.len() as u64, |col| {
                col.child(
                    Label::new(format!(
                        "Showing first {} of {total_len} members.",
                        members.len()
                    ))
                    .text_size(px(12.))
                    .text_color(palette.muted),
                )
            })
            .into_any_element()
    }

    fn render_zset_editor(
        &self,
        entries: &[(RedisBytes, f64)],
        total_len: u64,
        palette: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let quiet = quiet_danger_variant(palette, cx);
        v_flex()
            .p_3()
            .gap_3()
            .min_w_0()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .min_w_0()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.zset_new_member)
                                .id("redis-zset-new-member")
                                .small(),
                        ),
                    )
                    .child(
                        div().w(px(120.)).min_w_0().child(
                            Input::new(&self.zset_new_score)
                                .id("redis-zset-new-score")
                                .small(),
                        ),
                    )
                    .child(
                        Button::new("redis-zset-add")
                            .primary()
                            .small()
                            .label("Add member")
                            .disabled(self.busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add_zset_member(window, cx)),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.panel)
                    .min_w_0()
                    .when(entries.is_empty(), |list| {
                        list.p_3().child(
                            Label::new("No members in this sorted set.")
                                .text_size(px(12.))
                                .text_color(palette.muted),
                        )
                    })
                    .children(entries.iter().enumerate().map(|(idx, (member, score))| {
                        let member_text = member.display().into_owned();
                        let score = *score;
                        let editing = self
                            .editing_zset
                            .as_ref()
                            .filter(|(m, _)| m == member)
                            .map(|(_, input)| input.clone());
                        let member_edit = member.clone();
                        let member_remove = member.clone();
                        h_flex()
                            .id(SharedString::from(format!("redis-zset-row:{member_text}")))
                            .test_support()
                            .min_h(px(28.))
                            .px_3()
                            .py(px(4.))
                            .gap_2()
                            .items_center()
                            .when(idx > 0, |row| row.border_t_1().border_color(palette.border))
                            .child(
                                self.value_label(
                                    format!("redis-zset-value:{member_text}"),
                                    &member_text,
                                    palette.text,
                                    Part::ZSetMember(member.clone()),
                                    cx,
                                )
                                .flex_1(),
                            )
                            .child(self.open_button(
                                format!("redis-zset-open:{member_text}"),
                                Part::ZSetMember(member.clone()),
                                cx,
                            ))
                            .child(match editing {
                                Some(edit_input) => div()
                                    .w(px(110.))
                                    .min_w_0()
                                    .child(inline_value_input(
                                        &edit_input,
                                        "redis-zset-edit-score",
                                        format!("Score of {member_text}"),
                                        mono.clone(),
                                    ))
                                    .into_any_element(),
                                None => div()
                                    .w(px(110.))
                                    .flex_none()
                                    .font_family(mono.clone())
                                    .child(
                                        Label::new(format_score(score))
                                            .text_size(px(12.))
                                            .text_color(palette.accent),
                                    )
                                    .into_any_element(),
                            })
                            .child(
                                if self.editing_zset.as_ref().is_some_and(|(m, _)| m == member) {
                                    h_flex()
                                        .gap_1()
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "redis-zset-save:{member_text}"
                                            )))
                                            .primary()
                                            .xsmall()
                                            .label("Update score")
                                            .disabled(self.busy)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.save_edit_zset(window, cx)
                                            })),
                                        )
                                        .child(
                                            Button::new("redis-zset-edit-cancel")
                                                .ghost()
                                                .xsmall()
                                                .label("Cancel")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.editing_zset = None;
                                                    cx.notify();
                                                })),
                                        )
                                        .into_any_element()
                                } else {
                                    Button::new(SharedString::from(format!(
                                        "redis-zset-edit:{member_text}"
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .label("Update score")
                                    .disabled(self.busy)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.start_edit_zset(member_edit.clone(), score, window, cx)
                                    }))
                                    .into_any_element()
                                },
                            )
                            .child(
                                Button::new(SharedString::from(format!(
                                    "redis-zset-remove:{member_text}"
                                )))
                                .xsmall()
                                .custom(quiet)
                                .label("Remove member")
                                .disabled(self.busy)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.remove_zset_member(member_remove.clone(), window, cx)
                                    },
                                )),
                            )
                    })),
            )
            .when(total_len > entries.len() as u64, |col| {
                col.child(
                    Label::new(format!(
                        "Showing first {} of {total_len} members.",
                        entries.len()
                    ))
                    .text_size(px(12.))
                    .text_color(palette.muted),
                )
            })
            .into_any_element()
    }

    fn render_stream_editor(
        &self,
        entries: &[StreamEntry],
        total_len: u64,
        palette: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let quiet = quiet_danger_variant(palette, cx);
        v_flex()
            .p_3()
            .gap_3()
            .min_w_0()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .min_w_0()
                    .child(
                        div().w(px(180.)).min_w_0().child(
                            Input::new(&self.stream_new_field)
                                .id("redis-stream-new-field")
                                .small(),
                        ),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.stream_new_value)
                                .id("redis-stream-new-value")
                                .small(),
                        ),
                    )
                    .child(
                        Button::new("redis-stream-add")
                            .primary()
                            .small()
                            .label("Add entry")
                            .disabled(self.busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.add_stream_entry(window, cx)
                                }),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.panel)
                    .min_w_0()
                    .when(entries.is_empty(), |list| {
                        list.p_3().child(
                            Label::new("No entries in this stream.")
                                .text_size(px(12.))
                                .text_color(palette.muted),
                        )
                    })
                    .children(entries.iter().enumerate().map(|(idx, entry)| {
                        let id_remove = entry.id.clone();
                        h_flex()
                            .id(SharedString::from(format!("redis-stream-row:{}", entry.id)))
                            .test_support()
                            .min_h(px(28.))
                            .px_3()
                            .py(px(4.))
                            .gap_2()
                            .items_center()
                            .when(idx > 0, |row| row.border_t_1().border_color(palette.border))
                            .child(
                                div()
                                    .w(px(160.))
                                    .flex_none()
                                    .font_family(mono.clone())
                                    .child(
                                        Label::new(entry.id.clone())
                                            .text_size(px(12.))
                                            .text_color(palette.accent)
                                            .truncate(),
                                    ),
                            )
                            .child(
                                h_flex().flex_1().min_w_0().gap_3().children(
                                    entry.fields.iter().enumerate().map(
                                        |(index, (name, value))| {
                                            let part = Part::StreamField {
                                                entry: entry.id.clone(),
                                                index,
                                            };
                                            h_flex()
                                                .min_w_0()
                                                .gap_1()
                                                .child(self.value_label(
                                                    format!(
                                                        "redis-stream-value:{}:{index}",
                                                        entry.id
                                                    ),
                                                    &format!(
                                                        "{} = {}",
                                                        name.display(),
                                                        value.display()
                                                    ),
                                                    palette.text,
                                                    part.clone(),
                                                    cx,
                                                ))
                                                .child(self.open_button(
                                                    format!(
                                                        "redis-stream-open:{}:{index}",
                                                        entry.id
                                                    ),
                                                    part,
                                                    cx,
                                                ))
                                        },
                                    ),
                                ),
                            )
                            .child(
                                Button::new(SharedString::from(format!(
                                    "redis-stream-remove:{}",
                                    entry.id
                                )))
                                .xsmall()
                                .custom(quiet)
                                .label("Remove entry")
                                .disabled(self.busy)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.remove_stream_entry(id_remove.clone(), window, cx)
                                    },
                                )),
                            )
                    })),
            )
            .when(total_len > entries.len() as u64, |col| {
                col.child(
                    Label::new(format!(
                        "Showing first {} of {total_len} entries.",
                        entries.len()
                    ))
                    .text_size(px(12.))
                    .text_color(palette.muted),
                )
            })
            .into_any_element()
    }
}

fn length_summary(kind: &KeyType, len: u64) -> String {
    match kind {
        KeyType::String => format!("{len} {}", if len == 1 { "byte" } else { "bytes" }),
        KeyType::Hash => format!("{len} {}", if len == 1 { "field" } else { "fields" }),
        KeyType::List => format!("{len} {}", if len == 1 { "item" } else { "items" }),
        KeyType::Set | KeyType::ZSet => {
            format!("{len} {}", if len == 1 { "member" } else { "members" })
        }
        KeyType::Stream => format!("{len} {}", if len == 1 { "entry" } else { "entries" }),
        KeyType::Other(_) => String::new(),
    }
}

/// A String value that is not UTF-8, such as compressed or serialized data.
/// It shows read-only: editing it as text and saving would replace the bytes
/// that are not text and lose the value.
fn render_binary_string(value: &RedisBytes, palette: &Palette, mono: SharedString) -> AnyElement {
    v_flex()
        .p_4()
        .gap_3()
        .min_w_0()
        .child(
            Label::new(format!(
                "Binary value, {} bytes. It is not text, so it can't be edited here; saving it as text would change its bytes.",
                value.len()
            ))
            .text_size(px(12.))
            .text_color(palette.muted),
        )
        .child(
            div()
                .id("redis-string-binary")
                .test_support()
                .aria_label(value.display().into_owned())
                .w_full()
                .min_w_0()
                .p_3()
                .rounded(px(6.))
                .border_1()
                .border_color(palette.border)
                .bg(palette.panel)
                .font_family(mono)
                .text_size(px(12.))
                .text_color(palette.text)
                .child(value.display().into_owned()),
        )
        .into_any_element()
}

fn format_score(score: f64) -> String {
    if score.fract() == 0.0 && score.is_finite() {
        format!("{score:.0}")
    } else {
        score.to_string()
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{
        AbsoluteLength, AppContext as _, SharedString, Styled as _, TestAppContext,
        component::input::InputState,
    };

    use super::{INLINE_VALUE_FONT_SIZE, inline_value_input};

    #[gpui_kit::test]
    fn inline_value_input_matches_redis_mono_labels(cx: &mut TestAppContext) {
        let mono = SharedString::from("JetBrains Mono");
        cx.add_window(|window, cx| {
            let state = cx.new(|cx| InputState::new(window, cx));

            for (id, label) in [
                ("redis-hash-edit-input", "Value of name"),
                ("redis-list-edit-input", "Item #0"),
                ("redis-zset-edit-score", "Score of alice"),
            ] {
                let mut input = inline_value_input(&state, id, label.into(), mono.clone());
                let style = input.style();
                assert_eq!(
                    style.text.font_size,
                    Some(AbsoluteLength::Pixels(INLINE_VALUE_FONT_SIZE)),
                    "font size for {id}"
                );
                assert_eq!(
                    style.text.font_family,
                    Some(mono.clone()),
                    "mono font family for {id}"
                );
            }

            gpui_kit::Empty
        });
    }
}
