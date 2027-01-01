//! The row of condition chips under a table's toolbar, and the popover that
//! edits one condition.

use gpui_kit::base::ElementExt as _;
use gpui_kit::component::{
    ActiveTheme as _, IndexPath, Selectable as _, Sizable as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    searchable_list::SearchableListItem,
    select::{SearchableVec, Select, SelectEvent, SelectState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::{
    model::{Column, ColumnKind},
    sql::{browse::OpKind, edit::Shape},
};

use super::filters::{Chain, Condition, Conditions, Joiner, Term, op_for_new_column};
use crate::theme::{Palette, lucide};

actions!(filter_bar, [ApplyCondition, CloseCondition]);

const CONTEXT: &str = "ConditionEditor";
const CHIP_HEIGHT: Pixels = px(24.);
/// A longer value is cut in its chip; the tooltip shows it whole.
const VALUE_WIDTH: Pixels = px(280.);
const LONG_VALUE: usize = 32;

pub(super) fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("enter", ApplyCondition, Some(CONTEXT)),
        KeyBinding::new("escape", CloseCondition, Some(CONTEXT)),
        // An input has its own Escape.
        KeyBinding::new("escape", CloseCondition, Some("ConditionEditor > Input")),
    ]);
}

pub(super) enum FilterBarEvent {
    /// Other rows pass now.
    Changed,
    /// The bar no longer needs the keyboard.
    Released,
}

pub(super) struct FilterBar {
    columns: Vec<Column>,
    conditions: Conditions,
    editor: Option<ConditionEditor>,
    /// The chip whose right-click menu is open.
    menu: Option<(usize, Subscription)>,
    /// The Filter button on screen.
    button: Bounds<Pixels>,
    /// The chip, or "Add", that the editor hangs under, on screen.
    anchor: Bounds<Pixels>,
}

impl EventEmitter<FilterBarEvent> for FilterBar {}

/// The popover that edits one condition.
struct ConditionEditor {
    /// The chip it changes; `None` for a new condition.
    chip: Option<usize>,
    /// Column index.
    column: usize,
    column_select: Entity<SelectState<SearchableVec<ColumnOption>>>,
    op: OpKind,
    op_select: Entity<SelectState<SearchableVec<OpOption>>>,
    /// What the two lists hand out as their focus while closed.
    triggers: [FocusHandle; 2],
    value: Entity<InputState>,
    focus_handle: FocusHandle,
    _subscriptions: [Subscription; 2],
}

impl ConditionEditor {
    /// Whether one of the two lists is open.
    fn choosing(&self, cx: &App) -> bool {
        let handles = [
            self.column_select.focus_handle(cx),
            self.op_select.focus_handle(cx),
        ];
        handles != self.triggers
    }

    /// Gives the keyboard to the value, or to the popover when the operator
    /// takes none, so Enter applies either way.
    fn focus_value(&self, window: &mut Window, cx: &mut App) {
        if self.op.takes_value() {
            self.value.update(cx, |value, cx| {
                value.focus(window, cx);
                value.select_all(window, cx);
            });
        } else {
            window.focus(&self.focus_handle, cx);
        }
    }
}

/// A column in the column list; it picks its index.
#[derive(Clone)]
struct ColumnOption {
    index: usize,
    name: SharedString,
}

impl SearchableListItem for ColumnOption {
    type Value = usize;

    fn title(&self) -> SharedString {
        self.name.clone()
    }

    fn value(&self) -> &usize {
        &self.index
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div()
            .id(("filter-column-option", self.index))
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(self.name.clone())
            .child(self.name.clone())
    }
}

/// An operator in the operator list, searchable by label or SQL keyword
/// (`LIKE`, `IS NULL`, `>=`, `!=`).
#[derive(Clone)]
struct OpOption {
    op: OpKind,
}

fn op_search_terms(op: OpKind) -> &'static [&'static str] {
    match op {
        OpKind::Eq => &["=", "eq", "equals"],
        OpKind::Ne => &["≠", "!=", "<>", "ne", "not equal"],
        OpKind::Lt => &["<", "lt", "less"],
        OpKind::Le => &["≤", "<=", "le", "less or equal"],
        OpKind::Gt => &[">", "gt", "greater"],
        OpKind::Ge => &["≥", ">=", "ge", "greater or equal"],
        OpKind::Contains => &["contains", "like", "ilike"],
        OpKind::StartsWith => &["starts with", "like", "prefix"],
        OpKind::EndsWith => &["ends with", "like", "suffix"],
        OpKind::In => &["is one of", "in"],
        OpKind::IsNull => &["is null", "null"],
        OpKind::IsNotNull => &["is not null", "not null"],
    }
}

