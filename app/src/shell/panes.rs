//! `P3c`: the panes. Each has its own tab strip, and the dividers between
//! them move. A dragged tab goes to another place on a strip, into another
//! pane, to a new pane at an edge, or out of the window.
//!
//! [`Shell::layout`] owns where every tab sits. This draws it and turns
//! clicks and drops into its operations.

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    label::Label,
    menu::ContextMenuExt as _,
    resizable::resize_handle,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::layout::{Direction, Pane, PaneId, Side, SplitId, TabAt, Target, View};

use super::{
    Closing, Shell, menus,
    tabs::{Tab, TabTarget},
};
use crate::theme::{Palette, connection_color, lucide};

const MIN_WIDTH: Pixels = px(200.);
const MIN_HEIGHT: Pixels = px(120.);

/// Tells the shell when the keyboard enters a pane.
pub(super) struct PaneFocus {
    pub handle: FocusHandle,
    _events: [Subscription; 2],
}

/// A tab under the pointer, and what a drop would do now.
pub(super) struct Dragging {
    target: TabTarget,
    drop: Option<Target>,
}

/// What a tab drag carries.
struct DraggedTab {
    target: TabTarget,
}

/// The dragged tab under the pointer.
struct Ghost {
    icon: &'static str,
    title: SharedString,
}

impl Render for Ghost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        h_flex()
            .h(px(32.))
            .px_3()
            .gap_2()
            .rounded(px(6.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.elevated)
            .opacity(0.95)
            // Drawn past the window's root, which sets the font.
            .font_family(cx.theme().font_family.clone())
            .text_size(px(12.))
            .child(lucide(self.icon).size(px(13.)).text_color(palette.muted))
            .child(Label::new(self.title.clone()).text_color(palette.text))
    }
}

/// A divider under the pointer: the one after the `after`th pane of `split`.
#[derive(Clone, Copy)]
struct DraggedDivider {
    split: SplitId,
    after: usize,
}

impl Render for DraggedDivider {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// The place in the box that takes a drop on `side`, or the whole box.
fn half(side: Option<Side>) -> Div {
    let place = div().absolute();
    match side {
        None => place.inset_0(),
        Some(Side::Left) => place.top_0().bottom_0().left_0().w(relative(0.5)),
        Some(Side::Right) => place.top_0().bottom_0().right_0().w(relative(0.5)),
        Some(Side::Up) => place.left_0().right_0().top_0().h(relative(0.5)),
        Some(Side::Down) => place.left_0().right_0().bottom_0().h(relative(0.5)),
    }
}

impl Shell {
    /// Splits the active tab off its pane.
    pub(super) fn split_active(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.layout.active() {
            self.split_tab(at, side, window, cx);
        }
    }

    pub(super) fn split_tab(
        &mut self,
        at: TabAt,
        side: Side,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_tab(
            at,
            Target::Side {
                pane: at.pane,
                side,
            },
            window,
            cx,
        );
    }

    /// Moves a tab within the window, shows it there and gives it the
    /// keyboard.
    fn move_tab(&mut self, from: TabAt, to: Target, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let Some(at) = self.layout.move_tab(from, to) else {
            return;
        };
        self.focus_tab(at);
        self.park_keyboard(window, cx);
        // The places of other connections' tabs may have changed too.
        self.save_layout(cx);
        cx.notify();
    }

    pub(super) fn set_pinned(&mut self, target: &TabTarget, pinned: bool, cx: &mut Context<Self>) {
        if let Some(at) = self.open_position(target) {
            self.layout.set_pinned(at, pinned);
            self.save_layout(cx);
            cx.notify();
        }
    }

