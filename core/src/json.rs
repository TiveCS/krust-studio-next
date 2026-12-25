//! JSON as text: checks it and moves the whitespace between its tokens.
//!
//! Nothing here turns a token into a value. Numbers, strings, key order and
//! duplicate keys come out byte for byte as they went in, so a value that is
//! formatted for reading and written back in its [`Style`] is unchanged.

/// Levels past this one indent no further, so the size of formatted text
/// stays proportional to its input however deep the nesting goes.
const MAX_INDENT: usize = 64;

/// How much of a token an error message quotes.
const QUOTED_CHARS: usize = 32;

/// What valid JSON text holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// An object or an array, with the whitespace style it is written in.
    Document(Style),
    /// A lone string, number, boolean or `null`.
    Scalar,
}

/// The whitespace between the tokens of a document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// `{"a":1}`
    Compact,
    /// One line with spaces, as Python and Postgres write it: `{"a": 1}`.
    Spaced,
    MultiLine,
}

/// Where JSON text breaks, and why. `line` and `column` start at 1, and
/// `column` counts characters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

/// Checks that `text` is one JSON value.
pub fn check(text: &str) -> Result<Kind, JsonError> {
    let mut gap = Gap::None;
    let mut last_end = None;
    let mut document = false;
    scan(text, |token, range| {
        if let Some(end) = last_end.replace(range.end) {
            gap = gap.max(Gap::of(&text[end..range.start]));
        } else {
            document = matches!(token, Token::Open);
        }
    })?;
    Ok(if document {
        Kind::Document(match gap {
            Gap::None => Style::Compact,
            Gap::Space => Style::Spaced,
            Gap::Line => Style::MultiLine,
        })
    } else {
        Kind::Scalar
    })
}

/// `text` with one item per line, indented by 2 spaces.
pub fn format(text: &str) -> Result<String, JsonError> {
    write(text, Style::MultiLine)
}

/// `text` without whitespace between its tokens.
pub fn minify(text: &str) -> Result<String, JsonError> {
    write(text, Style::Compact)
}

/// `edited` written the way `stored` is: on one line with the same spacing
/// and the same whitespace around it. A `stored` document that spans lines
/// has a layout of its own, so `edited` comes back as it is.
pub fn restyle(stored: &str, edited: &str) -> Result<String, JsonError> {
    match check(stored)? {
        Kind::Document(style @ (Style::Compact | Style::Spaced)) => {
            let body = stored.trim_matches(SPACE);
            let start = stored.len() - stored.trim_start_matches(SPACE).len();
            let written = write(edited, style)?;
            Ok([&stored[..start], &written, &stored[start + body.len()..]].concat())
        }
        Kind::Document(Style::MultiLine) | Kind::Scalar => {
            check(edited)?;
            Ok(edited.to_owned())
        }
    }
}

/// Whether `text` begins like an object or an array of JSON, so a value that
/// does not parse is worth an error instead of being taken for prose.
pub fn looks_like_document(text: &str) -> bool {
    let text = text.trim_start_matches(SPACE);
    let inside = |rest: &str, starts: &[char]| rest.trim_start_matches(SPACE).starts_with(starts);
    match text.as_bytes().first() {
        Some(b'{') => inside(&text[1..], &['"', '}']),
        Some(b'[') => inside(&text[1..], &['"', '{', ']']),
        _ => false,
    }
}

/// JSON's own whitespace; `str::trim` would also take characters that JSON
/// does not allow between tokens.
const SPACE: [char; 4] = [' ', '\t', '\n', '\r'];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Gap {
    None,
    Space,
    Line,
}

impl Gap {
    fn of(space: &str) -> Self {
        if space.is_empty() {
            Self::None
        } else if space.contains(['\n', '\r']) {
            Self::Line
        } else {
            Self::Space
        }
    }
}

