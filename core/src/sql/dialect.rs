use std::fmt::Write as _;

use super::{Browse, Param, Seek, Statement, TableRef};
use crate::model::{Column, ColumnKind, Direction, Filter, Op, RowChange, RowKey, Sort, Value};

/// The SQL flavor of a store. Every builder here is a pure function, and
/// every user value becomes a bound parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dialect {
    Postgres,
    MariaDb,
}

impl Dialect {
    /// Quotes `name` so that it reads as exactly one identifier, whatever
    /// characters it holds.
    pub fn quote_ident(self, name: &str) -> String {
        let quote = match self {
            Self::Postgres => '"',
            Self::MariaDb => '`',
        };
        let mut quoted = String::with_capacity(name.len() + 2);
        quoted.push(quote);
        for ch in name.chars() {
            if ch == quote {
                quoted.push(quote);
            }
            quoted.push(ch);
        }
        quoted.push(quote);
        quoted
    }

    /// The quoted, schema-qualified table name.
    pub fn quote_table(self, table: &TableRef) -> String {
        format!(
            "{}.{}",
            self.quote_ident(&table.schema),
            self.quote_ident(&table.name)
        )
    }

    /// Compiles `filter` into a condition for a `WHERE` clause. Placeholders
    /// start at the first parameter.
    pub fn filter(self, filter: &Filter) -> Statement {
        let mut builder = Builder::new(self);
        builder.filter(filter);
        builder.finish()
    }

    /// The `SELECT` for one page of a table.
    pub fn browse(self, browse: &Browse) -> Statement {
        let mut b = Builder::new(self);
        b.push("SELECT ");
        for (index, column) in browse.columns.iter().enumerate() {
            if index > 0 {
                b.push(", ");
            }
            b.select_as_text(column);
        }
        let backward = browse.seek.as_ref().is_some_and(|seek| seek.backward);
        let deep = browse.seek.is_none() && browse.offset > 0 && !browse.primary_key.is_empty();
        match (self, backward) {
            // InnoDB reads every row that OFFSET skips. Reading only their
            // keys first, then joining the page's rows, cut a read at row
            // 900,000 of `big_table` from 394 ms to 110 ms on the server.
            // Postgres gains nothing: its sorted reads got slower.
            (Self::MariaDb, false) if deep => {
                b.push(" FROM ");
                b.table(&browse.table);
                b.push(" JOIN (SELECT ");
                for (index, key) in browse.primary_key.iter().enumerate() {
                    if index > 0 {
                        b.push(", ");
                    }
                    b.ident(key);
                }
                b.push(" FROM ");
                b.page(browse);
                b.push(") AS page_keys USING (");
                for (index, key) in browse.primary_key.iter().enumerate() {
                    if index > 0 {
                        b.push(", ");
                    }
                    b.ident(key);
                }
                b.push(")");
                b.order_by(&browse.sort, "", false);
            }
            (Self::MariaDb, false) => {
                b.push(" FROM ");
                b.page(browse);
            }
            // Postgres computes the select list for every row that OFFSET
            // skips, so a subquery cuts the page first. Without it, page
            // 1,800 of `big_table` took 1.16 s on the server instead of 0.14 s.
            // A backward seek reads in reverse order, and the outer query
            // puts the page back in order.
            _ => {
                b.push(" FROM (SELECT * FROM ");
                b.page(browse);
                b.push(") AS page");
                b.order_by(&browse.sort, "page.", false);
            }
        }
        b.finish()
    }

    /// `SELECT count(*)` over the rows of `table` that match `filter`.
    pub fn count(self, table: &TableRef, filter: Option<&Filter>) -> Statement {
        let mut b = Builder::new(self);
        b.push("SELECT count(*) FROM ");
        b.rows(table, filter);
        b.finish()
    }

    /// `EXPLAIN` of a read of the rows of `table` that match `filter`. The
    /// plan holds the planner's row estimate.
    pub fn estimate(self, table: &TableRef, filter: Option<&Filter>) -> Statement {
        let mut b = Builder::new(self);
        b.push("EXPLAIN SELECT 1 FROM ");
        b.rows(table, filter);
        b.finish()
    }

    /// One statement per change, in order. An update without changes yields
    /// no statement.
    pub fn changes(self, table: &TableRef, changes: &[RowChange]) -> Vec<Statement> {
        changes
            .iter()
            .filter_map(|change| self.change(table, change))
            .collect()
    }

    fn change(self, table: &TableRef, change: &RowChange) -> Option<Statement> {
        let mut b = Builder::new(self);
        match change {
            RowChange::Insert { values } if values.is_empty() => {
                b.push("INSERT INTO ");
                b.table(table);
                b.push(match self {
                    Self::Postgres => " DEFAULT VALUES",
                    Self::MariaDb => " () VALUES ()",
                });
            }
            RowChange::Insert { values } => {
                b.push("INSERT INTO ");
                b.table(table);
                b.push(" (");
                for (index, (column, _)) in values.iter().enumerate() {
                    if index > 0 {
                        b.push(", ");
                    }
                    b.ident(column);
                }
                b.push(") VALUES (");
                for (index, (_, value)) in values.iter().enumerate() {
                    if index > 0 {
                        b.push(", ");
                    }
                    b.value(value);
                }
                b.push(")");
            }
            RowChange::Update { changes, .. } if changes.is_empty() => return None,
            RowChange::Update { key, changes } => {
                b.push("UPDATE ");
                b.table(table);
                b.push(" SET ");
                for (index, (column, value)) in changes.iter().enumerate() {
                    if index > 0 {
                        b.push(", ");
                    }
                    b.ident(column);
                    b.push(" = ");
                    b.value(value);
                }
                b.where_key(key);
            }
            RowChange::Delete { key } => {
                b.push("DELETE FROM ");
                b.table(table);
                b.where_key(key);
            }
        }
        Some(b.finish())
    }
}

