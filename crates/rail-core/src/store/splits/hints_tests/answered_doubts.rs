//! Whether the doubts of Jev help: what the person said about them decides.

use ResolutionSource::Personal;

use std::ops::Range;

use super::doubts::{Store, alert_from, check, habit, lessons_from};
use super::*;
use crate::store::splits::hints::doubts::help;

/// Jev questions one mail of each new sender: alert 300 of the first one, alert 301 of the next.
fn question(store: &mut Store, senders: Range<i64>) {
    for n in senders {
        let sender = format!("news{n}@example.test");
        habit(store, [100 + n, 200 + n], &sender, false);
        check(store, 300 + n, &sender, 0.5, Some(0.05));
        assert_eq!(doubt(&store.0, 300 + n), Some((1, true)), "round {n}");
    }
}

/// Jev questions one mail of each new sender. The person answers with this choice, and Rail looks
/// at the hints.
fn answer_doubts(store: &mut Store, answers: &[bool]) {
    for (n, included) in (0..).zip(answers) {
        question(store, n..n + 1);
        file(&mut store.0, &store.1, 300 + n, store.2, *included);
        steps(&mut store.0);
    }
}

/// Whether the doubts of Jev help in the split of this store.
fn helps(store: &Store) -> bool {
    help(&store.0, 1, &store.2.to_string()).unwrap()
}

/// Whether Rail asks Jev about the next mail that a lesson files, here of a new sender.
fn checks_the_next(store: &mut Store) -> bool {
    habit(store, [13, 14], NEWS, false);
    let (conn, snapshot, split) = store;
    alert_from(conn, 20, NEWS, NOW);
    assert_eq!(source(conn, 20, *split), Personal);
    let claimed = ask(conn, snapshot, 20);
    claimed.is_some_and(|claimed| claimed.lease.hints.contains_key(split))
}

#[test]
fn three_answers_against_jev_end_the_checks() {
    let mut store = lessons_from(true, NOW - 90);
    answer_doubts(&mut store, &[true, true, true]);
    assert!(!checks_the_next(&mut store));
}

#[test]
fn checks_go_on_while_doubts_help() {
    for answers in [
        &[true, true][..],
        &[false, false, false, true, true, true][..],
    ] {
        let mut store = lessons_from(true, NOW - 90);
        answer_doubts(&mut store, answers);
        assert!(checks_the_next(&mut store), "{answers:?}");
    }
}

/// The same for lessons that keep mail out: here the answer "not in this split" is against Jev.
#[test]
fn answers_against_jev_about_an_out_lesson_end_the_checks_too() {
    for (included, expected) in [(false, false), (true, true)] {
        let mut store = lessons_from(false, NOW - 90);
        for n in 0..3 {
            let sender = format!("news{n}@example.test");
            habit(&mut store, [100 + n, 200 + n], &sender, true);
            check(&mut store, 300 + n, &sender, 0.5, Some(0.95));
            file(&mut store.0, &store.1, 300 + n, store.2, included);
            steps(&mut store.0);
        }
        assert_eq!(checks_the_next(&mut store), expected, "{included}");
    }
}

#[test]
fn a_check_on_its_way_starts_no_doubt_after_the_third_answer() {
    let mut store = lessons_from(true, NOW - 90);
    answer_doubts(&mut store, &[true, true]);
    // Jev questions a third mail, and a fourth question is on its way when the person answers.
    habit(&mut store, [13, 14], NEWS, false);
    check(&mut store, 20, NEWS, 0.5, Some(0.05));
    let other = "letters@example.test";
    habit(&mut store, [15, 16], other, false);
    let (mut conn, snapshot, split) = store;
    alert_from(&mut conn, 21, other, NOW);
    let claimed = ask(&mut conn, &snapshot, 21).unwrap();
    assert_eq!(claimed.lease.hints[&split].arm, HintArm::Check);
    file(&mut conn, &snapshot, 20, split, true);
    assert!(reply(&mut conn, &claimed, 0.5, Some(0.05)));
    assert_eq!(doubt(&conn, 21), None);
    assert_eq!(source(&conn, 21, split), Personal);
    assert!(!waits(&conn, 21));
}

/// A doubt can start in the second in which the hint passed its test.
#[test]
fn a_doubt_in_the_second_of_the_result_counts() {
    let mut store = lessons_from(true, NOW - 90);
    answer_doubts(&mut store, &[true, true, true]);
    for (result, expected) in [(NOW, false), (NOW + 1, true)] {
        let passed = "UPDATE split_hint_uses SET decided_at=?1 WHERE state='in_use'";
        assert_eq!(store.0.execute(passed, [result]).unwrap(), 1);
        assert_eq!(helps(&store), expected, "{result}");
    }
}

/// Three answers were for Jev, and the person took them back. The three against it are left.
#[test]
fn an_answer_that_the_person_took_back_does_not_count() {
    let mut store = lessons_from(true, NOW - 90);
    question(&mut store, 0..6);
    for id in 300..303 {
        let choice = file(&mut store.0, &store.1, id, store.2, false);
        write(&mut store.0, |tx| undo(tx, choice.undo_token, NOW));
    }
    let taken_back = "SELECT count(*) FROM split_rules WHERE decision='cleared'";
    let taken_back = store.0.query_row(taken_back, [], |row| row.get(0));
    assert_eq!(taken_back, Ok(3));
    assert!(helps(&store));
    for id in 303..306 {
        file(&mut store.0, &store.1, id, store.2, true);
    }
    assert!(!helps(&store));
}

#[test]
fn answers_about_one_split_do_not_end_the_checks_of_another_one() {
    let mut store = lessons_from(true, NOW - 90);
    let first = store.2;
    store.2 = store.1.definitions[1].id;
    for id in [11, 12] {
        teach(&mut store.0, &store.1, id, store.2);
    }
    put_in_use(&store.0, store.2, HintForm::Soft);
    answer_doubts(&mut store, &[true, true, true]);
    assert!(!helps(&store));
    store.2 = first;
    assert!(helps(&store));
}

/// The person files the questioned mail into another split too. That says nothing about the doubt.
#[test]
fn a_choice_for_another_split_is_no_answer_to_a_doubt() {
    let mut store = lessons_from(true, NOW - 90);
    question(&mut store, 0..3);
    let other = store.1.definitions[1].id;
    for (split, expected) in [(other, true), (store.2, false)] {
        for id in 300..303 {
            file(&mut store.0, &store.1, id, split, true);
        }
        assert_eq!(helps(&store), expected);
    }
}

#[test]
fn a_new_test_starts_the_count_again() {
    let mut store = lessons_from(true, NOW - 90);
    answer_doubts(&mut store, &[true, true, true]);
    let later = "UPDATE split_hint_uses SET decided_at=?1 WHERE state='in_use'";
    assert_eq!(store.0.execute(later, [NOW + 1]).unwrap(), 1);
    habit(&mut store, [13, 14], NEWS, false);
    let (mut conn, snapshot, split) = store;
    // The next mail comes after the new start.
    alert_from(&mut conn, 20, NEWS, NOW + 2);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    assert_eq!(claimed.lease.hints[&split].arm, HintArm::Check);
    assert!(reply(&mut conn, &claimed, 0.5, Some(0.05)));
    assert_eq!(doubt(&conn, 20), Some((1, true)));
}
