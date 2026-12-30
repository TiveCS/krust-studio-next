use std::{collections::HashMap, ops::Range, sync::Arc};

use super::{Anchor, PAGE_ROWS, Query, pages::anchor};
use crate::{
    model::{Cell, Column, ResultSet},
    sql::{SqlDriver, SqlError, TableRef},
};

/// The most text one read of [`Rows`] may hold.
const MAX_BYTES: usize = 256 * 1024 * 1024;

/// The rows at some positions of a query, for an action on all of them. It
/// starts from the pages the grid holds, shares them, and [`read`] fetches
/// the others, so the action sees every row it was asked for whatever the
/// grid scrolls to meanwhile.
///
/// [`read`]: Rows::read
#[derive(Clone, Debug)]
pub struct Rows {
    /// In order and apart. The last one may end at `u64::MAX`, for "to the
    /// end of the table".
    ranges: Vec<Range<u64>>,
    pages: HashMap<u64, Arc<ResultSet>>,
}

/// Why the rows could not be read.
#[derive(Debug)]
pub enum RowsError {
    /// More rows than the limit.
    TooMany,
    /// The rows hold more text than fits in memory comfortably.
    TooBig,
    Sql(SqlError),
}

impl Rows {
    pub(super) fn new(
        ranges: impl IntoIterator<Item = Range<u64>>,
        pages: HashMap<u64, Arc<ResultSet>>,
    ) -> Self {
        let ranges = ranges.into_iter().filter(|range| !range.is_empty());
        Self {
            ranges: ranges.collect(),
            pages,
        }
    }

    /// The rows with their positions, in order. Positions past the end of
    /// the table have none.
    pub fn iter(&self) -> impl Iterator<Item = (u64, &[Cell])> {
        self.ranges.iter().flat_map(|range| {
            (range.start..range.end).map_while(|row| {
                let page = self.pages.get(&(row / PAGE_ROWS))?;
                let index = (row % PAGE_ROWS) as usize;
                (index < page.len()).then(|| (row, page.row(index)))
            })
        })
    }

    /// How many rows are here.
    pub fn len(&self) -> usize {
        let in_range = |range: &Range<u64>| -> u64 {
            pages_of(range)
                .map_while(|page| {
                    let first = page * PAGE_ROWS;
                    let end = first + self.pages.get(&page)?.len() as u64;
                    Some(range.end.min(end).saturating_sub(range.start.max(first)))
                })
                .sum()
        };
        self.ranges.iter().map(in_range).sum::<u64>() as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether every row is here.
    pub fn is_complete(&self) -> bool {
        self.missing().is_none()
    }

    /// The number of rows in the table, when these rows reach its end.
    pub fn end(&self) -> Option<u64> {
        self.walk()
            .map_while(|(page, held)| Some((page, held?.len() as u64)))
            .find(|(_, len)| *len < PAGE_ROWS)
            .map(|(page, len)| page * PAGE_ROWS + len)
    }

    /// The first page to read.
    fn missing(&self) -> Option<u64> {
        for (page, held) in self.walk() {
            match held {
                None => return Some(page),
                // A short page is the last one, so nothing follows it.
                Some(held) if (held.len() as u64) < PAGE_ROWS => return None,
                Some(_) => {}
            }
        }
        None
    }

    /// The pages of the ranges, in order. A page that two ranges share comes
    /// twice.
    fn walk(&self) -> impl Iterator<Item = (u64, Option<&ResultSet>)> {
        self.ranges
            .iter()
            .flat_map(pages_of)
            .map(|page| (page, self.pages.get(&page).map(Arc::as_ref)))
    }

    /// Reads the pages that are missing, one after the other. Fails, and
    /// reads no further, past `limit` rows.
    pub async fn read(
        mut self,
        driver: &dyn SqlDriver,
        query: &Query,
        table: &TableRef,
        columns: &[Column],
        primary_key: &[String],
        limit: usize,
    ) -> Result<Self, RowsError> {
        let mut bytes = 0;
        while let Some(page) = self.missing() {
            if self.len() > limit {
                return Err(RowsError::TooMany);
            }
            if bytes > MAX_BYTES {
                return Err(RowsError::TooBig);
            }
            let anchor: Option<Anchor<'_>> = anchor(&self.pages, page);
            let browse = query.page(table, columns, primary_key, page, anchor);
            let read = driver.browse(&browse).await.map_err(RowsError::Sql)?;
            bytes += read.rows().flatten().map(size).sum::<usize>();
            self.pages.insert(page, Arc::new(read));
        }
        if self.len() > limit {
            return Err(RowsError::TooMany);
        }
        Ok(self)
    }
}

/// The pages that hold `range`, which is not empty.
fn pages_of(range: &Range<u64>) -> Range<u64> {
    range.start / PAGE_ROWS..(range.end - 1) / PAGE_ROWS + 1
}

fn size(cell: &Cell) -> usize {
    size_of::<Cell>()
        + match cell {
            Cell::Null => 0,
            Cell::Text(text) => text.len(),
            Cell::Bytes { preview, .. } => preview.len(),
        }
}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)] // One range is what most of these ask for.
mod tests {
    use super::*;
    use crate::{model::ColumnKind, sql::browse::PageCache};

    fn column() -> Column {
        Column {
            name: "n".into(),
            db_type: "bigint".into(),
            kind: ColumnKind::Integer,
        }
    }

    /// A cache that holds `pages`, each as its number and its length. The
    /// single cell of a row is its position.
    fn cache(pages: &[(u64, u64)]) -> PageCache {
        let mut cache = PageCache::new(20);
        for &(page, len) in pages {
            let mut set = ResultSet::new(vec![column()]);
            for row in 0..len {
                set.push_row([Cell::Text((page * PAGE_ROWS + row).to_string())]);
            }
            let viewport = page * PAGE_ROWS..page * PAGE_ROWS + 1;
            let ticket = cache.next(viewport.clone(), u64::MAX).unwrap();
            assert_eq!(ticket.page, page);
            cache.finish(ticket, Some(set), viewport);
        }
        cache
    }

    fn positions(rows: &Rows) -> Vec<u64> {
        assert_eq!(rows.len(), rows.iter().count());
        rows.iter()
            .map(|(row, cells)| {
                assert_eq!(cells, [Cell::Text(row.to_string())]);
                row
            })
            .collect()
    }

    #[test]
    fn held_rows_come_back_in_order_with_their_positions() {
        let cache = cache(&[(0, 500), (1, 500)]);
        let rows = cache.rows(vec![2..4, 9..10, 499..502]);
        assert!(rows.is_complete());
        assert_eq!(positions(&rows), [2, 3, 9, 499, 500, 501]);
        assert_eq!(rows.end(), None);
        assert!(!cache.rows(vec![2..4, 1_000..1_001]).is_complete());
    }

    #[test]
    fn rows_stop_at_the_real_end_of_the_table() {
        let cache = cache(&[(0, 500), (1, 3)]);
        for end in [505, u64::MAX] {
            let rows = cache.rows(vec![501..end]);
            assert!(rows.is_complete(), "nothing follows a short page");
            assert_eq!(positions(&rows), [501, 502]);
            assert_eq!(rows.end(), Some(503));
        }
        // An action that stays inside the table does not learn its size.
        assert_eq!(cache.rows(vec![1..4]).end(), None);
    }
}
