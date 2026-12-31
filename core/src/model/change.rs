use super::ColumnKind;

/// One pending edit to a table. A dialect compiles a list of changes into
/// statements, and the driver applies them in one transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowChange {
    /// Columns left out of `values` get their default.
    Insert {
        values: Vec<(String, Value)>,
    },
    /// An update with no `changes` compiles to no statement.
    Update {
        key: RowKey,
        changes: Vec<(String, Value)>,
    },
    Delete {
        key: RowKey,
    },
}

/// The value an edit writes: `NULL`, text that the database casts to the
/// column type, or the bytes of a binary column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Null,
    Text(String),
    Bytes(Vec<u8>),
}

impl Value {
    /// `text` as the user writes it into a column of `kind`. A binary column
    /// takes `\xdead` as the bytes, which is how krust shows and copies them.
    pub fn written(text: String, kind: ColumnKind) -> Self {
        let bytes = match kind {
            ColumnKind::Binary => text.strip_prefix(r"\x").and_then(bytes_of_hex),
            _ => None,
        };
        bytes.map_or(Self::Text(text), Self::Bytes)
    }
}

/// The bytes that pairs of hex digits stand for.
pub fn bytes_of_hex(hex: &str) -> Option<Vec<u8>> {
    let digit = |digit: &u8| char::from(*digit).to_digit(16);
    let (pairs, rest) = hex.as_bytes().as_chunks::<2>();
    rest.is_empty()
        .then(|| {
            let bytes = pairs
                .iter()
                .map(|[high, low]| Some((digit(high)? << 4 | digit(low)?) as u8));
            bytes.collect()
        })
        .flatten()
}

/// The primary key of one row: each key column with its value as text.
///
/// A key always has at least one column, so an update or a delete can never
/// lose its `WHERE` clause and hit every row.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RowKey(Vec<(String, String)>);

impl RowKey {
    /// Returns `None` when `columns` is empty: a table without a primary key
    /// is read-only.
    pub fn new(columns: Vec<(String, String)>) -> Option<Self> {
        (!columns.is_empty()).then_some(Self(columns))
    }

    pub fn columns(&self) -> &[(String, String)] {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_is_bytes_only_in_a_binary_column() {
        let written = |text: &str, kind| Value::written(text.into(), kind);
        let bytes = |bytes: &[u8]| Value::Bytes(bytes.into());
        let text = |text: &str| Value::Text(text.into());
        assert_eq!(
            written(r"\xDEad00", ColumnKind::Binary),
            bytes(&[0xde, 0xad, 0])
        );
        assert_eq!(written(r"\x", ColumnKind::Binary), bytes(&[]));
        assert_eq!(written(r"\xdead", ColumnKind::Text), text(r"\xdead"));
        // Not whole pairs of hex digits, so the text is what was meant.
        for other in ["dead", r"\xde…", r"\xd", r"\x+1", ""] {
            assert_eq!(written(other, ColumnKind::Binary), text(other));
        }
    }
}
