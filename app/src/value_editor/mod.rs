//! The value editor: a large dialog to read and edit one long text or JSON
//! value. It knows nothing of tables or Redis. The caller gives it the
//! stored text, gets the exact text to write in [`ValueEditorEvent::Save`],
//! and answers with [`ValueEditor::saved`] or [`ValueEditor::failed`].

mod text;

use std::{cell::Cell, ops::Range, rc::Rc};

use gpui_kit::base::input::{
    GutterDecoration, GutterDecorationCollection, LineDecoration, LineDecorationProvider, Position,
    RopeExt as _,
};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogId,
    h_flex,
    input::{Editor, EditorState, GutterStyle, InputEvent},
    label::Label,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::json;

pub use self::text::{LONG_TEXT_CHARS, needs_value_editor};
use self::text::{LineEnds, Reading, Stored};
use crate::{
    commands::{Command, Key, Platform},
    shell::{
        discard::{self, Discard},
        production_tag,
    },
    table_browser::thousands,
    theme::{Palette, lucide},
};

actions!(value_editor, [OpenInEditor, SaveValue]);

const CONTEXT: &str = "ValueEditor";

/// The share of the window the dialog takes, in both directions.
const WINDOW_SHARE: f32 = 0.8;

pub fn init(cx: &mut App) {
    cx.bind_keys([
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-s", SaveValue, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-s", SaveValue, Some(CONTEXT)),
    ]);
}

/// What the user may do with the value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Access {
    Edit,
    /// Only read it, and why.
    ReadOnly(SharedString),
}

/// The value to open, and how to name it.
pub struct OpenValue {
    pub title: SharedString,
    /// Where the value lives, its type and its connection.
    pub subtitle: SharedString,
    pub production: bool,
    /// The stored text.
    pub text: String,
    /// Text the user already typed elsewhere and has not saved.
    pub typed: Option<String>,
    /// What an empty editor stands for, such as `NULL`.
    pub placeholder: &'static str,
    /// The store holds JSON here, so text that is not JSON is an error.
    pub json: bool,
    pub access: Access,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValueEditorEvent {
    /// Write this text. The dialog stays open until the caller answers.
    Save(String),
}

pub struct ValueEditor {
    title: SharedString,
    subtitle: SharedString,
    production: bool,
    stored: Stored,
    access: Access,
    editor: Entity<EditorState>,
    reading: Reading,
    error_row: Rc<ErrorRow>,
    /// The mark beside that line's number.
    error_mark: GutterDecorationCollection,
    wrap: bool,
    saving: bool,
    /// The user said to save text that is no longer JSON; asked once.
    save_broken: bool,
    /// Why the last save failed.
    error: Option<SharedString>,
    dialog: Option<DialogId>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ValueEditorEvent> for ValueEditor {}

/// Tints the line where the JSON breaks.
#[derive(Default)]
struct ErrorRow(Cell<Option<usize>>);

impl LineDecorationProvider for ErrorRow {
    fn line_decorations(&self, _: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        self.0
            .get()
            .map(|row| LineDecoration::new(row).with_background(cx.theme().danger.opacity(0.16)))
            .into_iter()
            .collect()
    }
}

impl ValueEditor {
    /// Opens the dialog and gives its editor the keyboard.
    pub fn open(value: OpenValue, window: &mut Window, cx: &mut App) -> Entity<Self> {
        let this = cx.new(|cx| Self::new(value, window, cx));
        let content = this.clone();
        let first_build = Cell::new(true);
        let id = window.open_dialog(cx, move |surface, window, cx| {
            if first_build.replace(false) {
                let editor = content.read(cx).editor.clone();
                editor.update(cx, |editor, cx| editor.focus(window, cx));
            }
            let viewport = window.viewport_size();
            let closing = content.clone();
            surface
                .w(viewport.width * WINDOW_SHARE)
                .p_0()
                .close_button(false)
                .on_ok(|_, _, _| false)
                // Escape and a click outside.
                .on_cancel(move |_, window, cx| {
                    closing.update(cx, |this, cx| this.may_close(window, cx))
                })
                .child(
                    div()
                        .h(viewport.height * WINDOW_SHARE)
                        .child(content.clone()),
                )
        });
        this.update(cx, |this, _| this.dialog = Some(id));
        this
    }

