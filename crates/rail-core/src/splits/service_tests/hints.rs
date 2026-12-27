//! Mail that a lesson filed goes to Jev with a hint, while a hint is in use. And a hint is tested
//! with mail that the person filed, while no new mail waits.

use std::sync::atomic::Ordering;

use rusqlite::{Connection, params};
use uuid::Uuid;

use super::withdrawn::{connection, filed_locally, incident_arrives, teach};
use crate::splits::hosted_consent::HINT_CONSENT_VERSION;
use crate::splits::service_test_support::{Call, Fixture, NOW, seed};
use crate::splits::{HintForm, RuleDecision, SplitId, question_id};
use crate::store::splits::{DirtyReason, SplitWrite};

/// Jev answered all mail, two lessons file the incidents of one sender into the first split, and
/// the person agreed to the hint that is in use there.
async fn lessons_and_hint() -> (Fixture, SplitId) {
    let fixture = Fixture::new(1, 0);
    let split = fixture.snapshot.definitions[0].id;
    fixture.evaluator.immediate.store(true, Ordering::SeqCst);
    fixture.enable().await;
    for id in [5, 7] {
        incident_arrives(&fixture, id, 1, 0).await;
        teach(&fixture, split, id, RuleDecision::Include, false).await;
    }
    fixture.service.wake().await.unwrap();
    all_answered(&fixture).await;
    fixture.evaluator.immediate.store(false, Ordering::SeqCst);
    hint(&fixture, split, "in_use", Some(1));
    (fixture, split)
}

async fn all_answered(fixture: &Fixture) {
    let is_answered = |conn: &Connection| {
        let waits = "SELECT EXISTS(SELECT 1 FROM split_jobs WHERE suspended=0)";
        !conn
            .query_row(waits, [], |row| row.get::<_, bool>(0))
            .unwrap()
    };
    fixture.until(is_answered).await;
}

/// The person agreed to hints for account 1, and the hint of this split is in this state.
fn hint(fixture: &Fixture, split: SplitId, state: &str, form: Option<i64>) {
    let sql = connection(fixture);
    sql.execute(
        "INSERT INTO split_hint_accounts(account_id,consent_version,approved_at) VALUES(1,?1,?2)",
        params![HINT_CONSENT_VERSION, NOW - 100],
    )
    .unwrap();
    sql.execute(
        "INSERT INTO split_hint_uses
            (account_id,split_id,question_hash,state,form,choices,decided_at,model)
         SELECT 1,id,question_hash,?2,?3,5,?4,?5 FROM split_definitions WHERE id=?1",
        params![
            split.to_string(),
            state,
            form,
            NOW - 50,
            form.map(|_| "jev-1.14.0")
        ],
    )
    .unwrap();
}

/// Jev answered all mail, and then these conversations of account 1 left the Inbox.
async fn filed(ids: &[i64]) -> (Fixture, SplitId) {
    let fixture = Fixture::new(*ids.last().unwrap(), 0);
    fixture.evaluator.immediate.store(true, Ordering::SeqCst);
    fixture.enable().await;
    all_answered(&fixture).await;
    fixture.evaluator.immediate.store(false, Ordering::SeqCst);
    let sql = connection(&fixture);
    for id in ids {
        sql.execute(LEAVES_THE_INBOX, [id]).unwrap();
    }
    let left = SplitWrite::MarkDirty {
        threads: ids.to_vec(),
        reason: DirtyReason::Eligibility,
    };
    fixture.writer.split_at(left, NOW).await.unwrap();
    let split = fixture.snapshot.definitions[0].id;
    (fixture, split)
}

const LEAVES_THE_INBOX: &str = "DELETE FROM message_folders WHERE message_id=?1";

/// The split tests its hint with these conversations.
fn start_test(fixture: &Fixture, split: SplitId, ids: &[i64]) {
    let sql = connection(fixture);
    for id in ids {
        let row = "INSERT INTO split_hint_tests
                (thread_id,split_id,account_id,input_hash,direction,choice)
            SELECT thread_id,?2,1,coalesce(input_hash,'none'),1,1
            FROM split_thread_state WHERE thread_id=?1";
        let added = sql.execute(row, params![id, split.to_string()]);
        assert_eq!(added.unwrap(), 1);
    }
}

/// The state of this row, and the answers without a hint, with the soft one and with the firm one.
type Row = (String, Option<f64>, Option<f64>, Option<f64>);

fn row(conn: &Connection, id: i64) -> Row {
    let answers = "SELECT state,plain,soft,firm FROM split_hint_tests WHERE thread_id=?1";
    let columns =
        |row: &rusqlite::Row<'_>| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?));
    conn.query_row(answers, [id], columns).unwrap()
}

fn answered(conn: &Connection, id: i64) -> bool {
    row(conn, id) == ("answered".into(), Some(0.9), Some(0.9), Some(0.9))
}

/// A request of a test asks one split without a hint and with both forms of it.
fn is_test(call: &Call, split: SplitId) -> bool {
    let mut hints = HintForm::ALL.map(|form| question_id(split, form));
    hints.sort_unstable();
    call.request.questions.keys().eq([&split.question_id()])
        && call.request.hinted.keys().eq(hints.iter())
}

