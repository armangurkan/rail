//! What Teach me says about a choice: how many similar conversations follow it, or why none does.

use super::job::{ask, habit, similar_mail};
use super::left_out::change;
use super::names::arrive_from;
use super::votes::{EARLY, LATE, answer_in, move_out, settle, train_and_file};
use super::window::choose_each;
use super::*;
use crate::ops::splits::SplitTeachingState::{self, *};
use crate::ops::splits::{SplitTeachAction, SplitTeachFeedback};
use crate::store::splits::personal_review;

pub(super) const LIBRARY: &str =
    "The reading room closes at noon on Friday. Return borrowed books before that.";

/// The state of the choice for a conversation in the first split, and how many follow it.
fn state(db: &Connection, config: &SplitSnapshot, id: i64) -> Option<(SplitTeachingState, u32)> {
    let read = teach_read(db, &read_request(db, config, id)).unwrap();
    let teaching = read.teaching.get(&config.definitions[0].id)?;
    Some((teaching.state, teaching.followers))
}

#[test]
fn only_a_standing_choice_has_a_state() {
    let (mut db, mut config) = readable();
    assert_eq!(state(&db, &config, 1), None);
    choose(&mut db, &config, 1, Include);
    settle(&mut db, &config);
    assert_eq!(state(&db, &config, 1), Some((Teaches, 1)));
    assert_eq!(state(&db, &config, 3), None, "it follows the choice");
    let read = teach_read(&db, &read_request(&db, &config, 1)).unwrap();
    assert_eq!(read.teaching.len(), 1, "the other split has no choice");
    reset(&mut db, &config, 1);
    assert_eq!(state(&db, &config, 1), None);
    choose(&mut db, &config, 1, Include);
    change(&mut db, &mut config, |split| split.enabled = false);
    assert_eq!(state(&db, &config, 1), None, "the split is off");
}

#[test]
fn each_reason_has_its_state() {
    let plain = "Is this an incident?";
    let names: Vec<_> = (0..22).map(|n| format!("a{n}@example.test")).collect();
    let names = names.join(" ");
    let from_the_owner = r#"UPDATE messages SET from_json='[{"address":"owner1@example.test"}]'"#;
    for (question, mail, expected) in [
        (plain, "UPDATE messages SET body_text=NULL", NoText),
        (
            plain,
            "UPDATE messages SET subject=CAST(x'ff' AS TEXT)",
            NoText,
        ),
        (
            plain,
            "UPDATE messages SET body_text=hex(zeroblob(9000))",
            TooLong,
        ),
        (plain, from_the_owner, OwnMessage),
        (
            plain,
            "UPDATE messages SET subject='ok',body_text='ok'",
            TooShort,
        ),
        ("Is this about order 4412?", "", Number),
        ("Is this a bill above $500?", "", Amount),
        (names.as_str(), "", LongQuestion),
    ] {
        let (mut db, mut config) = readable();
        ask(&mut db, &mut config, question);
        choose(&mut db, &config, 1, Include);
        db.execute_batch(mail).unwrap();
        mark_fetched_thread_bodies(&db, 1);
        settle(&mut db, &config);
        // Teach me cannot open a conversation with an unreadable subject.
        let thread = thread_ref(&db, 1).unwrap().unwrap();
        let said = choices::teaching(&db, &thread).unwrap()[&config.definitions[0].id];
        assert_eq!(
            (said.state, said.followers),
            (expected, 0),
            "{question} {mail}"
        );
    }
}

/// Conversations 10 to 13 are the habit. Conversations 1, 3, 20 and 21 follow it.
#[test]
fn an_exception_to_a_habit_says_so() {
    let (mut db, config) = habit();
    similar_mail(&mut db, 30);
    choose(&mut db, &config, 30, Exclude);
    settle(&mut db, &config);
    assert_eq!(state(&db, &config, 30), Some((SetAside, 0)));
    assert_eq!(state(&db, &config, 10), Some((Teaches, 4)));
}

#[test]
fn a_split_with_a_filter_says_so() {
    let (mut db, mut config) = readable();
    choose(&mut db, &config, 1, Include);
    change(&mut db, &mut config, |split| {
        split.question.clear();
        split.filter = "from:<other@example.test>".into();
    });
    settle(&mut db, &config);
    assert_eq!(state(&db, &config, 1), Some((Filter, 0)));
}

