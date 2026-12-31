//! Structure changes against the stores in `dev/compose.yaml`: each test
//! compiles changes with `Dialect::schema_change`, runs them with
//! `SqlDriver::apply_ddl`, and reads the result back with `describe`,
//! `referenced_by`, and plain queries.
//!
//! Each test works on scratch tables whose names hold the process id and the
//! time, and drops them when it ends, even when it fails. The live tests run
//! when `KRUST_LIVE=1`. Without it they print "skipped" and pass.

use std::{
    env,
    future::Future,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use krust_core::{
    model::{Cell, RowChange, Secret, SqlConfig, TlsMode},
    sql::{
        ColumnDefault, ColumnInfo, DDL_LOCK_TIMEOUT, Deferrable, ForeignKey, ForeignKeyColumn,
        KeyOptions, Outcome, ReferencingKey, ReferentialAction, SqlDriver, SqlError, TableDetails,
        TableKind, TableRef,
        ddl::{
            ColumnDef, SchemaChange,
            draft::{ColumnKey, Draft, KeyRef},
            temporary_key_name,
        },
        mariadb::MariaDbDriver,
        postgres::PgDriver,
    },
};

fn live() -> bool {
    let live = env::var("KRUST_LIVE").is_ok_and(|value| value == "1");
    if !live {
        eprintln!("skipped: set KRUST_LIVE=1 to run against dev/compose.yaml");
    }
    live
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Store {
    Postgres,
    MariaDb,
}

impl Store {
    async fn connect(self) -> Arc<dyn SqlDriver> {
        let config = SqlConfig {
            host: "127.0.0.1".into(),
            port: match self {
                Self::Postgres => 15432,
                Self::MariaDb => 13306,
            },
            user: "krust".into(),
            database: Some("krust".into()),
            tls: TlsMode::Disable,
            ca_file: None,
            ssh: None,
            shown_schemas: None,
        };
        let password = Secret::new("krust-dev");
        let connected: Result<Arc<dyn SqlDriver>, SqlError> = match self {
            Self::Postgres => PgDriver::connect(&config, Some(&password))
                .await
                .map(|db| Arc::new(db) as _),
            Self::MariaDb => MariaDbDriver::connect(&config, Some(&password))
                .await
                .map(|db| Arc::new(db) as _),
        };
        connected.unwrap_or_else(|error| panic!("connect to the dev {self:?}: {error}"))
    }

    /// `name` in the schema the dev user may write to: on MariaDB, its
    /// database.
    fn table(self, name: &str) -> TableRef {
        let schema = match self {
            Self::Postgres => "public",
            Self::MariaDb => "krust",
        };
        TableRef::new(schema, name)
    }

    /// How `describe` names a type that the DDL wrote as `written`.
    fn type_name(self, written: &str) -> String {
        match (self, written) {
            (Self::Postgres, "varchar(64)") => "character varying(64)".into(),
            (Self::Postgres, "varchar(200)") => "character varying(200)".into(),
            (Self::MariaDb, "bigint") => "bigint(20)".into(),
            (Self::MariaDb, "integer") => "int(11)".into(),
            (Self::MariaDb, "smallint") => "smallint(6)".into(),
            _ => written.into(),
        }
    }
}

/// A name that no other test uses at the same time.
fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        % 1_000_000_000;
    format!("{prefix}_{}_{nanos}", std::process::id())
}

/// Runs `body` on a fresh session, then drops `tables` in order, whether or
/// not `body` panicked.
async fn with_scratch<F, Fut>(store: Store, tables: Vec<TableRef>, body: F)
where
    F: FnOnce(Arc<dyn SqlDriver>) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    if !live() {
        return;
    }
    let db = store.connect().await;
    let outcome = tokio::spawn(body(db.clone())).await;
    for table in &tables {
        let drop = format!("DROP TABLE IF EXISTS {}", db.dialect().quote_table(table));
        db.execute(&drop).await.unwrap();
    }
    if let Err(error) = outcome {
        std::panic::resume_unwind(error.into_panic());
    }
}

/// Compiles `change` to `table` and runs it.
async fn change(db: &Arc<dyn SqlDriver>, table: &TableRef, change: SchemaChange) {
    let sql = db.dialect().schema_change(table, &change).unwrap();
    db.apply_ddl(&sql.statements)
        .await
        .unwrap_or_else(|error| panic!("{error}\n{:#?}", sql.statements));
}

/// Inserts a row that takes every column's default.
async fn insert_defaults(db: &Arc<dyn SqlDriver>, table: &TableRef) {
    let insert = RowChange::Insert { values: Vec::new() };
    let statements = db.dialect().changes(table, &[insert]);
    db.apply(&statements).await.unwrap();
}

/// The text of `columns` in every row of `table`, by the first column.
async fn rows(
    db: &Arc<dyn SqlDriver>,
    table: &TableRef,
    columns: &[&str],
) -> Vec<Vec<Option<String>>> {
    let dialect = db.dialect();
    let list: Vec<String> = columns
        .iter()
        .map(|name| dialect.quote_ident(name))
        .collect();
    let sql = format!(
        "SELECT {} FROM {} ORDER BY 1",
        list.join(", "),
        dialect.quote_table(table)
    );
    match db.execute(&sql).await.unwrap().as_slice() {
        [Outcome::Rows(set)] => set
            .rows()
            .map(|row| {
                row.iter()
                    .map(|cell| match cell {
                        Cell::Null => None,
                        Cell::Text(text) => Some(text.clone()),
                        other => panic!("expected text, got {other:?}"),
                    })
                    .collect()
            })
            .collect(),
        other => panic!("expected one result set, got {other:?}"),
    }
}

fn find<'a>(columns: &'a [ColumnInfo], name: &str) -> &'a ColumnInfo {
    columns
        .iter()
        .find(|info| info.column.name == name)
        .unwrap_or_else(|| panic!("no column {name}"))
}

fn some(texts: &[&str]) -> Vec<Option<String>> {
    texts.iter().map(|text| Some((*text).to_owned())).collect()
}

/// Text that ends a string literal early unless the dialect escapes it.
const NASTY: &str = "it's \\ a 'test' \\'; DROP TABLE type_matrix; -- */";

