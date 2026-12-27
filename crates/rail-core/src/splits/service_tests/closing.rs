//! A write of settings closes the gate to Jev first. It waits for the end of every open request,
//! and never for the store: a store job of the actor can wait there behind a long write.

use std::sync::atomic::Ordering;
use std::time::Duration;

use futures_util::FutureExt;

use crate::ops::splits::SplitPauseReason;
use crate::splits::jev::JevErrorKind;
use crate::splits::service_test_support::{Call, Fixture, key};

/// The store is held during the whole wait, so this limit only bounds a failing run.
const LIMIT: Duration = Duration::from_secs(5);

pub(super) async fn withdraw(fixture: &Fixture) {
    tokio::time::timeout(LIMIT, fixture.service.withdraw())
        .await
        .expect("the gate must close without waiting for the store");
}

/// Two requests are open, and the store is held until the returned sender drops.
async fn two_requests_and_a_busy_store(
    fixture: &mut Fixture,
) -> (Call, Call, std::sync::mpsc::Sender<()>) {
    fixture.enable().await;
    let (first, second) = (fixture.call().await, fixture.call().await);
    (first, second, fixture.writer.hold_the_store().await)
}

pub(super) async fn until_a_job_waits(fixture: &Fixture) {
    tokio::time::timeout(LIMIT, async {
        while !fixture.writer.has_waiting_jobs() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the actor waits for the store");
}

#[tokio::test]
async fn a_closing_gate_ends_open_requests_while_an_answer_waits_for_the_store() {
    let mut fixture = Fixture::new(4, 100);
    let (answered, open, store) = two_requests_and_a_busy_store(&mut fixture).await;
    assert!(answered.complete());
    until_a_job_waits(&fixture).await;

    withdraw(&fixture).await;

    assert_eq!(fixture.evaluator.active.load(Ordering::SeqCst), 0);
    assert!(!open.complete(), "nobody waits for this answer any more");
    drop(store);
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (2, 2));
    assert_eq!(
        fixture.scalar("SELECT COUNT(DISTINCT thread_id) FROM split_predictions"),
        1,
        "the answer that waited for the store is kept"
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn a_refused_key_that_was_ready_when_the_gate_closed_is_still_stored() {
    let mut fixture = Fixture::new(4, 100);
    let (answered, refused, store) = two_requests_and_a_busy_store(&mut fixture).await;
    assert!(answered.complete());
    until_a_job_waits(&fixture).await;
    // The actor waits for the store, so it has not seen this refusal when the gate closes.
    assert!(refused.fail(JevErrorKind::AuthFailed));

    withdraw(&fixture).await;

    drop(store);
    fixture.service.wake().await.unwrap();
    fixture
        .status_until(|status| status.pause_reason == Some(SplitPauseReason::AuthFailed))
        .await;
    fixture.shutdown().await;
}

#[tokio::test]
async fn a_closing_gate_supersedes_an_index_that_waits_for_the_store() {
    let mut fixture = Fixture::new(4, 100);
    let snapshot = fixture.snapshot.clone();
    let index = fixture
        .service
        .start_reconcile_paused(snapshot, Some(key()));
    let index = index.await.unwrap();
    let store = fixture.writer.hold_the_store().await;
    let finishing = tokio::spawn(index.finish());
    until_a_job_waits(&fixture).await;

    withdraw(&fixture).await;

    assert!(!finishing.is_finished(), "its page still waits");
    drop(store);
    assert!(finishing.await.unwrap().is_err());
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (0, 0));
    fixture.shutdown().await;
}

#[tokio::test]
async fn the_full_close_ends_open_requests_at_once_and_waits_for_the_store_job() {
    let mut fixture = Fixture::new(4, 100);
    let (answered, _open, store) = two_requests_and_a_busy_store(&mut fixture).await;
    assert!(answered.complete());
    until_a_job_waits(&fixture).await;

    let service = fixture.service.clone();
    let closing = tokio::spawn(async move { service.close_gate().await });
    tokio::time::timeout(LIMIT, async {
        while fixture.evaluator.active.load(Ordering::SeqCst) > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the open request ends");

    assert!(!closing.is_finished(), "a store job is left");
    drop(store);
    closing.await.unwrap().unwrap();
    fixture.shutdown().await;
}

#[tokio::test]
async fn an_actor_that_has_ended_has_no_open_request() {
    let mut fixture = Fixture::new(2, 100);
    let ended = fixture.service.clone();
    fixture.reopen_service().await;

    tokio::time::timeout(LIMIT, ended.withdraw())
        .await
        .expect("nothing is open");

    fixture.shutdown().await;
}

/// Arriving mail wakes the actor for each batch, so many wakes can wait in its queue.
#[tokio::test]
async fn a_closing_gate_goes_before_the_wakes_that_already_wait() {
    let mut fixture = Fixture::new(4, 100);
    fixture.enable().await;
    let (first, _second) = (fixture.call().await, fixture.call().await);
    let (busy, go_on) = fixture.service.pause_before_admission(0);
    assert!(first.complete());
    tokio::time::timeout(LIMIT, busy)
        .await
        .expect("the actor prepares the next conversation")
        .unwrap();
    let service = fixture.service.clone();
    let mut wakes: Vec<_> = (0..8).map(|_| Box::pin(service.wake())).collect();
    for wake in &mut wakes {
        assert!(wake.now_or_never().is_none(), "the actor is busy");
    }
    let mut closing = Box::pin(service.withdraw());
    assert!((&mut closing).now_or_never().is_none());

    go_on.send(()).unwrap();
    tokio::time::timeout(LIMIT, closing)
        .await
        .expect("the gate closes");

    for wake in &mut wakes {
        assert!(wake.now_or_never().is_none(), "the gate came first");
    }
    for wake in wakes {
        wake.await.unwrap();
    }
    fixture.shutdown().await;
}

#[tokio::test]
async fn an_index_that_was_replaced_does_not_close_its_successor() {
    let fixture = Fixture::new(4, 100);
    let start = || {
        let snapshot = fixture.snapshot.clone();
        fixture
            .service
            .start_reconcile_paused(snapshot, Some(key()))
    };
    let replaced = start().await.unwrap();
    let successor = start().await.unwrap();

    drop(replaced);

    let state = successor.finish().await.expect("the successor goes on");
    assert!(state.ready);
    fixture.shutdown().await;
}
