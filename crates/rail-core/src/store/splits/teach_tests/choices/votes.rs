//! The small trained model learns from the answers to a suggestion. It files similar mail too,
//! also when this mail lacks a word of the question.

use super::job::{ask, similar_mail};
use super::names::arrive_from;
use super::*;
use crate::ops::splits::{SplitRouteRequest, SplitTeachAction, SplitTeachProposalSource};
use crate::store::splits::{reward, teach_tests::reward_learning};

/// Before and after the moves of `choose` and the lessons of `save`.
pub(super) const EARLY: i64 = NOW + 7;
pub(super) const LATE: i64 = NOW + 30;

/// The answer "in". Before the model has learned, the split suggests to leave the mail out, and
/// the person refuses that.
pub(super) fn answer_in(db: &mut Connection, config: &SplitSnapshot, id: i64, now: i64) {
    let answer = reward_learning::offer(db, config, id);
    assert_eq!(answer.proposal.action, SplitTeachAction::Exclude);
    let proof = prepare_feedback(db, &answer).unwrap();
    write(db, |tx| rules::teach_feedback(tx, &answer, &proof, now));
}

/// Works like the split worker until nothing is left to do.
pub(super) fn settle(db: &mut Connection, config: &SplitSnapshot) {
    teach_choices(db, config);
    train_and_file(db);
}