async fn create_alter_and_drop_a_table(store: Store) {
    let suffix = unique("p11a");
    // Both quote characters and a statement, in a table name and a column
    // name.
    let table = store.table(&format!("{suffix} we\"i`rd; DROP TABLE type_matrix; --"));
    let renamed = store.table(&format!("{suffix} re\"na`med"));
    let code = "co\"d`e";
    let scratch = vec![table.clone(), renamed.clone()];
    with_scratch(store, scratch, move |db| async move {
        let id = ColumnDef {
            nullable: false,
            default: Some(ColumnDefault::AutoIncrement),
            ..ColumnDef::new("id", "bigint")
        };
        let code_column = ColumnDef {
            nullable: false,
            default: Some(ColumnDefault::Value(NASTY.into())),
            comment: Some(NASTY.into()),
            ..ColumnDef::new(code, "varchar(200)")
        };
        let note = ColumnDef::new("note", "text");
        let create = SchemaChange::CreateTable {
            columns: vec![id, code_column, note.clone()],
            primary_key: vec!["id".into()],
        };
        change(&db, &table, create).await;
        insert_defaults(&db, &table).await;

        let extra = ColumnDef {
            nullable: false,
            default: Some(ColumnDefault::Value("7".into())),
            comment: Some("added".into()),
            ..ColumnDef::new("extra", "integer")
        };
        change(&db, &table, SchemaChange::AddColumn(extra)).await;
        let details = db.describe(&table).await.unwrap();
        let extra = find(&details.columns, "extra");
        assert_eq!(
            (extra.nullable, extra.comment.as_deref()),
            (false, Some("added"))
        );
        assert_eq!(
            rows(&db, &table, &["id", "extra"]).await,
            [some(&["1", "7"])]
        );

        // Rename, retype, give a default and a comment.
        let remark = ColumnDef {
            name: "remark".into(),
            data_type: "varchar(64)".into(),
            default: Some(ColumnDefault::Value("none".into())),
            comment: Some("renamed".into()),
            ..note.clone()
        };
        let alter = SchemaChange::AlterColumn {
            from: note,
            to: remark,
            cast: None,
        };
        change(&db, &table, alter).await;
        // Let it hold NULL, and take its default and comment away.
        let from = ColumnDef::from(extra);
        let to = ColumnDef {
            nullable: true,
            default: None,
            comment: None,
            ..from.clone()
        };
        change(
            &db,
            &table,
            SchemaChange::AlterColumn {
                from,
                to,
                cast: None,
            },
        )
        .await;
        let details = db.describe(&table).await.unwrap();
        let extra = find(&details.columns, "extra");
        assert_eq!(
            (extra.nullable, &extra.default, &extra.comment),
            (true, &None, &None)
        );

        change(
            &db,
            &table,
            SchemaChange::DropColumn {
                name: "extra".into(),
            },
        )
        .await;
        insert_defaults(&db, &table).await;
        let details = db.describe(&table).await.unwrap();
        let summary: Vec<_> = details
            .columns
            .iter()
            .map(|info| {
                (
                    info.column.name.clone(),
                    info.column.db_type.clone(),
                    info.nullable,
                    info.comment.clone(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("id".into(), store.type_name("bigint"), false, None),
                (
                    code.into(),
                    store.type_name("varchar(200)"),
                    false,
                    Some(NASTY.into())
                ),
                (
                    "remark".into(),
                    store.type_name("varchar(64)"),
                    true,
                    Some("renamed".into())
                ),
            ]
        );
        assert_eq!(
            details.columns[0].default,
            Some(ColumnDefault::AutoIncrement)
        );
        assert_eq!(details.primary_key, ["id"]);
        // The default came back as the text it was given.
        assert_eq!(
            rows(&db, &table, &["id", code, "remark"]).await,
            [
                vec![Some("1".into()), Some(NASTY.into()), None],
                some(&["2", NASTY, "none"]),
            ]
        );

        let rename = SchemaChange::RenameTable {
            to: renamed.name.clone(),
        };
        change(&db, &table, rename).await;
        assert!(db.describe(&table).await.unwrap().columns.is_empty());
        assert_eq!(db.describe(&renamed).await.unwrap().columns.len(), 3);
        change(&db, &renamed, SchemaChange::DropTable).await;
        assert!(db.describe(&renamed).await.unwrap().columns.is_empty());
        // The names and values that read as SQL stayed names and values.
        let seed = db.describe(&store.table("type_matrix")).await.unwrap();
        assert!(!seed.columns.is_empty());
    })
    .await;
}

async fn defaults_identity_and_type_change_together(store: Store) {
    let table = store.table(&unique("p11a_ident"));
    with_scratch(store, vec![table.clone()], move |db| async move {
        let plain_id = ColumnDef {
            nullable: false,
            ..ColumnDef::new("id", "bigint")
        };
        let status = ColumnDef {
            nullable: false,
            default: Some(ColumnDefault::Value("5".into())),
            ..ColumnDef::new("status", "integer")
        };
        let create = SchemaChange::CreateTable {
            columns: vec![plain_id.clone(), status],
            primary_key: vec!["id".into()],
        };
        change(&db, &table, create).await;

        let details = db.describe(&table).await.unwrap();
        let numbered = ColumnDef {
            default: Some(ColumnDefault::AutoIncrement),
            ..plain_id.clone()
        };
        let to_identity = SchemaChange::AlterColumn {
            from: ColumnDef::from(find(&details.columns, "id")),
            to: numbered.clone(),
            cast: None,
        };
        change(&db, &table, to_identity).await;
        // The type and the default change in one edit. Postgres converts
        // integer to smallint on its own, with no cast.
        let from = ColumnDef::from(find(&details.columns, "status"));
        let to = ColumnDef {
            data_type: "smallint".into(),
            default: Some(ColumnDefault::Value("0".into())),
            ..from.clone()
        };
        change(
            &db,
            &table,
            SchemaChange::AlterColumn {
                from,
                to,
                cast: None,
            },
        )
        .await;
        insert_defaults(&db, &table).await;
        insert_defaults(&db, &table).await;
        assert_eq!(
            rows(&db, &table, &["id", "status"]).await,
            [some(&["1", "0"]), some(&["2", "0"])]
        );
        let details = db.describe(&table).await.unwrap();
        assert_eq!(
            find(&details.columns, "id").default,
            Some(ColumnDefault::AutoIncrement)
        );
        assert_eq!(
            find(&details.columns, "status").column.db_type,
            store.type_name("smallint")
        );

        let from_identity = SchemaChange::AlterColumn {
            from: numbered,
            to: plain_id,
            cast: None,
        };
        change(&db, &table, from_identity).await;
        let details = db.describe(&table).await.unwrap();
        assert_eq!(find(&details.columns, "id").default, None);
    })
    .await;
}

async fn foreign_keys_and_indexes_come_and_go(store: Store) {
    let suffix = unique("p11a_keys");
    let parent = store.table(&format!("{suffix}_parent"));
    let child = store.table(&format!("{suffix}_child"));
    let scratch = vec![child.clone(), parent.clone()];
    with_scratch(store, scratch, move |db| async move {
        let dialect = db.dialect();
        let not_null = |name: &str, data_type: &str| ColumnDef {
            nullable: false,
            ..ColumnDef::new(name, data_type)
        };
        let create_parent = SchemaChange::CreateTable {
            columns: vec![not_null("id", "integer"), not_null("code", "varchar(16)")],
            primary_key: vec!["id".into()],
        };
        change(&db, &parent, create_parent).await;
        let create_child = SchemaChange::CreateTable {
            columns: vec![
                not_null("id", "integer"),
                ColumnDef::new("parent_id", "integer"),
                ColumnDef::new("code", "varchar(16)"),
            ],
            primary_key: vec!["id".into()],
        };
        change(&db, &child, create_child).await;

        let index_name = format!("{suffix}_code");
        let add_index = SchemaChange::AddIndex {
            name: index_name.clone(),
            columns: vec!["code".into()],
            unique: false,
        };
        change(&db, &child, add_index).await;
        // A UNIQUE constraint, which Postgres drops with the constraint.
        let unique_name = format!("{suffix}_uq");
        db.execute(&format!(
            "ALTER TABLE {} ADD CONSTRAINT {} UNIQUE (code)",
            dialect.quote_table(&parent),
            dialect.quote_ident(&unique_name)
        ))
        .await
        .unwrap();
        let key = ForeignKey {
            name: format!("{suffix}_fk"),
            columns: vec![ForeignKeyColumn {
                column: "parent_id".into(),
                referenced_column: "id".into(),
            }],
            referenced_table: parent.clone(),
            on_delete: ReferentialAction::SetNull,
            on_update: ReferentialAction::Cascade,
            options: KeyOptions::default(),
        };
        change(&db, &child, SchemaChange::AddForeignKey(key.clone())).await;

        let details = db.describe(&child).await.unwrap();
        assert_eq!(details.foreign_keys, std::slice::from_ref(&key));
        let index = details
            .indexes
            .iter()
            .find(|index| index.name == index_name)
            .expect("the new index")
            .clone();
        assert_eq!(
            (
                &index.columns[..],
                index.unique,
                index.primary,
                index.constraint
            ),
            (&["code".to_owned()][..], false, false, false)
        );
        let unique_index = db
            .describe(&parent)
            .await
            .unwrap()
            .indexes
            .into_iter()
            .find(|index| index.name == unique_name)
            .expect("the unique constraint's index");
        assert!(unique_index.unique && unique_index.constraint);
        assert_eq!(
            db.referenced_by(&parent).await.unwrap(),
            [ReferencingKey {
                table: child.clone(),
                key: key.clone(),
            }]
        );

        change(&db, &child, SchemaChange::DropForeignKey(key)).await;
        change(&db, &child, SchemaChange::DropIndex(index)).await;
        change(&db, &parent, SchemaChange::DropIndex(unique_index)).await;
        let details = db.describe(&child).await.unwrap();
        assert_eq!(details.foreign_keys, []);
        assert!(!details.indexes.iter().any(|index| index.name == index_name));
        let parent_details = db.describe(&parent).await.unwrap();
        assert!(
            !parent_details
                .indexes
                .iter()
                .any(|index| index.name == unique_name)
        );
        assert_eq!(db.referenced_by(&parent).await.unwrap(), []);
    })
    .await;
}

/// Applies `draft` as Review SQL does without a transaction: one change at a
/// time, until one fails.
async fn apply(db: &Arc<dyn SqlDriver>, table: &TableRef, draft: &Draft) -> Result<(), SqlError> {
    for (_, change) in draft.changes() {
        let sql = db.dialect().schema_change(table, &change).unwrap();
        db.apply_ddl(&sql.statements).await?;
    }
    Ok(())
}

/// The tables of a test that changes a foreign key: `old` holds the ids 1 and
/// 2, `new` holds 1 only, and each row of `child` points at one of `old`.
#[derive(Clone)]
struct Family {
    old: TableRef,
    new: TableRef,
    child: TableRef,
    /// The name of the key from `child` . `a` to `old` . `id`.
    key: String,
}

impl Family {
    fn new(store: Store, prefix: &str) -> Self {
        let name = unique(prefix);
        Self {
            old: store.table(&format!("{name}_old")),
            new: store.table(&format!("{name}_new")),
            child: store.table(&format!("{name}_child")),
            key: format!("{name}_fk"),
        }
    }

    fn tables(&self) -> Vec<TableRef> {
        vec![self.child.clone(), self.old.clone(), self.new.clone()]
    }

    /// Creates the tables. `rule` follows the key, such as `ON DELETE CASCADE`.
    async fn create(&self, db: &Arc<dyn SqlDriver>, rule: &str) -> TableDetails {
        let t = |table: &TableRef| db.dialect().quote_table(table);
        let (old, new, child) = (t(&self.old), t(&self.new), t(&self.child));
        let parent = "(id integer PRIMARY KEY, region integer, UNIQUE (id, region))";
        for sql in [
            format!("CREATE TABLE {old} {parent}"),
            format!("CREATE TABLE {new} {parent}"),
            format!("INSERT INTO {old} VALUES (1, 10), (2, 20)"),
            format!("INSERT INTO {new} VALUES (1, 10)"),
            format!(
                "CREATE TABLE {child} (id integer PRIMARY KEY, a integer, b integer, \
                 CONSTRAINT {} FOREIGN KEY (a) REFERENCES {old} (id) {rule})",
                self.key
            ),
            format!("INSERT INTO {child} VALUES (1, 1, 10), (2, 2, 20)"),
        ] {
            db.execute(&sql).await.unwrap();
        }
        db.describe(&self.child).await.unwrap()
    }

    fn read_key(&self) -> KeyRef {
        KeyRef::Read(self.key.clone())
    }
}

fn index_names(details: &TableDetails) -> Vec<&str> {
    let mut names: Vec<&str> = details.indexes.iter().map(|i| i.name.as_str()).collect();
    names.sort_unstable();
    names
}

fn ours(name: &str) -> ColumnKey {
    ColumnKey::Read(name.into())
}

/// A column that becomes an identity numbers new rows past the ones it has,
/// also when it was a `serial`, which keeps the sequence it had.
#[tokio::test]
async fn postgres_an_identity_starts_past_the_rows() {
    let store = Store::Postgres;
    let table = store.table(&unique("f14 \"Ident"));
    with_scratch(store, vec![table.clone()], move |db| async move {
        let quoted = db.dialect().quote_table(&table);
        for (data_type, values, next) in [
            ("serial", "(1), (2)", "3"),
            ("integer", "(7), (40), (12)", "41"),
            ("smallint", "(-5)", "1"),
            ("bigint", "", "1"),
        ] {
            db.execute(&format!(
                "CREATE TABLE {quoted} (\"it's Id\" {data_type} PRIMARY KEY)"
            ))
            .await
            .unwrap();
            if !values.is_empty() {
                db.execute(&format!("INSERT INTO {quoted} VALUES {values}"))
                    .await
                    .unwrap();
            }
            let mut draft = Draft::of(&table, &db.describe(&table).await.unwrap());
            draft.edit_column(&ours("it's Id"), |column| {
                column.default = Some(ColumnDefault::AutoIncrement);
            });
            apply(&db, &table, &draft).await.unwrap();
            insert_defaults(&db, &table).await;
            let last = format!("SELECT max(\"it's Id\")::text FROM {quoted}");
            assert_eq!(value(&db, &last).await, next, "{data_type}");
            db.execute(&format!("DROP TABLE {quoted}")).await.unwrap();
        }
    })
    .await;
}

/// A change of one part of a Postgres key leaves the parts that krust does
/// not offer, and a new name alone leaves the constraint in place.
#[tokio::test]
async fn postgres_a_changed_key_keeps_what_krust_does_not_offer() {
    let store = Store::Postgres;
    let family = Family::new(store, "f14_options");
    with_scratch(store, family.tables(), move |db| async move {
        family.create(&db, "").await;
        let t = |table: &TableRef| db.dialect().quote_table(table);
        let (old, child) = (t(&family.old), t(&family.child));
        let key = &family.key;
        for sql in [
            format!("ALTER TABLE {child} DROP CONSTRAINT {key}, ALTER COLUMN b SET NOT NULL"),
            format!(
                "ALTER TABLE {child} ADD CONSTRAINT {key} FOREIGN KEY (a, b) \
                 REFERENCES {old} (id, region) ON DELETE SET NULL (a) \
                 DEFERRABLE INITIALLY DEFERRED, \
                 ADD CONSTRAINT {key}_full FOREIGN KEY (a, b) \
                 REFERENCES {old} (id, region) MATCH FULL DEFERRABLE"
            ),
            format!("COMMENT ON CONSTRAINT {key} ON {child} IS 'it''s ours'"),
        ] {
            db.execute(&sql).await.unwrap();
        }
        let before = db.describe(&family.child).await.unwrap();
        assert_eq!(
            before.foreign_keys[0].options,
            KeyOptions {
                match_full: false,
                deferrable: Deferrable::Deferred,
                delete_columns: vec!["a".into()],
                comment: Some("it's ours".into()),
            }
        );
        assert_eq!(
            before.foreign_keys[1].options,
            KeyOptions {
                match_full: true,
                deferrable: Deferrable::Immediate,
                ..KeyOptions::default()
            }
        );

        let mut draft = Draft::of(&family.child, &before);
        for name in [key.clone(), format!("{key}_full")] {
            draft.edit_foreign_key(&KeyRef::Read(name), |key| {
                key.on_update = ReferentialAction::Cascade;
            });
        }
        // `ON DELETE SET NULL (a)` follows the rename of `a`.
        draft.edit_column(&ours("a"), |column| column.name = "parent".into());
        apply(&db, &family.child, &draft).await.unwrap();
        let after = db.describe(&family.child).await.unwrap();
        let expected: Vec<ForeignKey> = before
            .foreign_keys
            .iter()
            .map(|key| {
                let mut key = key.clone();
                key.columns[0].column = "parent".into();
                key.on_update = ReferentialAction::Cascade;
                for name in &mut key.options.delete_columns {
                    *name = "parent".into();
                }
                key
            })
            .collect();
        assert_eq!(after.foreign_keys, expected);

        // The same constraint gets a new name.
        let oid = format!(
            "SELECT string_agg(oid::text, ',' ORDER BY conname) FROM pg_constraint \
             WHERE conrelid = '{child}'::regclass AND contype = 'f'"
        );
        let was = value(&db, &oid).await;
        let mut draft = Draft::of(&family.child, &after);
        draft.edit_foreign_key(&family.read_key(), |key| key.name += "_2");
        apply(&db, &family.child, &draft).await.unwrap();
        let renamed = db.describe(&family.child).await.unwrap();
        assert_eq!(renamed.foreign_keys[0].name, format!("{key}_2"));
        assert_eq!(renamed.foreign_keys[0].options, expected[0].options);
        assert_eq!(value(&db, &oid).await, was);
    })
    .await;
}

/// The server refuses the changed key, as a row has no match in the table it
/// points at now: the old key is still there, whether or not the name changes.
async fn a_refused_key_leaves_the_old_one(store: Store) {
    let family = Family::new(store, "f14_refused");
    with_scratch(store, family.tables(), move |db| async move {
        let before = family.create(&db, "ON DELETE CASCADE").await;
        for name in [family.key.clone(), format!("{}_2", family.key)] {
            let mut draft = Draft::of(&family.child, &before);
            draft.edit_foreign_key(&family.read_key(), |key| {
                key.name = name.clone();
                key.referenced_table = family.new.clone();
            });
            let refused = apply(&db, &family.child, &draft).await;
            assert!(refused.is_err(), "row 2 has no match");
            let after = db.describe(&family.child).await.unwrap();
            assert_eq!(after.foreign_keys, before.foreign_keys, "renamed to {name}");
            assert_eq!(index_names(&after), index_names(&before));
        }
    })
    .await;
}

/// A new rule leaves the name of the key and every index as they were.
async fn a_changed_rule_keeps_the_name_of_the_key(store: Store) {
    let family = Family::new(store, "f14_rule");
    with_scratch(store, family.tables(), move |db| async move {
        let before = family.create(&db, "ON DELETE CASCADE").await;
        let mut draft = Draft::of(&family.child, &before);
        draft.edit_foreign_key(&family.read_key(), |key| {
            key.on_delete = ReferentialAction::SetNull;
        });
        assert_eq!(draft.len(), 1);
        apply(&db, &family.child, &draft).await.unwrap();
        let after = db.describe(&family.child).await.unwrap();
        let expected = ForeignKey {
            on_delete: ReferentialAction::SetNull,
            ..before.foreign_keys[0].clone()
        };
        assert_eq!(after.foreign_keys, [expected]);
        assert_eq!(after.indexes, before.indexes);
    })
    .await;
}

/// A key gets another name and rule. The index that MariaDB made for the key
/// goes by the new name, too.
async fn a_changed_key_gets_another_name(store: Store) {
    let family = Family::new(store, "f14_renamed");
    with_scratch(store, family.tables(), move |db| async move {
        let before = family.create(&db, "").await;
        let name = format!("{}_2", family.key);
        let mut draft = Draft::of(&family.child, &before);
        draft.edit_foreign_key(&family.read_key(), |key| {
            key.name = name.clone();
            key.on_delete = ReferentialAction::Cascade;
        });
        apply(&db, &family.child, &draft).await.unwrap();
        let after = db.describe(&family.child).await.unwrap();
        let expected = ForeignKey {
            name: name.clone(),
            on_delete: ReferentialAction::Cascade,
            ..before.foreign_keys[0].clone()
        };
        assert_eq!(after.foreign_keys, [expected]);
        let indexes = index_names(&before)
            .into_iter()
            .map(|index| if index == family.key { &name } else { index });
        assert_eq!(index_names(&after), indexes.collect::<Vec<&str>>());
    })
    .await;
}

/// A key keeps its name and gets other columns. MariaDB has an index with
/// that name on the old column: it goes when the new key covers it, and else
/// the server refuses the change before the old key is gone.
async fn a_key_moves_to_other_columns_or_stays(store: Store) {
    let family = Family::new(store, "f14_moved");
    with_scratch(store, family.tables(), move |db| async move {
        let before = family.create(&db, "").await;
        let mut draft = Draft::of(&family.child, &before);
        draft.edit_foreign_key(&family.read_key(), |key| {
            key.columns.push((ours("b"), "region".into()));
        });
        apply(&db, &family.child, &draft).await.unwrap();
        let wide = db.describe(&family.child).await.unwrap();
        assert_eq!(wide.foreign_keys[0].name, family.key);
        assert_eq!(wide.foreign_keys[0].columns.len(), 2);
        assert_eq!(index_names(&wide), index_names(&before));

        // `b` is a region, so point it at an id first.
        db.execute(&format!(
            "UPDATE {} SET a = NULL, b = 1",
            db.dialect().quote_table(&family.child)
        ))
        .await
        .unwrap();
        let mut draft = Draft::of(&family.child, &wide);
        draft.edit_foreign_key(&family.read_key(), |key| {
            key.columns = vec![(ours("b"), "id".into())];
        });
        let moved = apply(&db, &family.child, &draft).await;
        let after = db.describe(&family.child).await.unwrap();
        if store == Store::Postgres {
            moved.unwrap();
            assert_eq!(after.foreign_keys[0].columns[0].column, "b");
            assert_eq!(after.foreign_keys[0].name, family.key);
        } else {
            let error = moved.unwrap_err().to_string();
            assert!(error.contains(&family.key), "{error}");
            assert_eq!(after.foreign_keys, wide.foreign_keys);
        }
        assert_eq!(index_names(&after), index_names(&wide));

        // Under another name both stores take it.
        let mut draft = Draft::of(&family.child, &after);
        draft.edit_foreign_key(&family.read_key(), |key| {
            key.name = format!("{}_b", family.key);
            key.columns = vec![(ours("b"), "id".into())];
        });
        apply(&db, &family.child, &draft).await.unwrap();
        let after = db.describe(&family.child).await.unwrap();
        assert_eq!(after.foreign_keys[0].columns[0].column, "b");
    })
    .await;
}

/// A column of the key gets another type, which MariaDB refuses while the key
/// is there: the key is deleted, the type changes, and the key is added.
async fn a_changed_key_and_its_columns_type(store: Store) {
    let family = Family::new(store, "f14_type");
    with_scratch(store, family.tables(), move |db| async move {
        let before = family.create(&db, "").await;
        let new = db.dialect().quote_table(&family.new);
        for sql in [
            format!("ALTER TABLE {new} ADD COLUMN big bigint UNIQUE"),
            format!("UPDATE {new} SET big = 1"),
            format!("INSERT INTO {new} VALUES (2, 20, 2)"),
        ] {
            db.execute(&sql).await.unwrap();
        }
        let mut draft = Draft::of(&family.child, &before);
        draft.edit_foreign_key(&family.read_key(), |key| {
            key.referenced_table = family.new.clone();
            key.columns[0].1 = "big".into();
        });
        draft.edit_column(&ours("a"), |column| column.data_type = "bigint".into());
        assert_eq!(draft.len(), 3);
        apply(&db, &family.child, &draft).await.unwrap();
        let after = db.describe(&family.child).await.unwrap();
        assert_eq!(after.columns[1].column.db_type, store.type_name("bigint"));
        let expected = ForeignKey {
            columns: vec![ForeignKeyColumn {
                column: "a".into(),
                referenced_column: "big".into(),
            }],
            referenced_table: family.new.clone(),
            ..before.foreign_keys[0].clone()
        };
        assert_eq!(after.foreign_keys, [expected]);
        assert_eq!(index_names(&after), index_names(&before));
    })
    .await;
}

/// A key that points at its own table changes in the same draft that renames
/// the column it points at.
async fn a_key_to_its_own_table_follows_a_rename(store: Store) {
    let table = store.table(&unique("f14_tree"));
    with_scratch(store, vec![table.clone()], move |db| async move {
        let quoted = db.dialect().quote_table(&table);
        let key = format!("{}_fk", table.name);
        db.execute(&format!(
            "CREATE TABLE {quoted} (id integer PRIMARY KEY, parent integer, second integer, \
             CONSTRAINT {key} FOREIGN KEY (parent) REFERENCES {quoted} (id))"
        ))
        .await
        .unwrap();
        let before = db.describe(&table).await.unwrap();
        let mut draft = Draft::of(&table, &before);
        draft.edit_column(&ours("id"), |column| column.name = "node_id".into());
        let at = draft.edit_foreign_key(&KeyRef::Read(key.clone()), |key| {
            key.on_delete = ReferentialAction::Cascade;
        });
        let mut second = draft.foreign_key(&at).unwrap();
        second.name = format!("{key}_2");
        second.columns[0].0 = ours("second");
        draft.add_foreign_key(second);
        apply(&db, &table, &draft).await.unwrap();
        let after = db.describe(&table).await.unwrap();
        let read = |name: String, column: &str| ForeignKey {
            name,
            columns: vec![ForeignKeyColumn {
                column: column.into(),
                referenced_column: "node_id".into(),
            }],
            on_delete: ReferentialAction::Cascade,
            ..before.foreign_keys[0].clone()
        };
        assert_eq!(
            after.foreign_keys,
            [
                read(key.clone(), "parent"),
                read(format!("{key}_2"), "second")
            ]
        );
    })
    .await;
}

/// The old column of a key is deleted only once the new key is in, and
/// `NOT NULL` waits for the end of `SET NULL`.
async fn a_refused_key_stops_the_deletes_behind_it(store: Store) {
    let family = Family::new(store, "f14_behind");
    with_scratch(store, family.tables(), move |db| async move {
        let before = family.create(&db, "ON DELETE SET NULL").await;
        let mut draft = Draft::of(&family.child, &before);
        draft.edit_foreign_key(&family.read_key(), |key| {
            key.name = format!("{}_b", family.key);
            key.columns = vec![(ours("b"), "id".into())];
        });
        draft.delete_column(&ours("a"));
        assert!(apply(&db, &family.child, &draft).await.is_err());
        let after = db.describe(&family.child).await.unwrap();
        assert_eq!(after.foreign_keys, before.foreign_keys);
        assert_eq!(after.columns, before.columns, "`a` is still there");

        let mut not_null = Draft::of(&family.child, &before);
        not_null.edit_foreign_key(&family.read_key(), |key| {
            key.on_delete = ReferentialAction::Cascade;
        });
        not_null.edit_column(&ours("a"), |column| column.nullable = false);
        apply(&db, &family.child, &not_null).await.unwrap();
        let after = db.describe(&family.child).await.unwrap();
        assert!(!after.columns[1].nullable);
        assert_eq!(after.foreign_keys[0].on_delete, ReferentialAction::Cascade);

        db.execute(&format!(
            "UPDATE {} SET b = 1",
            db.dialect().quote_table(&family.child)
        ))
        .await
        .unwrap();
        apply(&db, &family.child, &draft).await.unwrap();
        let after = db.describe(&family.child).await.unwrap();
        assert_eq!(after.foreign_keys[0].columns[0].column, "b");
        assert!(!after.columns.iter().any(|info| info.column.name == "a"));
    })
    .await;
}

/// The index that a changed key had goes with a column of it, which would
/// take the index along if it went first.
#[tokio::test]
async fn postgres_an_index_goes_before_its_column_behind_a_changed_key() {
    let store = Store::Postgres;
    let family = Family::new(store, "f14_order");
    with_scratch(store, family.tables(), move |db| async move {
        family.create(&db, "").await;
        let index = format!("{}_i", family.key);
        db.execute(&format!(
            "CREATE INDEX {index} ON {} (a, b)",
            db.dialect().quote_table(&family.child)
        ))
        .await
        .unwrap();
        let before = db.describe(&family.child).await.unwrap();
        let mut draft = Draft::of(&family.child, &before);
        draft.edit_foreign_key(&family.read_key(), |key| {
            key.on_delete = ReferentialAction::Cascade;
        });
        draft.delete_column(&ours("b"));
        draft.drop_index(&index);
        apply(&db, &family.child, &draft).await.unwrap();
        let after = db.describe(&family.child).await.unwrap();
        assert_eq!(after.foreign_keys[0].on_delete, ReferentialAction::Cascade);
        assert_eq!(after.columns.len(), 2);
        assert_eq!(after.indexes.len(), 1, "the primary key");
    })
    .await;
}

/// A key moves away from a column, which gets another type for a new key.
async fn a_new_key_waits_for_the_type_behind_a_changed_key(store: Store) {
    let family = Family::new(store, "f14_second");
    with_scratch(store, family.tables(), move |db| async move {
        let before = family.create(&db, "").await;
        let t = |table: &TableRef| db.dialect().quote_table(table);
        for sql in [
            format!(
                "ALTER TABLE {} ADD COLUMN big bigint UNIQUE",
                t(&family.new)
            ),
            format!("UPDATE {} SET big = 1", t(&family.new)),
            format!("UPDATE {} SET a = 1, b = 1", t(&family.child)),
        ] {
            db.execute(&sql).await.unwrap();
        }
        let mut draft = Draft::of(&family.child, &before);
        let moved = draft.edit_foreign_key(&family.read_key(), |key| {
            key.name = format!("{}_b", family.key);
            key.columns[0].0 = ours("b");
        });
        let mut second = draft.foreign_key(&moved).unwrap();
        second.name = format!("{}_c", family.key);
        second.referenced_table = family.new.clone();
        second.columns = vec![(ours("a"), "big".into())];
        draft.add_foreign_key(second);
        draft.edit_column(&ours("a"), |column| column.data_type = "bigint".into());
        apply(&db, &family.child, &draft).await.unwrap();
        let after = db.describe(&family.child).await.unwrap();
        let keys: Vec<(&str, &str)> = after
            .foreign_keys
            .iter()
            .map(|key| {
                let pair = &key.columns[0];
                (pair.column.as_str(), pair.referenced_column.as_str())
            })
            .collect();
        assert_eq!(keys, [("b", "id"), ("a", "big")]);
        assert_eq!(after.columns[1].column.db_type, store.type_name("bigint"));
    })
    .await;
}

/// MariaDB keeps its name for a key in two statements. When the second one
/// does not run, the new key is there under its temporary name, and what is
/// left of the draft names it.
#[tokio::test]
async fn a_key_left_with_a_temporary_name_gets_its_own_back() {
    let store = Store::MariaDb;
    let family = Family::new(store, "f14_halfway");
    with_scratch(store, family.tables(), move |db| async move {
        let before = family.create(&db, "").await;
        let mut draft = Draft::of(&family.child, &before);
        draft.edit_foreign_key(&family.read_key(), |key| {
            key.on_delete = ReferentialAction::Cascade;
        });
        let changes = draft.changes();
        let sql = db
            .dialect()
            .schema_change(&family.child, &changes[0].1)
            .unwrap();
        assert_eq!(sql.statements.len(), 2);
        db.apply_ddl(&sql.statements[..1]).await.unwrap();
        let halfway = db.describe(&family.child).await.unwrap();
        assert_eq!(
            halfway.foreign_keys[0].name,
            temporary_key_name(&family.key)
        );
        assert_eq!(
            halfway.foreign_keys[0].on_delete,
            ReferentialAction::Cascade
        );

        draft.rebase(&family.child, &halfway);
        apply(&db, &family.child, &draft).await.unwrap();
        let after = db.describe(&family.child).await.unwrap();
        assert_eq!(after.foreign_keys[0].name, family.key);
        assert_eq!(after.foreign_keys[0].on_delete, ReferentialAction::Cascade);
        assert_eq!(index_names(&after), index_names(&before));
    })
    .await;
}

/// The catalog lists the keys that the store takes a foreign key to, and no
/// others, so the foreign key search offers only what can work.
async fn the_catalog_lists_the_keys_a_foreign_key_can_point_at(store: Store) {
    let suffix = unique("f14_keys");
    let table = store.table(&format!("{suffix}_parent"));
    let scratch = vec![table.clone()];
    with_scratch(store, scratch, move |db| async move {
        let dialect = db.dialect();
        let t = dialect.quote_table(&table);
        db.execute(&format!(
            "CREATE TABLE {t} (id integer, region integer, code varchar(80) NOT NULL, \
             note varchar(80), qty integer, PRIMARY KEY (id, region))"
        ))
        .await
        .unwrap();
        db.execute(&format!("CREATE UNIQUE INDEX {suffix}_code ON {t} (code)"))
            .await
            .unwrap();
        db.execute(&format!("CREATE INDEX {suffix}_qty ON {t} (qty)"))
            .await
            .unwrap();
        // Unique, but not over whole columns of every row.
        let partly = match store {
            Store::Postgres => {
                format!("(lower(note)); CREATE UNIQUE INDEX {suffix}_p ON {t} (note) WHERE qty > 1")
            }
            Store::MariaDb => "(note(10))".to_owned(),
        };
        db.execute(&format!(
            "CREATE UNIQUE INDEX {suffix}_note ON {t} {partly}"
        ))
        .await
        .unwrap();
        let tables = db
            .catalog_tables(std::slice::from_ref(&table.schema))
            .await
            .unwrap();
        let found = tables
            .iter()
            .find(|found| found.name == table.name)
            .expect("the new table");
        let keys: Vec<(Vec<&str>, bool)> = found
            .keys
            .iter()
            .map(|key| {
                let columns = key.columns.iter().map(String::as_str).collect();
                (columns, key.primary)
            })
            .collect();
        assert_eq!(keys, [(vec!["id", "region"], true), (vec!["code"], false)]);
    })
    .await;
}

/// A view says so, which keeps its Structure tab from offering edits.
async fn describe_tells_a_view_from_a_table(store: Store) {
    let suffix = unique("f14_view");
    let table = store.table(&format!("{suffix}_t"));
    let view = store.table(&format!("{suffix}_v"));
    let scratch = vec![table.clone()];
    with_scratch(store, scratch, move |db| async move {
        let dialect = db.dialect();
        let (t, v) = (dialect.quote_table(&table), dialect.quote_table(&view));
        for sql in [
            format!("CREATE TABLE {t} (id integer PRIMARY KEY)"),
            format!("CREATE VIEW {v} AS SELECT id FROM {t}"),
        ] {
            db.execute(&sql).await.unwrap();
        }
        let described = db.describe(&view).await;
        db.execute(&format!("DROP VIEW {v}")).await.unwrap();
        assert_eq!(described.unwrap().kind, TableKind::View);
        assert_eq!(db.describe(&table).await.unwrap().kind, TableKind::Table);
    })
    .await;
}

/// The enums and domains of the database, by the name a column's type reads.
#[tokio::test]
async fn postgres_lists_its_enums_and_domains() {
    let suffix = unique("f14_type");
    let table = Store::Postgres.table(&suffix);
    with_scratch(Store::Postgres, vec![table.clone()], move |db| async move {
        let t = db.dialect().quote_table(&table);
        db.execute(&format!(
            "CREATE TYPE {suffix}_tier AS ENUM ('gold', 'standard'); \
             CREATE DOMAIN {suffix}_code AS varchar(8); \
             CREATE TYPE {suffix}_pair AS (a integer, b integer)"
        ))
        .await
        .unwrap();
        db.execute(&format!("CREATE TABLE {t} (tier {suffix}_tier)"))
            .await
            .unwrap();
        let types = db.named_types().await;
        let column = db.describe(&table).await.unwrap().columns[0].column.clone();
        db.execute(&format!(
            "DROP TABLE {t}; DROP TYPE {suffix}_tier, {suffix}_pair; DROP DOMAIN {suffix}_code"
        ))
        .await
        .unwrap();
        let ours: Vec<(String, String)> = types
            .unwrap()
            .into_iter()
            .filter(|found| found.sql.contains(&suffix))
            .map(|found| (found.schema, found.sql))
            .collect();
        let public = |name: &str| ("public".to_owned(), format!("{suffix}_{name}"));
        assert_eq!(ours, [public("code"), public("tier")]);
        assert_eq!(column.db_type, format!("{suffix}_tier"));
    })
    .await;
}

/// Each foreign key rule the dialect offers is the rule the store keeps.
async fn every_offered_rule_reads_back(store: Store) {
    let suffix = unique("p11a_rules");
    let parent = store.table(&format!("{suffix}_parent"));
    let child = store.table(&format!("{suffix}_child"));
    let scratch = vec![child.clone(), parent.clone()];
    with_scratch(store, scratch, move |db| async move {
        let id = ColumnDef {
            nullable: false,
            ..ColumnDef::new("id", "integer")
        };
        let create_parent = SchemaChange::CreateTable {
            columns: vec![id.clone()],
            primary_key: vec!["id".into()],
        };
        change(&db, &parent, create_parent).await;
        let create_child = SchemaChange::CreateTable {
            columns: vec![id, ColumnDef::new("parent_id", "integer")],
            primary_key: vec!["id".into()],
        };
        change(&db, &child, create_child).await;
        for &rule in db.dialect().referential_actions() {
            let key = ForeignKey {
                name: format!("{suffix}_fk"),
                columns: vec![ForeignKeyColumn {
                    column: "parent_id".into(),
                    referenced_column: "id".into(),
                }],
                referenced_table: parent.clone(),
                on_delete: rule,
                on_update: rule,
                options: KeyOptions::default(),
            };
            change(&db, &child, SchemaChange::AddForeignKey(key.clone())).await;
            let details = db.describe(&child).await.unwrap();
            assert_eq!(details.foreign_keys, std::slice::from_ref(&key));
            change(&db, &child, SchemaChange::DropForeignKey(key)).await;
        }
    })
    .await;
}

async fn a_failed_change_set_undoes_what_it_can(store: Store) {
    let table = store.table(&unique("p11a_fail"));
    with_scratch(store, vec![table.clone()], move |db| async move {
        let id = ColumnDef {
            nullable: false,
            ..ColumnDef::new("id", "integer")
        };
        let create = SchemaChange::CreateTable {
            columns: vec![id],
            primary_key: vec!["id".into()],
        };
        change(&db, &table, create).await;
        let dialect = db.dialect();
        let mut statements = Vec::new();
        for column in [
            ColumnDef::new("added", "integer"),
            ColumnDef::new("broken", "no_such_type"),
        ] {
            let sql = dialect.schema_change(&table, &SchemaChange::AddColumn(column));
            statements.extend(sql.unwrap().statements);
        }
        let error = db.apply_ddl(&statements).await.unwrap_err();
        assert!(matches!(error, SqlError::Server(_)), "{error:?}");
        let names: Vec<String> = db
            .describe(&table)
            .await
            .unwrap()
            .columns
            .into_iter()
            .map(|info| info.column.name)
            .collect();
        // Postgres ran both in one transaction; MariaDB committed the first.
        let kept = match store {
            Store::Postgres => vec!["id"],
            Store::MariaDb => vec!["id", "added"],
        };
        assert_eq!(names, kept);
    })
    .await;
}

async fn one_statement_cannot_carry_another(store: Store) {
    let first = store.table(&unique("p11a_one"));
    let second = store.table(&unique("p11a_two"));
    let scratch = vec![first.clone(), second.clone()];
    with_scratch(store, scratch, move |db| async move {
        let dialect = db.dialect();
        let smuggled = format!(
            "CREATE TABLE {} (id integer); CREATE TABLE {} (id integer)",
            dialect.quote_table(&first),
            dialect.quote_table(&second)
        );
        let error = db.apply_ddl(&[smuggled]).await.unwrap_err();
        assert!(matches!(error, SqlError::Server(_)), "{error:?}");
        let names: Vec<String> = db
            .tables(&first.schema)
            .await
            .unwrap()
            .into_iter()
            .map(|info| info.name)
            .collect();
        assert!(!names.contains(&first.name), "{names:?}");
        assert!(!names.contains(&second.name), "{names:?}");
    })
    .await;
}

/// MariaDB restates the whole column for an edit, and is the only store that
/// moves one.
#[tokio::test]
async fn mariadb_column_edits_keep_collation_and_on_update_and_move_columns() {
    let store = Store::MariaDb;
    let table = store.table(&unique("p11a_maria"));
    with_scratch(store, vec![table.clone()], move |db| async move {
        let quoted = db.dialect().quote_table(&table);
        db.execute(&format!(
            "CREATE TABLE {quoted} (
                id int NOT NULL PRIMARY KEY,
                code varchar(32) COLLATE utf8mb4_bin NOT NULL,
                touched timestamp NOT NULL DEFAULT current_timestamp()
                    ON UPDATE current_timestamp()
            )"
        ))
        .await
        .unwrap();
        let details = db.describe(&table).await.unwrap();
        let code = find(&details.columns, "code");
        let touched = find(&details.columns, "touched");
        assert_eq!(code.collation.as_deref(), Some("utf8mb4_bin"));
        assert_eq!(touched.on_update.as_deref(), Some("current_timestamp()"));
        assert_eq!(find(&details.columns, "id").collation, None);

        for info in [code, touched] {
            let from = ColumnDef::from(info);
            let to = ColumnDef {
                comment: Some(format!("about {}", from.name)),
                ..from.clone()
            };
            change(
                &db,
                &table,
                SchemaChange::AlterColumn {
                    from,
                    to,
                    cast: None,
                },
            )
            .await;
        }
        let details = db.describe(&table).await.unwrap();
        let code = find(&details.columns, "code");
        let touched = find(&details.columns, "touched");
        assert_eq!(
            (code.collation.as_deref(), code.comment.as_deref()),
            (Some("utf8mb4_bin"), Some("about code"))
        );
        assert_eq!(
            (touched.on_update.as_deref(), touched.comment.as_deref()),
            (Some("current_timestamp()"), Some("about touched"))
        );

        let order = async |db: &Arc<dyn SqlDriver>| {
            let details = db.describe(&table).await.unwrap();
            details
                .columns
                .into_iter()
                .map(|info| info.column.name)
                .collect::<Vec<_>>()
        };
        let touched = ColumnDef::from(touched);
        let first = SchemaChange::MoveColumn {
            column: touched.clone(),
            after: None,
        };
        change(&db, &table, first).await;
        assert_eq!(order(&db).await, ["touched", "id", "code"]);
        let after_id = SchemaChange::MoveColumn {
            column: touched,
            after: Some("id".into()),
        };
        change(&db, &table, after_id).await;
        assert_eq!(order(&db).await, ["id", "touched", "code"]);
        let touched = find(&db.describe(&table).await.unwrap().columns, "touched").clone();
        assert_eq!(touched.on_update.as_deref(), Some("current_timestamp()"));
    })
    .await;
}

/// An edit of a generated column leaves it generated, and the server goes on
/// computing it. Another default makes it a plain column.
async fn an_edit_keeps_a_generated_column(store: Store) {
    let table = store.table(&unique("f14_generated"));
    with_scratch(store, vec![table.clone()], move |db| async move {
        let quoted = db.dialect().quote_table(&table);
        let stored: &[bool] = match store {
            Store::Postgres => &[true],
            Store::MariaDb => &[true, false],
        };
        for &stored in stored {
            let kind = if stored { "STORED" } else { "VIRTUAL" };
            for sql in [
                format!(
                    "CREATE TABLE {quoted} (a integer, s integer GENERATED ALWAYS AS (a + 1) {kind})"
                ),
                format!("INSERT INTO {quoted} (a) VALUES (1)"),
            ] {
                db.execute(&sql).await.unwrap();
            }
            let before = db.describe(&table).await.unwrap();
            let read = find(&before.columns, "s").default.clone();
            assert!(
                matches!(&read, Some(ColumnDefault::Generated { stored: read, .. }) if *read == stored),
                "{read:?}"
            );
            let mut draft = Draft::of(&table, &before);
            draft.edit_column(&ours("s"), |column| {
                column.name = "total".into();
                column.comment = Some("one more".into());
                column.data_type = "bigint".into();
            });
            if db.dialect().moves_columns() {
                draft.move_column(&ours("s"), None);
            }
            apply(&db, &table, &draft).await.unwrap();
            let after = db.describe(&table).await.unwrap();
            let total = find(&after.columns, "total");
            assert_eq!(total.default, read);
            assert_eq!(total.comment.as_deref(), Some("one more"));
            assert_eq!(total.column.db_type, store.type_name("bigint"));
            db.execute(&format!("INSERT INTO {quoted} (a) VALUES (5)"))
                .await
                .unwrap();
            assert_eq!(
                rows(&db, &table, &["a", "total"]).await,
                [some(&["1", "2"]), some(&["5", "6"])]
            );

            // MariaDB changes only a `STORED` one to a plain column.
            if stored {
                let mut plain = Draft::of(&table, &after);
                plain.edit_column(&ours("total"), |column| {
                    column.default = Some(ColumnDefault::Value("7".into()));
                });
                apply(&db, &table, &plain).await.unwrap();
                insert_defaults(&db, &table).await;
                let values = rows(&db, &table, &["total"]).await;
                assert_eq!(values, [some(&["2"]), some(&["6"]), some(&["7"])]);
            }
            db.execute(&format!("DROP TABLE {quoted}")).await.unwrap();
        }
    })
    .await;
}

/// `extra` of a MariaDB column can hold two attributes, and an edit or a move
/// keeps both.
#[tokio::test]
async fn mariadb_an_edit_keeps_an_invisible_column_and_what_else_it_has() {
    let store = Store::MariaDb;
    let table = store.table(&unique("f14_invisible"));
    with_scratch(store, vec![table.clone()], move |db| async move {
        let quoted = db.dialect().quote_table(&table);
        db.execute(&format!(
            "CREATE TABLE {quoted} (
                note varchar(20),
                id int NOT NULL AUTO_INCREMENT INVISIBLE PRIMARY KEY,
                touched timestamp NOT NULL DEFAULT current_timestamp()
                    ON UPDATE current_timestamp() INVISIBLE,
                twice int AS (id_of * 2) VIRTUAL INVISIBLE,
                id_of int DEFAULT 3 INVISIBLE
            )"
        ))
        .await
        .unwrap();
        let before = db.describe(&table).await.unwrap();
        let id = find(&before.columns, "id");
        assert_eq!(id.default, Some(ColumnDefault::AutoIncrement));
        assert_eq!(id.attributes, ["INVISIBLE"]);
        assert!(find(&before.columns, "note").attributes.is_empty());

        let mut draft = Draft::of(&table, &before);
        let mut expected = before.columns.clone();
        for info in &mut expected[1..] {
            draft.edit_column(&ours(&info.column.name), |column| {
                column.comment = Some("hi".into());
            });
            info.comment = Some("hi".into());
        }
        draft.move_column(&ours("id"), None);
        expected.swap(0, 1);
        apply(&db, &table, &draft).await.unwrap();
        assert_eq!(db.describe(&table).await.unwrap().columns, expected);
    })
    .await;
}

