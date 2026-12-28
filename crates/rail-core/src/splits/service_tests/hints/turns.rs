//! Whose turn it is: new mail first, then a test, and then nothing until something changes.

use super::*;

/// No calendar has this date, so nothing of this mail can go to Jev.
fn without_a_usable_text(fixture: &Fixture, id: i64) {
    let unusable = "UPDATE messages SET date=?2,internal_date=?2 WHERE thread_id=?1";
    connection(fixture)
        .execute(unusable, [id, i64::MAX])
        .unwrap();
}

#[tokio::test]
async fn a_conversation_without_a_usable_text_fails_and_the_next_one_is_asked() {
    let (mut fixture, split) = filed(&[1, 3, 5]).await;
    without_a_usable_text(&fixture, 1);
    start_test(&fixture, split, &[(1, 0), (3, 0), (5, TOMORROW)]);
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    assert!(is_test(&test, split));
    let failed = ("failed".into(), None, None, None);
    assert_eq!(fixture.read(|conn| row(conn, 1)), failed);
    assert!(test.complete());
    fixture.until(|conn| answered(conn, 3)).await;
    fixture.shutdown().await;
}

/// One look visits each account only two times, and account 2 has no mail. The mail that waits
/// behind these visits still goes before a test.
#[tokio::test]
async fn mail_behind_mail_without_a_usable_text_goes_before_a_test() {
    let (mut fixture, split) = filed(&[1, 3]).await;
    start_test(&fixture, split, &[(1, 0), (3, TOMORROW)]);
    for id in [9, 11, 13] {
        incident_arrives(&fixture, id, 1, 0).await;
    }
    for id in [9, 11] {
        without_a_usable_text(&fixture, id);
    }
    for _ in 0..2 {
        fixture.service.wake().await.unwrap();
    }
    let (mail, test) = (fixture.call().await, fixture.call().await);
    assert!(mail.request.hinted.is_empty(), "the mail goes first");
    assert!(is_test(&test, split));
    assert!(mail.complete() && test.complete());
    fixture.until(|conn| answered(conn, 1)).await;
    fixture.shutdown().await;
}

/// The person archives mail while its question is open, and a test waits for this conversation.
/// The lease can end before the question does, for example while the computer sleeps. Rail asks
/// about one conversation only once at a time, so the test waits for the end of that question.
#[tokio::test]
async fn a_test_waits_for_the_open_question_about_its_conversation() {
    let (mut fixture, split) = filed(&[1, 3]).await;
    another_message(&fixture, 1).await;
    fixture.service.wake().await.unwrap();
    let mail = fixture.call().await;
    assert!(mail.request.hinted.is_empty());
    start_test(&fixture, split, &[(1, 0), (3, TOMORROW)]);
    leave_the_inbox(&fixture, &[1]).await;
    fixture.clock.set(NOW + 46);
    fixture.no_call().await;
    assert!(mail.complete());
    let test = fixture.call().await;
    assert!(is_test(&test, split));
    assert!(test.complete());
    fixture.until(|conn| answered(conn, 1)).await;
    fixture.shutdown().await;
}

/// A stop calls two open questions back, and their leases still run. A test after a new yes finds
/// no place then. The worker waits for the end of a lease, and does not look again and again.
#[tokio::test]
async fn the_worker_rests_while_questions_that_it_called_back_hold_every_place() {
    let (mut fixture, split) = lessons_and_hint().await;
    for id in [9, 11] {
        incident_arrives(&fixture, id, 1, 0).await;
    }
    fixture.service.wake().await.unwrap();
    let open = [fixture.call().await, fixture.call().await];
    assert!(open.iter().all(|call| !call.request.hinted.is_empty()));
    fixture.writer.split_at(STOP, NOW).await.unwrap();
    fixture.service.recall_hints(1).await;
    start_test(&fixture, split, &[(5, 0), (7, TOMORROW)]);
    fixture.no_call().await;
    // Each round tells its status at the end. So without news no round followed.
    let mut rounds = fixture.service.subscribe_status();
    rounds.borrow_and_update();
    let next = tokio::time::timeout(Duration::from_millis(100), rounds.changed()).await;
    assert!(next.is_err(), "a round without a cause");
    fixture.clock.set(NOW + 46);
    for _ in 0..2 {
        let mail = fixture.call().await;
        assert!(mail.request.hinted.is_empty(), "the mail goes first");
        assert!(mail.complete());
    }
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    assert!(is_test(&test, split) && test.complete());
    fixture.until(|conn| answered(conn, 5)).await;
    fixture.shutdown().await;
}

/// A result rests for a day, and in that time the worker has nothing to do about it. So it looks
/// again only after a change.
#[tokio::test]
async fn the_worker_comes_to_rest_in_the_day_after_a_test() {
    let (fixture, split) = five_choices().await;
    let tested = "UPDATE split_hint_uses SET tested_at=?1";
    change(&fixture, |conn| {
        agree(conn);
        hint(conn, split, "model_changed", None);
        conn.execute(tested, [NOW - 100]).unwrap();
    });
    fixture.service.wake().await.unwrap();
    let two_days_ago = NOW - 2 * 86_400;
    connection(&fixture)
        .execute(tested, [two_days_ago])
        .unwrap();
    fixture.service.wake().await.unwrap();
    let now = |fixture: &Fixture| fixture.read(|conn| state(conn, split));
    assert_eq!(now(&fixture), "model_changed", "nothing told the worker");
    change(&fixture, |_| ());
    fixture.service.wake().await.unwrap();
    assert_eq!(now(&fixture), "testing");
    fixture.shutdown().await;
}

/// The windows and the worker hear at once what the person says about hints. A step comes from the
/// worker itself, so it needs no news of it.
#[tokio::test]
async fn each_word_of_the_person_is_announced_and_a_step_is_not() {
    let (fixture, split_id) = five_choices().await;
    let reset = SplitWrite::ResetHint {
        account_id: 1,
        split_id,
    };
    let mut news = fixture.writer.subscribe_changes();
    for (name, write, is_announced) in [
        ("yes", YES, true),
        ("step", SplitWrite::HintStep, false),
        ("reset", reset, true),
        ("stop", STOP, true),
    ] {
        news.borrow_and_update();
        fixture.writer.split_at(write, NOW).await.unwrap();
        assert_eq!(news.has_changed().unwrap(), is_announced, "{name}");
    }
    fixture.shutdown().await;
}