#[test]
fn a_forgotten_choice_says_so() {
    let (mut db, config) = readable();
    choose(&mut db, &config, 1, Include);
    settle(&mut db, &config);
    save(&mut db, &config, 1, Include, false, true);
    assert_eq!(state(&db, &config, 1), Some((Forgotten, 0)));
    settle(&mut db, &config);
    assert_eq!(state(&db, &config, 1), Some((Forgotten, 0)));
    choose(&mut db, &config, 1, Include);
    settle(&mut db, &config);
    assert_eq!(state(&db, &config, 1), Some((Teaches, 1)));
}

/// Saved examples and the newest choices share the places of a split.
#[test]
fn a_choice_outside_the_window_is_older() {
    for saved in [false, true] {
        let (mut db, config) = readable();
        choose(&mut db, &config, 1, Include);
        if saved {
            for id in 100..228 {
                similar_mail(&mut db, id);
                save(&mut db, &config, id, Include, true, false);
            }
        } else {
            choose_each(&mut db, &config, 100..228);
        }
        settle(&mut db, &config);
        assert_eq!(state(&db, &config, 1), Some((Older, 0)), "{saved}");
        assert_eq!(state(&db, &config, 100), Some((Teaches, 1)), "{saved}");
    }
}

/// A saved example counts as four choices, so it takes three newer ones to stand against it.
#[test]
fn opposite_lessons_about_similar_mail_disagree() {
    for (saved, against) in [(false, 4..5), (true, 4..7)] {
        let (mut db, config) = readable();
        save(&mut db, &config, 1, Include, saved, false);
        move_out(&mut db, &config, against.clone());
        for id in std::iter::once(1).chain(against) {
            assert_eq!(
                state(&db, &config, id),
                Some((Disagrees, 0)),
                "{saved} {id}"
            );
        }
    }
}

/// Conversation 4 has the words of conversation 1, and another sender. Conversation 5 has other
/// words.
#[test]
fn an_opposite_lesson_about_other_mail_changes_nothing() {
    let (mut db, mut config) = readable();
    ask(&mut db, &mut config, "Incidents from sender@example.test");
    arrive_from(&mut db, 4, "other@example.test");
    arrive(&mut db, 1, 5, "Library hours", LIBRARY);
    choose(&mut db, &config, 1, Include);
    choose(&mut db, &config, 4, Exclude);
    choose(&mut db, &config, 5, Exclude);
    settle(&mut db, &config);
    assert_eq!(state(&db, &config, 1), Some((Teaches, 1)));
}

/// A lesson comes before a vote of the model, and only the model learns from an answer. The answer
/// counts as four choices, so it takes three newer ones to stand against it.
#[test]
fn an_opposite_answer_changes_nothing() {
    let (mut db, config) = readable();
    answer_in(&mut db, &config, 1, EARLY);
    move_out(&mut db, &config, 4..7);
    assert_eq!(verdict(&db, &config, 3), Some(ResolutionKind::Excluded));
    assert_eq!(state(&db, &config, 4), Some((Teaches, 1)));
    assert_eq!(state(&db, &config, 1), Some((Trains, 0)));
}

/// The look at the Inbox can end before the model has learned from the answer.
#[test]
fn an_answer_to_a_suggestion_trains() {
    let (mut db, config) = readable();
    answer_in(&mut db, &config, 1, EARLY);
    teach_choices(&mut db, &config);
    review(&mut db);
    assert_eq!(reviews(&db), 0);
    assert_eq!(state(&db, &config, 1), Some((Pending, 0)));
    settle(&mut db, &config);
    assert_eq!(state(&db, &config, 1), Some((Trains, 1)));
}

/// Rail compares mail with a lesson only when it knows which names of the question the mail of the
/// lesson has.
#[test]
fn a_saved_example_without_the_names_of_the_question_says_why() {
    for answered in [false, true] {
        let (mut db, mut config) = readable();
        ask(&mut db, &mut config, "Incidents from sender@example.test");
        if answered {
            answer_in(&mut db, &config, 1, EARLY);
        } else {
            save(&mut db, &config, 1, Include, true, false);
        }
        train_and_file(&mut db);
        assert_eq!(state(&db, &config, 1), Some((Pending, 0)), "{answered}");
        contents(&db, 1, "", "Ok");
        write(&mut db, |tx| mark_dirty(tx, &[1], DirtyReason::Semantic));
        settle(&mut db, &config);
        assert_eq!(state(&db, &config, 1), Some((TooShort, 0)), "{answered}");
    }
}

/// A plain choice never changes a saved example.
#[test]
fn a_saved_example_that_says_the_opposite_is_named() {
    for answered in [false, true] {
        let (mut db, config) = readable();
        if answered {
            answer_in(&mut db, &config, 1, EARLY);
        } else {
            save(&mut db, &config, 1, Include, true, false);
        }
        settle(&mut db, &config);
        choose(&mut db, &config, 1, Exclude);
        settle(&mut db, &config);
        assert_eq!(
            state(&db, &config, 1),
            Some((SavedExample, 0)),
            "{answered}"
        );
    }
}

