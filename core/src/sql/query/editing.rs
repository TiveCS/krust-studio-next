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

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Returns the byte range of the identifier word at or immediately before `offset`.
pub fn word_range_at(text: &str, offset: usize) -> Option<Range<usize>> {
    let offset = floor_char_boundary(text, offset.min(text.len()));
    let pivot = if text[offset..].chars().next().is_some_and(is_word_char) {
        offset
    } else if text[..offset].chars().next_back().is_some_and(is_word_char) {
        let ch = text[..offset].chars().next_back()?;
        offset - ch.len_utf8()
    } else {
        return None;
    };
    let start = text[..pivot]
        .char_indices()
        .rev()
        .take_while(|(_, ch)| is_word_char(*ch))
        .last()
        .map_or(pivot, |(i, _)| i);
    let end = text[pivot..]
        .char_indices()
        .take_while(|(_, ch)| is_word_char(*ch))
        .last()
        .map_or(pivot, |(i, ch)| pivot + i + ch.len_utf8());
    (start < end).then_some(start..end)
}

/// Returns all non-overlapping occurrences of `needle` in `text`.
/// When `whole_word` is true, matches must sit on word boundaries.
pub fn find_all_occurrences(text: &str, needle: &str, whole_word: bool) -> Vec<Range<usize>> {
    if needle.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = text[from..].find(needle) {
        let start = from + rel;
        let end = start + needle.len();
        let boundary_ok = !whole_word
            || (!text[..start].chars().next_back().is_some_and(is_word_char)
                && !text[end..].chars().next().is_some_and(is_word_char));
        if boundary_ok {
            out.push(start..end);
            from = end;
        } else {
            let step = text[start..].chars().next().map_or(1, char::len_utf8);
            from = start + step;
        }
    }
    out
}

/// Finds the next occurrence of `needle` starting at or after `after` (wrapping
/// to the beginning of `text`) that is not already in `existing`.
pub fn next_occurrence(
    text: &str,
    needle: &str,
    whole_word: bool,
    existing: &[Range<usize>],
    after: usize,
) -> Option<Range<usize>> {
    let all = find_all_occurrences(text, needle, whole_word);
    if all.is_empty() {
        return None;
    }
    let not_selected = |candidate: &Range<usize>| {
        !existing
            .iter()
            .any(|sel| sel.start < candidate.end && candidate.start < sel.end)
    };
    all.iter()
        .find(|r| r.start >= after && not_selected(r))
        .or_else(|| all.iter().find(|r| r.start < after && not_selected(r)))
        .cloned()
}

/// Computes the byte range of the full lines touched by `selection`.
/// Returns `(block_start, block_end)` where `block_end` is the end of the last
/// touched line before its `\n` (or `text.len()`).
fn touched_lines_bounds(text: &str, selection: Range<usize>) -> (usize, usize) {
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
    (first_line, block_end)
}

/// Selects the current line (including trailing `\n` when present), or extends
/// an existing line selection to include the next line (`Ctrl+L`).
pub fn select_line(text: &str, selection: Range<usize>) -> Range<usize> {
    let start = floor_char_boundary(text, selection.start.min(text.len()));
    let end = floor_char_boundary(text, selection.end.min(text.len())).max(start);
    let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let next_end = if end < text.len() {
        text[end..].find('\n').map_or(text.len(), |i| end + i + 1)
    } else {
        text.len()
    };
    line_start..next_end
}

/// Deletes every line touched by `selection` (`Ctrl+Shift+K`).
pub fn delete_lines(text: &str, selection: Range<usize>) -> TextEdit {
    let (first_line, block_end) = touched_lines_bounds(text, selection);
    let (range, cursor) = if block_end < text.len() {
        // Consume the trailing `\n` after the deleted block.
        (first_line..block_end + 1, first_line)
    } else if first_line > 0 {
        // Deleting through EOF: also remove the preceding `\n`.
        let new_cursor = text[..first_line - 1].rfind('\n').map_or(0, |i| i + 1);
        (first_line - 1..block_end, new_cursor)
    } else {
        (0..text.len(), 0)
    };
    TextEdit {
        range,
        replacement: String::new(),
        selection: cursor..cursor,
    }
}

/// Moves the lines touched by `selection` up or down by one line (`Alt+Up` / `Alt+Down`).
/// Returns `None` when the block is already at the top or bottom edge.
pub fn move_lines(text: &str, selection: Range<usize>, up: bool) -> Option<TextEdit> {
    let start = floor_char_boundary(text, selection.start.min(text.len()));
    let end = floor_char_boundary(text, selection.end.min(text.len())).max(start);
    let (first_line, block_end) = touched_lines_bounds(text, start..end);
    let block = &text[first_line..block_end];
    if up {
        if first_line == 0 {
            return None;
        }
        let prev_end = first_line - 1;
        let prev_start = text[..prev_end].rfind('\n').map_or(0, |i| i + 1);
        let prev_line = &text[prev_start..prev_end];
        let delta = prev_line.len() + 1;
        let replacement = format!("{block}\n{prev_line}");
        Some(TextEdit {
            range: prev_start..block_end,
            replacement,
            selection: (start - delta)..(end - delta),
        })
    } else {
        if block_end >= text.len() {
            return None;
        }
        let next_start = block_end + 1;
        let next_end = text[next_start..]
            .find('\n')
            .map_or(text.len(), |i| next_start + i);
        let next_line = &text[next_start..next_end];
        let delta = next_line.len() + 1;
        let replacement = format!("{next_line}\n{block}");
        Some(TextEdit {
            range: first_line..next_end,
            replacement,
            selection: (start + delta)..(end + delta),
        })
    }
}

