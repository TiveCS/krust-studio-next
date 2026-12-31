//! The text cell model on MariaDB: column kinds from catalog type names and
//! from result set metadata, and cells from the values the server sends.

use mysql_async::{
    Column as Meta, Value,
    consts::{ColumnFlags, ColumnType},
};

use crate::{
    model::{Cell, Column, ColumnKind},
    sql::ddl::term::close,
};

/// The kind of a catalog column, from `information_schema.columns.data_type`.
/// MariaDB's `json` is an alias for `longtext`, so its catalog type is
/// `longtext` and it reads as text. MySQL's `json` is a type of its own.
pub(super) fn catalog_kind(data_type: &str) -> ColumnKind {
    match data_type {
        "tinyint" | "smallint" | "mediumint" | "int" | "bigint" => ColumnKind::Integer,
        "decimal" => ColumnKind::Decimal,
        "float" | "double" => ColumnKind::Float,
        "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set" => {
            ColumnKind::Text
        }
        "json" => ColumnKind::Json,
        "date" | "time" | "datetime" | "timestamp" | "year" => ColumnKind::Temporal,
        "uuid" => ColumnKind::Uuid,
        "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" | "bit"
        | "vector" | "geometry" | "point" | "linestring" | "polygon" | "multipoint"
        | "multilinestring" | "multipolygon" | "geometrycollection" => ColumnKind::Binary,
        _ => ColumnKind::Other,
    }
}

/// The `binary` character set, which marks byte strings apart from text.
const BINARY_CHARSET: u16 = 63;

/// A result set column, from the metadata the server sends with it. The
/// metadata names the wire type, not the column type: a `uuid` column
/// arrives as a string.
pub(super) fn statement_column(meta: &Meta) -> Column {
    use ColumnType::*;
    let bytes = meta.character_set() == BINARY_CHARSET;
    let flags = meta.flags();
    let (name, kind) = match meta.column_type() {
        MYSQL_TYPE_TINY => ("tinyint", ColumnKind::Integer),
        MYSQL_TYPE_SHORT => ("smallint", ColumnKind::Integer),
        MYSQL_TYPE_INT24 => ("mediumint", ColumnKind::Integer),
        MYSQL_TYPE_LONG => ("int", ColumnKind::Integer),
        MYSQL_TYPE_LONGLONG => ("bigint", ColumnKind::Integer),
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => ("decimal", ColumnKind::Decimal),
        MYSQL_TYPE_FLOAT => ("float", ColumnKind::Float),
        MYSQL_TYPE_DOUBLE => ("double", ColumnKind::Float),
        MYSQL_TYPE_YEAR => ("year", ColumnKind::Temporal),
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => ("date", ColumnKind::Temporal),
        MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => ("time", ColumnKind::Temporal),
        MYSQL_TYPE_DATETIME | MYSQL_TYPE_DATETIME2 => ("datetime", ColumnKind::Temporal),
        MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_TIMESTAMP2 => ("timestamp", ColumnKind::Temporal),
        MYSQL_TYPE_JSON => ("json", ColumnKind::Json),
        MYSQL_TYPE_BIT => ("bit", ColumnKind::Binary),
        MYSQL_TYPE_GEOMETRY => ("geometry", ColumnKind::Binary),
        MYSQL_TYPE_VECTOR => ("vector", ColumnKind::Binary),
        MYSQL_TYPE_ENUM => ("enum", ColumnKind::Text),
        MYSQL_TYPE_SET => ("set", ColumnKind::Text),
        MYSQL_TYPE_STRING if flags.contains(ColumnFlags::ENUM_FLAG) => ("enum", ColumnKind::Text),
        MYSQL_TYPE_STRING if flags.contains(ColumnFlags::SET_FLAG) => ("set", ColumnKind::Text),
        MYSQL_TYPE_STRING if bytes => ("binary", ColumnKind::Binary),
        MYSQL_TYPE_STRING => ("char", ColumnKind::Text),
        MYSQL_TYPE_VARCHAR | MYSQL_TYPE_VAR_STRING if bytes => ("varbinary", ColumnKind::Binary),
        MYSQL_TYPE_VARCHAR | MYSQL_TYPE_VAR_STRING => ("varchar", ColumnKind::Text),
        MYSQL_TYPE_TINY_BLOB | MYSQL_TYPE_BLOB | MYSQL_TYPE_MEDIUM_BLOB | MYSQL_TYPE_LONG_BLOB
            if bytes =>
        {
            ("blob", ColumnKind::Binary)
        }
        MYSQL_TYPE_TINY_BLOB | MYSQL_TYPE_BLOB | MYSQL_TYPE_MEDIUM_BLOB | MYSQL_TYPE_LONG_BLOB => {
            ("text", ColumnKind::Text)
        }
        _ => ("", ColumnKind::Other),
    };
    let unsigned = flags.contains(ColumnFlags::UNSIGNED_FLAG)
        && matches!(
            kind,
            ColumnKind::Integer | ColumnKind::Decimal | ColumnKind::Float
        );
    Column {
        name: meta.name_str().into_owned(),
        db_type: if unsigned {
            format!("{name} unsigned")
        } else {
            name.to_owned()
        },
        kind,
    }
}

