//! The small steps that end doubts of Jev or bring them back.

use ResolutionKind::{Included, Uncertain};
use ResolutionSource::{Model, Personal};

use super::doubts::{agree_again, check, disagreement, doubted, verdict, withdraw};
use super::waiting::questioned_in_two_splits;
use super::*;

/// The conversations with a doubt that holds.
fn held(conn: &Connection) -> Vec<i64> {
    let sql = "SELECT thread_id FROM split_hint_answers WHERE doubted IS NOT NULL AND in_use=1
        ORDER BY thread_id";
    let mut statement = conn.prepare(sql).unwrap();
    let ids = statement.query_map([], |row| row.get(0)).unwrap();
    ids.map(Result::unwrap).collect()
}

/// The lessons read each of these mails again, so one write takes only a few of them.
#[test]
fn one_write_ends_at_most_two_doubts() {
    let mut store = doubted();
    for id in 21..=25 {
        check(&mut store, id, NEWS, 0.5, Some(0.05));
    }
    let mut conn = store.0;
    assert_eq!(held(&conn).len(), 6);
    conn.execute("DELETE FROM split_hint_accounts", []).unwrap();
    for left in [4, 2, 0] {
        assert!(write(&mut conn, |tx| step(tx, NOW)));
        assert_eq!(held(&conn).len(), left);
    }
}

/// From this sender there is also a check without a doubt, and a doubt about an earlier question.
#[test]
fn a_habit_that_comes_back_brings_only_its_own_doubts() {
    let mut store = doubted();
    check(&mut store, 21, NEWS, 0.5, Some(0.5));
    check(&mut store, 22, NEWS, 0.5, Some(0.05));
    let (mut conn, _, split) = store;
    let earlier = "UPDATE split_hint_answers SET question_hash='earlier' WHERE thread_id=22";
    assert_eq!(conn.execute(earlier, []).unwrap(), 1);
    assert_eq!(held(&conn), [20, 22]);
    steps(&mut conn);
    assert_eq!(held(&conn), [20]);
    withdraw(&mut conn);
    assert!(held(&conn).is_empty());
    agree_again(&mut conn, split);
    assert_eq!(held(&conn), [20]);
    assert_eq!(doubt(&conn, 21), None);
}

/// Jev questions one mail in two splits, and then the hint of the first split ends.
#[test]
fn the_end_of_a_hint_leaves_the_doubt_about_another_split() {
    let (mut conn, _, [split, other]) = questioned_in_two_splits();
    let ended = "UPDATE split_hint_uses SET state='taken_back' WHERE split_id=?1";
    assert_eq!(conn.execute(ended, [split.to_string()]).unwrap(), 1);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(verdict(&conn, 20, split), (Personal, Included));
    assert_eq!(verdict(&conn, 20, other), (Model, Uncertain));
}

/// When a doubt comes back, the lessons of all splits decide the mail again. One of them can have
/// gone since, after an undo. The step clears its record, and the later look at the Inbox queues
/// only mail with a record. So the step itself must queue the mail.
#[test]
fn a_doubt_that_comes_back_opens_a_question_that_a_lesson_no_longer_answers() {
    let mut store = disagreement(true);
    let other = store.1.definitions[1].id;
    for id in [11, 12] {
        teach(&mut store.0, &store.1, id, other);
    }
    check(&mut store, 20, NEWS, 0.5, Some(0.05));
    let (mut conn, _, split) = store;
    withdraw(&mut conn);
    assert_eq!(verdict(&conn, 20, split), (Personal, Included));
    assert_eq!(verdict(&conn, 20, other), (Personal, Included));
    let undone = "DELETE FROM split_personal_examples WHERE split_id=?1";
    assert_eq!(conn.execute(undone, [other.to_string()]).unwrap(), 2);
    assert!(!waits(&conn, 20));
    agree_again(&mut conn, split);
    assert_eq!(verdict(&conn, 20, split), (Model, Uncertain));
    let open = (ResolutionSource::None, ResolutionKind::Pending);
    assert_eq!(verdict(&conn, 20, other), open);
    assert!(waits(&conn, 20), "Jev is asked about the other split");
}