fn write(text: &str, style: Style) -> Result<String, JsonError> {
    fn new_line(out: &mut String, depth: usize) {
        out.push('\n');
        for _ in 0..depth.min(MAX_INDENT) {
            out.push_str("  ");
        }
    }
    let lines = style == Style::MultiLine;
    let mut out = String::with_capacity(text.len());
    let mut depth = 0;
    // The last token opened an object or an array.
    let mut fresh = false;
    scan(text, |token, range| {
        let raw = &text[range];
        if token == Token::Close {
            depth -= 1;
            if lines && !fresh {
                new_line(&mut out, depth);
            }
        } else if lines && fresh {
            new_line(&mut out, depth);
        }
        out.push_str(raw);
        fresh = token == Token::Open;
        match token {
            Token::Open => depth += 1,
            Token::Comma if lines => new_line(&mut out, depth),
            Token::Comma | Token::Colon if style != Style::Compact => out.push(' '),
            _ => {}
        }
    })?;
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    Open,
    Close,
    Comma,
    Colon,
    Scalar,
}

/// What may come next.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Expect {
    Value,
    /// The first item of an array, or its end.
    ItemOrEnd,
    /// The first key of an object, or its end.
    KeyOrEnd,
    Key,
    Colon,
    /// A comma or the end of the object or array; at the top, the end.
    CommaOrEnd,
}

/// Reads `text` token by token, checks the grammar, and hands each token and
/// its place to `emit`. The open objects and arrays are kept on the heap, so
/// nesting depth cannot overflow the stack.
fn scan(text: &str, mut emit: impl FnMut(Token, std::ops::Range<usize>)) -> Result<(), JsonError> {
    let bytes = text.as_bytes();
    // The closing bracket of each open object and array.
    let mut open: Vec<u8> = Vec::new();
    let mut expect = Expect::Value;
    let mut last_key = 0..0;
    let mut at = 0;
    loop {
        while bytes
            .get(at)
            .is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
        {
            at += 1;
        }
        let Some(&byte) = bytes.get(at) else {
            let message = match (expect, open.last()) {
                (Expect::CommaOrEnd, None) => return Ok(()),
                (Expect::Value, None) => "there is no value".to_owned(),
                (Expect::Value, Some(_)) => "a value is missing at the end".to_owned(),
                (Expect::Colon, _) => {
                    format!("a colon is missing after {}", quoted(&text[last_key]))
                }
                (_, close) => format!(
                    "{} is missing at the end",
                    close.map_or(' ', |close| char::from(*close))
                ),
            };
            return Err(error(text, at, message));
        };
        let fail = |message: String| Err(error(text, at, message));

        if matches!(byte, b'}' | b']') {
            let Some(&close) = open.last() else {
                return fail(match expect {
                    Expect::CommaOrEnd => format!("{} has no opening bracket", char::from(byte)),
                    _ => format!("a value is missing before {}", char::from(byte)),
                });
            };
            match expect {
                Expect::ItemOrEnd | Expect::KeyOrEnd | Expect::CommaOrEnd if byte == close => {}
                Expect::ItemOrEnd | Expect::KeyOrEnd | Expect::CommaOrEnd => {
                    return fail(format!(
                        "{} is missing before {}",
                        char::from(close),
                        char::from(byte)
                    ));
                }
                Expect::Key => return fail("a key is missing after the comma".into()),
                Expect::Colon => {
                    return fail(format!(
                        "a colon is missing after {}",
                        quoted(&text[last_key])
                    ));
                }
                Expect::Value => {
                    return fail(format!("a value is missing before {}", char::from(byte)));
                }
            }
            open.pop();
            emit(Token::Close, at..at + 1);
            expect = Expect::CommaOrEnd;
            at += 1;
            continue;
        }

        match expect {
            Expect::CommaOrEnd => {
                if open.is_empty() {
                    return fail(format!(
                        "{} comes after the end of the value",
                        quoted(word(text, at))
                    ));
                }
                if byte != b',' {
                    return fail(format!(
                        "a comma is missing before {}",
                        quoted(word(text, at))
                    ));
                }
                emit(Token::Comma, at..at + 1);
                expect = if open.last() == Some(&b'}') {
                    Expect::Key
                } else {
                    Expect::Value
                };
                at += 1;
            }
            Expect::Colon => {
                if byte != b':' {
                    return fail(format!(
                        "a colon is missing after {}",
                        quoted(&text[last_key])
                    ));
                }
                emit(Token::Colon, at..at + 1);
                expect = Expect::Value;
                at += 1;
            }
            Expect::Key | Expect::KeyOrEnd => {
                if byte != b'"' {
                    return fail("a key must be a string in double quotes".into());
                }
                let end = string_end(text, at)?;
                last_key = at..end;
                emit(Token::Scalar, at..end);
                expect = Expect::Colon;
                at = end;
            }
            Expect::Value | Expect::ItemOrEnd => match byte {
                b'{' | b'[' => {
                    emit(Token::Open, at..at + 1);
                    expect = if byte == b'{' {
                        open.push(b'}');
                        Expect::KeyOrEnd
                    } else {
                        open.push(b']');
                        Expect::ItemOrEnd
                    };
                    at += 1;
                }
                b',' | b':' => {
                    return fail(format!("a value is missing before {}", char::from(byte)));
                }
                _ => {
                    let end = match byte {
                        b'"' => string_end(text, at)?,
                        b'-' | b'0'..=b'9' => number_end(text, at)?,
                        _ => {
                            let word = word(text, at);
                            if !matches!(word, "true" | "false" | "null") {
                                return fail(format!("{} is not a JSON value", quoted(word)));
                            }
                            at + word.len()
                        }
                    };
                    emit(Token::Scalar, at..end);
                    expect = Expect::CommaOrEnd;
                    at = end;
                }
            },
        }
    }
}

