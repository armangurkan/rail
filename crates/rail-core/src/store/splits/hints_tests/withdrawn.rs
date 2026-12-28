//! A choice that the person takes back or changes leaves the test of the hint.

use super::lane::{
    HOUR, answer, archive, claim_test, due, row, running_test, send, three_answers, wait,
};
use super::lane_ends::model;
use super::*;
use crate::ops::splits::SplitRulesResetRequest;

/// How a choice stops to stand.
#[derive(Clone, Copy, Debug)]
enum Change {
    Undo,
    /// A new choice needs mail in the Inbox. An Undo does not.
    UndoOutsideTheInbox,
    OtherDirection,
    Reset,
}

const CHANGES: [Change; 4] = [
    Change::Undo,
    Change::UndoOutsideTheInbox,
    Change::OtherDirection,
    Change::Reset,
];

/// The person puts a new mail of the Inbox into the split, and the test wants the answers of Jev
/// for it. Returns the way back.
fn choose(conn: &mut Connection, snapshot: &SplitSnapshot, id: i64, split: SplitId) -> UndoToken {
    mail(conn, 1, id, NEWS);
    let filed = file(conn, snapshot, id, split, true);
    // Jev answers for the other split, so this conversation leaves the queue.
    let claimed = ask(conn, snapshot, id).unwrap();
    assert!(reply(conn, &claimed, 0.9, None));
    wait(conn, id, split);
    filed.undo_token
}

/// A test of the first split runs with conversations 20 and 21 of the Inbox. The person put both
/// into it, and the last value is the way back for 20.
fn two_choices() -> (Connection, SplitSnapshot, SplitId, UndoToken) {
    let (mut conn, snapshot, split) = running_test(&[]);
    let filed = [20, 21].map(|id| choose(&mut conn, &snapshot, id, split));
    (conn, snapshot, split, filed[0])
}

/// The person changes the choice about conversation 20.
fn take_back(
    conn: &mut Connection,
    snapshot: &SplitSnapshot,
    split: SplitId,
    filed: UndoToken,
    change: Change,
) {
    match change {
        Change::Undo => {
            write(conn, |tx| undo(tx, filed, NOW));
        }
        Change::UndoOutsideTheInbox => {
            archive(conn, 20);
            write(conn, |tx| undo(tx, filed, NOW));
        }
        Change::OtherDirection => {
            file(conn, snapshot, 20, split, false);
        }
        Change::Reset => {
            let reset = SplitRulesResetRequest {
                thread: thread_ref(conn, 20).unwrap().unwrap(),
                scope: SplitScope::Conversation,
                split_id: Some(split),
                expected_revision: snapshot.revision.clone(),
                expected_rules_revision: runtime(conn).unwrap().rules_revision,
            };
            write(conn, |tx| reset_rules(tx, &reset, NOW));
        }
    }
}

/// The answers of Jev would be compared with a choice that the person does not make any more. An
/// answer that came before the change goes too.
#[test]
fn a_choice_that_no_longer_stands_leaves_its_test() {
    for (change, is_answered) in CHANGES.into_iter().flat_map(|c| [(c, false), (c, true)]) {
        let case = format!("{change:?}, answered: {is_answered}");
        let (mut conn, snapshot, split, filed) = two_choices();
        if is_answered {
            let claimed = claim_test(&mut conn, 20, NOW).unwrap();
            send(&mut conn, &claimed, NOW);
            let batch = three_answers(&claimed, 0.2, Some(0.7), Some(0.9));
            assert!(answer(&mut conn, &claimed, &batch));
        }
        let before = row(&conn, 20, split);
        assert_eq!(before.0 == "answered", is_answered);
        steps(&mut conn);
        assert_eq!(row(&conn, 20, split), before, "{case}: the choice stands");

        take_back(&mut conn, &snapshot, split, filed, change);
        assert_eq!(steps(&mut conn), 1, "{case}");
        let gone = ("failed".to_owned(), None, None, None);
        assert_eq!(row(&conn, 20, split), gone, "{case}");
        assert_eq!(row(&conn, 21, split).0, "waiting", "{case}");
        assert_eq!(due(&conn, NOW), Some(21), "{case}");
    }
}

