//! A local decision that stops holding gives its question back to Jev, whatever withdrew it.

use std::sync::atomic::Ordering;
use std::time::Duration;

use super::retries::{held_retries_in_one_account, prepare_conversation};
use crate::ops::splits::{SplitTeachApplyRequest, SplitTeachReadRequest, SplitTeachUndoRequest};
use crate::splits::service_test_support::{Fixture, NOW, seed};
use crate::splits::{ResolutionSource, RuleDecision, SplitId};
use crate::store::splits::{self as repository, DirtyReason, SplitWrite, SplitWriteOutcome};
use crate::sync::batch::Batch;

pub(super) fn connection(fixture: &Fixture) -> rusqlite::Connection {
    let sql = rusqlite::Connection::open(&fixture.db).unwrap();
    sql.busy_timeout(Duration::from_secs(3)).unwrap();
    sql
}

/// Saves a lesson for one conversation, or forgets it, and returns the request that undoes it.
pub(super) async fn teach(
    fixture: &Fixture,
    split: SplitId,
    id: i64,
    decision: RuleDecision,
    forget: bool,
) -> SplitTeachUndoRequest {
    let read = fixture.read(|conn| {
        let request = SplitTeachReadRequest {
            thread: repository::thread_ref(conn, id).unwrap().unwrap(),
            expected_revision: fixture.snapshot.revision.clone(),
        };
        repository::teach_read(conn, &request).unwrap()
    });
    let request = SplitTeachApplyRequest {
        thread: read.thread.clone(),
        split_id: split,
        decision,
        learn_similar: !forget,
        forget_example: forget,
        expected_revision: fixture.snapshot.revision.clone(),
        expected_rules_revision: read.rules.rules_revision,
        expected_epoch: read.epoch,
    };
    let command = SplitWrite::TeachApply { request };
    let saved = fixture.writer.split_at(command, NOW).await.unwrap();
    let SplitWriteOutcome::Routed(saved) = saved else {
        panic!("a lesson answers with its undo token");
    };
    SplitTeachUndoRequest {
        thread: read.thread,
        split_id: split,
        undo_token: saved.undo_token,
        expected_revision: fixture.snapshot.revision.clone(),
        expected_rules_revision: saved.rules_revision,
        expected_epoch: read.epoch,
    }
}

async fn undo(fixture: &Fixture, request: SplitTeachUndoRequest) {
    let command = SplitWrite::TeachUndo { request };
    fixture.writer.split_at(command, NOW).await.unwrap();
}

/// Stores an incident like conversations 1 and 5 in the Inbox of account 1, with a number of
/// drafts of the account in the same conversation.
pub(super) async fn incident_arrives(fixture: &Fixture, id: i64, messages: i64, drafts: i64) {
    let sql = connection(fixture);
    seed(&sql, 1, id);
    sql.execute(
        "WITH RECURSIVE n(x) AS (SELECT 2 WHERE ?2+?3>1 UNION ALL SELECT x+1 FROM n WHERE x<?2+?3)
        INSERT INTO messages(account_id,thread_id,remote_id,from_json,to_json,date,internal_date,body_fetched_at,is_draft)
        SELECT 1,?1,'more-'||x,from_json,'[]',date+x,internal_date+x,1,x>?2 FROM n JOIN messages ON id=?1",
        [id, messages, drafts],
    )
    .unwrap();
    sql.execute(
        "UPDATE messages SET subject='Alert INC-' || id, body_text='Production checkout is unavailable. Customers cannot place orders. Page the on-call engineer.' WHERE thread_id=?1",
        [id],
    )
    .unwrap();
    crate::store::mark_split_fixture_bodies(&sql).unwrap();
    let dirty = SplitWrite::MarkDirty {
        threads: vec![id],
        reason: DirtyReason::Semantic,
    };
    fixture.writer.split_at(dirty, NOW).await.unwrap();
}

