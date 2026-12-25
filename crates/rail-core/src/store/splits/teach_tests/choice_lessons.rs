//! What the explicit actions do with a lesson that the background job wrote for a choice.

use super::super::reward_learning;
use super::filings::{
    assert_in_place, fill_the_split, restore_together, review, taught_group, teach_together,
};
use super::*;
use crate::ops::splits::{SplitRulesResetRequest, SplitTeachFeedback};
use crate::splits::RuleDecision::{Exclude, Include};
use rusqlite::OptionalExtension;

/// What the background job writes for a standing choice: a lesson and a note, both with the words
/// of the mail.
fn learn_from_choice(db: &Connection, config: &SplitSnapshot, id: i64, decision: i64) {
    let thread = thread_ref(db, id).unwrap().unwrap();
    let mail = crate::store::splits::personal::bounded_input(db, &thread)
        .unwrap()
        .unwrap();
    let words = crate::splits::personalization::extract(&mail.canonical)
        .unwrap()
        .encode();
    let split = config.definitions[0].id.to_string();
    db.execute(
        "INSERT OR REPLACE INTO split_choice_notes
            (thread_id,split_id,rule_revision,input_revision,question_hash,names,features)
         VALUES(?1,?2,1,1,'',5,?3)",
        params![id, split, words],
    )
    .unwrap();
    db.execute(
        "INSERT INTO split_personal_examples
            (thread_id,split_id,account_id,decision,features,ordinal,fact)
         SELECT ?1,?2,?3,?4,?5,revision+1,'choice' FROM split_personal_clock WHERE id=1",
        params![id, split, thread.account_id, decision, words],
    )
    .unwrap();
}

