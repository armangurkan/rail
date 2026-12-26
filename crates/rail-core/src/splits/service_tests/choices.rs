//! Each choice about one conversation becomes a lesson in the background.

use super::retries::held_retries_in_one_account;
use super::withdrawn::{connection, filed_locally, incident_arrives};
use crate::ops::splits::SplitRouteRequest;
use crate::splits::RuleDecision::{self, Exclude, Include};
use crate::splits::service_test_support::{Fixture, NOW};
use crate::splits::{SplitId, SplitScope};
use crate::store::splits::{self as repository, DirtyReason, SplitWrite};
use std::time::Duration;

const INCIDENT: &str = "UPDATE messages SET subject='Alert INC-' || id,
    body_text='Production checkout is unavailable. Customers cannot place orders.'";

/// Adds a conversation to a split or removes it, as the window does. It teaches nothing itself.
pub(in crate::splits) async fn choose(
    fixture: &Fixture,
    split: SplitId,
    id: i64,
    decision: RuleDecision,
) {
    let request = fixture.read(|conn| SplitRouteRequest {
        threads: vec![repository::thread_ref(conn, id).unwrap().unwrap()],
        source_split_id: (decision == Exclude).then_some(split),
        destination_split_id: (decision == Include).then_some(split),
        scope: SplitScope::Conversation,
        expected_revision: fixture.snapshot.revision.clone(),
        expected_rules_revision: repository::runtime(conn).unwrap().rules_revision,
    });
    let command = SplitWrite::Route { request };
    fixture.writer.split_at(command, NOW).await.unwrap();
}

/// Rail has new text of these conversations.
pub(in crate::splits) async fn changed(fixture: &Fixture, threads: Vec<i64>) {
    let reason = DirtyReason::Semantic;
    let command = SplitWrite::MarkDirty { threads, reason };
    fixture.writer.split_at(command, NOW).await.unwrap();
}

async fn wake(fixture: &Fixture, passes: usize) {
    for _ in 0..passes {
        fixture.service.wake().await.unwrap();
    }
}

