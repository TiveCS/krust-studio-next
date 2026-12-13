//! Dialect-aware SQL statement splitting and cursor/selection targeting.

use std::ops::Range;

use crate::sql::Dialect;

/// One non-empty SQL statement sliced from a script, with its exact byte range
/// in the source document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatementSpan<'a> {
    pub sql: &'a str,
    pub range: Range<usize>,
}

/// Splits `sql` on top-level semicolons into trimmed statements.
///
/// Leading and trailing whitespace and comments are stripped from each
/// statement so `span.range` bounds the exact SQL tokens and
/// `&sql[span.range.clone()] == span.sql`. Empty and comment-only segments are
/// omitted.
pub fn split_statements(sql: &str, dialect: Dialect) -> Vec<StatementSpan<'_>> {
    let mut statements = Vec::new();
    let mut i = 0;
    let mut first_token_start: Option<usize> = None;
    let mut last_token_end = 0;

    while i < sql.len() {
        match next_step(sql, i, dialect) {
            Step::Whitespace(end) | Step::Comment(end) => {
                i = end;
            }
            Step::Token(end) => {
                first_token_start.get_or_insert(i);
                last_token_end = end;
                i = end;
            }
            Step::Semicolon(end) => {
                if let Some(start) = first_token_start.take() {
                    statements.push(StatementSpan {
                        sql: &sql[start..last_token_end],
                        range: start..last_token_end,
                    });
                }
                i = end;
            }
        }
    }

    if let Some(start) = first_token_start {
        statements.push(StatementSpan {
            sql: &sql[start..last_token_end],
            range: start..last_token_end,
        });
    }

    statements
}

/// Returns the statement targeted by `cursor_byte`.
///
/// If `cursor_byte` falls inside a statement's range (inclusive of endpoints),
/// that statement is returned. If it falls in whitespace, comments, or
/// semicolons between or after statements, the preceding statement is
/// returned; if none precedes it, the first statement after `cursor_byte` is
/// returned.
pub fn statement_at(sql: &str, cursor_byte: usize, dialect: Dialect) -> Option<StatementSpan<'_>> {
    let cursor = clamp_char_boundary(sql, cursor_byte);
    let statements = split_statements(sql, dialect);
    if statements.is_empty() {
        return None;
    }
    if let Some(enclosing) = statements
        .iter()
        .find(|span| span.range.start <= cursor && cursor <= span.range.end)
    {
        return Some(enclosing.clone());
    }
    if let Some(preceding) = statements.iter().rfind(|span| span.range.end < cursor) {
        return Some(preceding.clone());
    }
    statements.into_iter().next()
}

/// Splits the statements contained in `selection`, preserving byte offsets in
/// `sql` coordinates.
pub fn statements_in_range(
    sql: &str,
    selection: Range<usize>,
    dialect: Dialect,
) -> Vec<StatementSpan<'_>> {
    let start = clamp_char_boundary(sql, selection.start);
    let end = clamp_char_boundary(sql, selection.end);
    if start >= end {
        return Vec::new();
    }
    split_statements(&sql[start..end], dialect)
        .into_iter()
        .map(|span| StatementSpan {
            sql: span.sql,
            range: (span.range.start + start)..(span.range.end + start),
        })
        .collect()
}

/// Returns the untrimmed top-level semicolon-delimited segment containing
/// `cursor_byte`.
pub(crate) fn current_segment_range(
    sql: &str,
    cursor_byte: usize,
    dialect: Dialect,
) -> Range<usize> {
    let cursor = clamp_char_boundary(sql, cursor_byte);
    let mut seg_start = 0;
    let mut i = 0;
    while i < sql.len() {
        match next_step(sql, i, dialect) {
            Step::Semicolon(end) => {
                if i < cursor {
                    seg_start = end;
                    i = end;
                } else {
                    return seg_start..i;
                }
            }
            Step::Whitespace(end) | Step::Comment(end) | Step::Token(end) => {
                i = end;
            }
        }
    }
    seg_start..sql.len()
}

