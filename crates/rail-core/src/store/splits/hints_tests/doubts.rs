//! Jev says with a hint the opposite of the lesson that files a mail.

use ResolutionKind::{Excluded, Included, Uncertain};
use ResolutionSource::{Conversation, Model, Personal};

use super::*;
use crate::store::splits::hints::doubts::{decide_again, waiting};

const STAFF: &str = "staff@example.test";

type Store = (Connection, SplitSnapshot, SplitId);

/// A new mail of this sender with the words of an alert.
fn alert_from(conn: &mut Connection, id: i64, sender: &str, at: i64) {
    let subject = format!("Pager alert {id}");
    arrive(conn, 1, id, sender, [&subject, ALERT], at);
}

/// A hint is in use in the first split. Two lessons from mail of `STAFF`, saved at this time, say
/// that alerts belong into this split, or that they do not.
fn lessons_from(included: bool, at: i64) -> Store {
    let (mut conn, mut snapshot) = fixture();
    snapshot.daily_request_limit = UNLIMITED_DAILY_REQUESTS;
    snapshot.revision = ConfigRevision::from_bytes(b"no limit");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    let split = snapshot.definitions[0].id;
    for id in [11, 12] {
        alert_from(&mut conn, id, STAFF, NOW - 100);
        teach_at(&mut conn, &snapshot, (id, split), said(included), at);
    }
    allow(&conn, 1);
    put_in_use(&conn, split, HintForm::Soft);
    (conn, snapshot, split)
}

fn said(included: bool) -> RuleDecision {
    if included {
        RuleDecision::Include
    } else {
        RuleDecision::Exclude
    }
}

/// The person filed two letters of this sender into the split, or kept them out.
fn habit((conn, snapshot, split): &mut Store, ids: [i64; 2], sender: &str, included: bool) {
    for id in ids {
        mail(conn, 1, id, sender);
        file(conn, snapshot, id, *split, included);
    }
}

/// The lessons say this about alerts. The person did the opposite with the letters of `NEWS`.
fn disagreement(lesson: bool) -> Store {
    let mut store = lessons_from(lesson, NOW - 90);
    habit(&mut store, [13, 14], NEWS, !lesson);
    store
}

/// A new alert of this sender: a lesson files it, and Jev answers the check.
fn check(store: &mut Store, id: i64, sender: &str, plain: f64, hinted: Option<f64>) {
    let (conn, snapshot, split) = store;
    alert_from(conn, id, sender, NOW);
    assert_eq!(source(conn, id, *split), Personal);
    let claimed = ask(conn, snapshot, id).unwrap();
    assert_eq!(claimed.lease.hints[split].arm, HintArm::Check);
    assert!(reply(conn, &claimed, plain, hinted));
}

/// A lesson filed alert 20 into the split, and Jev says that it does not belong there.
pub(super) fn doubted() -> Store {
    let mut store = disagreement(true);
    check(&mut store, 20, NEWS, 0.5, Some(0.05));
    assert_eq!(doubt(&store.0, 20), Some((1, true)));
    assert_eq!(asked(&store.0), (vec![20], 1));
    store
}

/// What decides about this conversation in this split, and how.
fn verdict(conn: &Connection, id: i64, split: SplitId) -> (ResolutionSource, ResolutionKind) {
    let resolution = &view::resolve_thread(conn, id, &[]).unwrap()[&split];
    (resolution.source, resolution.kind)
}

/// The conversations that wait for a word of the person, and the number of all.
pub(super) fn asked(conn: &Connection) -> (Vec<i64>, u32) {
    let mail = waiting(conn, &[1]).unwrap();
    let ids = mail.first.iter().map(|named| named.thread.thread_id);
    (ids.collect(), mail.total)
}

/// The person withdraws the approval, and Rail looks at the hints.
fn withdraw(conn: &mut Connection) {
    conn.execute("DELETE FROM split_hint_accounts", []).unwrap();
    assert_eq!(steps(conn), 1);
}

/// The person agrees again, and the same hint passes a new test.
fn agree_again(conn: &mut Connection, split: SplitId) {
    allow(conn, 1);
    put_in_use(conn, split, HintForm::Soft);
    steps(conn);
}

fn add_a_word(conn: &Connection, id: i64) {
    let sql = "UPDATE messages SET body_text=body_text||' Again.' WHERE thread_id=?1";
    assert_eq!(conn.execute(sql, [id]).unwrap(), 1);
}

