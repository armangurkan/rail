//! The person takes a choice back while its conversation is in the test of a hint.

use super::*;

/// Jev gets no question about it, and the test ends when no choice is left.
#[tokio::test]
async fn a_choice_that_the_person_took_back_leaves_the_test() {
    let (mut fixture, split) = chosen(&[1, 3]).await;
    start_test(&fixture, split, &[(1, 0), (3, TOMORROW)]);
    choose(&fixture, split, &[1], false).await;
    fixture.no_call().await;
    let failed = ("failed".into(), None, None, None);
    assert_eq!(fixture.read(|conn| row(conn, 1)), failed);
    assert_eq!(fixture.read(|conn| row(conn, 3)).0, "waiting");
    assert_eq!(fixture.read(|conn| state(conn, split)), "testing");
    choose(&fixture, split, &[3], false).await;
    fixture.no_call().await;
    assert_eq!(fixture.read(|conn| state(conn, split)), "few");
    fixture.shutdown().await;
}

#[tokio::test]
async fn a_choice_taken_back_before_its_request_leaves_keeps_it_at_home() {
    let (mut fixture, split) = chosen(&[1, 3]).await;
    start_test(&fixture, split, &[(1, 0), (3, TOMORROW)]);
    let other_way = fixture.read(|conn| choice(&fixture, conn, split, &[1], false));
    change_before_the_request_leaves(&mut fixture, other_way).await;
    assert_eq!(fixture.read(|conn| row(conn, 1)).0, "failed");
    fixture.clock.set(NOW + 46);
    fixture.no_call().await;
    fixture.shutdown().await;
}

/// The answer comes after the change. It counts for nothing.
#[tokio::test]
async fn an_answer_about_a_choice_that_the_person_took_back_is_dropped() {
    let (mut fixture, split) = chosen(&[1, 3]).await;
    start_test(&fixture, split, &[(1, 0), (3, TOMORROW)]);
    fixture.service.wake().await.unwrap();
    let test = fixture.call().await;
    assert!(is_test(&test, split));
    choose(&fixture, split, &[1], false).await;
    assert!(test.complete());
    fixture.no_call().await;
    let failed = ("failed".into(), None, None, None);
    assert_eq!(fixture.read(|conn| row(conn, 1)), failed);
    fixture.shutdown().await;
}
