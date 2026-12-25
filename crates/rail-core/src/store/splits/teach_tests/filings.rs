//! A lesson that goes away hands the mail that it filed to another lesson of its split.

use super::super::{bulk, reward_learning};
use super::*;
use crate::ops::splits::SplitTeachBulkUndoRequest;
use crate::splits::RuleDecision::{Exclude, Include};
use crate::store::splits::personal_review;
use rusqlite::OptionalExtension;

/// The answers come later than the mail of the fixture, which arrived at 1,700,000,000.
pub(super) const NOW: i64 = 1_700_000_100;

pub(super) fn save(
    db: &mut Connection,
    config: &SplitSnapshot,
    id: i64,
    answer: RuleDecision,
    learn: bool,
    forget: bool,
) -> SplitTeachUndoRequest {
    save_at(db, config, id, answer, learn, forget, NOW + 20)
}

pub(super) fn ask_for_incidents(db: &mut Connection, config: &mut SplitSnapshot) {
    config.definitions[0].question = "Is this an active operational incident?".into();
    config.revision = ConfigRevision::from_bytes(b"filings");
    write(db, |tx| reconcile(tx, config));
}

/// Conversations 1 and 3 teach the split. Conversations 4 and 5 follow the newer lesson, so the
/// older one has filed no mail itself.
fn teach_a_group(db: &mut Connection, config: &mut SplitSnapshot) -> SplitTeachUndoRequest {
    ask_for_incidents(db, config);
    contents(db, 1, "Pager alert 0101", ALERT);
    arrive(db, 1, 3, "Pager alert 0102", ALERT);
    save(db, config, 1, Include, true, false);
    let undo = save(db, config, 3, Include, true, false);
    for id in [4, 5] {
        arrive(db, 1, id, &format!("Pager alert 010{id}"), ALERT);
    }
    assert_eq!(followers(db, config), [4, 5]);
    undo
}

pub(super) fn taught_group() -> (Connection, SplitSnapshot, SplitTeachUndoRequest) {
    let (mut db, mut config) = fixture();
    let undo = teach_a_group(&mut db, &mut config);
    (db, config, undo)
}

fn followers(db: &Connection, config: &SplitSnapshot) -> Vec<i64> {
    let inside = listed(db, 1, Some(config.definitions[0].id));
    let inbox = listed(db, 1, None);
    let mut follow = vec![4, 5];
    follow.retain(|id| inside.contains(id) && !inbox.contains(id));
    follow
}

/// Conversation 6 is a bill. It teaches what does not belong to the split.
fn teach_a_bill(db: &mut Connection, config: &SplitSnapshot) {
    let bill = "Your electricity bill for March is ready. Pay it before Friday.";
    arrive(db, 1, 6, "Bill for March", bill);
    save(db, config, 6, Exclude, true, false);
    review(db);
    assert_eq!(followers(db, config), [4, 5]);
}

fn forget(db: &mut Connection, config: &SplitSnapshot, id: i64) {
    save(db, config, id, Include, false, true);
}

pub(super) fn review(db: &mut Connection) {
    let generation = runtime(db).unwrap().generation;
    while let Some(page) = personal_review::next_page(db, generation).unwrap() {
        write(db, |tx| personal_review::apply_page(tx, &page));
    }
}

/// Teaches several conversations as the window does it: each row with the suggestion that it shows.
pub(super) fn teach_together(
    db: &mut Connection,
    config: &SplitSnapshot,
    ids: &[i64],
) -> SplitTeachBulkUndoRequest {
    let read = bulk::preview(db, config, ids);
    let mut group = bulk::request(&read);
    for (item, row) in group.items.iter_mut().zip(&read.rows) {
        item.proposal.clone_from(&row.proposal);
    }
    let proof = prepare_bulk_feedback(db, &group).unwrap();
    let result = write(db, |tx| {
        rules::teach_bulk_apply(tx, &group, &proof, NOW + 25)
    });
    bulk::reverse_request(&read, &result)
}

pub(super) fn restore_together(db: &mut Connection, undo: &SplitTeachBulkUndoRequest) {
    restore_together_at(db, undo, NOW + 26);
}

