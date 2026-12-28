//! Which conversation a test asks next, and what goes into its request.

use super::lane::*;
use super::*;
use crate::store::splits::hints::lane::{claim as claim_lane, due_test};
use crate::store::splits::jobs::job;

/// A second split tests its hint too, with this conversation outside the Inbox.
fn second_test(conn: &mut Connection, snapshot: &SplitSnapshot, id: i64) -> SplitId {
    let other = snapshot.definitions[1].id;
    start_test(conn, other);
    mail(conn, 1, id, NEWS);
    file(conn, snapshot, id, other, true);
    archive(conn, id);
    wait(conn, id, other);
    other
}

/// The test of this split began at this time.
fn began(conn: &Connection, split: SplitId, at: i64) {
    let change = "UPDATE split_hint_uses SET decided_at=?2 WHERE split_id=?1";
    let changed = conn.execute(change, params![split.to_string(), at]);
    assert_eq!(changed.unwrap(), 1);
}

/// The worker names the accounts whose mail it may read now. A test of another account waits,
/// also when it is the older one.
#[test]
fn a_test_asks_only_for_the_named_accounts() {
    let (mut conn, snapshot, split) = running_test(&[20]);
    allow(&conn, 2);
    let of_the_other_account = "INSERT INTO split_hint_uses
            (account_id,split_id,question_hash,state,choices,decided_at)
        SELECT 2,split_id,question_hash,state,choices,decided_at+1 FROM split_hint_uses";
    conn.execute(of_the_other_account, []).unwrap();
    mail(&mut conn, 2, 40, NEWS);
    file(&mut conn, &snapshot, 40, split, true);
    archive(&mut conn, 40);
    wait(&conn, 40, split);
    let asked = |accounts: &[i64]| {
        let next = due_test(&conn, accounts, NOW).unwrap();
        next.map(|thread| (thread.account_id, thread.thread_id))
    };
    assert_eq!(asked(&[1, 2]), Some((1, 20)));
    assert_eq!(asked(&[1]), Some((1, 20)));
    assert_eq!(asked(&[2]), Some((2, 40)));
    assert_eq!(asked(&[]), None);
}

/// One request at a time goes out, so a later test does not hold the first one up.
#[test]
fn the_test_that_began_first_goes_first() {
    let (mut conn, snapshot, split) = running_test(&[20]);
    let other = second_test(&mut conn, &snapshot, 21);
    began(&conn, split, NOW - 60);
    began(&conn, other, NOW - 50);
    assert_eq!(due(&conn, NOW), Some(20));
    began(&conn, split, NOW - 40);
    assert_eq!(due(&conn, NOW), Some(21));
}

/// The sync removed the conversation after the worker read it. That is no fault of the store.
#[test]
fn a_conversation_that_is_gone_is_not_asked() {
    let (mut conn, ..) = running_test(&[20, 21]);
    let input = present(&conn, 20);
    conn.execute("DELETE FROM threads WHERE id=20", []).unwrap();
    let claimed = write(&mut conn, |tx| {
        claim_lane(tx, &input.thread, Some(&input), NOW)
    });
    assert!(claimed.is_none());
    assert_eq!(due(&conn, NOW), Some(21));
}

/// The first request about this mail failed, so its row rests for an hour. Then a second split
/// begins its test with the same mail, and its question goes alone.
#[test]
fn a_row_that_rests_stays_out_of_the_request_of_another_split() {
    let (mut conn, snapshot, split) = running_test(&[20]);
    let claimed = claim_test(&mut conn, 20, NOW).unwrap();
    send(&mut conn, &claimed, NOW);
    no_answer(&mut conn, &claimed, FailureKind::Transient, NOW);
    let other = snapshot.definitions[1].id;
    also_filed(&mut conn, &snapshot, 20, other);
    // The outage is over, and the hour is not.
    let now = NOW + 60;
    assert_eq!(due(&conn, now), Some(20));
    let claimed = claim_test(&mut conn, 20, now).unwrap();
    let asked: Vec<_> = claimed.lease.question_hashes.keys().copied().collect();
    assert_eq!(asked, [other]);
    assert_eq!(row(&conn, 20, split).0, "waiting");
}

/// The mail leaves the Inbox while its own request runs. Jev can still answer it, so a test does
/// not send the same mail a second time before that request has ended.
#[test]
fn a_test_waits_for_the_end_of_the_request_about_the_mail_itself() {
    let (mut conn, snapshot, split) = running_test(&[]);
    mail(&mut conn, 1, 20, NEWS);
    file(&mut conn, &snapshot, 20, split, true);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    send(&mut conn, &claimed, NOW);
    archive(&mut conn, 20);
    wait(&conn, 20, split);
    assert_eq!(queued(&conn, 20), ("queued".to_owned(), true, 1));
    let end = claimed.lease_until;
    assert_eq!(due(&conn, end - 1), None);
    assert!(claim_test(&mut conn, 20, end - 1).is_none());
    assert_eq!(due(&conn, end), Some(20));
    assert!(claim_test(&mut conn, 20, end).is_some());
}

/// Rules for the sender decided about these mails when they came, so they never waited for Jev.
/// The queue does not see the request of the test, and no second test starts beside it.
#[test]
fn a_mail_that_never_waited_for_jev_gets_a_hidden_place_in_the_queue() {
    let (mut conn, snapshot, split) = running_test(&[]);
    mail(&mut conn, 1, 11, NEWS);
    for definition in &snapshot.definitions {
        let mut rule = change(&conn, &snapshot, 11, definition.id, true);
        rule.scope = SplitScope::Sender;
        write(&mut conn, |tx| route(tx, &rule, NOW));
    }
    for id in [20, 21] {
        mail(&mut conn, 1, id, NEWS);
        file(&mut conn, &snapshot, id, split, true);
        archive(&mut conn, id);
        wait(&conn, id, split);
        assert!(job(&conn, id).unwrap().is_none(), "{id} has no place yet");
    }
    let claimed = claim_test(&mut conn, 20, NOW).unwrap();
    assert_eq!(queued(&conn, 20), ("leased".to_owned(), true, 0));
    assert_eq!(due(&conn, NOW), None);
    assert!(claim_test(&mut conn, 21, NOW).is_none());
    send(&mut conn, &claimed, NOW);
    let batch = three_answers(&claimed, 0.2, Some(0.7), Some(0.9));
    assert!(answer(&mut conn, &claimed, &batch));
    assert_eq!(queued(&conn, 20), ("queued".to_owned(), true, 0));
    assert_eq!(due(&conn, NOW), Some(21));
}

/// One request has room for six splits. The split whose test began last waits for the next one.
#[test]
fn the_newest_of_seven_tests_waits_for_the_next_request() {
    let (mut conn, snapshot) = seven_splits();
    let newest = snapshot.definitions[3].id;
    began(&conn, newest, NOW - 10);
    let first = claim_test(&mut conn, 20, NOW).unwrap();
    assert_eq!(first.lease.question_hashes.len(), 6);
    assert!(!first.lease.question_hashes.contains_key(&newest));
    send(&mut conn, &first, NOW);
    let batch = three_answers(&first, 0.2, Some(0.7), Some(0.9));
    assert!(answer(&mut conn, &first, &batch));
    let rest = claim_test(&mut conn, 20, NOW).unwrap();
    let asked: Vec<_> = rest.lease.question_hashes.keys().copied().collect();
    assert_eq!(asked, [newest]);
}