/// A MariaDB column keeps the `CHECK` that is part of it, which is all that
/// makes `longtext` a `json` column. Another type goes without that one.
#[tokio::test]
async fn mariadb_an_edit_keeps_the_check_of_a_column() {
    let store = Store::MariaDb;
    let table = store.table(&unique("f14_check"));
    with_scratch(store, vec![table.clone()], move |db| async move {
        let quoted = db.dialect().quote_table(&table);
        for sql in [
            format!(
                "CREATE TABLE {quoted} (id int PRIMARY KEY, qty int CHECK (qty > 1), \
                 doc json, was json, CONSTRAINT other CHECK (id < 100))"
            ),
            // The server goes on naming the check after `was`.
            format!("ALTER TABLE {quoted} RENAME COLUMN was TO body"),
            format!("INSERT INTO {quoted} VALUES (1, 5, '{{}}', '7')"),
        ] {
            db.execute(&sql).await.unwrap();
        }
        let before = db.describe(&table).await.unwrap();
        let check = |details: &TableDetails, name: &str| find(&details.columns, name).check.clone();
        assert_eq!(check(&before, "qty").as_deref(), Some("`qty` > 1"));
        assert_eq!(
            check(&before, "body").as_deref(),
            Some("json_valid(`body`)")
        );
        assert_eq!(check(&before, "id"), None);

        let mut draft = Draft::of(&table, &before);
        draft.edit_column(&ours("qty"), |column| {
            column.name = "amount".into();
            column.data_type = "bigint".into();
        });
        draft.edit_column(&ours("doc"), |column| column.comment = Some("hi".into()));
        draft.edit_column(&ours("body"), |column| column.data_type = "int".into());
        draft.move_column(&ours("doc"), None);
        apply(&db, &table, &draft).await.unwrap();
        let after = db.describe(&table).await.unwrap();
        assert_eq!(check(&after, "amount").as_deref(), Some("`amount` > 1"));
        assert_eq!(check(&after, "doc").as_deref(), Some("json_valid(`doc`)"));
        assert_eq!(check(&after, "body"), None);
        let broken = format!("INSERT INTO {quoted} (id, doc) VALUES (2, 'not json')");
        assert!(db.execute(&broken).await.is_err());

        // The type as it was brings the check back, and leaves no change.
        let mut draft = Draft::of(&table, &after);
        for data_type in ["varchar(20)", "longtext"] {
            draft.edit_column(&ours("doc"), |column| column.data_type = data_type.into());
        }
        assert!(draft.is_empty());
    })
    .await;
}

