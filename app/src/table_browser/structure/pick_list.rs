//! A list to pick one option from, for the popovers of the Structure tab:
//! an optional search box over the options, the arrow keys, Enter and
//! Escape. With [`PickList::free`] the typed text is an option too, the
//! first one, when it matches none exactly.

use std::ops::Range;

use gpui_kit::base::{A11yDisabledExt as _, FocusTrapElement as _};
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::Palette;

actions!(pick_list, [PickUp, PickDown, PickThis, FillIn, ClosePicker]);

const ROW: Pixels = px(28.);
const TALL_ROW: Pixels = px(46.);
/// The padding, the border, and the search box with its gap.
const CHROME: Pixels = px(18.);
const SEARCH: Pixels = px(36.);

pub fn init(cx: &mut App) {
    // The search box has its own Escape, arrows, Enter and Tab.
    for context in ["PickList", "PickList > Input"] {
        cx.bind_keys([
            KeyBinding::new("up", PickUp, Some(context)),
            KeyBinding::new("down", PickDown, Some(context)),
            KeyBinding::new("enter", PickThis, Some(context)),
            KeyBinding::new("escape", ClosePicker, Some(context)),
        ]);
    }
    cx.bind_keys([KeyBinding::new("tab", FillIn, Some("FreePickList > Input"))]);
}

#[derive(Clone, Debug)]
pub struct PickOption<T> {
    pub value: T,
    pub label: SharedString,
    /// On the right, muted, unless `warns`.
    pub note: SharedString,
    pub warns: bool,
    /// A second line that says what the option does.
    pub help: Option<&'static str>,
    /// Why it cannot be picked.
    pub disabled: Option<SharedString>,
    /// What the column has now.
    pub current: bool,
    /// More text the search finds it by.
    keywords: SharedString,
}

impl<T> PickOption<T> {
    pub fn new(label: impl Into<SharedString>, value: T) -> Self {
        Self {
            value,
            label: label.into(),
            note: SharedString::default(),
            warns: false,
            help: None,
            disabled: None,
            current: false,
            keywords: SharedString::default(),
        }
    }

    pub fn note(mut self, note: impl Into<SharedString>, warns: bool) -> Self {
        self.note = note.into();
        self.warns = warns;
        self
    }

    pub fn help(mut self, help: &'static str) -> Self {
        self.help = Some(help);
        self
    }

    pub fn disabled(mut self, why: Option<&'static str>) -> Self {
        self.disabled = why.map(Into::into);
        self
    }

    pub fn keywords(mut self, keywords: impl Into<SharedString>) -> Self {
        self.keywords = keywords.into();
        self
    }

    pub fn current(mut self, current: bool) -> Self {
        self.current = current;
        self
    }

    /// The text on the right of its row.
    fn aside(&self) -> SharedString {
        match &self.disabled {
            Some(why) => why.clone(),
            None if self.current && self.note.is_empty() => "Current".into(),
            None => self.note.clone(),
        }
    }
}

pub enum PickEvent<T> {
    Picked(T),
    /// The typed text, trimmed.
    Typed(String),
    Close,
}

/// A row on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    /// `Use <text>`.
    Typed,
    Option(usize),
}

pub struct PickList<T> {
    /// Names the list, and starts the ids of its parts.
    id: &'static str,
    title: &'static str,
    search: Option<Entity<InputState>>,
    free: bool,
    mono: bool,
    count: Option<fn(usize) -> String>,
    options: Vec<PickOption<T>>,
    /// What stands under the options, such as "Reading tables…".
    status: Option<SharedString>,
    rows: Vec<Row>,
    /// The text that `rows` answers.
    searched: String,
    highlight: Option<usize>,
    /// The user moved the highlight since the text changed.
    moved: bool,
    /// The height it may take.
    room: Pixels,
    max_rows: usize,
    /// It is one control among others, so Tab leaves it.
    in_form: bool,
    focus_handle: FocusHandle,
    scroll: UniformListScrollHandle,
    _typing: Option<Subscription>,
}

