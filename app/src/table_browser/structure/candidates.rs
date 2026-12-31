//! What a foreign key of one column can point at: the `PRIMARY KEY` and
//! `UNIQUE` keys of the listed tables, the likeliest first. Pure, so the
//! order is tested without a window.

use krust_core::sql::{Dialect, TableRef, query::CatalogTable};

use super::words::names_match;

/// The column that wants a foreign key.
pub struct Asking<'a> {
    pub table: &'a TableRef,
    pub column: &'a str,
    pub data_type: &'a str,
    pub dialect: Dialect,
}

/// One key that a foreign key can point at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub table: TableRef,
    /// Its columns with their types, in key order.
    pub columns: Vec<(String, String)>,
    pub primary: bool,
    /// The place in `columns` that the asking column goes with.
    pub place: usize,
    /// The type of that column is another one.
    pub mismatch: bool,
    /// The one the column's name asks for.
    pub suggested: bool,
}

impl Candidate {
    /// `public.zones.id`, with the columns in brackets when there are
    /// several.
    pub fn label(&self) -> String {
        let columns = match self.columns.as_slice() {
            [(one, _)] => one.clone(),
            many => {
                let names: Vec<&str> = many.iter().map(|(name, _)| name.as_str()).collect();
                format!("({})", names.join(", "))
            }
        };
        format!("{}.{}.{columns}", self.table.schema, self.table.name)
    }

    /// `Suggested · integer · PRIMARY KEY`, or `varchar(8), not integer`.
    pub fn note(&self, asking_type: &str) -> String {
        let kind = if self.primary {
            "PRIMARY KEY"
        } else {
            "UNIQUE"
        };
        let types: Vec<&str> = self.columns.iter().map(|(_, sql)| sql.as_str()).collect();
        let types = types.join(", ");
        if self.mismatch {
            format!("{types}, not {asking_type}  ·  {kind}")
        } else if self.suggested {
            format!("Suggested  ·  {types}  ·  {kind}")
        } else {
            format!("{types}  ·  {kind}")
        }
    }
}

/// The keys of `catalog` that `asking` can point at. The one its name asks
/// for comes first, then the ones of the same type in its own schema, then
/// those of other schemas, and the ones of another type last.
pub fn candidates<'a>(
    asking: &Asking,
    catalog: impl IntoIterator<Item = &'a CatalogTable>,
) -> Vec<Candidate> {
    let mut found: Vec<(Rank, Candidate)> = catalog
        .into_iter()
        .flat_map(|table| {
            table
                .keys
                .iter()
                .enumerate()
                // The primary key can have a second unique index over it.
                .filter(|(at, key)| !table.keys[..*at].iter().any(|k| k.columns == key.columns))
                .map(move |(_, key)| (table, key))
        })
        .filter_map(|(table, key)| {
            let columns: Vec<(String, String)> = key
                .columns
                .iter()
                .map(|name| {
                    let info = table
                        .columns
                        .iter()
                        .find(|info| info.column.name == *name)?;
                    Some((name.clone(), info.column.db_type.clone()))
                })
                .collect::<Option<_>>()?;
            let at = TableRef::new(&table.schema, &table.name);
            // A column cannot point at itself.
            if at == *asking.table && columns.iter().any(|(name, _)| name == asking.column) {
                return None;
            }
            let place = place(asking, &at, &columns);
            let mismatch = !same_type(asking.dialect, asking.data_type, &columns[place].1);
            let candidate = Candidate {
                table: at,
                columns,
                primary: key.primary,
                place,
                mismatch,
                suggested: false,
            };
            Some((rank(asking, &candidate), candidate))
        })
        .collect();
    found.sort_by(|(left, a), (right, b)| {
        left.cmp(right)
            .then_with(|| a.table.schema.cmp(&b.table.schema))
            .then_with(|| a.table.name.cmp(&b.table.name))
            .then_with(|| b.primary.cmp(&a.primary))
    });
    if let Some((rank, first)) = found.first_mut() {
        first.suggested = !rank.mismatch && !rank.not_named;
    }
    found.into_iter().map(|(_, candidate)| candidate).collect()
}

