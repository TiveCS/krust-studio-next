//! `P3c`: more than one window. A tab moves to a window of its own with its
//! live view, so its pending edits, its results and a running query go with
//! it.
//!
//! [`Windows`] is shared state: which windows are open, and what they have
//! in common. Every window has a number, and the main window is
//! [`MAIN_WINDOW`]. Closing the main window closes them all.

use std::collections::HashMap;

use gpui_kit::component::{TitleBar, WindowExt as _};
use gpui_kit::*;
use krust_core::{
    layout::TabAt,
    model::ConnectionId,
    workspace::{
        MAIN_WINDOW, SavedBounds, SavedTab, WindowState, forget_window, has_tabs, saved_windows,
        window_dir,
    },
};

use super::{
    Shell,
    tabs::{Content, Tab, TabTarget},
    workspace::saved_tab,
};
use crate::{AppState, connections::Connections, settings::config_folder};

/// How many closes Reopen closed tab goes back. A closed window is one.
const MAX_CLOSED: usize = 20;
/// How far a new window opens from the one its tab left.
const CASCADE: Pixels = px(40.);

/// The open windows, and what they share besides connections and sessions.
#[derive(Default)]
pub struct Windows {
    open: Vec<OpenWindow>,
    /// The tabs of each recent close, most recent last, for Reopen closed
    /// tab. A window closes all its tabs at once.
    closed: Vec<Vec<ClosedTab>>,
    moved: Vec<Moved>,
    /// The highest `Query N` of each connection, in every window.
    query_numbers: HashMap<ConnectionId, u32>,
    /// The window that asked last to connect each connection. That one asks
    /// about an unknown SSH host key.
    connecting: HashMap<ConnectionId, u32>,
}

#[derive(Clone)]
pub struct OpenWindow {
    pub number: u32,
    pub handle: AnyWindowHandle,
    shell: WeakEntity<Shell>,
}

pub(super) struct ClosedTab {
    pub target: TabTarget,
    pub sql: String,
}

/// A tab that window `to` got and did not save yet. Until it does, the file
/// of window `from`, which the tab left, keeps the tab. So a crash or a
/// failed write finds it twice and not never.
struct Moved {
    from: u32,
    to: u32,
    connection: ConnectionId,
    tab: SavedTab,
}

impl OpenWindow {
    pub(super) fn new(number: u32, handle: AnyWindowHandle, shell: WeakEntity<Shell>) -> Self {
        Self {
            number,
            handle,
            shell,
        }
    }

    pub fn shell(&self) -> Option<Entity<Shell>> {
        self.shell.upgrade()
    }

    /// Runs `act` in this window once the update that is running ends. That
    /// one may hold another window's shell, which `act` may need to read.
    pub(super) fn update_later(
        &self,
        cx: &mut App,
        act: impl FnOnce(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
    ) {
        let (handle, shell) = (self.handle, self.shell.clone());
        cx.defer(move |cx| {
            handle
                .update(cx, |_, window, cx| {
                    shell.update(cx, |shell, cx| act(shell, window, cx)).ok();
                })
                .ok();
        });
    }
}

impl Windows {
    /// The open windows, the main one first.
    pub fn open(&self) -> &[OpenWindow] {
        &self.open
    }

    pub(super) fn add(&mut self, window: OpenWindow) {
        self.open.push(window);
        self.open.sort_by_key(|window| window.number);
    }

    pub(super) fn remove(&mut self, shell: EntityId) {
        self.open.retain(|window| window.shell.entity_id() != shell);
    }

    /// The number of the next query tab of connection `id`.
    pub(super) fn next_query(&mut self, id: &ConnectionId) -> u32 {
        let last = self.query_numbers.entry(id.clone()).or_default();
        *last += 1;
        *last
    }

    /// Query tab `number` of connection `id` is open.
    pub(super) fn saw_query(&mut self, id: &ConnectionId, number: u32) {
        let last = self.query_numbers.entry(id.clone()).or_default();
        *last = (*last).max(number);
    }

