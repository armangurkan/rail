//! The background worker prepares a conversation for its next question at any time, also while the
//! user reads a Teach me review. The same text does not make the review invalid. Another text does.

use super::reward_learning::{offer, setup};
use super::*;
use crate::ops::splits::{
    SplitRouteResponse, SplitTeachBulkApplyRequest, SplitTeachBulkItem, SplitTeachBulkReadRequest,
    SplitTeachBulkUndoRequest,
};

fn taught_fixture() -> (Connection, SplitSnapshot) {
    let (mut db, mut config) = fixture();
    setup(&mut db, &mut config);
    (db, config)
}

/// What the worker does before it sends a question.
fn prepare_in_the_background(db: &mut Connection, id: i64) {
    let thread = thread_ref(db, id).unwrap().unwrap();
    let input = super::super::personal::bounded_input(db, &thread)
        .unwrap()
        .unwrap();
    let is_prepared = |db: &Connection| {
        let (mail, prepared, _) = common::current_input(db, id).unwrap().unwrap();
        mail == prepared
    };
    assert!(!is_prepared(db), "the worker has work");
    assert!(write(db, |tx| prepare(tx, &input)));
    assert!(is_prepared(db));
}

/// The worker knows an older text of these conversations, and has not seen their new mail yet.
fn receive_new_mail(db: &mut Connection, ids: &[i64]) {
    for id in ids {
        prepare_in_the_background(db, *id);
        db.execute(
            "UPDATE messages SET body_text=body_text||' The second region is down too.'
             WHERE thread_id=?1",
            [id],
        )
        .unwrap();
        mark_fetched_thread_bodies(db, *id);
    }
    write(db, |tx| mark_dirty(tx, ids, DirtyReason::Semantic));
}

fn hold_another_text(db: &Connection, id: i64) {
    let other = InputHash::from_bytes(b"another text");
    db.execute(
        "UPDATE split_thread_state SET input_hash=?1 WHERE thread_id=?2",
        rusqlite::params![other.as_str(), id],
    )
    .unwrap();
}

