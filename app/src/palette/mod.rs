//! Quick-open palette (`Ctrl P` / `Ctrl K`): fuzzy-filters the commands that
//! apply right now, and loaded SQL tables, views, and Redis keys across open
//! connections.

pub mod matcher;

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, WindowExt as _, h_flex,
    input::{Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveUp},
    label::Label,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub use self::matcher::{
    EntryConnection, EntryKind, MatchRank, PaletteEntry, Pick, filter_entries, match_name,
    select_after_refresh,
};
use crate::{
    commands::Platform,
    shell::production_tag,
    theme::{Palette, connection_color, lucide},
};

actions!(palette, [SelectUp, SelectDown, ConfirmSelection]);

const CONTEXT: &str = "QuickOpen";
const ROW_HEIGHT: Pixels = px(28.);
const PROMPT: &str = "Open a table or key, or run an action";
const MAX_VISIBLE_ROWS: usize = 10;

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", SelectUp, Some(CONTEXT)),
        KeyBinding::new("down", SelectDown, Some(CONTEXT)),
        KeyBinding::new("enter", ConfirmSelection, Some(CONTEXT)),
    ]);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoadingProgress {
    pub databases: usize,
    pub connections: usize,
}

impl LoadingProgress {
    pub const fn is_loading(self) -> bool {
        self.databases > 0 || self.connections > 0
    }