struct Builder {
    dialect: Dialect,
    sql: String,
    params: Vec<Param>,
}

impl Builder {
    fn new(dialect: Dialect) -> Self {
        Self {
            dialect,
            sql: String::new(),
            params: Vec::new(),
        }
    }

    fn finish(self) -> Statement {
        Statement {
            sql: self.sql,
            params: self.params,
        }
    }

    fn push(&mut self, sql: &str) {
        self.sql.push_str(sql);
    }

    fn ident(&mut self, name: &str) {
        self.sql.push_str(&self.dialect.quote_ident(name));
    }

    fn table(&mut self, table: &TableRef) {
        self.sql.push_str(&self.dialect.quote_table(table));
    }

    fn bind(&mut self, value: impl Into<Param>) {
        self.params.push(value.into());
        match self.dialect {
            Dialect::Postgres => write!(self.sql, "${}", self.params.len()).unwrap(),
            Dialect::MariaDb => self.sql.push('?'),
        }
    }

    fn value(&mut self, value: &Value) {
        match value {
            Value::Null => self.push("NULL"),
            Value::Text(text) => self.bind(text.as_str()),
            Value::Bytes(bytes) => self.bind(Param::Bytes(bytes.clone())),
        }
    }

    fn select_as_text(&mut self, column: &Column) {
        let name = self.dialect.quote_ident(&column.name);
        match self.dialect {
            // tokio-postgres reads results in binary, so the server prints
            // each value first. `format('%s', x)` uses the type's output
            // function, the same text the simple query protocol returns. A
            // cast to text differs: `true::text` is `true`, not `t`, and
            // `char(n)` loses its padding.
            Dialect::Postgres => write!(
                self.sql,
                "CASE WHEN {name} IS NULL THEN NULL ELSE format('%s', {name}) END"
            )
            .unwrap(),
            // A statement with parameters returns binary values, and a
            // string arrives as text in either protocol. `CAST(x AS CHAR)`
            // prints a value as the text protocol does; binary columns stay
            // bytes. Without an alias, `ORDER BY` still sorts by the column,
            // not by its text.
            Dialect::MariaDb if column.kind == ColumnKind::Binary => self.sql.push_str(&name),
            // A `FLOAT` prints with six digits, which name another number. As
            // a `DOUBLE` it prints whole; the driver shortens it again.
            Dialect::MariaDb if is_mariadb_float(column) => {
                write!(self.sql, "CAST(CAST({name} AS DOUBLE) AS CHAR)").unwrap()
            }
            Dialect::MariaDb => write!(self.sql, "CAST({name} AS CHAR)").unwrap(),
        }
    }

    /// A table and the filter on its rows.
    fn rows(&mut self, table: &TableRef, filter: Option<&Filter>) {
        self.table(table);
        if let Some(filter) = filter {
            self.push(" WHERE ");
            self.filter(filter);
        }
    }

    /// The rows of a page: table, filter, sort, and limit, plus either the
    /// offset or the seek.
    fn page(&mut self, browse: &Browse) {
        let Some(seek) = &browse.seek else {
            self.rows(&browse.table, browse.filter.as_ref());
            self.order_by(&browse.sort, "", false);
            write!(self.sql, " LIMIT {} OFFSET {}", browse.limit, browse.offset).unwrap();
            return;
        };
        self.table(&browse.table);
        self.push(" WHERE ");
        if let Some(filter) = &browse.filter {
            self.push("(");
            self.filter(filter);
            self.push(") AND ");
        }
        self.seek(browse, seek);
        self.order_by(&browse.sort, "", seek.backward);
        write!(self.sql, " LIMIT {}", browse.limit).unwrap();
    }

    /// `ORDER BY` the sort, or its exact reverse when `reverse`. Each store
    /// ties the place of `NULL` to the direction, so turning every
    /// direction around reverses the whole order.
    fn order_by(&mut self, sort: &[Sort], qualifier: &str, reverse: bool) {
        for (index, sort) in sort.iter().enumerate() {
            self.push(if index == 0 { " ORDER BY " } else { ", " });
            self.push(qualifier);
            self.ident(&sort.column);
            self.push(match (sort.direction, reverse) {
                (Direction::Asc, false) | (Direction::Desc, true) => " ASC",
                (Direction::Desc, false) | (Direction::Asc, true) => " DESC",
            });
        }
    }