/// The check before Add foreign key counts the rows whose value has no
/// match, leaves out rows with `NULL`, and agrees with the server: the key
/// fails while the count is above zero and goes on once it is zero.
async fn rows_without_a_match_are_counted_before_a_key_is_added(store: Store) {
    let suffix = unique("p11b_match");
    let zones = store.table(&format!("{suffix}_zones"));
    let orders = store.table(&format!("{suffix}_orders"));
    let scratch = vec![orders.clone(), zones.clone()];
    with_scratch(store, scratch, move |db| async move {
        let dialect = db.dialect();
        let (z, o) = (dialect.quote_table(&zones), dialect.quote_table(&orders));
        for sql in [
            format!("CREATE TABLE {z} (id integer PRIMARY KEY, region integer NOT NULL)"),
            format!("CREATE TABLE {o} (id integer PRIMARY KEY, zone_id integer, region integer)"),
            format!("INSERT INTO {z} (id, region) VALUES (1, 10), (2, 20)"),
            // 3 and 4 have no zone; NULL is not checked by a key.
            format!(
                "INSERT INTO {o} (id, zone_id, region) VALUES \
                 (1, 1, 10), (2, 2, 99), (3, 3, 10), (4, 4, NULL), (5, NULL, 10)"
            ),
        ] {
            db.execute(&sql).await.unwrap();
        }
        let key = |columns: &[(&str, &str)]| ForeignKey {
            name: format!("{suffix}_fk"),
            columns: columns
                .iter()
                .map(|(column, referenced)| ForeignKeyColumn {
                    column: (*column).into(),
                    referenced_column: (*referenced).into(),
                })
                .collect(),
            referenced_table: zones.clone(),
            on_delete: ReferentialAction::NoAction,
            on_update: ReferentialAction::NoAction,
            options: KeyOptions::default(),
        };
        let zone_key = key(&[("zone_id", "id")]);
        assert_eq!(db.count_unmatched(&orders, &zone_key).await.unwrap(), 2);
        // A composite key: (2, 99) and (3, 10) match no zone.
        let unique = format!(
            "ALTER TABLE {z} ADD CONSTRAINT {} UNIQUE (id, region)",
            dialect.quote_ident(&format!("{suffix}_uq"))
        );
        db.execute(&unique).await.unwrap();
        let pair = key(&[("zone_id", "id"), ("region", "region")]);
        assert_eq!(db.count_unmatched(&orders, &pair).await.unwrap(), 2);

        // The rows the check shows are the ones it counted.
        let shown = db
            .execute(&format!(
                "{} ORDER BY c.id",
                dialect.select_unmatched(&orders, &zone_key)
            ))
            .await
            .unwrap();
        let Some(Outcome::Rows(shown)) = shown.first() else {
            panic!("no rows: {shown:?}");
        };
        let ids: Vec<&Cell> = shown.rows().map(|row| &row[0]).collect();
        assert_eq!(ids, [&Cell::Text("3".into()), &Cell::Text("4".into())]);

        let add = dialect
            .schema_change(&orders, &SchemaChange::AddForeignKey(zone_key.clone()))
            .unwrap();
        assert!(
            db.apply_ddl(&add.statements).await.is_err(),
            "the server refuses the key the count warned about"
        );
        db.execute(&format!("DELETE FROM {o} WHERE id IN (3, 4)"))
            .await
            .unwrap();
        assert_eq!(db.count_unmatched(&orders, &zone_key).await.unwrap(), 0);
        db.apply_ddl(&add.statements).await.unwrap();
    })
    .await;
}

