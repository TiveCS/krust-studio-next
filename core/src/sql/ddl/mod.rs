//! Structure changes: what the Structure tab drafts, and the DDL each dialect
//! runs for it. See "P11: table management" in `docs/plan.md`.
//!
//! Identifiers go through [`Dialect::quote_ident`]. DDL takes no bound
//! parameters, so a default value and a comment become string literals that
//! the dialect escapes. A column type and a default expression are SQL that
//! krust cannot quote, so each must be self-contained ([`term`]): it cannot
//! end its clause and start another. [`SqlDriver::apply_ddl`] sends each
//! statement on its own, so no text inside one can start a second.
//!
//! [`SqlDriver::apply_ddl`]: super::SqlDriver::apply_ddl

pub mod draft;
pub(super) mod term;
#[cfg(test)]
mod tests;
mod unmatched;

use std::{
    fmt,
    hash::{DefaultHasher, Hash as _, Hasher as _},
};

use super::{
    ColumnDefault, ColumnInfo, Deferrable, Dialect, ForeignKey, IndexInfo, ReferentialAction,
    TableRef, edit::Moved,
};

/// A column as a create or an alter writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnDef {
    pub name: String,
    /// The type as SQL, such as `varchar(120)` or `numeric(12,2)`.
    pub data_type: String,
    pub nullable: bool,
    pub default: Option<ColumnDefault>,
    pub comment: Option<String>,
    /// See [`ColumnInfo::collation`].
    pub collation: Option<String>,
    /// See [`ColumnInfo::on_update`].
    pub on_update: Option<String>,
    /// See [`ColumnInfo::attributes`].
    pub attributes: Vec<String>,
    /// See [`ColumnInfo::check`].
    pub check: Option<String>,
}

impl ColumnDef {
    /// A column of `data_type` that can hold `NULL`, with no default and no
    /// comment.
    pub fn new(name: impl Into<String>, data_type: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            default: None,
            comment: None,
            collation: None,
            on_update: None,
            attributes: Vec::new(),
            check: None,
        }
    }
}

impl From<&ColumnInfo> for ColumnDef {
    fn from(info: &ColumnInfo) -> Self {
        Self {
            name: info.column.name.clone(),
            data_type: info.column.db_type.clone(),
            nullable: info.nullable,
            default: info.default.clone(),
            comment: info.comment.clone(),
            collation: info.collation.clone(),
            on_update: info.on_update.clone(),
            attributes: info.attributes.clone(),
            check: info.check.clone(),
        }
    }
}

/// One change to a table's structure: one card in Review SQL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaChange {
    CreateTable {
        columns: Vec<ColumnDef>,
        primary_key: Vec<String>,
    },
    DropTable,
    /// Renames the table within its schema.
    RenameTable {
        to: String,
    },
    AddColumn(ColumnDef),
    /// Changes any of a column's name, type, `NULL`, default, and comment.
    /// `from` is the column as [`ColumnDef::from`] read it.
    AlterColumn {
        from: ColumnDef,
        to: ColumnDef,
        /// Postgres: the type existing values are cast to (`USING`) when the
        /// server has no assignment cast from the old type to the new one,
        /// as [`SqlDriver::type_cast`] answers. It names the type without
        /// its modifier, so a value too long for `to` fails instead of being
        /// cut. MariaDB converts every type change itself and ignores it.
        ///
        /// [`SqlDriver::type_cast`]: super::SqlDriver::type_cast
        cast: Option<String>,
    },
    DropColumn {
        name: String,
    },
    /// Puts `column` right after the column `after`, or first. MariaDB only:
    /// see [`Dialect::moves_columns`].
    MoveColumn {
        column: ColumnDef,
        after: Option<String>,
    },
    AddForeignKey(ForeignKey),
    /// Puts key `to` in the place of `from`, or leaves `from` when the
    /// server refuses `to`. `from` names our columns as they are when the
    /// change runs.
    ChangeForeignKey {
        from: ForeignKey,
        to: ForeignKey,
        /// Whether the table has an index with the name of `to` that cannot
        /// serve it. MariaDB makes an index with a key's name and refuses
        /// the key when the name is taken, unless it made that index itself.
        takes_index: bool,
    },
    DropForeignKey(ForeignKey),
    AddIndex {
        name: String,
        columns: Vec<String>,
        unique: bool,
    },
    DropIndex(IndexInfo),
}

