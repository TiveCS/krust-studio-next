//! A block of cells on the clipboard: tab-separated text that a spreadsheet
//! reads, with a note beside it that tells `NULL` from empty text when krust
//! pastes it back. Pure, apart from the clipboard item itself.

use gpui_kit::ClipboardItem;
use krust_core::model::{Value, bytes_of_hex};
use serde_json::{Value as Json, json};

/// One cell as it is copied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Copied {
    pub text: String,
    pub value: CopiedValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopiedValue {
    Text,
    Null,
    /// A whole binary value. The text is its hex form.
    Bytes,
    /// A column of a new row left to its default. A paste leaves its target
    /// alone.
    Default,
    /// The start of a binary value: the grid does not hold the rest. A paste
    /// leaves its target alone too.
    Cut,
}

/// Where the cells on the clipboard come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// A block of cells in krust.
    Cells,
    /// Whole rows of a table in krust.
    Rows,
    /// Whole rows that a cut marked for delete.
    CutRows,
    /// Another app. An empty cell may stand for a value that is not there.
    Foreign,
}

/// What a paste writes: rows of cells, all as wide as the widest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clip {
    /// `None` leaves the target cell as it is.
    pub rows: Vec<Vec<Option<Value>>>,
    /// The cells, by row and column, that hold only the start of a binary
    /// value. They have no value in `rows`.
    pub cut: Vec<(usize, usize)>,
    pub origin: Origin,
}

impl Clip {
    pub fn columns(&self) -> usize {
        self.rows.first().map_or(0, Vec::len)
    }
}

/// The clipboard item for `rows`, under `names` when the column names go
/// along. One cell copies as its bare text, so it pastes as it is anywhere.
pub fn copy(names: Option<&[String]>, rows: &[Vec<Copied>], origin: Origin) -> ClipboardItem {
    let bare = names.is_none() && rows.len() == 1 && rows[0].len() == 1;
    let text = if bare {
        rows[0][0].text.clone()
    } else {
        let names = names.map(|names| names.iter().map(String::as_str).collect::<Vec<_>>());
        let cells = rows
            .iter()
            .map(|row| row.iter().map(|cell| cell.text.as_str()).collect());
        write(&names.into_iter().chain(cells).collect::<Vec<_>>())
    };
    let marks: Vec<String> = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| match cell.value {
                    CopiedValue::Text => 't',
                    CopiedValue::Null => 'n',
                    CopiedValue::Bytes => 'b',
                    CopiedValue::Default => '-',
                    CopiedValue::Cut => 'c',
                })
                .collect()
        })
        .collect();
    let from = match origin {
        Origin::Cells | Origin::Foreign => "cells",
        Origin::Rows => "rows",
        Origin::CutRows => "cut rows",
    };
    let note = json!({
        "krust": { "bare": bare, "names": names.is_some(), "from": from, "cells": marks }
    });
    ClipboardItem::new_string_with_metadata(text, note.to_string())
}

/// Why the clipboard cannot be pasted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unpasted {
    NoText,
    /// It holds more rows than the limit.
    TooMany,
}

/// The cells on the clipboard, up to `most` rows. It reads no further than
/// that, so a huge clipboard costs no more than a small one.
pub fn paste(item: &ClipboardItem, most: usize) -> Result<Clip, Unpasted> {
    let text = item.text().unwrap_or_default();
    let own = item.metadata().and_then(|note| own(&text, note, most));
    let clip = match own {
        Some(clip) => clip?,
        None if text.is_empty() => return Err(Unpasted::NoText),
        None => foreign(parse(&text, most + 1)),
    };
    match clip.rows.len() {
        0 => Err(Unpasted::NoText),
        rows if rows > most => Err(Unpasted::TooMany),
        _ => Ok(clip),
    }
}

fn foreign(lines: Vec<Vec<String>>) -> Clip {
    let mut rows: Vec<Vec<Option<Value>>> = lines
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|cell| Some(Value::Text(cell)))
                .collect()
        })
        .collect();
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    for row in &mut rows {
        row.resize(columns, None);
    }
    Clip {
        rows,
        cut: Vec::new(),
        origin: Origin::Foreign,
    }
}

