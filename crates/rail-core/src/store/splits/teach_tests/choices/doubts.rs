//! Jev doubts a lesson, and the mail waits in the Inbox. The job writes the lessons of old choices
//! again for many reasons. Only a choice that the person made after the doubt files the mail.

use super::job::{ask, similar_mail};
use super::*;
use crate::config::splits::UNLIMITED_DAILY_REQUESTS;
use crate::splits::HintForm;
use crate::splits::ResolutionKind::Excluded;
use crate::store::splits::hints_tests as hints;

/// The person makes choices before Jev answers, and after it.
const BEFORE: i64 = hints::NOW - 90;
const AFTER: i64 = hints::NOW + 90;

fn choose_at(
    db: &mut Connection,
    config: &SplitSnapshot,
    id: i64,
    answer: RuleDecision,
    now: i64,
) -> SplitTeachUndoRequest {
    save_at(db, config, id, answer, false, false, now)
}

const SENDER: &str = "sender@example.test";

/// An alert of this sender comes at this time, and the worker reads it.
fn alert_from(db: &mut Connection, id: i64, sender: &str, at: i64) {
    let subject = format!("Pager alert {id}");
    hints::arrive(db, 1, id, sender, [&subject, ALERT], at);
}

/// The work of the daemon in the background: the lessons, the Inbox, and the hints.
fn work(db: &mut Connection, config: &SplitSnapshot) {
    teach_choices(db, config);
    review(db);
    hints::steps(db);
}

/// The person filed these conversations into the first split.
fn chosen(ids: std::ops::Range<i64>) -> (Connection, SplitSnapshot) {
    let (mut db, mut config) = readable();
    config.daily_request_limit = UNLIMITED_DAILY_REQUESTS;
    ask_for_incidents(&mut db, &mut config);
    for id in ids {
        // A choice says nothing about a message that came after it.
        alert_from(&mut db, id, SENDER, BEFORE - 1);
        choose_at(&mut db, &config, id, Include, BEFORE);
    }
    (db, config)
}

/// Conversations 20 and 21 follow these choices. Then Jev says that conversation 20 does not
/// belong there.
fn question(db: &mut Connection, config: &SplitSnapshot) {
    teach_choices(db, config);
    hints::allow(db, 1);
    hints::put_in_use(db, config.definitions[0].id, HintForm::Soft);
    for id in [20, 21] {
        alert_from(db, id, SENDER, hints::NOW);
    }
    assert_eq!(inside(db, config, &[20, 21]), [20, 21]);
    let claimed = hints::ask(db, config, 20).unwrap();
    assert!(hints::reply_with(db, &claimed, 0.5, Some(0.05), None));
    assert_eq!(hints::doubt(db, 20), Some((1, true)));
    assert_eq!(inside(db, config, &[20, 21]), [21]);
}

fn doubted_after(ids: std::ops::Range<i64>) -> (Connection, SplitSnapshot) {
    let (mut db, config) = chosen(ids);
    question(&mut db, &config);
    (db, config)
}

/// The conversations with a lesson, the oldest lesson first.
fn taught(db: &Connection) -> Vec<i64> {
    let mut lessons = saved(db);
    lessons.sort_unstable_by_key(|lesson| lesson.1);
    lessons.iter().map(|lesson| lesson.0).collect()
}

fn newest_lesson(db: &Connection) -> Option<i64> {
    saved(db).iter().map(|lesson| lesson.1).max()
}

#[test]
fn lessons_that_come_back_with_the_switch_do_not_end_a_doubt() {
    let (mut db, mut config) = doubted_after(10..14);
    let before = newest_lesson(&db);
    config.teach_similar = false;
    work(&mut db, &config);
    assert!(inside(&db, &config, &[20, 21]).is_empty());
    config.teach_similar = true;
    work(&mut db, &config);
    assert!(newest_lesson(&db) > before, "the lessons are new");
    assert_eq!(inside(&db, &config, &[20, 21]), [21]);
}

