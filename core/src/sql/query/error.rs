//! Maps SQL server and driver errors onto 1-based line/column positions in the
//! SQL editor document.

use super::split::clamp_char_boundary;
use crate::sql::SqlError;

/// A position in the SQL editor document. `line` and `column` are 1-based in
/// Unicode scalar values; `byte_offset` is 0-based in the full document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceLocation {
    pub line: usize,
    pub column: usize,
    pub byte_offset: usize,
}

/// An editor-facing query error with optional structured server metadata and
/// source location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryError {
    pub message: String,
    pub code: Option<String>,
    pub detail: Option<String>,
    pub hint: Option<String>,
    pub location: Option<SourceLocation>,
}

/// Converts a 0-based `byte_offset` in `text` to a 1-based `(line, column)`
/// pair counted in Unicode characters.
pub fn byte_to_line_col(text: &str, byte_offset: usize) -> (usize, usize) {
    let clamped = clamp_char_boundary(text, byte_offset);
    let mut line = 1usize;
    let mut column = 1usize;
    for ch in text[..clamped].chars() {
        if ch == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    (line, column)
}

/// Resolves `error` (produced while executing `statement_sql` starting at
/// `statement_start_byte` inside `full_sql`) into a [`QueryError`] with a
/// document-relative [`SourceLocation`].
pub fn locate_error(
    full_sql: &str,
    statement_start_byte: usize,
    statement_sql: &str,
    error: &SqlError,
) -> QueryError {
    match error {
        SqlError::Server(err) => {
            let local_offset = if let Some(pos) = err.position {
                char_index_to_byte(statement_sql, (pos as usize).saturating_sub(1))
            } else if let Some(line_num) = parse_at_line(&err.message) {
                line_start_byte(statement_sql, line_num)
            } else {
                0
            };
            let location =
                location_in_document(full_sql, statement_start_byte.saturating_add(local_offset));
            QueryError {
                message: err.message.clone(),
                code: (!err.code.is_empty()).then(|| err.code.clone()),
                detail: err.detail.clone(),
                hint: err.hint.clone(),
                location,
            }
        }
        SqlError::Connection(message) => QueryError {
            message: message.clone(),
            code: None,
            detail: None,
            hint: None,
            location: location_in_document(full_sql, statement_start_byte),
        },
        SqlError::Canceled | SqlError::NoRow { .. } => QueryError {
            message: error.to_string(),
            code: None,
            detail: None,
            hint: None,
            location: location_in_document(full_sql, statement_start_byte),
        },
    }
}

fn location_in_document(full_sql: &str, byte_offset: usize) -> Option<SourceLocation> {
    if full_sql.is_empty() {
        return None;
    }
    let byte_offset = clamp_char_boundary(full_sql, byte_offset);
    let (line, column) = byte_to_line_col(full_sql, byte_offset);
    Some(SourceLocation {
        line,
        column,
        byte_offset,
    })
}

fn char_index_to_byte(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(byte, _)| byte)
}

/// Parses the positive integer `N` from a MariaDB/MySQL `"at line N"` syntax
/// error suffix, preferring the rightmost occurrence so quoted SQL snippets
/// containing `"at line "` do not shadow the server's line number.
fn parse_at_line(message: &str) -> Option<usize> {
    const NEEDLE: &str = "at line ";
    let mut search = message;
    while let Some(idx) = search.rfind(NEEDLE) {
        let rest = &search[idx + NEEDLE.len()..];
        let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits_len > 0 {
            let after = rest.as_bytes().get(digits_len);
            let valid_end = after.is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_');
            if valid_end
                && let Ok(line) = rest[..digits_len].parse::<usize>()
                && line >= 1
            {
                return Some(line);
            }
        }
        search = &search[..idx];
    }
    None
}