impl<T: Clone + 'static> EventEmitter<PickEvent<T>> for PickList<T> {}

impl<T: Clone + 'static> PickList<T> {
    pub fn new(
        id: &'static str,
        title: &'static str,
        options: Vec<PickOption<T>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut list = Self {
            id,
            title,
            search: None,
            free: false,
            mono: false,
            count: None,
            options,
            status: None,
            rows: Vec::new(),
            searched: String::new(),
            highlight: None,
            moved: false,
            room: px(600.),
            max_rows: 9,
            in_form: false,
            focus_handle: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            _typing: None,
        };
        list.filter(cx);
        list
    }

    pub fn searchable(
        mut self,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        self._typing = Some(cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter(cx);
                this.scroll.scroll_to_item(0, ScrollStrategy::Top);
            }
        }));
        self.search = Some(search);
        self
    }

    /// Takes the typed text as an option.
    pub fn free(mut self) -> Self {
        self.free = true;
        self
    }

    /// Draws the options as code.
    pub fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    /// Says how many options match, inside the search box.
    pub fn count(mut self, count: fn(usize) -> String) -> Self {
        self.count = Some(count);
        self
    }

    pub fn max_rows(mut self, rows: usize) -> Self {
        self.max_rows = rows;
        self
    }

    /// Puts it beside other controls, which Tab goes to.
    pub fn in_form(mut self) -> Self {
        self.in_form = true;
        self
    }

    /// Replaces the options, and keeps what is typed and the option that the
    /// user moved to.
    pub fn set_options(&mut self, options: Vec<PickOption<T>>, cx: &mut Context<Self>) {
        let highlight = self.highlight.filter(|_| self.moved);
        let moved_to = match highlight.and_then(|at| self.rows.get(at)) {
            Some(Row::Option(at)) => Some(self.options[*at].label.clone()),
            _ => None,
        };
        self.options = options;
        self.filter(cx);
        let same = |row: &Row| matches!(row, Row::Option(at) if Some(&self.options[*at].label) == moved_to.as_ref());
        if let Some(at) = self.rows.iter().position(same)
            && self.can_pick(at)
        {
            self.highlight = Some(at);
            self.moved = true;
        }
    }

    pub fn set_status(&mut self, status: Option<SharedString>, cx: &mut Context<Self>) {
        self.status = status;
        cx.notify();
    }

    /// The height it may take from now on.
    pub fn set_room(&mut self, room: Pixels) {
        self.room = room;
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match &self.search {
            Some(search) => search.update(cx, |search, cx| search.focus(window, cx)),
            None => window.focus(&self.focus_handle, cx),
        }
    }

    /// Starts on the option the column has now.
    pub fn at_current(mut self) -> Self {
        let current = |row: &Row| matches!(row, Row::Option(at) if self.options[*at].current);
        if let Some(at) = self.rows.iter().position(current)
            && self.can_pick(at)
        {
            self.highlight = Some(at);
        }
        self
    }

    /// Empties the search box, for the next pick.
    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(search) = &self.search {
            search.update(cx, |search, cx| search.set_value("", window, cx));
        }
        self.filter(cx);
    }

    pub fn typed(&self, cx: &App) -> String {
        self.search
            .as_ref()
            .map(|search| search.read(cx).value().trim().to_owned())
            .unwrap_or_default()
    }

    fn filter(&mut self, cx: &mut Context<Self>) {
        let typed = self.typed(cx);
        self.rows = rows(&self.options, &typed, self.free);
        self.searched = typed;
        self.moved = false;
        self.highlight = (0..self.rows.len()).find(|at| self.can_pick(*at));
        cx.notify();
    }

    fn can_pick(&self, at: usize) -> bool {
        match self.rows.get(at) {
            Some(Row::Typed) => true,
            Some(Row::Option(option)) => self.options[*option].disabled.is_none(),
            None => false,
        }
    }

    /// Moves the highlight past the options that are off, and around the
    /// ends.
    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let len = self.rows.len();
        if len == 0 {
            return;
        }
        let from = self.highlight.unwrap_or(if down { len - 1 } else { 0 });
        let next = (1..=len)
            .map(|by| if down { from + by } else { from + len - by } % len)
            .find(|at| self.can_pick(*at));
        if let Some(next) = next {
            self.highlight = Some(next);
            self.moved = true;
            self.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// Enter: the highlighted option for the text as it is now, whose own
    /// event may still be on its way.
    fn pick_highlighted(&mut self, cx: &mut Context<Self>) {
        if self.typed(cx) != self.searched {
            self.filter(cx);
        }
        if let Some(at) = self.highlight {
            self.pick(at, cx);
        }
    }

    fn pick(&mut self, at: usize, cx: &mut Context<Self>) {
        if !self.can_pick(at) {
            return;
        }
        match self.rows[at] {
            Row::Typed => cx.emit(PickEvent::Typed(self.typed(cx))),
            Row::Option(option) => {
                let value = self.options[option].value.clone();
                cx.emit(PickEvent::Picked(value));
            }
        }
    }

    /// Puts the highlighted option into the search box, to change a part of
    /// it.
    fn fill_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(search), Some(Row::Option(option))) = (
            &self.search,
            self.highlight.and_then(|at| self.rows.get(at)),
        ) else {
            return;
        };
        let label = self.options[*option].label.clone();
        search.update(cx, |search, cx| search.set_value(label, window, cx));
        self.filter(cx);
    }

    fn row_height(&self) -> Pixels {
        if self.options.iter().any(|option| option.help.is_some()) {
            TALL_ROW
        } else {
            ROW
        }
    }

    fn render_row(
        &self,
        at: usize,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let highlighted = self.highlight == Some(at);
        let (label, use_text, aside, option) = match self.rows.get(at)? {
            Row::Typed => {
                let typed = SharedString::from(self.typed(cx));
                (typed, true, SharedString::from("Enter"), None)
            }
            Row::Option(option) => {
                let option = &self.options[*option];
                (option.label.clone(), false, option.aside(), Some(option))
            }
        };
        let off = option.is_some_and(|option| option.disabled.is_some());
        let warns = option.is_some_and(|option| option.warns);
        let help = option.and_then(|option| option.help);
        let name = match use_text {
            true => SharedString::from(format!("Use {label}")),
            false => label.clone(),
        };
        let id = match use_text {
            true => SharedString::from(format!("{}:use", self.id)),
            false => SharedString::from(format!("{}:{label}", self.id)),
        };
        let mono = cx.theme().mono_font_family.clone();
        let line = h_flex()
            .w_full()
            .gap_3()
            .child(
                h_flex()
                    .flex_1()
                    .min_w(px(60.))
                    .gap_2()
                    .when(use_text, |line| line.child("Use"))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis_middle()
                            .when(self.mono, |text| text.font_family(mono).text_size(px(12.)))
                            .child(label),
                    ),
            )
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(12.))
                    .text_color(match (warns, highlighted) {
                        (true, _) => palette.warning,
                        (false, true) => palette.text,
                        (false, false) => palette.muted,
                    })
                    .child(aside.clone()),
            );
        Some(
            v_flex()
                .id(id)
                .test_support()
                .role(Role::ListBoxOption)
                .aria_label(name)
                .when(!aside.is_empty(), |row| {
                    row.aria_description(aside.to_string())
                })
                .aria_selected(highlighted)
                .w_full()
                .h(self.row_height())
                .px(px(10.))
                .justify_center()
                .gap(px(2.))
                .rounded(px(4.))
                .text_color(if off || warns {
                    palette.muted
                } else {
                    palette.text
                })
                .when(highlighted, |row| row.bg(palette.accent.opacity(0.18)))
                .when(!highlighted && !off, |row| {
                    row.hover(|row| row.bg(palette.hover))
                })
                .child(line)
                .when_some(help, |row, help| {
                    row.child(
                        div()
                            .w_full()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(palette.muted)
                            .child(help),
                    )
                })
                .when(!off, |row| {
                    row.cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| this.pick(at, cx)))
                })
                .a11y_disabled(off)
                .into_any_element(),
        )
    }
}

