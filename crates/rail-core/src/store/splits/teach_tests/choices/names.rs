//! A question may name an address, a domain or a number. Its split learns like the others, and a
//! lesson files only mail with the same names in the same places.

use super::job::ask;
use super::*;
use crate::splits::ResolutionKind::Excluded;

const FIRING: &str =
    "Alert CheckoutLatency is firing. Requests take nine seconds. Page the on-call engineer.";
const RESOLVED: &str =
    "Alert CheckoutLatency is resolved. Requests take one second. Page the on-call engineer.";

/// The split wants the incidents of one sender, and conversation 1 teaches it.
fn taught() -> (Connection, SplitSnapshot) {
    let (mut db, mut config) = readable();
    ask(&mut db, &mut config, "Incidents from sender@example.test");
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    review(&mut db);
    (db, config)
}

/// The mail of `similar_mail`, from another sender.
fn arrive_from(db: &mut Connection, id: i64, sender: &str) {
    seed(db, 1, id);
    contents(db, id, &format!("Pager alert 010{id}"), ALERT);
    let from = format!(r#"[{{"address":"{sender}"}}]"#);
    db.execute(
        "UPDATE messages SET from_json=?1 WHERE thread_id=?2",
        params![from, id],
    )
    .unwrap();
    write(db, |tx| mark_dirty(tx, &[id], DirtyReason::Semantic));
}

#[test]
fn a_question_with_an_address_files_similar_mail() {
    let (mut db, config) = taught();
    assert_eq!(inside(&db, &config, &[3]), [3], "it was in the Inbox");
    arrive(&mut db, 1, 4, "Pager alert 0104", ALERT);
    assert_eq!(inside(&db, &config, &[4]), [4], "it arrived later");
}

#[test]
fn mail_of_another_sender_stays_where_it_is() {
    let (mut db, config) = taught();
    arrive_from(&mut db, 4, "other@example.test");
    arrive_from(&mut db, 5, "sender@example.test");
    assert_eq!(inside(&db, &config, &[4, 5]), [5]);
}

#[test]
fn firing_and_resolved_alerts_stay_apart() {
    let (mut db, mut config) = readable();
    ask(&mut db, &mut config, "Alerts from sender@example.test");
    contents(&db, 1, "[FIRING:1] CheckoutLatency", FIRING);
    write(&mut db, |tx| mark_dirty(tx, &[1], DirtyReason::Semantic));
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    arrive(&mut db, 1, 4, "[FIRING:2] CheckoutLatency", FIRING);
    arrive(&mut db, 1, 5, "[RESOLVED] CheckoutLatency", RESOLVED);
    assert_eq!(inside(&db, &config, &[4, 5]), [4]);
}

/// A saved example of an earlier Rail has no note, and a note of older rules has other names.
#[test]
fn a_lesson_acts_after_its_names_were_read_for_this_question() {
    let (mut db, config) = taught();
    db.execute(
        "UPDATE split_choice_notes SET question_hash=question_hash || '0'",
        [],
    )
    .unwrap();
    arrive(&mut db, 1, 4, "Pager alert 0104", ALERT);
    assert!(inside(&db, &config, &[4]).is_empty(), "older rules");
    db.execute("DELETE FROM split_choice_notes", []).unwrap();
    arrive(&mut db, 1, 5, "Pager alert 0105", ALERT);
    assert!(inside(&db, &config, &[5]).is_empty(), "no note");
    teach_choices(&mut db, &config);
    review(&mut db);
    assert_eq!(inside(&db, &config, &[4, 5]), [4, 5]);
}

/// Rail does not know the names in a mail that it cannot use. That is another thing than a mail
/// without the names.
#[test]
fn a_saved_example_without_usable_text_leaves_a_question_with_names_open() {
    let (mut db, mut config) = readable();
    ask(&mut db, &mut config, "Incidents from sender@example.test");
    save(&mut db, &config, 1, Include, true, false);
    contents(&db, 1, "", "Ok");
    write(&mut db, |tx| mark_dirty(tx, &[1], DirtyReason::Semantic));
    teach_choices(&mut db, &config);
    assert_eq!(notes(&db), [(1, Some("too_short".to_owned()))]);
    arrive_from(&mut db, 4, "other@example.test");
    assert!(inside(&db, &config, &[4]).is_empty());
}

/// Conversation 1, a mail from `sender@example.test`, is a saved example for this question.
fn saved_for(question: &str) -> (Connection, SplitSnapshot) {
    let (mut db, mut config) = readable();
    ask(&mut db, &mut config, question);
    save(&mut db, &config, 1, Include, true, false);
    teach_choices(&mut db, &config);
    review(&mut db);
    (db, config)
}

/// Another message with the same text comes into conversation 1. The names of a conversation are
/// those of everybody who wrote to it.
fn reply_from(db: &mut Connection, sender: &str) {
    let from = format!(r#"[{{"address":"{sender}"}}]"#);
    db.execute(
        "INSERT INTO messages(id,account_id,thread_id,remote_id,subject,from_json,to_json,date,
            internal_date,snippet,body_text,body_fetched_at)
         SELECT 100,account_id,thread_id,'100',subject,?1,to_json,date+60,internal_date+60000,
            snippet,body_text,1 FROM messages WHERE id=1",
        [from],
    )
    .unwrap();
    changed(db, 1);
}

/// Rail has another text for a conversation.
fn changed(db: &mut Connection, id: i64) {
    mark_fetched_thread_bodies(db, id);
    write(db, |tx| mark_dirty(tx, &[id], DirtyReason::Semantic));
}

/// `t` is about similar mail, and a plain answer is about one conversation.
#[test]
fn a_plain_answer_leaves_the_names_of_a_saved_example_alone() {
    type Answer = fn(&mut Connection, &SplitSnapshot);
    let answers: [(&str, Answer); 4] = [
        ("include", |db, config| {
            choose(db, config, 1, Include);
        }),
        ("exclude", |db, config| {
            choose(db, config, 1, Exclude);
        }),
        ("undo", |db, config| {
            let answer = choose(db, config, 1, Exclude);
            undo_answer(db, &answer);
        }),
        ("reset", |db, config| reset(db, config, 1)),
    ];
    let mut lost = Vec::new();
    let own_reply = ("Incidents from sender@example.test", "owner1@example.test");
    let other_reply = ("Incidents from other@example.test", "other@example.test");
    for (question, sender) in [own_reply, other_reply] {
        for (name, answer) in answers {
            let (mut db, config) = saved_for(question);
            assert_eq!(inside(&db, &config, &[3]), [3], "it follows the example");
            reply_from(&mut db, sender);
            answer(&mut db, &config);
            teach_choices(&mut db, &config);
            review(&mut db);
            arrive(&mut db, 1, 4, "Pager alert 0104", ALERT);
            let follows = inside(&db, &config, &[3, 4]);
            if follows != [3, 4] {
                lost.push((sender, name, follows));
            }
        }
    }
    assert!(lost.is_empty(), "the example acts no more: {lost:?}");
}

#[test]
fn mail_that_followed_a_choice_stays_when_the_choice_is_saved() {
    let (mut db, config) = taught();
    save(&mut db, &config, 1, Include, true, false);
    assert_eq!(inside(&db, &config, &[3]), [3], "before the job comes");
    teach_choices(&mut db, &config);
    review(&mut db);
    arrive(&mut db, 1, 4, "Pager alert 0104", ALERT);
    assert_eq!(inside(&db, &config, &[3, 4]), [3, 4]);
}

/// The words are the same, so the example stays. But the person speaks about the newer mail now.
#[test]
fn an_example_saved_again_has_the_names_of_the_newer_mail() {
    let (mut db, config) = saved_for("Incidents from other@example.test");
    let before = saved(&db);
    reply_from(&mut db, "other@example.test");
    save(&mut db, &config, 1, Include, true, false);
    assert_eq!(saved(&db), before);
    teach_choices(&mut db, &config);
    arrive_from(&mut db, 4, "sender@example.test");
    arrive_from(&mut db, 5, "other@example.test");
    assert_eq!(inside(&db, &config, &[4, 5]), [5]);
}

/// The job has not come yet, so nobody has read the names for the new example.
#[test]
fn the_names_of_an_older_example_do_not_count_for_a_new_one() {
    let (mut db, config) = saved_for("Incidents from other@example.test");
    reply_from(&mut db, "other@example.test");
    save(&mut db, &config, 1, Exclude, true, false);
    arrive_from(&mut db, 4, "sender@example.test");
    assert_eq!(verdict(&db, &config, 4), None);
    teach_choices(&mut db, &config);
    arrive_from(&mut db, 5, "sender@example.test");
    arrive_from(&mut db, 6, "other@example.test");
    assert_eq!(verdict(&db, &config, 5), None);
    assert_eq!(verdict(&db, &config, 6), Some(Excluded));
}

/// The review can come before the job. It does not know the names of the new example yet.
#[test]
fn the_inbox_is_looked_at_again_when_the_names_of_a_new_example_are_known() {
    let (mut db, config) = saved_for("Incidents from sender@example.test");
    save(&mut db, &config, 1, Exclude, true, false);
    review(&mut db);
    assert_eq!(verdict(&db, &config, 3), None);
    teach_choices(&mut db, &config);
    review(&mut db);
    assert_eq!(verdict(&db, &config, 3), Some(Excluded));
}

/// "No name of the question stands in this mail" is an answer. Before it, nobody knew the names.
#[test]
fn a_mail_without_the_names_acts_when_its_text_comes_back() {
    let (mut db, mut config) = readable();
    ask(&mut db, &mut config, "Incidents from kiln@example.test");
    save(&mut db, &config, 1, Include, true, false);
    contents(&db, 1, "", "Ok");
    changed(&mut db, 1);
    review(&mut db);
    teach_choices(&mut db, &config);
    assert_eq!(reviews(&db), 0, "no text, no names");
    assert!(inside(&db, &config, &[3]).is_empty());
    contents(&db, 1, "Pager alert 0101", ALERT);
    changed(&mut db, 1);
    teach_choices(&mut db, &config);
    review(&mut db);
    assert_eq!(inside(&db, &config, &[3]), [3]);
}
