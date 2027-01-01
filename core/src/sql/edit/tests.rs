use super::*;
use crate::sql::Param;

/// `items (id, name, note)` with primary key `id`.
fn edits() -> Edits {
    Edits::new(
        vec!["id".into(), "name".into(), "note".into()],
        &["id".into()],
    )
    .unwrap()
}

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

fn row(id: &str, name: &str, note: Option<&str>) -> Vec<Cell> {
    vec![text(id), text(name), note.map_or(Cell::Null, text)]
}

fn key(id: &str) -> RowKey {
    RowKey::new(vec![("id".into(), id.into())]).unwrap()
}

fn table() -> TableRef {
    TableRef::new("public", "items")
}

/// The SQL and parameters of each statement, for Postgres.
fn sql(edits: &Edits) -> Vec<(String, Vec<Param>)> {
    edits
        .statements(Dialect::Postgres, &table())
        .into_iter()
        .map(|(_, statement)| (statement.sql, statement.params))
        .collect()
}

fn statement(sql: &str, params: &[&str]) -> (String, Vec<Param>) {
    (
        sql.to_string(),
        params.iter().map(|param| Param::from(*param)).collect(),
    )
}

#[test]
fn a_table_without_a_primary_key_is_read_only() {
    assert!(Edits::new(vec!["a".into()], &[]).is_none());
    assert!(Edits::new(vec!["a".into()], &["missing".into()]).is_none());
}

#[test]
fn null_and_empty_text_are_different_edits() {
    let mut edits = edits();
    let alpha = row("1", "alpha", Some("first"));
    assert!(edits.set(&alpha, 2, Value::Null));
    let beta = row("2", "beta", None);
    assert!(edits.set(&beta, 2, Value::Text(String::new())));
    assert_eq!(edits.len(), 2);
    assert_eq!(
        sql(&edits),
        [
            statement(
                r#"UPDATE "public"."items" SET "note" = NULL WHERE "id" = $1"#,
                &["1"]
            ),
            statement(
                r#"UPDATE "public"."items" SET "note" = $1 WHERE "id" = $2"#,
                &["", "2"]
            ),
        ]
    );
}

#[test]
fn an_edit_back_to_the_value_the_row_had_is_no_change() {
    let mut edits = edits();
    let alpha = row("1", "alpha", None);
    edits.set(&alpha, 1, Value::Text("renamed".into()));
    edits.set(&alpha, 1, Value::Text("renamed again".into()));
    assert_eq!(
        edits.row(&alpha).unwrap().value(1),
        Some(&Value::Text("renamed again".into()))
    );
    edits.set(&alpha, 1, Value::Text("alpha".into()));
    assert!(edits.is_empty());
    // NULL over NULL changes nothing either; the empty string does.
    edits.set(&alpha, 2, Value::Null);
    assert!(edits.is_empty());
    edits.set(&alpha, 2, Value::Text(String::new()));
    assert_eq!(edits.len(), 1);
}

#[test]
fn edits_follow_their_row_by_key_wherever_it_shows() {
    let mut edits = edits();
    // Row 2 of a page, before a reload.
    edits.set(&row("7", "seven", None), 1, Value::Text("SEVEN".into()));
    // After a sort the same row is the first of another page, and the cells
    // were read again.
    let reloaded = row("7", "seven", None);
    let edit = edits.row(&reloaded).expect("the edit finds its row by key");
    assert_eq!(edit.value(1), Some(&Value::Text("SEVEN".into())));
    assert_eq!(edit.value(2), None);
    assert!(edits.row(&row("8", "seven", None)).is_none());
    assert!(edits.row(&row("70", "seven", None)).is_none());
}

#[test]
fn a_row_without_a_text_key_cannot_be_edited() {
    let mut edits = edits();
    let keyless = vec![Cell::Null, text("x"), Cell::Null];
    assert!(!edits.set(&keyless, 1, Value::Text("y".into())));
    assert!(!edits.set_deleted(&keyless, true));
    assert!(edits.is_empty());
}

