//! How a row of a test ends.

use super::lane::*;
use super::*;

/// Ask the next conversation of the test. This model answers.
pub(super) fn answer_as(conn: &mut Connection, name: &str) -> i64 {
    let id = due(conn, NOW).unwrap();
    let claimed = claim_test(conn, id, NOW).unwrap();
    send(conn, &claimed, NOW);
    let mut batch = three_answers(&claimed, 0.2, Some(0.7), Some(0.9));
    name.clone_into(&mut batch.model);
    assert!(answer(conn, &claimed, &batch));
    id
}

pub(super) fn model(conn: &Connection, split: SplitId) -> Option<String> {
    let sql = "SELECT model FROM split_hint_uses WHERE account_id=1 AND split_id=?1";
    conn.query_row(sql, [split.to_string()], |row| row.get(0))
        .unwrap()
}

#[test]
fn a_test_with_a_missing_answer_fails() {
    for (soft, firm) in [(None, Some(0.9)), (Some(0.7), None)] {
        let (mut conn, _, split) = running_test(&[20]);
        let claimed = claim_test(&mut conn, 20, NOW).unwrap();
        send(&mut conn, &claimed, NOW);
        let batch = three_answers(&claimed, 0.2, soft, firm);
        assert!(answer(&mut conn, &claimed, &batch));
        assert_eq!(row(&conn, 20, split).0, "failed");
        assert_eq!(due(&conn, NOW), None);
    }
}

/// An hour after the first try, and a day after the second. Nothing of the test stays in the
/// queue for the time when this mail comes back to the Inbox.
#[test]
fn a_test_is_tried_three_times_and_never_shows_an_error() {
    let (mut conn, _, split) = running_test(&[20]);
    let before = kinds(&conn, 20);
    let mut now = NOW;
    for rest in [HOUR, 24 * HOUR, HOUR] {
        assert_eq!(due(&conn, now), Some(20));
        assert_eq!(row(&conn, 20, split).0, "waiting");
        let claimed = claim_test(&mut conn, 20, now).unwrap();
        send(&mut conn, &claimed, now);
        no_answer(&mut conn, &claimed, FailureKind::Transient, now);
        assert_eq!(queued(&conn, 20), ("queued".to_owned(), true, 0));
        assert_eq!(kinds(&conn, 20), before);
        assert_eq!(due(&conn, now + rest - 1), None);
        now += rest;
    }
    assert_eq!(row(&conn, 20, split).0, "failed");
    assert_eq!(due(&conn, now), None);
}

/// Rail stops in the middle of the request, each time. The row ends in this case too.
#[test]
fn a_request_without_an_end_counts_as_a_try() {
    let (mut conn, _, split) = running_test(&[20]);
    let mut now = NOW;
    for rest in [HOUR, 24 * HOUR, HOUR] {
        let claimed = claim_test(&mut conn, 20, now).unwrap();
        send(&mut conn, &claimed, now);
        assert_eq!(queued(&conn, 20), ("leased".to_owned(), true, 0));
        assert_eq!(due(&conn, now + rest - 1), None);
        now += rest;
    }
    assert_eq!(due(&conn, now), Some(20));
    assert!(claim_test(&mut conn, 20, now).is_none());
    assert_eq!(row(&conn, 20, split).0, "failed");
}

/// Five conversations are the smallest test. Ten requests fail, and it still gets all answers.
#[test]
fn an_outage_does_not_use_a_test_up() {
    let ids = [20, 21, 22, 23, 24];
    let (mut conn, _, split) = running_test(&ids);
    let mut now = NOW;
    for rest in [HOUR, 24 * HOUR] {
        let mut asked = Vec::new();
        for _ in ids {
            let id = due(&conn, now).unwrap();
            let claimed = claim_test(&mut conn, id, now).unwrap();
            send(&mut conn, &claimed, now);
            no_answer(&mut conn, &claimed, FailureKind::Transient, now);
            asked.push(id);
            // The longest time that Rail waits in an outage before it asks again.
            now += 300;
        }
        asked.sort_unstable();
        assert_eq!(asked, ids, "each conversation gets its turn");
        now += rest;
    }
    for _ in ids {
        let id = due(&conn, now).unwrap();
        let claimed = claim_test(&mut conn, id, now).unwrap();
        send(&mut conn, &claimed, now);
        let batch = three_answers(&claimed, 0.2, Some(0.7), Some(0.9));
        assert!(write(&mut conn, |tx| complete(
            tx,
            &claimed.lease,
            &batch,
            now
        )));
    }
    for id in ids {
        assert_eq!(row(&conn, id, split).0, "answered", "{id}");
    }
}