/// The person takes the choice back and makes it again, makes it once more, or tells Rail to
/// forget it as an example. The conversation stays filed, and the test compares the filing.
#[test]
fn a_choice_that_stands_again_keeps_its_row() {
    let (mut conn, snapshot, split, filed) = two_choices();
    steps(&mut conn);
    take_back(&mut conn, &snapshot, split, filed, Change::Undo);
    for _ in 0..2 {
        file(&mut conn, &snapshot, 20, split, true);
    }
    assert_eq!(steps(&mut conn), 0);
    note(&conn, 20, split, Some("forgotten"));
    assert_eq!(steps(&mut conn), 0);
    assert_eq!(row(&conn, 20, split).0, "waiting");
    let claimed = claim_test(&mut conn, 20, NOW).unwrap();
    send(&mut conn, &claimed, NOW);
}

/// The choice changes after Rail prepared the request, and before the request leaves.
#[test]
fn a_choice_that_changes_before_the_request_leaves_keeps_it_at_home() {
    for change in CHANGES {
        let (mut conn, snapshot, split, filed) = two_choices();
        let claimed = claim_test(&mut conn, 20, NOW).unwrap();
        take_back(&mut conn, &snapshot, split, filed, change);
        let tx = conn.transaction().unwrap();
        assert_eq!(
            reserve_request(&tx, &claimed.lease, DAY, NOW).unwrap_err(),
            SplitStoreError::StaleLease,
            "{change:?}"
        );
    }
}

/// The person takes the choice back while its request runs. The answer that comes then is about a
/// choice that nobody makes any more.
#[test]
fn a_late_answer_does_not_bring_a_choice_back_into_its_test() {
    let (mut conn, snapshot, split, filed) = two_choices();
    let claimed = claim_test(&mut conn, 20, NOW).unwrap();
    send(&mut conn, &claimed, NOW);
    take_back(&mut conn, &snapshot, split, filed, Change::Undo);
    steps(&mut conn);
    let gone = ("failed".to_owned(), None, None, None);
    assert_eq!(row(&conn, 20, split), gone);
    let batch = three_answers(&claimed, 0.2, Some(0.7), Some(0.9));
    assert!(
        answer(&mut conn, &claimed, &batch),
        "the request still counts"
    );
    assert_eq!(row(&conn, 20, split), gone);
}

/// Rail judged the test without the choice that the person took back, and the hint is in use. Then
/// the late answer comes from another model. The hint keeps the model that passed the test.
#[test]
fn a_late_answer_does_not_change_the_model_of_a_hint_in_use() {
    let (mut conn, snapshot, split, filed) = two_choices();
    for id in 22..=25 {
        choose(&mut conn, &snapshot, id, split);
    }
    for id in 21..=25 {
        let claimed = claim_test(&mut conn, id, NOW).unwrap();
        send(&mut conn, &claimed, NOW);
        let batch = three_answers(&claimed, 0.1, Some(0.9), Some(0.9));
        assert!(answer(&mut conn, &claimed, &batch));
    }
    let late = claim_test(&mut conn, 20, NOW).unwrap();
    send(&mut conn, &late, NOW);
    take_back(&mut conn, &snapshot, split, filed, Change::Undo);
    steps(&mut conn);
    let result = known(&conn, split).unwrap();
    assert_eq!((result.0.as_str(), result.3), ("in_use", [5, 5, 0, 0]));
    let mut batch = three_answers(&late, 0.1, Some(0.9), Some(0.9));
    batch.model = "jev-1.16.0".to_owned();
    assert!(answer(&mut conn, &late, &batch));
    assert_eq!(known(&conn, split).unwrap(), result);
    assert_eq!(model(&conn, split).as_deref(), Some(MODEL));
}

