//! The table that holds what Rail read in the mail of each choice, in new and in older stores.

use std::path::PathBuf;

use rusqlite::{Connection, TransactionBehavior};

use super::super::{
    ensure_choice_notes, install_foundation_for_test, install_split_schema, uninstall_split_schema,
};
use crate::store::filter::Filter;
use crate::store::splits::test_support::{dump, persisted_fixture};
use crate::store::view::{AccountFilter, ListQuery, PageAt, Scope};
use crate::store::{Store, StoreError, splits::view};

const NOTES: [&str; 3] = [
    "split_choice_notes",
    "split_choice_notes_by_split",
    "split_memberships_by_lesson",
];

/// The table of notes, its index and the index for what a lesson filed, as the store holds them.
fn notes(conn: &Connection) -> Vec<String> {
    conn.prepare(
        "SELECT name FROM sqlite_schema
         WHERE name GLOB 'split_choice_notes*' OR name='split_memberships_by_lesson'
         ORDER BY name",
    )
    .unwrap()
    .query_map([], |row| row.get(0))
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

/// Split storage with rows, as an earlier Rail leaves it.
fn older_split_storage() -> (tempfile::TempDir, PathBuf) {
    let (dir, conn, _) = persisted_fixture();
    forget_notes(&conn);
    let path = dir.path().join("db");
    (dir, path)
}

fn forget_notes(conn: &Connection) {
    conn.execute_batch(
        "DROP TABLE IF EXISTS split_choice_notes;
         DROP INDEX IF EXISTS split_memberships_by_lesson",
    )
    .unwrap();
}

/// The same storage after some use: Rail keeps the counts of the sidebar beside the splits.
fn older_split_storage_with_counts() -> (tempfile::TempDir, PathBuf) {
    let (dir, path) = older_split_storage();
    let mut store = Store::open(&path).unwrap();
    while store.count_projection_step().unwrap() {}
    assert!(view::count_projection::installed(&store.conn));
    forget_notes(&store.conn);
    drop(store);
    (dir, path)
}

fn install(
    conn: &mut Connection,
    how: fn(&rusqlite::Transaction<'_>) -> Result<(), crate::store::StoreError>,
) {
    let tx = conn.transaction().unwrap();
    how(&tx).unwrap();
    tx.commit().unwrap();
}

#[test]
fn an_open_adds_the_table_of_notes_to_older_split_storage() {
    let (_dir, path) = older_split_storage();
    let older = Connection::open(&path).unwrap();
    assert!(notes(&older).is_empty());
    let before = dump(&older);

    let store = Store::open(&path).unwrap();

    assert_eq!(notes(store.conn()), NOTES);
    let mut after = dump(store.conn());
    after.retain(|(table, _)| table != NOTES[0]);
    assert_eq!(after, before);
}

/// The statements that read an index by its name need it in each store.
#[test]
fn an_open_adds_an_index_that_is_missing_beside_the_table_of_notes() {
    for missing in &NOTES[1..] {
        let (dir, conn, _) = persisted_fixture();
        let path = dir.path().join("db");
        conn.execute_batch(&format!("DROP INDEX {missing}"))
            .unwrap();
        drop(conn);

        let store = Store::open(&path).unwrap();

        assert_eq!(notes(store.conn()), NOTES, "{missing}");
    }
}

/// The person's mail does not wait for a repair. Split sorting reports the damage when it starts.
#[test]
fn a_damaged_split_schema_keeps_split_sorting_off_but_not_mail() {
    let damages = [
        "DROP TABLE split_memberships",
        "DROP TABLE split_memberships; CREATE TABLE split_memberships (thread_id INTEGER)",
    ];
    for storage in [older_split_storage, older_split_storage_with_counts] {
        for damage in damages {
            let (_dir, path) = storage();
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(damage)
                .unwrap_or_else(|error| panic!("{damage}: {error}"));
            drop(conn);

            let mut store = Store::open(&path).unwrap_or_else(|error| panic!("{damage}: {error}"));

            assert!(notes(&store.conn).is_empty(), "{damage}");
            // The daemon's writer does this before it writes mail.
            store.retire_counts_on_writer_start().unwrap();
            let archived = store.conn.execute("DELETE FROM message_folders", []);
            assert!(matches!(archived, Ok(1..)), "{damage}: {archived:?}");
            let started = install_split_schema(&store.conn.transaction().unwrap());
            assert!(
                matches!(started, Err(StoreError::DamagedSplitSchema { .. })),
                "{damage}: {started:?}"
            );
        }
    }
}

/// Rail writes a row for each conversation and split. Only a few of them hold a lesson, and the
/// other ones must not pay for the index.
#[test]
fn the_index_of_the_lessons_leaves_the_other_rows_out() {
    let (_dir, conn, _) = persisted_fixture();
    let partial: bool = conn
        .query_row(
            "SELECT partial FROM pragma_index_list('split_memberships') WHERE name=?1",
            [NOTES[2]],
            |row| row.get(0),
        )
        .unwrap();
    assert!(partial);
}

#[test]
fn a_second_open_writes_nothing_and_waits_for_no_writer() {
    let (_dir, path) = older_split_storage();
    drop(Store::open(&path).unwrap());
    let mut other = Connection::open(&path).unwrap();
    let held = other
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();

    let store = Store::open(&path).expect("the store is only read");

    assert_eq!(notes(store.conn()), NOTES);
    assert_eq!(store.conn().total_changes(), 0);
    drop(held);
}

#[test]
fn a_store_with_only_the_foundation_gets_the_notes_with_its_adoption() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join("mail.sqlite");
    let mut conn = Store::open(&path).unwrap().into_connection();
    install(&mut conn, install_foundation_for_test);
    drop(conn);

    let mut conn = Store::open(&path).unwrap().into_connection();
    assert!(notes(&conn).is_empty());
    install(&mut conn, install_split_schema);
    assert_eq!(notes(&conn), NOTES);
}

#[test]
fn a_new_approval_adds_a_missing_table_of_notes() {
    let (_dir, path) = older_split_storage();
    let mut conn = Connection::open(&path).unwrap();
    install(&mut conn, install_split_schema);
    assert_eq!(notes(&conn), NOTES);
}

#[test]
fn a_mail_store_without_splits_stays_without_the_table() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join("mail.sqlite");
    assert!(notes(Store::open(&path).unwrap().conn()).is_empty());
    let mut other = Connection::open(&path).unwrap();
    let held = other
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();

    let store = Store::open(&path).expect("the store is only read");

    assert!(notes(store.conn()).is_empty());
    drop(held);
}