/// After more than a day without Jev each conversation has had its three tries, and the test ends.
#[test]
fn a_very_long_outage_ends_a_test_as_too_few() {
    let ids = [20, 21, 22, 23, 24];
    let (mut conn, mut snapshot, split) = running_test(&ids);
    keep_only(&mut conn, &mut snapshot, split);
    let mut now = NOW;
    for rest in [HOUR, 24 * HOUR, HOUR] {
        assert_eq!(steps_at(&mut conn, now), 0, "the test still runs");
        for _ in ids {
            let id = due(&conn, now).unwrap();
            let claimed = claim_test(&mut conn, id, now).unwrap();
            send(&mut conn, &claimed, now);
            no_answer(&mut conn, &claimed, FailureKind::Transient, now);
            // The longest time that Rail waits in an outage before it asks again.
            now += 300;
        }
        now += rest;
    }
    assert_eq!(due(&conn, now), None);
    assert_eq!(steps_at(&mut conn, now), 1);
    assert_eq!(known(&conn, split).unwrap().0, "few");
}

/// The request for another split of this mail failed for good, and the window shows that. The
/// test does not touch it: the person has a day to try the mail again. Then the row fails.
#[test]
fn a_mail_with_a_failed_request_does_not_hold_the_test() {
    let (mut conn, snapshot, split) = running_test(&[21]);
    mail(&mut conn, 1, 20, NEWS);
    file(&mut conn, &snapshot, 20, split, true);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    send(&mut conn, &claimed, NOW);
    no_answer(&mut conn, &claimed, FailureKind::Permanent, NOW);
    let failed = ("error".to_owned(), false, 1);
    assert_eq!(queued(&conn, 20), failed);
    wait(&conn, 20, split);
    assert_eq!(due(&conn, NOW), Some(20));
    assert!(claim_test(&mut conn, 20, NOW).is_none());
    // The other conversation gets its turn.
    assert_eq!(due(&conn, NOW), Some(21));
    let claimed = claim_test(&mut conn, 21, NOW).unwrap();
    send(&mut conn, &claimed, NOW);
    let batch = three_answers(&claimed, 0.2, Some(0.7), Some(0.9));
    assert!(answer(&mut conn, &claimed, &batch));
    for (now, expected) in [(NOW + HOUR, "waiting"), (NOW + 25 * HOUR, "failed")] {
        assert_eq!(due(&conn, now - 1), None);
        assert_eq!(due(&conn, now), Some(20));
        assert!(claim_test(&mut conn, 20, now).is_none());
        assert_eq!(row(&conn, 20, split).0, expected);
        assert_eq!(queued(&conn, 20), failed);
    }
}

/// The worker looks at a test again only when the view changed.
#[test]
fn each_end_of_a_row_changes_the_view() {
    let revision = |conn: &Connection| runtime(conn).unwrap().view_revision;
    let (mut conn, _, split) = running_test(&[20, 21, 22]);
    let claimed = claim_test(&mut conn, 20, NOW).unwrap();
    send(&mut conn, &claimed, NOW);
    let before = revision(&conn);
    let batch = three_answers(&claimed, 0.2, Some(0.7), Some(0.9));
    assert!(answer(&mut conn, &claimed, &batch));
    assert!(revision(&conn) > before, "an answer");

    let claimed = claim_test(&mut conn, 21, NOW).unwrap();
    send(&mut conn, &claimed, NOW);
    let before = revision(&conn);
    no_answer(&mut conn, &claimed, FailureKind::Permanent, NOW);
    assert!(revision(&conn) > before, "no answer");

    conn.execute(
        "UPDATE messages SET body_text='Another text.' WHERE thread_id=22",
        [],
    )
    .unwrap();
    mark_fetched_thread_bodies(&conn, 22);
    let before = revision(&conn);
    assert!(claim_test(&mut conn, 22, NOW).is_none());
    assert_eq!(row(&conn, 22, split).0, "failed");
    assert!(revision(&conn) > before, "another text");
}

#[test]
fn an_answer_that_nobody_can_read_fails_and_a_refused_key_does_not() {
    for (kind, expected) in [
        (FailureKind::InvalidResponse, "failed"),
        (FailureKind::Permanent, "failed"),
        (FailureKind::InputLimited, "failed"),
        (FailureKind::AuthFailed, "waiting"),
    ] {
        let (mut conn, _, split) = running_test(&[20]);
        let claimed = claim_test(&mut conn, 20, NOW).unwrap();
        send(&mut conn, &claimed, NOW);
        no_answer(&mut conn, &claimed, kind, NOW);
        assert_eq!(row(&conn, 20, split).0, expected, "{kind:?}");
        assert_eq!(
            queued(&conn, 20),
            ("queued".to_owned(), true, 0),
            "{kind:?}"
        );
    }
}