impl<T: Clone + 'static> Render for PickList<T> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let matching = self
            .rows
            .iter()
            .filter(|row| matches!(row, Row::Option(_)))
            .count();
        let count = self
            .count
            .map(|count| SharedString::from(count(matching)))
            .filter(|_| self.status.is_none());
        let height = self.row_height();
        let chrome = CHROME
            + if self.search.is_some() {
                SEARCH
            } else {
                px(0.)
            };
        let fitting = ((self.room - chrome) / height).floor().max(2.) as usize;
        let len = self.rows.len();
        let rows = uniform_list(
            SharedString::from(format!("{}:rows", self.id)),
            len,
            cx.processor(move |this, visible: Range<usize>, _, cx| {
                visible
                    .filter_map(|at| this.render_row(at, &palette, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .h(height * len.min(fitting).min(self.max_rows) as f32);
        let note = match (&self.status, len) {
            (Some(status), _) => Some(status.clone()),
            (None, 0) => Some("No matches".into()),
            (None, _) => None,
        };
        let context = if self.free {
            "PickList FreePickList"
        } else {
            "PickList"
        };
        let list = v_flex()
            .id(self.id)
            .test_support()
            .role(Role::ListBox)
            .aria_label(self.title)
            .key_context(context)
            .on_action(cx.listener(|this, _: &PickUp, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &PickDown, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &PickThis, _, cx| this.pick_highlighted(cx)))
            .on_action(cx.listener(|this, _: &FillIn, window, cx| this.fill_in(window, cx)))
            .on_action(cx.listener(|_, _: &ClosePicker, _, cx| cx.emit(PickEvent::Close)))
            // The search box keeps the keyboard.
            .on_any_mouse_down(|_, window, _| window.prevent_default())
            .w_full()
            .gap_2()
            .when_some(self.search.as_ref(), |list, search| {
                list.child(
                    Input::new(search)
                        .id(SharedString::from(format!("{}:search", self.id)))
                        .small()
                        .when_some(count, |input, count| {
                            input.suffix(
                                div()
                                    .id(SharedString::from(format!("{}:count", self.id)))
                                    .test_support()
                                    .role(Role::Status)
                                    .aria_label(count.clone())
                                    .text_size(px(11.))
                                    .text_color(palette.muted)
                                    .child(count),
                            )
                        }),
                )
            })
            .when(len > 0, |list| list.child(rows))
            .when_some(note, |list, note| {
                list.child(
                    div()
                        .id(SharedString::from(format!("{}:status", self.id)))
                        .test_support()
                        .role(Role::Status)
                        .aria_label(note.clone())
                        .px(px(10.))
                        .py(px(4.))
                        .text_size(px(12.))
                        .text_color(palette.muted)
                        .child(note),
                )
            });
        // On its own, the list closes with a pick or Escape. Tab would leave
        // it open without the keyboard.
        if self.in_form {
            list.track_focus(&self.focus_handle).into_any_element()
        } else {
            list.focus_trap(self.id, &self.focus_handle)
                .into_any_element()
        }
    }
}

/// The rows for the typed text. A free list puts the closest options first,
/// after the text itself; any other keeps the order of its options.
fn rows<T>(options: &[PickOption<T>], typed: &str, free: bool) -> Vec<Row> {
    if typed.is_empty() {
        return (0..options.len()).map(Row::Option).collect();
    }
    let mut found: Vec<(Closeness, usize)> = options
        .iter()
        .enumerate()
        .filter_map(|(at, option)| Some((closeness(&option.label, &option.keywords, typed)?, at)))
        .collect();
    let exact = found.iter().any(|(close, _)| *close == Closeness::Exact);
    if free {
        found.sort_by_key(|(close, _)| *close);
    }
    let found = found.into_iter().map(|(_, at)| Row::Option(at));
    (free && !exact)
        .then_some(Row::Typed)
        .into_iter()
        .chain(found)
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Closeness {
    Exact,
    Start,
    Within,
    /// Every word of the text is in the option, whatever its length says:
    /// `int(10) unsigned` finds `bigint(20) unsigned`.
    Words,
}

fn closeness(label: &str, keywords: &str, typed: &str) -> Option<Closeness> {
    let (label, typed) = (label.to_lowercase(), typed.to_lowercase());
    if label == typed {
        return Some(Closeness::Exact);
    }
    if label.starts_with(&typed) {
        return Some(Closeness::Start);
    }
    if label.contains(&typed) {
        return Some(Closeness::Within);
    }
    let open = typed.find('(').unwrap_or(typed.len());
    let close = typed[open..].find(')').map(|at| open + at + 1);
    let outside = format!(
        "{} {}",
        &typed[..open],
        &typed[close.unwrap_or(typed.len())..]
    );
    let mut words = outside.split_whitespace().peekable();
    words.peek()?;
    let keywords = keywords.to_lowercase();
    words
        .all(|word| label.contains(word) || keywords.contains(word))
        .then_some(Closeness::Words)
}

#[cfg(test)]
mod tests {
    // Not a glob import: `gpui_kit::*` would shadow `#[test]`.
    use super::{PickOption, Row, rows};

    fn shown(options: &[PickOption<()>], typed: &str, free: bool) -> Vec<String> {
        rows(options, typed, free)
            .into_iter()
            .map(|row| match row {
                Row::Typed => format!("Use {typed}"),
                Row::Option(at) => options[at].label.to_string(),
            })
            .collect()
    }

    fn types() -> Vec<PickOption<()>> {
        [
            ("varchar(255)", "string"),
            ("int(11)", "integer"),
            ("bigint(20)", ""),
            ("tinyint(1)", "boolean bool"),
            ("int(11) unsigned", "integer"),
            ("bigint(20) unsigned", ""),
        ]
        .map(|(label, keywords)| PickOption::new(label, ()).keywords(keywords))
        .to_vec()
    }

    #[test]
    fn typed_text_that_matches_no_option_comes_first() {
        let types = types();
        assert_eq!(
            shown(&types, "int(10) unsigned", true),
            [
                "Use int(10) unsigned",
                "int(11) unsigned",
                "bigint(20) unsigned"
            ]
        );
        // The closest options follow it.
        assert_eq!(
            shown(&types, "int", true),
            [
                "Use int",
                "int(11)",
                "int(11) unsigned",
                "bigint(20)",
                "tinyint(1)",
                "bigint(20) unsigned"
            ]
        );
        // An option typed whole, in any case, is that option.
        assert_eq!(shown(&types, "VARCHAR(255)", true), ["varchar(255)"]);
        assert_eq!(shown(&types, "bool", true), ["Use bool", "tinyint(1)"]);
        assert_eq!(shown(&types, "", true).len(), types.len());
    }

    #[test]
    fn a_list_without_free_text_only_narrows() {
        let keys = [
            "public.zones.id",
            "public.shipping_zones.id",
            "crm.accounts.ref",
        ]
        .map(|label| PickOption::new(label, ()));
        assert_eq!(
            shown(&keys, "zone", false),
            ["public.zones.id", "public.shipping_zones.id"]
        );
        assert_eq!(shown(&keys, "crm ref", false), ["crm.accounts.ref"]);
        assert!(shown(&keys, "nothing", false).is_empty());
        assert!(shown(&keys, "(", false).is_empty());
    }
}
