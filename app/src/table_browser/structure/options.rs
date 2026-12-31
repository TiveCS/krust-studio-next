//! What the Type, Default and Key cells offer, per store and column.

use krust_core::sql::{ColumnDefault, Dialect, IndexInfo, NamedType, ddl::ColumnDef};

use super::{
    pick_list::PickOption,
    words::{auto_increment_term, default_text},
};

/// A type with the other names the server takes for it, which the search
/// finds too.
type Type = (&'static str, &'static str);

const POSTGRES: &[Type] = &[
    ("text", "string"),
    ("character varying(255)", "varchar string"),
    ("integer", "int4 int"),
    ("bigint", "int8"),
    ("boolean", "bool"),
    ("numeric(10,2)", "decimal"),
    ("timestamp with time zone", "timestamptz datetime"),
    ("date", ""),
    ("uuid", ""),
    ("jsonb", "json"),
    ("smallint", "int2"),
    ("real", "float4"),
    ("double precision", "float8"),
    ("numeric", "decimal"),
    ("money", ""),
    ("character varying", "varchar string"),
    ("character(1)", "char"),
    ("timestamp without time zone", "timestamp datetime"),
    ("time without time zone", "time"),
    ("time with time zone", "timetz"),
    ("interval", ""),
    ("json", ""),
    ("bytea", "binary blob"),
    ("text[]", "array"),
    ("integer[]", "array int4"),
    ("bigint[]", "array int8"),
    ("uuid[]", "array"),
    ("inet", "ip"),
    ("cidr", "ip"),
    ("macaddr", ""),
    ("macaddr8", ""),
    ("bit(1)", ""),
    ("bit varying", "varbit"),
    ("tsvector", ""),
    ("tsquery", ""),
    ("xml", ""),
    ("point", ""),
    ("line", ""),
    ("lseg", ""),
    ("box", ""),
    ("path", ""),
    ("polygon", ""),
    ("circle", ""),
    ("int4range", ""),
    ("int8range", ""),
    ("numrange", ""),
    ("tsrange", ""),
    ("tstzrange", ""),
    ("daterange", ""),
    ("int4multirange", ""),
    ("int8multirange", ""),
    ("nummultirange", ""),
    ("tsmultirange", ""),
    ("tstzmultirange", ""),
    ("datemultirange", ""),
    ("jsonpath", ""),
    ("oid", ""),
    ("pg_lsn", ""),
];

const MARIADB: &[Type] = &[
    ("varchar(255)", "string"),
    ("text", "string"),
    ("int(11)", "integer"),
    ("bigint(20)", ""),
    ("decimal(10,2)", "numeric"),
    ("tinyint(1)", "boolean bool"),
    ("datetime", ""),
    ("json", ""),
    ("date", ""),
    ("timestamp", ""),
    ("int(11) unsigned", "integer"),
    ("bigint(20) unsigned", ""),
    ("smallint(6)", ""),
    ("smallint(5) unsigned", ""),
    ("mediumint(9)", ""),
    ("mediumint(8) unsigned", ""),
    ("tinyint(4)", ""),
    ("tinyint(3) unsigned", ""),
    ("float", ""),
    ("double", ""),
    ("char(1)", ""),
    ("char(36)", ""),
    ("uuid", ""),
    ("tinytext", ""),
    ("mediumtext", ""),
    ("longtext", ""),
    ("enum('')", ""),
    ("set('')", ""),
    ("time", ""),
    ("year(4)", ""),
    ("binary(16)", ""),
    ("varbinary(255)", ""),
    ("tinyblob", ""),
    ("blob", ""),
    ("mediumblob", ""),
    ("longblob", ""),
    ("bit(1)", ""),
    ("inet4", "ip"),
    ("inet6", "ip"),
    ("geometry", ""),
    ("point", ""),
    ("linestring", ""),
    ("polygon", ""),
    ("multipoint", ""),
    ("multilinestring", ""),
    ("multipolygon", ""),
    ("geometrycollection", ""),
];