    /// The rows past the seek's anchor row in the read's order: for each
    /// sort column, the rows equal on the columns before it and past it on
    /// this one, and the anchor row itself for an inclusive seek. When that
    /// makes several branches, the first column also gets a plain bound, so
    /// an index on it can serve the read.
    fn seek(&mut self, browse: &Browse, seek: &Seek) {
        let steps: Vec<(&Sort, Option<&str>, Past)> = browse
            .sort
            .iter()
            .zip(&seek.values)
            .zip(&seek.not_null)
            .map(|((sort, value), not_null)| {
                let up = (sort.direction == Direction::Asc) != seek.backward;
                let past = match self.dialect.past(up, value.is_some()) {
                    Past::Than { op, .. } if *not_null => Past::Than { op, or_null: false },
                    past => past,
                };
                (sort, value.as_deref(), past)
            })
            .collect();
        if let Some((first, Some(value), Past::Than { op, or_null })) = steps.first()
            && (steps.len() > 1 || seek.inclusive)
        {
            let bound = if *op == ">" { ">=" } else { "<=" };
            self.push(if *or_null { "(" } else { "" });
            self.seek_compare(browse, &first.column, bound, value);
            if *or_null {
                self.push(" OR ");
                self.ident(&first.column);
                self.push(" IS NULL)");
            }
            self.push(" AND ");
        }
        self.push("(");
        let mut branches = 0;
        for (index, (sort, value, past)) in steps.iter().enumerate() {
            if *past == Past::Nothing {
                continue;
            }
            if branches > 0 {
                self.push(" OR ");
            }
            branches += 1;
            self.push("(");
            for (equal, value, _) in &steps[..index] {
                self.seek_equal(browse, &equal.column, *value);
                self.push(" AND ");
            }
            match (past, value) {
                (Past::NotNull, _) => {
                    self.ident(&sort.column);
                    self.push(" IS NOT NULL");
                }
                (Past::Than { op, or_null }, Some(value)) => {
                    self.push(if *or_null { "(" } else { "" });
                    self.seek_compare(browse, &sort.column, op, value);
                    if *or_null {
                        self.push(" OR ");
                        self.ident(&sort.column);
                        self.push(" IS NULL)");
                    }
                }
                _ => unreachable!("a value past NULL is NULL or not, never a comparison"),
            }
            self.push(")");
        }
        if seek.inclusive {
            self.push(if branches > 0 { " OR (" } else { "(" });
            for (index, (equal, value, _)) in steps.iter().enumerate() {
                self.push(if index > 0 { " AND " } else { "" });
                self.seek_equal(browse, &equal.column, *value);
            }
            self.push(")");
        } else if branches == 0 {
            self.push("FALSE");
        }
        self.push(")");
    }

    fn seek_equal(&mut self, browse: &Browse, column: &str, value: Option<&str>) {
        match value {
            Some(value) => self.seek_compare(browse, column, "=", value),
            None => {
                self.ident(column);
                self.push(" IS NULL");
            }
        }
    }

    /// `column op value`, with the value cast where MariaDB would otherwise
    /// compare a number with text as a double, which rounds past 2^53.
    fn seek_compare(&mut self, browse: &Browse, column: &str, op: &str, value: &str) {
        self.ident(column);
        write!(self.sql, " {op} ").unwrap();
        let cast = match self.dialect {
            Dialect::Postgres => None,
            Dialect::MariaDb => browse
                .columns
                .iter()
                .find(|candidate| candidate.name == column)
                .and_then(|column| match column.kind {
                    ColumnKind::Integer => Some(0),
                    ColumnKind::Decimal => Some(decimal_scale(&column.db_type)),
                    _ => None,
                }),
        };
        match cast {
            Some(scale) => {
                self.push("CAST(");
                self.bind(value);
                write!(self.sql, " AS DECIMAL(65, {scale}))").unwrap();
            }
            None => self.bind(value),
        }
    }

    fn where_key(&mut self, key: &RowKey) {
        for (index, (column, value)) in key.columns().iter().enumerate() {
            self.push(if index == 0 { " WHERE " } else { " AND " });
            self.ident(column);
            self.push(" = ");
            self.bind(value.as_str());
        }
    }

    fn filter(&mut self, filter: &Filter) {
        match filter {
            Filter::And(children) => self.join(children, " AND ", "TRUE"),
            Filter::Or(children) => self.join(children, " OR ", "FALSE"),
            Filter::Cond { column, op } => self.condition(column, op),
        }
    }

    fn join(&mut self, children: &[Filter], separator: &str, empty: &str) {
        if children.is_empty() {
            self.push(empty);
        }
        for (index, child) in children.iter().enumerate() {
            if index > 0 {
                self.push(separator);
            }
            let group =
                matches!(child, Filter::And(nested) | Filter::Or(nested) if nested.len() > 1);
            if group {
                self.push("(");
            }
            self.filter(child);
            if group {
                self.push(")");
            }
        }
    }

    fn condition(&mut self, column: &str, op: &Op) {
        match op {
            Op::IsNull => {
                self.ident(column);
                self.push(" IS NULL");
            }
            Op::IsNotNull => {
                self.ident(column);
                self.push(" IS NOT NULL");
            }
            Op::Eq(value) => self.compare(column, "=", value),
            Op::Ne(value) => self.compare(column, "<>", value),
            Op::Lt(value) => self.compare(column, "<", value),
            Op::Le(value) => self.compare(column, "<=", value),
            Op::Gt(value) => self.compare(column, ">", value),
            Op::Ge(value) => self.compare(column, ">=", value),
            Op::In(values) if values.is_empty() => self.push("FALSE"),
            Op::In(values) => {
                self.ident(column);
                self.push(" IN (");
                for (index, value) in values.iter().enumerate() {
                    if index > 0 {
                        self.push(", ");
                    }
                    self.bind(value.as_str());
                }
                self.push(")");
            }
            Op::Contains(text) => self.like(column, &format!("%{}%", escape_like(text))),
            Op::StartsWith(text) => self.like(column, &format!("{}%", escape_like(text))),
            Op::EndsWith(text) => self.like(column, &format!("%{}", escape_like(text))),
        }
    }

