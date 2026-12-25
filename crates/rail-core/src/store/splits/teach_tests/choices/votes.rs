//! The small trained model learns from the answers to a suggestion. It files similar mail too,
//! also when this mail lacks a word of the question.

use super::job::{ask, similar_mail};
use super::names::arrive_from;
use super::*;
use crate::ops::splits::{SplitRouteRequest, SplitTeachAction};
use crate::store::splits::{reward, teach_tests::reward_learning};

/// Before and after the moves of `choose` and the lessons of `save`.
const EARLY: i64 = NOW + 7;
const LATE: i64 = NOW + 30;

/// The answer "in". Before the model has learned, the split suggests to leave the mail out, and
/// the person refuses that.
fn answer_in(db: &mut Connection, config: &SplitSnapshot, id: i64, now: i64) {
    let answer = reward_learning::offer(db, config, id);
    assert_eq!(answer.proposal.action, SplitTeachAction::Exclude);
    let proof = prepare_feedback(db, &answer).unwrap();
    write(db, |tx| rules::teach_feedback(tx, &answer, &proof, now));
}

/// Works like the split worker until nothing is left to do.
fn settle(db: &mut Connection, config: &SplitSnapshot) {
    teach_choices(db, config);
    train_and_file(db);
}

/// The training, the look at the Inbox, and the check of each new mail.
fn train_and_file(db: &mut Connection) {
    while let Some(batch) = reward::candidate(db).unwrap() {
        let trained = batch.train();
        assert!(write(db, |tx| reward::publish(tx, &trained)));
    }
    review(db);
    while let Some(point) = reward::pending_point(db).unwrap() {
        assert!(write(db, |tx| reward::apply_point(tx, &point)));
    }
}

/// Whether a vote of the model files this conversation in the first split.
fn voted(db: &Connection, config: &SplitSnapshot, id: i64) -> bool {
    db.query_row(
        "SELECT reward_version IS NOT NULL FROM split_memberships
         WHERE thread_id=?1 AND split_id=?2",
        params![id, config.definitions[0].id.to_string()],
        |row| row.get(0),
    )
    .unwrap()
}

/// The question asks for a bill, and no mail here has that word.
#[test]
fn a_trained_split_files_mail_that_lacks_a_word_of_its_question() {
    let (mut db, config) = readable();
    answer_in(&mut db, &config, 1, EARLY);
    settle(&mut db, &config);
    assert_eq!(inside(&db, &config, &[3]), [3], "it was in the Inbox");
    similar_mail(&mut db, 4);
    let other = "The reading room closes at noon on Friday. Return borrowed books before that.";
    arrive(&mut db, 1, 5, "Library hours", other);
    settle(&mut db, &config);
    assert_eq!(inside(&db, &config, &[4, 5]), [4], "they arrived later");
    assert!(voted(&db, &config, 3) && voted(&db, &config, 4));
}

/// Every mail here has the same words. Only the sender is different.
#[test]
fn an_answer_files_only_mail_with_the_names_of_the_question() {
    let (mut db, mut config) = readable();
    ask(&mut db, &mut config, "Incidents from sender@example.test");
    arrive_from(&mut db, 4, "other@example.test");
    answer_in(&mut db, &config, 1, EARLY);
    train_and_file(&mut db);
    let nobody_read_its_names = inside(&db, &config, &[3, 4]);
    assert!(nobody_read_its_names.is_empty());
    settle(&mut db, &config);
    assert_eq!(inside(&db, &config, &[3, 4]), [3]);
    assert!(voted(&db, &config, 3));
    db.execute(
        "UPDATE split_choice_notes SET question_hash=question_hash || '0'",
        [],
    )
    .unwrap();
    similar_mail(&mut db, 6);
    train_and_file(&mut db);
    assert!(
        inside(&db, &config, &[6]).is_empty(),
        "names by older rules"
    );
}

/// Rail cannot compare an amount. The person can still answer, and the model stays silent.
#[test]
fn a_question_with_an_amount_gets_no_vote() {
    let (mut db, mut config) = readable();
    ask(&mut db, &mut config, "Is this an incident above $500?");
    answer_in(&mut db, &config, 1, EARLY);
    settle(&mut db, &config);
    assert_eq!(lessons(&db, &config), [(1, 0, 1, false)]);
    assert!(!voted(&db, &config, 3) && inside(&db, &config, &[3]).is_empty());
}

/// The mail of the answer has one note for each split where the person chose.
#[test]
fn a_note_of_another_split_does_not_count_the_answer_twice() {
    let (mut db, config) = readable();
    answer_in(&mut db, &config, 1, EARLY);
    let add = SplitRouteRequest {
        source_split_id: None,
        ..request(&db, &config, &[1])
    };
    write(&mut db, |tx| route(tx, &add, LATE));
    teach_choices(&mut db, &config);
    assert_eq!(notes(&db), [(1, None), (1, None)]);
    let batch = reward::candidate(&db).unwrap().unwrap();
    let (_, status) = batch.train_with_status();
    assert_eq!(status.unwrap().signed_examples, 1);
}