    pub fn footer_label(self) -> Option<String> {
        if self.databases == 1 {
            Some("Loading tables from 1 database…".into())
        } else if self.databases > 1 {
            Some(format!("Loading tables from {} databases…", self.databases))
        } else if self.connections > 0 {
            Some("Loading tables…".into())
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuickOpenEvent {
    Chose(Pick),
    Closed,
}

pub struct QuickOpen {
    focus_handle: FocusHandle,
    query_input: Entity<InputState>,
    entries: Vec<PaletteEntry>,
    matches: Vec<usize>,
    selected: Option<usize>,
    loading: LoadingProgress,
    scroll: UniformListScrollHandle,
    _query_events: Subscription,
}

impl EventEmitter<QuickOpenEvent> for QuickOpen {}

pub fn open_quick_open(
    entries: Vec<PaletteEntry>,
    loading: LoadingProgress,
    window: &mut Window,
    cx: &mut App,
) -> Entity<QuickOpen> {
    let palette = cx.new(|cx| QuickOpen::new(entries, loading, window, cx));
    let content = palette.clone();
    let on_close_palette = palette.downgrade();
    let first_build = std::cell::Cell::new(true);
    window.open_dialog(cx, move |surface, window, cx| {
        if first_build.replace(false) {
            let input = content.read(cx).query_input.clone();
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        let on_close_palette = on_close_palette.clone();
        surface
            .w(px(560.))
            .p_0()
            .close_button(false)
            .on_ok(|_, _, _| false)
            .on_close(move |_, window, cx| {
                let palette = on_close_palette.clone();
                window.defer(cx, move |_, cx| {
                    palette
                        .update(cx, |_, cx| cx.emit(QuickOpenEvent::Closed))
                        .ok();
                });
            })
            .child(content.clone())
    });
    palette
}

impl QuickOpen {
    fn new(
        entries: Vec<PaletteEntry>,
        loading: LoadingProgress,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query_input = cx.new(|cx| InputState::new(window, cx).placeholder(PROMPT));
        let query_events = cx.subscribe(&query_input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.recompute_matches(cx);
            }
        });
        let matches = filter_entries(&entries, "");
        let selected = (!matches.is_empty()).then_some(0);
        Self {
            focus_handle: cx.focus_handle(),
            query_input,
            entries,
            matches,
            selected,
            loading,
            scroll: UniformListScrollHandle::new(),
            _query_events: query_events,
        }
    }

    pub fn set_entries(
        &mut self,
        entries: Vec<PaletteEntry>,
        loading: LoadingProgress,
        cx: &mut Context<Self>,
    ) {
        let selected_pick = self
            .selected
            .and_then(|row| self.matches.get(row))
            .map(|&entry_index| self.entries[entry_index].pick.clone());
        let query = self.query_input.read(cx).value();
        self.entries = entries;
        self.loading = loading;
        self.matches = filter_entries(&self.entries, query.as_ref());
        self.selected = select_after_refresh(&self.entries, &self.matches, selected_pick.as_ref());
        if let Some(row_index) = self.selected {
            self.scroll
                .scroll_to_item(row_index, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn recompute_matches(&mut self, cx: &mut Context<Self>) {
        let query = self.query_input.read(cx).value();
        self.matches = filter_entries(&self.entries, query.as_ref());
        self.selected = (!self.matches.is_empty()).then_some(0);
        if self.selected.is_some() {
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.matches.len();
        if len == 0 {
            return;
        }
        let current = self.selected.unwrap_or(0);
        let next = (current as isize + delta).rem_euclid(len as isize) as usize;
        self.selected = Some(next);
        self.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn confirm_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row_index) = self.selected {
            self.confirm_index(row_index, window, cx);
        }
    }

    fn confirm_index(&mut self, row_index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(&entry_index) = self.matches.get(row_index) else {
            return;
        };
        let pick = self.entries[entry_index].pick.clone();
        window.close_dialog(cx);
        cx.emit(QuickOpenEvent::Chose(pick));
    }

    fn render_row(
        &self,
        row_index: usize,
        palette: &Palette,
        mono: &SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(&entry_index) = self.matches.get(row_index) else {
            return div().into_any_element();
        };
        let entry = &self.entries[entry_index];
        let selected = self.selected == Some(row_index);
        let icon_color = if selected {
            palette.accent
        } else {
            palette.muted
        };
        let mut name_label = Label::new(entry.name.clone())
            .text_size(px(13.))
            .text_color(palette.text)
            .truncate();
        if entry.uses_mono() {
            name_label = name_label.font_family(mono.clone());
        }
        let platform = Platform::current();

        h_flex()
            .id(entry.row_id())
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(entry.aria_label(platform))
            .aria_selected(selected)
            .w_full()
            .h(ROW_HEIGHT)
            .px_2()
            .gap_2()
            .items_center()
            .rounded(px(4.))
            .cursor_pointer()
            .when(selected, |row| row.bg(palette.accent.opacity(0.16)))
            .when(!selected, |row| row.hover(|row| row.bg(palette.hover)))
            .child(
                lucide(entry.icon())
                    .size(px(14.))
                    .flex_none()
                    .text_color(icon_color),
            )
            .child(div().flex_1().min_w_0().child(name_label))
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(6.))
                    .items_center()
                    .when_some(entry.connection.as_ref(), |meta, connection| {
                        meta.child(
                            div()
                                .size(px(6.))
                                .rounded_full()
                                .bg(connection_color(connection.color)),
                        )
                        .child(
                            Label::new(connection.name.clone())
                                .text_size(px(12.))
                                .text_color(palette.muted),
                        )
                        .when(connection.production, |meta| {
                            meta.child(production_tag(palette))
                        })
                    })
                    .when_some(entry.database(), |meta, database| {
                        meta.child(Label::new("·").text_size(px(11.)).text_color(palette.muted))
                            .child(
                                Label::new(database)
                                    .font_family(mono.clone())
                                    .text_size(px(12.))
                                    .text_color(palette.muted),
                            )
                    })
                    .when_some(entry.keys(platform), |meta, keys| {
                        meta.child(
                            div()
                                .px(px(6.))
                                .rounded(px(4.))
                                .bg(palette.elevated)
                                .border_1()
                                .border_color(palette.border)
                                .child(
                                    Label::new(keys)
                                        .font_family(mono.clone())
                                        .text_size(px(11.))
                                        .text_color(palette.muted),
                                ),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.confirm_index(row_index, window, cx);
            }))
            .into_any_element()
    }
}

impl Render for QuickOpen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let count = self.matches.len();
        let list_height = ROW_HEIGHT * (count.min(MAX_VISIBLE_ROWS) as f32);
        let empty_text = if self.loading.is_loading() {
            "Loading tables…"
        } else {
            "No matches"
        };
        let loading_text = self.loading.footer_label();
        let count_text = format!("{count} {}", if count == 1 { "match" } else { "matches" });

        v_flex()
            .id("quick-open")
            .test_support()
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                this.move_selection(-1, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                this.move_selection(1, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                this.confirm_selected(window, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|_, _: &Escape, window, cx| {
                cx.emit(QuickOpenEvent::Closed);
                window.close_dialog(cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.move_selection(-1, cx)))
            .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.move_selection(1, cx)))
            .on_action(cx.listener(|this, _: &ConfirmSelection, window, cx| {
                this.confirm_selected(window, cx);
            }))
            .w_full()
            .bg(palette.panel)
            .text_color(palette.text)
            .text_size(px(13.))
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.query_input)
                                .id("quick-open-input")
                                .aria_label(PROMPT)
                                .appearance(false)
                                .small()
                                .prefix(lucide("search").size(px(14.)).text_color(palette.muted)),
                        ),
                    )
                    .child(
                        Label::new("Esc")
                            .text_size(px(11.))
                            .text_color(palette.muted),
                    ),
            )
            .child(if count == 0 {
                div()
                    .id("quick-open-empty")
                    .test_support()
                    .h(px(64.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Label::new(empty_text)
                            .text_size(px(12.))
                            .text_color(palette.muted),
                    )
                    .into_any_element()
            } else {
                div()
                    .id("quick-open-list")
                    .test_support()
                    .role(Role::ListBox)
                    .p_1()
                    .child(
                        uniform_list(
                            "quick-open-rows",
                            count,
                            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                                let palette = Palette::of(cx);
                                let mono = cx.theme().mono_font_family.clone();
                                range
                                    .map(|row_index| {
                                        this.render_row(row_index, &palette, &mono, cx)
                                    })
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.scroll)
                        .h(list_height)
                        .w_full(),
                    )
                    .into_any_element()
            })
            .child(
                h_flex()
                    .h(px(28.))
                    .px_3()
                    .gap_3()
                    .items_center()
                    .border_t_1()
                    .border_color(palette.border)
                    .bg(palette.background)
                    .child(
                        Label::new("Up / Down to move")
                            .text_size(px(11.))
                            .text_color(palette.muted),
                    )
                    .child(
                        Label::new("Enter to choose")
                            .text_size(px(11.))
                            .text_color(palette.muted),
                    )
                    .child(
                        Label::new("Esc to close")
                            .text_size(px(11.))
                            .text_color(palette.muted),
                    )
                    .child(div().flex_1())
                    .when_some(loading_text, |footer, text| {
                        footer.child(
                            div()
                                .id("quick-open-loading")
                                .test_support()
                                .aria_label(text.clone())
                                .child(
                                    Label::new(text)
                                        .text_size(px(11.))
                                        .text_color(palette.muted),
                                ),
                        )
                    })
                    .child(
                        Label::new(count_text)
                            .text_size(px(11.))
                            .text_color(palette.muted),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AssetSource as _, assets::AllAssets};

    use super::LoadingProgress;

    #[test]
    fn bundled_icons_used_by_palette_exist() {
        for name in ["search", "table", "eye", "columns-3", "key-round"] {
            let path = format!("icons/{name}.svg");
            assert!(
                AllAssets.load(&path).unwrap().is_some(),
                "missing bundled icon {path}"
            );
        }
    }

    #[test]
    fn loading_progress_formats_plain_word_footer_labels() {
        assert_eq!(LoadingProgress::default().footer_label(), None);
        assert_eq!(
            LoadingProgress {
                databases: 1,
                connections: 0,
            }
            .footer_label()
            .as_deref(),
            Some("Loading tables from 1 database…")
        );
        assert_eq!(
            LoadingProgress {
                databases: 3,
                connections: 0,
            }
            .footer_label()
            .as_deref(),
            Some("Loading tables from 3 databases…")
        );
        assert_eq!(
            LoadingProgress {
                databases: 0,
                connections: 1,
            }
            .footer_label()
            .as_deref(),
            Some("Loading tables…")
        );
    }
}