/// Rail compares no mail with a lesson whose names it does not know, and the job reads them again.
#[test]
fn a_lesson_from_older_rules_waits_for_the_job() {
    for (question, expected) in [
        ("Incidents from sender@example.test", (Pending, 0)),
        ("Is this an incident?", (Teaches, 1)),
    ] {
        let (mut db, mut config) = readable();
        ask(&mut db, &mut config, question);
        choose(&mut db, &config, 1, Include);
        settle(&mut db, &config);
        assert_eq!(state(&db, &config, 1), Some((Teaches, 1)), "{question}");
        let older = "UPDATE split_choice_notes SET question_hash=question_hash || '0'";
        db.execute(older, []).unwrap();
        assert_eq!(state(&db, &config, 1), Some(expected), "{question}");
    }
}

/// The job has not read the mail for the present choice.
#[test]
fn a_choice_waits_when_its_lesson_or_its_reason_is_old() {
    let (mut db, config) = readable();
    choose(&mut db, &config, 1, Include);
    settle(&mut db, &config);
    choose(&mut db, &config, 1, Exclude);
    assert_eq!(state(&db, &config, 1), Some((Pending, 0)), "the choice");
    db.execute("UPDATE messages SET body_text=NULL WHERE thread_id=3", [])
        .unwrap();
    choose(&mut db, &config, 3, Include);
    settle(&mut db, &config);
    assert_eq!(state(&db, &config, 3), Some((NoText, 0)));
    write(&mut db, |tx| mark_dirty(tx, &[3], DirtyReason::Semantic));
    assert_eq!(state(&db, &config, 3), Some((Pending, 0)), "the mail");
}

/// Jev has answered that this mail belongs in no split, and has said what kind of mail it is.
fn jev_says(db: &mut Connection, config: &SplitSnapshot, id: i64, kind: MailEvidence) {
    // The fixture allows two questions on one day.
    let at = id * 86_400;
    let claimed = lease(db, config, id, at);
    reserved(write(db, |tx| {
        reserve_request(tx, &claimed.lease, "1970-01-01", at)
    }));
    let mut batch = answers(config);
    batch.answers.values_mut().for_each(|sure| *sure = 0.1);
    batch.mail_evidence = Some(kind);
    assert!(write(db, |tx| complete(tx, &claimed.lease, &batch, at + 1)));
}

/// The trained model suggests "in", and the person answers.
fn answer_the_model(
    db: &mut Connection,
    config: &SplitSnapshot,
    id: i64,
    feedback: SplitTeachFeedback,
) {
    let mut answer = reward_learning::offer(db, config, id);
    assert_eq!(answer.proposal.action, SplitTeachAction::Include);
    answer.feedback = feedback;
    let proof = prepare_feedback(db, &answer).unwrap();
    write(db, |tx| {
        rules::teach_feedback(tx, &answer, &proof, EARLY + 1)
    });
}

/// One answer speaks for all mail of its kind, also with other words. Rail notes only the oldest
/// answer that does.
#[test]
fn an_answer_about_a_kind_of_mail_counts_all_mail_of_this_kind() {
    let (mut db, mut config) = readable();
    ask(&mut db, &mut config, "Is this a newsletter?");
    contents(
        &db,
        1,
        "Garden newsletter",
        "Tulips and roses need fresh soil in spring",
    );
    contents(
        &db,
        3,
        "Travel newsletter",
        "Slow trains cross the mountains every autumn",
    );
    write(&mut db, |tx| mark_dirty(tx, &[1, 3], DirtyReason::Semantic));
    let third = "Pumpkin soup with beans and warm bread";
    arrive(&mut db, 1, 4, "Cooking newsletter", third);
    for id in [1, 3, 4] {
        jev_says(&mut db, &config, id, MailEvidence::Publication);
    }
    answer_in(&mut db, &config, 1, EARLY);
    settle(&mut db, &config);
    answer_the_model(&mut db, &config, 3, SplitTeachFeedback::Accept);
    settle(&mut db, &config);
    assert_eq!(state(&db, &config, 1), Some((Trains, 1)), "noted");
    assert_eq!(state(&db, &config, 3), Some((Trains, 1)), "not noted");
}

