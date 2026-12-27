//! A lesson files new mail, and Jev says the opposite.

use super::*;
use crate::ops::splits::WaitingMail;

fn waiting(conn: &Connection) -> WaitingMail {
    repository::hints::doubts::waiting(conn, &[1]).unwrap()
}

fn is_in(fixture: &Fixture, split: SplitId, id: i64) -> bool {
    fixture.read(|conn| {
        resolve_thread(conn, id, &[]).unwrap()[&split].kind == ResolutionKind::Included
    })
}

/// The lesson files the mail, and the answer of Jev brings it back into the Inbox. There it waits
/// until the person says where it belongs. Jev gets no second question about it.
#[tokio::test]
async fn mail_that_jev_questions_comes_back_and_waits_for_a_word_of_the_person() {
    let (mut fixture, split) = lessons_and_hint().await;
    incident_arrives(&fixture, 9, 1, 0).await;
    fixture.service.wake().await.unwrap();
    assert!(filed_locally(&fixture, split, 9));
    assert!(fixture.call().await.answer(0.5, 0.05));
    fixture.until(|conn| waiting(conn).total == 1).await;
    assert!(!is_in(&fixture, split, 9));
    let named = |conn: &Connection| repository::thread_ref(conn, 9).unwrap().unwrap();
    let first = fixture.read(waiting).first;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].thread, fixture.read(named));
    assert_eq!(first[0].split_id, split);
    fixture.no_call().await;

    teach(&fixture, split, 9, RuleDecision::Include, false).await;
    assert_eq!(fixture.read(waiting), WaitingMail::default());
    assert!(is_in(&fixture, split, 9));
    fixture.no_call().await;
    fixture.shutdown().await;
}
