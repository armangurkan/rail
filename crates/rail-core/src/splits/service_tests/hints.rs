//! Mail that a lesson filed goes to Jev with a hint, while a hint is in use. And a hint is tested
//! with mail that the person filed, while no new mail waits.

use std::sync::atomic::Ordering;
use std::time::Duration;

use rusqlite::{Connection, TransactionBehavior, params};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::closing::{until_a_job_waits, withdraw};
use super::withdrawn::{connection, filed_locally, incident_arrives, teach};
use crate::ops::OpError;
use crate::ops::splits::SplitRouteRequest;
use crate::splits::hosted_consent::HINT_CONSENT_VERSION;
use crate::splits::jev::JevErrorKind;
use crate::splits::service_test_support::{Call, Fixture, NOW, seed};
use crate::splits::{HintForm, ResolutionKind, RuleDecision, SplitId, SplitScope, question_id};
use crate::store::splits::view::resolve_thread;
use crate::store::splits::{self as repository, DirtyReason, SplitWrite};

mod doubts;
mod faults;
mod goes_on;
mod stop;
mod taken_back;
mod turns;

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
    change(&fixture, |conn| {
        agree(conn);
        hint(conn, split, "in_use", Some(1));
    });
    (fixture, split)
}

/// Jev answers at once here, and then one look of the worker takes only some of the mail. At the
/// end the worker rests, so a test can write its mail step by step, and no look sees half of it.
async fn all_answered(fixture: &Fixture) {
    let waiting = "SELECT count(*) FROM split_jobs WHERE suspended=0";
    for _ in 0..20 {
        if fixture.scalar(waiting) == 0 {
            // The last answer asked for one more look. The first wake can go before that look,
            // and the second one comes after it.
            fixture.service.wake().await.unwrap();
            fixture.service.wake().await.unwrap();
            return;
        }
        fixture.service.wake().await.unwrap();
    }
    panic!("some mail still waits for Jev");
}

/// Changes rows for hints like one write of the program: the worker sees all of them together, and
/// the view gets a new revision.
fn change(fixture: &Fixture, write: impl FnOnce(&Connection)) {
    let mut sql = connection(fixture);
    let tx = sql
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    write(&tx);
    let revision = "UPDATE split_runtime SET view_revision=view_revision+1";
    tx.execute(revision, []).unwrap();
    tx.commit().unwrap();
}

/// The person agrees to hints for account 1, and stops them.
const YES: SplitWrite = SplitWrite::AllowHints {
    account_id: 1,
    enabled: true,
};
const STOP: SplitWrite = SplitWrite::StopHints { account_id: 1 };

/// The person agreed some time ago. A test that also needs a hint writes both in one change.
fn agree(conn: &Connection) {
    conn.execute(
        "INSERT INTO split_hint_accounts(account_id,consent_version,approved_at) VALUES(1,?1,?2)",
        params![HINT_CONSENT_VERSION, NOW - 100],
    )
    .unwrap();
}