/// Returns the byte offset of 1-based line `line_num` within `text`.
fn line_start_byte(text: &str, line_num: usize) -> usize {
    if line_num <= 1 {
        return 0;
    }
    let mut current_line = 1usize;
    for (idx, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            current_line += 1;
            if current_line == line_num {
                return idx + 1;
            }
        }
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::{
        Dialect, ServerError,
        query::split::{split_statements, statement_at},
    };

    #[test]
    fn byte_to_line_col_counts_unicode_characters_and_newlines() {
        let text = "SELECT '🦀',\n  bad_col";
        assert_eq!(byte_to_line_col(text, 0), (1, 1));
        let comma = text.find(',').unwrap();
        // `SELECT '🦀'` is 10 Unicode chars, so `,` is at column 11.
        assert_eq!(byte_to_line_col(text, comma), (1, 11));
        let bad = text.find("bad_col").unwrap();
        assert_eq!(byte_to_line_col(text, bad), (2, 3));
        // Clamping past end and inside UTF-8 codepoint does not panic.
        assert_eq!(byte_to_line_col(text, 999), (2, 10));
        let mid_crab = text.find('🦀').unwrap() + 2;
        assert_eq!(byte_to_line_col(text, mid_crab), (1, 9));
    }

    #[test]
    fn locate_error_maps_postgres_position_across_multi_statement_utf8() {
        let full = "SELECT '🦀';\nSELECT 'é', nope FROM t;";
        let spans = split_statements(full, Dialect::Postgres);
        let second = &spans[1];
        assert_eq!(second.sql, "SELECT 'é', nope FROM t");

        // In `SELECT 'é', nope FROM t`: `SELECT 'é', ` is 12 chars, so `nope` starts at 1-based char 13.
        let err = SqlError::Server(ServerError {
            code: "42703".into(),
            message: "column \"nope\" does not exist".into(),
            detail: Some("some detail".into()),
            hint: Some("check spelling".into()),
            position: Some(13),
        });
        let located = locate_error(full, second.range.start, second.sql, &err);
        let expected_byte = full.find("nope").unwrap();
        assert_eq!(located.code.as_deref(), Some("42703"));
        assert_eq!(located.detail.as_deref(), Some("some detail"));
        assert_eq!(located.hint.as_deref(), Some("check spelling"));
        assert_eq!(
            located.location,
            Some(SourceLocation {
                line: 2,
                column: 13,
                byte_offset: expected_byte,
            })
        );
    }

    #[test]
    fn locate_error_parses_mariadb_at_line_offset_in_multi_statement_script() {
        let full = "SELECT 1;\n\nSELECT 'at line 99'\nFROMM type_matrix";
        let stmt = statement_at(full, full.len(), Dialect::MariaDb).unwrap();
        assert_eq!(stmt.sql, "SELECT 'at line 99'\nFROMM type_matrix");

        let err = SqlError::Server(ServerError {
            code: "1064".into(),
            message: "You have an error in your SQL syntax; check the manual near 'at line 99'\nFROMM type_matrix' at line 2".into(),
            detail: None,
            hint: None,
            position: None,
        });
        let located = locate_error(full, stmt.range.start, stmt.sql, &err);
        let expected_byte = full.find("FROMM").unwrap();
        assert_eq!(located.code.as_deref(), Some("1064"));
        assert_eq!(
            located.location,
            Some(SourceLocation {
                line: 4,
                column: 1,
                byte_offset: expected_byte,
            })
        );
    }

    #[test]
    fn locate_error_falls_back_to_statement_start_and_handles_other_variants() {
        let full = "SELECT 1;\nSELECT nope FROM t";
        let start = full.find("SELECT nope").unwrap();
        let stmt = &full[start..];

        let no_pos = SqlError::Server(ServerError {
            code: "1054".into(),
            message: "Unknown column 'nope' in 'SELECT'".into(),
            detail: None,
            hint: None,
            position: None,
        });
        let located = locate_error(full, start, stmt, &no_pos);
        assert_eq!(
            located.location,
            Some(SourceLocation {
                line: 2,
                column: 1,
                byte_offset: start,
            })
        );

        let canceled = locate_error(full, start, stmt, &SqlError::Canceled);
        assert_eq!(canceled.code, None);
        assert_eq!(canceled.message, "the statement was canceled");
        assert_eq!(
            canceled.location,
            Some(SourceLocation {
                line: 2,
                column: 1,
                byte_offset: start,
            })
        );

        let conn_err = locate_error(
            full,
            start,
            stmt,
            &SqlError::Connection("connection reset".into()),
        );
        assert_eq!(conn_err.message, "connection reset");
        assert_eq!(conn_err.location.unwrap().line, 2);

        let no_row = locate_error(full, start, stmt, &SqlError::NoRow { statement: 0 });
        assert_eq!(no_row.message, "statement 1 matched no row");
        assert_eq!(no_row.location.unwrap().line, 2);

        let empty_doc = locate_error("", 0, "", &SqlError::Canceled);
        assert_eq!(empty_doc.location, None);
    }
}
