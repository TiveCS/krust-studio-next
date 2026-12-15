//! Pure text edits behind the SQL editor's writing helpers: toggling line
//! comments and upper-casing keywords as they are typed.

use std::ops::Range;

use super::split::code_at;
use crate::sql::Dialect;

/// One replacement in the editor's text, and the selection to restore
/// afterwards. Ranges are UTF-8 byte offsets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextEdit {
    pub range: Range<usize>,
    pub replacement: String,
    pub selection: Range<usize>,
}

/// The comment marker the toggle inserts. MariaDB needs the space after `--`
/// for the line to be a comment at all.
const LINE_COMMENT: &str = "-- ";

/// Comments or uncomments the lines that `selection` touches, the way code
/// editors do with `Ctrl+/`.
///
/// When every non-blank line already starts with `--`, the markers (and one
/// space after each) are removed. Otherwise `-- ` is added to every non-blank
/// line at the smallest indentation among them, so the block stays aligned.
/// A selection that ends at the very start of a line leaves that line out.
pub fn toggle_line_comment(text: &str, selection: Range<usize>) -> TextEdit {
    let start = floor_char_boundary(text, selection.start.min(text.len()));
    let end = floor_char_boundary(text, selection.end.min(text.len())).max(start);

    let first_line = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let last_pos = if end > start && end > first_line && text.as_bytes()[end - 1] == b'\n' {
        end - 1
    } else {
        end
    };
    let block_end = text[last_pos..]
        .find('\n')
        .map_or(text.len(), |i| last_pos + i);
    let block = &text[first_line..block_end];

    // (start offset in `text`, line without its `\n`)
    let mut lines = Vec::new();
    let mut offset = first_line;
    for line in block.split('\n') {
        lines.push((offset, line));
        offset += line.len() + 1;
    }

    let is_blank = |line: &str| line.trim().is_empty();
    let indent_of = |line: &str| line.len() - line.trim_start_matches([' ', '\t']).len();
    let all_blank = lines.iter().all(|(_, line)| is_blank(line));
    let uncomment = !all_blank
        && lines
            .iter()
            .filter(|(_, line)| !is_blank(line))
            .all(|(_, line)| line.trim_start().starts_with("--"));

    // (position in `text`, bytes removed, bytes inserted)
    let mut edits: Vec<(usize, usize, usize)> = Vec::new();
    let mut replacement = String::with_capacity(block.len() + lines.len() * 3);
    if uncomment {
        for (i, (line_start, line)) in lines.iter().enumerate() {
            if i > 0 {
                replacement.push('\n');
            }
            if is_blank(line) {
                replacement.push_str(line);
                continue;
            }
            let indent = indent_of(line);
            let rest = &line[indent + 2..];
            let removed = if rest.starts_with(' ') { 3 } else { 2 };
            replacement.push_str(&line[..indent]);
            replacement.push_str(&line[indent + removed..]);
            edits.push((line_start + indent, removed, 0));
        }
    } else {
        let column = lines
            .iter()
            .filter(|(_, line)| all_blank || !is_blank(line))
            .map(|(_, line)| indent_of(line))
            .min()
            .unwrap_or(0);
        for (i, (line_start, line)) in lines.iter().enumerate() {
            if i > 0 {
                replacement.push('\n');
            }
            if !all_blank && is_blank(line) {
                replacement.push_str(line);
                continue;
            }
            let column = column.min(line.len());
            replacement.push_str(&line[..column]);
            replacement.push_str(LINE_COMMENT);
            replacement.push_str(&line[column..]);
            edits.push((line_start + column, 0, LINE_COMMENT.len()));
        }
    }

    let map = |pos: usize| -> usize {
        let mut out = pos as isize;
        for &(at, removed, inserted) in &edits {
            if removed > 0 {
                if pos >= at + removed {
                    out -= removed as isize;
                } else if pos > at {
                    out -= (pos - at) as isize;
                }
            } else if pos >= at {
                out += inserted as isize;
            }
        }
        out.max(0) as usize
    };
    let selection = if selection.start == selection.end {
        let cursor = map(start);
        cursor..cursor
    } else {
        map(start)..map(end)
    };

    TextEdit {
        range: first_line..block_end,
        replacement,
        selection,
    }
}