/// The hint of this split of account 1 is in this state.
fn hint(conn: &Connection, split: SplitId, state: &str, form: Option<i64>) {
    conn.execute(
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

/// The person puts these conversations into this split, or takes them out of it.
async fn choose(fixture: &Fixture, split: SplitId, ids: &[i64], included: bool) {
    let choice = fixture.read(|conn| choice(fixture, conn, split, ids, included));
    fixture.writer.split_at(choice, NOW).await.unwrap();
}

fn choice(
    fixture: &Fixture,
    conn: &Connection,
    split: SplitId,
    ids: &[i64],
    included: bool,
) -> SplitWrite {
    let threads = ids
        .iter()
        .map(|id| repository::thread_ref(conn, *id).unwrap().unwrap());
    let request = SplitRouteRequest {
        threads: threads.collect(),
        source_split_id: (!included).then_some(split),
        destination_split_id: included.then_some(split),
        scope: SplitScope::Conversation,
        expected_revision: fixture.snapshot.revision.clone(),
        expected_rules_revision: repository::runtime(conn).unwrap().rules_revision,
    };
    SplitWrite::Route { request }
}

/// Jev answered all mail. Then the person put these conversations of account 1 into the first
/// split.
async fn chosen(ids: &[i64]) -> (Fixture, SplitId) {
    let fixture = Fixture::new(*ids.last().unwrap(), 0);
    fixture.evaluator.immediate.store(true, Ordering::SeqCst);
    fixture.enable().await;
    all_answered(&fixture).await;
    fixture.evaluator.immediate.store(false, Ordering::SeqCst);
    let split = fixture.snapshot.definitions[0].id;
    choose(&fixture, split, ids, true).await;
    (fixture, split)
}

/// Then these conversations left the Inbox.
async fn filed(ids: &[i64]) -> (Fixture, SplitId) {
    let (fixture, split) = chosen(ids).await;
    leave_the_inbox(&fixture, ids).await;
    (fixture, split)
}

async fn leave_the_inbox(fixture: &Fixture, ids: &[i64]) {
    let sql = connection(fixture);
    for id in ids {
        let leave = "DELETE FROM message_folders WHERE message_id=?1";
        sql.execute(leave, [id]).unwrap();
    }
    let left = SplitWrite::MarkDirty {
        threads: ids.to_vec(),
        reason: DirtyReason::Eligibility,
    };
    fixture.writer.split_at(left, NOW).await.unwrap();
}

/// The split tests its hint with these conversations, which the person put into it. Each can be
/// asked from its time on.
fn start_test(fixture: &Fixture, split: SplitId, conversations: &[(i64, i64)]) {
    change(fixture, |conn| {
        agree(conn);
        hint(conn, split, "testing", None);
        for (id, from) in conversations {
            let row = "INSERT INTO split_hint_tests
                    (thread_id,split_id,account_id,input_hash,direction,choice,next_at)
                SELECT s.thread_id,?2,1,coalesce(s.input_hash,'none'),1,1,?3
                FROM split_thread_state s JOIN split_rules r ON r.thread_id=s.thread_id
                    AND r.split_id=?2 AND r.decision='include'
                WHERE s.thread_id=?1";
            let added = conn.execute(row, params![id, split.to_string(), from]);
            assert_eq!(added.unwrap(), 1, "the person did not file {id}");
        }
    });
}

/// While one conversation rests, a test does not end, and its rows stay.
const TOMORROW: i64 = NOW + 86_400;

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
    let (mut fixture, split) = filed(&[1, 3]).await;
    for id in [9, 11, 13] {
        incident_arrives(&fixture, id, 1, 0).await;
    }
    start_test(&fixture, split, &[(1, 0), (3, TOMORROW)]);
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
    let (mut fixture, split) = filed(&[1, 3]).await;
    let before = fixture.read(filing);
    start_test(&fixture, split, &[(1, 0), (3, TOMORROW)]);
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
    let (mut fixture, split) = filed(&[1, 3, 5]).await;
    start_test(&fixture, split, &[(1, 0), (3, 0), (5, TOMORROW)]);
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

/// New mail comes into the conversation that is being tested. Its job belongs to the mail then, so
/// only the worker knows that the request of the test is still open.
#[tokio::test]
async fn new_mail_in_the_tested_conversation_starts_no_second_test() {
    let (mut fixture, split) = filed(&[1, 3]).await;
    start_test(&fixture, split, &[(1, 0), (3, 0)]);
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    assert!(is_test(&test, split));
    another_message(&fixture, 1).await;
    fixture.no_call().await;
    assert!(test.complete());
    let mail = fixture.call().await;
    assert!(mail.request.hinted.is_empty(), "the new mail goes first");
    let next = fixture.call().await;
    assert!(is_test(&next, split));
    assert_ne!(fixture.read(|conn| row(conn, 1)).0, "answered");
    fixture.shutdown().await;
}

/// The conversation comes back to the Inbox with another text.
async fn another_message(fixture: &Fixture, id: i64) {
    let sql = connection(fixture);
    let back = "UPDATE messages SET body_text='Something else happened' WHERE id=?1";
    sql.execute(back, [id]).unwrap();
    let inbox = "INSERT INTO message_folders(message_id,folder_id) VALUES(?1,1)";
    sql.execute(inbox, [id]).unwrap();
    crate::store::mark_split_fixture_bodies(&sql).unwrap();
    let arrived = SplitWrite::MarkDirty {
        threads: vec![id],
        reason: DirtyReason::Semantic,
    };
    fixture.writer.split_at(arrived, NOW).await.unwrap();
}

/// Each answer ends inside the look that asked for it, and no other wake comes.
#[tokio::test]
async fn a_test_goes_on_when_jev_answers_at_once() {
    let (fixture, split) = filed(&[1, 3, 5, 7]).await;
    start_test(&fixture, split, &[(1, 0), (3, 0), (5, 0), (7, TOMORROW)]);
    fixture.evaluator.immediate.store(true, Ordering::SeqCst);
    fixture.service.wake().await.unwrap();
    fixture
        .until(|conn| [1, 3, 5].iter().all(|id| answered(conn, *id)))
        .await;
    fixture.shutdown().await;
}

/// The answer comes while a look still starts the request for new mail.
#[tokio::test]
async fn a_test_goes_on_when_the_answer_comes_during_a_look() {
    let (mut fixture, split) = filed(&[1, 3, 5]).await;
    start_test(&fixture, split, &[(1, 0), (3, 0), (5, TOMORROW)]);
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    incident_arrives(&fixture, 9, 1, 0).await;
    let (look, release) = held_look(&fixture).await;
    assert!(test.complete());
    release.send(()).unwrap();
    look.await.unwrap().unwrap();
    let mail = fixture.call().await;
    assert!(mail.request.hinted.is_empty());
    let next = fixture.call().await;
    assert!(is_test(&next, split), "it does not wait for the new mail");
    assert!(mail.complete() && next.complete());
    fixture
        .until(|conn| answered(conn, 1) && answered(conn, 3))
        .await;
    fixture.shutdown().await;
}

/// Whoever closes the gate learns that no store job is left, so no look may follow.
#[tokio::test]
async fn an_answer_that_a_stop_takes_in_starts_no_look() {
    let (mut fixture, split) = filed(&[1]).await;
    start_test(&fixture, split, &[(1, 0)]);
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    assert!(test.complete());
    // A look after the first stop would end before the second one.
    fixture.service.close_gate().await.unwrap();
    fixture.service.close_gate().await.unwrap();
    assert!(fixture.read(|conn| answered(conn, 1)));
    assert_eq!(fixture.read(|conn| state(conn, split)), "testing");
    fixture.shutdown().await;
}

/// The same when the gate closes while a look waits for the store.
#[tokio::test]
async fn an_answer_that_a_busy_look_takes_in_after_a_stop_starts_no_look() {
    let (mut fixture, split) = filed(&[1]).await;
    start_test(&fixture, split, &[(1, 0)]);
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    incident_arrives(&fixture, 9, 1, 0).await;
    let store = fixture.writer.hold_the_store().await;
    let service = fixture.service.clone();
    let look = tokio::spawn(async move { service.wake().await });
    until_a_job_waits(&fixture).await;
    assert!(test.complete());
    withdraw(&fixture).await;
    drop(store);
    look.await.unwrap().unwrap();
    fixture.service.close_gate().await.unwrap();
    fixture.service.close_gate().await.unwrap();
    assert_eq!(fixture.read(|conn| state(conn, split)), "testing");
    assert!(fixture.read(|conn| answered(conn, 1)));
    fixture.shutdown().await;
}

fn make_unreadable(fixture: &Fixture, id: i64) {
    let broken = "UPDATE messages SET subject=CAST(x'ff' AS TEXT) WHERE thread_id=?1";
    connection(fixture).execute(broken, [id]).unwrap();
}

#[tokio::test]
async fn a_conversation_that_cannot_be_read_fails_and_the_next_one_is_asked() {
    let (mut fixture, split) = filed(&[1, 3, 5]).await;
    make_unreadable(&fixture, 1);
    start_test(&fixture, split, &[(1, 0), (3, 0), (5, TOMORROW)]);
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
    let (mut fixture, split) = filed(&[1, 3]).await;
    let broken: Vec<_> = (101..=117).collect();
    let sql = connection(&fixture);
    // They were in the Inbox once, so Rail knows them.
    let known = "INSERT INTO split_thread_state(thread_id,incarnation) VALUES(?1,?2)";
    for id in &broken {
        seed(&sql, 1, *id);
        sql.execute(known, params![id, Uuid::new_v4().to_string()])
            .unwrap();
    }
    choose(&fixture, split, &broken, true).await;
    leave_the_inbox(&fixture, &broken).await;
    for id in &broken {
        make_unreadable(&fixture, *id);
    }
    let mut conversations: Vec<_> = broken.iter().map(|id| (*id, 0)).collect();
    conversations.extend([(1, 1), (3, TOMORROW)]);
    start_test(&fixture, split, &conversations);
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    assert!(is_test(&test, split));
    assert!(test.complete());
    fixture.until(|conn| answered(conn, 1)).await;
    let failed = "SELECT count(*) FROM split_hint_tests WHERE state='failed'";
    assert_eq!(fixture.scalar(failed), 17);
    fixture.shutdown().await;
}

/// The state of the hint of this split.
fn state(conn: &Connection, split: SplitId) -> String {
    let state = "SELECT state FROM split_hint_uses WHERE account_id=1 AND split_id=?1";
    conn.query_row(state, [split.to_string()], |row| row.get(0))
        .unwrap()
}

/// How many rows the approvals, the hints, their tests and their answers have.
fn rows(fixture: &Fixture) -> [i64; 4] {
    ["accounts", "uses", "tests", "answers"]
        .map(|table| fixture.scalar(&format!("SELECT count(*) FROM split_hint_{table}")))
}

/// Jev answered all mail, and then the person put five conversations of one sender into the first
/// split. A new question about conversation 21 can get a hint, because of the id of this split.
async fn five_choices() -> (Fixture, SplitId) {
    let mut fixture = Fixture::new(10, 0);
    let split = "10000000-0000-4000-8000-000000000001".parse().unwrap();
    fixture.snapshot.definitions[0].id = split;
    fixture.evaluator.immediate.store(true, Ordering::SeqCst);
    fixture.enable().await;
    all_answered(&fixture).await;
    for id in [1, 3, 5, 7, 9] {
        teach(&fixture, split, id, RuleDecision::Include, false).await;
    }
    fixture.service.wake().await.unwrap();
    all_answered(&fixture).await;
    fixture.evaluator.immediate.store(false, Ordering::SeqCst);
    (fixture, split)
}

#[tokio::test]
async fn without_consent_the_worker_writes_nothing_for_hints() {
    let (mut fixture, split) = five_choices().await;
    fixture.no_call().await;
    assert_eq!(rows(&fixture), [0; 4]);
    fixture.writer.split_at(YES, NOW).await.unwrap();
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    assert!(is_test(&test, split), "the same choices start a test");
    assert!(test.complete());
    fixture.shutdown().await;
}

#[tokio::test]
async fn consent_leads_to_a_test_and_then_to_use() {
    let (mut fixture, split) = five_choices().await;
    fixture.writer.split_at(YES, NOW).await.unwrap();
    fixture.service.wake().await.unwrap();
    for _ in 0..5 {
        let test = fixture.call().await;
        assert!(is_test(&test, split));
        assert!(test.answer(0.2, 0.9));
    }
    fixture.until(|conn| state(conn, split) == "in_use").await;
    incident_arrives(&fixture, 21, 1, 0).await;
    fixture.service.wake().await.unwrap();
    let mail = fixture.call().await;
    let hint = question_id(split, HintForm::Soft);
    assert_eq!(mail.request.hinted.keys().collect::<Vec<_>>(), [&hint]);
    assert!(mail.answer(0.2, 0.9));
    let filed = |conn: &Connection| {
        resolve_thread(conn, 21, &[]).unwrap()[&split].kind == ResolutionKind::Included
    };
    fixture.until(filed).await;
    fixture.shutdown().await;
}

/// The look has no clock of its own: the next change after the day starts the test.
#[tokio::test]
async fn another_model_leads_to_a_test_a_day_after_the_last_one() {
    let (mut fixture, split) = five_choices().await;
    change(&fixture, |conn| {
        agree(conn);
        hint(conn, split, "model_changed", None);
        let tested = "UPDATE split_hint_uses SET tested_at=?1";
        conn.execute(tested, [NOW - 86_400 + 100]).unwrap();
    });
    fixture.no_call().await;
    assert_eq!(state(&connection(&fixture), split), "model_changed");
    fixture.clock.set(NOW + 100);
    change(&fixture, |_| {});
    fixture.service.wake().await.unwrap();
    assert!(is_test(&fixture.call().await, split));
    assert_eq!(state(&connection(&fixture), split), "testing");
    fixture.shutdown().await;
}

#[tokio::test]
async fn a_stop_during_the_test_ends_it() {
    let (mut fixture, split) = five_choices().await;
    fixture.writer.split_at(YES, NOW).await.unwrap();
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    assert!(is_test(&test, split));
    fixture.writer.split_at(STOP, NOW).await.unwrap();
    assert!(test.complete());
    fixture.service.wake().await.unwrap();
    fixture.no_call().await;
    assert_eq!(rows(&fixture), [0; 4]);
    fixture.shutdown().await;
}

/// A look of the worker that waits after Rail counted its next request, and before that leaves.
async fn held_look(fixture: &Fixture) -> (JoinHandle<Result<(), OpError>>, oneshot::Sender<()>) {
    let (reserved, release) = fixture.service.pause_before_admission(0);
    let service = fixture.service.clone();
    let look = tokio::spawn(async move { service.wake().await });
    tokio::time::timeout(Duration::from_secs(3), reserved)
        .await
        .unwrap()
        .unwrap();
    (look, release)
}

/// The person stops the hints after Rail counted the next request, and before it leaves.
async fn change_before_the_request_leaves(fixture: &mut Fixture, change: SplitWrite) {
    let (sent, counted) = fixture.dispatch_counts();
    let (look, release) = held_look(fixture).await;
    assert_eq!(fixture.dispatch_counts(), (sent, counted + 1));
    fixture.writer.split_at(change, NOW).await.unwrap();
    release.send(()).unwrap();
    look.await.unwrap().unwrap();
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (sent, counted + 1));
}

#[tokio::test]
async fn a_stop_before_new_mail_leaves_keeps_the_hint_at_home() {
    let (mut fixture, split) = five_choices().await;
    change(&fixture, |conn| {
        agree(conn);
        hint(conn, split, "in_use", Some(1));
    });
    incident_arrives(&fixture, 21, 1, 0).await;
    change_before_the_request_leaves(&mut fixture, STOP).await;
    fixture.clock.set(NOW + 46);
    let mail = fixture.call().await;
    assert_eq!(mail.request.questions.len(), 2);
    assert!(mail.request.hinted.is_empty(), "the plain questions alone");
    assert!(mail.complete());
    fixture.shutdown().await;
}

#[tokio::test]
async fn a_stop_before_a_test_leaves_keeps_it_at_home() {
    let (mut fixture, split) = filed(&[1]).await;
    start_test(&fixture, split, &[(1, 0)]);
    change_before_the_request_leaves(&mut fixture, STOP).await;
    assert_eq!(rows(&fixture), [0; 4]);
    fixture.clock.set(NOW + 46);
    fixture.no_call().await;
    fixture.shutdown().await;
}

/// The end of the last row starts the next look by itself: no other wake comes.
#[tokio::test]
async fn the_last_row_that_fails_at_the_claim_still_gives_a_result() {
    let (fixture, split) = filed(&[1]).await;
    make_unreadable(&fixture, 1);
    start_test(&fixture, split, &[(1, 0)]);
    fixture.service.wake().await.unwrap();
    fixture.until(|conn| state(conn, split) == "few").await;
    fixture.shutdown().await;
}

#[tokio::test]
async fn the_rest_of_a_row_ends_and_the_test_ends() {
    let (mut fixture, split) = filed(&[1]).await;
    start_test(&fixture, split, &[(1, 0)]);
    fixture.service.wake().await.unwrap();
    assert!(fixture.call().await.fail(JevErrorKind::Transport));
    fixture.clock.set(NOW + 3599);
    fixture.no_call().await;
    assert_eq!(fixture.read(|conn| state(conn, split)), "testing");
    fixture.clock.set(NOW + 3700);
    let again = fixture.call().await;
    assert!(is_test(&again, split));
    assert!(again.complete());
    fixture.until(|conn| state(conn, split) == "few").await;
    fixture.shutdown().await;
}

/// The wait that the provider names counts for every request. It says nothing about the
/// conversation, so the row of the test stays.
#[tokio::test]
async fn a_rate_limit_during_a_test_holds_every_request_and_keeps_the_row() {
    let (mut fixture, split) = filed(&[1]).await;
    start_test(&fixture, split, &[(1, 0)]);
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    assert!(is_test(&test, split));
    assert!(test.rate_limited(Duration::from_secs(7200)));
    fixture
        .status_until(|status| status.next_retry_at == Some(NOW + 7200))
        .await;
    incident_arrives(&fixture, 9, 1, 0).await;
    fixture.clock.set(NOW + 7199);
    fixture.no_call().await;
    fixture.clock.set(NOW + 7200);
    fixture.service.wake().await.unwrap();
    let mail = fixture.call().await;
    assert!(mail.request.hinted.is_empty(), "new mail goes first");
    let again = fixture.call().await;
    assert!(is_test(&again, split));
    assert!(mail.complete() && again.complete());
    fixture.until(|conn| state(conn, split) == "few").await;
    fixture.shutdown().await;
}

/// The hint of the first split ended, but its answers still decide about six conversations of six
/// senders.
async fn answers_of_an_ended_hint() -> Fixture {
    let fixture = Fixture::new(12, 0);
    let split = fixture.snapshot.definitions[0].id;
    fixture.evaluator.immediate.store(true, Ordering::SeqCst);
    fixture.enable().await;
    all_answered(&fixture).await;
    let answers = "INSERT INTO split_hint_answers(thread_id,split_id,account_id,sender,direction,
            arm,form,input_hash,question_hash,plain,hinted,in_use,answered_at)
        SELECT p.thread_id,p.split_id,1,'sender'||p.thread_id,1,'hint',1,p.input_hash,
            p.question_hash,0.2,p.probability,1,?2
        FROM split_predictions p JOIN threads t ON t.id=p.thread_id
        WHERE p.split_id=?1 AND t.account_id=1";
    change(&fixture, |conn| {
        agree(conn);
        hint(conn, split, "taken_back", Some(1));
        let added = conn.execute(answers, params![split.to_string(), NOW - 10]);
        assert_eq!(added.unwrap(), 6);
    });
    fixture
}