/// The cells that krust copied, or `None` when `note` is not krust's or does
/// not fit `text`.
fn own(text: &str, note: &str, most: usize) -> Option<Result<Clip, Unpasted>> {
    let note: Json = serde_json::from_str(note).ok()?;
    let note = note.get("krust")?;
    let marks: Vec<&str> = note
        .get("cells")?
        .as_array()?
        .iter()
        .map(Json::as_str)
        .collect::<Option<_>>()?;
    let origin = match note.get("from")?.as_str()? {
        "rows" => Origin::Rows,
        "cut rows" => Origin::CutRows,
        _ => Origin::Cells,
    };
    if marks.len() > most {
        return Some(Err(Unpasted::TooMany));
    }
    let names = usize::from(note.get("names")?.as_bool()?);
    let mut cells = match note.get("bare")?.as_bool()? {
        true => vec![vec![text.to_owned()]],
        false => parse(text, names + most + 1),
    };
    cells.drain(..names.min(cells.len()));
    if cells.len() != marks.len() {
        return None;
    }
    let cut = marks.iter().enumerate().flat_map(|(row, marks)| {
        let marks = marks.chars().enumerate();
        marks
            .filter(|(_, mark)| *mark == 'c')
            .map(move |(column, _)| (row, column))
    });
    let cut = cut.collect();
    let rows = cells
        .into_iter()
        .zip(marks)
        .map(|(row, marks)| {
            if row.len() != marks.len() {
                return None;
            }
            row.into_iter()
                .zip(marks.chars())
                .map(|(text, mark)| match mark {
                    't' => Some(Some(Value::Text(text))),
                    'n' => Some(Some(Value::Null)),
                    'b' => {
                        let bytes = text.strip_prefix(r"\x").and_then(bytes_of_hex)?;
                        Some(Some(Value::Bytes(bytes)))
                    }
                    '-' | 'c' => Some(None),
                    _ => None,
                })
                .collect()
        })
        .collect::<Option<_>>()?;
    Some(Ok(Clip { rows, cut, origin }))
}

/// Tab-separated text, quoted as Excel and Google Sheets do: a cell with a
/// tab or a line break goes in double quotes, and a quote inside doubles. A
/// cell that starts with a quote goes in quotes too, or it would read back
/// as a quoted one.
fn write(rows: &[Vec<&str>]) -> String {
    let mut text = String::new();
    for (index, row) in rows.iter().enumerate() {
        if index > 0 {
            text.push('\n');
        }
        for (index, cell) in row.iter().enumerate() {
            if index > 0 {
                text.push('\t');
            }
            if cell.starts_with('"') || cell.contains(['\t', '\n', '\r']) {
                text.push('"');
                text.push_str(&cell.replace('"', "\"\""));
                text.push('"');
            } else {
                text.push_str(cell);
            }
        }
    }
    // A line break at the end closes the last row, so an empty last row
    // needs one of its own.
    if rows.last().is_some_and(|row| row[..] == [""]) {
        text.push('\n');
    }
    text
}

/// The rows of tab-separated text. Takes `\n`, `\r\n` and `\r` as a line
/// break, and one break at the end closes the last row. A quote only counts
/// at the start of a cell, and only when its closing quote ends the cell:
/// `"a" b` is plain text.
/// `most` is the most rows it reads.
fn parse(text: &str, most: usize) -> Vec<Vec<String>> {
    let mut rows = vec![Vec::new()];
    let mut rest = text;
    loop {
        let (cell, after) = match quoted(rest) {
            Some(cell) => cell,
            None => {
                let end = rest.find(['\t', '\n', '\r']).unwrap_or(rest.len());
                (rest[..end].to_owned(), &rest[end..])
            }
        };
        rows.last_mut().expect("there is a row").push(cell);
        if let Some(next) = after.strip_prefix('\t') {
            rest = next;
            continue;
        }
        let next = after
            .strip_prefix("\r\n")
            .or_else(|| after.strip_prefix(['\n', '\r']));
        match next {
            Some("") | None => return rows,
            Some(_) if rows.len() == most => return rows,
            Some(next) => {
                rows.push(Vec::new());
                rest = next;
            }
        }
    }
}

