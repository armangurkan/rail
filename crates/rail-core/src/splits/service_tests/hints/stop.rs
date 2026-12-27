//! A stop also ends the requests with a hint that are open at this moment. Its answer comes only
//! after that, so no question with a hint is on its way then.

use futures_util::FutureExt;

use super::*;
use crate::splits::service::SplitService;

const LIMIT: Duration = Duration::from_secs(3);

/// The person stops the hints of account 1, and no request with a hint of it is open after this.
async fn stop(fixture: &Fixture) {
    fixture.writer.split_at(STOP, NOW).await.unwrap();
    let ended = tokio::time::timeout(LIMIT, fixture.service.recall_hints(1)).await;
    assert!(ended.is_ok(), "a request with a hint is still open");
}

/// How many requests wait for an answer of Jev.
fn open(fixture: &Fixture) -> usize {
    fixture.evaluator.active.load(Ordering::SeqCst)
}

async fn new_mail(fixture: &mut Fixture, id: i64) -> Call {
    incident_arrives(fixture, id, 1, 0).await;
    fixture.service.wake().await.unwrap();
    fixture.call().await
}

#[tokio::test]
async fn a_stop_calls_a_test_back_and_leaves_plain_mail() {
    let (mut fixture, split) = filed(&[1]).await;
    start_test(&fixture, split, &[(1, 0)]);
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    assert!(is_test(&test, split));
    let mail = new_mail(&mut fixture, 3).await;
    assert!(mail.request.hinted.is_empty());
    assert_eq!(open(&fixture), 2);

    stop(&fixture).await;

    assert_eq!(open(&fixture), 1, "the plain question goes on");
    assert!(!test.complete(), "nobody waits for this answer any more");
    assert!(mail.complete());
    fixture.service.wake().await.unwrap();
    let answers = "SELECT count(*) FROM split_predictions WHERE thread_id=3";
    assert_eq!(fixture.scalar(answers), 2);
    fixture.shutdown().await;
}

#[tokio::test]
async fn a_stop_calls_new_mail_with_a_hint_back_and_rail_asks_again_without_it() {
    let (mut fixture, split) = five_choices().await;
    change(&fixture, |conn| {
        agree(conn);
        hint(conn, split, "in_use", Some(1));
    });
    let mail = new_mail(&mut fixture, 21).await;
    assert_eq!(mail.request.hinted.len(), 1);

    stop(&fixture).await;

    assert_eq!(open(&fixture), 0);
    assert!(!mail.complete(), "nobody waits for this answer any more");
    fixture.clock.set(NOW + 46);
    let again = fixture.call().await;
    assert_eq!(again.request.questions.len(), 2);
    assert!(again.request.hinted.is_empty(), "the plain questions alone");
    assert!(again.complete());
    all_answered(&fixture).await;
    fixture.shutdown().await;
}

/// A check exists only with a hint. So after the stop Rail asks only the question of the other
/// split, which no lesson decided.
#[tokio::test]
async fn a_stop_calls_the_check_of_filed_mail_back_for_good() {
    let (mut fixture, split) = lessons_and_hint().await;
    let check = new_mail(&mut fixture, 9).await;
    let request = &check.request;
    assert_eq!((request.questions.len(), request.hinted.len()), (2, 1));
    assert!(filed_locally(&fixture, split, 9));

    stop(&fixture).await;

    assert_eq!(open(&fixture), 0);
    assert!(!check.complete(), "nobody waits for this answer any more");
    fixture.clock.set(NOW + 46);
    let again = fixture.call().await;
    let other = fixture.snapshot.definitions[1].id.question_id();
    assert!(again.request.questions.keys().eq([&other]));
    assert!(again.request.hinted.is_empty() && again.complete());
    all_answered(&fixture).await;
    fixture.no_call().await;
    assert!(
        filed_locally(&fixture, split, 9),
        "the lesson still decides"
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn a_stop_for_one_account_leaves_the_requests_of_another() {
    let (mut fixture, split) = five_choices().await;
    fixture.evaluator.immediate.store(true, Ordering::SeqCst);
    for id in [2, 4, 6, 8, 10] {
        teach(&fixture, split, id, RuleDecision::Include, false).await;
    }
    fixture.service.wake().await.unwrap();
    all_answered(&fixture).await;
    fixture.evaluator.immediate.store(false, Ordering::SeqCst);
    let second = SplitWrite::AllowHints {
        account_id: 2,
        enabled: true,
    };
    fixture.writer.split_at(second, NOW).await.unwrap();
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    assert!(is_test(&test, split));
    change(&fixture, |conn| {
        agree(conn);
        hint(conn, split, "in_use", Some(1));
    });
    let mail = new_mail(&mut fixture, 21).await;
    assert_eq!(mail.request.hinted.len(), 1);

    stop(&fixture).await;

    assert_eq!(open(&fixture), 1, "the test of the other account goes on");
    assert!(!mail.complete(), "nobody waits for this answer any more");
    assert!(test.complete());
    let answered = "SELECT count(*) FROM split_hint_tests WHERE account_id=2 AND state='answered'";
    fixture.service.wake().await.unwrap();
    assert_eq!(fixture.scalar(answered), 1);
    fixture.shutdown().await;
}

/// The store agreed to a request of a test, and then the person stopped the hints. The request
/// has not left yet: it goes on when the returned sender drops.
async fn stop_after_the_last_check(
    fixture: &Fixture,
) -> (
    JoinHandle<Result<(), OpError>>,
    std::sync::mpsc::Sender<()>,
    SplitService,
) {
    let (checked, go_on) = fixture.evaluator.pause_after_the_last_check();
    let service = fixture.service.clone();
    let look = tokio::spawn(async move { service.wake().await });
    tokio::time::timeout(LIMIT, checked).await.unwrap().unwrap();
    fixture.writer.split_at(STOP, NOW).await.unwrap();
    (look, go_on, fixture.service.clone())
}

#[tokio::test]
async fn a_stop_after_the_last_check_keeps_the_request_at_home() {
    let (mut fixture, split) = filed(&[1]).await;
    start_test(&fixture, split, &[(1, 0)]);
    let (sent, _) = fixture.dispatch_counts();
    let (look, go_on, service) = stop_after_the_last_check(&fixture).await;
    let mut called = std::pin::pin!(service.recall_hints(1));
    assert!(called.as_mut().now_or_never().is_none(), "a request waits");

    drop(go_on);

    let ended = tokio::time::timeout(LIMIT, called).await;
    assert!(ended.is_ok(), "the request is still open");
    look.await.unwrap().unwrap();
    assert_eq!(fixture.dispatch_counts().0, sent, "nothing went to Jev");
    fixture.no_call().await;
    fixture.shutdown().await;
}

/// Two windows can say stop at the same time. Neither gets its answer too early.
#[tokio::test]
async fn a_second_stop_waits_for_the_same_request() {
    let (fixture, split) = filed(&[1]).await;
    start_test(&fixture, split, &[(1, 0)]);
    let (look, go_on, service) = stop_after_the_last_check(&fixture).await;
    let mut first = std::pin::pin!(service.recall_hints(1));
    assert!(first.as_mut().now_or_never().is_none(), "a request waits");
    let mut second = std::pin::pin!(service.recall_hints(1));
    assert!(second.as_mut().now_or_never().is_none(), "it still waits");

    drop(go_on);

    let both = async { tokio::join!(first, second) };
    let ended = tokio::time::timeout(LIMIT, both).await;
    assert!(ended.is_ok(), "the request is still open");
    look.await.unwrap().unwrap();
    fixture.shutdown().await;
}
