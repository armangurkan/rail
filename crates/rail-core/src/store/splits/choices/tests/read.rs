//! What the job stores about the mail of one choice.

use crate::error::ErrorClass;
use crate::splits::personalization::{Question, extract};
use crate::store::splits::choices::read::{Reading, read};
use crate::store::splits::personal::bounded_input;
use crate::store::splits::test_support::{fixture, mark_fetched_thread_bodies, persisted_fixture};
use crate::store::splits::thread_ref;
use rusqlite::Connection;
use std::time::Duration;

const ALERT: &str =
    "Production checkout is failing. Requests are timing out. Page the on-call engineer.";

fn read_mail(db: &Connection, question: &str) -> Reading {
    let thread = thread_ref(db, 1).unwrap().unwrap();
    read(db, &thread, &Question::of(question).unwrap()).unwrap()
}

fn mail(body: &str) -> Connection {
    let (db, _) = fixture();
    db.execute(
        "UPDATE messages SET subject='Pager alert',body_text=?1 WHERE thread_id=1",
        [body],
    )
    .unwrap();
    mark_fetched_thread_bodies(&db, 1);
    db
}

#[test]
fn a_mail_that_can_teach_gives_its_words_and_names() {
    let db = mail(ALERT);
    let read = read_mail(&db, "Is this an incident from sender@example.test?");
    assert_eq!(read.reason, None);
    let thread = thread_ref(&db, 1).unwrap().unwrap();
    let input = bounded_input(&db, &thread).unwrap().unwrap().canonical;
    assert_eq!(read.features, Some(extract(&input).unwrap().encode()));
    assert_ne!(read.names, 0);
    assert_eq!(read_mail(&db, "Is this an incident?").names, 0);
}

#[test]
fn a_mail_that_cannot_teach_gives_one_reason() {
    let long = "Checkout is failing. ".repeat(200);
    let more_messages =
        "WITH RECURSIVE n(i) AS (SELECT 100 UNION ALL SELECT i+1 FROM n WHERE i<123)
        INSERT INTO messages(id,account_id,thread_id,remote_id,from_json,to_json,date,
            internal_date,snippet,body_text,body_fetched_at)
        SELECT i,m.account_id,m.thread_id,CAST(i AS TEXT),m.from_json,m.to_json,m.date,
            m.internal_date,m.snippet,m.body_text,1 FROM messages m, n WHERE m.id=1";
    let from_the_owner = r#"UPDATE messages SET from_json='[{"address":"owner1@example.test"}]'"#;
    for (reason, body, change) in [
        ("no_text", ALERT, "UPDATE messages SET body_text=NULL"),
        ("no_text", ALERT, "DELETE FROM split_verified_bodies"),
        ("too_long", long.as_str(), ""),
        ("too_long", ALERT, more_messages),
        ("own_message", ALERT, from_the_owner),
        ("too_short", "ok", "UPDATE messages SET subject='ok'"),
        ("too_short", "", ""),
        (
            "unreadable",
            ALERT,
            "UPDATE messages SET subject=CAST(x'ff' AS TEXT)",
        ),
    ] {
        let db = mail(body);
        db.execute_batch(change).unwrap();
        let read = read_mail(&db, "Is this an incident from sender@example.test?");
        assert_eq!(read.reason, Some(reason));
        assert_eq!((read.names, read.features), (0, None), "{reason}");
    }
}

/// The person can answer a mail, and somebody can answer the person.
#[test]
fn only_the_newest_message_must_come_from_somebody_else() {
    let later = "INSERT INTO messages(id,account_id,thread_id,remote_id,from_json,to_json,date,
            internal_date,snippet,body_text,body_fetched_at)
        SELECT 100,account_id,thread_id,'100',from_json,to_json,date+60,internal_date+60000,
            snippet,body_text,1 FROM messages WHERE id=1";
    let from_the_owner =
        r#"UPDATE messages SET from_json='[{"address":"owner1@example.test"}]' WHERE id=?1"#;
    for (own, reason) in [(1, None), (100, Some("own_message"))] {
        let db = mail(ALERT);
        db.execute(later, []).unwrap();
        mark_fetched_thread_bodies(&db, 1);
        assert_eq!(db.execute(from_the_owner, [own]).unwrap(), 1);
        assert_eq!(read_mail(&db, "Is this an incident?").reason, reason);
    }
}

/// Words alone cannot tell one order from another.
#[test]
fn a_mail_without_a_number_of_the_question_teaches_nothing() {
    let question = "Is this about order 4412?";
    let without = read_mail(&mail(ALERT), question);
    assert_eq!(without.reason, Some("number"));
    assert_eq!((without.names, without.features), (0, None));
    let with = read_mail(&mail(&format!("{ALERT} It is about order 4412.")), question);
    assert_eq!(with.reason, None);
    assert!(with.features.is_some());
}

/// The mail can be read a moment later, so it gets no reason.
#[test]
fn a_busy_store_gives_an_error_and_no_reason() {
    let (dir, db, _) = persisted_fixture();
    let thread = thread_ref(&db, 1).unwrap().unwrap();
    let question = Question::of("Is this an incident?").unwrap();
    db.pragma_update(None, "journal_mode", "DELETE").unwrap();
    db.busy_timeout(Duration::ZERO).unwrap();
    let other = Connection::open(dir.path().join("db")).unwrap();
    other.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let error = read(&db, &thread, &question).map(|_| ()).unwrap_err();
    assert_eq!(error.class(), ErrorClass::Transient);
    other.execute_batch("ROLLBACK").unwrap();
    assert!(read(&db, &thread, &question).is_ok());
}
