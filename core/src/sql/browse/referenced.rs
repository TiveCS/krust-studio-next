use super::{seek, seekable};
use crate::{
    model::{BYTES_PREVIEW_LEN, Cell, Column, ColumnKind, Direction, Filter, Op, Sort},
    sql::{Browse, ColumnInfo, ForeignKey, Seek, TableDetails, TableRef},
};

/// Rows per read of [`ReferencedRows`].
pub const REFERENCED_PAGE_ROWS: u32 = 50;

/// The rows that a foreign key can point at, read a small page at a time in
/// the order of the referenced key.
#[derive(Clone, Debug)]
pub struct ReferencedRows {
    table: TableRef,
    columns: Vec<Column>,
    /// The place in `columns` of each referenced column, in key order.
    key: Vec<usize>,
    /// The referenced columns, then the primary key: MariaDB lets a foreign
    /// key point at columns that are not unique.
    sort: Vec<Sort>,
    primary_key: Vec<String>,
    /// Leaves out the rows that no foreign key can point at.
    not_null: Vec<Filter>,
}

impl ReferencedRows {
    /// `own` are the columns of the table that has `foreign_key`. One of them
    /// stands in for a referenced column that `details` lacks, as when the
    /// user may not see the table: the read then fails with the server's own
    /// error.
    pub fn new(foreign_key: &ForeignKey, own: &[ColumnInfo], details: &TableDetails) -> Self {
        let mut columns: Vec<Column> = details
            .columns
            .iter()
            .map(|info| info.column.clone())
            .collect();
        let mut key = Vec::new();
        for pair in &foreign_key.columns {
            let name = &pair.referenced_column;
            let index = columns.iter().position(|column| column.name == *name);
            key.push(index.unwrap_or_else(|| {
                let own = own.iter().find(|info| info.column.name == pair.column);
                columns.push(Column {
                    name: name.clone(),
                    db_type: own.map_or_else(String::new, |info| info.column.db_type.clone()),
                    kind: own.map_or(ColumnKind::Other, |info| info.column.kind),
                });
                columns.len() - 1
            }));
        }
        let mut sort: Vec<Sort> = Vec::new();
        for column in key
            .iter()
            .map(|&index| &columns[index].name)
            .chain(&details.primary_key)
        {
            if sort.iter().all(|sort| sort.column != *column) {
                sort.push(Sort {
                    column: column.clone(),
                    direction: Direction::Asc,
                });
            }
        }
        let not_null = details
            .columns
            .iter()
            .enumerate()
            .filter(|(index, info)| info.nullable && key.contains(index))
            .map(|(_, info)| condition(&info.column, Op::IsNotNull))
            .collect();
        Self {
            table: foreign_key.referenced_table.clone(),
            columns,
            key,
            sort,
            primary_key: details.primary_key.clone(),
            not_null,
        }
    }

    pub fn columns(&self) -> &[Column] {
        &self.columns
    }

    /// The place among [`columns`](Self::columns) of each referenced column,
    /// in key order.
    pub fn key(&self) -> &[usize] {
        &self.key
    }

    /// The first rows in key order.
    pub fn first(&self) -> Browse {
        self.read(None, None)
    }

    /// The row with the key `values`, then the rows after it. Only that row
    /// when the server cannot compare the key the way it sorts.
    pub fn from_key(&self, values: &[String]) -> Browse {
        let ordered = self.sort.iter().all(|sort| {
            self.columns
                .iter()
                .any(|column| column.name == sort.column && seekable(column))
        });
        if !ordered {
            let values: Vec<_> = values.iter().map(String::as_str).enumerate().collect();
            return self.exact(&values);
        }
        self.read(
            None,
            Some(Seek {
                values: values.iter().cloned().map(Some).collect(),
                not_null: vec![true; values.len()],
                backward: false,
                inclusive: true,
            }),
        )
    }

    /// The rows whose key has these values, each by its place in the key.
    pub fn exact(&self, values: &[(usize, &str)]) -> Browse {
        self.read(
            Some(Filter::And(
                values
                    .iter()
                    .map(|&(place, value)| {
                        condition(&self.columns[self.key[place]], Op::Eq(value.to_owned()))
                    })
                    .collect(),
            )),
            None,
        )
    }

    /// The rows where one of the [`searched`](Self::searched) columns
    /// contains `text`, ignoring case.
    pub fn matching(&self, text: &str) -> Browse {
        let contains = Op::Contains(text.trim().to_owned());
        let conditions = self
            .searched()
            .map(|column| condition(column, contains.clone()));
        self.read(Some(Filter::Or(conditions.collect())), None)
    }

    /// The columns a search reads: the key, then the text columns.
    pub fn searched(&self) -> impl Iterator<Item = &Column> {
        let key = self.key.iter().map(|&index| &self.columns[index]);
        let text = self
            .columns
            .iter()
            .enumerate()
            .filter(|(index, column)| column.kind == ColumnKind::Text && !self.key.contains(index))
            .map(|(_, column)| column);
        key.chain(text)
    }

