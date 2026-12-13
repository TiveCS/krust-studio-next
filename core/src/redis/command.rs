//! Pure tokenization and RESP value formatting for the Redis command console.

use std::fmt::Write as _;

use super::RedisError;

/// Splits a Redis command line into arguments.
///
/// Whitespace separates arguments outside quotes. Double quotes support `\"`,
/// `\\`, `\n`, `\t`, and `\r`. Single quotes preserve text literally except
/// `\'`. Unclosed quotes return [`RedisError::InvalidInput`].
pub fn tokenize(input: &str) -> Result<Vec<String>, RedisError> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch.is_whitespace() {
            if in_token {
                tokens.push(std::mem::take(&mut current));
                in_token = false;
            }
            continue;
        }

        match ch {
            '"' => {
                in_token = true;
                let mut closed = false;
                while let Some(inner) = chars.next() {
                    match inner {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '\\' => {
                            let Some(escaped) = chars.next() else {
                                return Err(RedisError::InvalidInput(
                                    "unclosed double quote in command".into(),
                                ));
                            };
                            match escaped {
                                '"' => current.push('"'),
                                '\\' => current.push('\\'),
                                'n' => current.push('\n'),
                                't' => current.push('\t'),
                                'r' => current.push('\r'),
                                other => {
                                    current.push('\\');
                                    current.push(other);
                                }
                            }
                        }
                        other => current.push(other),
                    }
                }
                if !closed {
                    return Err(RedisError::InvalidInput(
                        "unclosed double quote in command".into(),
                    ));
                }
            }
            '\'' => {
                in_token = true;
                let mut closed = false;
                while let Some(inner) = chars.next() {
                    match inner {
                        '\'' => {
                            closed = true;
                            break;
                        }
                        '\\' if chars.peek() == Some(&'\'') => {
                            chars.next();
                            current.push('\'');
                        }
                        other => current.push(other),
                    }
                }
                if !closed {
                    return Err(RedisError::InvalidInput(
                        "unclosed single quote in command".into(),
                    ));
                }
            }
            other => {
                in_token = true;
                current.push(other);
            }
        }
    }

    if in_token {
        tokens.push(current);
    }

    Ok(tokens)
}

/// Formats a RESP value for display in the command console in a `redis-cli`
/// style.
pub fn format_value(value: &redis::Value) -> String {
    format_value_indented(value, 0)
}

fn format_value_indented(value: &redis::Value, indent: usize) -> String {
    match value {
        redis::Value::Nil => "(nil)".to_owned(),
        redis::Value::Int(number) => format!("(integer) {number}"),
        redis::Value::BulkString(bytes) => format_bulk_bytes(bytes),
        redis::Value::SimpleString(text) => text.clone(),
        redis::Value::Okay => "OK".to_owned(),
        redis::Value::Double(number) => format!("(double) {number}"),
        redis::Value::Boolean(flag) => {
            if *flag {
                "true".to_owned()
            } else {
                "false".to_owned()
            }
        }
        redis::Value::BigNumber(bytes) => {
            format!("(big number) {}", String::from_utf8_lossy(bytes))
        }
        redis::Value::VerbatimString { text, .. } => text.clone(),
        redis::Value::ServerError(err) => format!("(error) {err}"),
        redis::Value::Attribute { data, .. } => format_value_indented(data, indent),
        redis::Value::Array(items) => format_sequence(items, "(empty array)", indent),
        redis::Value::Set(items) => format_sequence(items, "(empty set)", indent),
        redis::Value::Map(entries) => format_map(entries, indent),
        redis::Value::Push { kind, data } => {
            format!(
                "(push {kind:?}) {}",
                format_sequence(data, "(empty)", indent + 2)
            )
        }
        other => format!("{other:?}"),
    }
}

fn format_bulk_bytes(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        let has_control = text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'));
        if !has_control {
            // Multi-line server replies such as INFO read cleanly without outer quotes.
            if text.contains('\n') {
                return text.replace("\r\n", "\n").trim_end_matches('\n').to_owned();
            }
            let mut out = String::with_capacity(text.len() + 2);
            out.push('"');
            for ch in text.chars() {
                match ch {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    other => out.push(other),
                }
            }
            out.push('"');
            return out;
        }
    }

    let mut out = String::with_capacity(bytes.len() * 2 + 2);
    out.push('"');
    for &byte in bytes {
        match byte {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(byte as char),
            _ => {
                let _ = write!(out, "\\x{byte:02x}");
            }
        }
    }
    out.push('"');
    out
}

fn format_sequence(items: &[redis::Value], empty_label: &str, indent: usize) -> String {
    if items.is_empty() {
        return empty_label.to_owned();
    }
    let width = items.len().to_string().len();
    let pad = " ".repeat(indent);
    let child_indent = indent + width + 2;
    let mut out = String::new();
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
            out.push_str(&pad);
        }
        let num = idx + 1;
        let rendered = format_value_indented(item, child_indent);
        let _ = write!(out, "{num:>width$}) {rendered}");
    }
    out
}

