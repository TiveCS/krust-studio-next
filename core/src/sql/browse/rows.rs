use std::{collections::HashMap, ops::Range, sync::Arc};

use super::{PAGE_ROWS, PageRead, Query};
use crate::{
    model::{Cell, Column, ColumnKind, Filter, Op, ResultSet},
    sql::{Browse, SqlDriver, SqlError, TableRef},
};

/// The most text one read of [`Rows`] may hold.
const MAX_BYTES: usize = 256 * 1024 * 1024;

/// How many rows one read of whole binary values asks for.
const WHOLE_AT_ONCE: usize = 200;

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
    /// The server no longer has the rows that the grid shows.
    Changed,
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
                // A short page is the last one: no page before a held one
                // is ever short. See [`PageRead::page`].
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
            let read = PageRead::new(&self.pages, query, table, columns, primary_key, page);
            let rows = driver.browse(&read.browse).await.map_err(RowsError::Sql)?;
            let read = read.page(rows).ok_or(RowsError::Changed)?;
            bytes += read.rows().flatten().map(size).sum::<usize>();
            self.pages.insert(page, Arc::new(read));
        }
        if self.len() > limit {
            return Err(RowsError::TooMany);
        }
        Ok(self)
    }

    /// How many bytes the binary values among `columns` have, of the rows
    /// that hold only the start of one.
    pub fn cut_bytes(&self, columns: Range<usize>) -> u64 {
        self.iter()
            .map(|(_, cells)| &cells[columns.clone()])
            .filter(|cells| cells.iter().any(Cell::is_cut))
            .flatten()
            .map(|cell| match cell {
                Cell::Bytes { len, .. } => *len,
                Cell::Null | Cell::Text(_) => 0,
            })
            .sum()
    }

    /// Reads the binary values among `wanted` that the rows hold only the
    /// start of, and puts them in whole. Finds each row by its primary key; a
    /// row whose key is binary itself keeps the start.
    pub async fn read_whole(
        mut self,
        driver: &dyn SqlDriver,
        table: &TableRef,
        columns: &[Column],
        primary_key: &[String],
        wanted: Range<usize>,
    ) -> Result<Self, RowsError> {
        let keys: Vec<usize> = primary_key
            .iter()
            .filter_map(|key| columns.iter().position(|column| column.name == *key))
            .collect();
        let binaries: Vec<usize> = wanted
            .filter(|&column| columns[column].kind == ColumnKind::Binary)
            .collect();
        let read_columns: Vec<Column> = keys
            .iter()
            .chain(&binaries)
            .map(|&column| columns[column].clone())
            .collect();
        let places: Vec<(u64, Vec<String>)> = self
            .iter()
            .filter(|(_, cells)| binaries.iter().any(|&column| cells[column].is_cut()))
            .filter_map(|(row, cells)| Some((row, texts(keys.iter().map(|&key| &cells[key]))?)))
            .filter(|(_, key)| !key.is_empty())
            .collect();
        for places in places.chunks(WHOLE_AT_ONCE) {
            let one = |key: &Vec<String>| {
                let equal = primary_key
                    .iter()
                    .zip(key)
                    .map(|(name, value)| Filter::Cond {
                        column: name.clone(),
                        op: Op::Eq(value.clone()),
                    });
                Filter::And(equal.collect())
            };
            let read = driver
                .browse(&Browse {
                    table: table.clone(),
                    columns: read_columns.clone(),
                    filter: Some(Filter::Or(places.iter().map(|(_, key)| one(key)).collect())),
                    sort: Vec::new(),
                    primary_key: primary_key.to_vec(),
                    limit: u32::MAX,
                    offset: 0,
                    seek: None,
                    keep_bytes: usize::MAX,
                })
                .await
                .map_err(RowsError::Sql)?;
            let whole: HashMap<Vec<String>, &[Cell]> = read
                .rows()
                .filter_map(|cells| {
                    let (key, values) = cells.split_at(keys.len());
                    Some((texts(key.iter())?, values))
                })
                .collect();
            for (row, key) in places {
                let values = whole.get(key).ok_or(RowsError::Changed)?;
                let page = self.pages.get_mut(&(row / PAGE_ROWS));
                let page = Arc::make_mut(page.expect("the row came from a held page"));
                for (&column, value) in binaries.iter().zip(*values) {
                    let cell = page.cell_mut((row % PAGE_ROWS) as usize, column);
                    if !starts_as(value, cell) {
                        return Err(RowsError::Changed);
                    }
                    *cell = value.clone();
                }
            }
        }
        Ok(self)
    }
}

/// The pages that hold `range`, which is not empty.
fn pages_of(range: &Range<u64>) -> Range<u64> {
    range.start / PAGE_ROWS..(range.end - 1) / PAGE_ROWS + 1
}

/// The text of each cell, or `None` when one is not text.
fn texts<'a>(cells: impl Iterator<Item = &'a Cell>) -> Option<Vec<String>> {
    cells
        .map(|cell| match cell {
            Cell::Text(text) => Some(text.clone()),
            Cell::Null | Cell::Bytes { .. } => None,
        })
        .collect()
}

/// Whether `whole` is the value that `held` holds the start of.
fn starts_as(whole: &Cell, held: &Cell) -> bool {
    match (whole, held) {
        (
            Cell::Bytes { len, preview },
            Cell::Bytes {
                len: held,
                preview: start,
            },
        ) => len == held && preview.starts_with(start),
        (whole, held) => whole == held,
    }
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
    use crate::sql::browse::PageCache;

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
            cache.finish(ticket, Some(set), viewport, |_| false);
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