    /// The page after `read`, which with the pages before it returned `rows`
    /// rows, `last` the last of them.
    pub fn after(&self, read: &Browse, last: &[Cell], rows: usize) -> Browse {
        // Neither a key column nor the primary key is NULL in these rows.
        let not_null: Vec<String> = self.sort.iter().map(|sort| sort.column.clone()).collect();
        let seek = seek(&self.sort, &self.columns, &not_null, last, false);
        Browse {
            offset: if seek.is_some() { 0 } else { rows as u64 },
            seek,
            ..read.clone()
        }
    }

    fn read(&self, filter: Option<Filter>, seek: Option<Seek>) -> Browse {
        let mut filters: Vec<Filter> = self.not_null.clone();
        filters.extend(filter);
        Browse {
            table: self.table.clone(),
            columns: self.columns.clone(),
            filter: (!filters.is_empty()).then_some(Filter::And(filters)),
            sort: self.sort.clone(),
            primary_key: self.primary_key.clone(),
            limit: REFERENCED_PAGE_ROWS,
            offset: 0,
            seek,
            keep_bytes: BYTES_PREVIEW_LEN,
        }
    }
}

fn condition(column: &Column, op: Op) -> Filter {
    Filter::Cond {
        column: column.name.clone(),
        op,
    }
}

/// What text typed into a foreign key cell can mean.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Typed {
    /// A whole value of the column, such as `2073` for a number.
    Key,
    /// Words to search for: the column cannot hold them.
    Words,
    /// Either one, as in a text column.
    Either,
}

