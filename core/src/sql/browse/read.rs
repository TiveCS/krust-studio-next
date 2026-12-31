use std::{collections::HashMap, sync::Arc};

use super::{Anchor, PAGE_ROWS, Query};
use crate::{
    model::{Cell, Column, ResultSet},
    sql::{Browse, TableRef},
};

/// The read of one page. Beside a held page it also reads the row where the
/// two meet, so the answer tells whether the page still belongs there: rows
/// that another client added or deleted move every row after them, and a
/// page read by its place would then repeat rows or miss some.
///
/// Without a primary key the rows have no order to check.
#[derive(Clone, Debug)]
pub struct PageRead {
    pub browse: Browse,
    /// The place of each primary key column in a row.
    key: Vec<usize>,
    /// The key of the held row before the page. The read returns it first.
    lead: Option<Vec<Cell>>,
    /// The key of the held row after the page. The read returns it last.
    tail: Option<Vec<Cell>>,
    /// The page has this many rows: it ends where a held page starts.
    rows: Option<usize>,
}

impl PageRead {
    pub(super) fn new(
        pages: &HashMap<u64, Arc<ResultSet>>,
        query: &Query,
        table: &TableRef,
        columns: &[Column],
        primary_key: &[String],
        page: u64,
    ) -> Self {
        let place = |name: &String| columns.iter().position(|column| column.name == *name);
        let key: Vec<usize> = primary_key.iter().filter_map(place).collect();
        let keyed = !key.is_empty();
        let before = page
            .checked_sub(1)
            .and_then(|before| pages.get(&before))
            .filter(|before| keyed && before.len() as u64 == PAGE_ROWS)
            .map(|before| before.row(before.len() - 1));
        let after = pages
            .get(&(page + 1))
            .filter(|after| keyed && !after.is_empty())
            .map(|after| after.row(0));
        // Next to a held page, the read seeks from that page's edge row
        // instead of making the server skip every row before it.
        let anchor = match (before, after) {
            (Some(row), _) => Some(Anchor::After(row)),
            (None, Some(row)) => Some(Anchor::Before(row)),
            (None, None) => None,
        };
        let mut browse = query.page(table, columns, primary_key, page, anchor);
        let key_of = |row: &[Cell]| key.iter().map(|&at| row[at].clone()).collect::<Vec<_>>();
        let sought = browse.seek.is_some();
        let lead = before.filter(|_| !sought).map(key_of);
        if lead.is_some() {
            browse.offset -= 1;
            browse.limit += 1;
        }
        let backward = sought && before.is_none();
        let tail = after.filter(|_| !backward).map(key_of);
        // A backward read of the first page asks for a row too many, to find
        // rows that are new above it.
        if tail.is_some() || (backward && page == 0) {
            browse.limit += 1;
        }
        Self {
            rows: after.map(|_| PAGE_ROWS as usize),
            browse,
            key,
            lead,
            tail,
        }
    }