#[test]
fn a_delete_wins_over_edits_and_undo_brings_them_back() {
    let mut edits = edits();
    let alpha = row("1", "alpha", None);
    edits.set(&alpha, 1, Value::Text("renamed".into()));
    edits.set_deleted(&alpha, true);
    assert_eq!(edits.len(), 1);
    assert_eq!(edits.deletes(), 1);
    assert_eq!(
        sql(&edits),
        [statement(
            r#"DELETE FROM "public"."items" WHERE "id" = $1"#,
            &["1"]
        )]
    );

    edits.undo(&Target::Row(key("1")));
    assert_eq!(edits.deletes(), 0);
    assert_eq!(
        sql(&edits),
        [statement(
            r#"UPDATE "public"."items" SET "name" = $1 WHERE "id" = $2"#,
            &["renamed", "1"]
        )]
    );
    edits.undo(&Target::Row(key("1")));
    assert!(edits.is_empty());

    // A delete mark taken back on a row without edits leaves nothing.
    edits.set_deleted(&alpha, true);
    edits.set_deleted(&alpha, false);
    assert!(edits.is_empty());
}

#[test]
fn reverting_a_cell_keeps_the_other_edits_of_its_row() {
    let mut edits = edits();
    let alpha = row("1", "alpha", Some("first"));
    edits.set(&alpha, 1, Value::Text("renamed".into()));
    edits.set(&alpha, 2, Value::Null);
    edits.revert(&alpha, 1);
    assert_eq!(edits.row(&alpha).unwrap().after, [(2, Value::Null)]);
    edits.revert(&alpha, 2);
    assert!(edits.is_empty());
}

