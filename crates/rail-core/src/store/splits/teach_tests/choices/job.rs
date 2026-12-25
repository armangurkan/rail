//! What the job does when the state, the question, the consent or the mail changes, and when the
//! choices of the person contradict each other.

use super::*;
use crate::splits::ResolutionKind::{Excluded, Included};

/// The job works for a while and stops at any point.
fn write_pages(db: &mut Connection, config: &SplitSnapshot, pages: usize) {
    for _ in 0..pages {
        let page = next_page(db, config).unwrap();
        assert!(write(db, |tx| choices::apply_page(tx, &page)));
    }
}

/// The first page of a choice holds notes, the second one lessons.
#[test]
fn a_page_for_an_older_state_writes_nothing() {
    for change in [
        "UPDATE split_personal_clock SET revision=revision+1",
        "UPDATE split_runtime SET next_rule_revision=next_rule_revision+1",
        "UPDATE split_runtime SET generation=generation+1",
        "UPDATE split_runtime SET ready=0",
        "UPDATE split_runtime SET ready=0,enabled=0",
    ] {
        for written in [0, 1] {
            let (mut db, config) = readable();
            choose(&mut db, &config, 1, Include);
            write_pages(&mut db, &config, written);
            let page = next_page(&db, &config).unwrap();
            db.execute(change, []).unwrap();
            let before = (lessons(&db, &config), notes(&db));
            assert!(
                !write(&mut db, |tx| choices::apply_page(tx, &page)),
                "{change}"
            );
            assert_eq!((lessons(&db, &config), notes(&db)), before, "{change}");
        }
    }
}

/// A sync raises the revision of the view all the time.
#[test]
fn another_view_does_not_stop_a_page() {
    let (mut db, config) = readable();
    choose(&mut db, &config, 1, Include);
    let page = next_page(&db, &config).unwrap();
    db.execute("UPDATE split_runtime SET view_revision=view_revision+1", [])
        .unwrap();
    assert!(write(&mut db, |tx| choices::apply_page(tx, &page)));
    assert_eq!(notes(&db), [(1, None)]);
}

#[test]
fn a_page_leaves_out_mail_that_has_changed() {
    let (mut db, config) = readable();
    choose(&mut db, &config, 1, Include);
    choose(&mut db, &config, 3, Include);
    let changes = |db: &mut Connection| {
        let page = next_page(db, &config).unwrap();
        write(db, |tx| mark_dirty(tx, &[3], DirtyReason::Semantic));
        assert!(write(db, |tx| choices::apply_page(tx, &page)));
    };
    changes(&mut db);
    assert_eq!(notes(&db), [(1, None)]);
    write_pages(&mut db, &config, 1);
    changes(&mut db);
    assert_eq!(lessons(&db, &config), [(1, 0, 1, true)]);
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config), [(1, 0, 1, true), (3, 0, 1, true)]);
}

/// The store can give the number of a deleted conversation to a new one.
#[test]
fn a_page_leaves_out_another_conversation_with_the_same_number() {
    let (mut db, config) = readable();
    choose(&mut db, &config, 1, Include);
    let page = next_page(&db, &config).unwrap();
    db.execute(
        "UPDATE split_thread_state SET incarnation='30000000-0000-4000-8000-000000000001'
         WHERE thread_id=1",
        [],
    )
    .unwrap();
    assert!(write(&mut db, |tx| choices::apply_page(tx, &page)));
    assert_eq!(notes(&db), []);
}

/// Each new view makes the windows read their lists again.
#[test]
fn only_a_changed_lesson_gives_a_new_view() {
    let view = |db: &Connection| runtime(db).unwrap().view_revision;
    let (mut db, config) = habit();
    similar_mail(&mut db, 30);
    choose(&mut db, &config, 30, Exclude);
    let before = view(&db);
    teach_choices(&mut db, &config);
    assert!(notes(&db).contains(&(30, Some("set_aside".into()))));
    assert_eq!(view(&db), before, "a note alone");

    similar_mail(&mut db, 31);
    choose(&mut db, &config, 31, Include);
    let before = view(&db);
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config).last(), Some(&(31, 0, 1, true)));
    assert_ne!(view(&db), before, "a lesson");
}