/// Another process can remove split storage between the check of the open and the write.
#[test]
fn the_table_is_not_added_after_split_storage_is_gone() {
    let mut conn = Store::open_in_memory().unwrap().into_connection();
    install(&mut conn, install_split_schema);
    install(&mut conn, uninstall_split_schema);
    ensure_choice_notes(&mut conn).unwrap();
    assert!(notes(&conn).is_empty());
    install(&mut conn, install_split_schema);
    assert_eq!(notes(&conn), NOTES);
}

#[test]
fn removing_split_storage_drops_the_notes() {
    let mut conn = Store::open_in_memory().unwrap().into_connection();
    install(&mut conn, install_split_schema);
    assert_eq!(notes(&conn), NOTES);
    install(&mut conn, uninstall_split_schema);
    assert!(notes(&conn).is_empty());
}

#[test]
fn a_reader_opens_split_storage_without_the_notes() {
    let (_dir, path) = older_split_storage();
    let reader = Store::open_reader(&path).unwrap();
    assert!(notes(reader.conn()).is_empty());
    let accounts = vec![1, 2];
    let counts = view::counts(reader.conn(), &accounts).unwrap();
    assert_eq!(counts.splits.len(), 2);
    let split_id = *counts.splits.keys().next().unwrap();
    for scope in [
        Scope::Unsorted {
            accounts: accounts.clone(),
        },
        Scope::Split { accounts, split_id },
    ] {
        let query = ListQuery {
            scope,
            filter: Filter::default(),
            saved: None,
            account: AccountFilter::Any,
            utc_offset: 0,
        };
        reader.thread_page(&query, PageAt::First).unwrap();
    }
}