pub(crate) fn clamp_char_boundary(text: &str, byte_offset: usize) -> usize {
    let mut idx = byte_offset.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

enum Step {
    Whitespace(usize),
    Comment(usize),
    Semicolon(usize),
    Token(usize),
}

fn next_step(sql: &str, i: usize, dialect: Dialect) -> Step {
    let bytes = sql.as_bytes();
    let b = bytes[i];

    if b == b';' {
        return Step::Semicolon(i + 1);
    }

    if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
        return Step::Comment(scan_line_comment(sql, i + 2));
    }

    if dialect == Dialect::MariaDb && b == b'#' {
        return Step::Comment(scan_line_comment(sql, i + 1));
    }

    if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
        return Step::Comment(scan_block_comment(sql, i, dialect == Dialect::Postgres));
    }

    if b == b'\'' {
        return Step::Token(scan_single_quoted(sql, i, dialect == Dialect::MariaDb));
    }

    if dialect == Dialect::Postgres
        && matches!(b, b'E' | b'e')
        && bytes.get(i + 1) == Some(&b'\'')
        && !prev_is_ident_char(sql, i)
    {
        return Step::Token(scan_single_quoted(sql, i + 1, true));
    }

    if b == b'"' {
        return Step::Token(scan_doubled_quote(sql, i, b'"'));
    }

    if dialect == Dialect::MariaDb && b == b'`' {
        return Step::Token(scan_doubled_quote(sql, i, b'`'));
    }

    if dialect == Dialect::Postgres
        && b == b'$'
        && !prev_is_ident_char(sql, i)
        && let Some(tag) = match_dollar_tag(sql, i)
    {
        let body_start = i + tag.len();
        let end = match sql[body_start..].find(tag) {
            Some(rel) => body_start + rel + tag.len(),
            None => sql.len(),
        };
        return Step::Token(end);
    }

    let ch = sql[i..].chars().next().unwrap();
    let end = i + ch.len_utf8();
    if ch.is_whitespace() {
        Step::Whitespace(end)
    } else {
        Step::Token(end)
    }
}

pub(crate) fn prev_is_ident_char(sql: &str, idx: usize) -> bool {
    sql[..idx]
        .chars()
        .next_back()
        .is_some_and(|ch| ch.is_alphanumeric() || ch == '_' || ch == '$')
}

pub(crate) fn match_dollar_tag(sql: &str, start: usize) -> Option<&str> {
    let rest = &sql[start..];
    if !rest.starts_with('$') {
        return None;
    }
    let after = &rest[1..];
    if after.starts_with('$') {
        return Some("$$");
    }
    let mut chars = after.char_indices();
    let (_, first) = chars.next()?;
    if !(first.is_alphabetic() || first == '_') {
        return None;
    }
    for (offset, ch) in chars {
        if ch == '$' {
            return Some(&rest[..1 + offset + 1]);
        }
        if !(ch.is_alphanumeric() || ch == '_') {
            return None;
        }
    }
    None
}