/// Keywords the editor upper-cases as they are typed. Words that are also
/// common column or table names (`key`, `count`, `name`, `user`, …) are left
/// out, because upper-casing an identifier can change what MariaDB resolves
/// on a case-sensitive file system.
const AUTO_UPPERCASE: &[&str] = &[
    "ALL",
    "ALTER",
    "AND",
    "AS",
    "ASC",
    "BETWEEN",
    "BY",
    "CASE",
    "CROSS",
    "DELETE",
    "DESC",
    "DISTINCT",
    "DROP",
    "ELSE",
    "END",
    "EXCEPT",
    "EXISTS",
    "EXPLAIN",
    "FALSE",
    "FROM",
    "FULL",
    "GROUP",
    "HAVING",
    "ILIKE",
    "IN",
    "INNER",
    "INSERT",
    "INTERSECT",
    "INTO",
    "IS",
    "JOIN",
    "LEFT",
    "LIKE",
    "LIMIT",
    "NATURAL",
    "NOT",
    "NULL",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OUTER",
    "RETURNING",
    "RIGHT",
    "SELECT",
    "SET",
    "THEN",
    "TRUE",
    "TRUNCATE",
    "UNION",
    "UPDATE",
    "USING",
    "VALUES",
    "WHEN",
    "WHERE",
    "WITH",
    "CREATE",
];

/// After a delimiter is typed at `word_end`, returns the byte range of the
/// keyword just before it when that keyword should be upper-cased, along
/// with the upper-case text.
///
/// Skips words inside strings, comments and quoted identifiers, qualified
/// names (`t.order`), and words already in upper case.
pub fn keyword_to_uppercase(
    sql: &str,
    word_end: usize,
    dialect: Dialect,
) -> Option<(Range<usize>, String)> {
    if word_end > sql.len() || !sql.is_char_boundary(word_end) {
        return None;
    }
    let word_start = sql[..word_end]
        .char_indices()
        .rev()
        .take_while(|(_, ch)| ch.is_ascii_alphanumeric() || *ch == '_')
        .last()
        .map(|(i, _)| i)?;
    let word = &sql[word_start..word_end];
    if !word.bytes().any(|b| b.is_ascii_lowercase()) {
        return None;
    }
    let upper = word.to_ascii_uppercase();
    if !AUTO_UPPERCASE.contains(&upper.as_str()) {
        return None;
    }
    // Part of a longer name (`é_from`, `$from`) or a qualified name
    // (`t.order`, `::text`).
    if let Some(prev) = sql[..word_start].chars().next_back()
        && (prev.is_alphanumeric() || matches!(prev, '_' | '$' | '.' | ':' | '@' | '"' | '`'))
    {
        return None;
    }
    if !code_at(sql, word_start, dialect) {
        return None;
    }
    Some((word_start..word_end, upper))
}