fn op_options_for_kind(kind: ColumnKind) -> Vec<OpOption> {
    OpKind::for_kind(kind)
        .iter()
        .copied()
        .map(|op| OpOption { op })
        .collect()
}

impl SearchableListItem for OpOption {
    type Value = OpKind;

    fn title(&self) -> SharedString {
        self.op.label().into()
    }

    fn value(&self) -> &OpKind {
        &self.op
    }

    fn matches(&self, query: &str) -> bool {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        self.op.label().to_lowercase().contains(&q)
            || op_search_terms(self.op)
                .iter()
                .any(|term| term.contains(&q))
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div()
            .id(SharedString::from(format!(
                "filter-op-option:{}",
                self.op.label()
            )))
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(self.op.label())
            .child(self.op.label())
    }
}

/// The operators of `kind`, and the place of `op` among them.
fn op_items(kind: ColumnKind, op: OpKind) -> (SearchableVec<OpOption>, Option<IndexPath>) {
    let options = op_options_for_kind(kind);
    let at = options.iter().position(|option| option.op == op);
    (
        SearchableVec::new(options),
        at.map(|row| IndexPath::default().row(row)),
    )
}

impl FilterBar {
    pub fn new(columns: Vec<Column>) -> Self {
        Self {
            columns,
            conditions: Conditions::default(),
            editor: None,
            menu: None,
            button: Bounds::default(),
            anchor: Bounds::default(),
        }
    }

    /// The table has `columns` now, in `shape`. The conditions follow their
    /// columns; the ones on a column that is gone go.
    pub fn take_in(&mut self, columns: Vec<Column>, shape: &Shape, cx: &mut Context<Self>) {
        if self.columns == columns && shape.moved.is_empty() {
            return;
        }
        let kind = |columns: &[Column], name: &str| {
            let column = columns.iter().find(|column| column.name == name);
            column.map(|column| column.kind)
        };
        for chip in (0..self.conditions.len()).rev() {
            let Some(mut condition) = self.conditions.get(chip).cloned() else {
                continue;
            };
            let from = kind(&self.columns, &condition.column);
            let now = shape.now(&condition.column).map(str::to_owned);
            let to = now.as_deref().and_then(|now| kind(&columns, now));
            match (now, from, to) {
                (Some(now), Some(from), Some(to)) => {
                    condition.column = now;
                    if from != to {
                        condition.op = op_for_new_column(condition.op, from, to);
                    }
                    self.conditions.change(chip, condition);
                }
                _ => self.conditions.remove(chip),
            }
        }
        self.columns = columns;
        self.editor = None;
        self.menu = None;
        cx.notify();
    }

    pub fn conditions(&self) -> &Conditions {
        &self.conditions
    }

    /// Runs one change of the conditions and shows its rows.
    fn edit(&mut self, change: impl FnOnce(&mut Conditions), cx: &mut Context<Self>) {
        self.editor = None;
        let before = self.conditions.clone();
        change(&mut self.conditions);
        if self.conditions != before {
            cx.emit(FilterBarEvent::Changed);
        }
        cx.notify();
    }