/// The end of the string that starts at `start`.
fn string_end(text: &str, start: usize) -> Result<usize, JsonError> {
    let bytes = text.as_bytes();
    let mut at = start + 1;
    loop {
        match bytes.get(at) {
            Some(b'"') => return Ok(at + 1),
            Some(b'\\') => match bytes.get(at + 1) {
                Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => at += 2,
                Some(b'u') => {
                    let digits = bytes.get(at + 2..at + 6);
                    if !digits.is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit)) {
                        return Err(error(text, at, r"\u needs four hex digits".into()));
                    }
                    at += 6;
                }
                Some(_) => {
                    let escaped = text[at + 1..].chars().next().unwrap_or_default();
                    return Err(error(
                        text,
                        at,
                        format!(r"\{} is not a JSON escape", escaped.escape_debug()),
                    ));
                }
                None => return Err(error(text, start, "the closing quote is missing".into())),
            },
            // A string cannot span lines, so this one was not closed.
            None | Some(b'\n' | b'\r') => {
                return Err(error(text, start, "the closing quote is missing".into()));
            }
            Some(&byte) if byte < 0x20 => {
                return Err(error(
                    text,
                    at,
                    format!(r"a control character must be written as \u{byte:04x}"),
                ));
            }
            Some(_) => at += 1,
        }
    }
}

/// The end of the number that starts at `start`.
fn number_end(text: &str, start: usize) -> Result<usize, JsonError> {
    let bytes = text.as_bytes();
    let digits = |mut at: usize| {
        while bytes.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        at
    };
    let whole = start + usize::from(bytes[start] == b'-');
    let mut at = digits(whole);
    let missing =
        |at: usize, after: &str| Err(error(text, at, format!("a digit is missing after {after}")));
    if at == whole {
        return missing(at, "-");
    }
    if bytes[whole] == b'0' && at > whole + 1 {
        return Err(error(text, start, "a number cannot start with 0".into()));
    }
    if bytes.get(at) == Some(&b'.') {
        let fraction = at + 1;
        at = digits(fraction);
        if at == fraction {
            return missing(at, "the decimal point");
        }
    }
    if matches!(bytes.get(at), Some(b'e' | b'E')) {
        let exponent = at + 1 + usize::from(matches!(bytes.get(at + 1), Some(b'+' | b'-')));
        at = digits(exponent);
        if at == exponent {
            return missing(at, "the exponent");
        }
    }
    let whole_word = word(text, start);
    if start + whole_word.len() > at {
        return Err(error(
            text,
            start,
            format!("{} is not a number", quoted(whole_word)),
        ));
    }
    Ok(at)
}