    /// The user acts in `pane`, so the sidebar and shortcuts follow the tab
    /// it shows, also after the rail had moved them to another connection.
    /// The keyboard leaves the pane it was in.
    fn focus_pane(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        if self.layout.focus(pane) {
            let inside = |pane: &PaneFocus| pane.handle.contains_focused(window, cx);
            let stays = self.pane_focus.get(&pane).is_some_and(inside);
            if !stays && self.focus_handle.contains_focused(window, cx) {
                window.focus(&self.focus_handle, cx);
            }
        } else if self.active_tab().map(|tab| tab.target.connection()) == self.active.as_ref() {
            return;
        }
        // The strip does not scroll: this may be the press on a tab of it.
        self.follow();
        self.mark_s3_folder(cx);
        cx.notify();
    }

    /// Gives the keyboard to the tab on screen, after the one that had it
    /// went away.
    pub(super) fn park_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        self.focus_shown(window, cx);
    }

    /// Scrolls the strip so the tab at `at` is in view.
    pub(super) fn scroll_to(&mut self, at: TabAt) {
        let Some(pane) = self.layout.pane(at.pane) else {
            return;
        };
        let on_strip = pane.tabs()[..at.index]
            .iter()
            .filter(|tab| tab.body().is_some())
            .count();
        self.pane_scroll
            .entry(at.pane)
            .or_default()
            .scroll_to_item(on_strip);
    }