#[test]
fn jev_against_a_lesson_keeps_the_mail_in_the_inbox() {
    let (conn, _, split) = doubted();
    assert_eq!(verdict(&conn, 20, split), (Model, Uncertain));
    assert_eq!(decides(&conn, 20, split), Some(0.5), "the plain answer");
    let answers = ("check".to_string(), Some(0.5), Some(0.05), true);
    assert_eq!(stored(&conn, 20, split), Some(answers));
    let mail = waiting(&conn, &[1]).unwrap();
    let named = &mail.first[0];
    assert_eq!((named.thread.thread_id, named.split_id), (20, split));
    assert_eq!(named.subject, "Pager alert 20");
}

#[test]
fn jev_against_an_out_lesson_only_marks_the_mail() {
    let mut store = disagreement(false);
    check(&mut store, 20, NEWS, 0.5, Some(0.95));
    let (conn, _, split) = store;
    assert_eq!(doubt(&conn, 20), Some((-1, true)));
    assert_eq!(verdict(&conn, 20, split), (Personal, Excluded));
    assert_eq!(asked(&conn), (vec![20], 1));
}

#[test]
fn an_answer_that_is_not_certain_starts_no_doubt() {
    for (lesson, plain, hinted) in [
        // Jev is unsure with the hint. Both limits belong to the unsure range.
        (true, 0.5, Some(0.3)),
        (false, 0.5, Some(0.7)),
        // Jev agrees with the lesson.
        (true, 0.5, Some(0.9)),
        (false, 0.5, Some(0.1)),
        // Without the hint Jev is certain for the lesson, so only the hint speaks against it.
        (true, 0.71, Some(0.05)),
        (false, 0.29, Some(0.95)),
        // The hint did not fit. The plain answer alone says nothing against a lesson.
        (true, 0.05, None),
        (false, 0.95, None),
    ] {
        let mut store = disagreement(lesson);
        check(&mut store, 20, NEWS, plain, hinted);
        let (conn, _, split) = store;
        let case = format!("{lesson} {plain} {hinted:?}");
        assert_eq!(doubt(&conn, 20), None, "{case}");
        assert_eq!(source(&conn, 20, split), Personal, "{case}");
        assert_eq!(asked(&conn), (vec![], 0), "{case}");
    }
}

/// The plain answer does not have to agree with the hint. It must not be certain for the lesson.
#[test]
fn a_doubt_starts_up_to_the_limits_of_a_certain_answer() {
    for (lesson, plain, hinted) in [
        (true, 0.7, 0.29),
        (true, 0.05, 0.05),
        (false, 0.3, 0.71),
        (false, 0.95, 0.95),
    ] {
        let mut store = disagreement(lesson);
        check(&mut store, 20, NEWS, plain, Some(hinted));
        let expected = Some((if lesson { 1 } else { -1 }, true));
        assert_eq!(doubt(&store.0, 20), expected, "{lesson} {plain} {hinted}");
        assert_eq!(asked(&store.0), (vec![20], 1), "{lesson} {plain} {hinted}");
    }
}

/// Without a lesson the answer of Jev decides alone, and there is nothing to question.
#[test]
fn an_open_question_starts_no_doubt() {
    let (mut conn, snapshot, split) = hint_in_use();
    let id = conversation(split, false);
    mail(&mut conn, 1, id, NEWS);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    assert!(reply(&mut conn, &claimed, 0.5, Some(0.05)));
    let expected = ("hint".to_owned(), Some(0.5), Some(0.05), true);
    assert_eq!(stored(&conn, id, split), Some(expected));
    assert_eq!(doubt(&conn, id), None);
    assert_eq!(asked(&conn), (vec![], 0));
}

#[test]
fn an_own_choice_while_the_check_is_on_its_way_starts_no_doubt() {
    let (mut conn, snapshot, split) = disagreement(true);
    alert_from(&mut conn, 20, NEWS, NOW);
    let claimed = ask(&mut conn, &snapshot, 20).unwrap();
    file(&mut conn, &snapshot, 20, split, true);
    reply(&mut conn, &claimed, 0.5, Some(0.05));
    assert_eq!(doubt(&conn, 20), None);
    assert_eq!(verdict(&conn, 20, split), (Conversation, Included));
}

#[test]
fn the_same_lesson_does_not_file_the_mail_again_and_a_later_one_does() {
    let (mut conn, snapshot, split) = doubted();
    look(&mut conn, 20);
    assert_eq!(verdict(&conn, 20, split), (Model, Uncertain));
    assert!(!waits(&conn, 20), "Jev is not asked the same again");
    alert_from(&mut conn, 21, STAFF, NOW);
    let again = (21, split);
    teach_at(&mut conn, &snapshot, again, RuleDecision::Include, NOW + 1);
    look(&mut conn, 20);
    assert_eq!(verdict(&conn, 20, split), (Personal, Included));
    assert_eq!(asked(&conn), (vec![], 0));
}