    pub(super) fn connecting(&mut self, id: &ConnectionId, window: u32) {
        self.connecting.insert(id.clone(), window);
    }

    pub(super) fn connects(&self, id: &ConnectionId) -> Option<u32> {
        self.connecting.get(id).copied()
    }

    /// The user closed `tabs` in one go.
    pub(super) fn push_closed(&mut self, tabs: Vec<ClosedTab>) {
        self.retain_closed(|closed| tabs.iter().all(|tab| tab.target != closed.target));
        if !tabs.is_empty() {
            self.closed.push(tabs);
        }
        if self.closed.len() > MAX_CLOSED {
            self.closed.remove(0);
        }
    }

    /// Takes the tab that was closed last, among those whose connection is
    /// `open`.
    pub(super) fn pop_closed(&mut self, open: impl Fn(&ConnectionId) -> bool) -> Option<ClosedTab> {
        let (close, tab) = self
            .closed
            .iter()
            .enumerate()
            .rev()
            .find_map(|(close, tabs)| {
                let tab = tabs.iter().rposition(|tab| open(tab.target.connection()))?;
                Some((close, tab))
            })?;
        let tab = self.closed[close].remove(tab);
        self.closed.retain(|tabs| !tabs.is_empty());
        Some(tab)
    }

    pub(super) fn has_closed(&self, open: impl Fn(&ConnectionId) -> bool) -> bool {
        let mut tabs = self.closed.iter().flatten();
        tabs.any(|tab| open(tab.target.connection()))
    }

    pub(super) fn forget_closed(&mut self, id: &ConnectionId) {
        self.retain_closed(|closed| closed.target.connection() != id);
    }

    fn retain_closed(&mut self, keep: impl Fn(&ClosedTab) -> bool) {
        for tabs in &mut self.closed {
            tabs.retain(&keep);
        }
        self.closed.retain(|tabs| !tabs.is_empty());
    }

    fn note_move(&mut self, moved: Moved) {
        // A tab that moves on is still in the file of the window it left
        // first.
        let from = self
            .moved
            .iter()
            .position(|earlier| {
                earlier.to == moved.from
                    && earlier.connection == moved.connection
                    && earlier.tab.identity() == moved.tab.identity()
            })
            .map_or(moved.from, |earlier| self.moved.remove(earlier).from);
        if from != moved.to {
            self.moved.push(Moved { from, ..moved });
        }
    }

    /// Window `number` saved its tabs of connection `id`. Returns the windows
    /// whose files need not keep those tabs any more.
    pub(super) fn note_saved(&mut self, number: u32, id: &ConnectionId) -> Vec<u32> {
        let mut left: Vec<u32> = self
            .moved
            .extract_if(.., |moved| moved.to == number && &moved.connection == id)
            .map(|moved| moved.from)
            .collect();
        left.sort_unstable();
        left.dedup();
        left
    }

    /// The tabs of connection `id` that only the file of window `number`
    /// holds.
    pub(super) fn kept_by<'a>(
        &'a self,
        number: u32,
        id: &'a ConnectionId,
    ) -> impl Iterator<Item = &'a SavedTab> {
        self.moved
            .iter()
            .filter(move |moved| moved.from == number && &moved.connection == id)
            .map(|moved| &moved.tab)
    }
}

/// Drops what window `number` saved, once it closed and its tabs are safe
/// somewhere else.
pub(super) fn forget_files(state: &AppState, number: u32, cx: &App) {
    let keeps = |moved: &Moved| moved.from == number;
    if state.windows.read(cx).moved.iter().any(keeps) {
        return;
    }
    let connections = state.connections.read(cx);
    if let Some(dir) = config_folder(connections) {
        forget_window(&dir, number, &ids(connections)).ok();
    }
}

/// The saved connections. None while `connections.json` does not read.
fn ids(connections: &Connections) -> Vec<ConnectionId> {
    connections.list().iter().map(|c| c.id.clone()).collect()
}