    fn new(value: OpenValue, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let stored = Stored::new(value.text, value.json);
        let wrap = !stored.is_json();
        let error_row = Rc::new(ErrorRow::default());
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(if stored.is_json() { "json" } else { "text" })
                .folding(false)
                .indent_guides(false)
                .active_line_only_when_focused(true)
                .soft_wrap(wrap)
                .auto_close(stored.is_json())
                .smart_indent(stored.is_json())
                .placeholder(value.placeholder)
                .default_value(stored.shown().to_owned())
        });
        let error_mark = editor.update(cx, |editor, cx| {
            editor.create_line_decorations_collection(error_row.clone(), cx);
            editor.set_gutter_decorations_width(px(3.), cx);
            if let Some(typed) = value.typed {
                editor.replace_all(typed, window, cx);
            }
            editor.create_gutter_decorations_collection(Vec::new(), cx)
        });
        let subscriptions = vec![
            cx.observe(&editor, |_, _, cx| cx.notify()),
            cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.read_text(cx);
                }
            }),
        ];
        let reading = stored.read(&editor.read(cx).text().to_string());
        let mut this = Self {
            title: value.title,
            subtitle: value.subtitle,
            production: value.production,
            stored,
            access: value.access,
            editor,
            reading,
            error_row,
            error_mark,
            wrap,
            saving: false,
            save_broken: false,
            error: None,
            dialog: None,
            _subscriptions: subscriptions,
        };
        this.mark_error(cx);
        this
    }

    /// The caller wrote the text: the dialog closes.
    pub fn saved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.saving = false;
        self.close(window, cx);
    }

    /// The caller could not write the text: the dialog stays open with it.
    pub fn failed(&mut self, error: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.saving = false;
        self.error = Some(error.into());
        cx.notify();
    }

    fn text(&self, cx: &App) -> String {
        self.editor.read(cx).text().to_string()
    }

    fn editable(&self) -> bool {
        self.access == Access::Edit
    }

    fn read_text(&mut self, cx: &mut Context<Self>) {
        self.reading = self.stored.read(&self.text(cx));
        self.mark_error(cx);
        cx.notify();
    }

    fn mark_error(&mut self, cx: &mut Context<Self>) {
        let row = self.reading.error().map(|error| error.line - 1);
        self.error_row.0.set(row);
        let mark = row.map(|row| {
            let text = self.editor.read(cx).text();
            let line = text.line_start_offset(row)..text.line_end_offset(row);
            GutterDecoration::new(line).with_color(Palette::of(cx).danger)
        });
        self.error_mark.set(mark.into_iter().collect(), cx);
    }

    fn relayout(
        &mut self,
        layout: fn(&str) -> Result<String, json::JsonError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(text) = self.stored.relayout(&self.text(cx), layout) {
            self.editor
                .update(cx, |editor, cx| editor.replace_all(text, window, cx));
        }
    }

    fn toggle_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wrap = !self.wrap;
        self.editor
            .update(cx, |editor, cx| editor.set_soft_wrap(self.wrap, window, cx));
        cx.notify();
    }

    /// Goes back to the value as it was opened. The editor's Undo brings the
    /// edit back.
    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.stored.shown().to_owned();
        self.editor.update(cx, |editor, cx| {
            editor.replace_all(text, window, cx);
            editor.focus(window, cx);
        });
        self.error = None;
        cx.notify();
    }

    fn can_save(&self) -> bool {
        self.editable() && !self.saving && self.reading.changed_lines > 0
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_save() {
            return;
        }
        if let Some(error) = self.reading.error()
            && self.stored.was_valid_json()
            && !self.save_broken
        {
            let this = cx.entity().downgrade();
            let text = Discard {
                title: "This is no longer valid JSON. Save anyway?".into(),
                detail: error_text(error).into(),
                action: "Save anyway",
            };
            discard::confirm(text, window, cx, move |_, cx| {
                this.update(cx, |this, cx| {
                    this.save_broken = true;
                    this.write(this.stored.to_store(&this.text(cx)), cx);
                })
                .ok();
            });
            return;
        }
        self.write(self.stored.to_store(&self.text(cx)), cx);
    }

    fn save_formatted(&mut self, cx: &mut Context<Self>) {
        if let Ok(text) = self.stored.to_store_formatted(&self.text(cx)) {
            self.write(text, cx);
        }
    }

    fn write(&mut self, text: String, cx: &mut Context<Self>) {
        self.saving = true;
        self.error = None;
        cx.emit(ValueEditorEvent::Save(text));
        cx.notify();
    }

    /// Whether closing loses nothing. When it would, this asks first.
    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.reading.changed_lines == 0 || !self.editable() {
            return true;
        }
        let this = cx.entity().downgrade();
        let text = Discard {
            title: format!("Discard {}?", changed(self.reading.changed_lines)).into(),
            detail: format!("The edit to {} is not saved.", self.title).into(),
            action: "Discard and close",
        };
        discard::confirm(text, window, cx, move |window, cx| {
            this.update(cx, |this, cx| this.close(window, cx)).ok();
        });
        false
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.dialog.take() {
            window.close_dialog_by_id(id, cx);
        }
    }

    fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.may_close(window, cx) {
            self.close(window, cx);
        }
    }

    fn go_to_error(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(error) = self.reading.error() else {
            return;
        };
        let position = Position::new(error.line as u32 - 1, error.column as u32 - 1);
        self.editor.update(cx, |editor, cx| {
            editor.set_cursor_position(position, window, cx)
        });
    }
}

