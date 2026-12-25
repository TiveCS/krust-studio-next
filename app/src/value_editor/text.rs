//! The text behind the value editor: how a stored value is shown, what
//! counts as a change to it, and the exact text a save writes.

use std::time::{Duration, Instant};

use krust_core::json::{self, JsonError, Kind, Style};
use similar::{Algorithm, DiffOp, capture_diff_slices_deadline};

/// A value longer than this does not fit a single-line input: it is about
/// three times what a text column shows at its default width.
pub const LONG_TEXT_CHARS: usize = 120;

/// How long counting the changed lines may take. Past it the count is rough.
const DIFF_TIME: Duration = Duration::from_millis(10);

/// Whether `text` is for the value editor, not for a single-line input: it is
/// long, spans lines, or is a JSON object or array.
pub fn needs_value_editor(text: &str) -> bool {
    text.contains(['\n', '\r'])
        || text.chars().nth(LONG_TEXT_CHARS).is_some()
        || matches!(json::check(text), Ok(Kind::Document(_)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LineEnds {
    /// `\n`, or no line end at all.
    Lf,
    /// Every line ends with `\r\n`.
    Crlf,
    Mixed,
}

impl LineEnds {
    pub(super) fn of(text: &str) -> Self {
        let returns = text.matches('\r').count();
        let pairs = text.matches("\r\n").count();
        match returns {
            0 => Self::Lf,
            _ if returns == pairs && pairs == text.matches('\n').count() => Self::Crlf,
            _ => Self::Mixed,
        }
    }
}

/// A stored value, and how the editor shows it.
pub(super) struct Stored {
    raw: String,
    /// The value with `\n` line ends when all of them were `\r\n`. Mixed line
    /// ends stay as they are, `\r` included.
    text: String,
    crlf: bool,
    /// The store or the text says this is JSON, so text that does not parse
    /// is an error.
    json: bool,
    valid_json: bool,
    /// The style of a document on one line. Its layout in the editor is only
    /// for reading: a save writes it on one line again.
    one_line: Option<Style>,
    /// The value in the layout the editor last gave it, to count changed
    /// lines against.
    shown: String,
    /// What a save without an edit would write. It is not `raw` when the
    /// spacing of a one-line document is uneven.
    unedited: String,
}

/// What the editor holds, compared with the stored value.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Reading {
    /// `None` when the text is not JSON and need not be.
    pub(super) json: Option<Result<Kind, JsonError>>,
    pub(super) changed_lines: usize,
    pub(super) lines: usize,
    /// The size and the line ends of what a save would write.
    pub(super) bytes: usize,
    pub(super) line_ends: LineEnds,
    /// The text is a document in the layout that Format gives it.
    pub(super) formatted: bool,
    /// "Save formatted" would write something else than the stored value.
    pub(super) can_save_formatted: bool,
}

impl Reading {
    pub(super) fn is_document(&self) -> bool {
        matches!(self.json, Some(Ok(Kind::Document(_))))
    }

    pub(super) fn is_minified(&self) -> bool {
        self.json == Some(Ok(Kind::Document(Style::Compact)))
    }

    pub(super) fn error(&self) -> Option<&JsonError> {
        self.json.as_ref()?.as_ref().err()
    }
}

impl Stored {
    /// `json` says that the store holds JSON here, whatever the text.
    pub(super) fn new(value: impl Into<String>, json: bool) -> Self {
        let value = value.into();
        let crlf = LineEnds::of(&value) == LineEnds::Crlf;
        let text = if crlf {
            value.replace("\r\n", "\n")
        } else {
            value.clone()
        };
        let kind = json::check(&text);
        let document = matches!(kind, Ok(Kind::Document(_)));
        let one_line = match kind {
            Ok(Kind::Document(style @ (Style::Compact | Style::Spaced))) => Some(style),
            _ => None,
        };
        let shown = one_line
            .and_then(|_| json::format(&text).ok())
            .unwrap_or_else(|| text.clone());
        let json = json || document || json::looks_like_document(&text);
        let mut stored = Self {
            raw: value,
            text,
            crlf,
            json,
            valid_json: json && kind.is_ok(),
            one_line,
            shown,
            unedited: String::new(),
        };
        stored.unedited = stored.to_store(&stored.shown);
        stored
    }

    /// The value as stored.
    pub(super) fn raw(&self) -> &str {
        &self.raw
    }

    /// The text to open the editor with.
    pub(super) fn shown(&self) -> &str {
        &self.shown
    }

    pub(super) fn is_json(&self) -> bool {
        self.json
    }

    pub(super) fn was_valid_json(&self) -> bool {
        self.valid_json
    }

    /// Lays `text` out with `layout`, and the stored value with it when that
    /// is only for reading.
    pub(super) fn relayout(
        &mut self,
        text: &str,
        layout: fn(&str) -> Result<String, JsonError>,
    ) -> Option<String> {
        let text = layout(text).ok()?;
        if self.one_line.is_some()
            && let Ok(shown) = layout(&self.text)
        {
            self.shown = shown;
        }
        Some(text)
    }

    pub(super) fn read(&self, text: &str) -> Reading {
        let kind = json::check(text);
        let document = matches!(kind, Ok(Kind::Document(_)));
        let blank = text.trim().is_empty();
        let saved = self.to_store(text);
        let formatted = document.then(|| json::format(text).ok()).flatten();
        Reading {
            json: (document || self.json && !blank).then_some(kind),
            changed_lines: self.changed_lines(text, &saved),
            lines: text.matches('\n').count() + 1,
            bytes: saved.len(),
            line_ends: LineEnds::of(&saved),
            formatted: formatted.as_deref() == Some(text),
            can_save_formatted: formatted.is_some_and(|formatted| formatted != self.text),
        }
    }

    /// What a save writes for `text`: a one-line document goes back on one
    /// line, spaced as it was, and the line ends go back to the stored ones.
    pub(super) fn to_store(&self, text: &str) -> String {
        let restyled = self.one_line.and_then(|style| {
            let written = json::write(text, style).ok()?;
            // `echo … | redis-cli -x` stores the line end after the document.
            let document = self.text.trim_matches(json::SPACE);
            let start = self.text.len() - self.text.trim_start_matches(json::SPACE).len();
            let (before, after) = (&self.text[..start], &self.text[start + document.len()..]);
            Some([before, &written, after].concat())
        });
        self.with_line_ends(restyled.unwrap_or_else(|| text.to_owned()))
    }

    pub(super) fn to_store_formatted(&self, text: &str) -> Result<String, JsonError> {
        json::format(text).map(|text| self.with_line_ends(text))
    }

    fn with_line_ends(&self, text: String) -> String {
        if self.crlf {
            text.replace("\r\n", "\n").replace('\n', "\r\n")
        } else {
            text
        }
    }

    /// How many lines differ from the value as opened. `saved` is what a save
    /// of `text` writes: another layout that writes the same is no change.
    fn changed_lines(&self, text: &str, saved: &str) -> usize {
        if text == self.shown || saved == self.unedited {
            return 0;
        }
        let old: Vec<&str> = self.shown.split('\n').collect();
        let new: Vec<&str> = text.split('\n').collect();
        let deadline = Instant::now() + DIFF_TIME;
        capture_diff_slices_deadline(Algorithm::Myers, &old, &new, Some(deadline))
            .iter()
            .map(|op| match op {
                DiffOp::Equal { .. } => 0,
                _ => op.old_range().len().max(op.new_range().len()),
            })
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_multi_line_and_json_text_need_the_value_editor() {
        for text in [
            "a\nb".to_owned(),
            "a\r\nb".to_owned(),
            "é".repeat(LONG_TEXT_CHARS + 1),
            r#"{"a":1}"#.to_owned(),
            "[]".to_owned(),
        ] {
            assert!(needs_value_editor(&text), "{text}");
        }
        for text in ["", "alpha", "42", "\"x\"", "[note] call back"] {
            assert!(!needs_value_editor(text), "{text}");
        }
        assert!(!needs_value_editor(&"é".repeat(LONG_TEXT_CHARS)));
    }

    #[test]
    fn a_one_line_document_opens_formatted_and_saves_on_one_line() {
        let stored = r#"{"$id":"1","Price":149000.00,"n":1e400}"#;
        let mut value = Stored::new(stored, false);
        let shown = value.shown().to_owned();
        assert_eq!(shown.lines().count(), 5);
        let reading = value.read(&shown);
        assert_eq!(reading.changed_lines, 0);
        assert_eq!((reading.lines, reading.bytes), (5, stored.len()));
        assert_eq!(value.to_store(&shown), stored);

        // Another layout for reading is not a change either, also after Undo
        // brings the first one back.
        let minified = value.relayout(&shown, json::minify).unwrap();
        assert_eq!(minified, stored);
        assert_eq!(value.read(&minified).changed_lines, 0);
        assert_eq!(value.read(&shown).changed_lines, 0);

        value.relayout(&minified, json::format).unwrap();
        let edited = shown.replace("149000.00", "1.10");
        assert_eq!(value.read(&edited).changed_lines, 1);
        assert_eq!(
            value.to_store(&edited),
            r#"{"$id":"1","Price":1.10,"n":1e400}"#
        );
        let edited = "{\"a\":2,\n\"b\":[]}";
        for (stored, saved) in [
            (r#"{"a": 1, "b": [1, 2]}"#, r#"{"a": 2, "b": []}"#),
            (" {\"a\":1}\r\n", " {\"a\":2,\"b\":[]}\r\n"),
        ] {
            let value = Stored::new(stored, false);
            assert_eq!(value.to_store(value.shown()), stored);
            assert_eq!(value.to_store(edited), saved);
        }
    }

    #[test]
    fn uneven_spacing_is_no_change_in_any_layout() {
        let mut value = Stored::new(r#"{"a" : 1,"b": 2}"#, false);
        let shown = value.shown().to_owned();
        let minified = value.relayout(&shown, json::minify).unwrap();
        for text in [shown, minified] {
            assert_eq!(value.read(&text).changed_lines, 0, "{text}");
        }
    }

    #[test]
    fn a_document_on_several_lines_keeps_its_own_layout() {
        let stored = "{\n\t\"a\" : 1\n}";
        let mut value = Stored::new(stored, false);
        assert_eq!(value.shown(), stored);
        assert!(value.read(stored).can_save_formatted);
        // Its layout is stored, so Format changes it.
        let formatted = value.relayout(stored, json::format).unwrap();
        assert_eq!(value.read(&formatted).changed_lines, 1);
        assert_eq!(value.to_store(&formatted), formatted);
    }

    #[test]
    fn broken_json_saves_as_typed() {
        let value = Stored::new(r#"{"a":1,"b":2}"#, false);
        let broken = value.shown().replace(',', "");
        let reading = value.read(&broken);
        assert_eq!(reading.changed_lines, 1);
        assert!(!reading.can_save_formatted);
        assert_eq!(reading.error().unwrap().line, 3);
        assert_eq!(value.to_store(&broken), broken);
    }

    #[test]
    fn plain_text_has_no_json_status_until_it_is_a_document() {
        let value = Stored::new("call back", false);
        assert_eq!(value.read("call [him] back").json, None);
        assert!(value.read("[1]").is_document());
        assert_eq!(Stored::new("42", false).read("42").json, None);

        let column = Stored::new("", true);
        assert_eq!(column.read("").json, None);
        assert_eq!(column.read("42").json, Some(Ok(Kind::Scalar)));
        assert!(column.read("abc").error().is_some());
        assert!(
            Stored::new(r#"{"a":1,}"#, false)
                .read("{\"a\":1,}")
                .error()
                .is_some()
        );
    }

    #[test]
    fn line_ends_go_back_as_they_were() {
        let stored = "one\r\ntwo\r\n";
        let value = Stored::new(stored, false);
        assert_eq!(value.shown(), "one\ntwo\n");
        assert_eq!(value.read(value.shown()).changed_lines, 0);
        assert_eq!(value.to_store("one\n2\n\n"), "one\r\n2\r\n\r\n");
        // Text pasted from Windows does not double them.
        assert_eq!(value.to_store("one\r\n2\n"), "one\r\n2\r\n");

        let mixed = "one\r\ntwo\nthree\r";
        let value = Stored::new(mixed, false);
        assert_eq!(value.shown(), mixed);
        assert_eq!(value.to_store(mixed), mixed);
        assert_eq!(value.read(mixed).line_ends, LineEnds::Mixed);

        let json = "{\r\n  \"a\": 1\r\n}";
        let value = Stored::new(json, false);
        assert_eq!(value.to_store("{\n  \"a\": 2\n}"), "{\r\n  \"a\": 2\r\n}");
        assert!(!value.read(value.shown()).can_save_formatted);
    }

    #[test]
    fn changed_lines_counts_edits_that_are_far_apart() {
        let lines: Vec<String> = (0..1000).map(|n| format!("line {n}")).collect();
        let value = Stored::new(lines.join("\n"), false);
        let mut edited = lines.clone();
        edited[3] = "x".into();
        edited.insert(900, "new".into());
        assert_eq!(value.read(&edited.join("\n")).changed_lines, 2);
    }
}