/// Changes the type of `column` of `table` to `to`, with the cast the
/// server asks for, and returns the statements that ran.
async fn retype(
    db: &Arc<dyn SqlDriver>,
    table: &TableRef,
    column: &str,
    to: &str,
) -> Result<Vec<String>, SqlError> {
    let details = db.describe(table).await.unwrap();
    let from = ColumnDef::from(find(&details.columns, column));
    let to = ColumnDef {
        data_type: to.into(),
        ..from.clone()
    };
    let cast = db.type_cast(&from.data_type, &to.data_type).await.unwrap();
    let change = SchemaChange::AlterColumn { from, to, cast };
    let statements = db
        .dialect()
        .schema_change(table, &change)
        .unwrap()
        .statements;
    db.apply_ddl(&statements).await.map(|()| statements)
}

fn server_code(result: Result<Vec<String>, SqlError>) -> String {
    match result {
        Err(SqlError::Server(error)) => error.code,
        other => panic!("expected a server error, got {other:?}"),
    }
}

/// A type change converts the values a column holds. Postgres has no
/// assignment cast from text to a number, so krust casts them; a value that
/// does not convert, or does not fit, fails the whole change and nothing is
/// cut. MariaDB converts on its own, and the dev server's strict mode fails
/// the change the same way.
async fn a_type_change_converts_every_value_or_none(store: Store) {
    let table = store.table(&unique("p11c_cast"));
    with_scratch(store, vec![table.clone()], move |db| async move {
        let t = db.dialect().quote_table(&table);
        for sql in [
            format!(
                "CREATE TABLE {t} (id integer PRIMARY KEY, qty varchar(20), code varchar(20), \
                 bits varchar(20))"
            ),
            format!(
                "INSERT INTO {t} (id, qty, code, bits) VALUES \
                 (1, '12', 'abcdefgh', '10101'), (2, 'x2', 'ok', '1')"
            ),
        ] {
            db.execute(&sql).await.unwrap();
        }
        let before = rows(&db, &table, &["id", "qty", "code", "bits"]).await;
        let (bad_number, too_long) = match store {
            Store::Postgres => {
                assert_eq!(
                    db.type_cast("text", "integer").await.unwrap().as_deref(),
                    Some("integer")
                );
                assert_eq!(db.type_cast("integer", "bigint").await.unwrap(), None);
                assert_eq!(db.type_cast("text", "varchar(5)").await.unwrap(), None);
                assert!(db.type_cast("text", "no_such_type").await.is_err());
                // An explicit cast to bit(3) keeps 3 of 5 bits; to "bit" with
                // no length it keeps them all, and the assignment fails.
                assert_eq!(
                    db.type_cast("text", "bit(3)").await.unwrap().as_deref(),
                    Some("\"bit\"")
                );
                assert_eq!(
                    server_code(retype(&db, &table, "bits", "bit(3)").await),
                    "22026"
                );
                ("22P02", "22001")
            }
            Store::MariaDb => {
                assert_eq!(db.type_cast("text", "integer").await.unwrap(), None);
                // Without strict mode MariaDB would store 0 and the first 5
                // characters, with a warning.
                let mode = value(&db, "SELECT @@SESSION.sql_mode").await;
                assert!(mode.contains("STRICT_TRANS_TABLES"), "{mode}");
                ("1292", "1265")
            }
        };
        assert_eq!(
            server_code(retype(&db, &table, "qty", "integer").await),
            bad_number
        );
        assert_eq!(
            server_code(retype(&db, &table, "code", "varchar(5)").await),
            too_long
        );
        assert_eq!(
            rows(&db, &table, &["id", "qty", "code", "bits"]).await,
            before,
            "nothing was converted or cut"
        );

        db.execute(&format!("UPDATE {t} SET qty = '7' WHERE id = 2"))
            .await
            .unwrap();
        let ran = retype(&db, &table, "qty", "integer").await.unwrap();
        let cast = ran.iter().any(|sql| sql.contains("USING \"qty\"::integer"));
        assert_eq!(cast, store == Store::Postgres, "{ran:?}");
        let details = db.describe(&table).await.unwrap();
        assert_eq!(
            find(&details.columns, "qty").column.db_type,
            store.type_name("integer")
        );
        assert_eq!(
            rows(&db, &table, &["id", "qty"]).await,
            [some(&["1", "12"]), some(&["2", "7"])]
        );
    })
    .await;
}

