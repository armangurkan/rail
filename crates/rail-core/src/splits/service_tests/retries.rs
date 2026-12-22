use std::sync::atomic::Ordering;
use std::time::Duration;

use rusqlite::Connection;

use crate::ops::splits::SplitPauseReason;
use crate::ops::splits::{SplitTeachApplyRequest, SplitTeachReadRequest};
use crate::splits::jev::JevErrorKind;
use crate::splits::service_test_support::{Fixture, NOW};
use crate::splits::{PreparedInput, ResolutionSource, RuleDecision, SplitId, canonical_input};
use crate::store::splits::{self as repository, DirtyReason, SplitWrite, SplitWriteOutcome};

#[tokio::test]
async fn split_service_retries_are_finite_with_two_then_eight_second_backoff() {
    let mut fixture = Fixture::new(1, 100);
    fixture.enable().await;
    assert!(fixture.call().await.fail(JevErrorKind::Timeout));
    fixture
        .status_until(|s| s.next_retry_at == Some(NOW + 2))
        .await;
    fixture.clock.set(NOW + 1);
    fixture.service.wake().await.unwrap();
    fixture.no_call().await;
    fixture.clock.set(NOW + 2);
    fixture.service.wake().await.unwrap();
    assert!(fixture.call().await.fail(JevErrorKind::Unavailable));
    fixture
        .status_until(|s| s.next_retry_at == Some(NOW + 10))
        .await;
    fixture.clock.set(NOW + 10);
    fixture.service.wake().await.unwrap();
    assert!(fixture.call().await.fail(JevErrorKind::Timeout));
    fixture
        .status_until(|s| s.error_count == 1 && s.next_retry_at.is_none())
        .await;
    fixture.clock.set(NOW + 86400);
    fixture.service.wake().await.unwrap();
    fixture.no_call().await;
    assert_eq!(fixture.evaluator.started.load(Ordering::SeqCst), 3);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_outage_allows_one_recovery_call_across_accounts_and_restart() {
    let mut fixture = Fixture::new(12, 0);
    fixture.enable().await;
    let first = fixture.call().await;
    let already_sent = fixture.call().await;
    assert!(first.fail(JevErrorKind::Transport));
    fixture
        .status_until(|status| {
            status.pause_reason == Some(SplitPauseReason::ProviderUnavailable)
                && status.next_retry_at == Some(NOW + 2)
        })
        .await;
    assert!(already_sent.complete());
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (2, 2));

    fixture.route().await;
    fixture.restart_service().await;
    fixture.no_call().await;
    fixture.clock.set(NOW + 2);
    let probe = fixture.call().await;
    fixture.no_call().await;
    fixture
        .status_until(|status| {
            status.pause_reason == Some(SplitPauseReason::ProviderUnavailable)
                && status.next_retry_at.is_none()
        })
        .await;
    assert!(probe.fail(JevErrorKind::Unavailable));
    fixture.service.wake().await.unwrap();
    fixture.clock.set(NOW + 9);
    fixture.no_call().await;
    fixture.clock.set(NOW + 10);
    let recovered = fixture.call().await;
    fixture.no_call().await;
    assert!(recovered.complete());
    let resumed = (fixture.call().await, fixture.call().await);
    assert_eq!(fixture.dispatch_counts(), (6, 6));
    assert_eq!(fixture.evaluator.maximum.load(Ordering::SeqCst), 2);
    assert_eq!(
        fixture.scalar("SELECT count(*) FROM split_provider_recovery"),
        0
    );
    drop(resumed);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_outage_probe_preserves_an_overlapping_server_deadline() {
    let mut fixture = Fixture::new(8, 0);
    fixture.enable().await;
    let first = fixture.call().await;
    let older = fixture.call().await;
    assert!(first.fail(JevErrorKind::Transport));
    fixture
        .status_until(|s| s.next_retry_at == Some(NOW + 2))
        .await;
    fixture.clock.set(NOW + 2);
    let probe = fixture.call().await;
    assert!(older.fail_after(JevErrorKind::Unavailable, Duration::from_secs(90)));
    fixture
        .status_until(|s| s.next_retry_at == Some(NOW + 92))
        .await;
    assert!(probe.complete());
    fixture.no_call().await;
    fixture.clock.set(NOW + 91);
    fixture.no_call().await;
    fixture.clock.set(NOW + 92);
    let next = fixture.call().await;
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (4, 4));
    assert!(next.complete());
    let resumed = (fixture.call().await, fixture.call().await);
    drop(resumed);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_outage_caps_backoff_and_recovers_an_interrupted_probe() {
    let mut fixture = Fixture::new(24, 0);
    fixture.enable().await;
    let first = fixture.call().await;
    let sibling = fixture.call().await;
    assert!(first.fail(JevErrorKind::Timeout));
    assert!(sibling.fail(JevErrorKind::Timeout));
    let mut now = NOW;
    for delay in [2, 8, 32, 128, 300, 300] {
        let deadline = now + delay;
        fixture
            .status_until(|s| s.next_retry_at == Some(deadline))
            .await;
        fixture.clock.set(deadline - 1);
        fixture.no_call().await;
        fixture.clock.set(deadline);
        let probe = fixture.call().await;
        fixture.no_call().await;
        assert!(probe.fail(JevErrorKind::Unavailable));
        now = deadline;
    }
    fixture
        .status_until(|s| s.next_retry_at == Some(now + 300))
        .await;
    fixture.clock.set(now + 300);
    let interrupted = fixture.call().await;
    fixture.restart_service().await;
    assert!(!interrupted.complete());
    fixture.clock.set(now + 344);
    fixture.no_call().await;
    fixture.clock.set(now + 345);
    let replacement = fixture.call().await;
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (10, 10));
    assert_eq!(
        fixture.scalar("SELECT count(*) FROM split_provider_recovery"),
        1
    );
    assert!(replacement.complete());
    let resumed = (fixture.call().await, fixture.call().await);
    assert_eq!(
        fixture.scalar("SELECT count(*) FROM split_provider_recovery"),
        0
    );
    drop(resumed);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_provider_retry_after_holds_other_threads_across_restart() {
    let mut fixture = Fixture::new(4, 0);
    fixture.enable().await;
    let first = fixture.call().await;
    let second = fixture.call().await;
    assert!(first.rate_limited(Duration::from_secs(9)));
    fixture
        .status_until(|s| {
            s.pause_reason == Some(SplitPauseReason::RateLimited)
                && s.next_retry_at == Some(NOW + 9)
        })
        .await;
    assert!(second.rate_limited(Duration::from_secs(4)));
    fixture
        .until(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM split_jobs WHERE state='retry'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
                == 2
        })
        .await;
    fixture.restart_service().await;
    fixture.clock.set(NOW + 8);
    fixture.no_call().await;
    assert_eq!(
        fixture.scalar("SELECT SUM(requests_started) FROM split_budget"),
        2
    );
    fixture.clock.set(NOW + 9);
    fixture.service.wake().await.unwrap();
    let resumed = fixture.call().await;
    assert!(resumed.complete());
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_retry_after_is_capped_and_never_shortens_backoff() {
    let mut fixture = Fixture::new(1, 100);
    fixture.enable().await;
    assert!(
        fixture
            .call()
            .await
            .rate_limited(Duration::from_secs(2 * 86400))
    );
    fixture
        .status_until(|status| status.next_retry_at == Some(NOW + 86400))
        .await;
    fixture.clock.set(NOW + 86399);
    fixture.no_call().await;
    fixture.clock.set(NOW + 86400);
    fixture.service.wake().await.unwrap();
    assert!(fixture.call().await.rate_limited(Duration::from_secs(1)));
    fixture
        .status_until(|status| status.next_retry_at == Some(NOW + 86408))
        .await;
    fixture.clock.set(NOW + 86407);
    fixture.no_call().await;
    fixture.clock.set(NOW + 86408);
    fixture.service.wake().await.unwrap();
    let last = fixture.call().await;
    assert_eq!(fixture.dispatch_counts(), (3, 3));
    drop(last);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_auth_latch_survives_same_config_restart_with_two_pending_threads() {
    let mut fixture = Fixture::new(3, 100);
    fixture.enable().await;
    let rejected = fixture.call().await;
    let other = fixture.call().await;
    assert!(rejected.fail(JevErrorKind::AuthFailed));
    fixture
        .status_until(|s| s.pause_reason == Some(SplitPauseReason::AuthFailed))
        .await;
    assert!(!other.complete());
    fixture.restart_service().await;
    fixture.clock.set(NOW + 100);
    fixture.service.wake().await.unwrap();
    fixture.no_call().await;
    assert_eq!(fixture.evaluator.started.load(Ordering::SeqCst), 2);
    assert_eq!(
        fixture.service.subscribe_status().borrow().pause_reason,
        Some(SplitPauseReason::AuthFailed)
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_status_is_unchanged_across_ticks_while_both_slots_hold_due_work() {
    let mut fixture = Fixture::new(6, 100);
    fixture.enable().await;
    let held = (fixture.call().await, fixture.call().await);
    fixture.service.wake().await.unwrap();
    let before = fixture.service.subscribe_status().borrow().clone();
    fixture.clock.set(NOW + 1);
    fixture.service.wake().await.unwrap();
    let after = fixture.service.subscribe_status().borrow().clone();
    assert_eq!(
        before.next_retry_at, None,
        "due work waiting for a slot has no retry time"
    );
    assert_eq!(after, before);
    assert!(before.pause_reason.is_none());
    assert_eq!(fixture.evaluator.started.load(Ordering::SeqCst), 2);
    drop(held);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_locally_resolved_retry_does_not_starve_the_next_job() {
    let (mut fixture, split) = held_retries_in_one_account().await;
    // Teach the similar thread 5; the background review then files A locally.
    teach_similar_conversation(&fixture, split).await;
    assert_eq!(fixture.evaluator.started.load(Ordering::SeqCst), 0);
    fixture.clock.set(NOW + 30);
    fixture.service.wake().await.unwrap();
    assert_eq!(
        fixture.evaluator.started.load(Ordering::SeqCst),
        1,
        "B is evaluated"
    );
    assert!(fixture.call().await.complete());
    fixture.no_call().await;
    assert_eq!(
        fixture.evaluator.started.load(Ordering::SeqCst),
        1,
        "A is never sent"
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_sends_nothing_for_a_retry_while_the_answers_are_current() {
    let mut fixture = Fixture::new(1, 100);
    fixture.enable().await;
    assert!(fixture.call().await.complete());
    fixture
        .until(|c| {
            let resolutions = repository::view::resolve_thread(c, 1, &[]).unwrap();
            resolutions
                .values()
                .all(|resolution| resolution.source == ResolutionSource::Model)
        })
        .await;
    assert_eq!(queued_by_a_retry(&fixture).await, 0);
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (1, 1));
    fixture.shutdown().await;
}

/// The conversation has no answer at any time. The first retry shows that an open question does
/// queue a job and send a call.
#[tokio::test]
async fn split_service_sends_nothing_for_a_retry_after_the_user_chose_a_split() {
    let mut fixture = Fixture::new(1, 100);
    fixture.enable().await;
    assert!(fixture.call().await.fail(JevErrorKind::InvalidResponse));
    fixture.until(evaluation_failed).await;
    assert_eq!(queued_by_a_retry(&fixture).await, 1, "still open");
    fixture.service.wake().await.unwrap();
    assert!(fixture.call().await.fail(JevErrorKind::InvalidResponse));
    fixture.until(evaluation_failed).await;
    fixture.route().await;
    let resolutions = fixture.resolutions();
    assert!(resolutions.values().all(|r| r.source.is_manual()));
    assert_eq!(queued_by_a_retry(&fixture).await, 0, "the user chose");
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (2, 2));
    fixture.shutdown().await;
}

fn evaluation_failed(conn: &Connection) -> bool {
    let sql = "SELECT state='error' FROM split_jobs WHERE thread_id=1";
    conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

/// How many jobs a retry of thread 1 says it queued.
async fn queued_by_a_retry(fixture: &Fixture) -> u64 {
    let thread = fixture.read(|c| repository::thread_ref(c, 1).unwrap().unwrap());
    let retry = SplitWrite::Retry {
        thread: Some(thread),
    };
    match fixture.writer.split_at(retry, NOW).await.unwrap() {
        SplitWriteOutcome::Retried(queued) => queued,
        other => panic!("a retry answers with its count, not {other:?}"),
    }
}

/// The issue's steps: two prepared retries in one account with one question, A (thread 1) due at
/// NOW+2 and B (thread 3) due at NOW+3; a lesson files A locally before A is due; the clock passes
/// both deadlines and the service runs several cycles. B's request is held while the cycles run,
/// so a cycle that picked A would start a second call.
#[tokio::test]
async fn split_service_runs_b_once_and_sends_nothing_for_a_after_a_lesson_files_a() {
    const CYCLES: usize = 3;
    const A_WORDS: &str = "Production checkout is unavailable.";
    const B_WORDS: &str = "Community newsletter";
    let (mut fixture, split) = held_retries_with_prepared(&[1, 3]).await;
    assert!(
        state_of(&fixture, 1).contains(A_WORDS),
        "a request for A would carry A's words"
    );
    teach_similar_conversation(&fixture, split).await;
    fixture.clock.set(NOW + 30);
    for _ in 0..CYCLES {
        fixture.service.wake().await.unwrap();
    }
    assert_eq!(
        fixture.dispatch_counts(),
        (1, 1),
        "one request after several cycles"
    );
    let call = fixture.call().await;
    let state = call.request.state.to_string();
    assert!(state.contains(B_WORDS), "the request is B's");
    assert!(!state.contains(A_WORDS), "A's mail is not sent");
    assert_eq!(attempts(&fixture), (0, 1), "A has no attempt; B has one");
    assert!(call.complete());
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (1, 1), "B runs once");
    fixture.shutdown().await;
}

/// The state, as text, that a request for conversation `id` carries: the canonical input of its
/// classification read, as the service builds it.
fn state_of(fixture: &Fixture, id: i64) -> String {
    fixture.read(|c| {
        let thread = repository::thread_ref(c, id).unwrap().unwrap();
        let raw = repository::raw_conversation(c, &thread).unwrap();
        canonical_input(&raw).unwrap().state.to_string()
    })
}

/// The attempts of A's and B's jobs. A reserved request counts one; a finished one starts again
/// at 0.
fn attempts(fixture: &Fixture) -> (i64, i64) {
    let sql = "SELECT attempts FROM split_jobs WHERE thread_id=";
    (
        fixture.scalar(&format!("{sql}1")),
        fixture.scalar(&format!("{sql}3")),
    )
}

/// Account 1 holds A (thread 1, prepared, an incident) due at NOW+2 and B (thread 3, a
/// newsletter) due at NOW+3, both as retries, and thread 5, an incident like A. A provider
/// cooldown until NOW+20 holds dispatch without a failed hosted call.
pub(super) async fn held_retries_in_one_account() -> (Fixture, SplitId) {
    held_retries_with_prepared(&[1]).await
}

/// `held_retries_in_one_account`, with the input of each conversation in `prepared` prepared
/// and current before the retry deadlines are set.
async fn held_retries_with_prepared(prepared: &[i64]) -> (Fixture, SplitId) {
    let mut fixture = Fixture::with_seed(5, 100, |conn| {
        conn.execute_batch(
            "UPDATE messages SET subject='Alert INC-' || id, body_text='Production checkout is unavailable. Customers cannot place orders. Page the on-call engineer.';
             UPDATE messages SET subject='Community newsletter', body_text='Read our latest articles and attend our webinar.' WHERE thread_id=3;
             DELETE FROM message_folders;",
        )
        .unwrap();
    });
    fixture.snapshot.definitions.truncate(1);
    fixture.snapshot.definitions[0].question = "Is this an active operational incident?".into();
    let split = fixture.snapshot.definitions[0].id;
    fixture.enable().await; // nothing is in an Inbox yet, so nothing is dispatched
    let sql = rusqlite::Connection::open(&fixture.db).unwrap();
    sql.busy_timeout(Duration::from_secs(3)).unwrap();
    sql.execute(
        "UPDATE split_runtime SET provider_retry_after=?1",
        [NOW + 20],
    )
    .unwrap();
    sql.execute_batch(
        "INSERT INTO message_folders(message_id,folder_id) VALUES (1,1),(3,1),(5,1);",
    )
    .unwrap();
    let dirty = SplitWrite::MarkDirty {
        threads: vec![1, 3, 5],
        reason: DirtyReason::Semantic,
    };
    fixture.writer.split_at(dirty, NOW).await.unwrap();
    // Each conversation in `prepared` had an earlier hosted attempt: its input is prepared and
    // current. Every caller prepares A (thread 1).
    for &id in prepared {
        prepare_conversation(&fixture, id).await;
    }
    assert_eq!(
        sql.execute(
            "UPDATE split_jobs SET state='retry', next_attempt_at=CASE thread_id WHEN 1 THEN ?1 ELSE ?2 END WHERE thread_id IN (1,3)",
            [NOW + 2, NOW + 3],
        )
        .unwrap(),
        2
    );
    drop(sql);
    (fixture, split)
}

pub(super) async fn prepare_conversation(fixture: &Fixture, id: i64) {
    let thread = fixture.read(|c| repository::thread_ref(c, id).unwrap().unwrap());
    let raw = fixture.read(|c| repository::raw_conversation(c, &thread).unwrap());
    let input = PreparedInput {
        thread: raw.thread.clone(),
        expected_dirty_revision: raw.dirty_revision,
        canonical: canonical_input(&raw).unwrap(),
        anchor: raw.anchor.clone(),
    };
    fixture
        .writer
        .split_at(
            SplitWrite::Prepare {
                input: Box::new(input),
            },
            NOW,
        )
        .await
        .unwrap();
}

async fn teach_similar_conversation(fixture: &Fixture, split: SplitId) {
    let read = fixture.read(|c| {
        repository::teach_read(
            c,
            &SplitTeachReadRequest {
                thread: repository::thread_ref(c, 5).unwrap().unwrap(),
                expected_revision: fixture.snapshot.revision.clone(),
            },
        )
        .unwrap()
    });
    let request = SplitTeachApplyRequest {
        thread: read.thread.clone(),
        split_id: split,
        decision: RuleDecision::Include,
        learn_similar: true,
        forget_example: false,
        expected_revision: fixture.snapshot.revision.clone(),
        expected_rules_revision: read.rules.rules_revision,
        expected_epoch: read.epoch,
    };
    fixture
        .writer
        .split_at(SplitWrite::TeachApply { request }, NOW)
        .await
        .unwrap();
    fixture.service.wake().await.unwrap();
    fixture
        .until(|c| {
            repository::view::resolve_thread(c, 1, &[]).unwrap()[&split].source
                == ResolutionSource::Personal
        })
        .await;
}