fn format_map(entries: &[(redis::Value, redis::Value)], indent: usize) -> String {
    if entries.is_empty() {
        return "(empty map)".to_owned();
    }
    let width = entries.len().to_string().len();
    let pad = " ".repeat(indent);
    let child_indent = indent + width + 2;
    let mut out = String::new();
    for (idx, (key, val)) in entries.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
            out.push_str(&pad);
        }
        let num = idx + 1;
        let rendered_key = format_value_indented(key, child_indent);
        let rendered_val = format_value_indented(val, child_indent);
        let _ = write!(out, "{num:>width$}) {rendered_key} => {rendered_val}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_splits_plain_whitespace_tokens() {
        assert_eq!(tokenize("SET foo bar").unwrap(), ["SET", "foo", "bar"]);
        assert_eq!(
            tokenize("  HSET\tuser:1   name\nAlice  ").unwrap(),
            ["HSET", "user:1", "name", "Alice"]
        );
    }

    #[test]
    fn tokenize_handles_empty_and_whitespace_input() {
        assert!(tokenize("").unwrap().is_empty());
        assert!(tokenize("   \t\r\n  ").unwrap().is_empty());
    }

    #[test]
    fn tokenize_supports_double_quotes_and_escapes() {
        assert_eq!(
            tokenize(r#"SET greeting "hello \"world\"\nline 2\t\\end\r""#).unwrap(),
            ["SET", "greeting", "hello \"world\"\nline 2\t\\end\r"]
        );
        assert_eq!(tokenize(r#"SET empty """#).unwrap(), ["SET", "empty", ""]);
    }

    #[test]
    fn tokenize_supports_single_quotes_and_escaped_apostrophe() {
        assert_eq!(
            tokenize(r"SET note 'it\'s a literal \n path'").unwrap(),
            ["SET", "note", r"it's a literal \n path"]
        );
        assert_eq!(tokenize("SET empty ''").unwrap(), ["SET", "empty", ""]);
    }

    #[test]
    fn tokenize_rejects_unclosed_quotes() {
        assert!(matches!(
            tokenize(r#"SET key "unclosed"#),
            Err(RedisError::InvalidInput(_))
        ));
        assert!(matches!(
            tokenize("SET key 'unclosed"),
            Err(RedisError::InvalidInput(_))
        ));
        assert!(matches!(
            tokenize(r#"SET key "trailing\"#),
            Err(RedisError::InvalidInput(_))
        ));
    }

    #[test]
    fn format_value_renders_core_resp_variants() {
        assert_eq!(format_value(&redis::Value::Nil), "(nil)");
        assert_eq!(format_value(&redis::Value::Int(42)), "(integer) 42");
        assert_eq!(
            format_value(&redis::Value::BulkString(b"hello".to_vec())),
            "\"hello\""
        );
        assert_eq!(
            format_value(&redis::Value::BulkString(b"".to_vec())),
            "\"\""
        );
        assert_eq!(
            format_value(&redis::Value::BulkString(vec![0xff, 0x00, b'a'])),
            r#""\xff\x00a""#
        );
        assert_eq!(
            format_value(&redis::Value::BulkString(
                b"# Server\r\nredis_version:7.4.2\r\n".to_vec()
            )),
            "# Server\nredis_version:7.4.2"
        );
        assert_eq!(
            format_value(&redis::Value::SimpleString("PONG".into())),
            "PONG"
        );
        assert_eq!(format_value(&redis::Value::Okay), "OK");
        assert_eq!(format_value(&redis::Value::Double(3.5)), "(double) 3.5");
        assert_eq!(format_value(&redis::Value::Boolean(true)), "true");
        assert_eq!(format_value(&redis::Value::Boolean(false)), "false");
    }

    #[test]
    fn format_value_renders_arrays_sets_and_maps() {
        assert_eq!(format_value(&redis::Value::Array(vec![])), "(empty array)");
        assert_eq!(
            format_value(&redis::Value::Array(vec![
                redis::Value::BulkString(b"alpha".to_vec()),
                redis::Value::Int(2),
            ])),
            "1) \"alpha\"\n2) (integer) 2"
        );
        assert_eq!(
            format_value(&redis::Value::Array(vec![
                redis::Value::Array(vec![
                    redis::Value::BulkString(b"x".to_vec()),
                    redis::Value::BulkString(b"y".to_vec()),
                ]),
                redis::Value::SimpleString("done".into()),
            ])),
            "1) 1) \"x\"\n   2) \"y\"\n2) done"
        );
        assert_eq!(
            format_value(&redis::Value::Set(vec![redis::Value::BulkString(
                b"member".to_vec()
            )])),
            "1) \"member\""
        );
        assert_eq!(format_value(&redis::Value::Set(vec![])), "(empty set)");
        assert_eq!(
            format_value(&redis::Value::Map(vec![(
                redis::Value::BulkString(b"k".to_vec()),
                redis::Value::Int(7),
            )])),
            "1) \"k\" => (integer) 7"
        );
        assert_eq!(format_value(&redis::Value::Map(vec![])), "(empty map)");
    }

    #[test]
    fn format_value_renders_server_error() {
        let value = redis::parse_redis_value(b"-ERR unknown command\r\n").unwrap();
        let formatted = format_value(&value);
        assert!(formatted.starts_with("(error)"), "{formatted}");
        assert!(formatted.contains("unknown command"), "{formatted}");
    }
}