    /// Opens the editor on `chip`, or on a new condition.
    fn open_editor(&mut self, chip: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let condition = chip.and_then(|chip| self.conditions.get(chip)).cloned();
        // A new condition starts on the column of the last one.
        let last = self.conditions.len().checked_sub(1);
        let named = condition
            .as_ref()
            .or_else(|| last.and_then(|last| self.conditions.get(last)));
        let column = named
            .and_then(|named| self.columns.iter().position(|c| c.name == named.column))
            .unwrap_or(0);
        let kind = self.columns[column].kind;
        let (op, text) = condition.map_or_else(
            || (OpKind::for_kind(kind)[0], String::new()),
            |condition| (condition.op, condition.value),
        );

        let value = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("value")
                .default_value(text)
        });
        let names = self.columns.iter().enumerate();
        let options = names
            .map(|(index, column)| ColumnOption {
                index,
                name: column.name.clone().into(),
            })
            .collect::<Vec<_>>();
        let column_select = cx.new(|cx| {
            let at = Some(IndexPath::default().row(column));
            SelectState::new(SearchableVec::new(options), at, window, cx).searchable(true)
        });
        let (ops, at) = op_items(kind, op);
        let op_select = cx.new(|cx| SelectState::new(ops, at, window, cx).searchable(true));
        let subscriptions = [
            cx.subscribe_in(&column_select, window, |this, _, event, window, cx| {
                let SelectEvent::Confirm(column) = event;
                if let Some(column) = column {
                    this.pick_column(*column, window, cx);
                }
            }),
            cx.subscribe_in(&op_select, window, |this, _, event, window, cx| {
                let SelectEvent::Confirm(op) = event;
                if let Some(op) = op {
                    this.pick_op(*op, window, cx);
                }
            }),
        ];
        let editor = ConditionEditor {
            chip,
            column,
            triggers: [column_select.focus_handle(cx), op_select.focus_handle(cx)],
            column_select,
            op,
            op_select,
            value,
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        match chip {
            Some(_) => editor.focus_value(window, cx),
            None => window.focus(&editor.triggers[0], cx),
        }
        self.editor = Some(editor);
        cx.notify();
    }

    /// A click on a chip, on "Add" or on Filter opens its editor, and a
    /// second one closes it.
    fn toggle_editor(&mut self, chip: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if self.edits(chip) {
            self.close_editor(cx);
        } else {
            self.open_editor(chip, window, cx);
        }
    }

    /// Whether the editor is open on `chip`, or on a new condition.
    fn edits(&self, chip: Option<usize>) -> bool {
        self.editor
            .as_ref()
            .is_some_and(|editor| editor.chip == chip)
    }

    fn close_editor(&mut self, cx: &mut Context<Self>) {
        self.editor = None;
        cx.emit(FilterBarEvent::Released);
        cx.notify();
    }

    fn pick_column(&mut self, column: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        let (from, to) = (self.columns[editor.column].kind, self.columns[column].kind);
        editor.column = column;
        editor.op = op_for_new_column(editor.op, from, to);
        let (ops, at) = op_items(to, editor.op);
        editor.op_select.update(cx, |select, cx| {
            select.set_items(ops, window, cx);
            select.set_selected_index(at, window, cx);
        });
        editor.focus_value(window, cx);
        cx.notify();
    }

    /// An operator without a value leaves nothing to type, so it applies.
    fn pick_op(&mut self, op: OpKind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        editor.op = op;
        if op.takes_value() {
            editor.focus_value(window, cx);
            cx.notify();
        } else {
            self.apply(cx);
        }
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.editor else {
            return;
        };
        let condition = Condition {
            column: self.columns[editor.column].name.clone(),
            op: editor.op,
            value: editor.value.read(cx).value().to_string(),
        };
        let chip = editor.chip;
        self.edit(
            |conditions| match chip {
                Some(chip) => conditions.change(chip, condition),
                None => conditions.add(condition),
            },
            cx,
        );
        cx.emit(FilterBarEvent::Released);
    }

    fn on_apply(&mut self, _: &ApplyCondition, _: &mut Window, cx: &mut Context<Self>) {
        // Enter in an open list picks from it.
        if self
            .editor
            .as_ref()
            .is_some_and(|editor| editor.choosing(cx))
        {
            cx.propagate();
        } else {
            self.apply(cx);
        }
    }

    fn on_close(&mut self, _: &CloseCondition, _: &mut Window, cx: &mut Context<Self>) {
        // Escape in an open list closes only the list.
        if self
            .editor
            .as_ref()
            .is_some_and(|editor| editor.choosing(cx))
        {
            cx.propagate();
        } else {
            self.close_editor(cx);
        }
    }

    /// A press outside the popover closes it, except on the open lists,
    /// which reach past it, and on the controls whose click closes it.
    fn on_press_outside(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = &self.editor else {
            return;
        };
        let toggles = event.button == MouseButton::Left
            && (self.anchor.contains(&event.position)
                || (editor.chip.is_none() && self.button.contains(&event.position)));
        if !toggles && !editor.choosing(cx) {
            let keyboard = editor.focus_handle.clone();
            self.editor = None;
            cx.notify();
            // The press gives the keyboard to what it lands on, if that
            // takes it.
            cx.defer_in(window, move |_, window, cx| {
                if keyboard.contains_focused(window, cx) {
                    cx.emit(FilterBarEvent::Released);
                }
            });
        }
    }

    /// The right-click menu of `chip`, which stays marked while it is open.
    fn chip_menu(
        &mut self,
        menu: PopupMenu,
        chip: usize,
        opened: &Entity<PopupMenu>,
        cx: &mut Context<Self>,
    ) -> PopupMenu {
        let closing = cx.subscribe(opened, |this, _, _: &DismissEvent, cx| {
            this.menu = None;
            cx.notify();
        });
        self.menu = Some((chip, closing));
        cx.notify();

        let bar = cx.entity().downgrade();
        let item = |label: &'static str, change: fn(&mut Conditions, usize)| {
            let bar = bar.clone();
            PopupMenuItem::new(label).on_click(move |_, _, cx| {
                bar.update(cx, |bar, cx| {
                    bar.edit(|conditions| change(conditions, chip), cx)
                })
                .ok();
            })
        };
        let edit = PopupMenuItem::new("Edit condition").on_click({
            let bar = bar.clone();
            move |_, window, cx| {
                bar.update(cx, |bar, cx| bar.open_editor(Some(chip), window, cx))
                    .ok();
            }
        });
        menu.item(edit)
            .item(item("Duplicate", Conditions::duplicate))
            .when(self.conditions.can_group(chip), |menu| {
                menu.item(item("Group with next", Conditions::group_with_next))
            })
            .when(self.conditions.in_group(chip), |menu| {
                menu.item(item("Ungroup", Conditions::ungroup))
            })
            .separator()
            .item(item("Remove", Conditions::remove))
    }

    /// `control`, which opens the editor of `chip`, with that editor under it
    /// while it is open.
    fn with_editor(
        &self,
        chip: Option<usize>,
        control: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let place = div().relative().child(control);
        if !self.edits(chip) {
            return place.into_any_element();
        }
        let measured = cx.entity();
        place
            .on_prepaint(move |at, _, cx| measured.update(cx, |bar, _| bar.anchor = at))
            .children(self.render_editor(cx))
            .into_any_element()
    }

    /// The Filter button of the toolbar.
    pub fn render_button(bar: &Entity<Self>, cx: &App) -> impl IntoElement {
        let accent = Palette::of(cx).accent;
        let count = bar.read(cx).conditions.len();
        let label = match count {
            0 => "Filter".to_owned(),
            count => format!("Filter {count}"),
        };
        let (clicked, measured) = (bar.clone(), bar.clone());
        div()
            .child(
                Button::new("filter-toggle")
                    .ghost()
                    .small()
                    .icon(lucide("list-filter"))
                    .label(label)
                    .when(count > 0, |button| button.text_color(accent))
                    .selected(bar.read(cx).edits(None))
                    .tooltip("Add a condition")
                    .on_click(move |_, window, cx| {
                        clicked.update(cx, |bar, cx| bar.toggle_editor(None, window, cx));
                    }),
            )
            .on_prepaint(move |at, _, cx| measured.update(cx, |bar, _| bar.button = at))
    }
}