/// A column keeps its default when its values need a cast to the new type,
/// and one that does not fit the type stops the change.
#[tokio::test]
async fn postgres_a_type_change_converts_the_default() {
    let store = Store::Postgres;
    let table = store.table(&unique("f14_default"));
    let mood = unique("f14_mood");
    with_scratch(store, vec![table.clone()], move |db| async move {
        let t = db.dialect().quote_table(&table);
        for sql in [
            format!("CREATE TYPE {mood} AS ENUM ('old', 'new')"),
            format!(
                "CREATE TABLE {t} (id integer, status text DEFAULT 'new', qty text DEFAULT '0', \
                 flag integer DEFAULT 0, part text DEFAULT lower('NEW'), word text DEFAULT 'new')"
            ),
            format!("INSERT INTO {t} (id, word) VALUES (1, '5')"),
        ] {
            db.execute(&sql).await.unwrap();
        }
        let changed = async |column: &str, to: &str| retype(&db, &table, column, to).await;
        for (column, to) in [
            ("status", mood.as_str()),
            ("qty", "integer"),
            ("flag", "boolean"),
            ("part", &mood),
        ] {
            changed(column, to).await.unwrap();
        }
        assert_eq!(server_code(changed("word", "integer").await), "22P02");
        db.execute(&format!("INSERT INTO {t} (id) VALUES (2)"))
            .await
            .unwrap();
        let after = rows(
            &db,
            &table,
            &["id", "status", "qty", "flag", "part", "word"],
        )
        .await;
        let details = db.describe(&table).await.unwrap();
        db.execute(&format!("DROP TABLE {t}; DROP TYPE {mood}"))
            .await
            .unwrap();
        assert_eq!(
            after,
            [
                some(&["1", "new", "0", "f", "new", "5"]),
                some(&["2", "new", "0", "f", "new", "new"])
            ]
        );
        assert_eq!(
            find(&details.columns, "status").default,
            Some(ColumnDefault::Expression(format!("'new'::{mood}")))
        );
    })
    .await;
}