/// Smaller comes first.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    mismatch: bool,
    not_named: bool,
    not_primary: bool,
    other_schema: bool,
    /// A shorter name is the closer one: `zones` before `shipping_zones`.
    /// Zero for a table that the column does not name.
    name_length: usize,
}

fn rank(asking: &Asking, candidate: &Candidate) -> Rank {
    let named = names_match(asking.column, &candidate.table.name);
    Rank {
        mismatch: candidate.mismatch,
        not_named: !named,
        // Among tables the column does not name, the schema says more.
        not_primary: named && !candidate.primary,
        other_schema: candidate.table.schema != asking.table.schema,
        name_length: if named { candidate.table.name.len() } else { 0 },
    }
}

/// The column of a key that the asking column goes with: the one of the same
/// name, or else the first of the same type whose name does not belong to
/// another column of ours, or else the first.
fn place(asking: &Asking, table: &TableRef, columns: &[(String, String)]) -> usize {
    let named = |name: &str| {
        name.eq_ignore_ascii_case(asking.column)
            || asking
                .column
                .to_lowercase()
                .ends_with(&format!("_{}", name.to_lowercase()))
                && names_match(asking.column, &table.name)
    };
    let of_type = |sql: &str| same_type(asking.dialect, asking.data_type, sql);
    columns
        .iter()
        .position(|(name, _)| name.eq_ignore_ascii_case(asking.column))
        .or_else(|| {
            columns
                .iter()
                .position(|(name, sql)| named(name) && of_type(sql))
        })
        .or_else(|| columns.iter().position(|(_, sql)| of_type(sql)))
        .unwrap_or(0)
}

/// Whether both stores compare the two types as one: the length does not
/// count, and a type can go by another name (`varchar`, `int4`).
pub fn same_type(dialect: Dialect, left: &str, right: &str) -> bool {
    canonical(dialect, left) == canonical(dialect, right)
}

fn canonical(dialect: Dialect, sql: &str) -> String {
    let mut lower = sql.trim().to_lowercase();
    // `varchar(20)`, and `timestamp(3) with time zone`.
    while let (Some(open), Some(close)) = (lower.find('('), lower.find(')')) {
        if close < open {
            break;
        }
        lower.replace_range(open..=close, "");
    }
    let words: Vec<&str> = lower.split_whitespace().collect();
    let name = words.join(" ");
    let name = match dialect {
        Dialect::Postgres => match name.as_str() {
            "varchar" => "character varying",
            "char" | "bpchar" => "character",
            "int" | "int4" | "serial" => "integer",
            "int8" | "bigserial" => "bigint",
            "int2" | "smallserial" => "smallint",
            "bool" => "boolean",
            "decimal" => "numeric",
            "timestamptz" => "timestamp with time zone",
            "timestamp" => "timestamp without time zone",
            other => other,
        },
        Dialect::MariaDb => match name.as_str() {
            "integer" => "int",
            "integer unsigned" => "int unsigned",
            "numeric" | "dec" => "decimal",
            "boolean" | "bool" => "tinyint",
            other => other,
        },
    };
    name.to_owned()
}

#[cfg(test)]
mod tests {
    use krust_core::{
        model::{Column, ColumnKind},
        sql::{ColumnInfo, TableKind, query::CatalogKey},
    };

    use super::*;

    fn table(schema: &str, name: &str, columns: &[(&str, &str)], keys: &[&[&str]]) -> CatalogTable {
        CatalogTable {
            schema: schema.into(),
            name: name.into(),
            kind: TableKind::Table,
            columns: columns
                .iter()
                .map(|(name, db_type)| ColumnInfo {
                    column: Column {
                        name: name.to_string(),
                        db_type: db_type.to_string(),
                        kind: ColumnKind::Other,
                    },
                    nullable: false,
                    default: None,
                    comment: None,
                    collation: None,
                    on_update: None,
                    attributes: Vec::new(),
                    check: None,
                })
                .collect(),
            keys: keys
                .iter()
                .enumerate()
                .map(|(at, columns)| CatalogKey {
                    columns: columns.iter().map(|name| name.to_string()).collect(),
                    primary: at == 0,
                })
                .collect(),
        }
    }

