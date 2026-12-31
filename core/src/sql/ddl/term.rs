//! Whether SQL text that krust cannot quote stays inside its clause.
//!
//! A column type and a default expression go into the DDL as written. Each
//! must read as one self-contained piece of SQL: no `;`, no comment, no comma
//! or closing bracket outside its own brackets, and every quote and bracket
//! it opens closed. A server may or may not read a backslash in a string as
//! an escape, and MariaDB reads `"` as a string or as an identifier, so the
//! text must pass under each reading. Otherwise
//! `'\'' , DROP COLUMN x , '\''` is two strings to one reader and a second
//! `ALTER TABLE` action to the other.

use super::Dialect;

/// How a string literal treats a backslash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Backslash {
    /// Plain text: MariaDB with `NO_BACKSLASH_ESCAPES`.
    Plain,
    /// An escape only in `E'…'` strings: Postgres by default.
    InEStrings,
    /// An escape in every string: MariaDB by default, and Postgres with
    /// `standard_conforming_strings` off.
    Escape,
    /// An escape in `'…'` strings, while `"` quotes an identifier, which
    /// takes no escapes: MariaDB with `ANSI_QUOTES`.
    EscapeAnsiQuotes,
}

/// The ways `dialect`'s server may read a backslash in a string.
pub(super) fn readings(dialect: Dialect) -> &'static [Backslash] {
    match dialect {
        Dialect::Postgres => &[Backslash::InEStrings, Backslash::Escape],
        // With both `NO_BACKSLASH_ESCAPES` and `ANSI_QUOTES`, `"` reads as it
        // does under `Plain`.
        Dialect::MariaDb => &[
            Backslash::Plain,
            Backslash::Escape,
            Backslash::EscapeAnsiQuotes,
        ],
    }
}

/// Whether `sql` is self-contained for `dialect` under every reading of a
/// backslash.
pub(super) fn self_contained(dialect: Dialect, sql: &str) -> bool {
    let chars: Vec<char> = sql.chars().collect();
    !sql.trim().is_empty()
        && readings(dialect)
            .iter()
            .all(|&reading| scan(dialect, &chars, reading))
}

fn scan(dialect: Dialect, chars: &[char], reading: Backslash) -> bool {
    let postgres = dialect == Dialect::Postgres;
    let mut depth = 0usize;
    let mut at = 0;
    while at < chars.len() {
        let next = chars.get(at + 1).copied();
        match chars[at] {
            '\'' => match close(chars, at, '\'', escapes(chars, at, reading)) {
                Some(end) => at = end,
                None => return false,
            },
            // A Postgres identifier never takes escapes. MariaDB reads `"` as
            // a string, or as an identifier under `ANSI_QUOTES`.
            '"' => match close(chars, at, '"', !postgres && reading == Backslash::Escape) {
                Some(end) => at = end,
                None => return false,
            },
            '`' if !postgres => match close(chars, at, '`', false) {
                Some(end) => at = end,
                None => return false,
            },
            '(' | '[' => depth += 1,
            ')' | ']' => match depth.checked_sub(1) {
                Some(outer) => depth = outer,
                None => return false,
            },
            ',' if depth == 0 => return false,
            ';' => return false,
            '-' if next == Some('-') => return false,
            '/' if next == Some('*') => return false,
            '#' if !postgres => return false,
            // `$` can open a dollar-quoted string on Postgres.
            '$' if postgres => return false,
            _ => {}
        }
        at += 1;
    }
    depth == 0
}

/// Whether a backslash escapes in the string that opens at `at`.
pub(super) fn escapes(chars: &[char], at: usize, reading: Backslash) -> bool {
    match reading {
        Backslash::Plain => false,
        Backslash::Escape | Backslash::EscapeAnsiQuotes => true,
        // `E'` opens an escape string only where the `E` starts a word.
        Backslash::InEStrings => {
            at >= 1 && matches!(chars[at - 1], 'e' | 'E') && (at < 2 || !is_word(chars[at - 2]))
        }
    }
}

fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '$'
}

/// The index of the quote that closes the text that opens at `open`, or
/// `None` when nothing closes it. A doubled quote stands for one, and with
/// `escapes` a backslash takes the character after it as is.
pub(in crate::sql) fn close(
    chars: &[char],
    open: usize,
    quote: char,
    escapes: bool,
) -> Option<usize> {
    let mut at = open + 1;
    while at < chars.len() {
        match chars[at] {
            '\\' if escapes => at += 2,
            ch if ch == quote && chars.get(at + 1) == Some(&quote) => at += 2,
            ch if ch == quote => return Some(at),
            _ => at += 1,
        }
    }
    None
}