/// The text of the first value `sql` returns.
async fn value(db: &Arc<dyn SqlDriver>, sql: &str) -> String {
    let outcomes = db.execute(sql).await.unwrap();
    let Some(Outcome::Rows(set)) = outcomes.first() else {
        panic!("no rows from {sql}: {outcomes:?}");
    };
    match &set.rows().next().unwrap()[0] {
        Cell::Text(text) => text.clone(),
        other => panic!("no text from {sql}: {other:?}"),
    }
}

/// A change that waits for a table another session holds stops after
/// `DDL_LOCK_TIMEOUT`: while it waits for its exclusive lock, every later
/// read of the table queues behind it. The session's own timeout is left as
/// it was, and the change goes through once the table is free.
async fn a_change_waiting_on_a_held_lock_gives_up(store: Store) {
    let table = store.table(&unique("p11c_lock"));
    with_scratch(store, vec![table.clone()], move |db| async move {
        let t = db.dialect().quote_table(&table);
        db.execute(&format!("CREATE TABLE {t} (id integer PRIMARY KEY)"))
            .await
            .unwrap();
        let timeout = match store {
            Store::Postgres => "SHOW lock_timeout",
            Store::MariaDb => "SELECT @@SESSION.lock_wait_timeout",
        };
        let before = value(&db, timeout).await;

        let holder = store.connect().await;
        holder.execute("BEGIN").await.unwrap();
        holder.execute(&format!("SELECT * FROM {t}")).await.unwrap();
        let add = db
            .dialect()
            .schema_change(
                &table,
                &SchemaChange::AddColumn(ColumnDef::new("note", "text")),
            )
            .unwrap();
        let started = Instant::now();
        let waited =
            tokio::time::timeout(DDL_LOCK_TIMEOUT * 6, db.apply_ddl(&add.statements)).await;
        let elapsed = started.elapsed();
        eprintln!("{store:?}: the change gave up after {elapsed:?}");
        assert!(
            matches!(waited, Ok(Err(SqlError::LockTimeout))),
            "{waited:?} after {elapsed:?}"
        );
        assert!(
            elapsed >= DDL_LOCK_TIMEOUT && elapsed < DDL_LOCK_TIMEOUT + Duration::from_secs(2),
            "{elapsed:?}"
        );
        assert_eq!(value(&db, timeout).await, before);

        holder.execute("ROLLBACK").await.unwrap();
        db.apply_ddl(&add.statements).await.unwrap();
        let details = db.describe(&table).await.unwrap();
        find(&details.columns, "note");
    })
    .await;
}