/// The training, the look at the Inbox, and the check of each new mail.
pub(super) fn train_and_file(db: &mut Connection) {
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

/// Conversation 1 has the answer "in". The model has learned from it, so its vote files
/// conversation 3.
fn answered() -> (Connection, SplitSnapshot) {
    let (mut db, config) = readable();
    answer_in(&mut db, &config, 1, EARLY);
    settle(&mut db, &config);
    assert_eq!(inside(&db, &config, &[3]), [3]);
    assert!(voted(&db, &config, 3));
    (db, config)
}

/// The person moves these conversations out of the split. They have the words of conversation 1.
pub(super) fn move_out(db: &mut Connection, config: &SplitSnapshot, ids: std::ops::Range<i64>) {
    for id in ids {
        similar_mail(db, id);
        choose(db, config, id, Exclude);
    }
    settle(db, config);
}

/// Who decides about conversation 3 of the Inbox and about new mail with the same words: what the
/// lessons say, or `None` with whether the vote files the mail.
fn old_and_new(db: &mut Connection, config: &SplitSnapshot) -> [(Option<ResolutionKind>, bool); 2] {
    similar_mail(db, 20);
    settle(db, config);
    [3, 20].map(|id| (verdict(db, config, id), voted(db, config, id)))
}

/// Three moves are more than one answer, so the lessons say "out". The model still says "in".
#[test]
fn three_moves_against_an_answer_beat_its_vote() {
    let (mut db, config) = answered();
    move_out(&mut db, &config, 10..13);
    let out = (Some(ResolutionKind::Excluded), false);
    assert_eq!(old_and_new(&mut db, &config), [out, out]);
}

#[test]
fn one_or_two_moves_against_an_answer_are_exceptions() {
    for moves in [10..11, 10..12] {
        let (mut db, config) = answered();
        move_out(&mut db, &config, moves.clone());
        for id in moves {
            assert!(notes(&db).contains(&(id, Some("set_aside".into()))));
        }
        let vote_in = (Some(ResolutionKind::Included), true);
        assert_eq!(old_and_new(&mut db, &config), [vote_in, vote_in]);
    }
}

#[test]
fn an_answer_turns_an_older_habit() {
    let (mut db, config) = readable();
    move_out(&mut db, &config, 10..15);
    assert!(inside(&db, &config, &[1, 3]).is_empty());
    assert_eq!(verdict(&db, &config, 3), Some(ResolutionKind::Excluded));
    answer_in(&mut db, &config, 1, LATE);
    settle(&mut db, &config);
    let vote_in = (Some(ResolutionKind::Included), true);
    assert_eq!(old_and_new(&mut db, &config), [vote_in, vote_in]);
}

/// "Teach similar mail" says "out", and an answer to a suggestion says "in". The order of the two
/// and the way that a conversation takes to its split change nothing.
#[test]
fn new_mail_and_the_review_give_the_same_filing() {
    let out = (Some(ResolutionKind::Excluded), false);
    let (mut db, config) = answered();
    similar_mail(&mut db, 10);
    save(&mut db, &config, 10, Exclude, true, false);
    settle(&mut db, &config);
    assert_eq!(
        old_and_new(&mut db, &config),
        [out, out],
        "the answer first"
    );

    let (mut db, config) = readable();
    similar_mail(&mut db, 10);
    save(&mut db, &config, 10, Exclude, true, false);
    settle(&mut db, &config);
    answer_in(&mut db, &config, 1, LATE);
    settle(&mut db, &config);
    assert_eq!(
        old_and_new(&mut db, &config),
        [out, out],
        "the lesson first"
    );
}

#[test]
fn the_vote_counts_again_when_the_lessons_against_it_go() {
    let vote_in = (Some(ResolutionKind::Included), true);
    let (mut db, config) = answered();
    move_out(&mut db, &config, 10..12);
    similar_mail(&mut db, 12);
    let third = choose(&mut db, &config, 12, Exclude);
    settle(&mut db, &config);
    assert_eq!(verdict(&db, &config, 3), Some(ResolutionKind::Excluded));
    undo_answer(&mut db, &third);
    settle(&mut db, &config);
    let filed = old_and_new(&mut db, &config);
    assert_eq!(filed, [vote_in, vote_in], "undo of the third move");

    let (mut db, config) = answered();
    similar_mail(&mut db, 10);
    save(&mut db, &config, 10, Exclude, true, false);
    settle(&mut db, &config);
    assert_eq!(verdict(&db, &config, 3), Some(ResolutionKind::Excluded));
    save(&mut db, &config, 10, Exclude, false, true);
    settle(&mut db, &config);
    let filed = old_and_new(&mut db, &config);
    assert_eq!(filed, [vote_in, vote_in], "the lesson is forgotten");
}

/// A lesson holds the words of a mail without facts about it. A mail that says "healthy" has
/// another kind with them. A question with an address also needs the names of each lesson.
#[test]
fn a_lesson_beats_a_vote_with_its_own_words_and_names() {
    let healthy = "The nightly check is complete. Every checkout server is healthy this morning.";
    for (question, text) in [
        ("Incidents from sender@example.test", ALERT),
        ("Is this a bill?", healthy),
    ] {
        let (mut db, mut config) = readable();
        ask(&mut db, &mut config, question);
        for id in [1, 3] {
            contents(&db, id, &format!("Pager alert {id}"), text);
        }
        write(&mut db, |tx| mark_dirty(tx, &[1, 3], DirtyReason::Semantic));
        arrive(&mut db, 1, 10, "Pager alert 10", text);
        answer_in(&mut db, &config, 1, EARLY);
        settle(&mut db, &config);
        assert!(voted(&db, &config, 3), "{question}");
        save(&mut db, &config, 10, Exclude, true, false);
        settle(&mut db, &config);
        assert_eq!(
            verdict(&db, &config, 3),
            Some(ResolutionKind::Excluded),
            "{question}"
        );
        assert!(!voted(&db, &config, 3), "{question}");
    }
}

/// Two opposite lessons say nothing about similar mail. The vote counts.
#[test]
fn lessons_that_disagree_leave_the_vote_alone() {
    let (mut db, config) = answered();
    for (id, answer) in [(10, Exclude), (11, Include)] {
        similar_mail(&mut db, id);
        save(&mut db, &config, id, answer, true, false);
    }
    settle(&mut db, &config);
    let vote_in = (Some(ResolutionKind::Included), true);
    assert_eq!(old_and_new(&mut db, &config), [vote_in, vote_in]);
}

/// The model learns from the answer to its own suggestion, so the window shows what the model
/// says, also where a lesson files the mail.
#[test]
fn the_suggestion_keeps_the_opinion_of_the_model() {
    let (mut db, config) = answered();
    move_out(&mut db, &config, 10..13);
    assert_eq!(verdict(&db, &config, 3), Some(ResolutionKind::Excluded));
    let shown = reward_learning::offer(&db, &config, 3).proposal;
    assert_eq!(shown.action, SplitTeachAction::Include);
    assert_eq!(shown.source, SplitTeachProposalSource::Learned);
}

/// The person saves a lesson while the worker computes the vote for one new mail.
#[test]
fn a_vote_from_before_a_lesson_is_computed_again() {
    let (mut db, config) = answered();
    similar_mail(&mut db, 4);
    let old = reward::pending_point(&db).unwrap().unwrap();
    similar_mail(&mut db, 10);
    save(&mut db, &config, 10, Exclude, true, false);
    teach_choices(&mut db, &config);
    review(&mut db);
    let out = Some(ResolutionKind::Excluded);
    assert_eq!(verdict(&db, &config, 4), out, "the lesson");
    write(&mut db, |tx| reward::apply_point(tx, &old));
    train_and_file(&mut db);
    assert_eq!(verdict(&db, &config, 4), out, "the old vote");
    assert!(!voted(&db, &config, 4));
}

/// The job writes down which names the mail of a saved example has. Until then the lesson is silent
/// for a question with names.
#[test]
fn a_vote_from_before_the_names_of_a_lesson_is_computed_again() {
    let (mut db, mut config) = readable();
    ask(&mut db, &mut config, "Incidents from sender@example.test");
    answer_in(&mut db, &config, 1, EARLY);
    similar_mail(&mut db, 10);
    settle(&mut db, &config);
    save(&mut db, &config, 10, Exclude, true, false);
    assert!(reward::pending_point(&db).unwrap().is_none());
    similar_mail(&mut db, 4);
    let old = reward::pending_point(&db).unwrap().unwrap();
    teach_choices(&mut db, &config);
    review(&mut db);
    let out = Some(ResolutionKind::Excluded);
    assert_eq!(verdict(&db, &config, 4), out, "the lesson");
    write(&mut db, |tx| reward::apply_point(tx, &old));
    train_and_file(&mut db);
    assert_eq!(verdict(&db, &config, 4), out, "the old vote");
    assert!(!voted(&db, &config, 4));
}

/// A lesson of another account asks for no look at this Inbox. The vote still comes.
#[test]
fn a_vote_is_not_lost_when_any_lesson_changes() {
    let (mut db, config) = answered();
    similar_mail(&mut db, 4);
    let old = reward::pending_point(&db).unwrap().unwrap();
    let clock = "UPDATE split_personal_clock SET revision=revision+1";
    db.execute(clock, []).unwrap();
    write(&mut db, |tx| reward::apply_point(tx, &old));
    train_and_file(&mut db);
    assert!(voted(&db, &config, 4));
}
