//! Where a window's tabs sit: a tree of panes, split side by side or
//! stacked. The tree is the only owner of the tab order, of which tab each
//! pane shows and of the focused pane. It is plain data over any tab type
//! `T`, so the app renders it and [`crate::workspace`] saves it.
//!
//! A tab whose connection is closed keeps its place without being on screen
//! ([`Slot::is_open`]). A pane with only such tabs is not on screen either:
//! the panes beside it take its room until the connection opens.

use serde::{Deserialize, Serialize};

/// What the tree asks a tab.
pub trait Slot {
    /// Whether the tab is on screen, or waits for its connection.
    fn is_open(&self) -> bool;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PaneId(u64);

impl PaneId {
    pub fn as_u64(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SplitId(u64);

impl SplitId {
    pub fn as_u64(self) -> u64 {
        self.0
    }
}

/// How a split lays out its children.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// Left to right.
    Row,
    /// Top to bottom.
    Column,
}

/// The half of a pane that a tab splits off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Up,
    Down,
}

/// How near an edge a dragged tab splits the pane, as a part of the pane.
/// Anywhere else it joins the pane.
const EDGE: f32 = 0.25;

impl Side {
    /// The side that a drop at `x`, `y` splits off, both from 0 to 1 across
    /// the pane. `None` in the pane's centre.
    pub fn at(x: f32, y: f32) -> Option<Self> {
        [
            (x, Self::Left),
            (1. - x, Self::Right),
            (y, Self::Up),
            (1. - y, Self::Down),
        ]
        .into_iter()
        .filter(|(distance, _)| *distance < EDGE)
        .min_by(|(a, _), (b, _)| a.total_cmp(b))
        .map(|(_, side)| side)
    }

    fn direction(self) -> Direction {
        match self {
            Self::Left | Self::Right => Direction::Row,
            Self::Up | Self::Down => Direction::Column,
        }
    }

    fn comes_first(self) -> bool {
        matches!(self, Self::Left | Self::Up)
    }
}

/// The place of a tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TabAt {
    pub pane: PaneId,
    pub index: usize,
}

/// Where a moved tab goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// Into the pane's strip, to sit at this index, or at the end.
    Strip { pane: PaneId, index: Option<usize> },
    /// Into a new pane that takes this half of `pane`.
    Side { pane: PaneId, side: Side },
}

/// A strip of tabs and the one it shows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pane<T> {
    id: PaneId,
    tabs: Vec<T>,
    /// The first `pinned` tabs are pinned.
    pinned: usize,
    active: usize,
}

impl<T> Pane<T> {
    fn new(id: PaneId, tabs: Vec<T>, pinned: usize) -> Self {
        Self {
            id,
            tabs,
            pinned,
            active: 0,
        }
    }

    pub fn id(&self) -> PaneId {
        self.id
    }

    pub fn tabs(&self) -> &[T] {
        &self.tabs
    }

    pub fn is_pinned(&self, index: usize) -> bool {
        index < self.pinned
    }

    /// Puts `tab` at `index`, kept among the pinned tabs or after them, and
    /// shows it.
    fn insert(&mut self, tab: T, pinned: bool, index: Option<usize>) {
        let index = index.unwrap_or(self.tabs.len());
        let index = if pinned {
            index.min(self.pinned)
        } else {
            index.clamp(self.pinned, self.tabs.len())
        };
        self.tabs.insert(index, tab);
        self.pinned += usize::from(pinned);
        self.active = index;
    }

    /// Takes the tab out, and whether it was pinned. The tab after it shows
    /// next, or the last one.
    fn take(&mut self, index: usize) -> (T, bool) {
        let pinned = self.is_pinned(index);
        self.pinned -= usize::from(pinned);
        let tab = self.tabs.remove(index);
        if self.active > index {
            self.active -= 1;
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        (tab, pinned)
    }
}

impl<T: Slot> Pane<T> {
    /// The index of the tab on screen: the active one, or while that one
    /// waits, the nearest open tab.
    pub fn shown(&self) -> Option<usize> {
        let open = |index: &usize| self.tabs.get(*index).is_some_and(Slot::is_open);
        (self.active..self.tabs.len())
            .find(open)
            .or_else(|| (0..self.active).rev().find(open))
    }