/// One test per check and store, such as `mariadb::create_alter_and_drop_a_table`.
macro_rules! for_each_store {
    ($($check:ident),* $(,)?) => {
        mod postgres {
            $(
                #[tokio::test]
                async fn $check() {
                    super::$check(super::Store::Postgres).await;
                }
            )*
        }

        mod mariadb {
            $(
                #[tokio::test]
                async fn $check() {
                    super::$check(super::Store::MariaDb).await;
                }
            )*
        }
    };
}

for_each_store!(
    create_alter_and_drop_a_table,
    defaults_identity_and_type_change_together,
    foreign_keys_and_indexes_come_and_go,
    a_refused_key_leaves_the_old_one,
    a_changed_rule_keeps_the_name_of_the_key,
    a_changed_key_gets_another_name,
    a_key_moves_to_other_columns_or_stays,
    a_changed_key_and_its_columns_type,
    a_key_to_its_own_table_follows_a_rename,
    a_new_key_waits_for_the_type_behind_a_changed_key,
    a_refused_key_stops_the_deletes_behind_it,
    the_catalog_lists_the_keys_a_foreign_key_can_point_at,
    describe_tells_a_view_from_a_table,
    every_offered_rule_reads_back,
    an_edit_keeps_a_generated_column,
    a_failed_change_set_undoes_what_it_can,
    one_statement_cannot_carry_another,
    rows_without_a_match_are_counted_before_a_key_is_added,
    a_type_change_converts_every_value_or_none,
    a_change_waiting_on_a_held_lock_gives_up,
);
