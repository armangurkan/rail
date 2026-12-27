//! The tables of the hint in a question to Jev, in new and in older stores.

use std::path::PathBuf;

use rusqlite::{Connection, ErrorCode, TransactionBehavior};

use super::super::{install_foundation_for_test, install_split_schema, uninstall_split_schema};
use crate::store::Store;
use crate::store::splits::test_support::{dump, persisted_fixture};

const TABLES: [&str; 5] = [
    "split_hint_accounts",
    "split_hint_answers",
    "split_hint_tests",
    "split_hint_uses",
    "split_trainings",
];
const INDEXES: [&str; 7] = [
    "split_hint_answers_by_sender",
    "split_hint_answers_by_split",
    "split_hint_answers_by_time",
    "split_hint_answers_doubted",
    "split_hint_answers_doubted_by_time",
    "split_hint_answers_waiting",
    "split_hint_tests_by_use",
];

/// The tables of the hint and their indexes, as the store holds them.
fn objects(conn: &Connection) -> Vec<String> {
    conn.prepare(
        "SELECT name FROM sqlite_schema
         WHERE name GLOB 'split_hint_*' OR name='split_trainings' ORDER BY name",
    )
    .unwrap()
    .query_map([], |row| row.get(0))
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

fn all() -> Vec<&'static str> {
    let mut names = [&TABLES[..], &INDEXES[..]].concat();
    names.sort_unstable();
    names
}

/// Split storage with rows, as version 1 of the learning loop leaves it.
fn storage_without_hints() -> (tempfile::TempDir, PathBuf) {
    let (dir, conn, _) = persisted_fixture();
    // A child goes before its parent. A table takes its indexes with it.
    conn.execute_batch(
        "DROP TABLE IF EXISTS split_hint_tests;
         DROP TABLE IF EXISTS split_hint_uses;
         DROP TABLE IF EXISTS split_hint_accounts;
         DROP TABLE IF EXISTS split_hint_answers;
         DROP TABLE IF EXISTS split_trainings",
    )
    .unwrap();
    let path = dir.path().join("db");
    (dir, path)
}

/// Rows in each table, for each account, split and conversation of the fixture.
fn storage_with_rows() -> (tempfile::TempDir, Connection) {
    let (dir, conn, _) = persisted_fixture();
    conn.execute_batch(
        "INSERT INTO split_hint_accounts(account_id,consent_version,approved_at)
         SELECT account_id,1,1 FROM split_accounts;
         INSERT INTO split_hint_uses(account_id,split_id,question_hash,state,choices,decided_at)
         SELECT a.account_id,d.id,'q','testing',5,1
         FROM split_hint_accounts a CROSS JOIN split_definitions d;
         INSERT INTO split_hint_tests(thread_id,split_id,account_id,input_hash,direction,choice)
         SELECT t.id,d.id,t.account_id,'h',1,1 FROM threads t CROSS JOIN split_definitions d;
         INSERT INTO split_hint_answers(thread_id,split_id,account_id,sender,direction,arm,form,
             input_hash,question_hash,plain,hinted,answered_at)
         SELECT t.id,d.id,t.account_id,'sender@example.com',1,'hint',1,'h','q',0.1,0.9,1
         FROM threads t CROSS JOIN split_definitions d;
         INSERT INTO split_trainings(account_id,split_id,finished_at,backend,signed_examples,
             milliseconds)
         SELECT a.id,d.id,1,'cpu',6,3 FROM accounts a CROSS JOIN split_definitions d",
    )
    .unwrap();
    (dir, conn)
}

fn count(conn: &Connection, table: &str, condition: &str) -> i64 {
    let sql = format!("SELECT count(*) FROM {table} WHERE {condition}");
    conn.query_row(&sql, [], |row| row.get(0)).unwrap()
}

fn rows_of(conn: &Connection, account: i64) -> [i64; 5] {
    TABLES.map(|table| count(conn, table, &format!("account_id={account}")))
}

#[test]
fn a_store_with_only_the_foundation_gets_the_tables_of_the_hint_with_its_adoption() {
    let profile = tempfile::tempdir().unwrap();
    let path = profile.path().join("mail.sqlite");
    let mut conn = Store::open(&path).unwrap().into_connection();
    for install in [install_foundation_for_test, install_split_schema] {
        assert_eq!(objects(&conn), <[&str; 0]>::default());
        let tx = conn.transaction().unwrap();
        install(&tx).unwrap();
        tx.commit().unwrap();
    }
    assert_eq!(objects(&conn), all());
}