pub(super) fn filed_locally(fixture: &Fixture, split: SplitId, id: i64) -> bool {
    fixture.read(|conn| {
        repository::view::resolve_thread(conn, id, &[]).unwrap()[&split].source
            == ResolutionSource::Personal
    })
}

/// Account 1 holds a similar conversation (1), a newsletter (3) and the example (5). The lesson
/// of 5 files 1. A provider pause until NOW+20 holds every request.
async fn taught() -> (Fixture, SplitId, SplitTeachUndoRequest) {
    let (fixture, split) = held_retries_in_one_account().await;
    let lesson = teach(&fixture, split, 5, RuleDecision::Include, false).await;
    fixture.service.wake().await.unwrap();
    assert!(filed_locally(&fixture, split, 1));
    (fixture, split, lesson)
}

/// Ends the provider pause, lets Jev answer at once and wakes the service until each queued
/// conversation had its turn. Returns the conversations that Jev answered.
async fn answered(fixture: &Fixture) -> Vec<i64> {
    fixture.evaluator.immediate.store(true, Ordering::SeqCst);
    fixture.clock.set(NOW + 30);
    for _ in 0..20 {
        fixture.service.wake().await.unwrap();
    }
    let answered: Vec<i64> = fixture.read(|conn| {
        conn.prepare("SELECT DISTINCT thread_id FROM split_predictions ORDER BY thread_id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    });
    let started = fixture.evaluator.started.load(Ordering::SeqCst);
    assert_eq!(started, answered.len(), "each conversation is sent once");
    answered
}

/// Wakes the service until no review waits and the recorded decisions are checked. Then the
/// resolved job of 1 goes back in the queue, as an older build left it. Only one more check drops
/// it again.
async fn with_a_job_of_an_older_build() -> Fixture {
    let (fixture, _, _) = taught().await;
    for _ in 0..5 {
        fixture.service.wake().await.unwrap();
    }
    assert_eq!(
        fixture.scalar("SELECT count(*) FROM split_personal_reviews"),
        0
    );
    let kept = connection(&fixture)
        .execute(
            "UPDATE split_jobs SET suspended=0 WHERE thread_id=1 AND suspended=1",
            [],
        )
        .unwrap();
    assert_eq!(kept, 1, "an older build left the job in the queue");
    fixture
}

fn waits_in_the_queue(fixture: &Fixture, id: i64) -> bool {
    fixture.scalar(&format!(
        "SELECT count(*) FROM split_jobs WHERE thread_id={id} AND suspended=0"
    )) == 1
}

#[tokio::test]
async fn split_service_sends_a_conversation_after_the_undo_of_its_only_lesson() {
    let (fixture, _, lesson) = taught().await;
    undo(&fixture, lesson).await;
    assert_eq!(answered(&fixture).await, vec![1, 3, 5]);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_sends_a_conversation_after_its_only_lesson_is_forgotten() {
    let (fixture, split, _) = taught().await;
    teach(&fixture, split, 5, RuleDecision::Include, true).await;
    assert_eq!(answered(&fixture).await, vec![1, 3]);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_sends_a_conversation_after_its_lesson_leaves_with_the_mail() {
    let (fixture, _, _) = taught().await;
    let deletion = Batch {
        deletes: vec!["5".into()],
        ..Batch::new(1)
    };
    fixture.writer.write(deletion).await.unwrap();
    assert_eq!(fixture.scalar("SELECT count(*) FROM threads WHERE id=5"), 0);
    assert_eq!(answered(&fixture).await, vec![1, 3]);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_sends_a_withdrawn_conversation_that_never_had_a_job() {
    let (fixture, split, lesson) = taught().await;
    incident_arrives(&fixture, 7, 1, 0).await;
    assert!(filed_locally(&fixture, split, 7));
    assert_eq!(
        fixture.scalar("SELECT count(*) FROM split_jobs WHERE thread_id=7"),
        0
    );
    undo(&fixture, lesson).await;
    assert_eq!(answered(&fixture).await, vec![1, 3, 5, 7]);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_sends_a_withdrawn_conversation_that_is_too_long_for_a_review() {
    let (fixture, split, _) = taught().await;
    // A review refuses 25 stored messages, drafts included. The input of a lesson has no drafts.
    incident_arrives(&fixture, 7, 24, 1).await;
    prepare_conversation(&fixture, 7).await;
    assert!(filed_locally(&fixture, split, 7));
    teach(&fixture, split, 3, RuleDecision::Exclude, false).await;
    teach(&fixture, split, 5, RuleDecision::Include, true).await;
    assert_eq!(answered(&fixture).await, vec![1, 7]);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_keeps_a_long_conversation_that_its_lesson_still_files() {
    let (fixture, split, _) = taught().await;
    incident_arrives(&fixture, 7, 24, 1).await;
    prepare_conversation(&fixture, 7).await;
    assert!(filed_locally(&fixture, split, 7));
    // An opposite example ends every recorded decision of the split. No review can read 7 again.
    teach(&fixture, split, 3, RuleDecision::Exclude, false).await;
    assert_eq!(answered(&fixture).await, Vec::<i64>::new());
    assert!(filed_locally(&fixture, split, 7));
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_keeps_a_long_conversation_that_an_older_lesson_files() {
    let (fixture, split, _) = taught().await;
    // Conversations 5 and 1 are both examples of 7. The decision for 7 records the newer one.
    teach(&fixture, split, 1, RuleDecision::Include, false).await;
    incident_arrives(&fixture, 7, 24, 1).await;
    prepare_conversation(&fixture, 7).await;
    assert!(filed_locally(&fixture, split, 7));
    teach(&fixture, split, 1, RuleDecision::Include, true).await;
    assert_eq!(answered(&fixture).await, vec![3]);
    assert!(filed_locally(&fixture, split, 7));
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_files_a_long_conversation_again_after_the_undo_of_a_forget() {
    for with_a_second_lesson in [false, true] {
        let (fixture, split, _) = taught().await;
        if with_a_second_lesson {
            teach(&fixture, split, 3, RuleDecision::Exclude, false).await;
        }
        incident_arrives(&fixture, 7, 24, 1).await;
        prepare_conversation(&fixture, 7).await;
        assert!(filed_locally(&fixture, split, 7));
        let forget = teach(&fixture, split, 5, RuleDecision::Include, true).await;
        assert!(answered(&fixture).await.contains(&7));
        undo(&fixture, forget).await;
        // No review reads 7 again, so only its recorded decision can file it.
        let filed = filed_locally(&fixture, split, 7);
        assert!(filed, "with a second lesson: {with_a_second_lesson}");
        fixture.shutdown().await;
    }
}

#[tokio::test]
async fn split_service_drops_a_resolved_job_of_an_older_build_after_a_restart() {
    // No review is left, so only the first check of the new service can find the job.
    let mut fixture = with_a_job_of_an_older_build().await;
    fixture.restart_service().await;
    assert_eq!(answered(&fixture).await, vec![3]);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_checks_recorded_decisions_only_after_a_lesson_changed() {
    let fixture = with_a_job_of_an_older_build().await;
    for _ in 0..5 {
        fixture.service.wake().await.unwrap();
    }
    assert!(waits_in_the_queue(&fixture, 1));
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_checks_recorded_decisions_only_when_sorting_is_ready() {
    let mut fixture = with_a_job_of_an_older_build().await;
    for state in ["enabled=0,ready=1", "enabled=1,ready=0"] {
        connection(&fixture)
            .execute(&format!("UPDATE split_runtime SET {state}"), [])
            .unwrap();
        // A new service has not checked the recorded decisions yet.
        fixture.reopen_service().await;
        fixture.service.wake().await.unwrap();
        assert!(waits_in_the_queue(&fixture, 1), "{state}");
    }
    fixture.shutdown().await;
}