pub(crate) fn scan_single_quoted(sql: &str, open_quote: usize, backslash_escape: bool) -> usize {
    let bytes = sql.as_bytes();
    let mut i = open_quote + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if backslash_escape => {
                i += 1;
                if i < bytes.len() {
                    let ch = sql[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            b'\'' => {
                i += 1;
                if bytes.get(i) == Some(&b'\'') {
                    i += 1;
                } else {
                    return i;
                }
            }
            _ => {
                let ch = sql[i..].chars().next().unwrap();
                i += ch.len_utf8();
            }
        }
    }
    sql.len()
}

fn scan_doubled_quote(sql: &str, open_quote: usize, quote: u8) -> usize {
    let bytes = sql.as_bytes();
    let mut i = open_quote + 1;
    while i < bytes.len() {
        if bytes[i] == quote {
            i += 1;
            if bytes.get(i) == Some(&quote) {
                i += 1;
            } else {
                return i;
            }
        } else {
            let ch = sql[i..].chars().next().unwrap();
            i += ch.len_utf8();
        }
    }
    sql.len()
}

pub(crate) fn scan_line_comment(sql: &str, start: usize) -> usize {
    match sql[start..].find('\n') {
        Some(rel) => start + rel + 1,
        None => sql.len(),
    }
}

pub(crate) fn scan_block_comment(sql: &str, start: usize, nested: bool) -> usize {
    let bytes = sql.as_bytes();
    let mut i = start + 2;
    let mut depth = 1usize;
    while i < bytes.len() {
        if nested && bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return i;
            }
        } else {
            let ch = sql[i..].chars().next().unwrap();
            i += ch.len_utf8();
        }
    }
    sql.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_multiple_statements_and_preserves_ranges() {
        let sql = "SELECT 1; SELECT 2;\nSELECT 3";
        let spans = split_statements(sql, Dialect::Postgres);
        let texts: Vec<_> = spans.iter().map(|s| s.sql).collect();
        assert_eq!(texts, ["SELECT 1", "SELECT 2", "SELECT 3"]);
        for span in &spans {
            assert_eq!(&sql[span.range.clone()], span.sql);
        }
    }

    #[test]
    fn trims_leading_and_trailing_comments_and_keeps_inline_comments() {
        let sql = concat!(
            "-- leading\n",
            "/* block */  SELECT 1 /* keep */ + 2 -- trailing\n",
            "/* also trailing */;\n",
            "-- only comment\n",
            ";\n",
            "/* block only */",
            "SELECT 3;"
        );
        let spans = split_statements(sql, Dialect::Postgres);
        let texts: Vec<_> = spans.iter().map(|s| s.sql).collect();
        assert_eq!(texts, ["SELECT 1 /* keep */ + 2", "SELECT 3"]);
        for span in &spans {
            assert_eq!(&sql[span.range.clone()], span.sql);
        }
    }

    #[test]
    fn skips_semicolons_in_quotes_and_identifiers() {
        let pg = r#"SELECT 'a;b', 'it''s;ok', "col;name", "a"";b"; SELECT 2"#;
        let spans = split_statements(pg, Dialect::Postgres);
        assert_eq!(spans.len(), 2);
        assert_eq!(
            spans[0].sql,
            r#"SELECT 'a;b', 'it''s;ok', "col;name", "a"";b""#
        );
        assert_eq!(spans[1].sql, "SELECT 2");

        // On Postgres, plain single quotes do not escape backslashes.
        let pg_backslash = r"SELECT 'abc\'; SELECT 2";
        let spans = split_statements(pg_backslash, Dialect::Postgres);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].sql, r"SELECT 'abc\'");
        assert_eq!(spans[1].sql, "SELECT 2");

        // Postgres E'...' strings do support backslash escapes.
        let pg_escape = r"SELECT E'abc\'; still'; SELECT 2";
        let spans = split_statements(pg_escape, Dialect::Postgres);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].sql, r"SELECT E'abc\'; still'");
        assert_eq!(spans[1].sql, "SELECT 2");

        // On MariaDB, backslash escapes quotes in single-quoted strings, and `\\` closes cleanly.
        let maria = r"SELECT 'it\';s', 'end\\', `col;name`, `a``;b`; SELECT 2";
        let spans = split_statements(maria, Dialect::MariaDb);
        assert_eq!(spans.len(), 2);
        assert_eq!(
            spans[0].sql,
            r"SELECT 'it\';s', 'end\\', `col;name`, `a``;b`"
        );
        assert_eq!(spans[1].sql, "SELECT 2");
    }

    #[test]
    fn handles_postgres_dollar_quotes_and_nested_block_comments() {
        let sql = concat!(
            "CREATE FUNCTION f() RETURNS int AS $fn$\n",
            "BEGIN\n",
            "  PERFORM $$a;b$$;\n",
            "  RETURN 1;\n",
            "END;\n",
            "$fn$ LANGUAGE plpgsql;\n",
            "/* outer /* inner ; */ still comment ; */ SELECT $1 + $2;"
        );
        let spans = split_statements(sql, Dialect::Postgres);
        assert_eq!(spans.len(), 2);
        assert!(spans[0].sql.starts_with("CREATE FUNCTION"));
        assert!(spans[0].sql.ends_with("LANGUAGE plpgsql"));
        assert_eq!(spans[1].sql, "SELECT $1 + $2");
        for span in &spans {
            assert_eq!(&sql[span.range.clone()], span.sql);
        }
    }

    #[test]
    fn handles_mariadb_hash_comments_and_non_nested_block_comments() {
        let sql = "SELECT 1 # hash; comment\n; /* outer /* inner */ SELECT 2";
        let spans = split_statements(sql, Dialect::MariaDb);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].sql, "SELECT 1");
        assert_eq!(spans[1].sql, "SELECT 2");

        // On Postgres `#` is an operator, not a comment.
        let pg_hash = "SELECT 1 # 2; SELECT 3";
        let spans = split_statements(pg_hash, Dialect::Postgres);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].sql, "SELECT 1 # 2");
        assert_eq!(spans[1].sql, "SELECT 3");
    }

    #[test]
    fn handles_utf8_and_unclosed_delimiters() {
        let sql = "SELECT '🦀;日本語'; SELECT 'unclosed; tail";
        let spans = split_statements(sql, Dialect::Postgres);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].sql, "SELECT '🦀;日本語'");
        assert_eq!(spans[1].sql, "SELECT 'unclosed; tail");
        for span in &spans {
            assert_eq!(&sql[span.range.clone()], span.sql);
        }
    }

    #[test]
    fn statement_at_targets_enclosing_preceding_or_first() {
        let sql = "  -- lead\n  SELECT 1;   \nSELECT '🦀';  ";
        let spans = split_statements(sql, Dialect::Postgres);
        assert_eq!(spans.len(), 2);

        // Before first statement -> first statement.
        assert_eq!(
            statement_at(sql, 0, Dialect::Postgres).unwrap().sql,
            "SELECT 1"
        );
        // Inside first statement and at its exact endpoints.
        assert_eq!(
            statement_at(sql, spans[0].range.start, Dialect::Postgres)
                .unwrap()
                .sql,
            "SELECT 1"
        );
        assert_eq!(
            statement_at(sql, spans[0].range.end, Dialect::Postgres)
                .unwrap()
                .sql,
            "SELECT 1"
        );
        // Between statements (after semicolon) -> preceding statement.
        assert_eq!(
            statement_at(sql, spans[0].range.end + 2, Dialect::Postgres)
                .unwrap()
                .sql,
            "SELECT 1"
        );
        // Inside multibyte char in second statement -> snaps cleanly to char boundary.
        let crab_byte = sql.find('🦀').unwrap() + 2;
        assert_eq!(
            statement_at(sql, crab_byte, Dialect::Postgres).unwrap().sql,
            "SELECT '🦀'"
        );
        // Past end -> clamps and returns last statement.
        assert_eq!(
            statement_at(sql, 999, Dialect::Postgres).unwrap().sql,
            "SELECT '🦀'"
        );
        // Empty or comment-only -> None.
        assert_eq!(statement_at("  -- nothing\n", 0, Dialect::Postgres), None);
    }

    #[test]
    fn statements_in_range_shifts_offsets_to_document_coordinates() {
        let sql = "SELECT '🦀'; SELECT 2; SELECT 3;";
        let start = sql.find("SELECT 2").unwrap();
        let end = sql.len();
        let spans = statements_in_range(sql, start..end, Dialect::Postgres);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].sql, "SELECT 2");
        assert_eq!(spans[1].sql, "SELECT 3");
        for span in &spans {
            assert_eq!(&sql[span.range.clone()], span.sql);
        }

        // Non-char-boundary and reversed ranges do not panic.
        let mid_crab = sql.find('🦀').unwrap() + 1;
        assert!(statements_in_range(sql, end..start, Dialect::Postgres).is_empty());
        let clipped = statements_in_range(sql, mid_crab..end, Dialect::Postgres);
        assert!(!clipped.is_empty());
        for span in &clipped {
            assert_eq!(&sql[span.range.clone()], span.sql);
        }
    }
}