/// The person changed the test while a request runs, so its rows are new. The end of this request
/// says nothing about them.
#[test]
fn a_test_that_starts_again_during_a_request_asks_again() {
    for is_answered in [true, false] {
        let (mut conn, _, split) = running_test(&[20]);
        let claimed = claim_test(&mut conn, 20, NOW).unwrap();
        send(&mut conn, &claimed, NOW);
        conn.execute("DELETE FROM split_hint_tests", []).unwrap();
        wait(&conn, 20, split);
        conn.execute("UPDATE split_hint_tests SET direction=-1", [])
            .unwrap();
        if is_answered {
            let batch = three_answers(&claimed, 0.2, Some(0.7), Some(0.9));
            assert!(answer(&mut conn, &claimed, &batch));
        } else {
            no_answer(&mut conn, &claimed, FailureKind::Permanent, NOW);
        }
        assert_eq!(
            row(&conn, 20, split),
            ("waiting".to_owned(), None, None, None)
        );
        assert_eq!(due(&conn, NOW), Some(20));
    }
}

/// The answers of two models are not one comparison.
#[test]
fn a_test_that_gets_another_model_asks_its_conversations_again() {
    let (mut conn, snapshot, split) = running_test(&[20, 21]);
    let other = snapshot.definitions[1].id;
    assert_eq!(model(&conn, split), None);
    assert_eq!(answer_as(&mut conn, MODEL), 20);
    assert_eq!(model(&conn, split).as_deref(), Some(MODEL));
    // Another split has its own test and its own model.
    start_test(&conn, other);
    mail(&mut conn, 1, 22, NEWS);
    file(&mut conn, &snapshot, 22, other, true);
    wait(&conn, 22, other);
    let done = "UPDATE split_hint_tests SET state='answered',plain=0.2,soft=0.7,firm=0.9
                WHERE thread_id=22";
    conn.execute(done, []).unwrap();

    assert_eq!(answer_as(&mut conn, "jev-1.16.0"), 21);
    assert_eq!(model(&conn, split).as_deref(), Some("jev-1.16.0"));
    assert_eq!(
        row(&conn, 20, split),
        ("waiting".to_owned(), None, None, None)
    );
    assert_eq!(row(&conn, 21, split).0, "answered");
    assert_eq!(row(&conn, 22, other).0, "answered");
    assert_eq!(model(&conn, other), None);
    assert_eq!(answer_as(&mut conn, "jev-1.16.0"), 20);
    assert_eq!(due(&conn, NOW), None);
}

/// A provider that answers with two models in turn does not keep the test alive.
#[test]
fn a_conversation_is_sent_three_times_at_most_when_the_model_changes() {
    let (mut conn, _, split) = running_test(&[20, 21]);
    let mut requests = 0;
    while let Some(id) = due(&conn, NOW) {
        assert!(requests < 10, "the test does not end");
        if let Some(claimed) = claim_test(&mut conn, id, NOW) {
            requests += 1;
            send(&mut conn, &claimed, NOW);
            let mut batch = three_answers(&claimed, 0.2, Some(0.7), Some(0.9));
            batch.model = format!("jev-{}", requests % 2);
            assert!(answer(&mut conn, &claimed, &batch));
        }
    }
    assert!(requests <= 6, "{requests}");
    let ends = [20, 21].map(|id| row(&conn, id, split).0);
    assert!(ends.contains(&"answered".to_owned()), "{ends:?}");
    assert!(!ends.contains(&"waiting".to_owned()), "{ends:?}");
}

/// Jev answers only what this request asked.
#[test]
fn a_test_refuses_an_answer_that_nobody_asked_for() {
    let (mut conn, snapshot, split) = running_test(&[20]);
    let other = snapshot.definitions[1].id;
    let claimed = claim_test(&mut conn, 20, NOW).unwrap();
    send(&mut conn, &claimed, NOW);
    let good = three_answers(&claimed, 0.2, Some(0.7), Some(0.9));
    let mut of_another_split = good.clone();
    of_another_split
        .hinted
        .insert(other, BTreeMap::from([(HintForm::Soft, 0.5)]));
    let mut no_probability = good.clone();
    no_probability.hinted.insert(
        split,
        BTreeMap::from([(HintForm::Soft, 1.5), (HintForm::Firm, 0.9)]),
    );
    for batch in [of_another_split, no_probability] {
        let tx = conn.transaction().unwrap();
        assert_eq!(
            complete(&tx, &claimed.lease, &batch, NOW).unwrap_err(),
            SplitStoreError::InvalidInput
        );
    }
    assert!(answer(&mut conn, &claimed, &good));
}