pub(super) fn restore_together_at(db: &mut Connection, undo: &SplitTeachBulkUndoRequest, now: i64) {
    let proof = prepare_bulk_undo(db, undo).unwrap();
    write(db, |tx| rules::teach_bulk_undo(tx, undo, &proof, now));
}

/// The group never leaves its split: not before the review of the Inbox, and not after it.
pub(super) fn assert_in_place(db: &mut Connection, config: &SplitSnapshot, after: &str) {
    assert_eq!(followers(db, config), [4, 5], "after {after}");
    review(db);
    assert_eq!(followers(db, config), [4, 5], "{after}, after the review");
}

/// Lesson 1 takes the mail of lesson 3, although a newer lesson stands beside it.
fn assert_lesson_1_takes_over(db: &mut Connection, config: &SplitSnapshot, beside: &str) {
    forget(db, config, 3);
    assert_in_place(db, config, beside);
    forget(db, config, 1);
    assert_eq!(followers(db, config), [0; 0], "only {beside}");
}

fn has_no_lesson(db: &Connection, config: &SplitSnapshot, id: i64) -> bool {
    let read = teach_read(db, &read_request(db, config, id)).unwrap();
    read.lessons.is_empty()
}

/// Newer lessons with the words and the decision of one conversation, until there are 128.
pub(super) fn fill_the_split(db: &mut Connection, like: i64) {
    let count = |db: &Connection| -> i64 {
        db.query_row("SELECT count(*) FROM split_personal_examples", [], |r| {
            r.get(0)
        })
        .unwrap()
    };
    let missing: Vec<_> = (count(db)..128).map(|n| 100 + n).collect();
    for id in &missing {
        seed(db, 1, *id);
    }
    write(db, |tx| mark_dirty(tx, &missing, DirtyReason::Semantic));
    for id in missing {
        db.execute(
            "INSERT INTO split_personal_examples(thread_id,account_id,split_id,decision,features,ordinal)
            SELECT ?1,e.account_id,e.split_id,e.decision,e.features,c.revision+1
            FROM split_personal_examples e,split_personal_clock c WHERE e.thread_id=?2",
            [id, like],
        )
        .unwrap();
    }
    assert_eq!(count(db), 128);
}

#[test]
fn a_removed_lesson_leaves_its_group_in_place() {
    let (mut db, config, undo) = taught_group();
    write(&mut db, |tx| rules::teach_undo(tx, &undo, NOW + 24));
    assert_in_place(&mut db, &config, "the Undo of the newest lesson");

    let (mut db, config, _) = taught_group();
    forget(&mut db, &config, 3);
    assert_in_place(&mut db, &config, "Forget of the newest lesson");

    let (mut db, config, _) = taught_group();
    forget(&mut db, &config, 1);
    let new_words = format!("{ALERT} The database is the cause.");
    contents(&db, 3, "Pager alert 0102", &new_words);
    write(&mut db, |tx| mark_dirty(tx, &[3], DirtyReason::Semantic));
    save(&mut db, &config, 3, Include, true, false);
    assert_in_place(&mut db, &config, "new words in the only lesson");
}

#[test]
fn a_new_lesson_in_a_full_split_leaves_the_filed_mail_in_place() {
    let (mut db, config, _) = taught_group();
    forget(&mut db, &config, 1);
    fill_the_split(&mut db, 3);
    arrive(&mut db, 1, 90, "Pager alert 0190", ALERT);
    save(&mut db, &config, 90, Include, true, false);
    assert!(has_no_lesson(&db, &config, 3), "the oldest lesson left");
    assert_in_place(&mut db, &config, "a new lesson in a full split");
}

#[test]
fn an_undo_gives_the_mail_back_to_the_lesson_that_had_to_leave() {
    let (mut db, config, _) = taught_group();
    forget(&mut db, &config, 1);
    teach_a_bill(&mut db, &config);
    fill_the_split(&mut db, 6);
    review(&mut db);
    assert_eq!(followers(&db, &config), [4, 5]);
    arrive(&mut db, 1, 90, "Pager alert 0190", ALERT);
    let undo = save(&mut db, &config, 90, Include, true, false);
    assert!(has_no_lesson(&db, &config, 3), "the oldest lesson left");
    assert_in_place(&mut db, &config, "a new lesson in a full split");
    write(&mut db, |tx| rules::teach_undo(tx, &undo, NOW + 26));
    assert!(!has_no_lesson(&db, &config, 3), "it is back");
    assert_in_place(&mut db, &config, "the Undo of the new lesson");
}