    /// Runs `drop_tabs`, which may take away the tab or the sidebar tree that
    /// has the keyboard. GPUI would then send keys past the shell, and no
    /// shortcut would work until a click. The tab on screen takes it instead.
    pub(super) fn keep_keyboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        drop_tabs: impl FnOnce(&mut Self, &mut Context<Self>),
    ) {
        let tab = |shell: &Self| shell.active_tab().map(|tab| tab.target.clone());
        let tree = |shell: &Self| {
            let tree = shell.trees.get(shell.active.as_ref()?)?;
            Some(tree.view().entity_id())
        };
        let before = (tab(self), tree(self));
        let in_pane = self
            .pane_focus
            .get(&self.layout.focused())
            .is_some_and(|pane| pane.handle.contains_focused(window, cx));
        let in_shell =
            self.focus_handle.contains_focused(window, cx) && !self.focus_handle.is_focused(window);
        drop_tabs(self, cx);
        let lost = if in_pane {
            tab(self) != before.0
        } else {
            in_shell && tree(self) != before.1
        };
        if lost {
            self.park_keyboard(window, cx);
        }
    }

    pub(super) fn render_panes(
        &mut self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panes: Vec<PaneId> = self
            .layout
            .shown_panes()
            .iter()
            .map(|pane| pane.id())
            .collect();
        self.pane_focus.retain(|id, _| panes.contains(id));
        self.pane_scroll.retain(|id, _| panes.contains(id));
        for id in panes {
            self.pane_scroll.entry(id).or_default();
            self.pane_focus
                .entry(id)
                .or_insert_with(|| Self::watch_pane(id, window, cx));
        }
        match self.layout.view() {
            Some(view) => self.render_view(&view, palette, cx),
            None => Empty.into_any_element(),
        }
    }

    fn watch_pane(id: PaneId, window: &mut Window, cx: &mut Context<Self>) -> PaneFocus {
        let handle = cx.focus_handle();
        let _events = [
            // The shell also puts the keyboard back here after a click on the
            // rail, which chose another connection.
            cx.on_focus_in(&handle, window, move |this, window, cx| {
                if this.layout.focused() != id {
                    this.focus_pane(id, window, cx)
                }
            }),
            // A click on something in the pane that takes no keyboard, such
            // as its strip: the rows of its table take it.
            cx.on_focus(&handle, window, |this, window, cx| {
                this.focus_shown_table(window, cx);
            }),
        ];
        PaneFocus { handle, _events }
    }

    fn render_view(
        &self,
        view: &View<'_, Tab>,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (id, direction, children) = match view {
            View::Pane(pane) => return self.render_pane(pane, palette, cx),
            View::Split {
                id,
                direction,
                children,
            } => (*id, *direction, children),
        };
        let row = direction == Direction::Row;
        div()
            .id(("split", id.as_u64()))
            .size_full()
            .flex()
            .map(|split| {
                if row {
                    split.flex_row()
                } else {
                    split.flex_col()
                }
            })
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<DraggedDivider>, _, cx| {
                    let divider = *event.drag(cx);
                    if divider.split != id {
                        return;
                    }
                    let (bounds, pointer) = (event.bounds, event.event.position);
                    let (at, min) = if row {
                        (
                            (pointer.x - bounds.left()) / bounds.size.width,
                            MIN_WIDTH / bounds.size.width,
                        )
                    } else {
                        (
                            (pointer.y - bounds.top()) / bounds.size.height,
                            MIN_HEIGHT / bounds.size.height,
                        )
                    };
                    this.layout.resize(id, divider.after, at, min);
                    this.save_layout_soon(cx);
                    cx.notify();
                }),
            )
            .children(children.iter().enumerate().map(|(index, (share, child))| {
                div()
                    .relative()
                    .flex_grow_0()
                    .flex_shrink_1()
                    .flex_basis(relative(*share))
                    .min_w_0()
                    .min_h_0()
                    .map(|child| if row { child.h_full() } else { child.w_full() })
                    // The divider's own pixel.
                    .when(index > 0, |child| {
                        if row {
                            child.pl(px(1.))
                        } else {
                            child.pt(px(1.))
                        }
                    })
                    .child(self.render_view(child, palette, cx))
                    .when(index > 0, |child| {
                        let axis = if row {
                            Axis::Horizontal
                        } else {
                            Axis::Vertical
                        };
                        let after = index - 1;
                        child.child(resize_handle(("pane-divider", after), axis).on_drag(
                            DraggedDivider { split: id, after },
                            |divider, _, _, cx| {
                                cx.stop_propagation();
                                cx.new(|_| *divider)
                            },
                        ))
                    })
            }))
            .into_any_element()
    }

    fn render_pane(
        &self,
        pane: &Pane<Tab>,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = pane.id();
        let Some(shown) = pane.shown() else {
            return Empty.into_any_element();
        };
        let Some(body) = pane.tabs()[shown].body() else {
            return Empty.into_any_element();
        };
        let drop = self
            .dragging
            .as_ref()
            .and_then(|dragging| dragging.drop)
            .filter(|_| cx.has_active_drag());
        v_flex()
            .id(("pane", id.as_u64()))
            .test_support()
            .when_some(self.pane_focus.get(&id), |frame, focus| {
                frame.track_focus(&focus.handle)
            })
            .capture_any_mouse_down(
                cx.listener(move |this, _, window, cx| this.focus_pane(id, window, cx)),
            )
            .size_full()
            .min_w_0()
            .child(self.render_strip(pane, shown, palette, cx))
            // The tab fills the space left over, whatever its content's
            // natural width: an absolute child adds nothing to the min-content
            // size, so a wide grid cannot push the pane past its share.
            .child(
                div()
                    .id("pane-content")
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(div().absolute().inset_0().child(body.view()))
                    .on_drag_move(cx.listener(
                        move |this, event: &DragMoveEvent<DraggedTab>, _, cx| {
                            let bounds = event.bounds;
                            let pointer = event.event.position;
                            let side = bounds.contains(&pointer).then(|| {
                                Side::at(
                                    (pointer.x - bounds.left()) / bounds.size.width,
                                    (pointer.y - bounds.top()) / bounds.size.height,
                                )
                            });
                            this.drag_over_pane(id, side, cx);
                        },
                    ))
                    .on_drop(cx.listener(|this, _: &DraggedTab, window, cx| {
                        if let Some(Dragging {
                            target,
                            drop: Some(to),
                        }) = this.dragging.take()
                            && let Some(from) = this.open_position(&target)
                        {
                            this.move_tab(from, to, window, cx);
                        }
                    }))
                    .children(drop.and_then(|drop| drop_zone(id, drop, palette))),
            )
            .into_any_element()
    }

    /// Follows a dragged tab over `pane`. `side` is `None` while the pointer
    /// is somewhere else, and holds no side in the pane's centre.
    fn drag_over_pane(&mut self, pane: PaneId, side: Option<Option<Side>>, cx: &mut Context<Self>) {
        let Some(dragging) = &self.dragging else {
            return;
        };
        let from = self.open_position(&dragging.target).map(|at| at.pane);
        let drop = match side {
            Some(Some(side)) if from != Some(pane) || self.layout.can_split(pane) => {
                Some(Target::Side { pane, side })
            }
            Some(None) if from != Some(pane) => Some(Target::Strip { pane, index: None }),
            _ => None,
        };
        let here = |drop: &Target| {
            let (Target::Strip { pane: over, .. } | Target::Side { pane: over, .. }) = drop;
            *over == pane
        };
        // Every pane hears each move. Only the one that the drop is on takes
        // it back.
        if (drop.is_some() || dragging.drop.as_ref().is_some_and(here)) && dragging.drop != drop {
            if let Some(dragging) = &mut self.dragging {
                dragging.drop = drop;
            }
            cx.notify();
        }
    }

    fn render_strip(
        &self,
        pane: &Pane<Tab>,
        shown: usize,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = pane.id();
        let connection = pane.tabs()[shown].target.connection();
        let sessions = self.state.sessions.read(cx);
        let new_tab = if sessions.sql(connection).is_some() {
            Some(new_query_tip())
        } else if sessions.redis(connection).is_some() {
            Some("Command console")
        } else {
            None
        };
        let tabs: Vec<AnyElement> = pane
            .tabs()
            .iter()
            .enumerate()
            .filter(|(_, tab)| tab.body().is_some())
            .map(|(index, _)| self.render_tab(pane, index, index == shown, palette, cx))
            .collect();
        h_flex()
            .h(px(34.))
            .flex_none()
            .bg(palette.panel)
            .border_b_1()
            .border_color(palette.border)
            .child(
                div().flex_1().min_w_0().h_full().relative().child(
                    h_flex()
                        .id("tab-strip")
                        .test_support()
                        .absolute()
                        .inset_0()
                        .overflow_x_scroll()
                        .when_some(self.pane_scroll.get(&id), |strip, scroll| {
                            strip.track_scroll(scroll)
                        })
                        .children(tabs)
                        .when_some(new_tab, |strip, tip| {
                            strip.child(
                                Button::new("new-tab")
                                    .ghost()
                                    .xsmall()
                                    .mx_1()
                                    .icon(lucide("plus"))
                                    .tooltip(tip)
                                    .accessibility_label("New tab")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.focus_pane(id, window, cx);
                                        this.new_tab(window, cx);
                                    })),
                            )
                        })
                        .on_drop(cx.listener(move |this, drag: &DraggedTab, window, cx| {
                            this.drop_on_strip(&drag.target, id, None, window, cx)
                        })),
                ),
            )
            .child(
                h_flex()
                    .h_full()
                    .px_1()
                    .flex_none()
                    .border_l_1()
                    .border_color(palette.border)
                    .child(
                        Button::new("split-pane")
                            .ghost()
                            .xsmall()
                            .icon(lucide("columns-2"))
                            .tooltip(split_tip())
                            .accessibility_label("Split right")
                            .disabled(!self.layout.can_split(id))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.focus_pane(id, window, cx);
                                this.split_active(Side::Right, window, cx);
                            })),
                    ),
            )
    }

    /// What the strip's "+" opens on the connection of the shown tab: a
    /// query, or the Redis console.
    fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.active.clone() else {
            return;
        };
        if self.state.sessions.read(cx).redis(&id).is_some() {
            self.open_redis_console(&id, window, cx);
        } else {
            self.open_new_query(window, cx);
        }
    }

    fn drop_on_strip(
        &mut self,
        target: &TabTarget,
        pane: PaneId,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(from) = self.open_position(target) {
            self.move_tab(from, Target::Strip { pane, index }, window, cx);
        }
    }

    fn render_tab(
        &self,
        pane: &Pane<Tab>,
        index: usize,
        selected: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let at = TabAt {
            pane: pane.id(),
            index,
        };
        let target = &pane.tabs()[index].target;
        let pinned = pane.is_pinned(index);
        let focused = self.layout.focused() == at.pane;
        let dragged = cx.has_active_drag()
            && self
                .dragging
                .as_ref()
                .is_some_and(|dragging| &dragging.target == target);
        let color = self
            .state
            .connections
            .read(cx)
            .get(target.connection())
            .map_or(palette.muted, |c| connection_color(c.color));
        let accent = palette.accent;
        // A tab dropped on this one takes its place: from the left on its own
        // strip that is after it.
        let from = self
            .dragging
            .as_ref()
            .and_then(|dragging| self.open_position(&dragging.target));
        let lands_after = from.is_some_and(|from| from.pane == at.pane && from.index < index);
        let tab = h_flex()
            .id(SharedString::from(format!("tab:{}", target.path())))
            .test_support()
            .role(Role::Tab)
            .aria_label(target.title())
            .aria_selected(selected)
            .h_full()
            .pl_3()
            .pr_1()
            .gap_2()
            .flex_none()
            .cursor_pointer()
            .border_r_1()
            .border_color(palette.border)
            .text_size(px(12.))
            .relative()
            .when(selected, |tab| {
                tab.bg(palette.background).text_color(palette.text)
            })
            .when(selected && focused, |tab| {
                tab.child(
                    div()
                        .id("focus-line")
                        .test_support()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(2.))
                        .bg(accent),
                )
            })
            .when(!selected, |tab| tab.text_color(palette.muted))
            .when(dragged, |tab| tab.opacity(0.35))
            .child(lucide(target.icon()).size(px(13.)).text_color(if selected {
                color
            } else {
                palette.muted
            }))
            .child(target.title())
            .child(if pinned {
                let target = target.clone();
                Button::new(SharedString::from(format!("tab-unpin:{}", target.path())))
                    .ghost()
                    .xsmall()
                    .icon(lucide("pin"))
                    .tooltip("Unpin tab")
                    .accessibility_label("Unpin tab")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.set_pinned(&target, false, cx);
                    }))
            } else {
                let target = target.clone();
                Button::new(SharedString::from(format!("tab-close:{}", target.path())))
                    .ghost()
                    .xsmall()
                    .icon(lucide("x"))
                    .tooltip("Close")
                    .accessibility_label("Close tab")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close(Closing::Tabs(vec![target.clone()]), window, cx)
                    }))
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.focus_handle, cx);
                this.show_at(at, window, cx);
            }))
            .on_drag(
                DraggedTab {
                    target: target.clone(),
                },
                {
                    let shell = cx.entity().downgrade();
                    move |drag, _, _, cx| {
                        cx.stop_propagation();
                        shell
                            .update(cx, |shell, cx| shell.start_drag(&drag.target, cx))
                            .ok();
                        cx.new(|_| Ghost {
                            icon: drag.target.icon(),
                            title: drag.target.title(),
                        })
                    }
                },
            )
            .drag_over::<DraggedTab>(move |tab, _, _, _| {
                if lands_after {
                    tab.border_r_2().border_color(accent)
                } else {
                    tab.border_l_2().border_color(accent)
                }
            })
            .on_drop(cx.listener(move |this, drag: &DraggedTab, window, cx| {
                this.drop_on_strip(&drag.target, at.pane, Some(at.index), window, cx)
            }))
            .context_menu({
                let shell = cx.entity().downgrade();
                let target = target.clone();
                move |menu, _, cx| menus::tab_menu(menu, shell.clone(), target.clone(), cx)
            });
        // Two connections can each have a `Query 1` on this strip.
        div()
            .id(SharedString::from(format!(
                "tab-of:{}:{}",
                target.connection().as_str(),
                target.path()
            )))
            .h_full()
            .flex_none()
            .child(tab)
            .into_any_element()
    }

    fn start_drag(&mut self, target: &TabTarget, cx: &mut Context<Self>) {
        self.dragging = Some(Dragging {
            target: target.clone(),
            drop: None,
        });
        cx.notify();
    }

    /// Ends each tab drag. A drop outside the window opens a window for the
    /// tab.
    ///
    /// The window hears a release outside itself where the platform keeps
    /// sending it the pointer until the button is up, as X11, Wayland,
    /// Windows and macOS all do.
    pub(super) fn end_tab_drags(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let shell = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                window.on_mouse_event({
                    let shell = shell.clone();
                    move |event: &MouseUpEvent, phase, window, cx| {
                        if !phase.capture() {
                            return;
                        }
                        let inside = Bounds::new(Point::default(), window.viewport_size())
                            .contains(&event.position);
                        let shell = shell.clone();
                        // The drop itself comes after this, on the pane or
                        // strip under the pointer.
                        window.defer(cx, move |window, cx| {
                            shell
                                .update(cx, |shell, cx| shell.end_drag(!inside, window, cx))
                                .ok();
                        });
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }

    /// Lets Escape drop a dragged tab nowhere, whatever else Escape does in
    /// the view that has the keyboard.
    pub(super) fn watch_escape(cx: &mut Context<Self>) -> Subscription {
        let shell = cx.entity().downgrade();
        cx.intercept_keystrokes(move |event, window, cx| {
            if event.keystroke.key != "escape" || !cx.has_active_drag() {
                return;
            }
            shell
                .update(cx, |shell, cx| {
                    if shell.dragging.is_some() {
                        cx.stop_active_drag(window);
                        cx.stop_propagation();
                        shell.end_drag(false, window, cx);
                    }
                })
                .ok();
        })
    }

    fn end_drag(&mut self, outside: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dragging) = self.dragging.take() else {
            return;
        };
        if outside {
            self.move_to_new_window(&dragging.target, window, cx);
        }
        cx.notify();
    }
}

/// The half that a drop fills, tinted, with what the drop does.
fn drop_zone(pane: PaneId, drop: Target, palette: &Palette) -> Option<AnyElement> {
    let (over, side) = match drop {
        Target::Side { pane, side } => (pane, Some(side)),
        Target::Strip { pane, .. } => (pane, None),
    };
    if over != pane {
        return None;
    }
    let (icon, text) = match side {
        Some(Side::Left) => ("columns-2", "Drop to split left"),
        Some(Side::Right) => ("columns-2", "Drop to split right"),
        Some(Side::Up) => ("rows-2", "Drop to split up"),
        Some(Side::Down) => ("rows-2", "Drop to split down"),
        None => ("panel-top", "Drop to move here"),
    };
    Some(
        half(side)
            .p(px(6.))
            .child(
                div()
                    .id("drop-zone")
                    .test_support()
                    .aria_label(text)
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.accent)
                    .bg(palette.accent.opacity(0.14))
                    .child(
                        h_flex()
                            .h(px(30.))
                            .pl(px(10.))
                            .pr_3()
                            .gap(px(7.))
                            .rounded_full()
                            .border_1()
                            .border_color(palette.accent)
                            .bg(palette.elevated)
                            .child(lucide(icon).size(px(13.)).text_color(palette.accent))
                            .child(
                                Label::new(text)
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text),
                            ),
                    ),
            )
            .into_any_element(),
    )
}

fn new_query_tip() -> &'static str {
    if cfg!(target_os = "macos") {
        "New query (Cmd+N)"
    } else {
        "New query (Ctrl+N)"
    }
}

fn split_tip() -> &'static str {
    if cfg!(target_os = "macos") {
        "Split right (Cmd+\\)"
    } else {
        "Split right (Ctrl+\\)"
    }
}