#[test]
fn a_store_without_the_tables_of_the_hint_gets_them_at_the_open() {
    let (_dir, path) = storage_without_hints();
    let older = Connection::open(&path).unwrap();
    assert!(objects(&older).is_empty());
    let before = dump(&older);

    let store = Store::open(&path).unwrap();

    assert_eq!(objects(store.conn()), all());
    let mut after = dump(store.conn());
    after.retain(|(table, _)| !TABLES.contains(&table.as_str()));
    assert_eq!(after, before);
}

#[test]
fn an_open_adds_an_index_of_the_hint_that_is_missing() {
    for missing in INDEXES {
        let (dir, conn, _) = persisted_fixture();
        conn.execute_batch(&format!("DROP INDEX {missing}"))
            .unwrap();
        drop(conn);

        let store = Store::open(&dir.path().join("db")).unwrap();

        assert_eq!(objects(store.conn()), all(), "{missing}");
    }
}

#[test]
fn an_open_with_all_tables_takes_no_write_lock() {
    let (_dir, path) = storage_without_hints();
    drop(Store::open(&path).unwrap());
    let mut other = Connection::open(&path).unwrap();
    let held = other
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();

    let store = Store::open(&path).expect("the store is only read");

    assert_eq!(objects(store.conn()), all());
    assert_eq!(store.conn().total_changes(), 0);
    drop(held);
}

/// The person's mail does not wait for a repair of the split schema.
#[test]
fn a_script_that_sqlite_refuses_adds_nothing_and_mail_opens() {
    for damage in [
        "DROP TABLE split_memberships",
        "CREATE TABLE split_hint_answers (thread_id INTEGER)",
        "CREATE VIEW split_hint_tests AS SELECT 1 state",
    ] {
        let (_dir, path) = storage_without_hints();
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(damage).unwrap();
        let damaged = objects(&conn);
        drop(conn);

        let store = Store::open(&path).unwrap_or_else(|error| panic!("{damage}: {error}"));

        assert_eq!(objects(store.conn()), damaged, "{damage}");
        let removed = store.conn().execute("DELETE FROM message_folders", []);
        assert!(matches!(removed, Ok(1..)), "{damage}: {removed:?}");
    }
}

/// SQLite does not look for the parent of a foreign key when it creates a table. So the tables come
/// also into a store that has lost its consents, and mail must go out of that store as before.
#[test]
fn a_conversation_can_go_from_a_store_that_has_lost_its_consents() {
    let (_dir, path) = storage_without_hints();
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("DROP TABLE split_accounts").unwrap();
    drop(conn);

    let store = Store::open(&path).unwrap();

    assert_eq!(objects(store.conn()), all());
    let threads = count(store.conn(), "threads", "1");
    let removed = store.conn().execute("DELETE FROM threads", []).unwrap();
    assert_eq!(i64::try_from(removed).unwrap(), threads);
    assert!(threads > 0);
}

#[test]
fn the_end_of_the_consent_for_an_account_removes_its_hint() {
    let (_dir, conn) = storage_with_rows();
    let (first, second) = (rows_of(&conn, 1), rows_of(&conn, 2));
    assert!(first.iter().chain(&second).all(|rows| *rows > 0));

    conn.execute("DELETE FROM split_accounts WHERE account_id=1", [])
        .unwrap();

    // The answers stay: Rail reads them to put the plain answers back.
    let [_, answers, _, _, trainings] = first;
    assert_eq!(rows_of(&conn, 1), [0, answers, 0, 0, trainings]);
    assert_eq!(rows_of(&conn, 2), second);
}

#[test]
fn a_removed_account_takes_all_its_hint_rows_with_it() {
    let (_dir, conn) = storage_with_rows();
    let (first, second) = (rows_of(&conn, 1), rows_of(&conn, 2));
    assert!(first.iter().chain(&second).all(|rows| *rows > 0));

    conn.execute("DELETE FROM accounts WHERE id=1", []).unwrap();

    assert_eq!(rows_of(&conn, 1), [0; 5]);
    assert_eq!(rows_of(&conn, 2), second);
}