/// How many answers with a hint still decide, and how many plain answers decide again.
fn deciding(fixture: &Fixture) -> [i64; 2] {
    [
        "SELECT count(*) FROM split_hint_answers WHERE in_use=1",
        "SELECT count(*) FROM split_predictions WHERE probability=0.2",
    ]
    .map(|count| fixture.scalar(count))
}

/// One look does only some steps, so a choice of the person never waits long. The next look comes
/// by itself.
async fn does_every_step_after_one_wake(fixture: &Fixture) {
    fixture.service.wake().await.unwrap();
    let is_done = |conn: &Connection| {
        let left = "SELECT NOT EXISTS(SELECT 1 FROM split_hint_answers WHERE in_use=1)";
        conn.query_row(left, [], |row| row.get(0)).unwrap()
    };
    fixture.until(is_done).await;
    assert_eq!(deciding(fixture), [0, 6]);
}

#[tokio::test]
async fn the_worker_does_every_step_after_one_wake() {
    let fixture = answers_of_an_ended_hint().await;
    does_every_step_after_one_wake(&fixture).await;
    fixture.shutdown().await;
}

#[tokio::test]
async fn the_worker_looks_for_steps_only_after_a_change() {
    let fixture = answers_of_an_ended_hint().await;
    for _ in 0..4 {
        fixture.service.wake().await.unwrap();
    }
    assert_eq!(deciding(&fixture), [0, 6]);
    let undone = "UPDATE split_hint_answers SET in_use=1 WHERE thread_id=1";
    connection(&fixture).execute(undone, []).unwrap();
    fixture.service.wake().await.unwrap();
    assert_eq!(deciding(&fixture), [1, 6], "nothing told the worker");
    change(&fixture, |_| ());
    fixture.service.wake().await.unwrap();
    assert_eq!(deciding(&fixture), [0, 6]);
    fixture.shutdown().await;
}
