//! What the job stores about the mail of one choice.

use crate::error::ErrorClass;
use crate::splits::personalization::{Question, extract};
use crate::store::splits::choices::read::{Reading, read};
use crate::store::splits::personal::bounded_input;
use crate::store::splits::test_support::{fixture, mark_fetched_thread_bodies, persisted_fixture};
use crate::store::splits::thread_ref;
use rusqlite::{Connection, params};
use std::time::Duration;

const ALERT: &str =
    "Production checkout is failing. Requests are timing out. Page the on-call engineer.";

fn read_mail(db: &Connection, question: &str) -> Reading {
    read_for_a_choice(db, question, None)
}

fn read_for_a_choice(db: &Connection, question: &str, at: Option<i64>) -> Reading {
    let thread = thread_ref(db, 1).unwrap().unwrap();
    read(db, &thread, &Question::of(question).unwrap(), at).unwrap()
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

/// Somebody else wrote message 100. It counts for a choice when the provider received it before
/// the choice, or when Rail had stored it. The date in its header is the word of its sender.
#[test]
fn only_mail_that_was_there_counts_for_a_choice() {
    const CHOICE: i64 = 1_700_000_100;
    let (before, after) = (CHOICE - 50, CHOICE + 50);
    for (header, received, stored, counts) in [
        (before, before, Some(before), true),
        (before, before, Some(after), true), // Another sync stored the old mail again.
        (before, before, None, true),
        (before, after, Some(before), true), // The clock of this computer is behind.
        (before, after, Some(after), false),
        (before, after, None, false),
        (0, after, None, false),
        (after, before, None, true),
        (before, CHOICE, None, true),
        (before, CHOICE + 1, Some(CHOICE + 1), false),
        (before, CHOICE + 1, Some(CHOICE), true),
    ] {
        let db = mail(ALERT);
        db.execute(
            "INSERT INTO messages(id,account_id,thread_id,remote_id,subject,from_json,to_json,date,
                internal_date,synced_at,snippet,body_text,body_fetched_at)
             SELECT 100,account_id,thread_id,'100',subject,'[{\"address\":\"other@example.test\"}]',
                to_json,?1,?2*1000,?3,snippet,body_text,1 FROM messages WHERE id=1",
            params![header, received, stored],
        )
        .unwrap();
        mark_fetched_thread_bodies(&db, 1);
        let read = read_for_a_choice(&db, "Incidents from other@example.test", Some(CHOICE));
        assert_eq!(read.reason, None);
        let times = format!("header {header}, received {received}, stored {stored:?}");
        assert_eq!(read.names != 0, counts, "{times}");
    }
}

/// Only a later message is left, or only a draft of the person.
#[test]
fn a_choice_whose_mail_is_gone_teaches_nothing() {
    let later = read_for_a_choice(&mail(ALERT), "Is this an incident?", Some(1));
    let db = mail(ALERT);
    db.execute("UPDATE messages SET is_draft=1 WHERE thread_id=1", [])
        .unwrap();
    for read in [later, read_mail(&db, "Is this an incident?")] {
        assert_eq!(read.reason, Some("no_text"));
        assert_eq!(read.features, None);
    }
}

/// Copies of message 1 with the ids from 100.
fn more_messages(count: i64) -> String {
    format!(
        "WITH RECURSIVE n(i) AS (SELECT 100 UNION ALL SELECT i+1 FROM n WHERE i<99+{count})
        INSERT INTO messages(id,account_id,thread_id,remote_id,from_json,to_json,date,
            internal_date,snippet,body_text,body_fetched_at)
        SELECT i,m.account_id,m.thread_id,CAST(i AS TEXT),m.from_json,m.to_json,m.date,
            m.internal_date,m.snippet,m.body_text,1 FROM messages m, n WHERE m.id=1;"
    )
}

/// Later messages make the conversation longer, but not the mail that the choice is about.
#[test]
fn later_mail_does_not_make_the_mail_of_a_choice_too_long() {
    const CHOICE: i64 = 1_700_000_100;
    let question = "Incidents from sender@example.test";
    let many_recipients = "UPDATE messages SET to_json=json_array(json_object('address',
        hex(zeroblob(9000)))) WHERE id=100;";
    for change in [more_messages(40), more_messages(1) + many_recipients] {
        let db = mail(ALERT);
        let before = read_for_a_choice(&db, question, Some(CHOICE));
        assert!(before.names != 0 && before.features.is_some());
        db.execute_batch(&change).unwrap();
        mark_fetched_thread_bodies(&db, 1);
        assert_eq!(read_mail(&db, question).reason, Some("too_long"));
        for (received, reason) in [(CHOICE, Some("too_long")), (CHOICE + 1, None)] {
            db.execute(
                "UPDATE messages SET date=?1,internal_date=?1*1000 WHERE id>=100",
                [received],
            )
            .unwrap();
            let read = read_for_a_choice(&db, question, Some(CHOICE));
            assert_eq!(read.reason, reason);
            if reason.is_none() {
                assert_eq!(
                    (read.names, &read.features),
                    (before.names, &before.features)
                );
            }
        }
    }
}

#[test]
fn a_mail_that_cannot_teach_gives_one_reason() {
    let long = "Checkout is failing. ".repeat(200);
    let more_messages = more_messages(24);
    let from_the_owner = r#"UPDATE messages SET from_json='[{"address":"owner1@example.test"}]'"#;
    for (reason, body, change) in [
        ("no_text", ALERT, "UPDATE messages SET body_text=NULL"),
        ("no_text", ALERT, "DELETE FROM split_verified_bodies"),
        ("too_long", long.as_str(), ""),
        ("too_long", ALERT, more_messages.as_str()),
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
    let error = read(&db, &thread, &question, None).map(|_| ()).unwrap_err();
    assert_eq!(error.class(), ErrorClass::Transient);
    other.execute_batch("ROLLBACK").unwrap();
    assert!(read(&db, &thread, &question, None).is_ok());
}