#[test]
fn a_removed_split_takes_its_hint_rows_with_it() {
    let (_dir, conn) = storage_with_rows();
    let split = "split_id=(SELECT min(id) FROM split_definitions)";
    let id: String = conn
        .query_row("SELECT min(id) FROM split_definitions", [], |row| {
            row.get(0)
        })
        .unwrap();
    let tables = &TABLES[1..];
    assert!(tables.iter().all(|table| count(&conn, table, split) > 0));
    let others: Vec<i64> = tables
        .iter()
        .map(|table| count(&conn, table, &format!("split_id<>'{id}'")))
        .collect();

    conn.execute("DELETE FROM split_definitions WHERE id=?1", [&id])
        .unwrap();

    let left: Vec<i64> = tables
        .iter()
        .map(|table| count(&conn, table, "1"))
        .collect();
    assert_eq!(left, others);
    assert!(others.iter().all(|rows| *rows > 0));
}

#[test]
fn a_removed_conversation_takes_its_hint_rows_with_it() {
    let (_dir, conn) = storage_with_rows();
    let thread: i64 = conn
        .query_row("SELECT min(id) FROM threads", [], |row| row.get(0))
        .unwrap();
    let of = |table: &str| {
        (
            count(&conn, table, &format!("thread_id={thread}")),
            count(&conn, table, &format!("thread_id<>{thread}")),
        )
    };
    let before = ["split_hint_answers", "split_hint_tests"].map(of);
    assert!(before.iter().all(|(own, other)| *own > 0 && *other > 0));

    conn.execute("DELETE FROM threads WHERE id=?1", [thread])
        .unwrap();

    let after = ["split_hint_answers", "split_hint_tests"].map(of);
    assert_eq!(after, before.map(|(_, other)| (0, other)));
}

#[test]
fn removing_split_storage_drops_the_tables_of_the_hint() {
    let mut conn = Store::open_in_memory().unwrap().into_connection();
    let tx = conn.transaction().unwrap();
    install_split_schema(&tx).unwrap();
    assert_eq!(objects(&tx), all());
    uninstall_split_schema(&tx).unwrap();
    assert!(objects(&tx).is_empty());
}

/// Rows that no rule of the hint can read, and the statement that would write each of them.
const REFUSED: [(&str, &str); 16] = [
    (
        "a use in a state that no rule knows",
        "UPDATE split_hint_uses SET state='paused'",
    ),
    (
        "a row of a test in a state that no rule knows",
        "UPDATE split_hint_tests SET state='paused'",
    ),
    (
        "an answer to a kind of question that does not exist",
        "UPDATE split_hint_answers SET arm='guess'",
    ),
    (
        "a habit without a direction",
        "UPDATE split_hint_answers SET direction=0",
    ),
    (
        "an answer that is no probability",
        "UPDATE split_hint_answers SET plain=1.5",
    ),
    (
        "a doubt that names no choice",
        "UPDATE split_hint_answers SET arm='check',doubted=0",
    ),
    (
        "an answer in use that is not there",
        "UPDATE split_hint_answers SET in_use=1,hinted=NULL",
    ),
    (
        "a plain question whose hint is in use",
        "UPDATE split_hint_answers SET in_use=1,arm='plain'",
    ),
    (
        "a doubt about mail that no lesson filed",
        "UPDATE split_hint_answers SET doubted=3",
    ),
    (
        "a doubt that holds and names no lesson",
        "UPDATE split_hint_answers SET arm='check',in_use=1,doubted=NULL",
    ),
    (
        "a question without an answer",
        "UPDATE split_hint_answers SET plain=NULL",
    ),
    (
        "a hint in use without its words",
        "UPDATE split_hint_uses SET state='in_use',model='jev-1.14.0'",
    ),
    (
        "a hint in use without the model of its test",
        "UPDATE split_hint_uses SET state='in_use',form=1",
    ),
    (
        "a model without a name",
        "UPDATE split_hint_uses SET model=''",
    ),
    (
        "a test that ended before all time",
        "UPDATE split_hint_uses SET tested_at=-1",
    ),
    (
        "an account that is half allowed",
        "UPDATE split_hint_accounts SET enabled=2",
    ),
];

#[test]
fn the_store_refuses_a_row_that_no_rule_of_the_hint_can_read() {
    let (_dir, conn) = storage_with_rows();
    for (what, change) in REFUSED {
        let error = conn.execute(change, []).expect_err(what);
        assert_eq!(
            error.sqlite_error_code(),
            Some(ErrorCode::ConstraintViolation),
            "{what}: {error}"
        );
    }
    for whole in [
        "UPDATE split_hint_uses SET state='in_use',form=1,model='jev-1.14.0'",
        "UPDATE split_hint_uses SET state='model_changed',tested_at=0",
    ] {
        assert!(conn.execute(whole, []).unwrap() > 0, "{whole}");
    }
}
