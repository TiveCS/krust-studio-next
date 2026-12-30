use std::{collections::HashMap, ops::Range, sync::Arc};

use super::{Anchor, PAGE_ROWS, Rows};
use crate::model::{Cell, ResultSet};

/// The pages of one query that the grid holds, and the page to read next.
///
/// Reads go one at a time, nearest the viewport first, and cover half a page
/// beyond each edge of the viewport. The cache keeps at most `capacity`
/// pages and drops the ones farthest from the viewport, so memory stays flat
/// however far the user scrolls.
pub struct PageCache {
    /// Shared with the actions that work on [`Rows`].
    pages: HashMap<u64, Arc<ResultSet>>,
    reading: Option<Ticket>,
    generation: u64,
    capacity: usize,
}

/// A page read in flight. [`PageCache::clear`] makes every earlier ticket
/// stale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    generation: u64,
    pub page: u64,
}

impl PageCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            pages: HashMap::new(),
            reading: None,
            generation: 0,
            capacity: capacity.max(1),
        }
    }

    /// Drops every page and forgets the read in flight. Its result, and the
    /// result of any call started under an earlier [`generation`], is then
    /// stale.
    ///
    /// [`generation`]: Self::generation
    pub fn clear(&mut self) {
        self.pages.clear();
        self.reading = None;
        self.generation += 1;
    }

    /// Counts the clears so far. A call that started under another
    /// generation answered an older query.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// How many pages the cache holds.
    pub fn len(&self) -> usize {
        self.pages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }

    /// The cells of row `row`, when its page is held.
    pub fn row(&self, row: u64) -> Option<&[Cell]> {
        let page = self.pages.get(&(row / PAGE_ROWS))?;
        let index = (row % PAGE_ROWS) as usize;
        (index < page.len()).then(|| page.row(index))
    }

    /// A held row to read `page` from: the last row of the page before when
    /// that page is full, else the first row of the page after.
    pub fn anchor(&self, page: u64) -> Option<Anchor<'_>> {
        anchor(&self.pages, page)
    }

    /// The rows at `ranges`, which are in order and apart, from the held
    /// pages. [`Rows::read`] fetches the ones that are missing.
    pub fn rows(&self, ranges: impl IntoIterator<Item = Range<u64>>) -> Rows {
        Rows::new(ranges, self.pages.clone())
    }

    /// Every held row with its position, in no order.
    pub fn held(&self) -> impl Iterator<Item = (u64, &[Cell])> {
        self.pages
            .iter()
            .flat_map(|(page, rows)| (page * PAGE_ROWS..).zip(rows.rows()))
    }

    /// The next page to read for the rows in `viewport` of a grid that shows
    /// `total` rows. `None` while a read is in flight, or when every page
    /// near the viewport is held.
    pub fn next(&mut self, viewport: Range<u64>, total: u64) -> Option<Ticket> {
        if self.reading.is_some() {
            return None;
        }
        let page = wanted(&viewport, total)
            .filter(|page| !self.pages.contains_key(page))
            .min_by_key(|page| distance(*page, &viewport))?;
        let ticket = Ticket {
            generation: self.generation,
            page,
        };
        self.reading = Some(ticket);
        Some(ticket)
    }

    /// Takes the outcome of a read: its rows, or `None` when it failed.
    /// Returns `false`, and keeps nothing, when the ticket is stale.
    pub fn finish(
        &mut self,
        ticket: Ticket,
        rows: Option<ResultSet>,
        viewport: Range<u64>,
    ) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        if self.reading == Some(ticket) {
            self.reading = None;
        }
        if let Some(rows) = rows {
            self.pages.insert(ticket.page, Arc::new(rows));
            while self.pages.len() > self.capacity {
                let farthest = *self
                    .pages
                    .keys()
                    .max_by_key(|page| distance(**page, &viewport))
                    .expect("the cache is over capacity, so it holds a page");
                self.pages.remove(&farthest);
            }
        }
        true
    }
}

/// See [`PageCache::anchor`].
pub(super) fn anchor(pages: &HashMap<u64, Arc<ResultSet>>, page: u64) -> Option<Anchor<'_>> {
    let before = page
        .checked_sub(1)
        .and_then(|before| pages.get(&before))
        .filter(|before| before.len() as u64 == PAGE_ROWS);
    if let Some(before) = before {
        return Some(Anchor::After(before.row(before.len() - 1)));
    }
    let after = pages.get(&(page + 1)).filter(|after| !after.is_empty())?;
    Some(Anchor::Before(after.row(0)))
}

/// The pages that hold the viewport and half a page beyond each edge.
fn wanted(viewport: &Range<u64>, total: u64) -> Range<u64> {
    let start = viewport.start.saturating_sub(PAGE_ROWS / 2);
    let end = viewport.end.saturating_add(PAGE_ROWS / 2).min(total);
    if start >= end {
        return 0..0;
    }
    start / PAGE_ROWS..(end - 1) / PAGE_ROWS + 1
}