    /// How many tabs are on the strip.
    pub fn open_tabs(&self) -> usize {
        self.tabs.iter().filter(|tab| tab.is_open()).count()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Split<T> {
    id: SplitId,
    direction: Direction,
    children: Vec<Child<T>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Child<T> {
    /// The child's part of the split, relative to its siblings.
    share: f32,
    node: Node<T>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Node<T> {
    Pane(Pane<T>),
    Split(Split<T>),
}

/// The part of a layout that is on screen.
pub enum View<'a, T> {
    Pane(&'a Pane<T>),
    Split {
        id: SplitId,
        direction: Direction,
        /// Each child with its part of the split. The parts add up to 1.
        children: Vec<(f32, View<'a, T>)>,
    },
}

/// The panes of a window. It always holds at least one, which is empty while
/// the window has no tabs. No other pane is ever empty.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Layout<T> {
    root: Node<T>,
    focused: PaneId,
    next_id: u64,
}

impl<T> Default for Layout<T> {
    fn default() -> Self {
        let id = PaneId(1);
        Self {
            root: Node::Pane(Pane::new(id, Vec::new(), 0)),
            focused: id,
            next_id: 2,
        }
    }
}

impl<T> Node<T> {
    fn collect<'a>(&'a self, panes: &mut Vec<&'a Pane<T>>) {
        match self {
            Self::Pane(pane) => panes.push(pane),
            Self::Split(split) => {
                for child in &split.children {
                    child.node.collect(panes);
                }
            }
        }
    }

    fn pane_mut(&mut self, id: PaneId) -> Option<&mut Pane<T>> {
        match self {
            Self::Pane(pane) => (pane.id == id).then_some(pane),
            Self::Split(split) => split
                .children
                .iter_mut()
                .find_map(|child| child.node.pane_mut(id)),
        }
    }

    fn split_mut(&mut self, id: SplitId) -> Option<&mut Split<T>> {
        let Self::Split(split) = self else {
            return None;
        };
        if split.id == id {
            return Some(split);
        }
        split
            .children
            .iter_mut()
            .find_map(|child| child.node.split_mut(id))
    }

    /// The node without its empty panes: a split left with one child becomes
    /// that child, and a split inside one of the same direction joins it.
    /// `None` when nothing is left.
    fn tidied(self) -> Option<Self> {
        let mut split = match self {
            Self::Pane(pane) => return (!pane.tabs.is_empty()).then_some(Self::Pane(pane)),
            Self::Split(split) => split,
        };
        let mut children: Vec<Child<T>> = Vec::with_capacity(split.children.len());
        for child in split.children {
            let share = child.share;
            match child.node.tidied() {
                Some(Self::Split(inner)) if inner.direction == split.direction => {
                    let total: f32 = inner.children.iter().map(|child| child.share).sum();
                    children.extend(inner.children.into_iter().map(|child| Child {
                        share: share * child.share / total,
                        ..child
                    }));
                }
                Some(node) => children.push(Child { share, node }),
                None => {}
            }
        }
        match children.len() {
            0 => None,
            1 => children.pop().map(|child| child.node),
            _ => {
                split.children = children;
                Some(Self::Split(split))
            }
        }
    }

    /// Puts `new` on `side` of the pane `beside`, each with half of its
    /// room.
    fn split_pane(self, beside: PaneId, side: Side, new: &mut Option<Self>, id: SplitId) -> Self {
        match self {
            Self::Pane(pane) if pane.id == beside => {
                let Some(new) = new.take() else {
                    return Self::Pane(pane);
                };
                let half = |node| Child { share: 0.5, node };
                let (old, new) = (half(Self::Pane(pane)), half(new));
                Self::Split(Split {
                    id,
                    direction: side.direction(),
                    children: if side.comes_first() {
                        vec![new, old]
                    } else {
                        vec![old, new]
                    },
                })
            }
            Self::Pane(pane) => Self::Pane(pane),
            Self::Split(mut split) => {
                split.children = split
                    .children
                    .into_iter()
                    .map(|child| Child {
                        share: child.share,
                        node: child.node.split_pane(beside, side, new, id),
                    })
                    .collect();
                Self::Split(split)
            }
        }
    }

    /// `ids` collects the id that each pane had, at the index of its new one.
    fn filter_map<U>(
        &self,
        keep: &mut impl FnMut(&T) -> Option<U>,
        ids: &mut Vec<Option<PaneId>>,
    ) -> Node<U> {
        let id = ids.len() as u64;
        match self {
            Self::Pane(pane) => {
                ids.push(Some(pane.id));
                let mut tabs = Vec::with_capacity(pane.tabs.len());
                let (mut pinned, mut active) = (0, 0);
                for (index, tab) in pane.tabs.iter().enumerate() {
                    if index == pane.active {
                        active = tabs.len();
                    }
                    if let Some(tab) = keep(tab) {
                        tabs.push(tab);
                        pinned += usize::from(index < pane.pinned);
                    }
                }
                Node::Pane(Pane {
                    id: PaneId(id),
                    active: active.min(tabs.len().saturating_sub(1)),
                    pinned,
                    tabs,
                })
            }
            Self::Split(split) => {
                ids.push(None);
                Node::Split(Split {
                    id: SplitId(id),
                    direction: split.direction,
                    children: split
                        .children
                        .iter()
                        .map(|child| Child {
                            // A share from a file that somebody edited.
                            share: if child.share.is_finite() && child.share > 0. {
                                child.share
                            } else {
                                1.
                            },
                            node: child.node.filter_map(keep, ids),
                        })
                        .collect(),
                })
            }
        }
    }
}

impl<T> Layout<T> {
    /// Every pane, in reading order, on screen or not.
    pub fn panes(&self) -> Vec<&Pane<T>> {
        let mut panes = Vec::new();
        self.root.collect(&mut panes);
        panes
    }

    pub fn pane(&self, id: PaneId) -> Option<&Pane<T>> {
        self.panes().into_iter().find(|pane| pane.id == id)
    }

    /// Every tab, open or not, pane by pane in strip order.
    pub fn tabs(&self) -> impl Iterator<Item = &T> {
        self.panes().into_iter().flat_map(|pane| &pane.tabs)
    }

    pub fn position(&self, mut wanted: impl FnMut(&T) -> bool) -> Option<TabAt> {
        self.panes().into_iter().find_map(|pane| {
            let index = pane.tabs.iter().position(&mut wanted)?;
            Some(TabAt {
                pane: pane.id,
                index,
            })
        })
    }

    pub fn get(&self, at: TabAt) -> Option<&T> {
        self.pane(at.pane)?.tabs.get(at.index)
    }

    pub fn get_mut(&mut self, at: TabAt) -> Option<&mut T> {
        self.root.pane_mut(at.pane)?.tabs.get_mut(at.index)
    }

    /// The tab that the focused pane showed last, on screen or not.
    pub fn focused_tab(&self) -> Option<&T> {
        let pane = self.pane(self.focused)?;
        pane.tabs.get(pane.active)
    }

    /// The same panes with only the tabs that `keep` returns, as it returns
    /// them. This also makes a layout read from a file sound: panes left
    /// empty go, the focus and active tabs point at something, and every
    /// pane and split gets a new id, so no two share one.
    pub fn filter_map<U>(&self, mut keep: impl FnMut(&T) -> Option<U>) -> Layout<U> {
        let mut ids = Vec::new();
        let root = self.root.filter_map(&mut keep, &mut ids);
        let focused = ids.iter().position(|id| *id == Some(self.focused));
        let mut layout = Layout {
            root,
            focused: PaneId(focused.unwrap_or(0) as u64),
            next_id: ids.len() as u64,
        };
        layout.tidy();
        layout
    }

    fn new_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Drops empty panes. When the focused pane goes, the focus moves to the
    /// pane before it, or to the first one.
    fn tidy(&mut self) {
        let order: Vec<PaneId> = self.panes().iter().map(|pane| pane.id).collect();
        let empty = PaneId(self.new_id());
        let root = std::mem::replace(&mut self.root, Node::Pane(Pane::new(empty, Vec::new(), 0)));
        match root.tidied() {
            Some(root) => self.root = root,
            None => {
                self.focused = empty;
                return;
            }
        }
        if self.pane(self.focused).is_some() {
            return;
        }
        let lost = order.iter().position(|id| *id == self.focused).unwrap_or(0);
        let left = self.panes();
        self.focused = order[..lost]
            .iter()
            .rev()
            .find(|id| left.iter().any(|pane| pane.id == **id))
            .copied()
            .unwrap_or(left[0].id);
    }

    /// Adds `tab` to `pane` at `index`, or at the end, and shows it there.
    /// An unknown pane is the focused one. The focus stays.
    pub fn insert(&mut self, tab: T, pinned: bool, pane: PaneId, index: Option<usize>) -> TabAt {
        let pane = if self.pane(pane).is_some() {
            pane
        } else {
            self.focused
        };
        let into = self
            .root
            .pane_mut(pane)
            .expect("the focused pane is in the tree");
        into.insert(tab, pinned, index);
        TabAt {
            pane,
            index: into.active,
        }
    }

    /// Adds `tab` at the end of the focused pane, which keeps the tab it
    /// shows.
    pub fn append(&mut self, tab: T) {
        if let Some(pane) = self.root.pane_mut(self.focused) {
            pane.tabs.push(tab);
        }
    }

    /// Takes a tab out, and whether it was pinned.
    pub fn remove(&mut self, at: TabAt) -> Option<(T, bool)> {
        let pane = self.root.pane_mut(at.pane)?;
        if at.index >= pane.tabs.len() {
            return None;
        }
        let taken = pane.take(at.index);
        self.tidy();
        Some(taken)
    }

    /// Shows the tab in its pane and focuses the pane.
    pub fn activate(&mut self, at: TabAt) {
        if let Some(pane) = self.root.pane_mut(at.pane)
            && at.index < pane.tabs.len()
        {
            pane.active = at.index;
            self.focused = at.pane;
        }
    }

    /// Pins the tab after the other pinned tabs, or unpins it to sit right
    /// after them. The pane shows the same tab as before.
    pub fn set_pinned(&mut self, at: TabAt, pinned: bool) {
        let Some(pane) = self.root.pane_mut(at.pane) else {
            return;
        };
        if at.index >= pane.tabs.len() || pane.is_pinned(at.index) == pinned {
            return;
        }
        let shown = pane.active;
        let tab = pane.tabs.remove(at.index);
        if pinned {
            pane.pinned += 1;
        } else {
            pane.pinned -= 1;
        }
        let to = pane.pinned - usize::from(pinned);
        pane.tabs.insert(to, tab);
        pane.active = moved_index(shown, at.index, to);
    }
}

/// Where the tab at `index` sits once the tab at `from` moved to `to`.
fn moved_index(index: usize, from: usize, to: usize) -> usize {
    if index == from {
        to
    } else if from < index && index <= to {
        index - 1
    } else if to <= index && index < from {
        index + 1
    } else {
        index
    }
}

impl<T: Slot> Layout<T> {
    /// The panes on screen, in reading order.
    pub fn shown_panes(&self) -> Vec<&Pane<T>> {
        self.panes()
            .into_iter()
            .filter(|pane| pane.shown().is_some())
            .collect()
    }

    /// The pane that shortcuts, the sidebar and new tabs follow. While the
    /// focused pane is off screen, the first one on screen.
    pub fn focused(&self) -> PaneId {
        let on_screen = |id| {
            self.pane(id)
                .is_some_and(|pane: &Pane<T>| pane.shown().is_some())
        };
        if on_screen(self.focused) {
            return self.focused;
        }
        self.shown_panes()
            .first()
            .map_or(self.focused, |pane| pane.id)
    }

    /// The tab on screen in the focused pane.
    pub fn active(&self) -> Option<TabAt> {
        let pane = self.pane(self.focused())?;
        Some(TabAt {
            pane: pane.id,
            index: pane.shown()?,
        })
    }

    /// Focuses `pane` and returns whether that changed anything.
    pub fn focus(&mut self, pane: PaneId) -> bool {
        let changed = self.focused() != pane && self.pane(pane).is_some();
        if changed {
            self.focused = pane;
        }
        changed
    }

    /// Whether a tab of `pane` can split off it. Splitting moves the tab, so
    /// a pane with one tab would only trade places with itself.
    pub fn can_split(&self, pane: PaneId) -> bool {
        self.pane(pane).is_some_and(|pane| pane.open_tabs() > 1)
    }

    /// Moves a tab, shows it where it went and focuses that pane. Returns
    /// its new place, or `None` when nothing moved.
    pub fn move_tab(&mut self, from: TabAt, to: Target) -> Option<TabAt> {
        self.get(from)?;
        let (Target::Strip { pane, .. } | Target::Side { pane, .. }) = to;
        self.pane(pane)?;
        if matches!(to, Target::Side { .. }) && pane == from.pane && !self.can_split(pane) {
            return None;
        }
        let (tab, pinned) = self.root.pane_mut(from.pane)?.take(from.index);
        let into = match to {
            Target::Strip { pane, index } => {
                self.root.pane_mut(pane)?.insert(tab, pinned, index);
                pane
            }
            Target::Side { pane, side } => {
                let id = PaneId(self.new_id());
                let split = SplitId(self.new_id());
                let mut new = Some(Node::Pane(Pane::new(id, vec![tab], usize::from(pinned))));
                let root = std::mem::replace(&mut self.root, Self::default().root);
                self.root = root.split_pane(pane, side, &mut new, split);
                id
            }
        };
        self.focused = into;
        self.tidy();
        let index = self.pane(into)?.active;
        Some(TabAt { pane: into, index })
    }

    /// What to draw. `None` while no tab is open.
    pub fn view(&self) -> Option<View<'_, T>> {
        fn view<T: Slot>(node: &Node<T>) -> Option<View<'_, T>> {
            let split = match node {
                Node::Pane(pane) => return pane.shown().map(|_| View::Pane(pane)),
                Node::Split(split) => split,
            };
            let mut children: Vec<(f32, View<'_, T>)> = split
                .children
                .iter()
                .filter_map(|child| Some((child.share, view(&child.node)?)))
                .collect();
            if children.len() < 2 {
                return children.pop().map(|(_, only)| only);
            }
            let total: f32 = children.iter().map(|(share, _)| share).sum();
            for (share, _) in &mut children {
                *share /= total;
            }
            Some(View::Split {
                id: split.id,
                direction: split.direction,
                children,
            })
        }
        view(&self.root)
    }

    /// Puts the divider after the `divider`th child on screen at `at`, from
    /// 0 to 1 across the split. The two children beside it keep at least
    /// `min` of the split each.
    pub fn resize(&mut self, split: SplitId, divider: usize, at: f32, min: f32) {
        fn on_screen<T: Slot>(node: &Node<T>) -> bool {
            match node {
                Node::Pane(pane) => pane.shown().is_some(),
                Node::Split(split) => split.children.iter().any(|child| on_screen(&child.node)),
            }
        }
        let Some(split) = self.root.split_mut(split) else {
            return;
        };
        let mut shown: Vec<&mut Child<T>> = split
            .children
            .iter_mut()
            .filter(|child| on_screen(&child.node))
            .collect();
        if divider + 1 >= shown.len() || !at.is_finite() {
            return;
        }
        let total: f32 = shown.iter().map(|child| child.share).sum();
        let before: f32 = shown[..divider].iter().map(|child| child.share).sum();
        let pair = shown[divider].share + shown[divider + 1].share;
        let min = (min * total).min(pair / 2.);
        let first = (at * total - before).clamp(min, pair - min);
        shown[divider].share = first;
        shown[divider + 1].share = pair - first;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tab named by a letter. A capital one waits for its connection.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Letter(char);

    impl Slot for Letter {
        fn is_open(&self) -> bool {
            self.0.is_lowercase()
        }
    }

    fn of(tabs: &str) -> Layout<Letter> {
        let mut layout = Layout::default();
        for tab in tabs.chars() {
            let pane = layout.focused;
            layout.insert(Letter(tab), false, pane, None);
        }
        layout
    }

    fn at(layout: &Layout<Letter>, tab: char) -> TabAt {
        layout
            .position(|letter| letter.0 == tab)
            .unwrap_or_else(|| panic!("no tab {tab}"))
    }

    fn split(layout: &mut Layout<Letter>, tab: char, side: Side) {
        let from = at(layout, tab);
        let to = Target::Side {
            pane: from.pane,
            side,
        };
        layout.move_tab(from, to).expect("the pane splits");
    }

    /// The layout as text: `[ab*]` is a pane that shows `b`, `|` puts panes
    /// side by side, `/` stacks them, `!` marks the focused pane and `^` a
    /// pinned tab.
    fn draw(layout: &Layout<Letter>) -> String {
        fn pane(pane: &Pane<Letter>, focused: PaneId) -> String {
            let mut text = String::from("[");
            for (index, tab) in pane.tabs.iter().enumerate() {
                text.push(tab.0);
                if pane.is_pinned(index) {
                    text.push('^');
                }
                if index == pane.active {
                    text.push('*');
                }
            }
            text.push_str(if pane.id == focused { "]!" } else { "]" });
            text
        }
        fn draw_split(split: &Split<Letter>, focused: PaneId) -> String {
            let children: Vec<String> = split
                .children
                .iter()
                .map(|child| match &child.node {
                    Node::Pane(inner) => pane(inner, focused),
                    Node::Split(inner) => format!("({})", draw_split(inner, focused)),
                })
                .collect();
            children.join(match split.direction {
                Direction::Row => " | ",
                Direction::Column => " / ",
            })
        }
        match &layout.root {
            Node::Pane(only) => pane(only, layout.focused),
            Node::Split(outer) => draw_split(outer, layout.focused),
        }
    }

    /// The parts of the outer split.
    fn shares(layout: &Layout<Letter>) -> Vec<f32> {
        match layout.view() {
            Some(View::Split { children, .. }) => {
                children.iter().map(|(share, _)| *share).collect()
            }
            _ => Vec::new(),
        }
    }

    fn outer(layout: &Layout<Letter>) -> SplitId {
        match layout.view() {
            Some(View::Split { id, .. }) => id,
            _ => panic!("nothing is split"),
        }
    }

    fn close(left: &[f32], right: &[f32]) -> bool {
        left.len() == right.len() && left.iter().zip(right).all(|(a, b)| (a - b).abs() < 0.001)
    }

    #[test]
    fn a_split_moves_the_tab_to_the_half_it_names() {
        for (side, drawn) in [
            (Side::Right, "[ac*] | [b*]!"),
            (Side::Left, "[b*]! | [ac*]"),
            (Side::Down, "[ac*] / [b*]!"),
            (Side::Up, "[b*]! / [ac*]"),
        ] {
            let mut layout = of("abc");
            split(&mut layout, 'b', side);
            assert_eq!(draw(&layout), drawn, "{side:?}");
        }
    }

    #[test]
    fn a_pane_with_one_tab_does_not_split_itself() {
        let mut layout = of("a");
        let from = at(&layout, 'a');
        for side in [Side::Left, Side::Right, Side::Up, Side::Down] {
            let to = Target::Side {
                pane: from.pane,
                side,
            };
            assert_eq!(layout.move_tab(from, to), None);
        }
        assert!(!layout.can_split(from.pane));
        assert_eq!(draw(&layout), "[a*]!");

        // A tab that waits for its connection is not on screen, so it does
        // not count.
        let waiting = of("aB");
        assert!(!waiting.can_split(at(&waiting, 'a').pane));
    }

    #[test]
    fn splitting_the_same_way_again_adds_a_sibling_and_halves_only_that_pane() {
        let mut layout = of("abc");
        split(&mut layout, 'c', Side::Right);
        split(&mut layout, 'b', Side::Right);
        assert_eq!(draw(&layout), "[a*] | [b*]! | [c*]");
        assert!(close(&shares(&layout), &[0.25, 0.25, 0.5]));

        let mut layout = of("abcd");
        split(&mut layout, 'd', Side::Right);
        split(&mut layout, 'c', Side::Down);
        assert_eq!(draw(&layout), "([ab*] / [c*]!) | [d*]");
    }

    #[test]
    fn an_emptied_pane_collapses_and_its_sibling_takes_the_room() {
        let mut layout = of("abcd");
        split(&mut layout, 'd', Side::Right);
        split(&mut layout, 'c', Side::Down);
        let gone = at(&layout, 'd');
        assert_eq!(layout.remove(gone).unwrap().0, Letter('d'));
        assert_eq!(draw(&layout), "[ab*] / [c*]!");

        // The focused pane goes: the pane before it is next.
        let gone = at(&layout, 'c');
        layout.remove(gone);
        assert_eq!(draw(&layout), "[ab*]!");

        for tab in ['a', 'b'] {
            let gone = at(&layout, tab);
            layout.remove(gone);
        }
        assert_eq!(draw(&layout), "[]!");
        assert!(layout.active().is_none());
        assert!(layout.view().is_none());
    }

    #[test]
    fn a_dropped_tab_joins_the_strip_where_it_lands() {
        let mut layout = of("abcd");
        split(&mut layout, 'd', Side::Right);
        let (from, to) = (at(&layout, 'a'), at(&layout, 'd'));
        let moved = layout.move_tab(
            from,
            Target::Strip {
                pane: to.pane,
                index: Some(0),
            },
        );
        assert_eq!(draw(&layout), "[bc*] | [a*d]!");
        assert_eq!(moved, Some(at(&layout, 'a')));

        // Moving the last tab out closes the pane.
        for tab in ['a', 'd'] {
            let from = at(&layout, tab);
            let pane = at(&layout, 'b').pane;
            layout.move_tab(from, Target::Strip { pane, index: None });
        }
        assert_eq!(draw(&layout), "[bcad*]!");
    }

    #[test]
    fn a_tab_dropped_on_its_own_strip_ends_where_it_was_dropped() {
        for (tab, index, drawn) in [
            ('a', Some(2), "[bca*d]!"),
            ('d', Some(0), "[d*abc]!"),
            ('b', Some(1), "[ab*cd]!"),
            ('b', None, "[acdb*]!"),
            ('a', Some(99), "[bcda*]!"),
        ] {
            let mut layout = of("abcd");
            let from = at(&layout, tab);
            layout.move_tab(
                from,
                Target::Strip {
                    pane: from.pane,
                    index,
                },
            );
            assert_eq!(draw(&layout), drawn, "{tab} to {index:?}");
        }
    }

    #[test]
    fn closing_a_tab_shows_the_next_one_or_the_last() {
        let mut layout = of("abc");
        layout.activate(at(&layout, 'b'));
        layout.remove(at(&layout, 'b'));
        assert_eq!(draw(&layout), "[ac*]!");
        layout.remove(at(&layout, 'a'));
        assert_eq!(draw(&layout), "[c*]!");
    }

    #[test]
    fn pinned_tabs_stay_first() {
        let mut layout = of("abcd");
        layout.set_pinned(at(&layout, 'c'), true);
        layout.set_pinned(at(&layout, 'b'), true);
        assert_eq!(draw(&layout), "[c^b^ad*]!");

        // A new tab cannot go before them, nor can a drop.
        let pane = layout.focused;
        layout.insert(Letter('e'), false, pane, Some(0));
        assert_eq!(draw(&layout), "[c^b^e*ad]!");
        layout.move_tab(
            at(&layout, 'c'),
            Target::Strip {
                pane,
                index: Some(4),
            },
        );
        assert_eq!(draw(&layout), "[b^c^*ead]!");

        // A pinned tab keeps its pin in another pane.
        split(&mut layout, 'c', Side::Right);
        assert_eq!(draw(&layout), "[b^e*ad] | [c^*]!");
        layout.set_pinned(at(&layout, 'b'), false);
        layout.set_pinned(at(&layout, 'c'), false);
        assert_eq!(draw(&layout), "[be*ad] | [c*]!");
    }

    #[test]
    fn waiting_tabs_keep_their_place_but_not_the_screen() {
        let mut layout = of("aBc");
        split(&mut layout, 'B', Side::Right);
        assert_eq!(draw(&layout), "[ac*] | [B*]!");
        assert_eq!(layout.shown_panes().len(), 1);
        assert!(matches!(layout.view(), Some(View::Pane(_))));
        assert_eq!(
            layout.active(),
            Some(at(&layout, 'c')),
            "the focus is on a pane that shows something"
        );

        // Its connection opens.
        let waiting = at(&layout, 'B');
        *layout.get_mut(waiting).unwrap() = Letter('b');
        assert_eq!(layout.shown_panes().len(), 2);
        assert_eq!(layout.active(), Some(at(&layout, 'b')));

        // A waiting active tab hands the pane to its neighbour.
        let mut layout = of("abc");
        layout.activate(at(&layout, 'b'));
        *layout.get_mut(at(&layout, 'b')).unwrap() = Letter('B');
        assert_eq!(layout.active(), Some(at(&layout, 'c')));
        *layout.get_mut(at(&layout, 'c')).unwrap() = Letter('C');
        assert_eq!(layout.active(), Some(at(&layout, 'a')));
    }

    #[test]
    fn a_divider_moves_room_between_its_two_neighbours() {
        let mut layout = of("abc");
        split(&mut layout, 'c', Side::Right);
        split(&mut layout, 'b', Side::Right);
        let id = outer(&layout);
        layout.resize(id, 0, 0.4, 0.1);
        assert!(close(&shares(&layout), &[0.4, 0.1, 0.5]));
        layout.resize(id, 0, 0.99, 0.1);
        assert!(close(&shares(&layout), &[0.4, 0.1, 0.5]), "the minimum");
        layout.resize(id, 1, 0.8, 0.1);
        assert!(close(&shares(&layout), &[0.4, 0.4, 0.2]));

        // A hidden pane keeps its share and is left out of the drag.
        *layout.get_mut(at(&layout, 'b')).unwrap() = Letter('B');
        layout.resize(id, 0, 0.5, 0.1);
        assert!(close(&shares(&layout), &[0.5, 0.5]));
        *layout.get_mut(at(&layout, 'B')).unwrap() = Letter('b');
        assert!(close(&shares(&layout), &[0.3, 0.4, 0.3]));
    }

    #[test]
    fn the_edge_a_drop_is_nearest_to_splits_there() {
        assert_eq!(Side::at(0.5, 0.5), None);
        assert_eq!(Side::at(0.1, 0.5), Some(Side::Left));
        assert_eq!(Side::at(0.9, 0.5), Some(Side::Right));
        assert_eq!(Side::at(0.5, 0.1), Some(Side::Up));
        assert_eq!(Side::at(0.5, 0.9), Some(Side::Down));
        assert_eq!(Side::at(0.05, 0.1), Some(Side::Left));
        assert_eq!(Side::at(0.1, 0.05), Some(Side::Up));
    }

    #[test]
    fn a_layout_survives_a_save() {
        let mut layout = of("abcd");
        layout.set_pinned(at(&layout, 'a'), true);
        split(&mut layout, 'd', Side::Right);
        split(&mut layout, 'c', Side::Down);
        layout.resize(outer(&layout), 0, 0.7, 0.1);
        let json = serde_json::to_string(&layout).unwrap();
        let back: Layout<Letter> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, layout);
        let kept = back.filter_map(|tab| Some(tab.clone()));
        assert_eq!(draw(&kept), draw(&layout));
        assert_eq!(shares(&kept), shares(&layout));
    }

    #[test]
    fn a_layout_without_some_tabs_is_still_sound() {
        let mut layout = of("abcd");
        layout.set_pinned(at(&layout, 'a'), true);
        split(&mut layout, 'd', Side::Right);
        layout.activate(at(&layout, 'c'));
        let without = |gone: &str| {
            let kept = layout.filter_map(|tab| (!gone.contains(tab.0)).then(|| tab.clone()));
            draw(&kept)
        };
        assert_eq!(without("d"), "[a^bc*]!");
        assert_eq!(without("a"), "[bc*]! | [d*]");
        assert_eq!(without("c"), "[a^b*]! | [d*]");
        assert_eq!(without("abc"), "[d*]!");
        assert_eq!(without("abcd"), "[]!");
    }

    #[test]
    fn a_damaged_file_does_not_break_the_tree() {
        let layout: Layout<Letter> = serde_json::from_str(
            r#"{"root": {"split": {"id": 1, "direction": "row", "children": [
                {"share": -3.0, "node": {"pane":
                    {"id": 2, "tabs": ["a", "b"], "pinned": 9, "active": 7}}},
                {"share": 1.0, "node": {"pane":
                    {"id": 3, "tabs": [], "pinned": 0, "active": 0}}}
            ]}}, "focused": 3, "next_id": 1}"#,
        )
        .unwrap();
        let mut layout = layout.filter_map(|tab| Some(tab.clone()));
        assert_eq!(draw(&layout), "[a^*b^]!");
        split(&mut layout, 'b', Side::Right);
        assert_eq!(draw(&layout), "[a^*] | [b^*]!");
        assert_ne!(at(&layout, 'a').pane, at(&layout, 'b').pane);
    }

    #[test]
    fn panes_with_the_same_id_in_a_file_come_apart() {
        let last = u64::MAX;
        let layout: Layout<Letter> = serde_json::from_str(&format!(
            r#"{{"root": {{"split": {{"id": {last}, "direction": "row", "children": [
                {{"share": 1.0, "node": {{"pane":
                    {{"id": 2, "tabs": ["a"], "pinned": 0, "active": 0}}}}}},
                {{"share": 1.0, "node": {{"pane":
                    {{"id": 2, "tabs": ["b", "c"], "pinned": 0, "active": 1}}}}}}
            ]}}}}, "focused": 2, "next_id": {last}}}"#
        ))
        .unwrap();
        let mut layout = layout.filter_map(|tab| Some(tab.clone()));
        assert_eq!(draw(&layout), "[a*]! | [bc*]");
        let second = at(&layout, 'b');
        assert_eq!(layout.get(second), Some(&Letter('b')));
        layout.activate(second);
        assert_eq!(draw(&layout), "[a*] | [b*c]!");
        split(&mut layout, 'c', Side::Down);
        assert_eq!(draw(&layout), "[a*] | ([b*] / [c*]!)");

        // Nor do the tabs of a layout that was saved without any.
        let mut layout = Layout::<Letter>::default().filter_map(|tab| Some(tab.clone()));
        for tab in ['d', 'e'] {
            layout.insert(Letter(tab), false, layout.focused, None);
        }
        split(&mut layout, 'e', Side::Right);
        assert_eq!(draw(&layout), "[d*] | [e*]!");
    }
}