    /// The rows of the page from what the server returned, or `None` when
    /// they no longer fit beside the held pages.
    pub fn page(&self, read: ResultSet) -> Option<ResultSet> {
        let is = |row: usize, key: &[Cell]| {
            row < read.len()
                && self
                    .key
                    .iter()
                    .zip(key)
                    .all(|(&at, cell)| read.row(row)[at] == *cell)
        };
        let mut page = 0..read.len();
        if let Some(lead) = &self.lead {
            is(0, lead).then_some(())?;
            page.start += 1;
        }
        if let Some(tail) = &self.tail {
            is(page.end.checked_sub(1)?, tail).then_some(())?;
            page.end -= 1;
        }
        if self.rows.is_some_and(|rows| rows != page.len()) {
            return None;
        }
        if page == (0..read.len()) {
            return Some(read);
        }
        let mut rows = ResultSet::new(read.columns().to_vec());
        for row in page {
            rows.push_row(read.row(row).iter().cloned());
        }
        Some(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{ColumnKind, Direction, Sort},
        sql::browse::PageCache,
    };

    fn columns() -> Vec<Column> {
        let column = |name: &str, kind| Column {
            name: name.into(),
            db_type: String::new(),
            kind,
        };
        vec![
            column("n", ColumnKind::Integer),
            column("score", ColumnKind::Float),
        ]
    }

    fn rows(numbers: impl IntoIterator<Item = u64>) -> ResultSet {
        let mut set = ResultSet::new(columns());
        for n in numbers {
            set.push_row([Cell::Text(n.to_string()), Cell::Text("0.5".into())]);
        }
        set
    }

    /// The read of `page` when the grid holds `held`, sorted by `sort`.
    fn read(held: &[u64], page: u64, sort: Option<&str>) -> PageRead {
        let mut cache = PageCache::new(20);
        for &page in held {
            let first = page * PAGE_ROWS;
            let ticket = cache.next(first..first + 1, u64::MAX).unwrap();
            cache.finish(
                ticket,
                Some(rows(first..first + PAGE_ROWS)),
                first..first + 1,
                |_| true,
            );
        }
        let query = Query {
            filter: None,
            sort: sort.map(|column| Sort {
                column: column.into(),
                direction: Direction::Asc,
            }),
        };
        cache.read(
            page,
            &query,
            &TableRef::new("s", "t"),
            &columns(),
            &["n".into()],
        )
    }

    fn shape(read: &PageRead) -> (u64, u32, Option<bool>) {
        let backward = read.browse.seek.as_ref().map(|seek| seek.backward);
        (read.browse.offset, read.browse.limit, backward)
    }

    #[test]
    fn a_page_between_held_pages_must_meet_both() {
        let middle = read(&[1, 3], 2, None);
        assert_eq!(
            shape(&middle),
            (0, 501, Some(false)),
            "from the page before"
        );
        assert_eq!(middle.page(rows(1_000..1_501)), Some(rows(1_000..1_500)));
        // Another client deleted a row, added one, or deleted the rest.
        let added = (1_000..1_100).chain([9]).chain(1_100..1_500);
        for other in [rows(1_001..1_502), rows(added), rows([])] {
            assert!(middle.page(other).is_none());
        }
    }

    #[test]
    fn a_page_before_a_held_one_must_be_full() {
        let page = read(&[3], 2, None);
        assert_eq!(shape(&page), (0, 500, Some(true)));
        assert_eq!(page.page(rows(1_000..1_500)), Some(rows(1_000..1_500)));
        assert_eq!(page.page(rows(1_001..1_500)), None);
        // The first page also shows when rows are new above it.
        let first = read(&[1], 0, None);
        assert_eq!(shape(&first), (0, 501, Some(true)));
        assert_eq!(first.page(rows(0..500)), Some(rows(0..500)));
        assert_eq!(first.page(rows(0..501)), None);
    }

    #[test]
    fn a_sort_that_cannot_seek_reads_the_rows_beside_the_page() {
        let middle = read(&[1, 3], 2, Some("score"));
        assert_eq!(shape(&middle), (999, 502, None));
        assert_eq!(middle.page(rows(999..1_501)), Some(rows(1_000..1_500)));
        assert_eq!(middle.page(rows(998..1_500)), None);
        let before = read(&[3], 2, Some("score"));
        assert_eq!(shape(&before), (1_000, 501, None));
        assert_eq!(before.page(rows(1_000..1_501)), Some(rows(1_000..1_500)));
    }

    #[test]
    fn a_page_after_a_held_one_may_be_the_last() {
        let last = read(&[1], 2, None);
        assert_eq!(shape(&last), (0, 500, Some(false)));
        assert_eq!(last.page(rows(1_000..1_003)), Some(rows(1_000..1_003)));
        assert_eq!(
            shape(&read(&[0], 2, None)),
            (1_000, 500, None),
            "nothing beside it"
        );
    }
}