/// A request asks two splits about one conversation. The person took one of these choices back, so
/// the request stays at home, and the next one asks the other split alone.
#[test]
fn one_changed_choice_leaves_the_other_split_in_its_test() {
    let (mut conn, snapshot, split, filed) = two_choices();
    let other = snapshot.definitions[1].id;
    lane::start_test(&conn, other);
    file(&mut conn, &snapshot, 20, other, true);
    wait(&conn, 20, other);
    let claimed = claim_test(&mut conn, 20, NOW).unwrap();
    assert_eq!(claimed.request.questions.len(), 2);
    take_back(&mut conn, &snapshot, split, filed, Change::OtherDirection);
    let tx = conn.transaction().unwrap();
    assert_eq!(
        reserve_request(&tx, &claimed.lease, DAY, NOW).unwrap_err(),
        SplitStoreError::StaleLease
    );
    drop(tx);
    steps(&mut conn);
    assert_eq!(row(&conn, 20, split).0, "failed");
    let later = NOW + HOUR;
    let claimed = claim_test(&mut conn, 20, later).unwrap();
    let asked: Vec<_> = claimed.lease.question_hashes.keys().copied().collect();
    assert_eq!(asked, [other]);
}

/// The last answer of the test came, and the person takes a choice back before Rail compares.
#[test]
fn a_choice_that_was_taken_back_is_not_compared() {
    let (mut conn, snapshot, split, filed) = two_choices();
    for id in 22..=25 {
        choose(&mut conn, &snapshot, id, split);
    }
    for id in 20..=25 {
        let claimed = claim_test(&mut conn, id, NOW).unwrap();
        send(&mut conn, &claimed, NOW);
        let batch = three_answers(&claimed, 0.1, Some(0.9), Some(0.9));
        assert!(answer(&mut conn, &claimed, &batch));
    }
    take_back(&mut conn, &snapshot, split, filed, Change::Undo);
    steps(&mut conn);
    let (state, _, _, numbers) = known(&conn, split).unwrap();
    assert_eq!((state.as_str(), numbers), ("in_use", [5, 5, 0, 0]));
}

/// The person took mail out of the split, and takes this choice back. Then there is no choice, and
/// not one that leaves the mail out.
#[test]
fn a_choice_against_the_split_that_was_taken_back_leaves_its_test() {
    let (mut conn, snapshot, split) = running_test(&[]);
    choose(&mut conn, &snapshot, 21, split);
    mail(&mut conn, 1, 20, NEWS);
    let filed = file(&mut conn, &snapshot, 20, split, false);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    assert!(reply(&mut conn, &claimed, 0.9, None));
    wait(&conn, 20, split);
    steps(&mut conn);
    assert_eq!(row(&conn, 20, split).0, "waiting");
    take_back(&mut conn, &snapshot, split, filed.undo_token, Change::Undo);
    assert_eq!(steps(&mut conn), 1);
    let states = [20, 21].map(|id| row(&conn, id, split).0);
    assert_eq!(states, ["failed", "waiting"]);
}

#[test]
fn a_test_without_a_choice_that_stands_ends() {
    let (mut conn, snapshot, split, filed) = two_choices();
    steps(&mut conn);
    take_back(&mut conn, &snapshot, split, filed, Change::Undo);
    file(&mut conn, &snapshot, 21, split, false);
    // One step for both rows, and one for the end of the test.
    assert_eq!(steps(&mut conn), 2);
    let (state, form, _, numbers) = known(&conn, split).unwrap();
    assert_eq!((state.as_str(), form, numbers), ("few", None, [0; 4]));
    let left = "SELECT count(*) FROM split_hint_tests";
    let left: i64 = conn.query_row(left, [], |row| row.get(0)).unwrap();
    assert_eq!(left, 0);
}