#[tokio::test]
async fn split_new_mail_that_a_lesson_filed_goes_to_jev_with_the_hint() {
    let (mut fixture, split) = lessons_and_hint().await;
    incident_arrives(&fixture, 9, 1, 0).await;
    fixture.service.wake().await.unwrap();
    assert!(filed_locally(&fixture, split, 9));
    let call = fixture.call().await;
    assert_eq!(call.request.questions.len(), 2);
    let hint = question_id(split, HintForm::Soft);
    assert_eq!(call.request.hinted.keys().collect::<Vec<_>>(), [&hint]);
    assert!(call.complete());
    fixture
        .until(|conn| {
            conn.query_row(
                "SELECT count(*)=1 FROM split_hint_answers WHERE thread_id=9 AND arm='check'",
                [],
                |row| row.get(0),
            )
            .unwrap()
        })
        .await;
    assert!(
        filed_locally(&fixture, split, 9),
        "the lesson still decides"
    );
    fixture.no_call().await;
    fixture.shutdown().await;
}

#[tokio::test]
async fn new_mail_goes_before_a_test() {
    let (mut fixture, split) = filed(&[1]).await;
    for id in [9, 11, 13] {
        incident_arrives(&fixture, id, 1, 0).await;
    }
    hint(&fixture, split, "testing", None);
    start_test(&fixture, split, &[1]);
    fixture.service.wake().await.unwrap();
    let (first, second) = (fixture.call().await, fixture.call().await);
    fixture.no_call().await;
    assert!(first.request.hinted.is_empty() && first.complete());
    let third = fixture.call().await;
    assert!(third.request.hinted.is_empty(), "the last new mail");
    fixture.no_call().await;
    assert!(second.request.hinted.is_empty() && second.complete());
    let test = fixture.call().await;
    assert!(is_test(&test, split));
    assert!(third.complete() && test.complete());
    fixture.until(|conn| answered(conn, 1)).await;
    fixture.shutdown().await;
}

#[tokio::test]
async fn a_test_runs_when_nothing_waits() {
    let filing = |conn: &Connection| -> String {
        let rows = "SELECT group_concat(split_id||kind||source||coalesce(probability,'-'),' ')
            FROM (SELECT * FROM split_memberships WHERE thread_id=1 ORDER BY split_id)";
        conn.query_row(rows, [], |row| row.get(0)).unwrap()
    };
    let (mut fixture, split) = filed(&[1]).await;
    let before = fixture.read(filing);
    hint(&fixture, split, "testing", None);
    start_test(&fixture, split, &[1]);
    let (_, requests) = fixture.dispatch_counts();
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    assert!(is_test(&test, split));
    assert!(!test.request.collect_mail_evidence);
    assert_eq!(fixture.dispatch_counts().1, requests + 1);
    assert!(test.complete());
    fixture.until(|conn| answered(conn, 1)).await;
    fixture.no_call().await;
    assert_eq!(fixture.read(filing), before, "a test files no mail");
    fixture.shutdown().await;
}

#[tokio::test]
async fn a_running_test_leaves_a_slot_for_new_mail() {
    let (mut fixture, split) = filed(&[1, 3]).await;
    hint(&fixture, split, "testing", None);
    start_test(&fixture, split, &[1, 3]);
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    assert!(is_test(&test, split));
    fixture.no_call().await;
    incident_arrives(&fixture, 9, 1, 0).await;
    fixture.service.wake().await.unwrap();
    let mail = fixture.call().await;
    assert!(mail.request.hinted.is_empty());
    assert!(test.complete());
    let next = fixture.call().await;
    assert!(is_test(&next, split));
    assert!(mail.complete() && next.complete());
    fixture
        .until(|conn| answered(conn, 1) && answered(conn, 3))
        .await;
    fixture.shutdown().await;
}

fn make_unreadable(fixture: &Fixture, id: i64) {
    let broken = "UPDATE messages SET subject=CAST(x'ff' AS TEXT) WHERE thread_id=?1";
    connection(fixture).execute(broken, [id]).unwrap();
}

#[tokio::test]
async fn a_conversation_that_cannot_be_read_fails_and_the_next_one_is_asked() {
    let (mut fixture, split) = filed(&[1, 3]).await;
    make_unreadable(&fixture, 1);
    hint(&fixture, split, "testing", None);
    start_test(&fixture, split, &[1, 3]);
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    assert!(is_test(&test, split));
    let failed = ("failed".into(), None, None, None);
    assert_eq!(fixture.read(|conn| row(conn, 1)), failed);
    assert!(test.complete());
    fixture.until(|conn| answered(conn, 3)).await;
    fixture.shutdown().await;
}

/// One look tries only some conversations. When their rows end, the next look comes at once.
#[tokio::test]
async fn many_conversations_that_cannot_be_read_do_not_stop_a_test() {
    let (mut fixture, split) = filed(&[1]).await;
    let broken: Vec<_> = (101..=117).collect();
    let sql = connection(&fixture);
    // They were in the Inbox once, so Rail knows them.
    let known = "INSERT INTO split_thread_state(thread_id,incarnation) VALUES(?1,?2)";
    for id in &broken {
        seed(&sql, 1, *id);
        sql.execute(LEAVES_THE_INBOX, [id]).unwrap();
        sql.execute(known, params![id, Uuid::new_v4().to_string()])
            .unwrap();
        make_unreadable(&fixture, *id);
    }
    hint(&fixture, split, "testing", None);
    start_test(&fixture, split, &broken);
    start_test(&fixture, split, &[1]);
    let last = "UPDATE split_hint_tests SET next_at=1 WHERE thread_id=1";
    sql.execute(last, []).unwrap();
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    assert!(is_test(&test, split));
    assert!(test.complete());
    fixture.until(|conn| answered(conn, 1)).await;
    let failed = "SELECT count(*) FROM split_hint_tests WHERE state='failed'";
    assert_eq!(fixture.scalar(failed), 17);
    fixture.shutdown().await;
}