/// The types to offer: the column's own first, then the database's own
/// enums and domains after the common built-in ones.
pub fn types(
    current: &str,
    dialect: Dialect,
    named: &[NamedType],
    shown_schemas: &[String],
) -> Vec<PickOption<String>> {
    /// The built-in types that come before a database's own.
    const COMMON: usize = 10;
    let builtin = match dialect {
        Dialect::Postgres => POSTGRES,
        Dialect::MariaDb => MARIADB,
    };
    let option = |&(sql, other): &Type| PickOption::new(sql, sql.to_owned()).keywords(other);
    let (common, rest) = builtin.split_at(COMMON);
    let named = named
        .iter()
        .filter(|found| shown_schemas.is_empty() || shown_schemas.contains(&found.schema))
        .map(|found| PickOption::new(found.sql.clone(), found.sql.clone()));
    let others = common
        .iter()
        .map(option)
        .chain(named)
        .chain(rest.iter().map(option))
        .filter(|option| option.value != current);
    std::iter::once(PickOption::new(current.to_owned(), current.to_owned()).current(true))
        .chain(others)
        .collect()
}

/// What a type is, for the defaults it takes.
struct Kind {
    integer: bool,
    number: bool,
    string: bool,
    moment: bool,
}

/// A type's name without its length and modifiers: `int` for
/// `int(10) unsigned`.
fn base(data_type: &str) -> String {
    let lower = data_type.trim().to_lowercase();
    let end = lower.find('(').unwrap_or(lower.len());
    let name = lower[..end].trim_end();
    let name = name.strip_suffix(" unsigned").unwrap_or(name);
    name.to_owned()
}

fn kind(data_type: &str) -> Kind {
    let base = base(data_type);
    let is = |names: &[&str]| names.contains(&base.as_str());
    let integer = is(&[
        "integer",
        "int",
        "int2",
        "int4",
        "int8",
        "bigint",
        "smallint",
        "mediumint",
        "tinyint",
    ]);
    let array = data_type.contains('[');
    Kind {
        integer: integer && !array,
        number: !array
            && (integer
                || is(&[
                    "numeric",
                    "decimal",
                    "real",
                    "float",
                    "float4",
                    "float8",
                    "double",
                    "double precision",
                    "money",
                ])),
        string: !array
            && is(&[
                "text",
                "character varying",
                "varchar",
                "character",
                "char",
                "tinytext",
                "mediumtext",
                "longtext",
            ]),
        moment: !array
            && (base.starts_with("timestamp") || base.starts_with("datetime") || base == "date"),
    }
}

/// Why `AUTO_INCREMENT` cannot go on a column, where the store has a rule
/// about it.
pub fn no_auto_increment(dialect: Dialect, leads_a_key: bool, taken: bool) -> Option<&'static str> {
    match dialect {
        // InnoDB finds the next number through an index.
        Dialect::MariaDb if !leads_a_key => Some("Column is not a key"),
        Dialect::MariaDb if taken => Some("Table has an AUTO_INCREMENT column"),
        Dialect::MariaDb | Dialect::Postgres => None,
    }
}

/// The defaults to offer for `column`: its own first, then what suits its
/// type. `no_auto` is why it cannot count up, if it cannot.
pub fn defaults(
    column: &ColumnDef,
    dialect: Dialect,
    no_auto: Option<&'static str>,
) -> Vec<PickOption<Option<ColumnDefault>>> {
    let kind = kind(&column.data_type);
    let auto = Some(ColumnDefault::AutoIncrement);
    let mut options = Vec::new();
    if kind.moment {
        let now = ColumnDefault::Expression("CURRENT_TIMESTAMP".into());
        options.push(PickOption::new("CURRENT_TIMESTAMP", Some(now)).keywords("now()"));
    }
    if kind.integer {
        options.push(PickOption::new(auto_increment_term(dialect), auto.clone()).disabled(no_auto));
    }
    if kind.number {
        options.push(PickOption::new("0", Some(ColumnDefault::Value("0".into()))));
    }
    if kind.string {
        options.push(PickOption::new(
            "''",
            Some(ColumnDefault::Value(String::new())),
        ));
    }
    if column.nullable {
        options.push(PickOption::new("NULL", None));
    } else {
        options.push(PickOption::new("No default", None));
        options.push(PickOption::new("NULL", None).disabled(Some("Column is NOT NULL")));
    }
    if let Some(default) = &column.default {
        let shown = default_text(Some(default), column.nullable, dialect);
        // The catalog reads `CURRENT_TIMESTAMP` back as a call on MariaDB.
        let same = |label: &str| label.eq_ignore_ascii_case(shown.trim_end_matches("()"));
        let mut own = match options.iter().position(|option| same(&option.label)) {
            Some(at) => options.remove(at).disabled(None),
            None => PickOption::new(shown, None),
        };
        // The catalog has every default as an expression, and picking the
        // current one must change nothing.
        own.value = Some(default.clone());
        options.insert(0, own.current(true));
    }
    options
}