    fn found(column: &str, data_type: &str, catalog: &[CatalogTable]) -> Vec<Candidate> {
        let orders = TableRef::new("public", "orders");
        let asking = Asking {
            table: &orders,
            column,
            data_type,
            dialect: Dialect::Postgres,
        };
        candidates(&asking, catalog)
    }

    fn labels(found: &[Candidate]) -> Vec<String> {
        found.iter().map(Candidate::label).collect()
    }

    #[test]
    fn the_named_table_is_suggested_and_another_type_goes_last() {
        let catalog = [
            table("analytics", "aaa", &[("id", "integer")], &[&["id"]]),
            table(
                "public",
                "tax_zones",
                &[("code", "character varying(8)")],
                &[&["code"]],
            ),
            table("public", "accounts", &[("id", "integer")], &[&["id"]]),
            table("public", "shipping_zones", &[("id", "integer")], &[&["id"]]),
            table(
                "public",
                "zones",
                &[("id", "integer"), ("slug", "text"), ("rank", "integer")],
                &[&["id"], &["slug"], &["rank"], &["id"]],
            ),
        ];
        let found = found("zone_id", "integer", &catalog);
        assert_eq!(
            labels(&found),
            [
                "public.zones.id",
                "public.shipping_zones.id",
                "public.zones.rank",
                "public.accounts.id",
                "analytics.aaa.id",
                "public.tax_zones.code",
                "public.zones.slug",
            ]
        );
        assert_eq!(
            found[0].note("integer"),
            "Suggested  ·  integer  ·  PRIMARY KEY"
        );
        assert_eq!(found[1].note("integer"), "integer  ·  PRIMARY KEY");
        assert_eq!(found[2].note("integer"), "integer  ·  UNIQUE");
        assert_eq!(
            found[5].note("integer"),
            "character varying(8), not integer  ·  PRIMARY KEY"
        );
        assert_eq!(found.iter().filter(|found| found.suggested).count(), 1);
    }

    #[test]
    fn nothing_is_suggested_when_no_name_or_type_fits() {
        let catalog = [
            table("public", "zones", &[("id", "uuid")], &[&["id"]]),
            table("public", "accounts", &[("id", "integer")], &[&["id"]]),
        ];
        let found = found("zone_id", "integer", &catalog);
        assert_eq!(
            labels(&found),
            ["public.accounts.id", "public.zones.id"],
            "the named table has another type"
        );
        assert!(found.iter().all(|found| !found.suggested));
        assert!(found[1].mismatch);
    }

    #[test]
    fn a_column_never_points_at_itself_but_its_table_can() {
        let catalog = [table(
            "public",
            "orders",
            &[("id", "integer"), ("parent_id", "integer")],
            &[&["id"], &["parent_id"]],
        )];
        assert_eq!(
            labels(&found("parent_id", "integer", &catalog)),
            ["public.orders.id"]
        );
    }

    #[test]
    fn a_composite_key_is_one_candidate_and_knows_the_columns_place() {
        let catalog = [table(
            "public",
            "warehouses",
            &[("region", "integer"), ("id", "integer")],
            &[&["region", "id"]],
        )];
        let place = |column: &str| {
            let [one] = found(column, "integer", &catalog).try_into().unwrap();
            assert_eq!(one.label(), "public.warehouses.(region, id)");
            one.columns[one.place].0.clone()
        };
        assert_eq!(place("warehouse_id"), "id");
        assert_eq!(place("region"), "region");
        assert_eq!(place("other"), "region", "the first of the type");
    }

    #[test]
    fn a_type_by_another_name_or_length_is_the_same_type() {
        use Dialect::{MariaDb, Postgres};
        for (dialect, left, right) in [
            (Postgres, "varchar(20)", "character varying(255)"),
            (Postgres, "int4", "integer"),
            (Postgres, "timestamptz", "timestamp(3) with time zone"),
            (MariaDb, "int", "int(11)"),
            (MariaDb, "INTEGER UNSIGNED", "int(10) unsigned"),
        ] {
            assert!(same_type(dialect, left, right), "{left} and {right}");
        }
        for (dialect, left, right) in [
            (Postgres, "integer", "bigint"),
            (Postgres, "text", "integer"),
            (MariaDb, "int(11)", "int(10) unsigned"),
        ] {
            assert!(!same_type(dialect, left, right), "{left} and {right}");
        }
    }
}