impl SchemaChange {
    /// Whether the change deletes data: a dropped table or column. On a
    /// Production connection, Review SQL asks for the typed name first.
    pub fn deletes_data(&self) -> bool {
        matches!(self, Self::DropTable | Self::DropColumn { .. })
    }

    /// What the change makes of a column that the table had.
    pub fn moved(&self) -> Option<Moved> {
        match self {
            Self::AlterColumn { from, to, .. } if from.name != to.name => {
                Some((from.name.clone(), Some(to.name.clone())))
            }
            Self::DropColumn { name } => Some((name.clone(), None)),
            _ => None,
        }
    }
}

/// The SQL of one change, in the order it runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeSql {
    /// Empty for a change that changes nothing, such as an alter whose `from`
    /// and `to` agree.
    pub statements: Vec<String>,
    pub warnings: Vec<DdlWarning>,
}

/// What the review shows beside a change's SQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DdlWarning {
    /// The server may copy the whole table to run the change, which takes a
    /// while on a big table. MySQL copies it to move a column; MariaDB 10.4
    /// and later move an InnoDB column in place.
    MayRewriteTable,
}

/// A change that cannot compile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DdlError {
    /// Postgres keeps columns in the order they were added.
    CannotMoveColumns,
    /// A foreign key rule the store does not keep
    /// ([`Dialect::referential_actions`]).
    UnsupportedRule(ReferentialAction),
    /// A column's type, default expression, or `ON UPDATE` expression could
    /// end its clause: it holds `;`, a comment, a comma or a closing bracket
    /// outside its own brackets, an unclosed quote or bracket, or nothing.
    NotSelfContained { column: String, text: String },
    /// MariaDB takes no `NOT NULL` on a generated column.
    GeneratedNotNull { column: String },
}

impl fmt::Display for DdlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CannotMoveColumns => f.write_str("Postgres cannot move a column"),
            Self::UnsupportedRule(rule) => {
                write!(f, "MariaDB does not keep the rule {}", rule.sql())
            }
            Self::NotSelfContained { column, text } => write!(
                f,
                "{text:?} on column {column:?} is not one piece of SQL: it must not hold `;`, a \
                 comment, a comma outside parentheses, or a quote after a backslash"
            ),
            Self::GeneratedNotNull { column } => write!(
                f,
                "MariaDB takes no NOT NULL on the generated column {column:?}"
            ),
        }
    }
}

impl std::error::Error for DdlError {}

impl Dialect {
    /// Whether one transaction can hold several structure changes, so that a
    /// failure undoes all of them. MariaDB commits each DDL statement as it
    /// runs.
    pub fn transactional_ddl(self) -> bool {
        self == Self::Postgres
    }

    /// Whether the store can move a column. Postgres keeps columns in the
    /// order they were added.
    pub fn moves_columns(self) -> bool {
        self == Self::MariaDb
    }

    /// Whether a type change may need its values cast: Postgres refuses one
    /// it has no assignment cast for ([`SqlDriver::type_cast`]). MariaDB
    /// converts every type change itself.
    ///
    /// [`SqlDriver::type_cast`]: super::SqlDriver::type_cast
    pub fn may_cast_on_type_change(self) -> bool {
        self == Self::Postgres
    }