impl Render for FilterBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.conditions.is_empty() && self.editor.is_none() {
            return Empty.into_any_element();
        }
        let palette = Palette::of(cx);
        let mut chip = 0;
        let chips = self.conditions.terms().map_or_else(Vec::new, |terms| {
            render_chain(
                terms,
                "filter-run",
                &mut chip,
                cx,
                &|term, chip, cx| match term {
                    Term::One(condition) => self.render_chip(condition, chip, cx),
                    Term::Group(group) => {
                        let first = *chip;
                        let chips =
                            render_chain(group, "filter-group-run", chip, cx, &|c, i, cx| {
                                self.render_chip(c, i, cx)
                            });
                        outline(("filter-group", first), chips, cx).into_any_element()
                    }
                },
            )
        });
        let add = Button::new("filter-add")
            .ghost()
            .small()
            .icon(lucide("plus"))
            .label("Add")
            .selected(self.edits(None))
            .on_click(cx.listener(|this, _, window, cx| this.toggle_editor(None, window, cx)));
        h_flex()
            .id("filter-bar")
            .test_support()
            .role(Role::Group)
            .aria_label("Filter")
            .flex_none()
            .items_start()
            .px_3()
            .py(px(5.))
            .gap_2()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.panel)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .min_h(px(34.))
                    .flex_wrap()
                    .gap_2()
                    .children(chips)
                    .child(self.with_editor(None, add, cx)),
            )
            .when(!self.conditions.is_empty(), |bar| {
                bar.child(
                    h_flex().h(px(34.)).flex_none().child(
                        Button::new("filter-clear")
                            .ghost()
                            .small()
                            .label("Clear")
                            .text_color(palette.muted)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.edit(|conditions| *conditions = Conditions::default(), cx);
                                cx.emit(FilterBarEvent::Released);
                            })),
                    ),
                )
            })
            .into_any_element()
    }
}

