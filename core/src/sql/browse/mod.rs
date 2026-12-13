//! Paging through a table for the table browser: which page to read next,
//! how many rows the grid shows, and the filters a user can build. Everything
//! here is pure; the app runs the driver calls.

mod count;
mod ops;
mod pages;

pub use count::RowCount;
pub use ops::{OpKind, search_filter};
pub use pages::{PageCache, Ticket};

use super::{Browse, TableRef};
use crate::model::{Column, Direction, Filter, Sort};

/// Rows per page read.
pub const PAGE_ROWS: u64 = 500;

/// What the grid shows of a table: the rows that match `filter`, in `sort`
/// order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub filter: Option<Filter>,
    /// The column the user sorted by. The primary key follows it, so pages
    /// never overlap.
    pub sort: Option<Sort>,
}

impl Query {
    /// The read of page `page`.
    pub fn page(
        &self,
        table: &TableRef,
        columns: &[Column],
        primary_key: &[String],
        page: u64,
    ) -> Browse {
        let mut sort: Vec<Sort> = self.sort.iter().cloned().collect();
        for key in primary_key {
            if sort.iter().all(|sort| &sort.column != key) {
                sort.push(Sort {
                    column: key.clone(),
                    direction: Direction::Asc,
                });
            }
        }
        Browse {
            table: table.clone(),
            columns: columns.to_vec(),
            filter: self.filter.clone(),
            sort,
            limit: PAGE_ROWS as u32,
            offset: page * PAGE_ROWS,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ColumnKind, Op};

    fn sort(column: &str, direction: Direction) -> Sort {
        Sort {
            column: column.into(),
            direction,
        }
    }

    #[test]
    fn a_page_sorts_by_the_users_column_then_the_primary_key() {
        let table = TableRef::new("public", "orders");
        let columns = [Column {
            name: "id".into(),
            db_type: "integer".into(),
            kind: ColumnKind::Integer,
        }];
        let key = ["order_id".to_string(), "line".to_string()];
        let filter = Filter::Cond {
            column: "id".into(),
            op: Op::IsNotNull,
        };
        let query = Query {
            filter: Some(filter.clone()),
            sort: Some(sort("line", Direction::Desc)),
        };

        let browse = query.page(&table, &columns, &key, 3);
        assert_eq!(browse.table, table);
        assert_eq!(browse.columns, columns);
        assert_eq!(browse.filter, Some(filter));
        assert_eq!(
            browse.sort,
            [
                sort("line", Direction::Desc),
                sort("order_id", Direction::Asc)
            ]
        );
        assert_eq!((browse.limit, browse.offset), (500, 1500));

        // Unsorted, the key alone orders the rows; without a key, nothing does.
        assert_eq!(
            Query::default().page(&table, &columns, &key, 0).sort,
            [
                sort("order_id", Direction::Asc),
                sort("line", Direction::Asc)
            ]
        );
        assert_eq!(Query::default().page(&table, &columns, &[], 0).sort, []);
    }
}
