//! A hint is optional: a fault in the work for hints stops the hints, never the sorting of mail.

use super::*;
use crate::ops::splits::SplitPauseReason;
use crate::test_support::logged;

/// The store refuses this change from now on.
fn refuse(fixture: &Fixture, change: &str) {
    let refusal =
        format!("CREATE TRIGGER refused BEFORE {change} BEGIN SELECT RAISE(ABORT,'refused'); END");
    connection(fixture).execute_batch(&refusal).unwrap();
}

/// The store takes the change again.
fn accept(fixture: &Fixture) {
    let end = "DROP TRIGGER refused";
    connection(fixture).execute_batch(end).unwrap();
}

/// New mail comes, and Jev answers it.
async fn new_mail_is_sorted(fixture: &mut Fixture, id: i64) {
    incident_arrives(fixture, id, 1, 0).await;
    fixture.service.wake().await.unwrap();
    let mail = fixture.call().await;
    assert!(mail.request.hinted.is_empty(), "this is no test");
    assert!(mail.complete());
    let has_answer = move |conn: &Connection| {
        let answer = "SELECT EXISTS(SELECT 1 FROM split_predictions WHERE thread_id=?1)";
        conn.query_row(answer, [id], |row| row.get(0)).unwrap()
    };
    fixture.until(has_answer).await;
    let reason = fixture.service.subscribe_status().borrow().pause_reason;
    assert_ne!(reason, Some(SplitPauseReason::StorageFailed));
}

/// The last look failed, so nothing is tried until something changes. The log has one line.
#[test]
fn a_refused_step_is_tried_again_after_a_change() {
    let ((), log) = logged(async {
        let fixture = answers_of_an_ended_hint().await;
        refuse(&fixture, "UPDATE ON split_hint_answers");
        for _ in 0..3 {
            fixture.service.wake().await.unwrap();
        }
        accept(&fixture);
        fixture.service.wake().await.unwrap();
        assert_eq!(
            deciding(&fixture),
            [6, 0],
            "nothing changed since the fault"
        );
        change(&fixture, |_| ());
        does_every_step_after_one_wake(&fixture).await;
        fixture.shutdown().await;
    });
    let lines: Vec<_> = log
        .lines()
        .filter(|line| line.contains("a step for hints failed"))
        .collect();
    assert_eq!(lines.len(), 1, "{log}");
    assert!(lines[0].contains("Permanent"), "{log}");
}

#[tokio::test]
async fn a_refused_step_leaves_new_mail_alone() {
    let mut fixture = answers_of_an_ended_hint().await;
    fixture.evaluator.immediate.store(false, Ordering::SeqCst);
    refuse(&fixture, "UPDATE ON split_hint_answers");
    fixture.service.wake().await.unwrap();
    new_mail_is_sorted(&mut fixture, 13).await;
    assert_eq!(deciding(&fixture), [6, 0]);
    fixture.shutdown().await;
}

/// Another program holds the store for longer than Rail waits. That passes, so the next look tries
/// again.
#[tokio::test]
async fn a_step_that_met_a_busy_store_is_tried_again_at_the_next_look() {
    let fixture = answers_of_an_ended_hint().await;
    let other = connection(&fixture);
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    fixture.service.wake().await.unwrap();
    other.execute_batch("ROLLBACK").unwrap();
    assert_eq!(deciding(&fixture), [6, 0]);
    does_every_step_after_one_wake(&fixture).await;
    fixture.shutdown().await;
}

/// The test goes on without this mail. The store can have the same fault, so the log names it.
#[test]
fn a_filed_conversation_that_cannot_be_read_is_in_the_log() {
    let ((), log) = logged(async {
        let (fixture, split) = filed(&[1, 3]).await;
        make_unreadable(&fixture, 1);
        start_test(&fixture, split, &[(1, 0), (3, TOMORROW)]);
        fixture.service.wake().await.unwrap();
        fixture.until(|conn| row(conn, 1).0 == "failed").await;
        fixture.shutdown().await;
    });
    let lines: Vec<_> = log
        .lines()
        .filter(|line| line.contains("a filed conversation cannot be read"))
        .collect();
    assert_eq!(lines.len(), 1, "{log}");
    assert!(lines[0].contains("Permanent"), "{log}");
}

/// After this time the claim of a request ended, and each row can be asked again.
const LATER: i64 = NOW + 2 * 60 * 60;

#[tokio::test]
async fn a_test_that_cannot_be_sent_leaves_new_mail_alone() {
    let (mut fixture, split) = filed(&[1, 3]).await;
    start_test(&fixture, split, &[(1, 0), (3, TOMORROW)]);
    refuse(&fixture, "UPDATE OF tries ON split_hint_tests");
    fixture.no_call().await;
    new_mail_is_sorted(&mut fixture, 5).await;
    accept(&fixture);
    fixture.clock.set(LATER);
    change(&fixture, |_| ());
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    assert!(is_test(&test, split));
    assert!(test.complete());
    fixture.until(|conn| answered(conn, 1)).await;
    fixture.shutdown().await;
}

/// The answer is lost. Rail asks again, but not before something changes.
#[tokio::test]
async fn a_test_answer_that_the_store_refuses_leaves_new_mail_alone() {
    let (mut fixture, split) = filed(&[1, 3]).await;
    start_test(&fixture, split, &[(1, 0), (3, TOMORROW)]);
    refuse(
        &fixture,
        "UPDATE OF state ON split_hint_tests WHEN NEW.state='answered'",
    );
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    assert!(is_test(&test, split));
    assert!(test.complete());
    fixture.no_call().await;
    accept(&fixture);
    fixture.clock.set(LATER);
    fixture.no_call().await;
    new_mail_is_sorted(&mut fixture, 5).await;
    let test = fixture.call().await;
    assert!(is_test(&test, split));
    assert!(test.complete());
    fixture.until(|conn| answered(conn, 1)).await;
    fixture.shutdown().await;
}