/// What the Key cell can add.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyChoice {
    Index,
    Unique,
    /// Opens Add index with the column as its first.
    MoreColumns,
}

/// How a column reads in its Key cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Primary,
    Unique,
    Index,
}

impl KeyKind {
    pub fn text(self) -> &'static str {
        match self {
            Self::Primary => "PRIMARY KEY",
            Self::Unique => "UNIQUE",
            Self::Index => "INDEX",
        }
    }

    /// The strongest of `indexes` that holds `column`. An index is `UNIQUE`
    /// for a column only when it is over that column alone.
    pub fn of<'a>(column: &str, indexes: impl Iterator<Item = &'a IndexInfo>) -> Option<Self> {
        indexes
            .filter(|index| index.columns.iter().any(|name| name == column))
            .map(|index| match (index.primary, index.unique) {
                (true, _) => Self::Primary,
                (false, true) if index.columns.len() == 1 => Self::Unique,
                (false, _) => Self::Index,
            })
            .min_by_key(|kind| *kind as u8)
    }
}

/// What the Key cell offers for a column that has an index over it alone, and
/// one that is `UNIQUE`, or not.
pub fn keys(has_index: bool, has_unique: bool) -> Vec<PickOption<KeyChoice>> {
    let option = |kind: KeyKind, choice, has: bool| {
        PickOption::new(kind.text(), choice).disabled(has.then_some("Current"))
    };
    vec![
        option(KeyKind::Index, KeyChoice::Index, has_index),
        option(KeyKind::Unique, KeyChoice::Unique, has_unique),
        PickOption::new("Index with more columns…", KeyChoice::MoreColumns),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels<T>(options: &[PickOption<T>]) -> Vec<&str> {
        options.iter().map(|option| option.label.as_ref()).collect()
    }

    fn off<T>(options: &[PickOption<T>]) -> Vec<(&str, &str)> {
        options
            .iter()
            .filter_map(|option| Some((option.label.as_ref(), option.disabled.as_deref()?)))
            .collect()
    }

    fn column(data_type: &str, nullable: bool, default: Option<ColumnDefault>) -> ColumnDef {
        ColumnDef {
            nullable,
            default,
            ..ColumnDef::new("c", data_type)
        }
    }

    #[test]
    fn the_defaults_fit_the_store_and_the_type() {
        let offered = |data_type: &str, nullable, dialect| {
            labels(&defaults(&column(data_type, nullable, None), dialect, None))
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        use Dialect::{MariaDb, Postgres};
        assert_eq!(
            offered("datetime", true, MariaDb),
            ["CURRENT_TIMESTAMP", "NULL"]
        );
        assert_eq!(
            offered("int(10) unsigned", false, MariaDb),
            ["AUTO_INCREMENT", "0", "No default", "NULL"]
        );
        assert_eq!(
            offered("bigint", false, Postgres),
            ["IDENTITY", "0", "No default", "NULL"]
        );
        assert_eq!(offered("numeric(10,2)", true, Postgres), ["0", "NULL"]);
        assert_eq!(
            offered("character varying(20)", true, Postgres),
            ["''", "NULL"]
        );
        assert_eq!(offered("integer[]", true, Postgres), ["NULL"]);
        assert_eq!(
            offered("timestamp with time zone", true, Postgres),
            ["CURRENT_TIMESTAMP", "NULL"]
        );
    }

    #[test]
    fn a_default_that_cannot_work_is_off_and_says_why() {
        let int = column("int(11)", false, None);
        assert_eq!(
            off(&defaults(&int, Dialect::MariaDb, None)),
            [("NULL", "Column is NOT NULL")]
        );
        let no_key = no_auto_increment(Dialect::MariaDb, false, false);
        assert_eq!(
            off(&defaults(&int, Dialect::MariaDb, no_key)),
            [
                ("AUTO_INCREMENT", "Column is not a key"),
                ("NULL", "Column is NOT NULL")
            ]
        );
        assert!(no_auto_increment(Dialect::MariaDb, true, true).is_some());
        assert_eq!(no_auto_increment(Dialect::MariaDb, true, false), None);
        assert_eq!(no_auto_increment(Dialect::Postgres, false, true), None);
        assert!(
            off(&defaults(
                &column("int(11)", true, None),
                Dialect::MariaDb,
                None
            ))
            .is_empty()
        );
    }

    #[test]
    fn the_default_the_column_has_comes_first() {
        let options = defaults(
            &column(
                "text",
                false,
                Some(ColumnDefault::Expression("'gold'::text".into())),
            ),
            Dialect::Postgres,
            None,
        );
        assert_eq!(
            labels(&options),
            ["'gold'::text", "''", "No default", "NULL"]
        );
        assert!(options[0].current);
        // Picking it changes nothing, whatever the catalog calls it.
        for (data_type, dialect, default) in [
            ("integer", Dialect::Postgres, "0"),
            ("varchar(20)", Dialect::MariaDb, "''"),
            ("datetime", Dialect::MariaDb, "current_timestamp()"),
            ("text", Dialect::Postgres, "lower('A')"),
        ] {
            let read = column(
                data_type,
                true,
                Some(ColumnDefault::Expression(default.into())),
            );
            let options = defaults(&read, dialect, None);
            assert_eq!(options[0].value, read.default);
        }
        // MariaDB reads `CURRENT_TIMESTAMP` back as a call: it is not listed
        // twice.
        let now = column(
            "datetime",
            true,
            Some(ColumnDefault::Expression("current_timestamp()".into())),
        );
        let options = defaults(&now, Dialect::MariaDb, None);
        assert_eq!(labels(&options), ["CURRENT_TIMESTAMP", "NULL"]);
        assert!(options[0].current);
    }

    #[test]
    fn the_types_start_with_the_one_the_column_has() {
        let named = [
            NamedType {
                schema: "public".into(),
                sql: "customer_tier".into(),
            },
            NamedType {
                schema: "hidden".into(),
                sql: "hidden.secret".into(),
            },
        ];
        let shown = ["public".to_owned()];
        let options = types("text", Dialect::Postgres, &named, &shown);
        let labels = labels(&options);
        assert_eq!(labels[..2], ["text", "character varying(255)"]);
        assert!(options[0].current);
        assert_eq!(labels.iter().filter(|label| **label == "text").count(), 1);
        assert!(labels.contains(&"customer_tier"));
        assert!(!labels.contains(&"hidden.secret"), "a hidden schema's type");
        for dialect in [Dialect::Postgres, Dialect::MariaDb] {
            let options = types("odd", dialect, &[], &[]);
            let mut seen: Vec<&str> = options.iter().map(|option| option.label.as_ref()).collect();
            let all = seen.len();
            seen.sort_unstable();
            seen.dedup();
            assert_eq!(seen.len(), all, "no type is listed twice");
        }
    }

    #[test]
    fn a_column_reads_as_the_strongest_key_it_is_in() {
        let index = |columns: &[&str], unique, primary| IndexInfo {
            name: "i".into(),
            columns: columns.iter().map(|name| name.to_string()).collect(),
            unique,
            primary,
            constraint: false,
        };
        let of = |indexes: &[IndexInfo]| KeyKind::of("a", indexes.iter());
        assert_eq!(of(&[index(&["b"], true, false)]), None);
        assert_eq!(
            of(&[index(&["b", "a"], false, false)]),
            Some(KeyKind::Index)
        );
        // `(a, b)` being unique does not make `a` unique.
        assert_eq!(of(&[index(&["a", "b"], true, false)]), Some(KeyKind::Index));
        assert_eq!(
            of(&[index(&["a"], false, false), index(&["a"], true, false)]),
            Some(KeyKind::Unique)
        );
        assert_eq!(
            of(&[index(&["a"], true, false), index(&["a", "b"], true, true)]),
            Some(KeyKind::Primary)
        );
    }

    #[test]
    fn the_key_cell_never_offers_what_the_column_has() {
        assert!(off(&keys(false, false)).is_empty());
        assert_eq!(off(&keys(false, true)), [("UNIQUE", "Current")]);
        assert_eq!(off(&keys(true, false)), [("INDEX", "Current")]);
    }
}