pub(super) fn ask(db: &mut Connection, config: &mut SplitSnapshot, question: &str) {
    config.definitions[0].question = question.into();
    config.revision = ConfigRevision::from_bytes(question.as_bytes());
    write(db, |tx| reconcile(tx, config));
}

/// An edit of the question ends each lesson of the split. The choices still stand.
#[test]
fn a_question_edit_keeps_the_split_taught() {
    let (mut db, mut config) = readable();
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config), [(1, 0, 1, true)]);
    ask(&mut db, &mut config, "Is this an incident of the shop?");
    assert_eq!(lessons(&db, &config), []);
    teach_choices(&mut db, &config);
    assert_eq!(lessons(&db, &config), [(1, 0, 1, true)]);
}

/// The names in the note of a conversation.
pub(super) fn names(db: &Connection, id: i64) -> i64 {
    db.query_row(
        "SELECT names FROM split_choice_notes WHERE thread_id=?1",
        [id],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn an_edit_that_adds_an_address_reads_the_mail_again() {
    let (mut db, mut config) = readable();
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    assert_eq!(names(&db, 1), 0);
    ask(
        &mut db,
        &mut config,
        "Is this an incident from sender@example.test?",
    );
    teach_choices(&mut db, &config);
    assert_ne!(names(&db, 1), 0);
    assert_eq!(lessons(&db, &config), [(1, 0, 1, true)]);
}

#[test]
fn withdrawn_consent_deletes_the_words_and_a_new_consent_teaches_again() {
    let (mut db, mut config) = readable();
    for id in [1, 2, 3] {
        contents(&db, id, &format!("Pager alert 010{id}"), ALERT);
        choose(&mut db, &config, id, Include);
    }
    teach_choices(&mut db, &config);
    let all = [(1, 0, 1, true), (2, 0, 1, true), (3, 0, 1, true)];
    assert_eq!(lessons(&db, &config), all);
    for (accounts, taught) in [(vec![2], &all[1..2]), (vec![1, 2], &all[..])] {
        config.revision = ConfigRevision::from_bytes(format!("{accounts:?}").as_bytes());
        config.consented_accounts = accounts;
        grant(&db, &config.consented_accounts);
        write(&mut db, |tx| reconcile(tx, &config));
        teach_choices(&mut db, &config);
        assert_eq!(lessons(&db, &config), taught);
        let noted: Vec<_> = notes(&db).into_iter().map(|(id, _)| id).collect();
        assert_eq!(noted, Vec::from_iter(taught.iter().map(|lesson| lesson.0)));
    }
}

/// The person filed four similar conversations into the split. Conversations 20 and 21 follow.
pub(super) fn habit() -> (Connection, SplitSnapshot) {
    let (mut db, mut config) = readable();
    ask_for_incidents(&mut db, &mut config);
    for id in 10..14 {
        similar_mail(&mut db, id);
        choose(&mut db, &config, id, Include);
    }
    teach_choices(&mut db, &config);
    for id in [20, 21] {
        similar_mail(&mut db, id);
    }
    assert_eq!(inside(&db, &config, &[20, 21]), [20, 21]);
    (db, config)
}

pub(super) fn similar_mail(db: &mut Connection, id: i64) {
    arrive(db, 1, id, &format!("Pager alert {id}"), ALERT);
}

#[test]
fn one_exception_leaves_the_group_in_place() {
    let (mut db, config) = habit();
    similar_mail(&mut db, 30);
    choose(&mut db, &config, 30, Exclude);
    let stay = |db: &Connection| assert_eq!(inside(db, &config, &[20, 21]), [20, 21]);
    teach_choices_and(&mut db, &config, stay);
    review(&mut db);
    stay(&db);
    assert!(notes(&db).contains(&(30, Some("set_aside".into()))));
    assert!(!lessons(&db, &config).iter().any(|lesson| lesson.0 == 30));
    similar_mail(&mut db, 22);
    assert_eq!(verdict(&db, &config, 22), Some(Included));
}

/// With three exceptions the lessons disagree, so Jev decides. The fourth turns the habit.
#[test]
fn the_fourth_exception_turns_the_group() {
    let (mut db, config) = habit();
    for (id, next, expected) in [
        (30, 40, Some(Included)),
        (31, 41, Some(Included)),
        (32, 42, None),
        (33, 43, Some(Excluded)),
    ] {
        similar_mail(&mut db, id);
        choose(&mut db, &config, id, Exclude);
        teach_choices(&mut db, &config);
        similar_mail(&mut db, next);
        assert_eq!(verdict(&db, &config, next), expected, "{id}");
    }
    review(&mut db);
    assert!(inside(&db, &config, &[20, 21]).is_empty());
}

/// A comparison of words cannot check an amount, so Jev decides such mail alone.
#[test]
fn a_question_with_an_amount_teaches_nothing() {
    let (mut db, mut config) = readable();
    ask(&mut db, &mut config, "Is this an incident above $500?");
    choose(&mut db, &config, 1, Include);
    assert_eq!(teach_choices(&mut db, &config), 0);
    assert_eq!(lessons(&db, &config), []);
    assert_eq!(notes(&db), []);
}

/// An earlier Rail kept saved examples without notes. Their first note brings the names of the
/// question into the comparison, so the Inbox needs one more look.
#[test]
fn an_upgrade_with_saved_examples_only_reviews_the_inbox() {
    let waiting = |db: &Connection| -> i64 {
        db.query_row("SELECT count(*) FROM split_personal_reviews", [], |r| {
            r.get(0)
        })
        .unwrap()
    };
    for (question, answer_to_a_suggestion) in [
        ("Is this an incident from sender@example.test?", false),
        ("Is this an incident/outage?", false),
        ("Is this an incident?", true),
    ] {
        let (mut db, mut config) = readable();
        ask(&mut db, &mut config, question);
        save(&mut db, &config, 1, Include, true, false);
        if answer_to_a_suggestion {
            db.execute(
                "UPDATE split_personal_examples SET shown=1,fact='active_incident'",
                [],
            )
            .unwrap();
        }
        review(&mut db);
        assert_eq!(waiting(&db), 0);
        assert_ne!(teach_choices(&mut db, &config), 0);
        assert_eq!(waiting(&db), 1, "{question}");
        review(&mut db);
        assert_eq!(teach_choices(&mut db, &config), 0);
        // A plain choice about this conversation says nothing new about similar mail.
        choose(&mut db, &config, 1, Include);
        assert_eq!(teach_choices(&mut db, &config), 0);
        assert_eq!(waiting(&db), 0, "{question}");
    }
}

#[test]
fn a_note_of_older_rules_for_names_asks_for_another_look() {
    let other_number = "question_hash || ':older'";
    let no_number = "(SELECT question_hash FROM split_definitions WHERE id=split_id)";
    for (is_saved, older) in [
        (false, other_number),
        (true, other_number),
        (false, no_number),
    ] {
        let (mut db, config) = readable();
        if is_saved {
            save(&mut db, &config, 1, Include, true, false);
        } else {
            choose(&mut db, &config, 1, Include);
        }
        teach_choices(&mut db, &config);
        review(&mut db);
        assert_eq!(reviews(&db), 0);
        let change = format!("UPDATE split_choice_notes SET question_hash={older}");
        assert_eq!(db.execute(&change, []).unwrap(), 1);
        teach_choices(&mut db, &config);
        assert_eq!(reviews(&db), 1, "is_saved: {is_saved}, {older}");
    }
}

#[test]
fn a_mail_that_cannot_be_read_stops_no_other_choice() {
    let (mut db, config) = readable();
    choose(&mut db, &config, 1, Include);
    choose(&mut db, &config, 3, Include);
    db.execute(
        "UPDATE messages SET subject=CAST(x'ff' AS TEXT) WHERE thread_id=3",
        [],
    )
    .unwrap();
    teach_choices(&mut db, &config);
    assert_eq!(notes(&db), [(1, None), (3, Some("unreadable".into()))]);
    assert_eq!(lessons(&db, &config), [(1, 0, 1, true)]);
}