/// How far page `page` lies from the viewport, in rows. 0 when they overlap.
fn distance(page: u64, viewport: &Range<u64>) -> u64 {
    let (start, end) = (page * PAGE_ROWS, (page + 1) * PAGE_ROWS);
    if end <= viewport.start {
        viewport.start - end + 1
    } else if start >= viewport.end {
        start - viewport.end + 1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Column, ColumnKind};

    /// A page of `len` rows whose single cell is the row number.
    fn page(page: u64, len: u64) -> ResultSet {
        let mut set = ResultSet::new(vec![Column {
            name: "n".into(),
            db_type: "bigint".into(),
            kind: ColumnKind::Integer,
        }]);
        for row in 0..len {
            set.push_row([Cell::Text((page * PAGE_ROWS + row).to_string())]);
        }
        set
    }

    /// Reads every page `next` asks for until it asks for none.
    fn fill(cache: &mut PageCache, viewport: Range<u64>, total: u64) -> Vec<u64> {
        let mut read = Vec::new();
        while let Some(ticket) = cache.next(viewport.clone(), total) {
            read.push(ticket.page);
            assert!(cache.finish(ticket, Some(page(ticket.page, PAGE_ROWS)), viewport.clone()));
        }
        read
    }

    #[test]
    fn reads_the_visible_page_first_then_half_a_page_around_it() {
        let mut cache = PageCache::new(20);
        // Rows 980..1010 straddle pages 1 and 2; the lookahead reaches 730..1260.
        assert_eq!(fill(&mut cache, 980..1010, 1_000_000), [1, 2]);
        // Near the top, page 0 is visible and page 1 is the lookahead.
        let mut cache = PageCache::new(20);
        assert_eq!(fill(&mut cache, 300..330, 1_000_000), [0, 1]);
        assert_eq!(cache.row(301), Some(&[Cell::Text("301".into())][..]));
        assert_eq!(cache.row(1000), None);
    }

    #[test]
    fn one_read_runs_at_a_time() {
        let mut cache = PageCache::new(20);
        let first = cache.next(0..30, 1_000_000).unwrap();
        assert_eq!(first.page, 0);
        assert_eq!(cache.next(0..30, 1_000_000), None, "page 0 is in flight");
        // A failed read frees the slot, and the page is asked for again.
        assert!(cache.finish(first, None, 0..30));
        assert_eq!(cache.next(0..30, 1_000_000).unwrap().page, 0);
    }

    #[test]
    fn reads_stop_at_the_last_row() {
        let mut cache = PageCache::new(20);
        assert_eq!(fill(&mut cache, 0..30, 3), [0]);
        let mut cache = PageCache::new(20);
        assert_eq!(fill(&mut cache, 0..0, 0), Vec::<u64>::new());
        // A viewport past the end, before the grid catches up, reads nothing.
        let mut cache = PageCache::new(20);
        assert_eq!(fill(&mut cache, 2_000..2_030, 1_200), Vec::<u64>::new());
    }

    #[test]
    fn a_read_from_before_a_clear_is_dropped() {
        let mut cache = PageCache::new(20);
        let old = cache.next(0..30, 1_000).unwrap();
        cache.clear();
        let new = cache.next(0..30, 1_000).unwrap();
        assert_eq!(new.page, 0);
        assert_ne!(old, new);
        assert!(!cache.finish(old, Some(page(0, 3)), 0..30));
        assert!(cache.is_empty(), "the stale page was not kept");
        assert_eq!(
            cache.next(0..30, 1_000),
            None,
            "the new read is still in flight"
        );
        assert!(cache.finish(new, Some(page(0, PAGE_ROWS)), 0..30));
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn memory_stays_flat_over_a_long_scroll() {
        let mut cache = PageCache::new(20);
        let mut read = 0;
        for start in (0..1_000_000).step_by(37) {
            let viewport = start..(start + 30).min(1_000_000);
            read += fill(&mut cache, viewport.clone(), 1_000_000).len();
            assert!(cache.len() <= 20, "{} pages at row {start}", cache.len());
            // The rows on screen are always held.
            assert!(cache.row(viewport.start).is_some());
            assert!(cache.row(viewport.end - 1).is_some());
        }
        assert_eq!(read, 2_000, "every page was read once");
        // The pages kept are the ones just behind the viewport.
        assert!(cache.row(999_999).is_some());
        assert!(cache.row(990_000).is_some());
        assert!(cache.row(989_999).is_none());
    }

    #[test]
    fn a_page_anchors_on_the_full_page_before_it_or_the_page_after_it() {
        let mut cache = PageCache::new(20);
        assert_eq!(cache.anchor(3), None, "nothing held");
        for (page, len) in [(2, PAGE_ROWS), (5, PAGE_ROWS)] {
            let ticket = Ticket {
                generation: cache.generation(),
                page,
            };
            assert!(cache.finish(ticket, Some(self::page(page, len)), 0..30));
        }
        let last_of_2 = [Cell::Text((3 * PAGE_ROWS - 1).to_string())];
        let first_of_5 = [Cell::Text((5 * PAGE_ROWS).to_string())];
        assert_eq!(cache.anchor(3), Some(Anchor::After(&last_of_2[..])));
        assert_eq!(cache.anchor(4), Some(Anchor::Before(&first_of_5[..])));
        assert_eq!(cache.anchor(0), None);

        // A short page is the end of the rows, so nothing follows it.
        let mut cache = PageCache::new(20);
        let ticket = Ticket {
            generation: cache.generation(),
            page: 0,
        };
        assert!(cache.finish(ticket, Some(page(0, 3)), 0..30));
        assert_eq!(cache.anchor(1), None);
    }
}