/// Two answers disagree about this mail, so the model is silent. Three plain choices file it, and
/// the answer that agrees with them shares their followers.
#[test]
fn an_answer_counts_what_similar_choices_file() {
    let (mut db, config) = readable();
    answer_in(&mut db, &config, 1, EARLY);
    settle(&mut db, &config);
    similar_mail(&mut db, 5);
    answer_the_model(&mut db, &config, 5, SplitTeachFeedback::Reject);
    choose_each(&mut db, &config, 10..13);
    settle(&mut db, &config);
    assert_eq!(state(&db, &config, 10), Some((Teaches, 1)));
    assert_eq!(state(&db, &config, 1), Some((Trains, 1)));
}

/// The model is silent here too. The plain choices came first, and that says nothing about the mail
/// that the answer covers.
#[test]
fn a_newer_answer_counts_what_older_choices_file() {
    let (mut db, config) = readable();
    choose_each(&mut db, &config, 10..13);
    settle(&mut db, &config);
    similar_mail(&mut db, 5);
    settle(&mut db, &config);
    for (id, feedback) in [
        (1, SplitTeachFeedback::Accept),
        (5, SplitTeachFeedback::Reject),
    ] {
        answer_the_model(&mut db, &config, id, feedback);
        settle(&mut db, &config);
    }
    assert_eq!(state(&db, &config, 10), Some((Teaches, 1)));
    assert_eq!(state(&db, &config, 1), Some((Trains, 1)));
}

/// Only the model waits for its training.
#[test]
fn a_lesson_acts_before_the_model_has_learned() {
    let (mut db, config) = readable();
    answer_in(&mut db, &config, 1, EARLY);
    similar_mail(&mut db, 4);
    choose(&mut db, &config, 4, Include);
    teach_choices(&mut db, &config);
    review(&mut db);
    assert_eq!(state(&db, &config, 1), Some((Pending, 0)));
    assert_eq!(state(&db, &config, 4), Some((Teaches, 1)));
}

#[test]
fn nothing_is_final_before_the_work_is_done() {
    let (mut db, config) = readable();
    choose(&mut db, &config, 1, Include);
    assert_eq!(state(&db, &config, 1), Some((Pending, 0)));
    teach_choices(&mut db, &config);
    assert_eq!(reviews(&db), 1);
    assert_eq!(state(&db, &config, 1), Some((Pending, 0)), "the Inbox");
    review(&mut db);
    assert_eq!(state(&db, &config, 1), Some((Teaches, 1)));
    write(&mut db, |tx| personal_review::request(tx, 2));
    assert_eq!(state(&db, &config, 1), Some((Teaches, 1)), "account 2");
    db.execute_batch(
        "UPDATE split_runtime SET ready=0; UPDATE split_reconcile_state SET published=0",
    )
    .unwrap();
    assert_eq!(state(&db, &config, 1), Some((Pending, 0)), "the index");
}

/// The number against what Rail does with each conversation. Conversations 3, 4 and 5 have the
/// words of the choice.
#[test]
fn followers_are_the_inbox_conversations_that_a_lesson_files() {
    for (change, followers) in [
        ("", 3),
        ("DELETE FROM message_folders WHERE message_id=4", 2),
        (
            "UPDATE split_thread_state SET dirty_revision=dirty_revision+1 WHERE thread_id=4",
            2,
        ),
        (
            "UPDATE split_memberships SET definition_hash='0' WHERE thread_id=4",
            2,
        ),
        (
            "UPDATE split_memberships SET personal_opposition=personal_opposition+1
             WHERE thread_id=4",
            2,
        ),
        (
            "UPDATE split_memberships SET reward_version=9 WHERE thread_id=4",
            2,
        ),
    ] {
        let (mut db, config) = readable();
        similar_mail(&mut db, 4);
        similar_mail(&mut db, 5);
        choose(&mut db, &config, 1, Include);
        settle(&mut db, &config);
        db.execute_batch(change).unwrap();
        let filed = (3..6).filter(|id| verdict(&db, &config, *id).is_some());
        assert_eq!(filed.count(), followers, "{change}");
        let said = Some((Teaches, u32::try_from(followers).unwrap()));
        assert_eq!(state(&db, &config, 1), said, "{change}");
    }
}

/// A Move is two choices: out of the one split, and into the other one.
#[test]
fn each_split_counts_its_own_followers() {
    let (mut db, config) = readable();
    let change = request(&db, &config, &[1]);
    write(&mut db, |tx| route(tx, &change, EARLY));
    settle(&mut db, &config);
    let read = teach_read(&db, &read_request(&db, &config, 1)).unwrap();
    for split in &config.definitions {
        let said = read.teaching[&split.id];
        assert_eq!((said.state, said.followers), (Teaches, 1), "{}", split.name);
    }
}