/// A quoted cell at the start of `text` and the text after it.
fn quoted(text: &str) -> Option<(String, &str)> {
    let mut rest = text.strip_prefix('"')?;
    let mut cell = String::new();
    loop {
        let quote = rest.find('"')?;
        cell.push_str(&rest[..quote]);
        rest = &rest[quote + 1..];
        match rest.chars().next() {
            Some('"') => {
                cell.push('"');
                rest = &rest[1..];
            }
            None | Some('\t' | '\n' | '\r') => return Some((cell, rest)),
            Some(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::ClipboardItem;
    use krust_core::model::Value;

    use super::{Clip, Copied, CopiedValue, Origin, Unpasted, write};

    fn copy(names: Option<&[String]>, rows: &[Vec<Copied>]) -> ClipboardItem {
        super::copy(names, rows, Origin::Cells)
    }

    fn paste(item: &ClipboardItem) -> Result<Clip, Unpasted> {
        super::paste(item, 100)
    }

    fn parse(text: &str) -> Vec<Vec<String>> {
        super::parse(text, usize::MAX)
    }

    fn text(text: &str) -> Copied {
        Copied {
            text: text.into(),
            value: CopiedValue::Text,
        }
    }

    fn null() -> Copied {
        Copied {
            text: String::new(),
            value: CopiedValue::Null,
        }
    }

    fn value(text: &str) -> Option<Value> {
        Some(Value::Text(text.into()))
    }

    #[test]
    fn a_block_from_a_spreadsheet_reads_as_its_cells() {
        // What Excel puts on the clipboard: CRLF, and one at the end.
        assert_eq!(
            parse("Ayu\tayu@lestari.studio\r\nKevin\tkevin.w@mail.id\r\n"),
            [["Ayu", "ayu@lestari.studio"], ["Kevin", "kevin.w@mail.id"]]
        );
        assert_eq!(
            parse("\"two\nlines\"\t\"say \"\"hi\"\"\n\"\t5\" tall"),
            [["two\nlines", "say \"hi\"\n", "5\" tall"]]
        );
        // Empty cells stay, and rows may differ in length.
        assert_eq!(parse("\ta\n\nb"), [vec!["", "a"], vec![""], vec!["b"]]);
        assert_eq!(parse("a\rb"), [["a"], ["b"]]);
    }

    #[test]
    fn a_quote_that_does_not_wrap_the_cell_is_text() {
        for cell in ["\"a\" b", "\"open", "a\"b", "\"\"\""] {
            assert_eq!(parse(&format!("{cell}\tnext"))[0], [cell, "next"], "{cell}");
        }
        assert_eq!(parse("\"\""), [[""]]);
    }

    #[test]
    fn what_is_written_reads_back_the_same() {
        // Every block of up to 2 × 2 cells over the characters that matter.
        let mut cells = vec![String::new()];
        for length in 1..=3_u32 {
            for code in 0..5_u32.pow(length) {
                let digit = |at| (code / 5_u32.pow(at) % 5) as usize;
                cells.push(
                    (0..length)
                        .map(|at| b"a\"\t\n\r"[digit(at)] as char)
                        .collect(),
                );
            }
        }
        for a in &cells {
            for b in cells.iter().step_by(3) {
                for rows in [
                    vec![vec![a.as_str()]],
                    vec![vec![a, b]],
                    vec![vec![a], vec![b]],
                    vec![vec!["x", a], vec![b, ""]],
                ] {
                    assert_eq!(parse(&write(&rows)), rows, "{rows:?}");
                }
            }
        }
    }

    #[test]
    fn null_comes_back_as_null_and_empty_text_as_empty_text() {
        let rows = vec![vec![text("a\tb"), null()], vec![text(""), text("NULL")]];
        let item = copy(None, &rows);
        assert_eq!(item.text().as_deref(), Some("\"a\tb\"\t\n\tNULL"));
        let clip = paste(&item).unwrap();
        assert_eq!(
            clip.rows,
            [
                vec![value("a\tb"), Some(Value::Null)],
                vec![value(""), value("NULL")]
            ]
        );
        assert_eq!(clip.origin, Origin::Cells);

        // One NULL cell: the clipboard text is empty, the note is not.
        let clip = paste(&copy(None, &[vec![null()]])).unwrap();
        assert_eq!(clip.rows, [[Some(Value::Null)]]);
    }

    #[test]
    fn one_cell_copies_as_its_bare_text() {
        let json = "\"a\"\n{}\n";
        let item = copy(None, &[vec![text(json)]]);
        assert_eq!(item.text().as_deref(), Some(json));
        assert_eq!(paste(&item).unwrap().rows, [[value(json)]]);
    }

    #[test]
    fn column_names_go_to_other_apps_and_not_into_the_table() {
        let names = ["id".to_string(), "note".to_string()];
        let item = copy(Some(&names), &[vec![text("1"), null()]]);
        assert_eq!(item.text().as_deref(), Some("id\tnote\n1\t"));
        assert_eq!(
            paste(&item).unwrap().rows,
            [[value("1"), Some(Value::Null)]]
        );
    }

    #[test]
    fn bytes_come_back_as_bytes_and_their_hex_as_text() {
        let bytes = Copied {
            text: r"\xdead".into(),
            value: CopiedValue::Bytes,
        };
        let item = copy(None, &[vec![bytes, text(r"\xdead")]]);
        assert_eq!(item.text().as_deref(), Some("\\xdead\t\\xdead"));
        assert_eq!(
            paste(&item).unwrap().rows,
            [[Some(Value::Bytes(vec![0xde, 0xad])), value(r"\xdead")]]
        );
    }

    #[test]
    fn a_cell_without_a_value_leaves_its_target_alone() {
        let cut = Copied {
            text: r"\xde…".into(),
            value: CopiedValue::Cut,
        };
        let clip = paste(&copy(None, &[vec![cut, text("a")]])).unwrap();
        assert_eq!(clip.rows, [[None, value("a")]]);
        assert_eq!(clip.cut, [(0, 0)]);
    }

    #[test]
    fn a_paste_reads_no_more_rows_than_its_limit() {
        let lines = |count: usize| ["a"].repeat(count).join("\n");
        let foreign = |count| ClipboardItem::new_string(lines(count));
        assert_eq!(paste(&foreign(100)).unwrap().rows.len(), 100);
        assert_eq!(paste(&foreign(101)), Err(Unpasted::TooMany));
        assert_eq!(super::parse(&lines(1_000), 101).len(), 101);

        let names = ["n".to_string()];
        let own = |count| copy(Some(&names), &vec![vec![text("a")]; count]);
        assert_eq!(paste(&own(100)).unwrap().rows.len(), 100);
        assert_eq!(paste(&own(101)), Err(Unpasted::TooMany));
        // One cell of many lines is one row.
        assert_eq!(
            paste(&copy(None, &[vec![text(&lines(500))]]))
                .unwrap()
                .rows
                .len(),
            1
        );
        // Column names over no rows are nothing to paste.
        assert_eq!(paste(&own(0)), Err(Unpasted::NoText));
    }

    #[test]
    fn text_from_another_app_is_read_without_the_note() {
        let clip = paste(&ClipboardItem::new_string("a\n\tb\n".into())).unwrap();
        assert_eq!(clip.origin, Origin::Foreign);
        assert_eq!(clip.columns(), 2);
        // A short row leaves the cells it does not reach alone.
        assert_eq!(clip.rows, [[value("a"), None], [value(""), value("b")]]);
        // A note that does not fit the text is not used.
        let item = ClipboardItem::new_string_with_metadata(
            "a\tb".into(),
            r#"{"krust":{"bare":false,"names":false,"from":"cells","cells":["n"]}}"#.into(),
        );
        assert_eq!(paste(&item).unwrap().origin, Origin::Foreign);
        let nothing = paste(&ClipboardItem::new_string(String::new()));
        assert_eq!(nothing, Err(Unpasted::NoText));
    }
}