/// Draws one item of a [`Chain`], and moves the count past its chips.
type RenderItem<'a, T> = &'a dyn Fn(&T, &mut usize, &mut Context<FilterBar>) -> AnyElement;

/// The items of `chain` with their joiners, and an outline around each run
/// that needs one. `chip` counts the chips drawn so far; a joiner has the
/// number of the chip after it.
fn render_chain<T>(
    chain: &Chain<T>,
    outline_id: &'static str,
    chip: &mut usize,
    cx: &mut Context<FilterBar>,
    render: RenderItem<T>,
) -> Vec<AnyElement> {
    let mut drawn = Vec::new();
    for (at, run) in chain.runs().into_iter().enumerate() {
        if at > 0 {
            drawn.push(render_joiner(Joiner::Or, *chip, cx));
        }
        let first = *chip;
        let mut items = Vec::new();
        for (at, item) in run.items.into_iter().enumerate() {
            if at > 0 {
                items.push(render_joiner(Joiner::And, *chip, cx));
            }
            items.push(render(item, chip, cx));
        }
        if run.outlined {
            drawn.push(outline((outline_id, first), items, cx).into_any_element());
        } else {
            drawn.append(&mut items);
        }
    }
    drawn
}

/// The outline around terms that bind together.
fn outline(id: impl Into<ElementId>, items: Vec<AnyElement>, cx: &App) -> impl IntoElement {
    h_flex()
        .id(id)
        .test_support()
        .role(Role::Group)
        .aria_label("Group")
        .max_w_full()
        .min_w_0()
        .flex_wrap()
        .gap_2()
        .p(px(4.))
        .rounded(px(6.))
        .border_1()
        .border_color(Palette::of(cx).muted.opacity(0.7))
        .children(items)
}

/// `AND` or `OR` in front of `chip`; a click switches it.
fn render_joiner(joiner: Joiner, chip: usize, cx: &mut Context<FilterBar>) -> AnyElement {
    let palette = Palette::of(cx);
    let color = match joiner {
        Joiner::And => palette.text,
        Joiner::Or => palette.accent,
    };
    Button::new(("filter-joiner", chip))
        .custom(
            ButtonCustomVariant::new(cx)
                .foreground(color)
                .hover(palette.hover)
                .active(palette.elevated),
        )
        .xsmall()
        .label(joiner.label())
        .font_weight(FontWeight::SEMIBOLD)
        .tooltip(format!("Switch to {}", joiner.other().label()))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.edit(|conditions| conditions.switch(chip), cx);
        }))
        .into_any_element()
}

