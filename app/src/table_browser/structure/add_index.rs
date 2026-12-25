//! The Add index card above the Indexes list: a name, the columns in the
//! order they are picked, and Unique. "Add to changes" turns it into a
//! draft card; nothing runs until Review SQL.

use gpui_kit::component::{
    Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    v_flex,
};
use gpui_kit::*;
use krust_core::sql::ddl::draft::ColumnKey;

use super::words::new_name;
use crate::theme::Palette;

/// What the card asks of the Structure view.
pub enum AddIndexEvent {
    Add {
        name: String,
        columns: Vec<ColumnKey>,
        unique: bool,
    },
    Cancel,
}

pub struct AddIndex {
    table: String,
    /// The columns to pick from, in list order, with their names now.
    offered: Vec<(ColumnKey, String)>,
    /// The picked columns, in the order they were picked.
    picked: Vec<ColumnKey>,
    unique: bool,
    name: Entity<InputState>,
    /// The name the card made up last; a name the user typed stays.
    made_up: String,
    _typing: Subscription,
}

impl EventEmitter<AddIndexEvent> for AddIndex {}

impl AddIndex {
    pub fn new(
        table: String,
        offered: Vec<(ColumnKey, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Index name"));
        let typing = cx.subscribe(&name, |_, _, _: &InputEvent, cx| cx.notify());
        Self {
            table,
            offered,
            picked: Vec::new(),
            unique: false,
            name,
            made_up: String::new(),
            _typing: typing,
        }
    }

    fn toggle(&mut self, column: &ColumnKey, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.picked.iter().position(|picked| picked == column) {
            self.picked.remove(at);
        } else {
            self.picked.push(column.clone());
        }
        self.rename(window, cx);
    }

    /// Names the index after its table and columns, unless the user typed a
    /// name of their own.
    fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.name.read(cx).value().to_string();
        if !current.is_empty() && current != self.made_up {
            return;
        }
        let made_up = if self.picked.is_empty() {
            String::new()
        } else {
            let mut parts = vec![self.table.as_str()];
            parts.extend(self.picked.iter().filter_map(|picked| {
                let (_, name) = self.offered.iter().find(|(key, _)| key == picked)?;
                Some(name.as_str())
            }));
            parts.push(if self.unique { "key" } else { "idx" });
            new_name(&parts)
        };
        self.made_up = made_up.clone();
        self.name
            .update(cx, |input, cx| input.set_value(made_up, window, cx));
        cx.notify();
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() || self.picked.is_empty() {
            return;
        }
        cx.emit(AddIndexEvent::Add {
            name,
            columns: self.picked.clone(),
            unique: self.unique,
        });
    }
}

impl Render for AddIndex {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let ready = !self.picked.is_empty() && !self.name.read(cx).value().trim().is_empty();
        let this = cx.entity().downgrade();
        let field = |label: &'static str| {
            div()
                .w(px(110.))
                .flex_none()
                .text_color(palette.muted)
                .child(Label::new(label).id(label).text_color(palette.muted))
        };
        v_flex()
            .id("structure-index-card")
            .test_support()
            .m_2()
            .p_3()
            .gap_2()
            .rounded(px(6.))
            .border_1()
            .border_color(palette.accent.opacity(0.6))
            .bg(palette.elevated)
            .child(
                Label::new("New index")
                    .text_color(palette.text)
                    .font_weight(FontWeight::MEDIUM),
            )
            .child(
                h_flex().gap_2().child(field("Name")).child(
                    div()
                        .w(px(320.))
                        .child(Input::new(&self.name).id("structure-index-name").small()),
                ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(field("Columns"))
                    .child(
                        h_flex()
                            .id("structure-index-columns")
                            .flex_1()
                            .flex_wrap()
                            .gap_1()
                            .max_h(px(96.))
                            .overflow_y_scroll()
                            .children(self.offered.iter().enumerate().map(|(i, (key, column))| {
                                let order = self.picked.iter().position(|picked| picked == key);
                                let key = key.clone();
                                Button::new(("structure-index-column", i))
                                    .ghost()
                                    .xsmall()
                                    .label(match order {
                                        Some(order) => format!("{}. {column}", order + 1),
                                        None => column.clone(),
                                    })
                                    .selected(order.is_some())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.toggle(&key, window, cx)
                                    }))
                            })),
                    ),
            )
            .child(
                h_flex().gap_2().child(field("")).child(
                    Checkbox::new("structure-index-unique")
                        .checked(self.unique)
                        .label("Unique")
                        .on_click(move |checked, window, cx| {
                            let checked = *checked;
                            this.update(cx, |this, cx| {
                                this.unique = checked;
                                this.rename(window, cx);
                            })
                            .ok();
                        }),
                ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("structure-index-cancel")
                            .ghost()
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(AddIndexEvent::Cancel))),
                    )
                    .child(
                        Button::new("structure-index-add")
                            .primary()
                            .small()
                            .label("Add to changes")
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, _, cx| this.add(cx))),
                    ),
            )
    }
}