    fn compare(&mut self, column: &str, operator: &str, value: &str) {
        self.ident(column);
        write!(self.sql, " {operator} ").unwrap();
        self.bind(value);
    }

    fn like(&mut self, column: &str, pattern: &str) {
        match self.dialect {
            Dialect::Postgres => {
                self.ident(column);
                self.push("::text ILIKE ");
            }
            // MariaDB has no ILIKE. The cast gives the text the connection's
            // collation, which ignores case, where the column's own collation
            // may not: `json` columns are `utf8mb4_bin`.
            Dialect::MariaDb => {
                self.push("CAST(");
                self.ident(column);
                self.push(" AS CHAR) LIKE ");
            }
        }
        self.bind(pattern);
    }
}

/// Which rows of one sort column come past an anchor value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Past {
    /// None: the anchor is `NULL` at the end the read moves toward.
    Nothing,
    /// Every value: the anchor is `NULL` at the end the read leaves.
    NotNull,
    /// The values beyond the anchor by `op`, and `NULL` too when `NULL`
    /// sits at the end the read moves toward.
    Than { op: &'static str, or_null: bool },
}

impl Dialect {
    /// The rows past an anchor value when the read moves `up` (toward
    /// larger values) or down. Postgres sorts `NULL` as larger than every
    /// value; MariaDB sorts it as smaller.
    fn past(self, up: bool, has_value: bool) -> Past {
        let null_high = self == Self::Postgres;
        match (has_value, up == null_high) {
            (false, true) => Past::Nothing,
            (false, false) => Past::NotNull,
            (true, toward_null) => Past::Than {
                op: if up { ">" } else { "<" },
                or_null: toward_null,
            },
        }
    }
}

/// Whether a MariaDB column is a plain `FLOAT`. One with a scale, such as
/// `float(7,2)`, prints all of its digits.
pub(super) fn is_mariadb_float(column: &Column) -> bool {
    column.kind == ColumnKind::Float && column.db_type.split_whitespace().next() == Some("float")
}

/// The scale of a MariaDB `decimal(p,s)` column type; `decimal` alone has
/// scale 0. `DECIMAL(65, s)` then holds every value of the column, since
/// `p` is at most 65.
fn decimal_scale(db_type: &str) -> u32 {
    db_type
        .split_once(',')
        .and_then(|(_, rest)| rest.split(')').next())
        .and_then(|scale| scale.trim().parse().ok())
        .unwrap_or(0)
}