impl Typed {
    pub fn of(text: &str, column: &Column) -> Self {
        let text = text.trim();
        let key = match column.kind {
            ColumnKind::Integer => text.parse::<i128>().is_ok(),
            ColumnKind::Uuid => {
                let digits = text.chars().filter(|ch| *ch != '-');
                digits.clone().count() == 32 && digits.clone().all(|ch| ch.is_ascii_hexdigit())
            }
            ColumnKind::Decimal | ColumnKind::Float | ColumnKind::Temporal => {
                text.starts_with(|ch: char| ch.is_ascii_digit() || matches!(ch, '-' | '+' | '.'))
            }
            _ => return Self::Either,
        };
        if key { Self::Key } else { Self::Words }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::{ForeignKeyColumn, KeyOptions, ReferentialAction, TableKind};

    fn info(name: &str, db_type: &str, kind: ColumnKind, nullable: bool) -> ColumnInfo {
        ColumnInfo {
            column: Column {
                name: name.into(),
                db_type: db_type.into(),
                kind,
            },
            nullable,
            default: None,
            comment: None,
            collation: None,
            on_update: None,
            attributes: Vec::new(),
            check: None,
            generated: false,
        }
    }

    fn details(columns: Vec<ColumnInfo>, primary_key: &[&str]) -> TableDetails {
        TableDetails {
            columns,
            primary_key: primary_key.iter().map(|name| name.to_string()).collect(),
            foreign_keys: Vec::new(),
            indexes: Vec::new(),
            estimated_rows: None,
            kind: TableKind::Table,
        }
    }

    fn foreign_key(pairs: &[(&str, &str)]) -> ForeignKey {
        ForeignKey {
            name: "fk".into(),
            columns: pairs
                .iter()
                .map(|(column, referenced)| ForeignKeyColumn {
                    column: column.to_string(),
                    referenced_column: referenced.to_string(),
                })
                .collect(),
            referenced_table: TableRef::new("shop", "customers"),
            on_delete: ReferentialAction::NoAction,
            on_update: ReferentialAction::NoAction,
            options: KeyOptions::default(),
        }
    }

    /// `customers` with the primary key `id`, a nullable unique `code` in a
    /// region, and three more columns.
    fn customers() -> TableDetails {
        details(
            vec![
                info("name", "text", ColumnKind::Text, true),
                info("id", "bigint", ColumnKind::Integer, false),
                info("code", "text", ColumnKind::Text, true),
                info("region", "integer", ColumnKind::Integer, false),
                info("doc", "jsonb", ColumnKind::Json, true),
            ],
            &["id"],
        )
    }

    fn sorted(browse: &Browse) -> Vec<&str> {
        browse
            .sort
            .iter()
            .map(|sort| sort.column.as_str())
            .collect()
    }

    fn contains(column: &str, text: &str) -> Filter {
        Filter::Cond {
            column: column.into(),
            op: Op::Contains(text.into()),
        }
    }

    #[test]
    fn the_rows_start_at_the_key_and_go_on_after_the_last_row() {
        let rows = ReferencedRows::new(&foreign_key(&[("customer_id", "id")]), &[], &customers());
        assert_eq!(rows.key(), [1]);
        let first = rows.from_key(&["2071".into()]);
        assert_eq!(first.table, TableRef::new("shop", "customers"));
        assert_eq!((first.limit, first.offset, &first.filter), (50, 0, &None));
        assert_eq!(sorted(&first), ["id"]);
        assert_eq!(
            first.seek,
            Some(Seek {
                values: vec![Some("2071".into())],
                not_null: vec![true],
                backward: false,
                inclusive: true,
            })
        );
        let last = [
            Cell::Null,
            Cell::Text("2120".into()),
            Cell::Null,
            Cell::Text("1".into()),
            Cell::Null,
        ];
        let next = rows.after(&first, &last, 50);
        assert_eq!(
            next.seek,
            Some(Seek {
                values: vec![Some("2120".into())],
                not_null: vec![true],
                backward: false,
                inclusive: false,
            })
        );
        assert_eq!(rows.first().seek, None);
    }

    #[test]
    fn a_composite_key_orders_by_its_columns_then_the_primary_key() {
        let key = foreign_key(&[("region_id", "region"), ("customer_code", "code")]);
        let rows = ReferencedRows::new(&key, &[], &customers());
        assert_eq!(rows.key(), [3, 2]);
        let read = rows.from_key(&["7".into(), "A1".into()]);
        assert_eq!(sorted(&read), ["region", "code", "id"]);
        // Rows without a code cannot be pointed at.
        let not_null = Filter::Cond {
            column: "code".into(),
            op: Op::IsNotNull,
        };
        assert_eq!(read.filter, Some(Filter::And(vec![not_null.clone()])));
        let equal = |column: &str, value: &str| Filter::Cond {
            column: column.into(),
            op: Op::Eq(value.into()),
        };
        assert_eq!(
            rows.exact(&[(1, "B2"), (0, "7")]).filter,
            Some(Filter::And(vec![
                not_null,
                Filter::And(vec![equal("code", "B2"), equal("region", "7")]),
            ]))
        );
    }

    #[test]
    fn a_search_reads_the_key_and_the_text_columns() {
        let rows = ReferencedRows::new(&foreign_key(&[("customer_id", "id")]), &[], &customers());
        let read = rows.matching(" rat ");
        assert_eq!(
            read.filter,
            Some(Filter::And(vec![Filter::Or(vec![
                contains("id", "rat"),
                contains("name", "rat"),
                contains("code", "rat"),
            ])]))
        );
        assert_eq!((read.limit, read.seek), (50, None));
    }

    #[test]
    fn a_key_that_does_not_sort_as_it_compares_reads_its_row_and_counts_on() {
        let moods = details(
            vec![info("mood", "enum('sad','happy')", ColumnKind::Text, false)],
            &["mood"],
        );
        let rows = ReferencedRows::new(&foreign_key(&[("mood", "mood")]), &[], &moods);
        let read = rows.from_key(&["happy".into()]);
        assert_eq!(read.seek, None);
        assert!(read.filter.is_some());
        let next = rows.after(&rows.first(), &[Cell::Text("happy".into())], 50);
        assert_eq!((next.offset, next.seek), (50, None));
    }

    #[test]
    fn a_table_the_catalog_hides_is_read_by_its_key_alone() {
        let own = [info("customer_id", "bigint", ColumnKind::Integer, true)];
        let hidden = details(Vec::new(), &[]);
        let rows = ReferencedRows::new(&foreign_key(&[("customer_id", "id")]), &own, &hidden);
        assert_eq!(
            rows.columns(),
            [Column {
                name: "id".into(),
                db_type: "bigint".into(),
                kind: ColumnKind::Integer,
            }]
        );
        assert_eq!(sorted(&rows.first()), ["id"]);
    }

    #[test]
    fn typed_text_is_a_key_only_when_the_column_can_hold_it() {
        let of = |text: &str, kind| {
            Typed::of(
                text,
                &Column {
                    name: "id".into(),
                    db_type: String::new(),
                    kind,
                },
            )
        };
        assert_eq!(of("2073", ColumnKind::Integer), Typed::Key);
        assert_eq!(of(" -1 ", ColumnKind::Integer), Typed::Key);
        // MariaDB reads the number at the start of `2073abc`.
        for words in ["rat", "2073abc", ""] {
            assert_eq!(of(words, ColumnKind::Integer), Typed::Words, "{words:?}");
        }
        assert_eq!(
            of("6f1c1c52-3b0e-4b7e-9a51-0c2f6d1f9f10", ColumnKind::Uuid),
            Typed::Key
        );
        assert_eq!(of("6f1c", ColumnKind::Uuid), Typed::Words);
        assert_eq!(of("2026-12-01", ColumnKind::Temporal), Typed::Key);
        assert_eq!(of("rat", ColumnKind::Decimal), Typed::Words);
        assert_eq!(of("US", ColumnKind::Text), Typed::Either);
    }
}
