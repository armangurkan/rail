//! A choice is about the mail that was there when the person chose. A later reply is no part of it:
//! its sender would decide what the choice of the person teaches.

use super::job::{ask, names};
use super::names::arrive_from;
use super::*;

pub(super) const BILLING: &str =
    "The billing database is slow. Restart it before noon and tell the team.";

/// Somebody answers in conversation 1 one minute after the choices of these tests.
fn later_reply(db: &mut Connection, body: &str) {
    reply(db, 1, 100, "other@example.test", NOW + 80, body);
}

pub(super) fn words(db: &Connection) -> Vec<Vec<u8>> {
    saved(db).into_iter().map(|lesson| lesson.5).collect()
}

#[test]
fn a_later_reply_does_not_teach_for_an_older_choice() {
    let (mut db, config) = readable();
    contents(&db, 1, "", "Ok");
    changed(&mut db, 1);
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    let too_short = [(1, Some("too_short".to_owned()))];
    assert_eq!(notes(&db), too_short);
    later_reply(&mut db, ALERT);
    teach_choices(&mut db, &config);
    review(&mut db);
    assert_eq!(notes(&db), too_short);
    assert!(lessons(&db, &config).is_empty());
    assert!(inside(&db, &config, &[3]).is_empty());
}

#[test]
fn a_choice_keeps_its_words_and_names_after_an_edit_of_the_question() {
    let (mut db, mut config) = readable();
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    let before = words(&db);
    later_reply(&mut db, BILLING);
    ask(&mut db, &mut config, "Incidents from other@example.test");
    assert!(saved(&db).is_empty(), "an edit ends each lesson");
    teach_choices(&mut db, &config);
    assert_eq!(words(&db), before);
    assert_eq!(names(&db, 1), 0, "the later sender is none of its names");
}

#[test]
fn the_same_choice_again_teaches_the_newer_mail() {
    let (mut db, mut config) = readable();
    ask(&mut db, &mut config, "Incidents from other@example.test");
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    let before = words(&db);
    later_reply(&mut db, BILLING);
    save_at(&mut db, &config, 1, Include, false, false, NOW + 120);
    teach_choices(&mut db, &config);
    assert_ne!(words(&db), before);
    assert_ne!(names(&db, 1), 0);
}

/// The sync that brings the text stores the mail again, later than the choice.
#[test]
fn a_text_that_loads_after_the_choice_teaches() {
    let (mut db, config) = readable();
    db.execute("UPDATE messages SET body_text=NULL WHERE id=1", [])
        .unwrap();
    changed(&mut db, 1);
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    assert_eq!(notes(&db), [(1, Some("no_text".to_owned()))]);
    contents(&db, 1, "Pager alert 0101", ALERT);
    db.execute("UPDATE messages SET synced_at=?1 WHERE id=1", [NOW + 80])
        .unwrap();
    changed(&mut db, 1);
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config), [(1, 0, 1, true)]);
}

/// Without its choice nobody knows when the example was saved, so all of its mail counts.
#[test]
fn a_saved_example_without_a_choice_has_the_names_of_all_its_mail() {
    for (is_reset, follower) in [(false, 3), (true, 4)] {
        let (mut db, mut config) = readable();
        ask(&mut db, &mut config, "Incidents from other@example.test");
        save(&mut db, &config, 1, Include, true, false);
        if is_reset {
            reset(&mut db, &config, 1);
        }
        later_reply(&mut db, ALERT);
        arrive_from(&mut db, 4, "other@example.test");
        teach_choices(&mut db, &config);
        review(&mut db);
        assert_eq!(inside(&db, &config, &[3, 4]), [follower]);
    }
}