impl FilterBar {
    /// Draws the chip numbered `next`, and counts it.
    fn render_chip(
        &self,
        condition: &Condition,
        next: &mut usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = Palette::of(cx);
        let chip = *next;
        *next += 1;
        let name = SharedString::from(condition.chip());
        let marked =
            self.edits(Some(chip)) || self.menu.as_ref().is_some_and(|(open, _)| *open == chip);
        // The box around both buttons shows the hover.
        let plain = ButtonCustomVariant::new(cx).foreground(palette.text);
        let part = |text: SharedString| div().flex_none().text_color(palette.muted).child(text);
        let takes_value = condition.op.takes_value();
        let long = takes_value && condition.value.chars().count() > LONG_VALUE;
        let body = Button::new(("filter-chip", chip))
            .custom(plain)
            .small()
            .h_full()
            .accessibility_label(name.clone())
            .when(long, |body| body.tooltip(name.clone()))
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(part(condition.column.clone().into()))
                    .child(part(condition.op.label().into()))
                    .when(takes_value, |parts| {
                        parts.child(
                            div()
                                .max_w(VALUE_WIDTH)
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(SharedString::from(condition.value.clone())),
                        )
                    }),
            )
            .on_click(
                cx.listener(move |this, _, window, cx| this.toggle_editor(Some(chip), window, cx)),
            );
        let remove = Button::new(("filter-chip-remove", chip))
            .ghost()
            .xsmall()
            .icon(lucide("x"))
            .accessibility_label(format!("Remove {name}"))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.edit(|conditions| conditions.remove(chip), cx);
                cx.emit(FilterBarEvent::Released);
            }));
        let bar = cx.entity().downgrade();
        let shown = h_flex()
            .id(("filter-chip-box", chip))
            .h(CHIP_HEIGHT)
            .pr(px(2.))
            .rounded(px(4.))
            .border_1()
            .map(|shown| {
                if marked {
                    shown
                        .border_color(palette.accent)
                        .bg(palette.accent.opacity(0.18))
                } else {
                    shown
                        .border_color(palette.border)
                        .bg(palette.elevated)
                        .hover(|shown| shown.bg(palette.hover))
                }
            })
            .child(body)
            .child(remove)
            .context_menu(move |menu, _, cx| {
                let opened = cx.entity();
                match bar.upgrade() {
                    Some(bar) => bar.update(cx, |bar, cx| bar.chip_menu(menu, chip, &opened, cx)),
                    None => menu,
                }
            });
        self.with_editor(Some(chip), shown, cx)
    }

    fn render_editor(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        let palette = Palette::of(cx);
        // Shows what the key does, and does it for the mouse.
        let enter = Button::new("filter-apply")
            .ghost()
            .xsmall()
            .label("Enter")
            .accessibility_label("Apply")
            .text_color(palette.muted)
            .on_click(cx.listener(|this, _, _, cx| this.apply(cx)));
        let panel = h_flex()
            .id("filter-editor")
            .test_support()
            .role(Role::Dialog)
            .aria_label("Condition")
            .key_context(CONTEXT)
            .track_focus(&editor.focus_handle)
            .p_2()
            .gap_2()
            .bg(cx.theme().popover)
            .border_1()
            .border_color(palette.border)
            .rounded(px(8.))
            .shadow_lg()
            .text_size(px(13.))
            .text_color(palette.text)
            .on_action(cx.listener(Self::on_apply))
            .on_action(cx.listener(Self::on_close))
            .on_mouse_down_out(cx.listener(Self::on_press_outside))
            .child(
                div().w(px(170.)).child(
                    Select::new(&editor.column_select)
                        .id("filter-column")
                        .small()
                        .accessibility_label("Column")
                        .search_placeholder("Search columns")
                        .menu_width(px(280.))
                        .menu_max_h(px(360.)),
                ),
            )
            .child(
                div().w(px(130.)).child(
                    Select::new(&editor.op_select)
                        .id("filter-op")
                        .small()
                        .accessibility_label("Operator")
                        .search_placeholder("Search operators")
                        .menu_width(px(220.))
                        .menu_max_h(px(360.)),
                ),
            )
            .map(|panel| {
                if editor.op.takes_value() {
                    panel.child(
                        div().w(px(220.)).child(
                            Input::new(&editor.value)
                                .id("filter-value")
                                .small()
                                .suffix(enter),
                        ),
                    )
                } else {
                    panel.child(enter)
                }
            });
        let popover = deferred(
            anchored()
                .snap_to_window_with_margin(px(8.))
                .child(div().occlude().child(panel)),
        )
        .with_priority(1);
        let below = div().absolute().left_0().top_full().mt(px(4.));
        Some(below.child(popover).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    // Not a glob import: `gpui_kit::*` would shadow `#[test]`.
    use super::{OpKind, OpOption, SearchableListItem as _};

    #[test]
    fn op_option_matches_labels_and_sql_tokens() {
        let matches = |op: OpKind, query: &str| OpOption { op }.matches(query);
        assert!(matches(OpKind::Contains, "LIKE"));
        assert!(matches(OpKind::Contains, "contains"));
        assert!(matches(OpKind::IsNull, "IS NULL"));
        assert!(matches(OpKind::IsNotNull, "not null"));
        assert!(matches(OpKind::Ge, ">="));
        assert!(matches(OpKind::Le, "<="));
        assert!(matches(OpKind::Ne, "!="));
        assert!(matches(OpKind::Ne, "<>"));
        assert!(matches(OpKind::In, "IN"));
        assert!(matches(OpKind::In, "is one of"));
        assert!(!matches(OpKind::Eq, "LIKE"));
    }
}