/// `Line 11, column 46: a comma is missing before "Price"`
fn error_text(error: &json::JsonError) -> String {
    format!(
        "Line {}, column {}: {}",
        error.line, error.column, error.message
    )
}

/// `1 line`, `2 lines`
fn changed(lines: usize) -> String {
    format!(
        "{lines} changed {}",
        if lines == 1 { "line" } else { "lines" }
    )
}

/// A toolbar button that is lit while its state holds.
fn toggle(id: &'static str, label: &'static str, on: bool, palette: &Palette) -> Button {
    let accent = palette.accent;
    Button::new(id)
        .outline()
        .small()
        .label(label)
        .selected(on)
        .when(on, |button| {
            button
                .text_color(accent)
                .border_color(accent.opacity(0.6))
                .bg(accent.opacity(0.14))
        })
}

impl Render for ValueEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        v_flex()
            .id("value-editor")
            .test_support()
            .aria_label(self.title.clone())
            .key_context(CONTEXT)
            .on_action(cx.listener(|this, _: &SaveValue, window, cx| this.save(window, cx)))
            .size_full()
            .text_color(palette.text)
            .text_size(px(13.))
            .child(self.render_header(&palette, cx))
            .child(self.render_toolbar(&palette, cx))
            .child(
                div().flex_1().min_h_0().child(
                    Editor::new(&self.editor)
                        .h_full()
                        .bordered(false)
                        .gutter_style(GutterStyle::default().with_gap(px(16.)))
                        .text_size(px(13.))
                        .line_height(px(20.))
                        .readonly(!self.editable() || self.saving)
                        .aria_label("Value"),
                ),
            )
            .when_some(self.error.clone(), |dialog, error| {
                dialog.child(
                    h_flex()
                        .id("value-save-error")
                        .test_support()
                        .aria_label(error.clone())
                        .flex_none()
                        .px_4()
                        .py_2()
                        .gap_2()
                        .bg(palette.danger.opacity(0.1))
                        .border_t_1()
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
                        ),
                )
            })
            .child(self.render_footer(&palette, cx))
    }
}