    /// The foreign key rules the store keeps. MariaDB takes `SET DEFAULT`
    /// without an error and stores `RESTRICT`.
    pub fn referential_actions(self) -> &'static [ReferentialAction] {
        use ReferentialAction::*;
        match self {
            Self::Postgres => &[NoAction, Restrict, Cascade, SetNull, SetDefault],
            Self::MariaDb => &[NoAction, Restrict, Cascade, SetNull],
        }
    }

    /// The statements of one change to `table`.
    pub fn schema_change(
        self,
        table: &TableRef,
        change: &SchemaChange,
    ) -> Result<ChangeSql, DdlError> {
        let t = self.quote_table(table);
        let mut out = ChangeSql::default();
        let statements = &mut out.statements;
        match change {
            SchemaChange::CreateTable {
                columns,
                primary_key,
            } => {
                let mut lines = columns
                    .iter()
                    .map(|column| self.column_sql(column))
                    .collect::<Result<Vec<_>, _>>()?;
                if !primary_key.is_empty() {
                    lines.push(format!("PRIMARY KEY ({})", self.idents(primary_key)));
                }
                statements.push(format!("CREATE TABLE {t} (\n  {}\n)", lines.join(",\n  ")));
                for column in columns {
                    statements.extend(self.pg_comment(&t, column));
                }
            }
            SchemaChange::DropTable => statements.push(format!("DROP TABLE {t}")),
            SchemaChange::RenameTable { to } => statements.push(format!(
                "ALTER TABLE {t} RENAME TO {}",
                match self {
                    Self::Postgres => self.quote_ident(to),
                    // A bare name would move the table to the session's
                    // database.
                    Self::MariaDb => self.quote_table(&TableRef::new(&table.schema, to)),
                }
            )),
            SchemaChange::AddColumn(column) => {
                statements.push(format!(
                    "ALTER TABLE {t} ADD COLUMN {}",
                    self.column_sql(column)?
                ));
                statements.extend(self.pg_comment(&t, column));
            }
            SchemaChange::AlterColumn { from, to, cast } => match self {
                Self::Postgres => {
                    self.pg_alter_column(&t, from, to, cast.as_deref(), statements)?
                }
                // `CHANGE` restates the whole definition, which renames too.
                Self::MariaDb if from != to => statements.push(format!(
                    "ALTER TABLE {t} CHANGE COLUMN {} {}",
                    self.quote_ident(&from.name),
                    self.column_sql(to)?
                )),
                Self::MariaDb => {}
            },
            SchemaChange::DropColumn { name } => statements.push(format!(
                "ALTER TABLE {t} DROP COLUMN {}",
                self.quote_ident(name)
            )),
            SchemaChange::MoveColumn { column, after } => {
                if !self.moves_columns() {
                    return Err(DdlError::CannotMoveColumns);
                }
                let place = match after {
                    Some(after) => format!("AFTER {}", self.quote_ident(after)),
                    None => "FIRST".to_owned(),
                };
                statements.push(format!(
                    "ALTER TABLE {t} MODIFY COLUMN {} {place}",
                    self.column_sql(column)?
                ));
                out.warnings.push(DdlWarning::MayRewriteTable);
            }
            SchemaChange::AddForeignKey(key) => {
                statements.push(format!(
                    "ALTER TABLE {t} {}",
                    self.add_key_sql(&key.name, key)?
                ));
                statements.extend(self.key_comment(&t, key));
            }
            // A new constraint would check every row again.
            SchemaChange::ChangeForeignKey { from, to, .. }
                if self == Self::Postgres
                    && *to
                        == ForeignKey {
                            name: to.name.clone(),
                            ..from.clone()
                        } =>
            {
                statements.push(format!(
                    "ALTER TABLE {t} RENAME CONSTRAINT {} TO {}",
                    self.quote_ident(&from.name),
                    self.quote_ident(&to.name)
                ));
            }
            SchemaChange::ChangeForeignKey {
                from,
                to,
                takes_index,
            } => {
                let swap = |from: &str, more: &str, to: &str, key: &ForeignKey| {
                    let (drop, add) = (self.drop_key_sql(from), self.add_key_sql(to, key)?);
                    Ok(format!("ALTER TABLE {t} {drop}, {more}{add}"))
                };
                // MariaDB commits each statement, so the old key goes in the
                // same one that adds the new key. It refuses the name that
                // the statement drops (errno 121), so a key that keeps its
                // name has a temporary one for the time of one statement.
                if self == Self::MariaDb && draft::same_name(&from.name, &to.name) {
                    let temporary = temporary_key_name(&from.name);
                    // The index is refused here, while the old key is there,
                    // and not in the second statement.
                    let index = if *takes_index {
                        let columns: Vec<String> =
                            to.columns.iter().map(|pair| pair.column.clone()).collect();
                        let name = self.quote_ident(&to.name);
                        format!("ADD INDEX {name} ({}), ", self.idents(&columns))
                    } else {
                        String::new()
                    };
                    statements.push(swap(&from.name, &index, &temporary, to)?);
                    statements.push(swap(&temporary, "", &to.name, to)?);
                } else {
                    statements.push(swap(&from.name, "", &to.name, to)?);
                    statements.extend(self.key_comment(&t, to));
                }
            }
            SchemaChange::DropForeignKey(key) => {
                statements.push(format!("ALTER TABLE {t} {}", self.drop_key_sql(&key.name)));
            }
            SchemaChange::AddIndex {
                name,
                columns,
                unique,
            } => statements.push(format!(
                "CREATE {}INDEX {} ON {t} ({})",
                if *unique { "UNIQUE " } else { "" },
                self.quote_ident(name),
                self.idents(columns)
            )),
            SchemaChange::DropIndex(index) => statements.push(match self {
                Self::Postgres if index.constraint => format!(
                    "ALTER TABLE {t} DROP CONSTRAINT {}",
                    self.quote_ident(&index.name)
                ),
                Self::Postgres => format!(
                    "DROP INDEX {}",
                    self.quote_table(&TableRef::new(&table.schema, &index.name))
                ),
                Self::MariaDb if index.primary => format!("ALTER TABLE {t} DROP PRIMARY KEY"),
                Self::MariaDb => format!("DROP INDEX {} ON {t}", self.quote_ident(&index.name)),
            }),
        }
        Ok(out)
    }

    /// The part of an `ALTER TABLE` that adds `key` under the name `name`.
    fn add_key_sql(self, name: &str, key: &ForeignKey) -> Result<String, DdlError> {
        for rule in [key.on_delete, key.on_update] {
            if !self.referential_actions().contains(&rule) {
                return Err(DdlError::UnsupportedRule(rule));
            }
        }
        let (columns, referenced): (Vec<_>, Vec<_>) = key
            .columns
            .iter()
            .map(|pair| (pair.column.clone(), pair.referenced_column.clone()))
            .unzip();
        let options = &key.options;
        let full = if options.match_full {
            " MATCH FULL"
        } else {
            ""
        };
        let sets = [ReferentialAction::SetNull, ReferentialAction::SetDefault];
        let delete_columns = if sets.contains(&key.on_delete) && !options.delete_columns.is_empty()
        {
            format!(" ({})", self.idents(&options.delete_columns))
        } else {
            String::new()
        };
        Ok(format!(
            "ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({}){full} \
             ON DELETE {}{delete_columns} ON UPDATE {}{}",
            self.quote_ident(name),
            self.idents(&columns),
            self.quote_table(&key.referenced_table),
            self.idents(&referenced),
            key.on_delete.sql(),
            key.on_update.sql(),
            match options.deferrable {
                Deferrable::No => "",
                Deferrable::Immediate => " DEFERRABLE",
                Deferrable::Deferred => " DEFERRABLE INITIALLY DEFERRED",
            }
        ))
    }

    /// The comment of a Postgres key, which goes with the constraint it is on.
    fn key_comment(self, t: &str, key: &ForeignKey) -> Option<String> {
        let text = key.options.comment.as_deref()?;
        Some(format!(
            "COMMENT ON CONSTRAINT {} ON {t} IS {}",
            self.quote_ident(&key.name),
            self.literal(text)
        ))
    }

    /// The part of an `ALTER TABLE` that drops the foreign key `name`.
    fn drop_key_sql(self, name: &str) -> String {
        let kind = match self {
            Self::Postgres => "CONSTRAINT",
            Self::MariaDb => "FOREIGN KEY",
        };
        format!("DROP {kind} {}", self.quote_ident(name))
    }

    /// The column as `CREATE TABLE` and `ADD COLUMN` write it. On Postgres the
    /// comment is a statement of its own ([`Self::pg_comment`]).
    fn column_sql(self, column: &ColumnDef) -> Result<String, DdlError> {
        let mut sql = format!(
            "{} {}",
            self.quote_ident(&column.name),
            self.term(column, &column.data_type)?
        );
        let mariadb = self == Self::MariaDb;
        if let (true, Some(collation)) = (mariadb, &column.collation) {
            sql += &format!(" COLLATE {}", self.quote_ident(collation));
        }
        if let (false, Some(ColumnDefault::AutoIncrement)) = (mariadb, &column.default) {
            sql += " GENERATED BY DEFAULT AS IDENTITY";
        }
        let generated = self.generated_sql(column)?;
        if let Some(generated) = &generated {
            sql += &format!(" GENERATED ALWAYS {generated}");
        }
        if !column.nullable {
            if mariadb && generated.is_some() {
                return Err(DdlError::GeneratedNotNull {
                    column: column.name.clone(),
                });
            }
            sql += " NOT NULL";
        } else if mariadb && generated.is_none() {
            // Without it an old server makes a `timestamp` column NOT NULL.
            sql += " NULL";
        }
        match &column.default {
            Some(ColumnDefault::AutoIncrement) if mariadb => sql += " AUTO_INCREMENT",
            Some(default) => {
                if let Some(value) = self.default_sql(column, default)? {
                    sql += &format!(" DEFAULT {value}");
                }
            }
            None => {}
        }
        if mariadb {
            if let Some(on_update) = &column.on_update {
                sql += &format!(" ON UPDATE {}", self.term(column, on_update)?);
            }
            for attribute in &column.attributes {
                sql += &format!(" {}", self.term(column, attribute)?);
            }
            if let Some(text) = comment(column) {
                sql += &format!(" COMMENT {}", self.literal(text));
            }
            if let Some(check) = &column.check {
                sql += &format!(" CHECK ({})", self.term(column, check)?);
            }
        }
        Ok(sql)
    }

    /// `AS (<expression>) STORED` for a generated column.
    fn generated_sql(self, column: &ColumnDef) -> Result<Option<String>, DdlError> {
        let Some(ColumnDefault::Generated { expression, stored }) = &column.default else {
            return Ok(None);
        };
        let kind = if *stored { "STORED" } else { "VIRTUAL" };
        let expression = self.term(column, expression)?;
        Ok(Some(format!("AS ({expression}) {kind}")))
    }

    /// What follows `DEFAULT`, or `None` for [`ColumnDefault::AutoIncrement`]
    /// and [`ColumnDefault::Generated`], which are not a `DEFAULT` clause.
    fn default_sql(
        self,
        column: &ColumnDef,
        default: &ColumnDefault,
    ) -> Result<Option<String>, DdlError> {
        Ok(match default {
            ColumnDefault::Value(value) => Some(self.literal(value)),
            ColumnDefault::Expression(sql) => {
                let sql = self.term(column, sql)?;
                Some(match self {
                    Self::Postgres => sql.to_owned(),
                    // MariaDB takes a bare literal or function call, and
                    // anything else in parentheses, such as `(1 + 1)`.
                    Self::MariaDb => format!("({sql})"),
                })
            }
            ColumnDefault::AutoIncrement | ColumnDefault::Generated { .. } => None,
        })
    }

    /// A Postgres column edit: one `ALTER TABLE` for type, `NULL` and
    /// default, then the comment, then the rename, so that every statement
    /// before the rename names the column as it was. A new type converts
    /// existing values with `USING` when `cast` names the type to cast to.
    fn pg_alter_column(
        self,
        t: &str,
        from: &ColumnDef,
        to: &ColumnDef,
        cast: Option<&str>,
        statements: &mut Vec<String>,
    ) -> Result<(), DdlError> {
        let column = self.quote_ident(&from.name);
        let retype = from.data_type != to.data_type;
        let redefault = from.default != to.default;
        // The server computes a generated column again, and takes no cast.
        let computed = matches!(to.default, Some(ColumnDefault::Generated { .. }));
        let cast = cast.filter(|_| retype && !computed);
        let recast = match cast {
            Some(cast) if !redefault => self.recast_default(to, cast)?,
            _ => None,
        };
        let mut actions = Vec::new();
        if redefault {
            match (&from.default, &to.default) {
                (Some(ColumnDefault::AutoIncrement), _) => actions.push("DROP IDENTITY".to_owned()),
                (Some(ColumnDefault::Generated { .. }), _) => {
                    actions.push("DROP EXPRESSION".to_owned());
                }
                // A new type converts the old default, which may not fit it,
                // and an identity needs the default gone.
                (Some(_), Some(ColumnDefault::Value(_) | ColumnDefault::Expression(_)))
                    if !retype => {}
                (Some(_), _) => actions.push("DROP DEFAULT".to_owned()),
                (None, _) => {}
            }
        }
        if recast.is_some() {
            actions.push("DROP DEFAULT".to_owned());
        }
        if retype {
            let mut action = format!("TYPE {}", self.term(to, &to.data_type)?);
            if let Some(cast) = cast {
                action += &format!(" USING {column}::{}", self.term(to, cast)?);
            }
            actions.push(action);
        }
        if from.nullable != to.nullable {
            actions.push(
                if to.nullable {
                    "DROP NOT NULL"
                } else {
                    "SET NOT NULL"
                }
                .to_owned(),
            );
        }
        if redefault {
            match &to.default {
                Some(ColumnDefault::AutoIncrement) => {
                    actions.push("ADD GENERATED BY DEFAULT AS IDENTITY".to_owned());
                }
                Some(default) => {
                    if let Some(value) = self.default_sql(to, default)? {
                        actions.push(format!("SET DEFAULT {value}"));
                    }
                }
                None => {}
            }
        }
        if let Some(value) = recast {
            actions.push(format!("SET DEFAULT {value}"));
        }
        if !actions.is_empty() {
            let actions: Vec<String> = actions
                .iter()
                .map(|action| format!("ALTER COLUMN {column} {action}"))
                .collect();
            statements.push(format!("ALTER TABLE {t} {}", actions.join(", ")));
        }
        if redefault && to.default == Some(ColumnDefault::AutoIncrement) {
            // The new sequence starts at 1, whatever numbers the rows have.
            // A `serial` column owns its old sequence too, and
            // `pg_get_serial_sequence` answers with that one.
            statements.push(format!(
                "SELECT setval(objid::regclass, (SELECT GREATEST(max({column}), 0) + 1 FROM {t}), \
                 false) FROM pg_depend WHERE deptype = 'i' AND classid = 'pg_class'::regclass \
                 AND refclassid = 'pg_class'::regclass AND refobjid = {table}::regclass \
                 AND refobjsubid = (SELECT attnum FROM pg_attribute \
                 WHERE attrelid = refobjid AND attname = {name})",
                table = self.literal(t),
                name = self.literal(&from.name),
            ));
        }
        if comment(from) != comment(to) {
            let text = comment(to).map_or_else(|| "NULL".to_owned(), |text| self.literal(text));
            statements.push(format!("COMMENT ON COLUMN {t}.{column} IS {text}"));
        }
        if from.name != to.name {
            statements.push(format!(
                "ALTER TABLE {t} RENAME COLUMN {column} TO {}",
                self.quote_ident(&to.name)
            ));
        }
        Ok(())
    }

    /// The default of `column` for its new type, when existing values need
    /// `cast`: the server refuses to convert the default itself then ("default
    /// for column … cannot be cast automatically"). Text goes in as a plain
    /// literal, which the server reads as the new type at once, so one that
    /// does not fit is refused now and not at the next insert.
    fn recast_default(self, column: &ColumnDef, cast: &str) -> Result<Option<String>, DdlError> {
        let Some(default) = &column.default else {
            return Ok(None);
        };
        let Some(sql) = self.default_sql(column, default)? else {
            return Ok(None);
        };
        Ok(Some(match text_literal(&sql) {
            Some(literal) => literal.to_owned(),
            None => format!("({sql})::{}", self.term(column, cast)?),
        }))
    }

    /// Postgres's `COMMENT ON COLUMN` for a new column that has a comment.
    /// MariaDB writes the comment into the column definition.
    fn pg_comment(self, t: &str, column: &ColumnDef) -> Option<String> {
        match (self, comment(column)) {
            (Self::Postgres, Some(text)) => Some(format!(
                "COMMENT ON COLUMN {t}.{} IS {}",
                self.quote_ident(&column.name),
                self.literal(text)
            )),
            _ => None,
        }
    }

    fn idents(self, names: &[String]) -> String {
        names
            .iter()
            .map(|name| self.quote_ident(name))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// `text` as a string literal that reads back as `text` whether or not
    /// the server takes backslashes as escapes. Postgres gets an `E'…'`
    /// string when `text` holds a backslash, as libpq's `PQescapeLiteral`
    /// does. MariaDB doubles backslashes, so a server with
    /// `NO_BACKSLASH_ESCAPES` keeps both, but the literal still ends where
    /// it should.
    fn literal(self, text: &str) -> String {
        let mut sql = String::with_capacity(text.len() + 3);
        if self == Self::Postgres && text.contains('\\') {
            sql.push('E');
        }
        sql.push('\'');
        for ch in text.chars() {
            match ch {
                '\'' => sql.push_str("''"),
                '\\' => sql.push_str("\\\\"),
                '\0' if self == Self::MariaDb => sql.push_str("\\0"),
                ch => sql.push(ch),
            }
        }
        sql.push('\'');
        sql
    }

    /// `sql` when it is self-contained ([`term`]).
    fn term<'a>(self, column: &ColumnDef, sql: &'a str) -> Result<&'a str, DdlError> {
        if term::self_contained(self, sql) {
            Ok(sql)
        } else {
            Err(DdlError::NotSelfContained {
                column: column.name.clone(),
                text: sql.to_owned(),
            })
        }
    }
}

/// `'new'` of a Postgres default such as `'new'::text`, or of `'new'` alone.
fn text_literal(sql: &str) -> Option<&str> {
    let literal = ["::text", "::character varying", "::bpchar"]
        .iter()
        .find_map(|name| sql.strip_suffix(name))
        .unwrap_or(sql);
    let chars: Vec<char> = literal.chars().collect();
    let whole = chars.first() == Some(&'\'')
        && !chars.contains(&'\\')
        && term::close(&chars, 0, '\'', false) == Some(chars.len() - 1);
    whole.then_some(literal)
}

/// The column's comment; an empty one is none.
fn comment(column: &ColumnDef) -> Option<&str> {
    column.comment.as_deref().filter(|text| !text.is_empty())
}

/// The name that the MariaDB key `name` has while it is changed and keeps its
/// name. A key's name is unique in its database, and so is one made from it.
/// It fits the 64 characters that MariaDB gives a name.
pub fn temporary_key_name(name: &str) -> String {
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    let start: String = name.chars().take(48).collect();
    format!("{start}_krust_{:08x}", hasher.finish() as u32)
}
