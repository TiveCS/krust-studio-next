//! Plain words for the Structure tab: defaults, foreign key rules, and the
//! names krust gives new keys and indexes.

use krust_core::sql::{ColumnDefault, Dialect, ForeignKey, ReferentialAction, TableRef};

/// What a column's default reads as in the list and its editor: `'gold'` for
/// a value, `0` for a number value, the SQL of an expression, `Next number` for an identity or
/// `AUTO_INCREMENT`, and `NULL` or `none` without one.
pub fn default_text(default: Option<&ColumnDefault>, nullable: bool) -> String {
    match default {
        Some(ColumnDefault::Value(value)) if is_number(value) => value.clone(),
        Some(ColumnDefault::Value(value)) => format!("'{}'", value.replace('\'', "''")),
        Some(ColumnDefault::Expression(sql)) => sql.clone(),
        Some(ColumnDefault::AutoIncrement) => NEXT_NUMBER.into(),
        None if nullable => "NULL".into(),
        None => "none".into(),
    }
}

const NEXT_NUMBER: &str = "Next number";

/// Reads what the user typed as a default, the way [`default_text`] writes
/// it: text in single quotes or a number is a value, `NULL`, `none` or
/// nothing is no default, `Next number` numbers new rows, and anything else
/// is SQL the server evaluates.
pub fn parse_default(text: &str) -> Option<ColumnDefault> {
    let text = text.trim();
    if text.is_empty() || text.eq_ignore_ascii_case("null") || text.eq_ignore_ascii_case("none") {
        return None;
    }
    if text.eq_ignore_ascii_case(NEXT_NUMBER) {
        return Some(ColumnDefault::AutoIncrement);
    }
    if let Some(inner) = text
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
        && quotes_paired(inner)
    {
        return Some(ColumnDefault::Value(inner.replace("''", "'")));
    }
    if is_number(text) {
        return Some(ColumnDefault::Value(text.to_owned()));
    }
    Some(ColumnDefault::Expression(text.to_owned()))
}

/// Whether `text` is a plain number such as `0`, `-1.5` or `2e3`.
fn is_number(text: &str) -> bool {
    text.parse::<f64>().is_ok()
        && text
            .chars()
            .all(|ch| ch.is_ascii_digit() || matches!(ch, '.' | '-' | '+' | 'e' | 'E'))
}

/// Whether every `'` in `text` is one of a doubled pair, so that `'text'`
/// is one string.
fn quotes_paired(text: &str) -> bool {
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\'' && chars.next() != Some('\'') {
            return false;
        }
    }
    true
}

/// Whose rows a rule acts on: this table's ("Points to other tables") or
/// the other table's ("Used by other tables").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Whose {
    Ours,
    Theirs,
}

/// A rule in plain words, for `ON DELETE` (`delete`) or `ON UPDATE`.
pub fn rule_text(rule: ReferentialAction, delete: bool, whose: Whose) -> &'static str {
    use ReferentialAction::*;
    use Whose::*;
    match (rule, delete, whose) {
        (NoAction, true, _) => "Block the delete",
        (NoAction, false, _) => "Block the change",
        (Restrict, true, _) => "Block the delete at once",
        (Restrict, false, _) => "Block the change at once",
        (Cascade, true, Ours) => "Delete these rows too",
        (Cascade, true, Theirs) => "Delete theirs too",
        (Cascade, false, Ours) => "Update this too",
        (Cascade, false, Theirs) => "Update theirs too",
        (SetNull, _, Ours) => "Set this to empty",
        (SetNull, _, Theirs) => "Set theirs to empty",
        (SetDefault, _, Ours) => "Set this to its default",
        (SetDefault, _, Theirs) => "Set theirs to their default",
    }
}

