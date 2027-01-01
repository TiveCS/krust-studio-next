//! Rows that a new foreign key would refuse: the check before Add foreign
//! key. Only names go into the SQL, each through the dialect's quoting.

use crate::sql::{Dialect, ForeignKey, TableRef};

impl Dialect {
    /// `SELECT count(*)` of the rows of `table` whose values in `key`'s
    /// columns match no row of the table it points at. A row with `NULL` in
    /// one of those columns is not checked by the key, so it does not count.
    pub fn count_unmatched(self, table: &TableRef, key: &ForeignKey) -> String {
        format!("SELECT count(*) {}", self.unmatched(table, key))
    }

    /// The rows [`Self::count_unmatched`] counts, for the SQL editor.
    pub fn select_unmatched(self, table: &TableRef, key: &ForeignKey) -> String {
        format!("SELECT c.* {}", self.unmatched(table, key))
    }

    fn unmatched(self, table: &TableRef, key: &ForeignKey) -> String {
        let not_null: Vec<String> = key
            .columns
            .iter()
            .map(|pair| format!("c.{} IS NOT NULL", self.quote_ident(&pair.column)))
            .collect();
        let matches: Vec<String> = key
            .columns
            .iter()
            .map(|pair| {
                format!(
                    "p.{} = c.{}",
                    self.quote_ident(&pair.referenced_column),
                    self.quote_ident(&pair.column)
                )
            })
            .collect();
        format!(
            "FROM {} AS c WHERE {} AND NOT EXISTS (SELECT 1 FROM {} AS p WHERE {})",
            self.quote_table(table),
            not_null.join(" AND "),
            self.quote_table(&key.referenced_table),
            matches.join(" AND ")
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::sql::{
        Dialect, ForeignKey, ForeignKeyColumn, KeyOptions, ReferentialAction, TableRef,
    };

    #[test]
    fn only_quoted_names_go_into_the_check() {
        let key = ForeignKey {
            name: "k".into(),
            columns: vec![
                ForeignKeyColumn {
                    column: "zone\"; DROP TABLE x; --".into(),
                    referenced_column: "id".into(),
                },
                ForeignKeyColumn {
                    column: "region".into(),
                    referenced_column: "re`gion".into(),
                },
            ],
            referenced_table: TableRef::new("public", "zones"),
            on_delete: ReferentialAction::NoAction,
            on_update: ReferentialAction::NoAction,
            options: KeyOptions::default(),
        };
        let table = TableRef::new("public", "orders");
        assert_eq!(
            Dialect::Postgres.count_unmatched(&table, &key),
            "SELECT count(*) FROM \"public\".\"orders\" AS c \
             WHERE c.\"zone\"\"; DROP TABLE x; --\" IS NOT NULL AND c.\"region\" IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM \"public\".\"zones\" AS p \
             WHERE p.\"id\" = c.\"zone\"\"; DROP TABLE x; --\" AND p.\"re`gion\" = c.\"region\")"
        );
        assert_eq!(
            Dialect::MariaDb.select_unmatched(&table, &key),
            "SELECT c.* FROM `public`.`orders` AS c \
             WHERE c.`zone\"; DROP TABLE x; --` IS NOT NULL AND c.`region` IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM `public`.`zones` AS p \
             WHERE p.`id` = c.`zone\"; DROP TABLE x; --` AND p.`re``gion` = c.`region`)"
        );
    }
}