/// The lowest number that neither an open window has nor a saved one.
fn free_number(state: &AppState, cx: &App) -> u32 {
    let mut taken: Vec<u32> = state
        .windows
        .read(cx)
        .open
        .iter()
        .map(|window| window.number)
        .collect();
    if let Some(dir) = config_folder(state.connections.read(cx)) {
        taken.extend(saved_windows(&dir));
    }
    (MAIN_WINDOW + 1..)
        .find(|number| !taken.contains(number))
        .expect("there are fewer windows than numbers")
}

/// Opens a krust window. `number` is asked for as the window opens, and
/// `setup` runs on its shell before it draws.
pub fn open(
    state: AppState,
    number: impl FnOnce(&App) -> u32 + 'static,
    bounds: Bounds<Pixels>,
    focus: bool,
    cx: &mut App,
    setup: impl FnOnce(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
) -> Task<Result<(AnyWindowHandle, Entity<Shell>)>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("krust".into()),
            ..TitleBar::title_bar_options()
        }),
        window_min_size: Some(size(px(960.), px(600.))),
        focus,
        ..TitleBar::window_options()
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        let number = number(cx);
        cx.new(|cx| {
            let mut shell = Shell::new(state, number, window, cx);
            setup(&mut shell, window, cx);
            shell
        })
    })
}

/// Opens the windows besides the main one that were open last time, behind
/// it. One without a tab to show is not worth opening. That one keeps the
/// files that it cannot show, and one that fails to open keeps them all.
pub fn open_saved(state: &AppState, cx: &mut App) {
    let connections = state.connections.read(cx);
    let Some(dir) = config_folder(connections) else {
        return;
    };
    let ids = ids(connections);
    let mut opening = Vec::new();
    for number in saved_windows(&dir) {
        if !has_tabs(&dir, number, &ids) {
            forget_window(&dir, number, &ids).ok();
            continue;
        }
        let bounds = WindowState::load(&window_dir(&dir, number))
            .and_then(|saved| saved.bounds)
            .map(from_saved)
            .filter(|bounds| on_a_display(bounds, cx))
            .unwrap_or_else(|| default_bounds(cx));
        opening.push(open(
            state.clone(),
            move |_| number,
            bounds,
            false,
            cx,
            |_, _, _| {},
        ));
    }
    let main = state.windows.read(cx).open.first().map(|main| main.handle);
    let Some(main) = main.filter(|_| !opening.is_empty()) else {
        return;
    };
    cx.spawn(async move |cx| {
        for window in opening {
            window.await.ok();
        }
        // X11 window managers put a new window in front all the same.
        main.update(cx, |_, window, _| window.activate_window())
            .ok();
    })
    .detach();
}

pub fn default_bounds(cx: &App) -> Bounds<Pixels> {
    Bounds::centered(None, size(px(1280.), px(800.)), cx)
}

/// Whether enough of a saved frame is on a display to grab the title bar. A
/// display may be gone since.
fn on_a_display(bounds: &Bounds<Pixels>, cx: &App) -> bool {
    cx.displays().iter().any(|display| {
        let seen = display.bounds().intersect(bounds);
        seen.size.width > px(100.) && seen.size.height > px(40.)
    })
}

fn from_saved(saved: SavedBounds) -> Bounds<Pixels> {
    Bounds::new(
        point(px(saved.x), px(saved.y)),
        size(px(saved.width), px(saved.height)),
    )
}

fn to_saved(bounds: Bounds<Pixels>) -> SavedBounds {
    SavedBounds {
        x: bounds.origin.x.as_f32(),
        y: bounds.origin.y.as_f32(),
        width: bounds.size.width.as_f32(),
        height: bounds.size.height.as_f32(),
    }
}

impl Shell {
    pub fn is_main(&self) -> bool {
        self.number == MAIN_WINDOW
    }

    /// The open windows besides this one.
    pub(super) fn others(&self, cx: &App) -> Vec<OpenWindow> {
        self.state
            .windows
            .read(cx)
            .open()
            .iter()
            .filter(|window| window.number != self.number)
            .cloned()
            .collect()
    }

