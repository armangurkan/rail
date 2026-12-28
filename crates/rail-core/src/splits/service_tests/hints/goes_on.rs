//! The last answer about new mail can end inside a look. A test that had to wait for this mail then
//! goes on at once: no other wake comes.

use super::*;

#[tokio::test]
async fn a_test_goes_on_after_new_mail_that_had_both_places() {
    let (fixture, split) = filed(&[1, 3]).await;
    start_test(&fixture, split, &[(1, 0), (3, TOMORROW)]);
    for id in [9, 11] {
        incident_arrives(&fixture, id, 1, 0).await;
    }
    fixture.evaluator.soon.store(true, Ordering::SeqCst);
    fixture.service.wake().await.unwrap();
    fixture.until(|conn| answered(conn, 1)).await;
    fixture.shutdown().await;
}

#[tokio::test]
async fn a_test_goes_on_after_new_mail_that_ended_an_outage() {
    let (mut fixture, split) = filed(&[1, 3, 5]).await;
    start_test(&fixture, split, &[(1, 0), (3, 0), (5, TOMORROW)]);
    fixture.service.wake().await.unwrap();
    assert!(fixture.call().await.fail(JevErrorKind::Transport));
    // Only the end of a look tells `until` to read again, so the look after the failed request
    // is over here too.
    fixture.until(jev_is_away).await;
    incident_arrives(&fixture, 9, 1, 0).await;
    fixture.evaluator.soon.store(true, Ordering::SeqCst);
    fixture.clock.set(NOW + 30);
    fixture.service.wake().await.unwrap();
    fixture.until(|conn| answered(conn, 3)).await;
    assert!(fixture.read(|conn| rests(conn, 1)));
    fixture.shutdown().await;
}

fn jev_is_away(conn: &Connection) -> bool {
    let row = "SELECT count(*)=1 FROM split_provider_recovery";
    conn.query_row(row, [], |row| row.get(0)).unwrap()
}

/// Rail asked once about this conversation, got no answer and asks again later.
fn rests(conn: &Connection, id: i64) -> bool {
    let row = "SELECT state='waiting' AND tries=1 AND next_at>?2 FROM split_hint_tests
        WHERE thread_id=?1";
    conn.query_row(row, [id, NOW], |row| row.get(0)).unwrap()
}