/// What stands at `at`, to name it in a message: a string with its quotes, or
/// the text up to the next space or JSON punctuation.
fn word(text: &str, at: usize) -> &str {
    let rest = &text[at..];
    if rest.starts_with('"') {
        let end = string_end(text, at).unwrap_or(text.len());
        return &text[at..end];
    }
    if rest.starts_with(['{', '[', ',', ':']) {
        return &rest[..1];
    }
    let end = rest
        .char_indices()
        .skip(1)
        .find(|(_, ch)| SPACE.contains(ch) || matches!(ch, ',' | ':' | '{' | '}' | '[' | ']' | '"'))
        .map_or(rest.len(), |(end, _)| end);
    &rest[..end]
}

fn quoted(token: &str) -> String {
    match token.char_indices().nth(QUOTED_CHARS) {
        Some((end, _)) => format!("{}…", &token[..end]),
        None => token.to_owned(),
    }
}

fn error(text: &str, at: usize, message: String) -> JsonError {
    let before = &text[..at];
    let line_start = before.rfind('\n').map_or(0, |end| end + 1);
    JsonError {
        line: before.matches('\n').count() + 1,
        column: before[line_start..].chars().count() + 1,
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOTNET: &str =
        r#"{"$id":"1","$values":[{"$id":"2","Price":149000.00,"Tags":[],"Extra":{}}]}"#;

    fn failure(text: &str) -> (usize, usize, String) {
        let error = check(text).expect_err(text);
        (error.line, error.column, error.message)
    }

    #[test]
    fn format_puts_one_item_on_each_line() {
        assert_eq!(
            format(DOTNET).unwrap(),
            r#"{
  "$id": "1",
  "$values": [
    {
      "$id": "2",
      "Price": 149000.00,
      "Tags": [],
      "Extra": {}
    }
  ]
}"#
        );
    }

    #[test]
    fn only_whitespace_between_tokens_moves() {
        // Values that a parser would rewrite: a trailing zero, a number past
        // f64, an escape with another spelling, a duplicate key, spaces in a
        // string, and keys out of order.
        let stored = r#"{"z":1.10,"a":1e400,"e":"\u00e9 é","a":-0,"s":"a , b : { }","n":12345678901234567890,"t":"\/\ud83d\ude00"}"#;
        let formatted = format(stored).unwrap();
        assert_ne!(formatted, stored);
        for token in ["1.10", "1e400", r#""\u00e9 é""#, "-0", r#""a , b : { }""#] {
            assert!(formatted.contains(token), "{token} in {formatted}");
        }
        assert_eq!(formatted.matches(r#""a":"#).count(), 2);
        assert_eq!(minify(&formatted).unwrap(), stored);
        assert_eq!(format(&minify(&formatted).unwrap()).unwrap(), formatted);
    }

    #[test]
    fn check_finds_the_style() {
        let document = |style| Ok(Kind::Document(style));
        assert_eq!(check(DOTNET), document(Style::Compact));
        assert_eq!(check("{}"), document(Style::Compact));
        assert_eq!(check(r#"{"a, b":1}"#), document(Style::Compact));
        assert_eq!(check(r#"{"a": 1, "b": [1, 2]}"#), document(Style::Spaced));
        assert_eq!(check("{\n\"a\":1}"), document(Style::MultiLine));
        assert_eq!(check("{\"a\":\r\n1}"), document(Style::MultiLine));
        // Whitespace around the document is not part of its style.
        assert_eq!(check("\n{\"a\":1}\n"), document(Style::Compact));
        for scalar in ["42", r#""x""#, "null", "true", " -1.5e-3 "] {
            assert_eq!(check(scalar), Ok(Kind::Scalar), "{scalar}");
        }
    }

    #[test]
    fn restyle_writes_an_edit_as_the_stored_text_is_written() {
        let edited = "{\n  \"a\": 2,\n  \"b\": [\n    1,\n    2\n  ]\n}";
        assert_eq!(
            restyle(r#"{"a":1}"#, edited).unwrap(),
            r#"{"a":2,"b":[1,2]}"#
        );
        assert_eq!(
            restyle(r#"{"a": 1}"#, edited).unwrap(),
            r#"{"a": 2, "b": [1, 2]}"#
        );
        // `echo … | redis-cli -x` stores the line end too.
        assert_eq!(
            restyle(" {\"a\":1}\n", edited).unwrap(),
            " {\"a\":2,\"b\":[1,2]}\n"
        );
        assert_eq!(restyle("{\n\t\"a\": 1\n}", edited).unwrap(), edited);
        assert!(restyle(r#"{"a":1}"#, "{").is_err());
    }

    #[test]
    fn a_value_comes_back_unchanged_from_reading_it_formatted() {
        for stored in [
            DOTNET,
            r#"{"a": 1, "b": {"c": [1, 2, {}], "d": []}}"#,
            "[1,2,3]\n",
        ] {
            assert_eq!(restyle(stored, &format(stored).unwrap()).unwrap(), stored);
        }
    }

    #[test]
    fn an_error_names_the_place_and_the_reason() {
        let broken = "{\n  \"é\": { \"Qty\": 3  \"Price\": 1 }\n}";
        assert_eq!(
            failure(broken),
            (2, 20, r#"a comma is missing before "Price""#.into())
        );
        // Columns count characters, not bytes.
        assert_eq!(
            failure(r#"["éé" 1]"#),
            (1, 7, "a comma is missing before 1".into())
        );
        for (text, column, message) in [
            ("", 1, "there is no value"),
            ("{", 2, "} is missing at the end"),
            ("[1,2", 5, "] is missing at the end"),
            (r#"{"a":"#, 6, "a value is missing at the end"),
            (r#"{"a""#, 5, r#"a colon is missing after "a""#),
            (r#"{"a" 1}"#, 6, r#"a colon is missing after "a""#),
            (r#"{"a":}"#, 6, "a value is missing before }"),
            (r#"{"a":1,}"#, 8, "a key is missing after the comma"),
            ("[1,]", 4, "a value is missing before ]"),
            ("[,1]", 2, "a value is missing before ,"),
            ("[1}", 3, "] is missing before }"),
            ("{a:1}", 2, "a key must be a string in double quotes"),
            ("[{} {}]", 5, "a comma is missing before {"),
            ("{} x", 4, "x comes after the end of the value"),
            ("{}}", 3, "} has no opening bracket"),
            ("[True]", 2, "True is not a JSON value"),
            ("['a']", 2, "'a' is not a JSON value"),
            ("[NaN]", 2, "NaN is not a JSON value"),
            ("[01]", 2, "a number cannot start with 0"),
            ("[1.]", 4, "a digit is missing after the decimal point"),
            ("[1e+]", 5, "a digit is missing after the exponent"),
            ("[-]", 3, "a digit is missing after -"),
            ("[1x]", 2, "1x is not a number"),
            (r#"["a]"#, 2, "the closing quote is missing"),
            ("[\"a\n\"]", 2, "the closing quote is missing"),
            (r#"["\x"]"#, 3, r"\x is not a JSON escape"),
            (r#"["\u12"]"#, 3, r"\u needs four hex digits"),
            (
                "[\"\t\"]",
                3,
                r"a control character must be written as \u0009",
            ),
        ] {
            assert_eq!(failure(text), (1, column, message.into()), "{text}");
        }
    }

    #[test]
    fn a_message_cuts_a_long_token() {
        let (_, _, message) = failure(&format!(r#"[1 "{}"]"#, "é".repeat(500)));
        assert!(message.ends_with("é…"), "{message}");
        assert!(message.chars().count() < 70, "{message}");
    }

    #[test]
    fn deep_nesting_neither_overflows_the_stack_nor_blows_up() {
        let depth = 200_000;
        let deep = "[".repeat(depth) + &"]".repeat(depth);
        assert_eq!(check(&deep), Ok(Kind::Document(Style::Compact)));
        let formatted = format(&deep).unwrap();
        assert!(formatted.len() < deep.len() * (2 * MAX_INDENT + 2));
        assert_eq!(minify(&formatted).unwrap(), deep);
        assert_eq!(
            failure(&"[".repeat(depth)),
            (1, depth + 1, "] is missing at the end".into())
        );
    }

    #[test]
    fn prose_does_not_look_like_a_document() {
        for text in [r#"{"a":1,}"#, "[ \"a\" x", " [{", "{}x"] {
            assert!(looks_like_document(text), "{text}");
        }
        for text in ["[note] call back", "{{name}}", "42", "", "{", "[1] ref"] {
            assert!(!looks_like_document(text), "{text}");
        }
    }
}