/// The lessons that come from choices: the conversation and the ordinal.
pub(in crate::splits) fn lessons(fixture: &Fixture) -> Vec<(i64, i64)> {
    fixture.read(|conn| {
        conn.prepare(
            "SELECT thread_id,ordinal FROM split_personal_examples
             WHERE fact='choice' ORDER BY thread_id",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    })
}

pub(in crate::splits) fn notes(fixture: &Fixture) -> i64 {
    fixture.scalar("SELECT count(*) FROM split_choice_notes")
}

/// A number of incidents and one newsletter, each in the Inbox of its account. They arrived
/// after the start of the worker, and nothing has woken it since.
pub(in crate::splits) async fn incidents(number: i64) -> (Fixture, SplitId) {
    let mut fixture = Fixture::with_seed(number + 1, 100, |conn| {
        conn.execute_batch(INCIDENT).unwrap();
        let newsletter = "UPDATE messages SET subject='Community newsletter',
            body_text='Read our latest articles and attend our webinar.' WHERE thread_id=?1";
        conn.execute(newsletter, [number + 1]).unwrap();
        conn.execute("DELETE FROM message_folders", []).unwrap();
    });
    fixture.snapshot.definitions.truncate(1);
    fixture.enable().await;
    let arrive =
        "INSERT INTO message_folders(message_id,folder_id) SELECT id,account_id FROM messages";
    connection(&fixture).execute(arrive, []).unwrap();
    changed(&fixture, (1..=number + 1).collect()).await;
    let split = fixture.snapshot.definitions[0].id;
    (fixture, split)
}

#[tokio::test]
async fn one_wake_teaches_and_files() {
    let (fixture, split) = held_retries_in_one_account().await;
    choose(&fixture, split, 5, Include).await;
    wake(&fixture, 1).await;
    assert_eq!(lessons(&fixture), [(5, 1)]);
    assert!(filed_locally(&fixture, split, 1));
    assert!(!filed_locally(&fixture, split, 3));
    fixture.shutdown().await;
}

/// A look costs time in each pass, and a sync wakes the worker often.
#[tokio::test]
async fn a_settled_worker_does_not_look_again() {
    let (fixture, split) = held_retries_in_one_account().await;
    choose(&fixture, split, 5, Include).await;
    wake(&fixture, 5).await;
    let forgotten = connection(&fixture).execute("DELETE FROM split_choice_notes", []);
    assert_eq!(forgotten.unwrap(), 1);
    wake(&fixture, 1).await;
    assert_eq!(notes(&fixture), 0, "nothing has changed");
    incident_arrives(&fixture, 7, 1, 0).await;
    wake(&fixture, 1).await;
    assert_eq!(notes(&fixture), 1, "the view has changed");
    fixture.shutdown().await;
}

/// Jev gets its question in the first pass, although the choices need more than one. Only the
/// look at the Inbox waits, because it needs each lesson. Nothing else wakes the worker.
#[tokio::test]
async fn many_choices_do_not_delay_the_rest_of_a_pass() {
    let (fixture, split) = incidents(40).await;
    for id in 1..=40 {
        choose(&fixture, split, id, Include).await;
    }
    wake(&fixture, 1).await;
    assert_eq!(fixture.dispatch_counts().1, 1);
    assert!(lessons(&fixture).len() < 40);
    let reviews = |begun: &str| {
        let count = format!("SELECT count(*) FROM split_personal_reviews WHERE {begun}");
        fixture.scalar(&count)
    };
    let each_account = (2, 0);
    assert_eq!((reviews("pages=0"), reviews("pages>0")), each_account);
    let rest = async {
        while lessons(&fixture).len() < 40 || reviews("pages>=0") > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let limit = Duration::from_secs(30);
    tokio::time::timeout(limit, rest).await.expect("no wake");
    fixture.shutdown().await;
}

/// The conversations of the first account that no lesson files.
fn left_alone(fixture: &Fixture) -> Vec<i64> {
    fixture.read(|conn| {
        conn.prepare(
            "SELECT id FROM threads WHERE account_id=1 AND id NOT IN (
                SELECT thread_id FROM split_memberships WHERE personal_revision IS NOT NULL
             ) ORDER BY id",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    })
}

/// Each pass counts the whole queue of Jev. With one page of the Inbox in each pass, the time would
/// grow with the square of the Inbox.
#[tokio::test]
async fn one_pass_looks_at_many_pages_of_the_inbox() {
    let (fixture, split) = incidents(40).await;
    choose(&fixture, split, 1, Include).await;
    wake(&fixture, 1).await;
    let choice_and_newsletter = [1, 41];
    assert_eq!(left_alone(&fixture), choice_and_newsletter);
    fixture.shutdown().await;
}

/// A change of the settings waits for the end of a pass, so a pass ends before a large Inbox does.
#[tokio::test]
async fn a_large_inbox_needs_more_than_one_pass() {
    let (fixture, split) = incidents(100).await;
    choose(&fixture, split, 1, Include).await;
    wake(&fixture, 1).await;
    let choice_and_newsletter = [1, 101];
    assert_ne!(left_alone(&fixture), choice_and_newsletter);
    wake(&fixture, 1).await;
    assert_eq!(left_alone(&fixture), choice_and_newsletter);
    fixture.shutdown().await;
}

/// The worker looks while the next choices come, so some of its pages are for an older state.
#[tokio::test]
async fn ten_moves_in_a_row_end_with_ten_lessons() {
    let (fixture, split) = incidents(10).await;
    for id in 1..=10 {
        choose(&fixture, split, id, Include).await;
        fixture.service.notify();
        tokio::task::yield_now().await;
    }
    wake(&fixture, 3).await;
    let taught: Vec<i64> = lessons(&fixture).into_iter().map(|(id, _)| id).collect();
    assert_eq!(taught, (1..=10).collect::<Vec<_>>());
    fixture.shutdown().await;
}

#[tokio::test]
async fn a_restart_keeps_the_lessons() {
    let (mut fixture, split) = held_retries_in_one_account().await;
    choose(&fixture, split, 5, Include).await;
    wake(&fixture, 1).await;
    let before = lessons(&fixture);
    assert_eq!(before.len(), 1);
    fixture.restart_service().await;
    wake(&fixture, 2).await;
    assert_eq!(lessons(&fixture), before);
    assert!(filed_locally(&fixture, split, 1));
    fixture.shutdown().await;
}

/// The body of a message can come after the choice about it.
#[tokio::test]
async fn text_that_arrives_later_teaches() {
    let (fixture, split) = held_retries_in_one_account().await;
    let sql = connection(&fixture);
    let missing = sql.execute("DELETE FROM split_verified_bodies WHERE message_id=5", []);
    assert_eq!(missing.unwrap(), 1);
    choose(&fixture, split, 5, Include).await;
    wake(&fixture, 3).await;
    assert_eq!((lessons(&fixture), notes(&fixture)), (vec![], 1));
    crate::store::mark_split_fixture_bodies(&sql).unwrap();
    changed(&fixture, vec![5]).await;
    wake(&fixture, 1).await;
    assert_eq!(lessons(&fixture).len(), 1);
    assert!(filed_locally(&fixture, split, 1));
    fixture.shutdown().await;
}

/// The settings say whether choices teach. Until they come, the worker leaves the lessons alone.
#[tokio::test]
async fn a_worker_without_settings_teaches_nothing() {
    let (mut fixture, split) = held_retries_in_one_account().await;
    choose(&fixture, split, 5, Include).await;
    fixture.reopen_service().await;
    wake(&fixture, 2).await;
    assert_eq!(notes(&fixture), 0);
    fixture.enable().await;
    wake(&fixture, 1).await;
    assert_eq!(lessons(&fixture).len(), 1);
    fixture.shutdown().await;
}

#[tokio::test]
async fn the_switch_builds_no_index() {
    let (mut fixture, split) = held_retries_in_one_account().await;
    let index = |fixture: &Fixture| {
        let state = fixture.read(|conn| repository::runtime(conn).unwrap());
        assert!(state.ready);
        (state.generation, state.revision)
    };
    choose(&fixture, split, 5, Include).await;
    wake(&fixture, 1).await;
    let before = index(&fixture);
    for (teaches, taught) in [(false, 0), (true, 1)] {
        fixture.snapshot.teach_similar = teaches;
        fixture.enable().await;
        wake(&fixture, 1).await;
        assert_eq!(lessons(&fixture).len(), taught);
        assert_eq!(filed_locally(&fixture, split, 1), teaches);
        assert_eq!(index(&fixture), before);
    }
    fixture.shutdown().await;
}
