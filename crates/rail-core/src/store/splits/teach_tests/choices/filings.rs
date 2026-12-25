//! Mail that another lesson filed stays where it is while the job works.

use super::*;
use crate::store::splits::personal_review;

const BILL: &str = "Your electricity bill for March is ready. Pay it before Friday.";

/// The choices about conversations 1 and 3 teach the first split. Conversations 4 and 5 follow
/// the newer lesson. Gives the Undo of the newer choice.
fn chosen_group() -> (Connection, SplitSnapshot, SplitTeachUndoRequest) {
    let (mut db, mut config) = readable();
    ask_for_incidents(&mut db, &mut config);
    choose(&mut db, &config, 1, Include);
    let undo = choose(&mut db, &config, 3, Include);
    teach_choices(&mut db, &config);
    for id in [4, 5] {
        arrive(&mut db, 1, id, &format!("Pager alert 010{id}"), ALERT);
    }
    assert_eq!(inside(&db, &config, &[4, 5]), [4, 5]);
    (db, config, undo)
}

/// Runs the review of the Inbox, with a look at the store after each page.
fn review_and(db: &mut Connection, look: impl Fn(&Connection)) -> usize {
    let generation = runtime(db).unwrap().generation;
    let mut pages = 0;
    while let Some(page) = personal_review::next_page(db, generation).unwrap() {
        write(db, |tx| personal_review::apply_page(tx, &page));
        look(db);
        pages += 1;
    }
    pages
}

#[test]
fn a_choice_about_other_mail_leaves_the_filings_in_place() {
    let (mut db, config, _) = chosen_group();
    review(&mut db);
    arrive(&mut db, 1, 6, "Bill for March", BILL);
    choose(&mut db, &config, 6, Exclude);
    let stay = |db: &Connection| assert_eq!(inside(db, &config, &[4, 5]), [4, 5]);
    assert!(teach_choices_and(&mut db, &config, stay) > 1);
    assert_eq!(lessons(&db, &config).last(), Some(&(6, 0, -1, true)));
    assert!(review_and(&mut db, stay) > 0);
}

/// The opposite direction: a lesson keeps mail out of the split.
#[test]
fn a_choice_about_other_mail_leaves_the_excluded_mail_out() {
    let (mut db, mut config) = readable();
    ask_for_incidents(&mut db, &mut config);
    choose(&mut db, &config, 1, Exclude);
    teach_choices(&mut db, &config);
    arrive(&mut db, 1, 4, "Pager alert 0104", ALERT);
    let out = |db: &Connection| {
        assert_eq!(verdict(db, &config, 4), Some(ResolutionKind::Excluded));
    };
    out(&db);
    arrive(&mut db, 1, 6, "Bill for March", BILL);
    choose(&mut db, &config, 6, Include);
    assert!(teach_choices_and(&mut db, &config, out) > 1);
    assert_eq!(lessons(&db, &config).last(), Some(&(6, 0, 1, true)));
}

/// The only lesson gets the words of a newer message. It is a new lesson, and the mail that the
/// old one filed belongs to it from now on.
#[test]
fn a_lesson_with_new_words_keeps_its_group() {
    let (mut db, mut config) = readable();
    ask_for_incidents(&mut db, &mut config);
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    arrive(&mut db, 1, 4, "Pager alert 0104", ALERT);
    let before = saved(&db);
    contents(&db, 1, "Pager alert 0101 again", ALERT);
    write(&mut db, |tx| mark_dirty(tx, &[1], DirtyReason::Semantic));
    choose(&mut db, &config, 1, Include);
    let stay = |db: &Connection| assert_eq!(inside(db, &config, &[4]), [4]);
    teach_choices_and(&mut db, &config, stay);
    assert_eq!(lessons(&db, &config), [(1, 0, 1, true)]);
    assert_ne!(saved(&db), before, "the lesson has the new words");
}

#[test]
fn mail_like_the_new_choice_moves_with_the_review() {
    let (mut db, mut config) = readable();
    ask_for_incidents(&mut db, &mut config);
    arrive(&mut db, 1, 4, "Pager alert 0104", ALERT);
    choose(&mut db, &config, 1, Include);
    teach_choices(&mut db, &config);
    assert!(inside(&db, &config, &[3, 4]).is_empty());
    review(&mut db);
    assert_eq!(inside(&db, &config, &[3, 4]), [3, 4]);

    // Now two lessons about the same kind of mail disagree, so neither of them decides.
    choose(&mut db, &config, 3, Exclude);
    teach_choices(&mut db, &config);
    assert_eq!(inside(&db, &config, &[4]), [4]);
    review(&mut db);
    assert!(inside(&db, &config, &[4]).is_empty());
}

#[test]
fn an_explicit_lesson_still_opens_the_opposite_filings_at_once() {
    let (mut db, config, _) = chosen_group();
    arrive(&mut db, 1, 6, "Bill for March", BILL);
    save(&mut db, &config, 6, Exclude, true, false);
    assert!(inside(&db, &config, &[4, 5]).is_empty());
    teach_choices(&mut db, &config);
    review(&mut db);
    assert_eq!(inside(&db, &config, &[4, 5]), [4, 5]);
}

#[test]
fn a_choice_that_ends_leaves_its_group_in_place() {
    for end in [
        "an Undo",
        "the opposite choice",
        "the same choice about new text",
    ] {
        let (mut db, config, undo) = chosen_group();
        match end {
            "an Undo" => undo_answer(&mut db, &undo),
            "the opposite choice" => {
                choose(&mut db, &config, 3, Exclude);
            }
            _ => {
                contents(&db, 3, "Bill for March", BILL);
                write(&mut db, |tx| mark_dirty(tx, &[3], DirtyReason::Semantic));
                choose(&mut db, &config, 3, Include);
            }
        }
        let pages = teach_choices_and(&mut db, &config, |db| {
            assert_eq!(inside(db, &config, &[4, 5]), [4, 5], "{end}");
        });
        assert!(pages > 0, "{end}");
        review(&mut db);
        let after: &[i64] = if end == "the opposite choice" {
            &[]
        } else {
            &[4, 5]
        };
        assert_eq!(inside(&db, &config, &[4, 5]), after, "{end}");
    }
}

#[test]
fn a_conversation_that_returns_follows_the_lessons_of_today() {
    let (mut db, config, _) = chosen_group();
    db.execute(
        "INSERT INTO folders(id,account_id,remote_id,name,kind)
            VALUES(90,1,'archive','Archive','archive')",
        [],
    )
    .unwrap();
    let place = |db: &mut Connection, folder: i64| {
        db.execute(
            "UPDATE message_folders SET folder_id=?1 WHERE message_id=4",
            [folder],
        )
        .unwrap();
        write(db, |tx| mark_dirty(tx, &[4], DirtyReason::Eligibility));
    };
    place(&mut db, 90);
    choose(&mut db, &config, 5, Exclude);
    teach_choices(&mut db, &config);
    review(&mut db);
    place(&mut db, 1);
    assert!(inside(&db, &config, &[4]).is_empty());
    assert!(listed(&db, 1, None).contains(&4));
}