    /// What `read` finds in each window, this one first.
    pub(super) fn in_all_windows<R>(&self, cx: &App, read: impl Fn(&Self) -> R) -> Vec<R> {
        let mut found = vec![read(self)];
        for shell in self.others(cx).iter().filter_map(OpenWindow::shell) {
            found.push(read(shell.read(cx)));
        }
        found
    }

    /// Runs `act` on every window: here now, and in the others once this
    /// update ends.
    pub(super) fn in_every_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) {
        for other in self.others(cx) {
            other.update_later(cx, act.clone());
        }
        act(self, window, cx);
    }

    /// The other window that has `target` open.
    pub(super) fn window_of(&self, target: &TabTarget, cx: &App) -> Option<OpenWindow> {
        self.others(cx).into_iter().find(|window| {
            window
                .shell()
                .is_some_and(|shell| shell.read(cx).open_position(target).is_some())
        })
    }

    /// Moves the tab of `target` to a window of its own.
    pub(super) fn move_to_new_window(
        &mut self,
        target: &TabTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_position(target).is_none() || window.has_active_dialog(cx) {
            return;
        }
        let bounds = Bounds::new(
            window.bounds().origin + point(CASCADE, CASCADE),
            size(px(1200.), px(780.)),
        );
        let numbers = self.state.clone();
        let (from, target) = (cx.entity(), target.clone());
        let from_window = window.window_handle();
        open(
            self.state.clone(),
            move |cx| free_number(&numbers, cx),
            bounds,
            true,
            cx,
            // The tab leaves its window only once the new one exists.
            move |shell, window, cx| {
                let Some(tab) =
                    from.update(cx, |from, cx| from.take_tab(&target, shell.number, cx))
                else {
                    return;
                };
                shell.adopt(vec![tab], None, false, window, cx);
                window.activate_window();
                cx.defer(move |cx| {
                    from_window
                        .update(cx, |_, window, cx| {
                            from.update(cx, |from, cx| from.park_keyboard(window, cx))
                        })
                        .ok();
                });
            },
        )
        .detach_and_log_err(cx);
    }

    /// Takes a tab out of this window with its view, for [`Shell::adopt`] in
    /// window `to`.
    fn take_tab(
        &mut self,
        target: &TabTarget,
        to: u32,
        cx: &mut Context<Self>,
    ) -> Option<(Tab, bool)> {
        let taken = self.layout.remove(self.position(target)?)?;
        self.note_move(&taken.0, to, cx);
        self.follow_active();
        cx.notify();
        Some(taken)
    }

    /// Moves every tab to the main window and closes this one.
    pub(super) fn back_to_main(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let windows = self.others(cx);
        let Some(main) = windows.iter().find(|other| other.number == MAIN_WINDOW) else {
            return;
        };
        let shown = self.active_tab().map(|tab| tab.target.clone());
        let (from, from_window) = (cx.entity(), window.window_handle());
        main.update_later(cx, move |main, window, cx| {
            let tabs = from.update(cx, |from, cx| {
                let tabs = from.take_all();
                for (tab, _) in &tabs {
                    from.note_move(tab, MAIN_WINDOW, cx);
                }
                tabs
            });
            let in_dialog = window.has_active_dialog(cx);
            main.adopt(tabs, shown, in_dialog, window, cx);
            window.activate_window();
            let main_window = window.window_handle();
            cx.defer(move |cx| {
                // Drawing claims the moved views for the main window, before
                // the one they report to until then goes.
                main_window
                    .update(cx, |_, window, cx| window.draw(cx).clear(cx))
                    .ok();
                from_window
                    .update(cx, |_, window, cx| {
                        from.update(cx, |from, cx| from.forget(cx));
                        window.remove_window();
                    })
                    .ok();
            });
        });
    }

    fn note_move(&self, tab: &Tab, to: u32, cx: &mut App) {
        let Some(saved) = saved_tab(&tab.target, tab.sql(cx)) else {
            return;
        };
        let moved = Moved {
            from: self.number,
            to,
            connection: tab.target.connection().clone(),
            tab: saved,
        };
        self.state
            .windows
            .update(cx, |windows, _| windows.note_move(moved));
    }

    fn take_all(&mut self) -> Vec<(Tab, bool)> {
        let mut tabs = Vec::new();
        while let Some(at) = self.layout.position(|_| true) {
            tabs.extend(self.layout.remove(at));
        }
        tabs
    }

    /// Adds tabs that another window gave up, each with whether it was
    /// pinned, and shows the one of `show`, or the last one that is open.
    /// The tab on screen stays when none of them is open, and behind a dialog
    /// (`in_dialog`), which keeps the keyboard and gives it back to that tab.
    fn adopt(
        &mut self,
        tabs: Vec<(Tab, bool)>,
        show: Option<TabTarget>,
        in_dialog: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let on_screen = self.active_tab().map(|tab| tab.target.clone());
        let mut ids: Vec<ConnectionId> = Vec::new();
        let mut shown: Option<TabAt> = None;
        for (mut tab, pinned) in tabs {
            let id = tab.target.connection().clone();
            if let Content::Open { body, _events } = &mut tab.content {
                body.set_tree(self.sql_tree(&id), cx);
                *_events = self.watch(&tab.target, body, window, cx);
                self.unclaimed.push(tab.target.clone());
            }
            let open = matches!(tab.content, Content::Open { .. });
            let at = self.layout.insert(tab, pinned, self.layout.focused(), None);
            shown = if open { Some(at) } else { shown };
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let position = |target: TabTarget| self.open_position(&target);
        let stays = on_screen.filter(|_| in_dialog || shown.is_none());
        if let Some(at) = stays.and_then(position) {
            self.layout.activate(at);
        } else if let Some(at) = show.and_then(position).or(shown) {
            if in_dialog {
                self.focus_tab(at);
            } else {
                self.show_at(at, window, cx);
            }
        }
        self.save_workspaces(&ids, cx);
        cx.notify();
    }

    /// This window closes: its tabs join the closed ones, and the main
    /// window keeps the tabs that wait for their connection. Nobody saw
    /// those here, so nobody closed them.
    pub(super) fn dissolve(&mut self, cx: &mut Context<Self>) {
        let main = self
            .others(cx)
            .into_iter()
            .find(|other| other.number == MAIN_WINDOW);
        let (mut closed, mut waiting) = (Vec::new(), Vec::new());
        for (tab, pinned) in self.take_all() {
            match tab.body() {
                Some(body) => {
                    body.cancel_running(cx);
                    closed.extend(tab.closed(cx));
                }
                None => {
                    self.note_move(&tab, MAIN_WINDOW, cx);
                    waiting.push((tab, pinned));
                }
            }
        }
        self.state
            .windows
            .update(cx, |windows, _| windows.push_closed(closed));
        if let Some(main) = main.filter(|_| !waiting.is_empty()) {
            main.update_later(cx, |main, window, cx| {
                let in_dialog = window.has_active_dialog(cx);
                main.adopt(waiting, None, in_dialog, window, cx)
            });
        }
        self.forget(cx);
    }

    /// Drops what this window saved, so it does not open again.
    fn forget(&mut self, cx: &mut Context<Self>) {
        self.pending_saves.clear();
        self.pending_layout_save = None;
        let (shell, number) = (cx.entity_id(), self.number);
        self.state.windows.update(cx, |windows, _| {
            windows.remove(shell);
            windows.moved.retain(|moved| moved.to != number);
        });
        forget_files(&self.state, number, cx);
    }

    /// Closes every other window with this one, the main window, which has
    /// saved them all.
    pub(super) fn close_others(&self, cx: &mut Context<Self>) {
        for other in self.others(cx) {
            other.update_later(cx, |_, window, _| window.remove_window());
        }
    }

    /// Notes the window's frame, to open it there again.
    pub(super) fn note_bounds(&mut self, window: &Window) {
        self.bounds = Some(to_saved(window.window_bounds().get_bounds()));
    }
}