/// A cell from a value as the server sent it. The text protocol, and every
/// column that a browse casts to `CHAR`, send strings; a binary column sends
/// its bytes, of which the cell keeps the first `keep_bytes`.
pub(super) fn cell(kind: ColumnKind, value: Value, keep_bytes: usize) -> Cell {
    match value {
        Value::NULL => Cell::Null,
        Value::Bytes(mut bytes) if kind == ColumnKind::Binary => {
            let len = bytes.len() as u64;
            bytes.truncate(keep_bytes);
            bytes.shrink_to_fit();
            Cell::Bytes {
                len,
                preview: bytes,
            }
        }
        Value::Bytes(bytes) => Cell::Text(
            String::from_utf8(bytes)
                .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()),
        ),
        // A binary-protocol value that was not cast. krust's own statements
        // cast every column they read, so this is a fallback.
        Value::Int(number) => Cell::Text(number.to_string()),
        Value::UInt(number) => Cell::Text(number.to_string()),
        other => Cell::Text(other.as_sql(true).trim_matches('\'').to_owned()),
    }
}

/// The condition of each `CHECK` that is part of a column, after the column's
/// name, from what `SHOW CREATE TABLE` returns: one column per line, with its
/// check at the end.
pub(super) fn column_checks(create: &str) -> Vec<(String, String)> {
    let checks = create.lines().filter_map(|line| {
        let chars: Vec<char> = line.trim_start().chars().collect();
        let quote = *chars.first().filter(|ch| matches!(ch, '`' | '"'))?;
        let end = close(&chars, 0, quote, false)?;
        let name: String = chars[1..end].iter().collect();
        let name = name.replace(&format!("{quote}{quote}"), &quote.to_string());
        let clause: Vec<char> = "CHECK (".chars().collect();
        let (mut at, mut depth, mut start) = (end + 1, 0, None);
        while at < chars.len() {
            if depth == 0 && chars[at..].starts_with(&clause) {
                start = Some(at + clause.len());
            }
            match chars[at] {
                '\'' => at = close(&chars, at, '\'', true)?,
                quote @ ('`' | '"') => at = close(&chars, at, quote, false)?,
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if let (0, Some(start)) = (depth, start) {
                        return Some((name, chars[start..at].iter().collect()));
                    }
                }
                _ => {}
            }
            at += 1;
        }
        None
    });
    checks.collect()
}

/// Turns a `FLOAT` that the server printed as a `DOUBLE`, such as
/// `0.10000000149011612`, into the shortest text that reads back as the same
/// `FLOAT`: `0.1`.
pub(super) fn shorten_float(cell: &mut Cell) {
    if let Cell::Text(text) = cell
        && let Ok(double) = text.parse::<f64>()
    {
        let short = format!("{:?}", double as f32);
        *text = short.strip_suffix(".0").unwrap_or(&short).to_owned();
    }
}