#[test]
fn a_group_action_and_its_undo_leave_the_filed_mail_in_place() {
    let (mut db, config, _) = taught_group();
    forget(&mut db, &config, 1);
    arrive(&mut db, 1, 6, "Pager alert 0106", ALERT);
    let undo = teach_together(&mut db, &config, &[3, 6]);
    assert_in_place(&mut db, &config, "a group action");
    restore_together(&mut db, &undo);
    assert_in_place(&mut db, &config, "the Undo of a group action");
}

#[test]
fn a_group_action_in_a_full_split_leaves_the_filed_mail_in_place() {
    let (mut db, config, _) = taught_group();
    forget(&mut db, &config, 1);
    fill_the_split(&mut db, 3);
    for id in [90, 91] {
        arrive(&mut db, 1, id, &format!("Pager alert 01{id}"), ALERT);
    }
    teach_together(&mut db, &config, &[90, 91]);
    assert!(has_no_lesson(&db, &config, 3), "the oldest lesson left");
    assert_in_place(&mut db, &config, "a group action in a full split");
}

#[test]
fn the_undo_of_a_group_action_refuses_when_one_of_its_lessons_is_another_one() {
    for change in [
        "DELETE FROM split_personal_examples WHERE thread_id=6",
        "UPDATE split_personal_examples SET thread_id=4 WHERE thread_id=6",
        "UPDATE split_personal_examples SET split_id=(
            SELECT id FROM split_definitions WHERE id<>split_id) WHERE thread_id=6",
    ] {
        let (mut db, config, _) = taught_group();
        arrive(&mut db, 1, 6, "Pager alert 0106", ALERT);
        let undo = teach_together(&mut db, &config, &[3, 6]);
        let proof = prepare_bulk_undo(&db, &undo).unwrap();
        assert_eq!(db.execute(change, []).unwrap(), 1);
        let tx = db.transaction().unwrap();
        let refused = rules::teach_bulk_undo(&tx, &undo, &proof, NOW + 26).unwrap_err();
        assert_eq!(refused, SplitStoreError::UndoConflict, "{change}");
    }
}

#[test]
fn the_last_lesson_takes_its_filings_with_it() {
    let (mut db, config, _) = taught_group();
    forget(&mut db, &config, 1);
    forget(&mut db, &config, 3);
    assert_eq!(followers(&db, &config), [0; 0]);
    review(&mut db);
    assert_eq!(followers(&db, &config), [0; 0]);
}

#[test]
fn only_a_lesson_of_the_same_account_split_and_decision_takes_the_filed_mail() {
    let (mut db, config, _) = taught_group();
    teach_a_bill(&mut db, &config);
    assert_lesson_1_takes_over(&mut db, &config, "a lesson of the other decision");

    let (mut db, config, _) = taught_group();
    arrive(&mut db, 1, 6, "Pager alert 0106", ALERT);
    let mut other = config.clone();
    other.definitions.swap(0, 1);
    save(&mut db, &other, 6, Include, true, false);
    assert_lesson_1_takes_over(&mut db, &config, "a lesson of another split");

    let (mut db, config, _) = taught_group();
    contents(&db, 2, "Pager alert 0107", ALERT);
    write(&mut db, |tx| mark_dirty(tx, &[2], DirtyReason::Semantic));
    save(&mut db, &config, 2, Include, true, false);
    assert_lesson_1_takes_over(&mut db, &config, "a lesson of another account");
}

