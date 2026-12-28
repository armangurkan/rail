//! The approval in the less common cases: choices teach nothing, another spelling of the address,
//! a store that is busy, and a worker that leaves.

use super::*;

/// The person can say yes while choices teach nothing. The answer names the account, and no
/// question gets a hint until choices teach again.
#[tokio::test]
async fn a_yes_waits_until_choices_teach_again() {
    let s = Session::start().await;
    s.file_all().await;
    let (on, off) = ("[general]", "[general]\nteach_similar=false");
    s.edit(on, off, 0).await;
    assert_eq!(s.agree(ACCOUNT).await.unwrap(), [ACCOUNT]);
    assert_eq!((s.count(APPROVED), s.count(ACTIVE)), (1, 0));
    assert!(s.state().await.hint_accounts.is_empty());
    assert_eq!(s.hints(), [0; MAILS]);
    s.edit(off, on, 1).await;
    s.until(TESTED, 1).await;
    s.daemon.stop().await;
}

#[tokio::test]
async fn an_address_in_capital_letters_is_the_same_account() {
    let s = Session::start().await;
    let spelled = "Owner@Example.TEST";
    confirm_hint(&s.paths, ACCOUNT, HintChoice::Allow).unwrap();
    assert_eq!(s.request(spelled, true).await.unwrap(), [ACCOUNT]);
    s.reset(spelled, s.jev.split).await.unwrap();
    assert!(s.request(spelled, false).await.unwrap().is_empty());
    assert_eq!(s.count(APPROVED), 0);
    s.daemon.stop().await;
}

/// Rail calls an open request back only after the store knows the stop. The other way round, mail
/// that waits could take the free place with a hint.
#[tokio::test]
async fn the_store_knows_a_stop_before_rail_calls_a_request_back() {
    let s = Session::start_with_an_open_test().await;
    let other = Store::open(&s.paths.db_file()).unwrap();
    other.conn().execute_batch("BEGIN IMMEDIATE").unwrap();
    let window = s.daemon.connect().await;
    let stop = tokio::spawn(async move {
        let request = SplitHintConsentRequest {
            account: ACCOUNT.to_owned(),
            allow: false,
        };
        window.call::<op::SplitHintConsent>(&request).await
    });
    let ended = tokio::time::timeout(Duration::from_millis(300), async {
        while s.open() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    assert!(ended.await.is_err(), "the store does not know the stop yet");
    assert!(!stop.is_finished());
    other.conn().execute_batch("ROLLBACK").unwrap();
    assert!(stop.await.unwrap().unwrap().accounts.is_empty());
    assert_eq!((s.count(APPROVED), s.open()), (0, 0));
    s.daemon.stop().await;
}

/// A worker that leaves stays known until its requests have ended. If it did not, a stop in the
/// same moment would find no worker, and answer while a request with a hint is still open.
#[tokio::test]
async fn a_stop_waits_for_the_requests_of_a_worker_that_leaves() {
    let s = Session::start_with_an_open_test().await;
    let gate = &s.daemon.runtime.before_requests_end;
    gate.armed.store(true, Ordering::SeqCst);
    s.switch_off();
    let window = s.daemon.connect().await;
    let request = SplitListRequest::default();
    let listed = tokio::spawn(async move { window.call::<op::SplitList>(&request).await });
    tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
        .await
        .expect("the daemon takes the worker away");

    let mut stop = Box::pin(s.request(ACCOUNT, false));
    let early = tokio::time::timeout(Duration::from_millis(300), &mut stop).await;
    assert!(early.is_err(), "the answer came with {} open", s.open());

    gate.armed.store(false, Ordering::SeqCst);
    gate.release.notify_one();
    assert!(stop.await.unwrap().is_empty());
    assert_eq!(s.open(), 0);
    listed.await.unwrap().unwrap();
    s.daemon.stop().await;
}