/// Conversation 4 comes from another sender, and the person has a rule for this sender.
#[test]
fn mail_with_a_rule_for_its_sender_follows_no_choice() {
    let (mut db, config) = readable();
    arrive_from(&mut db, 4, "other@example.test");
    choose(&mut db, &config, 1, Include);
    settle(&mut db, &config);
    assert_eq!(state(&db, &config, 1), Some((Teaches, 2)));
    let mut rule = request(&db, &config, &[4]);
    rule.scope = SplitScope::Sender;
    write(&mut db, |tx| route(tx, &rule, LATE));
    settle(&mut db, &config);
    assert_eq!(verdict(&db, &config, 4), None);
    assert_eq!(state(&db, &config, 1), Some((Teaches, 1)));
}

/// Rail notes one lesson for each conversation that follows. Similar choices stand together.
#[test]
fn similar_choices_share_their_followers() {
    let (mut db, config) = readable();
    similar_mail(&mut db, 4);
    arrive(&mut db, 1, 5, "Library hours", LIBRARY);
    arrive(&mut db, 1, 6, "Library hours", LIBRARY);
    for id in [1, 3, 5] {
        choose(&mut db, &config, id, Include);
        settle(&mut db, &config);
    }
    let said = [1, 3, 5].map(|id| state(&db, &config, id));
    assert_eq!(said, [Some((Teaches, 1)); 3]);
}

/// Three notices about the hours. The words of `CLOSES` are close to those of the two others, and
/// the two others are too far from each other.
const CLOSES: &str = "Reading room closes Friday noon sharp.";
const EVENING: &str = "Reading room closes Friday evening early.";
const OPENS: &str = "Reading room opens Sunday noon sharp.";

/// Only the older choice is about mail like conversation 6.
#[test]
fn a_newer_choice_counts_no_mail_of_an_older_one() {
    for (decision, result) in [
        (Include, ResolutionKind::Included),
        (Exclude, ResolutionKind::Excluded),
    ] {
        let (mut db, config) = readable();
        for (id, body) in [(5, CLOSES), (6, EVENING), (7, OPENS)] {
            arrive(&mut db, 1, id, "Library hours", body);
        }
        for id in [5, 7] {
            choose(&mut db, &config, id, decision);
            settle(&mut db, &config);
        }
        assert_eq!(verdict(&db, &config, 6), Some(result));
        let said = [5, 7].map(|id| state(&db, &config, id));
        assert_eq!(said, [Some((Teaches, 1)), Some((Teaches, 0))]);
    }
}

/// Rail notes the newest choice for a mail. An older one counts this mail when the two choices are
/// similar, also if the mail itself is not like the older one. It counts no mail of other choices.
#[test]
fn an_older_choice_counts_the_mail_of_similar_newer_ones() {
    let (mut db, config) = readable();
    let staff = "Staff meeting closes Friday evening early.";
    for (id, body) in [(5, CLOSES), (6, EVENING), (7, OPENS), (8, staff)] {
        arrive(&mut db, 1, id, "Library hours", body);
    }
    for id in [7, 5] {
        choose(&mut db, &config, id, Include);
        settle(&mut db, &config);
    }
    let said = [7, 5].map(|id| state(&db, &config, id));
    assert_eq!(said, [Some((Teaches, 1)); 2]);
    choose(&mut db, &config, 8, Include);
    settle(&mut db, &config);
    let said = [7, 5, 8].map(|id| state(&db, &config, id));
    assert_eq!(said, [0, 0, 1].map(|followers| Some((Teaches, followers))));
}

/// Conversation 4 says "out". Conversation 3 stays in the Inbox because of that.
#[test]
fn mail_that_stays_out_follows_too() {
    let (mut db, config) = readable();
    choose(&mut db, &config, 1, Exclude);
    settle(&mut db, &config);
    assert_eq!(verdict(&db, &config, 3), Some(ResolutionKind::Excluded));
    assert_eq!(state(&db, &config, 1), Some((Teaches, 1)));
}

/// The vote of the model files conversation 3, also when a lesson says the same.
#[test]
fn an_answer_and_a_lesson_share_their_followers() {
    let (mut db, config) = readable();
    answer_in(&mut db, &config, 1, EARLY);
    settle(&mut db, &config);
    assert_eq!(state(&db, &config, 1), Some((Trains, 1)));
    similar_mail(&mut db, 4);
    choose(&mut db, &config, 4, Include);
    settle(&mut db, &config);
    assert_eq!(state(&db, &config, 4), Some((Teaches, 1)));
    assert_eq!(state(&db, &config, 1), Some((Trains, 1)));
}