#[test]
fn the_lesson_that_the_review_would_choose_takes_the_filed_mail() {
    let (mut db, config, _) = taught_group();
    let filed_by = |db: &Connection| {
        [4, 5].map(|id| {
            db.query_row(
                "SELECT personal_revision FROM split_memberships WHERE thread_id=?1 AND split_id=?2",
                params![id, config.definitions[0].id.to_string()],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        })
    };
    arrive(&mut db, 1, 6, "Pager alert 0106", ALERT);
    save(&mut db, &config, 6, Include, true, false);
    forget(&mut db, &config, 3);
    let at_once = filed_by(&db);
    assert_in_place(&mut db, &config, "a removed lesson with two others");
    assert_eq!(filed_by(&db), at_once);
}

#[test]
fn mail_that_a_lesson_keeps_out_stays_out_when_another_lesson_takes_it() {
    let (mut db, mut config) = fixture();
    ask_for_incidents(&mut db, &mut config);
    let split = config.definitions[0].id;
    contents(&db, 1, "Pager alert 0101", ALERT);
    save(&mut db, &config, 1, Exclude, true, false);
    arrive(&mut db, 1, 3, "Pager alert 0102", ALERT);
    save(&mut db, &config, 3, Exclude, true, false);
    arrive(&mut db, 1, 4, "Pager alert 0104", ALERT);
    seed_model_prediction(&mut db, 4, split);
    let kept_out = |db: &Connection| !listed(db, 1, Some(split)).contains(&4);
    assert!(kept_out(&db), "a lesson is stronger than the answer of Jev");
    save(&mut db, &config, 3, Exclude, false, true);
    assert!(kept_out(&db), "the older lesson has it now");
    review(&mut db);
    assert!(kept_out(&db), "after the review");
    save(&mut db, &config, 1, Exclude, false, true);
    assert!(!kept_out(&db), "without a lesson the answer of Jev decides");
}

#[test]
fn a_lesson_of_the_trained_model_takes_no_mail_of_a_plain_lesson() {
    let (mut db, config, _) = taught_group();
    db.execute(
        "UPDATE split_personal_examples SET shown=1 WHERE thread_id=1",
        [],
    )
    .unwrap();
    forget(&mut db, &config, 3);
    assert_eq!(followers(&db, &config), [0; 0]);
}

#[test]
fn a_plain_lesson_takes_no_mail_of_the_trained_model() {
    let (mut db, config, _) = reward_learning::voted_with_a_lesson();
    // Whether the trained model voted, and whether its witness is a lesson with a suggestion.
    let filed = |db: &Connection| {
        db.query_row(
            "SELECT m.reward_version IS NOT NULL,e.shown IS NOT NULL FROM split_memberships m
            JOIN split_personal_examples e ON e.ordinal=abs(m.personal_revision)
            WHERE m.thread_id=3",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .unwrap()
    };
    assert_eq!(filed(&db), Some((true, true)));
    forget(&mut db, &config, 1);
    assert_eq!(filed(&db), None, "the vote is gone with its lesson");
    review(&mut db);
    assert_eq!(
        filed(&db),
        Some((false, false)),
        "the plain lesson files it"
    );
}

#[test]
fn a_lesson_that_took_mail_over_hands_it_on() {
    let (mut db, mut config) = fixture();
    ask_for_incidents(&mut db, &mut config);
    arrive(&mut db, 1, 6, "Pager alert 0100", ALERT);
    save(&mut db, &config, 6, Include, true, false);
    let _ = teach_a_group(&mut db, &mut config);
    forget(&mut db, &config, 3);
    assert_eq!(followers(&db, &config), [4, 5], "lesson 1 has the mail");
    forget(&mut db, &config, 1);
    assert_in_place(&mut db, &config, "two lessons that leave");
}

#[test]
fn a_handed_over_filing_is_counted_again_when_its_new_lesson_leaves() {
    let (dir, mut db, mut config) = persisted_fixture();
    teach_a_group(&mut db, &mut config);
    drop(db);
    let mut store = Store::open(&dir.path().join("db")).unwrap();
    let split = config.definitions[0].id;
    let sidebar = |store: &mut Store| {
        while store.count_projection_step().unwrap() {}
        let counts = view::counts(&store.conn, &[1]).unwrap();
        let shown = i64::try_from(counts.splits[&split].unwrap()).unwrap();
        let listed = listed(&store.conn, 1, Some(split));
        assert_eq!(shown, i64::try_from(listed.len()).unwrap(), "{listed:?}");
        shown
    };
    assert_eq!(sidebar(&mut store), 4);
    forget(&mut store.conn, &config, 3);
    assert_eq!(sidebar(&mut store), 4, "the older lesson has the mail now");
    forget(&mut store.conn, &config, 1);
    assert_eq!(sidebar(&mut store), 2, "only the filed conversations");
}
