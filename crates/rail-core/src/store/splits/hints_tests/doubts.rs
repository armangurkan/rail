//! Jev says with a hint the opposite of the lesson that files a mail.

use ResolutionKind::{Excluded, Included, Uncertain};
use ResolutionSource::{Conversation, Model, Personal};

use rusqlite::ffi;
use rusqlite::functions::FunctionFlags;

use super::*;
use crate::error::ErrorClass;
use crate::store::splits::hints::doubts::{decide_again, waiting};

const STAFF: &str = "staff@example.test";

pub(super) type Store = (Connection, SplitSnapshot, SplitId);

/// A new mail of this sender with the words of an alert.
pub(super) fn alert_from(conn: &mut Connection, id: i64, sender: &str, at: i64) {
    let subject = format!("Pager alert {id}");
    arrive(conn, 1, id, sender, [&subject, ALERT], at);
}

/// A hint is in use in the first split. Two lessons from mail of `STAFF`, saved at this time, say
/// that alerts belong into this split, or that they do not.
pub(super) fn lessons_from(included: bool, at: i64) -> Store {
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
pub(super) fn habit(
    (conn, snapshot, split): &mut Store,
    ids: [i64; 2],
    sender: &str,
    included: bool,
) {
    for id in ids {
        mail(conn, 1, id, sender);
        file(conn, snapshot, id, *split, included);
    }
}

/// The lessons say this about alerts. The person did the opposite with the letters of `NEWS`.
pub(super) fn disagreement(lesson: bool) -> Store {
    let mut store = lessons_from(lesson, NOW - 90);
    habit(&mut store, [13, 14], NEWS, !lesson);
    store
}

/// A new alert of this sender: a lesson files it, and Jev answers the check.
pub(super) fn check(store: &mut Store, id: i64, sender: &str, plain: f64, hinted: Option<f64>) {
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
pub(super) fn verdict(
    conn: &Connection,
    id: i64,
    split: SplitId,
) -> (ResolutionSource, ResolutionKind) {
    let resolution = &view::resolve_thread(conn, id, &[]).unwrap()[&split];
    (resolution.source, resolution.kind)
}

/// What a lesson or a trained vote says about this conversation, when one stands at it.
fn filed(conn: &Connection, id: i64, split: SplitId) -> Option<RuleDecision> {
    let sql = "SELECT personal_revision>0 FROM split_memberships WHERE thread_id=?1
        AND split_id=?2";
    let said_in = conn.query_row(sql, params![id, split.to_string()], |row| row.get(0));
    said_in
        .map(|included: Option<bool>| included.map(said))
        .unwrap()
}

/// The conversations that wait for a word of the person, and the number of all.
pub(super) fn asked(conn: &Connection) -> (Vec<i64>, u32) {
    let mail = waiting(conn, &[1]).unwrap();
    let ids = mail.first.iter().map(|named| named.thread.thread_id);
    (ids.collect(), mail.total)
}

/// The person withdraws the approval, and Rail looks at the hints.
pub(super) fn withdraw(conn: &mut Connection) {
    conn.execute("DELETE FROM split_hint_accounts", []).unwrap();
    assert_eq!(steps(conn), 1);
}

/// The person agrees again, and the same hint passes a new test.
pub(super) fn agree_again(conn: &mut Connection, split: SplitId) {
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
    let of_the_lesson = "SELECT personal_revision,personal_opposition,reward_version
        FROM split_memberships WHERE thread_id=20 AND split_id=?1";
    let left: [Option<i64>; 3] = conn
        .query_row(of_the_lesson, [split.to_string()], |row| {
            Ok([row.get(0)?, row.get(1)?, row.get(2)?])
        })
        .unwrap();
    assert_eq!(left, [None; 3]);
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

/// The person said the opposite in the meantime, and Rail did not look at this mail again yet. The
/// older lesson still stands at the mail, but it does not hold, so the question is open.
#[test]
fn a_lesson_that_does_not_hold_any_more_starts_no_doubt() {
    let (mut conn, snapshot, split) = disagreement(true);
    let id = conversation(split, false);
    alert_from(&mut conn, id, NEWS, NOW);
    alert_from(&mut conn, 21, STAFF, NOW);
    let opposite = (21, split);
    teach_at(&mut conn, &snapshot, opposite, RuleDecision::Exclude, NOW);
    assert_eq!(filed(&conn, id, split), Some(RuleDecision::Include));
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    assert_eq!(claimed.lease.hints[&split].arm, HintArm::Hint);
    assert!(reply(&mut conn, &claimed, 0.5, Some(0.05)));
    let expected = ("hint".to_owned(), Some(0.5), Some(0.05), true);
    assert_eq!(stored(&conn, id, split), Some(expected));
    assert_eq!(doubt(&conn, id), None);
}

/// Lessons file the mail into two splits, and Jev questions only one of them.
#[test]
fn a_doubt_about_one_split_leaves_the_lesson_of_another_one() {
    let mut store = disagreement(true);
    let other = store.1.definitions[1].id;
    for id in [11, 12] {
        teach(&mut store.0, &store.1, id, other);
    }
    check(&mut store, 20, NEWS, 0.5, Some(0.05));
    let (mut conn, _, split) = store;
    for is_new in [true, false] {
        assert_eq!(verdict(&conn, 20, split), (Model, Uncertain), "{is_new}");
        assert_eq!(verdict(&conn, 20, other), (Personal, Included), "{is_new}");
        look(&mut conn, 20);
    }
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
/// came later, and the last one of before has the number of the doubt.
#[test]
fn a_choice_in_the_second_of_the_doubt_counts_only_when_it_came_after_it() {
    let mut store = lessons_from(true, NOW);
    habit(&mut store, [13, 14], NEWS, false);
    alert_from(&mut store.0, 15, STAFF, NOW - 100);
    let last = (15, store.2);
    teach_at(&mut store.0, &store.1, last, RuleDecision::Include, NOW);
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

/// The person puts the mail of an older lesson into another split too. This says nothing new about
/// the first one.
#[test]
fn a_later_choice_for_another_split_does_not_end_a_doubt() {
    let (mut conn, snapshot, split) = doubted();
    let other = (11, snapshot.definitions[1].id);
    teach_at(&mut conn, &snapshot, other, RuleDecision::Include, NOW + 1);
    look(&mut conn, 20);
    assert_eq!(verdict(&conn, 20, split), (Model, Uncertain));
}

/// The person takes the mail of an older lesson out of the split. Until the job of the choices
/// comes, its lesson still says the opposite.
#[test]
fn a_lesson_whose_choice_turned_does_not_end_a_doubt() {
    let (mut conn, snapshot, split) = doubted();
    file(&mut conn, &snapshot, 11, split, false);
    let lesson = "SELECT decision FROM split_personal_examples WHERE thread_id=11";
    assert_eq!(conn.query_row(lesson, [], |row| row.get(0)), Ok(1));
    look(&mut conn, 20);
    assert_eq!(verdict(&conn, 20, split), (Model, Uncertain));
}

/// Jev wants this mail in the split, against the lessons. Then older choices come back, as an Undo
/// brings them, and they say the same as Jev.
#[test]
fn older_lessons_that_agree_with_jev_file_the_mail() {
    let mut store = disagreement(false);
    check(&mut store, 20, NEWS, 0.5, Some(0.95));
    let (mut conn, snapshot, split) = store;
    for id in [11, 12] {
        let back = (id, split);
        teach_at(&mut conn, &snapshot, back, RuleDecision::Include, NOW - 80);
    }
    look(&mut conn, 20);
    assert_eq!(doubt(&conn, 20), Some((-1, true)));
    assert_eq!(verdict(&conn, 20, split), (Personal, Included));
    assert_eq!(asked(&conn), (vec![], 0));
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
    // The doubt does not count any more, so the next message needs no reading.
    add_a_word(&conn, 20);
    touch(&mut conn, 20);
    assert!(!waits(&conn, 20));
}

#[test]
fn the_queue_does_not_read_a_mail_whose_doubt_ended() {
    let mut store = disagreement(false);
    keep_only(&mut store.0, &mut store.1, store.2);
    check(&mut store, 20, NEWS, 0.5, Some(0.95));
    let mut conn = store.0;
    withdraw(&mut conn);
    assert_eq!(doubt(&conn, 20), Some((-1, false)));
    add_a_word(&conn, 20);
    touch(&mut conn, 20);
    assert!(!waits(&conn, 20));
}

/// The own choice decides about this mail, and the answer with the hint is no doubt.
#[test]
fn the_queue_does_not_read_a_mail_for_an_answer_that_is_no_doubt() {
    let (mut conn, mut snapshot, split) = hint_in_use();
    keep_only(&mut conn, &mut snapshot, split);
    let id = conversation(split, false);
    mail(&mut conn, 1, id, NEWS);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    assert!(reply(&mut conn, &claimed, 0.5, Some(0.95)));
    file(&mut conn, &snapshot, id, split, true);
    steps(&mut conn);
    let expected = ("hint".to_owned(), Some(0.5), Some(0.95), true);
    assert_eq!(stored(&conn, id, split), Some(expected));
    add_a_word(&conn, id);
    touch(&mut conn, id);
    assert!(!waits(&conn, id));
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
    let error = decide_again(&tx, 20).unwrap_err();
    assert_eq!(
        (error.class(), error.code()),
        (ErrorClass::Permanent, "storage_failed")
    );
}

/// The step fails, so Rail does it again later. Without this, the lessons would never look at the
/// mail again.
#[test]
fn a_busy_store_is_not_taken_for_a_mail_that_nobody_can_read() {
    let (mut conn, ..) = doubted();
    conn.create_scalar_function("busy", 0, FunctionFlags::SQLITE_UTF8, |_| {
        let code = ffi::Error::new(ffi::SQLITE_BUSY);
        Err::<String, _>(rusqlite::Error::SqliteFailure(code, None))
    })
    .unwrap();
    let columns = "SELECT group_concat(CASE name WHEN 'subject' THEN 'busy() AS subject'
        ELSE name END) FROM pragma_table_info('messages')";
    let columns: String = conn.query_row(columns, [], |row| row.get(0)).unwrap();
    let view = format!("CREATE TEMP VIEW messages AS SELECT {columns} FROM main.messages");
    conn.execute_batch(&view).unwrap();
    let tx = conn.transaction().unwrap();
    let error = decide_again(&tx, 20).unwrap_err();
    assert_eq!(error.class(), ErrorClass::Transient);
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

/// Nobody looks at mail outside the Inbox when a doubt ends. The lesson files it later.
#[test]
fn a_mail_comes_back_after_the_end_of_its_doubt() {
    let (mut conn, _, split) = doubted();
    let folder = leave_the_inbox(&mut conn, 20);
    withdraw(&mut conn);
    assert_eq!(doubt(&conn, 20), Some((1, false)));
    assert_eq!(filed(&conn, 20, split), None);
    come_back(&mut conn, 20, folder);
    assert_eq!(verdict(&conn, 20, split), (Personal, Included));
    assert_eq!(asked(&conn), (vec![], 0));
}

/// The lesson filed this mail before it left the Inbox, and then the doubt came back.
#[test]
fn a_mail_comes_back_after_the_return_of_its_doubt() {
    let (mut conn, _, split) = doubted();
    withdraw(&mut conn);
    let folder = leave_the_inbox(&mut conn, 20);
    agree_again(&mut conn, split);
    assert_eq!(doubt(&conn, 20), Some((1, true)));
    assert_eq!(asked(&conn), (vec![], 0));
    come_back(&mut conn, 20, folder);
    assert_eq!(verdict(&conn, 20, split), (Model, Uncertain));
    assert_eq!(asked(&conn), (vec![20], 1));
}

/// Rail cannot read the mail of this account any more. This must not stop the work for others.
#[test]
fn the_end_of_hosted_sorting_ends_a_doubt_without_an_error() {
    let (mut conn, _, split) = doubted();
    let sql = "DELETE FROM split_accounts WHERE account_id=1";
    assert_eq!(conn.execute(sql, []).unwrap(), 1);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(doubt(&conn, 20), Some((1, false)));
    assert_eq!(filed(&conn, 20, split), None);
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

/// An older Rail made this store, and no doubt can stand in it.
#[test]
fn without_the_tables_lessons_file_as_before() {
    let (mut conn, mut snapshot, split) = disagreement(true);
    // No question of another split is open, so the queue asks about the doubts.
    keep_only(&mut conn, &mut snapshot, split);
    conn.execute_batch("PRAGMA foreign_keys=OFF; DROP TABLE split_hint_answers;")
        .unwrap();
    alert_from(&mut conn, 20, NEWS, NOW);
    assert_eq!(verdict(&conn, 20, split), (Personal, Included));
    assert_eq!(asked(&conn), (vec![], 0));
}
