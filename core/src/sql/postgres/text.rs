//! The text cell model on Postgres: column kinds from type OIDs, cells from
//! the server's text form, and the parameters of a statement.

use std::error::Error;

use bytes::BytesMut;
use tokio_postgres::types::{Format, IsNull, Kind, ToSql, Type, to_sql_checked};

use crate::{
    model::{BYTES_PREVIEW_LEN, Cell, ColumnKind, bytes_of_hex},
    sql::Param,
};

/// The kind of a built-in type, by its OID in `pg_type.dat`.
fn builtin_kind(oid: u32) -> Option<ColumnKind> {
    Some(match oid {
        16 => ColumnKind::Bool,
        // int8, int2, int4, oid
        20 | 21 | 23 | 26 => ColumnKind::Integer,
        1700 => ColumnKind::Decimal,
        700 | 701 => ColumnKind::Float,
        // "char", name, text, bpchar, varchar
        18 | 19 | 25 | 1042 | 1043 => ColumnKind::Text,
        114 | 3802 => ColumnKind::Json,
        // date, time, timestamp, timestamptz, interval, timetz
        1082 | 1083 | 1114 | 1184 | 1186 | 1266 => ColumnKind::Temporal,
        2950 => ColumnKind::Uuid,
        17 => ColumnKind::Binary,
        _ => return None,
    })
}

/// The kind of a catalog column, from the OID of its type (the base type for
/// a domain) and the type's `pg_type.typcategory`.
pub(super) fn catalog_kind(base_oid: u32, category: i8) -> ColumnKind {
    builtin_kind(base_oid).unwrap_or(match category as u8 {
        b'A' => ColumnKind::Array,
        b'E' | b'S' => ColumnKind::Text,
        _ => ColumnKind::Other,
    })
}

/// The kind of a column in a prepared statement.
pub(super) fn type_kind(ty: &Type) -> ColumnKind {
    match ty.kind() {
        Kind::Array(_) => ColumnKind::Array,
        Kind::Domain(base) => type_kind(base),
        Kind::Enum(_) => ColumnKind::Text,
        _ => builtin_kind(ty.oid()).unwrap_or(ColumnKind::Other),
    }
}

/// The type name of a column in a prepared statement, with `[]` for arrays.
pub(super) fn type_name(ty: &Type) -> String {
    match ty.kind() {
        Kind::Array(element) => format!("{}[]", element.name()),
        _ => ty.name().to_owned(),
    }
}

/// A cell from a value in the server's text form. A `bytea` value prints as
/// `\x` and hex digits.
pub(super) fn cell(kind: ColumnKind, text: Option<&str>) -> Cell {
    cell_keeping(kind, text, BYTES_PREVIEW_LEN)
}

/// [`cell`] with the first `keep_bytes` bytes of a binary value.
pub(super) fn cell_keeping(kind: ColumnKind, text: Option<&str>, keep_bytes: usize) -> Cell {
    let Some(text) = text else {
        return Cell::Null;
    };
    if kind == ColumnKind::Binary
        && let Some(bytes) = text
            .strip_prefix(r"\x")
            .and_then(|hex| bytes_cell(hex, keep_bytes))
    {
        return bytes;
    }
    Cell::Text(text.to_owned())
}

fn bytes_cell(hex: &str, keep_bytes: usize) -> Option<Cell> {
    let kept = hex.get(..hex.len().min(keep_bytes.saturating_mul(2)))?;
    Some(Cell::Bytes {
        len: (hex.len() / 2) as u64,
        preview: bytes_of_hex(kept)?,
    })
}

/// A parameter of a built statement. Text goes in text format: the server
/// parses it with the input function of the type it inferred for the
/// placeholder, as it would parse a literal. Bytes go in binary format, which
/// for `bytea` is the bytes themselves.
#[derive(Debug)]
pub(super) struct BoundParam<'a>(pub &'a Param);

impl ToSql for BoundParam<'_> {
    fn to_sql(&self, _: &Type, out: &mut BytesMut) -> Result<IsNull, Box<dyn Error + Sync + Send>> {
        out.extend_from_slice(match self.0 {
            Param::Text(text) => text.as_bytes(),
            Param::Bytes(bytes) => bytes,
        });
        Ok(IsNull::No)
    }

    fn accepts(_: &Type) -> bool {
        true
    }

    fn encode_format(&self, _: &Type) -> Format {
        match self.0 {
            Param::Text(_) => Format::Text,
            Param::Bytes(_) => Format::Binary,
        }
    }

    to_sql_checked!();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytea_text_becomes_a_bytes_cell() {
        assert_eq!(
            cell(ColumnKind::Binary, Some(r"\xdeadBEEF")),
            Cell::Bytes {
                len: 4,
                preview: vec![0xde, 0xad, 0xbe, 0xef],
            }
        );
        assert_eq!(
            cell(ColumnKind::Binary, Some(r"\x")),
            Cell::Bytes {
                len: 0,
                preview: Vec::new(),
            }
        );
    }

    #[test]
    fn a_bytes_preview_stops_at_the_preview_length() {
        let hex = format!(r"\x{}", "ab".repeat(1000));
        let Cell::Bytes { len, preview } = cell(ColumnKind::Binary, Some(&hex)) else {
            panic!("expected bytes");
        };
        assert_eq!(len, 1000);
        assert_eq!(preview, vec![0xab; BYTES_PREVIEW_LEN]);
    }

    #[test]
    fn text_that_is_not_hex_stays_text() {
        // `bytea_output = escape` prints bytes this way.
        assert_eq!(
            cell(ColumnKind::Binary, Some(r"\336\255")),
            Cell::Text(r"\336\255".into())
        );
        assert_eq!(
            cell(ColumnKind::Text, Some(r"\xdeadbeef")),
            Cell::Text(r"\xdeadbeef".into())
        );
        assert_eq!(cell(ColumnKind::Text, None), Cell::Null);
    }
}