/// `customer_id` for one column, `order_id, line` for several.
pub fn key_columns(key: &ForeignKey) -> String {
    key.columns
        .iter()
        .map(|pair| pair.column.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// `customers . id`, with the schema when it is not `schema`, and the
/// columns in brackets when there are several.
pub fn key_target(key: &ForeignKey, schema: &str) -> String {
    let columns: Vec<&str> = key
        .columns
        .iter()
        .map(|pair| pair.referenced_column.as_str())
        .collect();
    let columns = match columns.as_slice() {
        [one] => (*one).to_owned(),
        many => format!("({})", many.join(", ")),
    };
    format!("{} . {columns}", table_name(&key.referenced_table, schema))
}

/// The table's name, with its schema when it is not `schema`.
pub fn table_name(table: &TableRef, schema: &str) -> String {
    if table.schema == schema {
        table.name.clone()
    } else {
        format!("{}.{}", table.schema, table.name)
    }
}

/// A name for a new index or key: `parts` joined with `_`, cut to the
/// limit of both stores (Postgres keeps 63 bytes, MariaDB 64 characters).
pub fn new_name(parts: &[&str]) -> String {
    let mut name = parts.join("_");
    if name.len() > 63 {
        let mut end = 63;
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        name.truncate(end);
    }
    name
}

/// Whether table `table` reads like what column `column` points at:
/// `customer_id` and `customers`, `zone` and `zone`, `category_id` and
/// `categories`.
pub fn names_match(column: &str, table: &str) -> bool {
    let column = column.to_lowercase();
    let table = table.to_lowercase();
    let stem = column
        .strip_suffix("_id")
        .or_else(|| column.strip_suffix("id").filter(|stem| !stem.is_empty()))
        .unwrap_or(&column)
        .trim_end_matches('_');
    if stem.is_empty() || stem == "id" {
        return false;
    }
    let plural = match stem.strip_suffix('y') {
        Some(root) => format!("{root}ies"),
        None if stem.ends_with('s') || stem.ends_with('x') => format!("{stem}es"),
        None => format!("{stem}s"),
    };
    [stem, plural.as_str()]
        .iter()
        .any(|name| table == *name || table.ends_with(&format!("_{name}")))
}

/// `1 row` or `3 rows`.
pub fn rows(count: u64) -> String {
    match count {
        1 => "1 row".to_owned(),
        n => format!("{n} rows"),
    }
}

/// A type for a new column.
pub fn new_column_type(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::Postgres => "text",
        Dialect::MariaDb => "varchar(255)",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_read_back_as_they_are_written() {
        let cases = [
            (Some(ColumnDefault::Value("gold".into())), "'gold'"),
            (Some(ColumnDefault::Value("it's".into())), "'it''s'"),
            (Some(ColumnDefault::Value(String::new())), "''"),
            (Some(ColumnDefault::Value("0".into())), "0"),
            (Some(ColumnDefault::Value("-1.5".into())), "-1.5"),
            (Some(ColumnDefault::Expression("now()".into())), "now()"),
            (Some(ColumnDefault::AutoIncrement), "Next number"),
            (None, "NULL"),
        ];
        for (default, text) in cases {
            assert_eq!(default_text(default.as_ref(), true), text);
            assert_eq!(parse_default(text), default, "{text}");
        }
        assert_eq!(default_text(None, false), "none");
        assert_eq!(parse_default("none"), None);
        assert_eq!(parse_default("  "), None);
        assert_eq!(
            parse_default("12.5"),
            Some(ColumnDefault::Value("12.5".into()))
        );
        // A quoted number stays a value; `inf` is not a plain number.
        assert_eq!(parse_default("'7'"), Some(ColumnDefault::Value("7".into())));
        assert_eq!(
            parse_default("inf"),
            Some(ColumnDefault::Expression("inf".into()))
        );
        // Quotes that do not hold one value are SQL.
        assert_eq!(
            parse_default("'a' || 'b'"),
            Some(ColumnDefault::Expression("'a' || 'b'".into()))
        );
        assert_eq!(
            parse_default("'new'::text"),
            Some(ColumnDefault::Expression("'new'::text".into()))
        );
        assert_eq!(
            parse_default("'it''s'"),
            Some(ColumnDefault::Value("it's".into()))
        );
    }

    #[test]
    fn new_names_fit_both_stores() {
        assert_eq!(
            new_name(&["orders", "zone_id", "fkey"]),
            "orders_zone_id_fkey"
        );
        let long = "é".repeat(40);
        let name = new_name(&[&long, "fkey"]);
        assert!(name.len() <= 63 && name.chars().count() <= 64);
        assert!(name.starts_with('é'));
    }

    #[test]
    fn a_column_suggests_the_table_it_names() {
        assert!(names_match("customer_id", "customers"));
        assert!(names_match("customer_id", "customer"));
        assert!(names_match("categoryId", "categories"));
        assert!(names_match("warehouse_zone_id", "warehouse_zones"));
        assert!(names_match("zone_id", "shop_zones"));
        assert!(names_match("box_id", "boxes"));
        assert!(!names_match("customer_id", "orders"));
        assert!(!names_match("id", "ids"));
        assert!(!names_match("zone_id", "ozones"));
        assert_eq!(rows(1), "1 row");
        assert_eq!(rows(0), "0 rows");
    }
}