impl ValueEditor {
    fn render_header(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .flex_none()
            .px_4()
            .h(px(58.))
            .gap_3()
            .border_b_1()
            .border_color(palette.border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        Label::new(self.title.clone())
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text)
                            .truncate(),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Label::new(self.subtitle.clone())
                                    .text_size(px(12.))
                                    .text_color(palette.muted)
                                    .truncate(),
                            )
                            .when(self.production, |line| line.child(production_tag(palette))),
                    ),
            )
            .child(
                Label::new("Esc")
                    .text_size(px(11.))
                    .text_color(palette.muted),
            )
            .child(
                Button::new("value-dismiss")
                    .ghost()
                    .xsmall()
                    .icon(lucide("x"))
                    .tooltip("Close")
                    .accessibility_label("Close dialog")
                    .on_click(cx.listener(|this, _, window, cx| this.request_close(window, cx))),
            )
    }

    fn render_toolbar(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let reading = &self.reading;
        let document = reading.is_document();
        let json = reading.json.is_some() || self.stored.is_json();
        let position = self.editor.read(cx).cursor_position();
        let mut place = vec![
            format!(
                "Ln {}, Col {}",
                thousands(position.line as u64 + 1),
                thousands(position.character as u64 + 1)
            ),
            format!(
                "{} {}",
                thousands(reading.lines as u64),
                if reading.lines == 1 { "line" } else { "lines" }
            ),
        ];
        match reading.line_ends {
            LineEnds::Lf => {}
            LineEnds::Crlf => place.push("CRLF".into()),
            LineEnds::Mixed => place.push("Mixed line ends".into()),
        }
        place.push(format!(
            "{} {}",
            thousands(reading.bytes as u64),
            if reading.bytes == 1 { "byte" } else { "bytes" }
        ));
        let place = SharedString::from(place.join("  ·  "));

        h_flex()
            .flex_none()
            .px_4()
            .h(px(42.))
            .gap_2()
            .border_b_1()
            .border_color(palette.border)
            .when(!self.editable(), |bar| {
                bar.child(
                    div()
                        .id("value-read-only")
                        .test_support()
                        .aria_label("Read only")
                        .flex_none()
                        .px_2()
                        .py(px(3.))
                        .rounded(px(4.))
                        .bg(palette.elevated)
                        .child(Label::new("Read only").text_size(px(12.))),
                )
            })
            .children(reading.json.as_ref().map(|json| {
                let (text, color) = match json {
                    Ok(_) => ("Valid JSON".to_owned(), palette.success),
                    Err(error) => (error_text(error), palette.danger),
                };
                h_flex()
                    .id("value-json")
                    .test_support()
                    .aria_label(text.clone())
                    .min_w_0()
                    .px_2()
                    .py(px(3.))
                    .gap_2()
                    .rounded(px(4.))
                    .bg(color.opacity(0.14))
                    .child(div().flex_none().size(px(6.)).rounded_full().bg(color))
                    .child(
                        Label::new(text)
                            .text_size(px(12.))
                            .text_color(color)
                            .truncate(),
                    )
                    .when(json.is_err(), |chip| {
                        chip.cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.go_to_error(window, cx);
                            }))
                    })
            }))
            .when(json, |bar| {
                bar.child(
                    toggle("value-format", "Format", reading.formatted, palette)
                        .disabled(!document)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.relayout(json::format, window, cx)
                        })),
                )
                .child(
                    toggle("value-minify", "Minify", reading.is_minified(), palette)
                        .disabled(!document)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.relayout(json::minify, window, cx)
                        })),
                )
            })
            .child(
                toggle("value-wrap", "Wrap lines", self.wrap, palette)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_wrap(window, cx))),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("value-place")
                    .test_support()
                    .aria_label(place.clone())
                    .flex_none()
                    .child(
                        Label::new(place)
                            .text_size(px(12.))
                            .text_color(palette.muted),
                    ),
            )
    }

    fn render_footer(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let changed_lines = self.reading.changed_lines;
        let (state, color) = match &self.access {
            Access::ReadOnly(reason) => (reason.clone(), palette.muted),
            Access::Edit if changed_lines == 0 => ("No changes".into(), palette.muted),
            Access::Edit => (
                format!(
                    "{} {} changed",
                    thousands(changed_lines as u64),
                    if changed_lines == 1 { "line" } else { "lines" }
                )
                .into(),
                palette.accent,
            ),
        };
        let footer = h_flex()
            .flex_none()
            .px_4()
            .h(px(54.))
            .gap_2()
            .border_t_1()
            .border_color(palette.border)
            .child(
                div()
                    .id("value-state")
                    .test_support()
                    .aria_label(state.clone())
                    .flex_1()
                    .min_w_0()
                    .child(Label::new(state).text_color(color).truncate()),
            );
        let close = Button::new("value-close")
            .outline()
            .small()
            .label("Close")
            .on_click(cx.listener(|this, _, window, cx| this.request_close(window, cx)));
        if !self.editable() {
            return footer
                .child(
                    Button::new("value-copy")
                        .outline()
                        .small()
                        .label("Copy")
                        .tooltip("Copy the value as stored")
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                this.stored.raw().to_owned(),
                            ));
                        })),
                )
                .child(close);
        }
        let save_keys =
            Command::format_chord(&[Key::Primary, Key::Literal("S")], Platform::current());
        footer
            .child(if changed_lines == 0 {
                close
            } else {
                Button::new("value-discard")
                    .outline()
                    .small()
                    .label("Discard")
                    .disabled(self.saving)
                    .on_click(cx.listener(|this, _, window, cx| this.discard(window, cx)))
            })
            .when(
                self.reading.json.is_some() || self.stored.is_json(),
                |footer| {
                    footer.child(
                        Button::new("value-save-formatted")
                            .outline()
                            .small()
                            .label("Save formatted")
                            .disabled(self.saving || !self.reading.can_save_formatted)
                            .on_click(cx.listener(|this, _, _, cx| this.save_formatted(cx))),
                    )
                },
            )
            .child(
                Button::new("value-save")
                    .primary()
                    .small()
                    .label(if self.saving { "Saving…" } else { "Save" })
                    .accessibility_label("Save")
                    .child(div().text_size(px(12.)).opacity(0.7).child(save_keys))
                    .disabled(!self.can_save())
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            )
    }
}