#[test]
fn new_rows_leave_unset_columns_to_their_default() {
    let mut edits = edits();
    let empty = edits.add_draft();
    let named = edits.add_draft();
    edits.set_draft(named, 1, Some(Value::Text("delta".into())));
    edits.set_draft(named, 2, Some(Value::Null));
    assert_eq!(edits.drafts().count(), 2);
    assert_eq!(
        sql(&edits),
        [
            statement(r#"INSERT INTO "public"."items" DEFAULT VALUES"#, &[]),
            statement(
                r#"INSERT INTO "public"."items" ("name", "note") VALUES ($1, NULL)"#,
                &["delta"]
            ),
        ]
    );

    // Back to the default, then the whole row goes.
    edits.set_draft(named, 2, None);
    assert_eq!(edits.draft(named).unwrap().values[2], None);
    edits.undo(&Target::Draft(empty));
    assert_eq!(
        edits.drafts().map(|draft| draft.id).collect::<Vec<_>>(),
        [named]
    );
    edits.undo(&Target::Draft(named));
    assert!(edits.is_empty());
}

#[test]
fn changes_run_in_the_order_the_user_first_made_them() {
    let mut edits = edits();
    let alpha = row("1", "alpha", None);
    let beta = row("2", "beta", None);
    edits.set(&alpha, 1, Value::Text("a".into()));
    let draft = edits.add_draft();
    edits.set_deleted(&beta, true);
    // A later edit to the first row keeps its place.
    edits.set(&alpha, 2, Value::Text("note".into()));
    let targets: Vec<_> = edits
        .statements(Dialect::Postgres, &table())
        .into_iter()
        .map(|(target, _)| target)
        .collect();
    assert_eq!(
        targets,
        [
            Target::Row(key("1")),
            Target::Draft(draft),
            Target::Row(key("2"))
        ]
    );
    assert_eq!(
        sql(&edits)[0],
        statement(
            r#"UPDATE "public"."items" SET "name" = $1, "note" = $2 WHERE "id" = $3"#,
            &["a", "note", "1"]
        )
    );
}

#[test]
fn an_applied_change_leaves_the_rest_pending() {
    let mut edits = edits();
    let alpha = row("1", "alpha", None);
    edits.set(&alpha, 1, Value::Text("a".into()));
    edits.set_deleted(&alpha, true);
    edits.add_draft();
    let ran = edits.entries().to_vec();
    edits.applied(&ran[..1]);
    assert!(
        edits.row(&alpha).is_none(),
        "the edits went with the delete"
    );
    assert_eq!(edits.len(), 1);
    edits.applied(&ran[1..]);
    assert!(edits.is_empty());

    edits.set(&alpha, 1, Value::Text("a".into()));
    edits.add_draft();
    edits.clear();
    assert!(edits.is_empty());
}

#[test]
fn a_composite_key_matches_every_key_column() {
    let mut edits = Edits::new(
        vec!["order_id".into(), "line".into(), "qty".into()],
        &["order_id".into(), "line".into()],
    )
    .unwrap();
    let line = vec![text("10"), text("2"), text("5")];
    edits.set(&line, 2, Value::Text("6".into()));
    assert!(edits.row(&[text("10"), text("2"), text("5")]).is_some());
    assert!(edits.row(&[text("10"), text("3"), text("5")]).is_none());
    assert_eq!(
        sql(&edits),
        [statement(
            r#"UPDATE "public"."items" SET "qty" = $1 WHERE "order_id" = $2 AND "line" = $3"#,
            &["6", "10", "2"]
        )]
    );
}

#[test]
fn each_action_is_one_step_that_undo_and_redo_cross() {
    let mut edits = edits();
    let ada = row("1", "ada", None);
    let bob = row("2", "bob", None);
    edits.step("edit name", |edits| {
        edits.set(&ada, 1, Value::Text("Ada".into()))
    });
    edits.step("delete 2 rows", |edits| {
        edits.set_deleted(&ada, true);
        edits.set_deleted(&bob, true);
    });
    let both = sql(&edits);
    assert_eq!(edits.history().undo_label(), Some("delete 2 rows"));

    assert!(edits.undo_step());
    assert_eq!((edits.len(), edits.deletes()), (1, 0));
    assert_eq!(
        edits.row(&ada).and_then(|edit| edit.value(1)),
        Some(&Value::Text("Ada".into()))
    );
    assert!(edits.undo_step());
    assert!(edits.is_empty());
    assert!(!edits.undo_step());

    assert_eq!(edits.history().redo_label(), Some("edit name"));
    assert!(edits.redo_step() && edits.redo_step());
    assert!(!edits.redo_step());
    assert_eq!(sql(&edits), both);
}

#[test]
fn an_action_that_changes_nothing_is_no_step() {
    let mut edits = edits();
    let ada = row("1", "ada", None);
    edits.step("edit name", |edits| {
        edits.set(&ada, 1, Value::Text("ada".into()))
    });
    assert!(edits.history().is_empty());
}

#[test]
fn undo_does_not_bring_back_an_applied_change() {
    let mut edits = edits();
    let ada = row("1", "ada", None);
    edits.step("delete row", |edits| edits.set_deleted(&ada, true));
    let ran = edits.entries().to_vec();
    edits.applied(&ran);
    assert!(!edits.undo_step());
    assert!(edits.is_empty());
}

#[test]
fn a_change_made_while_its_row_is_applied_stays_pending() {
    let mut edits = edits();
    let (ada, bob) = (row("1", "ada", None), row("2", "bob", None));
    let text = |text: &str| Value::Text(text.into());
    edits.set(&ada, 0, text("7"));
    edits.set(&ada, 1, text("first"));
    edits.set(&bob, 1, text("same"));
    let ran = edits.entries().to_vec();
    edits.set(&ada, 1, text("second"));
    edits.set(&ada, 2, text("late"));
    assert_eq!(edits.applied(&ran), 0);
    assert_eq!(
        sql(&edits),
        [statement(
            r#"UPDATE "public"."items" SET "name" = $1, "note" = $2 WHERE "id" = $3"#,
            &["second", "late", "7"]
        )]
    );
    // The row has the name that ran, so typing it takes the edit back.
    let now = row("7", "first", None);
    edits.set(&now, 1, text("first"));
    edits.revert(&now, 2);
    assert!(edits.is_empty());
}

#[test]
fn a_change_to_a_row_that_was_inserted_or_deleted_meanwhile_is_counted() {
    let mut edits = edits();
    let (ada, bob) = (row("1", "ada", None), row("2", "bob", None));
    let (late, same) = (edits.add_draft(), edits.add_draft());
    edits.set_deleted(&ada, true);
    edits.set_deleted(&bob, true);
    let ran = edits.entries().to_vec();
    edits.set_draft(late, 1, Some(Value::Text("late".into())));
    edits.set_draft(same, 1, None);
    edits.set_deleted(&ada, false);
    edits.set(&ada, 1, Value::Text("late".into()));
    assert_eq!(edits.applied(&ran), 2);
    assert!(edits.is_empty());
}

#[test]
fn a_new_row_after_undo_does_not_reuse_an_id() {
    let mut edits = edits();
    let first = edits.step("add row", Edits::add_draft);
    edits.undo_step();
    let second = edits.step("add row", Edits::add_draft);
    assert_ne!(first, second);
}

#[test]
fn a_bulk_step_marks_restores_and_drops_rows_as_one() {
    let mut edits = edits();
    let ada = row("1", "ada", None);
    let bob = row("2", "bob", None);
    edits.step("edit name", |edits| {
        edits.set(&bob, 1, Value::Text("Bob".into()))
    });
    edits.step("delete 2 rows", |edits| {
        for row in [&ada, &bob] {
            edits.set_deleted(row, true);
            // A row that is marked already stays marked.
            edits.set_deleted(row, true);
        }
    });
    assert_eq!((edits.len(), edits.deletes()), (2, 2));
    edits.step("restore 2 rows", |edits| {
        for row in [&ada, &bob] {
            edits.set_deleted(row, false);
        }
    });
    // Ada had no edit of her own, so nothing is left of her.
    assert_eq!((edits.len(), edits.deletes()), (1, 0));
    assert!(edits.row(&ada).is_none());
    assert_eq!(
        edits.row(&bob).and_then(|edit| edit.value(1)),
        Some(&Value::Text("Bob".into()))
    );

    edits.undo_step();
    assert_eq!(edits.deletes(), 2);
    assert!(edits.row(&ada).is_some_and(|edit| edit.deleted));
}

#[test]
fn new_rows_show_at_the_place_they_were_added() {
    let mut edits = edits();
    let end = edits.add_draft_at(Place::End);
    let top = edits.add_draft();
    let last = edits.add_draft_at(Place::End);
    let at = |edits: &Edits, place| -> Vec<DraftId> {
        (0..edits.drafts_at(place))
            .map(|nth| edits.draft_at(place, nth).unwrap().id)
            .collect()
    };
    assert_eq!(at(&edits, Place::Top), [top]);
    assert_eq!(at(&edits, Place::End), [end, last]);
    assert!(edits.draft_at(Place::Top, 1).is_none());

    edits.step("remove 2 new rows", |edits| {
        edits.remove_drafts(&[end, top].into())
    });
    assert_eq!(at(&edits, Place::End), [last]);
    assert_eq!(edits.drafts_at(Place::Top), 0);
    edits.undo_step();
    assert_eq!(at(&edits, Place::End), [end, last]);
}

#[test]
fn keys_that_join_to_the_same_text_stay_apart() {
    let mut edits = Edits::new(
        vec!["a".into(), "b".into(), "c".into()],
        &["a".into(), "b".into()],
    )
    .unwrap();
    edits.set_deleted(&[text("1"), text("23"), Cell::Null], true);
    assert!(edits.row(&[text("12"), text("3"), Cell::Null]).is_none());
    assert!(edits.row(&[text("1"), text("23"), Cell::Null]).is_some());
}

#[test]
fn a_new_row_with_the_key_of_a_deleted_row_goes_after_the_delete() {
    let mut edits = edits();
    let set = |edits: &mut Edits, draft, id: &str| {
        edits.set_draft(draft, 0, Some(Value::Text(id.into())));
    };
    let (first, second) = (edits.add_draft(), edits.add_draft());
    set(&mut edits, first, "1");
    set(&mut edits, second, "9");
    edits.set(&row("2", "bob", None), 1, Value::Text("Bob".into()));
    edits.set_deleted(&row("1", "ada", None), true);
    edits.set_deleted(&row("3", "cy", None), true);
    assert!(edits.is_deleted(&key("1")) && !edits.is_deleted(&key("2")));
    let order: Vec<_> = sql(&edits)
        .into_iter()
        .map(|(sql, params)| (sql[..6].to_string(), params))
        .collect();
    let want = [
        ("INSERT", vec!["9"]),
        ("UPDATE", vec!["Bob", "2"]),
        ("DELETE", vec!["1"]),
        ("INSERT", vec!["1"]),
        ("DELETE", vec!["3"]),
    ];
    let want = want.map(|(sql, params)| {
        let params = params.into_iter().map(Param::from).collect::<Vec<_>>();
        (sql.to_string(), params)
    });
    assert_eq!(order, want);
}

fn shape(columns: &[&str], key: &[&str], moved: &[(&str, Option<&str>)]) -> Shape {
    let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
    Shape {
        columns: names(columns),
        primary_key: names(key),
        moved: moved
            .iter()
            .map(|(was, now)| (was.to_string(), now.map(str::to_owned)))
            .collect(),
    }
}

fn lost(changes: &[Target], columns: &[&str]) -> Lost {
    Lost {
        changes: changes.to_vec(),
        key: false,
        columns: columns.iter().map(|name| name.to_string()).collect(),
    }
}

/// An edit of row 1, a mark on row 2 and a new row.
fn three_changes() -> (Edits, DraftId) {
    let mut edits = edits();
    let alpha = row("1", "alpha", Some("first"));
    edits.set(&alpha, 1, Value::Text("renamed".into()));
    edits.set(&alpha, 2, Value::Null);
    edits.set_deleted(&row("2", "beta", None), true);
    let draft = edits.add_draft();
    edits.set_draft(draft, 2, Some(Value::Text("new".into())));
    (edits, draft)
}

#[test]
fn edits_follow_their_columns_and_key_into_a_changed_table() {
    let (edits, draft) = three_changes();
    let to = shape(
        &["added", "note", "code", "name"],
        &["code"],
        &[("id", Some("code"))],
    );
    let (carried, gone) = edits.carry(&to);
    let (mut carried, carry) = carried.unwrap();
    assert_eq!(gone, lost(&[], &[]));
    assert_eq!(
        sql(&carried),
        [
            statement(
                r#"UPDATE "public"."items" SET "note" = NULL, "name" = $1 WHERE "code" = $2"#,
                &["renamed", "1"],
            ),
            statement(r#"DELETE FROM "public"."items" WHERE "code" = $1"#, &["2"]),
            statement(
                r#"INSERT INTO "public"."items" ("note") VALUES ($1)"#,
                &["new"]
            ),
        ]
    );
    // The same new row: an apply that runs still finds it, and the next one
    // gets another id.
    assert_eq!(
        carry.target(&Target::Draft(draft)),
        Some(Target::Draft(draft))
    );
    assert!(carried.draft(draft).is_some());
    assert_ne!(carried.add_draft(), draft);

    // The row's own value of the added column is the one that counts.
    let now = vec![text("5"), text("first"), text("1"), text("alpha")];
    carried.set(&now, 0, Value::Null);
    let edit = carried.row(&now).unwrap();
    assert_eq!(edit.value(0), Some(&Value::Null));
    assert_eq!(edit.before[0], text("5"));
}

#[test]
fn what_a_changed_table_has_no_place_for_is_counted() {
    let (edits, draft) = three_changes();
    let (alpha, draft) = (Target::Row(key("1")), Target::Draft(draft));
    let both = [alpha.clone(), draft];
    // The mark on row 2 needs no column but the key.
    let to = shape(&["id", "name"], &["id"], &[("note", None)]);
    let (carried, gone) = edits.carry(&to);
    assert_eq!(gone, lost(&both, &["note"]));
    let (carried, _) = carried.unwrap();
    assert_eq!(carried.len(), 3);
    assert_eq!(carried.entries()[0].target(), Target::Row(key("1")));

    // A new column with the name of a deleted or renamed one is another one.
    let again = shape(&["id", "name", "note"], &["id"], &[("note", None)]);
    assert_eq!(edits.carry(&again).1, lost(&both, &["note"]));
    let taken = shape(
        &["id", "note"],
        &["id"],
        &[("note", None), ("name", Some("note"))],
    );
    assert_eq!(edits.carry(&taken).1, lost(&both, &["note"]));

    // Without its old key, a row cannot be found. A new row needs none.
    let other = shape(&["id", "name", "note"], &["name"], &[]);
    let (carried, gone) = edits.carry(&other);
    let rows = [alpha, Target::Row(key("2"))];
    let without_key = |changes| Lost {
        key: true,
        ..lost(changes, &[])
    };
    assert_eq!(gone, without_key(&rows));
    assert_eq!(carried.unwrap().0.len(), 1);
    let none = shape(&["name", "note"], &[], &[("id", None)]);
    let (carried, gone) = edits.carry(&none);
    assert!(carried.is_none());
    assert_eq!(gone, without_key(&[&rows[..], &both[1..]].concat()));
}

#[test]
fn the_parts_of_a_key_may_change_places() {
    let columns = || vec!["a".into(), "b".into(), "note".into()];
    let mut edits = Edits::new(columns(), &["a".into(), "b".into()]).unwrap();
    edits.set_deleted(&[text("1"), text("2"), Cell::Null], true);
    let to = shape(&["a", "b", "note"], &["b", "a"], &[]);
    assert!(!edits.fits(&to));
    let (carried, gone) = edits.carry(&to);
    assert_eq!(gone, Lost::default());
    assert_eq!(
        sql(&carried.unwrap().0),
        [statement(
            r#"DELETE FROM "public"."items" WHERE "b" = $1 AND "a" = $2"#,
            &["2", "1"],
        )]
    );
    assert!(edits.fits(&shape(&["a", "b", "note"], &["a", "b"], &[])));
}