#[cfg(test)]
mod tests {
    use super::{cell as cell_keeping, *};
    use crate::model::BYTES_PREVIEW_LEN;

    fn cell(kind: ColumnKind, value: Value) -> Cell {
        cell_keeping(kind, value, BYTES_PREVIEW_LEN)
    }

    #[test]
    fn a_check_belongs_to_the_column_on_its_line() {
        let create = r"CREATE TABLE `t` (
  `id` int(11) NOT NULL,
  `CHECK (1)` int(11) DEFAULT NULL COMMENT 'it''s \' CHECK (`a` > 1)',
  `kind` enum('CHECK (2)','b') DEFAULT 'b' CHECK (`kind` <> ')' and (`id` > 1)),
  `do``c` longtext CHARACTER SET utf8mb4 DEFAULT NULL COMMENT 'c' CHECK (json_valid(`do``c`)),
  PRIMARY KEY (`id`),
  CONSTRAINT `named` CHECK (`id` < 9)
) ENGINE=InnoDB";
        let checks = column_checks(create);
        let checks: Vec<(&str, &str)> = checks
            .iter()
            .map(|(name, check)| (name.as_str(), check.as_str()))
            .collect();
        assert_eq!(
            checks,
            [
                ("kind", "`kind` <> ')' and (`id` > 1)"),
                ("do`c", "json_valid(`do``c`)")
            ]
        );
    }

    #[test]
    fn bytes_of_a_binary_column_become_a_bytes_cell() {
        assert_eq!(
            cell(ColumnKind::Binary, Value::Bytes(vec![0xde, 0xad])),
            Cell::Bytes {
                len: 2,
                preview: vec![0xde, 0xad],
            }
        );
        let Cell::Bytes { len, preview } = cell(ColumnKind::Binary, Value::Bytes(vec![7; 1000]))
        else {
            panic!("expected bytes");
        };
        assert_eq!((len, preview), (1000, vec![7; BYTES_PREVIEW_LEN]));
    }

    #[test]
    fn strings_become_text_and_null_stays_null() {
        assert_eq!(
            cell(ColumnKind::Text, Value::Bytes("NULL".into())),
            Cell::Text("NULL".into())
        );
        assert_eq!(
            cell(ColumnKind::Integer, Value::Bytes("-128".into())),
            Cell::Text("-128".into())
        );
        assert_eq!(cell(ColumnKind::Binary, Value::NULL), Cell::Null);
        assert_eq!(
            cell(ColumnKind::Text, Value::Bytes(vec![b'a', 0xff])),
            Cell::Text("a\u{fffd}".into())
        );
    }

    #[test]
    fn a_float_reads_back_from_its_shortest_text() {
        for (double, short) in [
            ("0.10000000149011612", "0.1"),
            ("123456.7890625", "123456.79"),
            ("16777216", "16777216"),
            ("-1.5000000047566153e-30", "-1.5e-30"),
            ("3.402820018375656e38", "3.40282e38"),
            ("0", "0"),
        ] {
            let mut cell = Cell::Text(double.into());
            shorten_float(&mut cell);
            assert_eq!(cell, Cell::Text(short.into()));
            let same = short.parse::<f32>().unwrap() == double.parse::<f64>().unwrap() as f32;
            assert!(same, "{double}");
        }
    }

    #[test]
    fn catalog_types_map_to_kinds() {
        assert_eq!(catalog_kind("bigint"), ColumnKind::Integer);
        assert_eq!(catalog_kind("longtext"), ColumnKind::Text);
        assert_eq!(catalog_kind("enum"), ColumnKind::Text);
        assert_eq!(catalog_kind("year"), ColumnKind::Temporal);
        assert_eq!(catalog_kind("varbinary"), ColumnKind::Binary);
        assert_eq!(catalog_kind("uuid"), ColumnKind::Uuid);
        assert_eq!(catalog_kind("inet6"), ColumnKind::Other);
    }
}
