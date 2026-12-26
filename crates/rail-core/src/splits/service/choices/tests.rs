//! What one look at the pending work reads. A cycle looks once for each page of choices.

use super::{Choices, Known};
use crate::splits::RuleDecision::Include;
use crate::splits::RulesRevision;
use crate::splits::service::{PendingWork, Reported, pending_work};
use crate::splits::service_test_support::{Fixture, NOW};
use crate::splits::service_tests::choices::{choose, incidents};
use rusqlite::Connection;

/// The look of a new worker that can still write this number of pages.
async fn look(fixture: &Fixture, pages: usize) -> PendingWork {
    let known = Known {
        teach_similar: true,
        settled: None,
        // The windows know nothing, so each choice is news.
        reported: Reported::new(RulesRevision(0), false),
        training_failed: false,
        pages,
    };
    let work = pending_work(fixture.db.clone(), NOW, None, Some(known)).await;
    work.unwrap().expect("the store has its first index")
}

/// Conversation 1 has a choice without a lesson, and the Inbox of its account waits for a look.
async fn both_wait() -> Fixture {
    let (fixture, split) = incidents(1).await;
    choose(&fixture, split, 1, Include).await;
    let asked = "INSERT INTO split_personal_reviews(account_id,token,folder,cursor,until_row,pages)
        SELECT account_id,randomblob(16),0,0,9223372036854775807,0 FROM threads WHERE id=1";
    let store = Connection::open(&fixture.db).unwrap();
    assert_eq!(store.execute(asked, []).unwrap(), 1);
    fixture
}

fn asks_for_nothing_else(work: &PendingWork) -> bool {
    work.personal.is_none() && work.moved.is_none() && work.learned.is_none()
}

/// The look at the Inbox needs each lesson. Its mail would be read again after each page.
#[tokio::test]
async fn a_look_reads_only_the_choices_while_they_wait() {
    let fixture = both_wait().await;
    let work = look(&fixture, 1).await;
    assert!(matches!(work.choices, Choices::Wait(_)));
    assert!(asks_for_nothing_else(&work));
    fixture.shutdown().await;
}

/// The store refuses a page for splits that are off or have no index. The worker would try again
/// without an end.
#[tokio::test]
async fn nobody_looks_at_the_choices_while_splits_are_off() {
    let fixture = both_wait().await;
    let store = Connection::open(&fixture.db).unwrap();
    for off in ["ready=0", "ready=0,enabled=0"] {
        let change = format!("UPDATE split_runtime SET {off}");
        assert_eq!(store.execute(&change, []).unwrap(), 1);
        let work = look(&fixture, 1).await;
        assert!(matches!(work.choices, Choices::Unknown), "{off}");
        assert!(asks_for_nothing_else(&work), "{off}");
    }
    fixture.shutdown().await;
}

#[tokio::test]
async fn a_cycle_without_a_page_left_reads_no_choice() {
    let fixture = both_wait().await;
    let work = look(&fixture, 0).await;
    assert!(matches!(work.choices, Choices::Later));
    assert!(asks_for_nothing_else(&work));
    fixture.shutdown().await;
}

/// The model learns from answers alone, so many waiting choices must not hold it up.
#[tokio::test]
async fn the_training_does_not_wait_for_the_choices() {
    let fixture = both_wait().await;
    assert!(!look(&fixture, 0).await.learning);

    let queue = "INSERT INTO split_reward_recheck(thread_id,nonce) VALUES(1,randomblob(16))";
    let store = Connection::open(&fixture.db).unwrap();
    assert_eq!(store.execute(queue, []).unwrap(), 1);
    assert!(look(&fixture, 0).await.learning);
    let page_follows = look(&fixture, 1).await;
    assert!(!page_follows.learning, "only the last look of a cycle asks");
    fixture.shutdown().await;
}
