//! The Add index popover: the columns as numbered chips in index order, a
//! search that adds the next one, a name, and `UNIQUE`. "Add index" drafts
//! it; nothing runs until Review SQL.

use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::sql::ddl::draft::ColumnKey;

use super::{
    pick_list::{PickEvent, PickList, PickOption},
    words::index_name,
};
use crate::theme::{Palette, lucide};

actions!(add_index, [RemoveLast]);

pub fn init(cx: &mut App) {
    cx.bind_keys([KeyBinding::new(
        "backspace",
        RemoveLast,
        Some("AddIndex > PickList > Input"),
    )]);
}

/// What the popover asks of the Structure view.
pub enum AddIndexEvent {
    Add {
        name: String,
        columns: Vec<ColumnKey>,
        unique: bool,
    },
    Close,
}

/// A column the index can hold.
#[derive(Clone)]
pub struct Offered {
    pub key: ColumnKey,
    /// Its name now.
    pub name: String,
    pub data_type: String,
}

pub struct AddIndex {
    table: String,
    /// The names that the table's indexes have.
    taken: Vec<String>,
    /// The columns to pick from, in list order.
    offered: Vec<Offered>,
    /// The picked columns, in index order.
    picked: Vec<ColumnKey>,
    unique: bool,
    columns: Entity<PickList<ColumnKey>>,
    name: Entity<InputState>,
    /// The name made up last; a name the user typed stays.
    made_up: String,
    focus_handle: FocusHandle,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<AddIndexEvent> for AddIndex {}

impl AddIndex {
    /// Starts with `first` in the index, if there is one.
    pub fn new(
        table: String,
        taken: Vec<String>,
        offered: Vec<Offered>,
        first: Option<ColumnKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Index name"));
        let columns: Entity<PickList<ColumnKey>> = cx.new(|cx| {
            PickList::new("structure-index-columns", "Columns", Vec::new(), cx)
                .searchable("Search columns", window, cx)
                .max_rows(6)
                .in_form()
        });
        let subscriptions = [
            cx.subscribe_in(
                &name,
                window,
                |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::PressEnter { .. } => this.add(cx),
                    _ => cx.notify(),
                },
            ),
            cx.subscribe_in(&columns, window, |this, _, event, window, cx| match event {
                PickEvent::Picked(column) => {
                    this.picked.push(column.clone());
                    this.changed(window, cx);
                }
                PickEvent::Typed(_) => {}
                PickEvent::Close => cx.emit(AddIndexEvent::Close),
            }),
        ];
        let mut card = Self {
            table,
            taken,
            offered,
            picked: first.into_iter().collect(),
            unique: false,
            columns,
            name,
            made_up: String::new(),
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        card.changed(window, cx);
        card
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.columns
            .update(cx, |columns, cx| columns.focus(window, cx));
    }

    /// The height the column list may take.
    pub fn set_room(&mut self, room: Pixels, cx: &mut App) {
        // The chips, the name and the button.
        const REST: Pixels = px(150.);
        self.columns
            .update(cx, |columns, _| columns.set_room(room - REST));
    }

    fn remove(&mut self, column: &ColumnKey, window: &mut Window, cx: &mut Context<Self>) {
        self.picked.retain(|picked| picked != column);
        self.changed(window, cx);
        self.focus(window, cx);
    }

    /// Offers the columns that are left, and names the index again.
    fn changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let left = self.offered.iter();
        let left = left
            .filter(|offered| !self.picked.contains(&offered.key))
            .map(|offered| {
                PickOption::new(offered.name.clone(), offered.key.clone())
                    .note(offered.data_type.clone(), false)
            })
            .collect();
        self.columns.update(cx, |columns, cx| {
            columns.clear(window, cx);
            columns.set_options(left, cx);
        });
        self.rename(window, cx);
    }

    fn name_of(&self, column: &ColumnKey) -> &str {
        self.offered
            .iter()
            .find(|offered| &offered.key == column)
            .map_or("", |offered| offered.name.as_str())
    }

    /// Names the index after its table and columns, unless the user typed a
    /// name of their own.
    fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let current = self.name.read(cx).value().to_string();
        if !current.is_empty() && current != self.made_up {
            return;
        }
        let made_up = if self.picked.is_empty() {
            String::new()
        } else {
            let columns = self.picked.iter().map(|picked| self.name_of(picked));
            let columns: Vec<&str> = columns.collect();
            index_name(&self.table, &columns, self.unique, &self.taken)
        };
        self.made_up = made_up.clone();
        self.name
            .update(cx, |input, cx| input.set_value(made_up, window, cx));
    }

    fn ready(&self, cx: &App) -> bool {
        !self.picked.is_empty() && !self.name.read(cx).value().trim().is_empty()
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        if self.ready(cx) {
            cx.emit(AddIndexEvent::Add {
                name: self.name.read(cx).value().trim().to_owned(),
                columns: self.picked.clone(),
                unique: self.unique,
            });
        }
    }

    /// Backspace in the empty search box takes the last column out.
    fn remove_last(&mut self, _: &RemoveLast, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.picked.last().cloned();
        match last.filter(|_| self.columns.read(cx).typed(cx).is_empty()) {
            Some(last) => self.remove(&last, window, cx),
            None => cx.propagate(),
        }
    }

    fn render_chip(
        &self,
        at: usize,
        column: &ColumnKey,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let name = self.name_of(column).to_owned();
        let column = column.clone();
        h_flex()
            .id(("structure-index-chip", at))
            .test_support()
            .role(Role::ListItem)
            .aria_label(SharedString::from(format!("{} {name}", at + 1)))
            .h(px(24.))
            .max_w_full()
            .pl_2()
            .pr(px(2.))
            .gap(px(6.))
            .rounded(px(4.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.elevated)
            .child(
                div()
                    .flex_none()
                    .text_color(palette.muted)
                    .child((at + 1).to_string()),
            )
            .child(div().min_w_0().truncate().child(name.clone()))
            .child(
                Button::new(("structure-index-chip-remove", at))
                    .ghost()
                    .xsmall()
                    .icon(lucide("x"))
                    .accessibility_label(format!("Remove {name}"))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.remove(&column, window, cx)),
                    ),
            )
    }
}

impl Render for AddIndex {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let ready = self.ready(cx);
        let this = cx.entity().downgrade();
        let chips: Vec<AnyElement> = self
            .picked
            .iter()
            .enumerate()
            .map(|(at, column)| {
                self.render_chip(at, column, &palette, cx)
                    .into_any_element()
            })
            .collect();
        let card = v_flex()
            .id("structure-index-card")
            .test_support()
            .role(Role::Dialog)
            .aria_label("New index")
            .key_context("AddIndex")
            .on_action(cx.listener(Self::remove_last))
            .w_full()
            .gap_2()
            .when(!chips.is_empty(), |card| {
                card.child(h_flex().flex_wrap().gap_1().children(chips))
            })
            .child(self.columns.clone())
            .child(Input::new(&self.name).id("structure-index-name").small())
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        Checkbox::new("structure-index-unique")
                            .checked(self.unique)
                            .label("UNIQUE")
                            .on_click(move |checked, window, cx| {
                                let checked = *checked;
                                this.update(cx, |this, cx| {
                                    this.unique = checked;
                                    this.rename(window, cx);
                                })
                                .ok();
                            }),
                    )
                    .child(
                        Button::new("structure-index-add")
                            .primary()
                            .small()
                            .label("Add index")
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, _, cx| this.add(cx))),
                    ),
            );
        div()
            .child(card)
            .focus_trap("structure-index-trap", &self.focus_handle)
    }
}