/// Duplicates the lines touched by `selection` above (`up = true`) or below
/// (`up = false`) (`Shift+Alt+Up` / `Shift+Alt+Down`).
pub fn copy_lines(text: &str, selection: Range<usize>, up: bool) -> TextEdit {
    let start = floor_char_boundary(text, selection.start.min(text.len()));
    let end = floor_char_boundary(text, selection.end.min(text.len())).max(start);
    let (first_line, block_end) = touched_lines_bounds(text, start..end);
    let block = &text[first_line..block_end];
    let replacement = format!("{block}\n{block}");
    let new_sel = if up {
        start..end
    } else {
        let delta = block.len() + 1;
        (start + delta)..(end + delta)
    };
    TextEdit {
        range: first_line..block_end,
        replacement,
        selection: new_sel,
    }
}

/// Returns the text of the line containing `cursor` with a trailing `\n`
/// for VS Code-style empty-selection copy/cut (`Ctrl+C` / `Ctrl+X`).
pub fn line_text_at(text: &str, cursor: usize) -> String {
    let (first_line, block_end) = touched_lines_bounds(text, cursor..cursor);
    format!("{}\n", &text[first_line..block_end])
}

/// Parses a `line` or `line:column` input (1-based) for Go to line (`Ctrl+G`),
/// clamped to `1..=max_line`, returning 0-based `(line, column)`.
pub fn parse_goto_line(input: &str, max_line: usize) -> Option<(u32, u32)> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = trimmed.splitn(2, ':');
    let line: usize = parts.next()?.trim().parse().ok()?;
    if line == 0 {
        return None;
    }
    let col: usize = match parts.next() {
        Some(raw) if !raw.trim().is_empty() => raw.trim().parse().ok()?,
        _ => 1,
    };
    let clamped_line = line.clamp(1, max_line.max(1));
    Some(((clamped_line - 1) as u32, col.saturating_sub(1) as u32))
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

    #[test]
    fn word_and_occurrence_matching_handles_whole_word_and_wrap() {
        let sql = "select id, user_id from t where id = 1 and id > 0";
        assert_eq!(word_range_at(sql, 7), Some(7..9));
        assert_eq!(word_range_at(sql, 9), Some(7..9));
        assert_eq!(word_range_at(sql, 6), Some(0..6));
        assert_eq!(word_range_at(sql, 10), None);

        // Whole-word skips `user_id`.
        let all = find_all_occurrences(sql, "id", true);
        assert_eq!(all, vec![7..9, 32..34, 43..45]);
        assert_eq!(find_all_occurrences(sql, "id", false).len(), 4);

        // Next occurrence advances and wraps around.
        let next1 = next_occurrence(sql, "id", true, std::slice::from_ref(&(32..34)), 34);
        assert_eq!(next1, Some(43..45));
        let wrapped = next_occurrence(sql, "id", true, &[32..34, 43..45], 45);
        assert_eq!(wrapped, Some(7..9));
        let exhausted = next_occurrence(sql, "id", true, &[7..9, 32..34, 43..45], 9);
        assert_eq!(exhausted, None);
    }

    #[test]
    fn select_delete_move_and_copy_lines_preserve_selections() {
        let sql = "one\ntwo\nthree";
        // Ctrl+L selects first line including newline, then extends to second line.
        let s1 = select_line(sql, 1..1);
        assert_eq!(&sql[s1.clone()], "one\n");
        let s2 = select_line(sql, s1);
        assert_eq!(&sql[s2.clone()], "one\ntwo\n");
        let s3 = select_line(sql, s2);
        assert_eq!(&sql[s3], "one\ntwo\nthree");

        // Ctrl+Shift+K deletes middle line and last line cleanly.
        let del_mid = delete_lines(sql, 5..5);
        assert_eq!(apply(sql, &del_mid), "one\nthree");
        assert_eq!(del_mid.selection, 4..4);
        let del_last = delete_lines(sql, 10..10);
        assert_eq!(apply(sql, &del_last), "one\ntwo");
        assert_eq!(del_last.selection, 4..4);

        // Alt+Up / Alt+Down move lines and stay None at edges.
        assert!(move_lines(sql, 1..1, true).is_none());
        assert!(move_lines(sql, 10..10, false).is_none());
        let moved_up = move_lines(sql, 5..6, true).unwrap();
        assert_eq!(apply(sql, &moved_up), "two\none\nthree");
        assert_eq!(moved_up.selection, 1..2);
        let moved_down = move_lines(sql, 5..6, false).unwrap();
        assert_eq!(apply(sql, &moved_down), "one\nthree\ntwo");
        assert_eq!(moved_down.selection, 11..12);

        // Shift+Alt+Up / Down duplicate lines.
        let copied_down = copy_lines(sql, 5..6, false);
        assert_eq!(apply(sql, &copied_down), "one\ntwo\ntwo\nthree");
        assert_eq!(copied_down.selection, 9..10);
        let copied_up = copy_lines(sql, 5..6, true);
        assert_eq!(apply(sql, &copied_up), "one\ntwo\ntwo\nthree");
        assert_eq!(copied_up.selection, 5..6);

        // Empty-selection line copy + goto line parsing.
        assert_eq!(line_text_at(sql, 5), "two\n");
        assert_eq!(parse_goto_line("2", 5), Some((1, 0)));
        assert_eq!(parse_goto_line("3:4", 5), Some((2, 3)));
        assert_eq!(parse_goto_line("99", 5), Some((4, 0)));
        assert_eq!(parse_goto_line("0", 5), None);
        assert_eq!(parse_goto_line("abc", 5), None);
    }
}