/// The lessons and the doubt have the same time here. Only the number of a choice says that it
/// came later.
#[test]
fn a_choice_in_the_second_of_the_doubt_counts_only_when_it_came_after_it() {
    let mut store = lessons_from(true, NOW);
    habit(&mut store, [13, 14], NEWS, false);
    check(&mut store, 20, NEWS, 0.5, Some(0.05));
    let (mut conn, snapshot, split) = store;
    look(&mut conn, 20);
    assert_eq!(verdict(&conn, 20, split), (Model, Uncertain));
    alert_from(&mut conn, 21, STAFF, NOW);
    let after = (21, split);
    teach_at(&mut conn, &snapshot, after, RuleDecision::Include, NOW);
    look(&mut conn, 20);
    assert_eq!(verdict(&conn, 20, split), (Personal, Included));
}

/// The lessons turn after the doubt. A decision "not in this split" says the same as Jev, so
/// nothing blocks it, and there is nothing to ask any more.
#[test]
fn lessons_that_agree_with_jev_decide_about_a_doubted_mail() {
    let (mut conn, snapshot, split) = doubted();
    for id in [11, 12] {
        teach_at(
            &mut conn,
            &snapshot,
            (id, split),
            RuleDecision::Exclude,
            NOW + 1,
        );
    }
    look(&mut conn, 20);
    assert_eq!(verdict(&conn, 20, split), (Personal, Excluded));
    assert_eq!(asked(&conn), (vec![], 0));
}

#[test]
fn a_new_message_ends_the_doubt() {
    let (mut conn, _, split) = doubted();
    add_a_word(&conn, 20);
    look(&mut conn, 20);
    assert_eq!(verdict(&conn, 20, split), (Personal, Included));
    assert_eq!(asked(&conn), (vec![], 0));
}

/// The lesson says "not in this split" for the new message too, so no question is open, and here
/// no check follows. The queue reads the mail nevertheless: the doubt was about the older text.
#[test]
fn a_new_message_ends_a_doubt_also_when_no_check_follows() {
    let mut store = disagreement(false);
    // Another split would ask about the new text.
    keep_only(&mut store.0, &mut store.1, store.2);
    check(&mut store, 20, NEWS, 0.5, Some(0.95));
    let (mut conn, snapshot, _) = store;
    // The hint passed a newer test, so this mail is older than its start.
    conn.execute("UPDATE split_hint_uses SET decided_at=?1", [NOW + 1])
        .unwrap();
    look(&mut conn, 20);
    assert_eq!(asked(&conn), (vec![20], 1), "the same text");
    assert!(!waits(&conn, 20));
    add_a_word(&conn, 20);
    touch(&mut conn, 20);
    assert!(waits(&conn, 20));
    read_mail(&mut conn, 20);
    assert_eq!(asked(&conn), (vec![], 0));
    assert!(!waits(&conn, 20));
    assert!(ask(&mut conn, &snapshot, 20).is_none());
}

#[test]
fn a_stop_of_the_hints_lets_the_lesson_file_the_mail() {
    let (mut conn, _, split) = doubted();
    withdraw(&mut conn);
    assert_eq!(doubt(&conn, 20), Some((1, false)));
    assert_eq!(verdict(&conn, 20, split), (Personal, Included));
    assert_eq!(asked(&conn), (vec![], 0));
}

/// The subject of this mail is no text any more.
fn damage(conn: &Connection, id: i64) {
    let subject = "UPDATE messages SET subject=CAST(x'ff' AS TEXT) WHERE thread_id=?1";
    assert_eq!(conn.execute(subject, [id]).unwrap(), 1);
}

/// SQLite ends the transaction by itself when the disk fails. That is no fault of the mail.
#[test]
fn a_failure_of_the_disk_is_not_taken_for_a_mail_that_nobody_can_read() {
    let (mut conn, ..) = doubted();
    damage(&conn, 20);
    let tx = conn.transaction().unwrap();
    decide_again(&tx, 20).unwrap();
    tx.execute_batch("ROLLBACK").unwrap();
    assert!(decide_again(&tx, 20).is_err());
}

/// The other steps would never come when one mail stops this one.
#[test]
fn a_mail_that_nobody_can_read_does_not_stop_the_end_of_the_doubts() {
    let mut store = doubted();
    check(&mut store, 21, NEWS, 0.5, Some(0.05));
    let (mut conn, _, split) = store;
    damage(&conn, 20);
    withdraw(&mut conn);
    assert_eq!(doubt(&conn, 20), Some((1, false)));
    assert_eq!(doubt(&conn, 21), Some((1, false)));
    assert_eq!(verdict(&conn, 20, split), (Model, Uncertain));
    assert_eq!(verdict(&conn, 21, split), (Personal, Included));
}

