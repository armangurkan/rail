//! A question may name an address, a domain or a number. Its split learns like the others, and a
//! lesson files only mail with the same names in the same places.

use super::job::ask;
use super::*;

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
