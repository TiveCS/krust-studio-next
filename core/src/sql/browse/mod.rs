//! Paging through a table for the table browser: which page to read next,
//! how many rows the grid shows, and the filters a user can build. Everything
//! here is pure; the app runs the driver calls.

mod count;
mod ops;
mod pages;
mod read;
mod referenced;
mod rows;

pub use count::RowCount;
pub use ops::{OpKind, search_filter};
pub use pages::{PageCache, Ticket};
pub use read::PageRead;
pub use referenced::{REFERENCED_PAGE_ROWS, ReferencedRows, Typed};
pub use rows::{Rows, RowsError};

use super::{Browse, Seek, TableRef};
use crate::model::{BYTES_PREVIEW_LEN, Cell, Column, ColumnKind, Direction, Filter, Sort};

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

/// A loaded row beside the page to read, in the order of the read's
/// columns. The page starts right after the last row of the page before it,
/// or ends right before the first row of the page after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor<'a> {
    After(&'a [Cell]),
    Before(&'a [Cell]),
}

impl Query {
    /// The read of page `page`. With an `anchor` the read seeks from that
    /// row instead of skipping `page` pages, when the sort allows it.
    pub fn page(
        &self,
        table: &TableRef,
        columns: &[Column],
        primary_key: &[String],
        page: u64,
        anchor: Option<Anchor<'_>>,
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
        let seek = match anchor {
            Some(_) if primary_key.is_empty() => None,
            Some(Anchor::After(row)) => seek(&sort, columns, primary_key, row, false),
            Some(Anchor::Before(row)) => seek(&sort, columns, primary_key, row, true),
            None => None,
        };
        Browse {
            table: table.clone(),
            columns: columns.to_vec(),
            filter: self.filter.clone(),
            sort,
            primary_key: primary_key.to_vec(),
            limit: PAGE_ROWS as u32,
            offset: if seek.is_some() { 0 } else { page * PAGE_ROWS },
            seek,
            keep_bytes: BYTES_PREVIEW_LEN,
        }
    }
}

/// The keyset read from `row`, or `None` when a sort column cannot be
/// compared the way it sorts.
fn seek(
    sort: &[Sort],
    columns: &[Column],
    primary_key: &[String],
    row: &[Cell],
    backward: bool,
) -> Option<Seek> {
    let values = sort
        .iter()
        .map(|sort| {
            let index = columns
                .iter()
                .position(|column| column.name == sort.column)?;
            if !seekable(&columns[index]) {
                return None;
            }
            match row.get(index)? {
                Cell::Null => Some(None),
                Cell::Text(text) => Some(Some(text.clone())),
                Cell::Bytes { .. } => None,
            }
        })
        .collect::<Option<Vec<_>>>()?;
    let not_null = sort
        .iter()
        .map(|sort| primary_key.contains(&sort.column))
        .collect();
    Some(Seek {
        values,
        not_null,
        backward,
        inclusive: false,
    })
}

/// Whether `column > 'text'` orders values the way `ORDER BY column` does,
/// and the printed text casts back to the same value. Floats may print
/// rounded, and a MariaDB `enum` or `set` sorts by its index, not its text.
fn seekable(column: &Column) -> bool {
    let db_type = column.db_type.to_ascii_lowercase();
    let mariadb_enum = db_type.starts_with("enum(") || db_type.starts_with("set(");
    matches!(
        column.kind,
        ColumnKind::Bool
            | ColumnKind::Integer
            | ColumnKind::Decimal
            | ColumnKind::Text
            | ColumnKind::Temporal
            | ColumnKind::Uuid
    ) && !mariadb_enum
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Op;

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

        let browse = query.page(&table, &columns, &key, 3, None);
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
            Query::default().page(&table, &columns, &key, 0, None).sort,
            [
                sort("order_id", Direction::Asc),
                sort("line", Direction::Asc)
            ]
        );
        assert_eq!(
            Query::default().page(&table, &columns, &[], 0, None).sort,
            []
        );
    }

    fn columns() -> Vec<Column> {
        let column = |name: &str, db_type: &str, kind| Column {
            name: name.into(),
            db_type: db_type.into(),
            kind,
        };
        vec![
            column("id", "bigint", ColumnKind::Integer),
            column("note", "text", ColumnKind::Text),
            column("score", "double", ColumnKind::Float),
            column("mood", "enum('happy','sad')", ColumnKind::Text),
            column("raw", "bytea", ColumnKind::Binary),
        ]
    }

    fn row(id: &str, note: Option<&str>) -> Vec<Cell> {
        vec![
            Cell::Text(id.into()),
            note.map_or(Cell::Null, |note| Cell::Text(note.into())),
            Cell::Text("1.5".into()),
            Cell::Text("sad".into()),
            Cell::Bytes {
                len: 1,
                preview: vec![0],
            },
        ]
    }

    #[test]
    fn a_page_next_to_a_held_row_seeks_from_it() {
        let table = TableRef::new("public", "t");
        let key = ["id".to_string()];
        let query = Query {
            filter: None,
            sort: Some(sort("note", Direction::Desc)),
        };
        let anchor = row("41", None);

        let after = query.page(&table, &columns(), &key, 7, Some(Anchor::After(&anchor)));
        assert_eq!(after.offset, 0);
        assert_eq!(
            after.seek,
            Some(Seek {
                values: vec![None, Some("41".into())],
                not_null: vec![false, true],
                backward: false,
                inclusive: false,
            })
        );
        let before = query.page(&table, &columns(), &key, 7, Some(Anchor::Before(&anchor)));
        assert!(before.seek.is_some_and(|seek| seek.backward));
        // Without an anchor the read counts rows, as before.
        let counted = query.page(&table, &columns(), &key, 7, None);
        assert_eq!((counted.offset, counted.seek), (3_500, None));
    }

    #[test]
    fn a_page_counts_rows_when_the_sort_cannot_seek() {
        let table = TableRef::new("public", "t");
        let key = ["id".to_string()];
        let anchor = row("41", Some("x"));
        let page = |sort_by: Option<Sort>, key: &[String]| {
            Query {
                filter: None,
                sort: sort_by,
            }
            .page(&table, &columns(), key, 2, Some(Anchor::After(&anchor)))
        };
        // A float may print rounded, a MariaDB enum sorts by its index, and
        // bytes arrive as a preview.
        for column in ["score", "mood", "raw"] {
            let read = page(Some(sort(column, Direction::Asc)), &key);
            assert_eq!((read.offset, read.seek), (1_000, None), "{column}");
        }
        // Without a primary key the order has ties, so no row marks a place.
        let read = page(Some(sort("note", Direction::Asc)), &[]);
        assert_eq!((read.offset, read.seek), (1_000, None));
    }
}