fn floor_char_boundary(text: &str, mut idx: usize) -> usize {
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(text: &str, edit: &TextEdit) -> String {
        let mut out = text.to_owned();
        out.replace_range(edit.range.clone(), &edit.replacement);
        out
    }

    #[test]
    fn toggle_comments_the_cursor_line_and_back() {
        let text = "SELECT 1;\n  SELECT 2;\nSELECT 3;";
        let cursor = text.find("SELECT 2").unwrap() + 3;
        let edit = toggle_line_comment(text, cursor..cursor);
        let commented = apply(text, &edit);
        assert_eq!(commented, "SELECT 1;\n  -- SELECT 2;\nSELECT 3;");
        assert_eq!(edit.selection, cursor + 3..cursor + 3);

        let edit = toggle_line_comment(&commented, edit.selection.clone());
        assert_eq!(apply(&commented, &edit), text);
        assert_eq!(edit.selection, cursor..cursor);
    }

    #[test]
    fn toggle_comments_a_block_at_its_smallest_indent_and_skips_blank_lines() {
        let text = "    a\n  b\n\n      c\nd";
        let start = 0;
        let end = text.find("c").unwrap() + 1;
        let edit = toggle_line_comment(text, start..end);
        let commented = apply(text, &edit);
        assert_eq!(commented, "  --   a\n  -- b\n\n  --     c\nd");
        assert_eq!(
            &commented[edit.selection.clone()],
            "  --   a\n  -- b\n\n  --     c"
        );

        let edit = toggle_line_comment(&commented, edit.selection.clone());
        assert_eq!(apply(&commented, &edit), text);
    }

    #[test]
    fn toggle_adds_markers_when_only_some_lines_are_comments() {
        let text = "-- a\nb";
        let edit = toggle_line_comment(text, 0..text.len());
        assert_eq!(apply(text, &edit), "-- -- a\n-- b");
    }

    #[test]
    fn toggle_leaves_out_a_line_the_selection_only_reaches_the_start_of() {
        let text = "a\nb\nc";
        let edit = toggle_line_comment(text, 0..4);
        assert_eq!(apply(text, &edit), "-- a\n-- b\nc");
    }

    #[test]
    fn toggle_removes_markers_written_without_a_space() {
        let text = "--a\n  --  b";
        let edit = toggle_line_comment(text, 0..text.len());
        assert_eq!(apply(text, &edit), "a\n   b");
    }

    #[test]
    fn toggle_on_an_empty_line_adds_a_marker() {
        let edit = toggle_line_comment("", 0..0);
        assert_eq!(apply("", &edit), "-- ");
        assert_eq!(edit.selection, 3..3);
    }

    #[test]
    fn uppercases_keywords_in_code_only() {
        fn up(sql: &str, dialect: Dialect) -> Option<(&str, String)> {
            keyword_to_uppercase(sql, sql.len() - 1, dialect)
                .map(|(range, text)| (&sql[range], text))
        }
        assert_eq!(
            up("select ", Dialect::Postgres),
            Some(("select", "SELECT".into()))
        );
        assert_eq!(
            up("SELECT * from(", Dialect::MariaDb),
            Some(("from", "FROM".into()))
        );
        assert_eq!(
            up("SELECT a\nfrom t where\n", Dialect::Postgres),
            Some(("where", "WHERE".into()))
        );
        assert_eq!(
            up("Select ", Dialect::Postgres),
            Some(("Select", "SELECT".into()))
        );
        // Already upper case, not a keyword, or part of another name.
        assert_eq!(up("SELECT ", Dialect::Postgres), None);
        assert_eq!(up("SELECT name ", Dialect::Postgres), None);
        assert_eq!(up("SELECT t.order ", Dialect::Postgres), None);
        assert_eq!(up("SELECT x::text ", Dialect::Postgres), None);
        assert_eq!(up("SELECT is_from ", Dialect::Postgres), None);
        // Inside strings, comments, and quoted identifiers.
        assert_eq!(up("SELECT 'select ", Dialect::Postgres), None);
        assert_eq!(up("-- select ", Dialect::Postgres), None);
        assert_eq!(up("/* from ", Dialect::Postgres), None);
        assert_eq!(up("# from ", Dialect::MariaDb), None);
        assert_eq!(up("SELECT \"from ", Dialect::Postgres), None);
        assert_eq!(up("SELECT `from ", Dialect::MariaDb), None);
        assert_eq!(up("SELECT $$ from ", Dialect::Postgres), None);
        // A closed string before the keyword does not count.
        assert_eq!(
            up("SELECT 'a' from ", Dialect::Postgres),
            Some(("from", "FROM".into()))
        );
    }
}
