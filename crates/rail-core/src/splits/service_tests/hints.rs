//! Mail that a lesson filed goes to Jev with a hint, while a hint is in use.

use std::sync::atomic::Ordering;

use rusqlite::params;

use super::withdrawn::{connection, filed_locally, incident_arrives, teach};
use crate::splits::hosted_consent::HINT_CONSENT_VERSION;
use crate::splits::service_test_support::{Fixture, NOW};
use crate::splits::{HintForm, RuleDecision, SplitId, question_id};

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
    fixture
        .until(|conn| {
            conn.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM split_jobs WHERE suspended=0)",
                [],
                |row| row.get(0),
            )
            .unwrap()
        })
        .await;
    fixture.evaluator.immediate.store(false, Ordering::SeqCst);
    let sql = connection(&fixture);
    sql.execute(
        "INSERT INTO split_hint_accounts(account_id,consent_version,approved_at) VALUES(1,?1,?2)",
        params![HINT_CONSENT_VERSION, NOW - 100],
    )
    .unwrap();
    sql.execute(
        "INSERT INTO split_hint_uses
            (account_id,split_id,question_hash,state,form,choices,decided_at,model)
         SELECT 1,id,question_hash,'in_use',1,5,?2,'jev-1.14.0' FROM split_definitions WHERE id=?1",
        params![split.to_string(), NOW - 50],
    )
    .unwrap();
    (fixture, split)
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