/// The person did not say anything new in between, so the lessons are older than the doubt.
#[test]
fn a_new_approval_brings_the_doubt_back() {
    let (mut conn, _, split) = doubted();
    withdraw(&mut conn);
    agree_again(&mut conn, split);
    assert_eq!(doubt(&conn, 20), Some((1, true)));
    assert_eq!(verdict(&conn, 20, split), (Model, Uncertain));
    assert_eq!(asked(&conn), (vec![20], 1));
}

/// The approval ends, the conversation gets a new message, and the approval comes again. The
/// doubt was about the older text, also when the worker did not read the new one yet.
#[test]
fn a_doubt_about_an_older_text_does_not_come_back() {
    for is_read in [false, true] {
        let (mut conn, _, split) = doubted();
        withdraw(&mut conn);
        add_a_word(&conn, 20);
        touch(&mut conn, 20);
        if is_read {
            read_mail(&mut conn, 20);
        }
        agree_again(&mut conn, split);
        if !is_read {
            assert!(waits(&conn, 20), "the worker reads the new text");
            read_mail(&mut conn, 20);
        }
        assert_eq!(verdict(&conn, 20, split), (Personal, Included), "{is_read}");
        assert_eq!(asked(&conn), (vec![], 0), "{is_read}");
    }
}

#[test]
fn a_lesson_from_after_the_doubt_stays_when_the_doubt_comes_back() {
    let (mut conn, snapshot, split) = doubted();
    withdraw(&mut conn);
    alert_from(&mut conn, 21, STAFF, NOW);
    let later = (21, split);
    teach_at(&mut conn, &snapshot, later, RuleDecision::Include, NOW + 1);
    agree_again(&mut conn, split);
    assert_eq!(doubt(&conn, 20), Some((1, true)));
    assert_eq!(verdict(&conn, 20, split), (Personal, Included));
    assert_eq!(asked(&conn), (vec![], 0));
}

/// Rail cannot read the mail of this account any more. This must not stop the work for others.
#[test]
fn the_end_of_hosted_sorting_ends_a_doubt_without_an_error() {
    let (mut conn, _, _) = doubted();
    let sql = "DELETE FROM split_accounts WHERE account_id=1";
    assert_eq!(conn.execute(sql, []).unwrap(), 1);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(doubt(&conn, 20), Some((1, false)));
    assert_eq!(asked(&conn), (vec![], 0));
}

#[test]
fn an_own_choice_ends_the_waiting_and_undo_brings_it_back() {
    let (mut conn, snapshot, split) = doubted();
    // Against Jev, so also against the habit: the hint of this sender ends.
    let choice = file(&mut conn, &snapshot, 20, split, true);
    assert_eq!(asked(&conn), (vec![], 0));
    steps(&mut conn);
    assert_eq!(doubt(&conn, 20), Some((1, false)));
    write(&mut conn, |tx| undo(tx, choice.undo_token, NOW));
    steps(&mut conn);
    assert_eq!(doubt(&conn, 20), Some((1, true)));
    assert_eq!(verdict(&conn, 20, split), (Model, Uncertain));
    assert_eq!(asked(&conn), (vec![20], 1));
}

/// Jev questions one mail of each new sender. The person answers with this choice, and Rail looks
/// at the hints.
fn answer_doubts(store: &mut Store, answers: &[bool]) {
    for (n, included) in (0..).zip(answers) {
        let sender = format!("news{n}@example.test");
        habit(store, [100 + n, 200 + n], &sender, false);
        check(store, 300 + n, &sender, 0.5, Some(0.05));
        assert_eq!(doubt(&store.0, 300 + n), Some((1, true)), "round {n}");
        file(&mut store.0, &store.1, 300 + n, store.2, *included);
        steps(&mut store.0);
    }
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

/// An older Rail made this store, and no doubt can stand in it.
#[test]
fn without_the_tables_lessons_file_as_before() {
    let (mut conn, _, split) = disagreement(true);
    conn.execute_batch("PRAGMA foreign_keys=OFF; DROP TABLE split_hint_answers;")
        .unwrap();
    alert_from(&mut conn, 20, NEWS, NOW);
    assert_eq!(verdict(&conn, 20, split), (Personal, Included));
    assert_eq!(asked(&conn), (vec![], 0));
}