fn lessons(db: &Connection) -> Vec<(i64, Option<i64>)> {
    db.prepare("SELECT thread_id,shown FROM split_personal_examples ORDER BY thread_id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// The first conversation keeps its practice suggestion, and the others are plain choices.
fn group(db: &Connection, config: &SplitSnapshot, ids: &[i64]) -> SplitTeachBulkApplyRequest {
    let read = teach_bulk_read(
        db,
        &SplitTeachBulkReadRequest {
            threads: ids
                .iter()
                .map(|id| thread_ref(db, *id).unwrap().unwrap())
                .collect(),
            split_id: config.definitions[0].id,
            expected_revision: config.revision.clone(),
        },
    )
    .unwrap();
    let items = read.rows.into_iter().enumerate();
    SplitTeachBulkApplyRequest {
        split_id: read.split_id,
        decision: RuleDecision::Include,
        expected_revision: read.revision,
        expected_rules_revision: read.rules_revision,
        expected_epoch: read.epoch,
        items: items
            .map(|(index, row)| SplitTeachBulkItem {
                thread: row.thread,
                review_token: row.review_token,
                proposal: row.proposal.filter(|_| index == 0),
            })
            .collect(),
    }
}

fn undo_of(
    request: &SplitTeachBulkApplyRequest,
    filed: &SplitRouteResponse,
) -> SplitTeachBulkUndoRequest {
    SplitTeachBulkUndoRequest {
        threads: request.items.iter().map(|i| i.thread.clone()).collect(),
        split_id: request.split_id,
        undo_token: filed.undo_token,
        expected_revision: request.expected_revision.clone(),
        expected_rules_revision: filed.rules_revision,
        expected_epoch: request.expected_epoch,
    }
}

/// A lesson of the first conversation that a later group replaces, and the undo of that group.
fn replaced_lesson() -> (
    Connection,
    SplitTeachBulkUndoRequest,
    Vec<(i64, Option<i64>)>,
) {
    let (mut db, config) = taught_fixture();
    let read = offer(&db, &config, 1);
    let proof = prepare_feedback(&db, &read).unwrap();
    write(&mut db, |tx| rules::teach_feedback(tx, &read, &proof, 7));
    let before = lessons(&db);
    let request = group(&db, &config, &[1, 3]);
    let proof = prepare_bulk_feedback(&db, &request).unwrap();
    let filed = write(&mut db, |tx| {
        rules::teach_bulk_apply(tx, &request, &proof, 20)
    });
    assert_ne!(lessons(&db), before);
    (db, undo_of(&request, &filed), before)
}

#[test]
fn a_suggestion_can_be_answered_after_its_mail_was_prepared() {
    for has_older_text in [false, true] {
        for is_checked_first in [false, true] {
            let (mut db, config) = taught_fixture();
            if has_older_text {
                receive_new_mail(&mut db, &[1]);
            }
            let read = offer(&db, &config, 1);
            if !is_checked_first {
                prepare_in_the_background(&mut db, 1);
            }
            let proof = prepare_feedback(&db, &read).unwrap();
            if is_checked_first {
                prepare_in_the_background(&mut db, 1);
            }
            write(&mut db, |tx| rules::teach_feedback(tx, &read, &proof, 9));
            assert_eq!(lessons(&db).len(), 1);
        }
    }
}

#[test]
fn a_group_can_be_filed_and_undone_after_its_mail_was_prepared() {
    for has_older_text in [false, true] {
        let (mut db, config) = taught_fixture();
        if has_older_text {
            receive_new_mail(&mut db, &[1, 3]);
        }
        let request = group(&db, &config, &[1, 3]);
        prepare_in_the_background(&mut db, 1);
        let proof = prepare_bulk_feedback(&db, &request).unwrap();
        prepare_in_the_background(&mut db, 3);
        let filed = write(&mut db, |tx| {
            rules::teach_bulk_apply(tx, &request, &proof, 20)
        });
        assert_eq!(filed.selected_outcomes.len(), 2);
        assert_eq!(lessons(&db), [(1, Some(-1)), (3, None)]);

        let undo = undo_of(&request, &filed);
        let proof = prepare_bulk_undo(&db, &undo).unwrap();
        write(&mut db, |tx| rules::teach_bulk_undo(tx, &undo, &proof, 21));
        assert_eq!(lessons(&db), []);
    }
}

#[test]
fn a_group_is_refused_when_the_store_holds_another_text() {
    let (mut db, config) = taught_fixture();
    let request = group(&db, &config, &[1, 3]);
    let proof = prepare_bulk_feedback(&db, &request).unwrap();
    prepare_in_the_background(&mut db, 3);
    hold_another_text(&db, 3);
    assert!(matches!(
        prepare_bulk_feedback(&db, &request),
        Err(SplitStoreError::Conflict)
    ));
    let tx = db.transaction().unwrap();
    assert!(matches!(
        rules::teach_bulk_apply(&tx, &request, &proof, 20),
        Err(SplitStoreError::Conflict)
    ));
    tx.commit().unwrap();
    assert_eq!(lessons(&db), []);
}

#[test]
fn an_undo_restores_an_older_lesson_after_its_mail_was_prepared() {
    let (mut db, undo, before) = replaced_lesson();
    let proof = prepare_bulk_undo(&db, &undo).unwrap();
    prepare_in_the_background(&mut db, 1);
    write(&mut db, |tx| rules::teach_bulk_undo(tx, &undo, &proof, 21));
    assert_eq!(lessons(&db), before);
}

#[test]
fn an_undo_is_refused_when_the_store_holds_another_text() {
    let (mut db, undo, before) = replaced_lesson();
    let proof = prepare_bulk_undo(&db, &undo).unwrap();
    prepare_in_the_background(&mut db, 1);
    hold_another_text(&db, 1);
    let tx = db.transaction().unwrap();
    assert!(matches!(
        rules::teach_bulk_undo(&tx, &undo, &proof, 21),
        Err(SplitStoreError::UndoConflict)
    ));
    tx.commit().unwrap();
    assert_ne!(lessons(&db), before);
}