/// The person says the opposite about mail of somebody else, so the lessons turn. Then the person
/// ends these choices, and the older ones teach again.
#[test]
fn lessons_that_come_back_after_a_change_of_mind_do_not_end_a_doubt() {
    let (mut db, config) = doubted_after(10..14);
    for id in 30..34 {
        alert_from(&mut db, id, "other@example.test", hints::NOW);
        choose_at(&mut db, &config, id, Exclude, AFTER);
    }
    work(&mut db, &config);
    for id in [20, 21] {
        assert_eq!(verdict(&db, &config, id), Some(Excluded), "{id}");
    }
    for id in 30..34 {
        reset_at(&mut db, &config, (id, 0), AFTER + 1);
    }
    work(&mut db, &config);
    assert_eq!(taught(&db), [10, 11, 12, 13]);
    assert_eq!(inside(&db, &config, &[20, 21]), [21]);
}

/// The newest 128 choices teach.
#[test]
fn an_old_choice_that_returns_to_the_window_does_not_end_a_doubt() {
    let (mut db, config) = doubted_after(100..228);
    similar_mail(&mut db, 30);
    let newest = choose_at(&mut db, &config, 30, Include, AFTER);
    work(&mut db, &config);
    assert!(!taught(&db).contains(&100));
    assert_eq!(inside(&db, &config, &[20, 21]), [20, 21], "a new choice");
    undo_answer(&mut db, &newest);
    work(&mut db, &config);
    assert!(taught(&db).contains(&100));
    assert_eq!(inside(&db, &config, &[20, 21]), [21]);
}

/// The choice that is back has a new number. Its time says that it is older than the doubt.
#[test]
fn an_undo_that_brings_an_old_choice_back_does_not_end_a_doubt() {
    let (mut db, config) = doubted_after(10..14);
    let answer = choose_at(&mut db, &config, 13, Exclude, AFTER);
    work(&mut db, &config);
    undo_answer(&mut db, &answer);
    work(&mut db, &config);
    let is_newer: bool = db
        .query_row(
            "SELECT r.revision>h.doubted FROM split_rules r, split_hint_answers h
             WHERE r.thread_id=13 AND h.thread_id=20",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(is_newer);
    assert!(taught(&db).contains(&13));
    assert_eq!(inside(&db, &config, &[20, 21]), [21]);
}

/// The text of the oldest choice comes late. So its lesson is newer than that of the new choice.
#[test]
fn a_new_choice_counts_when_an_old_one_has_the_newest_lesson() {
    let (mut db, config) = chosen(10..14);
    contents(&db, 10, "Pager alert 10", "");
    changed(&mut db, 10);
    question(&mut db, &config);
    assert_eq!(taught(&db), [11, 12, 13]);
    similar_mail(&mut db, 30);
    choose_at(&mut db, &config, 30, Include, AFTER);
    work(&mut db, &config);
    contents(&db, 10, "Pager alert 10", ALERT);
    changed(&mut db, 10);
    work(&mut db, &config);
    assert_eq!(taught(&db), [11, 12, 13, 30, 10]);
    assert_eq!(inside(&db, &config, &[20, 21]), [20, 21]);
}

/// Four lessons say the opposite of the second answer, so it is an exception, as without a doubt.
#[test]
fn an_answer_to_a_doubt_teaches_like_every_choice() {
    let (mut db, config) = doubted_after(10..14);
    choose_at(&mut db, &config, 20, Include, AFTER);
    work(&mut db, &config);
    assert_eq!(taught(&db), [10, 11, 12, 13, 20]);

    let (mut db, config) = doubted_after(10..14);
    choose_at(&mut db, &config, 20, Exclude, AFTER);
    work(&mut db, &config);
    assert!(notes(&db).contains(&(20, Some("set_aside".into()))));
}

/// The doubt was about the older question. Nobody has looked at the hints since the edit.
#[test]
fn a_question_edit_ends_a_doubt() {
    let (mut db, mut config) = doubted_after(10..14);
    ask(&mut db, &mut config, "Is this an incident of the shop?");
    teach_choices(&mut db, &config);
    review(&mut db);
    assert_eq!(inside(&db, &config, &[20, 21]), [20, 21]);
}