/// Escapes the `LIKE` wildcards in `text` with backslash, the default escape
/// character on both Postgres and MariaDB.
fn escape_like(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::BYTES_PREVIEW_LEN;

    use Dialect::{MariaDb, Postgres};

    fn cond(column: &str, op: Op) -> Filter {
        Filter::Cond {
            column: column.into(),
            op,
        }
    }

    fn text(value: &str) -> Value {
        Value::Text(value.into())
    }

    fn key(columns: &[(&str, &str)]) -> RowKey {
        RowKey::new(
            columns
                .iter()
                .map(|(column, value)| (column.to_string(), value.to_string()))
                .collect(),
        )
        .unwrap()
    }

    fn statement(sql: &str, params: &[&str]) -> Statement {
        Statement {
            sql: sql.into(),
            params: params.iter().map(|param| Param::from(*param)).collect(),
        }
    }

    #[test]
    fn quote_ident_keeps_any_name_one_identifier() {
        let cases = [
            ("id", r#""id""#, "`id`"),
            ("Mixed Case", r#""Mixed Case""#, "`Mixed Case`"),
            ("", r#""""#, "``"),
            (r#"a"b"#, r#""a""b""#, r#"`a"b`"#),
            ("a`b", r#""a`b""#, "`a``b`"),
            (r#"""#, r#""""""#, r#"`"`"#),
            (
                r#"x"; DROP TABLE users; --"#,
                r#""x""; DROP TABLE users; --""#,
                r#"`x"; DROP TABLE users; --`"#,
            ),
            (
                "x`; DROP TABLE users; --",
                r#""x`; DROP TABLE users; --""#,
                "`x``; DROP TABLE users; --`",
            ),
            ("🦀 crab", "\"🦀 crab\"", "`🦀 crab`"),
        ];
        for (name, postgres, mariadb) in cases {
            assert_eq!(Postgres.quote_ident(name), postgres, "{name}");
            assert_eq!(MariaDb.quote_ident(name), mariadb, "{name}");
        }
    }

    #[test]
    fn quote_table_quotes_schema_and_name_apart() {
        let table = TableRef::new("my.schema", r#"t"x"#);
        assert_eq!(Postgres.quote_table(&table), r#""my.schema"."t""x""#);
        assert_eq!(MariaDb.quote_table(&table), r#"`my.schema`.`t"x`"#);
    }

    #[test]
    fn filter_compiles_to_sql_with_bound_values() {
        let injection = "'; DROP TABLE users; --";
        let cases: Vec<(Filter, Statement, Statement)> = vec![
            (
                cond("name", Op::Eq(injection.into())),
                statement(r#""name" = $1"#, &[injection]),
                statement("`name` = ?", &[injection]),
            ),
            (
                cond(r#"we"ird"#, Op::Ne("NULL".into())),
                statement(r#""we""ird" <> $1"#, &["NULL"]),
                statement(r#"`we"ird` <> ?"#, &["NULL"]),
            ),
            (
                cond("n", Op::Lt("5".into())),
                statement(r#""n" < $1"#, &["5"]),
                statement("`n` < ?", &["5"]),
            ),
            (
                cond("n", Op::Le("5".into())),
                statement(r#""n" <= $1"#, &["5"]),
                statement("`n` <= ?", &["5"]),
            ),
            (
                cond("n", Op::Gt("5".into())),
                statement(r#""n" > $1"#, &["5"]),
                statement("`n` > ?", &["5"]),
            ),
            (
                cond("n", Op::Ge("5".into())),
                statement(r#""n" >= $1"#, &["5"]),
                statement("`n` >= ?", &["5"]),
            ),
            (
                cond("note", Op::IsNull),
                statement(r#""note" IS NULL"#, &[]),
                statement("`note` IS NULL", &[]),
            ),
            (
                cond("note", Op::IsNotNull),
                statement(r#""note" IS NOT NULL"#, &[]),
                statement("`note` IS NOT NULL", &[]),
            ),
            (
                cond("s", Op::In(vec!["a".into(), injection.into()])),
                statement(r#""s" IN ($1, $2)"#, &["a", injection]),
                statement("`s` IN (?, ?)", &["a", injection]),
            ),
            (
                cond("s", Op::In(Vec::new())),
                statement("FALSE", &[]),
                statement("FALSE", &[]),
            ),
            (
                cond("s", Op::Contains(r"50%_off\".into())),
                statement(r#""s"::text ILIKE $1"#, &[r"%50\%\_off\\%"]),
                statement("CAST(`s` AS CHAR) LIKE ?", &[r"%50\%\_off\\%"]),
            ),
            (
                cond("s", Op::StartsWith("ab".into())),
                statement(r#""s"::text ILIKE $1"#, &["ab%"]),
                statement("CAST(`s` AS CHAR) LIKE ?", &["ab%"]),
            ),
            (
                cond("s", Op::EndsWith("ab".into())),
                statement(r#""s"::text ILIKE $1"#, &["%ab"]),
                statement("CAST(`s` AS CHAR) LIKE ?", &["%ab"]),
            ),
            (
                Filter::And(Vec::new()),
                statement("TRUE", &[]),
                statement("TRUE", &[]),
            ),
            (
                Filter::Or(Vec::new()),
                statement("FALSE", &[]),
                statement("FALSE", &[]),
            ),
            (
                Filter::And(vec![
                    cond("a", Op::Eq("1".into())),
                    Filter::Or(vec![cond("b", Op::IsNull), cond("c", Op::Gt("2".into()))]),
                    Filter::And(vec![cond("d", Op::Eq("3".into()))]),
                ]),
                statement(
                    r#""a" = $1 AND ("b" IS NULL OR "c" > $2) AND "d" = $3"#,
                    &["1", "2", "3"],
                ),
                statement(
                    "`a` = ? AND (`b` IS NULL OR `c` > ?) AND `d` = ?",
                    &["1", "2", "3"],
                ),
            ),
        ];
        for (filter, postgres, mariadb) in cases {
            assert_eq!(Postgres.filter(&filter), postgres, "{filter:?}");
            assert_eq!(MariaDb.filter(&filter), mariadb, "{filter:?}");
        }
    }

    #[test]
    fn browse_selects_a_page_with_filter_and_sort() {
        let column = |name: &str, kind| Column {
            name: name.into(),
            db_type: String::new(),
            kind,
        };
        let browse = Browse {
            table: TableRef::new("public", "big_table"),
            columns: vec![
                column("id", ColumnKind::Integer),
                column("note", ColumnKind::Text),
                column("raw", ColumnKind::Binary),
            ],
            filter: Some(Filter::And(vec![
                cond("note", Op::Contains("x".into())),
                cond("id", Op::Gt("10".into())),
            ])),
            sort: vec![
                Sort {
                    column: "note".into(),
                    direction: Direction::Desc,
                },
                Sort {
                    column: "id".into(),
                    direction: Direction::Asc,
                },
            ],
            primary_key: Vec::new(),
            limit: 500,
            offset: 1000,
            seek: None,
            keep_bytes: BYTES_PREVIEW_LEN,
        };
        assert_eq!(
            Postgres.browse(&browse),
            statement(
                concat!(
                    r#"SELECT CASE WHEN "id" IS NULL THEN NULL ELSE format('%s', "id") END, "#,
                    r#"CASE WHEN "note" IS NULL THEN NULL ELSE format('%s', "note") END, "#,
                    r#"CASE WHEN "raw" IS NULL THEN NULL ELSE format('%s', "raw") END "#,
                    r#"FROM (SELECT * FROM "public"."big_table" "#,
                    r#"WHERE "note"::text ILIKE $1 AND "id" > $2 "#,
                    r#"ORDER BY "note" DESC, "id" ASC LIMIT 500 OFFSET 1000) AS page "#,
                    r#"ORDER BY page."note" DESC, page."id" ASC"#,
                ),
                &["%x%", "10"],
            )
        );
        assert_eq!(
            MariaDb.browse(&browse),
            statement(
                concat!(
                    "SELECT CAST(`id` AS CHAR), CAST(`note` AS CHAR), `raw` ",
                    "FROM `public`.`big_table` ",
                    "WHERE CAST(`note` AS CHAR) LIKE ? AND `id` > ? ",
                    "ORDER BY `note` DESC, `id` ASC LIMIT 500 OFFSET 1000",
                ),
                &["%x%", "10"],
            )
        );
    }

    #[test]
    fn a_deep_mariadb_page_finds_its_keys_first() {
        let browse = Browse {
            table: TableRef::new("krust", "big_table"),
            columns: vec![Column {
                name: "note".into(),
                db_type: "text".into(),
                kind: ColumnKind::Text,
            }],
            filter: Some(cond("note", Op::Contains("x".into()))),
            sort: vec![Sort {
                column: "id".into(),
                direction: Direction::Asc,
            }],
            primary_key: vec!["id".into()],
            limit: 500,
            offset: 900_000,
            seek: None,
            keep_bytes: BYTES_PREVIEW_LEN,
        };
        assert_eq!(
            MariaDb.browse(&browse),
            statement(
                concat!(
                    "SELECT CAST(`note` AS CHAR) FROM `krust`.`big_table` ",
                    "JOIN (SELECT `id` FROM `krust`.`big_table` ",
                    "WHERE CAST(`note` AS CHAR) LIKE ? ",
                    "ORDER BY `id` ASC LIMIT 500 OFFSET 900000) AS page_keys USING (`id`) ",
                    "ORDER BY `id` ASC",
                ),
                &["%x%"],
            )
        );
        // The first page, and Postgres, read the rows directly.
        let first = Browse {
            offset: 0,
            ..browse.clone()
        };
        assert!(
            MariaDb
                .browse(&first)
                .sql
                .starts_with("SELECT CAST(`note` AS CHAR) FROM `krust`.`big_table` WHERE")
        );
        assert!(!Postgres.browse(&browse).sql.contains("JOIN"));
    }

    /// `note` may be `NULL` and sorts descending; `id` is the primary key.
    fn seek_browse(filter: Option<Filter>, values: [Option<&str>; 2], backward: bool) -> Browse {
        let column = |name: &str, db_type: &str, kind| Column {
            name: name.into(),
            db_type: db_type.into(),
            kind,
        };
        Browse {
            table: TableRef::new("public", "big_table"),
            columns: vec![
                column("id", "bigint(20)", ColumnKind::Integer),
                column("note", "text", ColumnKind::Text),
            ],
            filter,
            sort: vec![
                Sort {
                    column: "note".into(),
                    direction: Direction::Desc,
                },
                Sort {
                    column: "id".into(),
                    direction: Direction::Asc,
                },
            ],
            primary_key: Vec::new(),
            limit: 500,
            offset: 0,
            seek: Some(Seek {
                values: values.map(|value| value.map(str::to_owned)).to_vec(),
                not_null: vec![false, true],
                backward,
                inclusive: false,
            }),
            keep_bytes: BYTES_PREVIEW_LEN,
        }
    }

    #[test]
    fn browse_seeks_past_the_anchor_row_without_offset() {
        let browse = seek_browse(
            Some(cond("id", Op::Gt("10".into()))),
            [Some("b"), Some("7")],
            false,
        );
        // Postgres sorts NULL first in a descending column, so no NULL note
        // comes after "b".
        assert_eq!(
            Postgres.browse(&browse),
            statement(
                concat!(
                    r#"SELECT CASE WHEN "id" IS NULL THEN NULL ELSE format('%s', "id") END, "#,
                    r#"CASE WHEN "note" IS NULL THEN NULL ELSE format('%s', "note") END "#,
                    r#"FROM (SELECT * FROM "public"."big_table" "#,
                    r#"WHERE ("id" > $1) AND "note" <= $2 "#,
                    r#"AND (("note" < $3) OR ("note" = $4 AND "id" > $5)) "#,
                    r#"ORDER BY "note" DESC, "id" ASC LIMIT 500) AS page "#,
                    r#"ORDER BY page."note" DESC, page."id" ASC"#,
                ),
                &["10", "b", "b", "b", "7"],
            )
        );
        // MariaDB sorts NULL last in a descending column, and casts the
        // integer key so that it does not compare as a double.
        assert_eq!(
            MariaDb.browse(&browse),
            statement(
                concat!(
                    "SELECT CAST(`id` AS CHAR), CAST(`note` AS CHAR) ",
                    "FROM `public`.`big_table` ",
                    "WHERE (`id` > ?) AND (`note` <= ? OR `note` IS NULL) ",
                    "AND (((`note` < ? OR `note` IS NULL)) ",
                    "OR (`note` = ? AND `id` > CAST(? AS DECIMAL(65, 0)))) ",
                    "ORDER BY `note` DESC, `id` ASC LIMIT 500",
                ),
                &["10", "b", "b", "b", "7"],
            )
        );
    }

    #[test]
    fn browse_seeks_back_from_a_null_anchor_and_restores_the_order() {
        let browse = seek_browse(None, [None, Some("7")], true);
        // Before a NULL note in `note DESC` order: on Postgres only NULL notes
        // with a smaller id; on MariaDB also every note that is not NULL.
        assert_eq!(
            Postgres.browse(&browse),
            statement(
                concat!(
                    r#"SELECT CASE WHEN "id" IS NULL THEN NULL ELSE format('%s', "id") END, "#,
                    r#"CASE WHEN "note" IS NULL THEN NULL ELSE format('%s', "note") END "#,
                    r#"FROM (SELECT * FROM "public"."big_table" "#,
                    r#"WHERE (("note" IS NULL AND "id" < $1)) "#,
                    r#"ORDER BY "note" ASC, "id" DESC LIMIT 500) AS page "#,
                    r#"ORDER BY page."note" DESC, page."id" ASC"#,
                ),
                &["7"],
            )
        );
        assert_eq!(
            MariaDb.browse(&browse),
            statement(
                concat!(
                    "SELECT CAST(`id` AS CHAR), CAST(`note` AS CHAR) ",
                    "FROM (SELECT * FROM `public`.`big_table` ",
                    "WHERE ((`note` IS NOT NULL) ",
                    "OR (`note` IS NULL AND `id` < CAST(? AS DECIMAL(65, 0)))) ",
                    "ORDER BY `note` ASC, `id` DESC LIMIT 500) AS page ",
                    "ORDER BY page.`note` DESC, page.`id` ASC",
                ),
                &["7"],
            )
        );
    }

    #[test]
    fn browse_in_key_order_seeks_on_the_key_alone() {
        let mut browse = seek_browse(None, [None, None], false);
        browse.sort.remove(0);
        browse.seek = Some(Seek {
            values: vec![Some("1000".into())],
            not_null: vec![true],
            backward: false,
            inclusive: false,
        });
        assert_eq!(
            MariaDb.browse(&browse),
            statement(
                concat!(
                    "SELECT CAST(`id` AS CHAR), CAST(`note` AS CHAR) ",
                    "FROM `public`.`big_table` ",
                    "WHERE ((`id` > CAST(? AS DECIMAL(65, 0)))) ",
                    "ORDER BY `id` ASC LIMIT 500",
                ),
                &["1000"],
            )
        );
    }

    #[test]
    fn an_inclusive_seek_reads_the_anchor_row_too() {
        let mut browse = seek_browse(None, [None, None], false);
        browse.sort.remove(0);
        browse.seek = Some(Seek {
            values: vec![Some("1000".into())],
            not_null: vec![true],
            backward: false,
            inclusive: true,
        });
        let postgres = Postgres.browse(&browse);
        assert!(
            postgres.sql.contains(
                r#"WHERE "id" >= $1 AND (("id" > $2) OR ("id" = $3)) ORDER BY "id" ASC LIMIT 500"#
            ),
            "{}",
            postgres.sql
        );
        assert_eq!(postgres.params, ["1000", "1000", "1000"].map(Param::from));
        let mariadb = MariaDb.browse(&browse);
        assert!(
            mariadb.sql.contains(concat!(
                "WHERE `id` >= CAST(? AS DECIMAL(65, 0)) ",
                "AND ((`id` > CAST(? AS DECIMAL(65, 0))) OR (`id` = CAST(? AS DECIMAL(65, 0)))) ",
                "ORDER BY `id` ASC LIMIT 500",
            )),
            "{}",
            mariadb.sql
        );
        assert_eq!(mariadb.params, ["1000", "1000", "1000"].map(Param::from));
    }

    #[test]
    fn an_inclusive_seek_starts_at_a_composite_key() {
        let mut browse = seek_browse(None, [None, None], false);
        browse.sort = ["tenant", "code", "id"]
            .map(|column| Sort {
                column: column.into(),
                direction: Direction::Asc,
            })
            .to_vec();
        // The anchor names two of the three sort columns.
        browse.seek = Some(Seek {
            values: vec![Some("7".into()), Some("b".into())],
            not_null: vec![true, true],
            backward: false,
            inclusive: true,
        });
        let statement = Postgres.browse(&browse);
        assert!(
            statement.sql.contains(concat!(
                r#"WHERE "tenant" >= $1 AND (("tenant" > $2) "#,
                r#"OR ("tenant" = $3 AND "code" > $4) "#,
                r#"OR ("tenant" = $5 AND "code" = $6)) "#,
                r#"ORDER BY "tenant" ASC, "code" ASC, "id" ASC LIMIT 500"#,
            )),
            "{}",
            statement.sql
        );
        assert_eq!(
            statement.params,
            ["7", "7", "7", "b", "7", "b"].map(Param::from)
        );

        // From a NULL at the end of the order, only the anchor is left.
        browse.sort.truncate(1);
        browse.seek = Some(Seek {
            values: vec![None],
            not_null: vec![false],
            backward: false,
            inclusive: true,
        });
        let statement = Postgres.browse(&browse);
        assert!(
            statement
                .sql
                .contains(r#"WHERE (("tenant" IS NULL)) ORDER BY"#),
            "{}",
            statement.sql
        );
    }

    #[test]
    fn decimal_scale_reads_the_column_type() {
        assert_eq!(decimal_scale("decimal(12,2)"), 2);
        assert_eq!(decimal_scale("decimal(10, 4) unsigned"), 4);
        assert_eq!(decimal_scale("decimal(10)"), 0);
        assert_eq!(decimal_scale("decimal"), 0);
    }

    #[test]
    fn browse_without_filter_or_sort_has_no_where_or_order() {
        let browse = Browse {
            table: TableRef::new("s", "t"),
            columns: Vec::new(),
            filter: None,
            sort: Vec::new(),
            primary_key: Vec::new(),
            limit: 1,
            offset: 0,
            seek: None,
            keep_bytes: BYTES_PREVIEW_LEN,
        };
        assert_eq!(
            Postgres.browse(&browse),
            statement(
                r#"SELECT  FROM (SELECT * FROM "s"."t" LIMIT 1 OFFSET 0) AS page"#,
                &[]
            )
        );
        assert_eq!(
            MariaDb.browse(&browse),
            statement("SELECT  FROM `s`.`t` LIMIT 1 OFFSET 0", &[])
        );
    }

    #[test]
    fn count_and_estimate_read_the_filtered_rows() {
        let table = TableRef::new("public", "big_table");
        let filter = cond("status", Op::Eq("paid".into()));
        assert_eq!(
            Postgres.count(&table, Some(&filter)),
            statement(
                r#"SELECT count(*) FROM "public"."big_table" WHERE "status" = $1"#,
                &["paid"]
            )
        );
        assert_eq!(
            MariaDb.count(&table, None),
            statement("SELECT count(*) FROM `public`.`big_table`", &[])
        );
        assert_eq!(
            Postgres.estimate(&table, None),
            statement(r#"EXPLAIN SELECT 1 FROM "public"."big_table""#, &[])
        );
        assert_eq!(
            MariaDb.estimate(&table, Some(&filter)),
            statement(
                "EXPLAIN SELECT 1 FROM `public`.`big_table` WHERE `status` = ?",
                &["paid"]
            )
        );
    }

    #[test]
    fn row_key_needs_a_column() {
        assert_eq!(RowKey::new(Vec::new()), None);
    }

    #[test]
    fn changes_compile_to_one_statement_each() {
        let table = TableRef::new("public", "items");
        let changes = [
            RowChange::Insert {
                values: vec![
                    ("name".into(), text("O'Brien")),
                    ("note".into(), Value::Null),
                    ("tag".into(), text("")),
                ],
            },
            RowChange::Insert { values: Vec::new() },
            RowChange::Update {
                key: key(&[("id", "7")]),
                changes: vec![("note".into(), Value::Null), ("tag".into(), text(""))],
            },
            RowChange::Update {
                key: key(&[("id", "8")]),
                changes: Vec::new(),
            },
            RowChange::Delete {
                key: key(&[("order_id", "1"), ("line", "2")]),
            },
        ];
        assert_eq!(
            Postgres.changes(&table, &changes),
            [
                statement(
                    r#"INSERT INTO "public"."items" ("name", "note", "tag") VALUES ($1, NULL, $2)"#,
                    &["O'Brien", ""],
                ),
                statement(r#"INSERT INTO "public"."items" DEFAULT VALUES"#, &[]),
                statement(
                    r#"UPDATE "public"."items" SET "note" = NULL, "tag" = $1 WHERE "id" = $2"#,
                    &["", "7"],
                ),
                statement(
                    r#"DELETE FROM "public"."items" WHERE "order_id" = $1 AND "line" = $2"#,
                    &["1", "2"],
                ),
            ]
        );
        assert_eq!(
            MariaDb.changes(&table, &changes),
            [
                statement(
                    "INSERT INTO `public`.`items` (`name`, `note`, `tag`) VALUES (?, NULL, ?)",
                    &["O'Brien", ""],
                ),
                statement("INSERT INTO `public`.`items` () VALUES ()", &[]),
                statement(
                    "UPDATE `public`.`items` SET `note` = NULL, `tag` = ? WHERE `id` = ?",
                    &["", "7"],
                ),
                statement(
                    "DELETE FROM `public`.`items` WHERE `order_id` = ? AND `line` = ?",
                    &["1", "2"],
                ),
            ]
        );
    }

    #[test]
    fn edit_values_that_read_as_sql_stay_bound_text() {
        let table = TableRef::new("public", "items");
        let changes = [RowChange::Update {
            key: key(&[("id", "1' OR '1'='1")]),
            changes: vec![
                ("note".into(), text("NULL")),
                ("tag".into(), text("'); DROP TABLE items; --")),
            ],
        }];
        assert_eq!(
            Postgres.changes(&table, &changes),
            [statement(
                r#"UPDATE "public"."items" SET "note" = $1, "tag" = $2 WHERE "id" = $3"#,
                &["NULL", "'); DROP TABLE items; --", "1' OR '1'='1"],
            )]
        );
        assert_eq!(
            MariaDb.changes(&table, &changes),
            [statement(
                "UPDATE `public`.`items` SET `note` = ?, `tag` = ? WHERE `id` = ?",
                &["NULL", "'); DROP TABLE items; --", "1' OR '1'='1"],
            )]
        );
    }

    #[test]
    fn changes_quote_injected_identifiers() {
        let table = TableRef::new("public", r#"t"; DROP TABLE users; --"#);
        let changes = [RowChange::Delete {
            key: key(&[(r#"id"; --"#, "1")]),
        }];
        assert_eq!(
            Postgres.changes(&table, &changes),
            [statement(
                r#"DELETE FROM "public"."t""; DROP TABLE users; --" WHERE "id""; --" = $1"#,
                &["1"],
            )]
        );
    }
}
