//! The list of the mail that waits for a word of the person.

use ResolutionKind::{Included, Uncertain};
use ResolutionSource::{Model, Personal};

use super::doubts::{alert_from, asked, check, disagreement, doubted, verdict};
use super::*;
use crate::store::splits::hints::doubts::waiting;

#[test]
fn the_waiting_list_has_the_newest_mail_first_and_counts_all() {
    let mut store = doubted();
    for id in [21, 22] {
        check(&mut store, id, NEWS, 0.5, Some(0.05));
    }
    let conn = &store.0;
    conn.execute("UPDATE threads SET last_date=?1 WHERE id=21", [NOW + 5])
        .unwrap();
    assert_eq!(asked(conn), (vec![21, 22], 3));
    assert_eq!(waiting(conn, &[2]).unwrap().total, 0, "another account");
    assert_eq!(waiting(conn, &[]).unwrap().total, 0, "no account");
}

#[test]
fn mail_that_the_person_does_not_see_in_the_inbox_does_not_wait() {
    let archived = &["DELETE FROM message_folders WHERE message_id=20"][..];
    let snoozed = &[
        "INSERT INTO outbox(id,account_id,kind,payload,client_token)
         VALUES(1,1,'move','{}','snooze')",
        "INSERT INTO snoozes(account_id,thread_remote,until,archive_row,created_at)
         SELECT account_id,remote_id,1800000000,1,1 FROM threads WHERE id=20",
    ][..];
    let switched_off = &["UPDATE split_definitions SET enabled=0"][..];
    for hidden in [archived, snoozed, switched_off] {
        let (conn, _, _) = doubted();
        for change in hidden {
            assert!(conn.execute(change, []).unwrap() > 0, "{change}");
        }
        assert_eq!(asked(&conn), (vec![], 0), "{hidden:?}");
    }
}

/// The person changed the question of the split. What Jev said was about the earlier one.
#[test]
fn a_doubt_about_an_earlier_question_does_not_wait() {
    let (mut conn, mut snapshot, _) = doubted();
    snapshot.definitions[0].question = "Is this a newsletter?".to_owned();
    snapshot.revision = ConfigRevision::from_bytes(b"another question");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    assert_eq!(doubt(&conn, 20), Some((1, true)), "before the next step");
    assert_eq!(asked(&conn), (vec![], 0));
}

/// Lessons file alert 20 into both splits, and Jev says that it belongs into none of them.
pub(super) fn questioned_in_two_splits() -> (Connection, SplitSnapshot, [SplitId; 2]) {
    let mut store = disagreement(true);
    let other = store.1.definitions[1].id;
    for id in [11, 12] {
        teach(&mut store.0, &store.1, id, other);
    }
    for id in [13, 14] {
        file(&mut store.0, &store.1, id, other, false);
    }
    put_in_use(&store.0, other, HintForm::Soft);
    check(&mut store, 20, NEWS, 0.5, Some(0.05));
    let (conn, snapshot, split) = store;
    (conn, snapshot, [split, other])
}

/// The list names always the same one of the two splits. The person answers for one split at a
/// time, and the question about the other one stays.
#[test]
fn a_mail_that_jev_questions_in_two_splits_waits_once() {
    for is_second_first in [false, true] {
        let (mut conn, snapshot, mut splits) = questioned_in_two_splits();
        let named = waiting(&conn, &[1]).unwrap().first;
        assert_eq!(
            Some(named[0].split_id),
            splits.into_iter().min_by_key(SplitId::to_string)
        );
        if is_second_first {
            splits.reverse();
        }
        assert_eq!(asked(&conn), (vec![20], 1));
        file(&mut conn, &snapshot, 20, splits[0], false);
        assert_eq!(asked(&conn), (vec![20], 1));
        let named = waiting(&conn, &[1]).unwrap().first;
        assert_eq!(named[0].split_id, splits[1]);
        file(&mut conn, &snapshot, 20, splits[1], false);
        assert_eq!(asked(&conn), (vec![], 0));
    }
}

/// Two lessons filed alert 20, and one of them turned, so together they say nothing about it any
/// more. The list does not ask them again. The mail waits until the person answers, or until the
/// habit behind the hint ends.
#[test]
fn a_mail_still_waits_when_the_lesson_that_filed_it_is_gone() {
    let (mut conn, snapshot, split) = doubted();
    let choice = (11, split);
    teach_at(&mut conn, &snapshot, choice, RuleDecision::Exclude, NOW + 1);
    alert_from(&mut conn, 21, NEWS, NOW);
    assert_ne!(source(&conn, 21, split), Personal, "no lesson files it");
    look(&mut conn, 20);
    assert_eq!(verdict(&conn, 20, split), (Model, Uncertain));
    assert_eq!(asked(&conn), (vec![20], 1));
    file(&mut conn, &snapshot, 13, split, true);
    steps(&mut conn);
    assert_eq!(asked(&conn), (vec![], 0));
}

/// Jev said that the mail belongs into the split, and a lesson kept it out. Now the lessons say the
/// same as Jev, or they say nothing. So there is nothing to ask.
#[test]
fn a_mail_that_no_lesson_keeps_out_any_more_does_not_wait() {
    for (turned, now) in [
        (&[11][..], (Model, Uncertain)),
        (&[11, 12][..], (Personal, Included)),
    ] {
        let mut store = disagreement(false);
        check(&mut store, 20, NEWS, 0.5, Some(0.95));
        assert_eq!(asked(&store.0), (vec![20], 1));
        let (mut conn, snapshot, split) = store;
        for id in turned {
            let choice = (*id, split);
            teach_at(&mut conn, &snapshot, choice, RuleDecision::Include, NOW + 1);
        }
        look(&mut conn, 20);
        assert_eq!(verdict(&conn, 20, split), now, "{turned:?}");
        assert_eq!(asked(&conn), (vec![], 0), "{turned:?}");
    }
}