/// Conversation, decision and source of each lesson, the oldest first.
fn lessons(db: &Connection) -> Vec<(i64, i64, Option<String>)> {
    db.prepare("SELECT thread_id,decision,fact FROM split_personal_examples ORDER BY ordinal")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// The revision of the choice, the reason, and whether the note holds something about the mail.
type Note = Option<(i64, Option<String>, bool)>;

fn note(db: &Connection, id: i64) -> Note {
    db.query_row(
        "SELECT rule_revision,reason,features IS NOT NULL OR names<>0
         FROM split_choice_notes WHERE thread_id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
    .unwrap()
}

fn forget_mark(revision: i64) -> Note {
    Some((revision, Some("forgotten".into()), false))
}

fn number(db: &Connection, sql: &str) -> i64 {
    db.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// The lesson of a choice comes back from its choice, so no Undo keeps a copy of it.
fn assert_no_copy(db: &Connection) {
    let single = number(db, "SELECT count(*) FROM split_personal_undo");
    let group = number(
        db,
        "SELECT count(*) FROM split_bulk_teach_undo
         WHERE json_array_length(before_json,'$.examples.removed')>0",
    );
    assert_eq!((single, group), (0, 0));
}

fn undo(db: &mut Connection, request: &SplitTeachUndoRequest) {
    write(db, |tx| rules::teach_undo(tx, request, 24));
}

/// Conversation 1 has a choice. The job has not looked at it yet.
fn chosen() -> (Connection, SplitSnapshot) {
    let (mut db, config) = fixture();
    contents(&db, 1, "Pager alert 0101", ALERT);
    save(&mut db, &config, 1, Include, false, false);
    (db, config)
}

#[test]
fn teach_me_lists_only_saved_examples() {
    let (mut db, config) = chosen();
    let listed = |db: &Connection| {
        let read = teach_read(db, &read_request(db, &config, 1)).unwrap();
        read.lessons.into_values().collect::<Vec<_>>()
    };
    learn_from_choice(&db, &config, 1, 1);
    assert_eq!(listed(&db), []);
    save(&mut db, &config, 1, Include, true, false);
    assert_eq!(listed(&db), [Include]);
}

#[test]
fn teach_turns_the_lesson_of_a_choice_into_a_saved_example() {
    let (mut db, config) = chosen();
    learn_from_choice(&db, &config, 1, 1);
    let clock = "SELECT revision FROM split_personal_clock";
    let before = number(&db, clock);
    let taught = save(&mut db, &config, 1, Include, true, false);
    assert_eq!(lessons(&db), [(1, 1, None)]);
    assert_eq!(number(&db, clock), before, "no other mail is looked at");
    assert_eq!(note(&db, 1), None, "the job reads the mail for the example");
    assert_no_copy(&db);
    undo(&mut db, &taught);
    assert_eq!(lessons(&db), []);
}

/// Takes the choice about this conversation back. A saved example stays.
fn reset(db: &mut Connection, config: &SplitSnapshot, id: i64) {
    let reset = SplitRulesResetRequest {
        thread: thread_ref(db, id).unwrap().unwrap(),
        split_id: Some(config.definitions[0].id),
        scope: SplitScope::Conversation,
        expected_rules_revision: runtime(db).unwrap().rules_revision,
        expected_revision: config.revision.clone(),
    };
    write(db, |tx| reset_rules(tx, &reset, 21));
}

/// The place and the evidence of the only lesson.
fn evidence(db: &Connection) -> (i64, Option<String>) {
    db.query_row(
        "SELECT ordinal,fact FROM split_personal_examples",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}

fn accept_the_suggestion(db: &mut Connection, config: &SplitSnapshot, now: i64) {
    let mut answer = reward_learning::offer(db, config, 1);
    answer.feedback = SplitTeachFeedback::Accept;
    let proof = prepare_feedback(db, &answer).unwrap();
    write(db, |tx| rules::teach_feedback(tx, &answer, &proof, now));
}

#[test]
fn a_repeated_answer_to_a_suggestion_keeps_its_evidence() {
    let (mut db, mut config) = fixture();
    reward_learning::setup(&mut db, &mut config);
    seed_model_prediction(&mut db, 1, config.definitions[0].id);
    accept_the_suggestion(&mut db, &config, 7);
    let first = evidence(&db);
    assert!(first.1.is_some());
    // Rail shows the same suggestion again only after a reset and the training.
    reset(&mut db, &config, 1);
    reward_learning::train(&mut db);
    accept_the_suggestion(&mut db, &config, 8);
    assert_eq!(evidence(&db), first);
}

#[test]
fn an_undo_brings_no_lesson_of_a_choice_back() {
    for (learn, left) in [(true, vec![(1, -1, None)]), (false, vec![])] {
        let (mut db, config) = chosen();
        learn_from_choice(&db, &config, 1, 1);
        let change = save(&mut db, &config, 1, Exclude, learn, !learn);
        assert_eq!(lessons(&db), left);
        assert_no_copy(&db);
        undo(&mut db, &change);
        assert_eq!(lessons(&db), []);
    }
}

#[test]
fn forget_marks_the_choice_and_its_undo_ends_the_mark() {
    let revision = "SELECT revision FROM split_rules WHERE thread_id=1";
    for has_lesson in [false, true] {
        let (mut db, config) = chosen();
        if has_lesson {
            learn_from_choice(&db, &config, 1, 1);
        }
        let forgotten = save(&mut db, &config, 1, Include, false, true);
        assert_eq!(lessons(&db), []);
        assert_eq!(note(&db, 1), forget_mark(number(&db, revision)));
        undo(&mut db, &forgotten);
        assert_eq!(note(&db, 1), None);
    }
    let (mut db, config) = chosen();
    save(&mut db, &config, 1, Include, true, false);
    let forgotten = save(&mut db, &config, 1, Include, false, true);
    assert_eq!(lessons(&db), []);
    assert_eq!(note(&db, 1), forget_mark(number(&db, revision)));
    undo(&mut db, &forgotten);
    assert_eq!(lessons(&db), [(1, 1, None)], "a saved example comes back");
    assert_eq!(note(&db, 1), None);
}

#[test]
fn a_forget_and_its_undo_touch_only_their_own_note() {
    let marks = "SELECT count(*) FROM split_choice_notes n JOIN split_rules r
                    ON r.thread_id=n.thread_id AND r.split_id=n.split_id
                 WHERE n.reason='forgotten' AND n.rule_revision=r.revision";
    let (mut db, mut config) = chosen();
    arrive(&mut db, 1, 3, "Pager alert 0103", ALERT);
    save(&mut db, &config, 3, Include, false, false);
    save(&mut db, &config, 3, Include, false, true);
    config.definitions.swap(0, 1);
    save(&mut db, &config, 1, Include, false, false);
    save(&mut db, &config, 1, Include, false, true);
    config.definitions.swap(0, 1);
    let forgotten = save(&mut db, &config, 1, Include, false, true);
    assert_eq!(number(&db, marks), 3);
    undo(&mut db, &forgotten);
    assert_eq!(number(&db, marks), 2);
}

#[test]
fn forget_marks_a_saved_example_without_a_choice() {
    let (mut db, config) = chosen();
    save(&mut db, &config, 1, Include, true, false);
    reset(&mut db, &config, 1);
    save(&mut db, &config, 1, Include, false, true);
    assert_eq!(note(&db, 1), forget_mark(0));
}

fn numbers_of_choices(db: &Connection) -> Vec<i64> {
    db.prepare("SELECT ordinal FROM split_personal_examples WHERE fact='choice' ORDER BY ordinal")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn a_saved_example_takes_the_place_of_the_oldest_lesson_from_a_choice() {
    for together in [false, true] {
        let (mut db, mut config) = capacity_fixture();
        for id in [2, 10_005] {
            contents(&db, id, "Pager alert 0102", ALERT);
        }
        arrive(&mut db, 2, 20, "Pager alert 0120", ALERT);
        arrive(&mut db, 5, 10_015, "Pager alert 0115", ALERT);
        // Account 1 holds the lessons 1 to 512, account 2 the lessons 513 to 1024. Each of the
        // first four splits holds 128 of them.
        db.execute(
            "UPDATE split_personal_examples SET fact='choice'
             WHERE ordinal IN (50,60,600,601,700,701)",
            [],
        )
        .unwrap();
        let full_split = ([2, 20], 1, vec![50, 60, 600, 601]);
        let full_account = ([2, 20], 4, vec![50, 60]);
        let full_store = ([10_005, 10_015], 4, vec![]);
        for (ids, split, left) in [full_split, full_account, full_store] {
            config.definitions.swap(0, split);
            config.revision = ConfigRevision::from_bytes(format!("{ids:?} {split}").as_bytes());
            write(&mut db, |tx| reconcile(tx, &config));
            if together {
                teach_together(&mut db, &config, &ids);
            } else {
                for id in ids {
                    save(&mut db, &config, id, Include, true, false);
                }
            }
            config.definitions.swap(0, split);
            assert_eq!(numbers_of_choices(&db), left);
            assert_eq!(retained_counts(&db), (128, 512, 2048));
            assert_no_copy(&db);
        }
    }
}

#[test]
fn a_group_answer_replaces_the_lessons_of_choices() {
    let (mut db, config) = chosen();
    arrive(&mut db, 1, 3, "Pager alert 0103", ALERT);
    save(&mut db, &config, 3, Exclude, false, false);
    learn_from_choice(&db, &config, 1, 1);
    learn_from_choice(&db, &config, 3, -1);
    let taught = teach_together(&mut db, &config, &[1, 3]);
    assert_eq!(lessons(&db), [(1, 1, None), (3, 1, None)]);
    assert_no_copy(&db);
    restore_together(&mut db, &taught);
    assert_eq!(lessons(&db), []);
}

#[test]
fn an_undo_replaces_the_lesson_that_a_choice_wrote_meanwhile() {
    for together in [false, true] {
        let (mut db, mut config, _) = taught_group();
        fill_the_split(&mut db, 3);
        config.definitions.swap(0, 1);
        learn_from_choice(&db, &config, 1, 1);
        config.definitions.swap(0, 1);
        let examples = lessons(&db);
        for id in [90, 91] {
            arrive(&mut db, 1, id, &format!("Pager alert 01{id}"), ALERT);
        }
        // Examples 1 and 3 are the oldest ones. Their choices still stand.
        if together {
            let taught = teach_together(&mut db, &config, &[90, 91]);
            learn_from_choice(&db, &config, 1, 1);
            learn_from_choice(&db, &config, 3, 1);
            review(&mut db);
            restore_together(&mut db, &taught);
        } else {
            let taught = save(&mut db, &config, 90, Include, true, false);
            learn_from_choice(&db, &config, 1, 1);
            review(&mut db);
            undo(&mut db, &taught);
        }
        assert_eq!(lessons(&db), examples);
        assert_in_place(&mut db, &config, "an Undo that replaces a lesson");
    }
}

#[test]
fn a_withdrawn_consent_leaves_only_the_forget_marks() {
    let (mut db, mut config) = chosen();
    contents(&db, 2, "Pager alert 0102", ALERT);
    arrive(&mut db, 1, 3, "Pager alert 0103", ALERT);
    for id in [2, 3] {
        save(&mut db, &config, id, Include, false, false);
    }
    for id in [1, 2, 3] {
        learn_from_choice(&db, &config, id, 1);
    }
    save(&mut db, &config, 3, Include, false, true);
    let (other_account, mark) = (note(&db, 2), note(&db, 3));
    config.consented_accounts.retain(|account| *account != 1);
    grant(&db, &config.consented_accounts);
    config.revision = ConfigRevision::from_bytes(b"withdrawn");
    write(&mut db, |tx| reconcile(tx, &config));
    assert_eq!(note(&db, 1), None);
    assert_eq!(note(&db, 2), other_account);
    assert_eq!(note(&db, 3), mark);
}
