use super::*;
use crate::ops::splits::{SplitTeachApplyRequest, SplitTeachReadRequest, SplitTeachUndoRequest};
use crate::splits::{ConfigRevision, ResolutionKind, ResolutionSource, RuleDecision};
use crate::store::splits::test_support::{fixture, seed, write};
use crate::store::splits::{DirtyReason, mark_dirty, reconcile, rules, teach_read};

#[test]
fn existing_inbox_is_revisited_after_teaching_and_stale_pages_cannot_revive_undo() {
    let (mut db, mut snapshot) = fixture();
    snapshot.definitions.truncate(1);
    snapshot.definitions[0].question = "Is this an active operational incident?".into();
    snapshot.revision = ConfigRevision::from_bytes(b"existing inbox");
    let split = snapshot.definitions[0].id;
    write(&mut db, |tx| reconcile(tx, &snapshot));
    for id in [3, 4, 5] {
        seed(&db, 1, id);
    }
    db.execute("UPDATE messages SET subject='Alert INC-' || id, body_text='Production checkout is unavailable. Customers cannot place orders. Page the on-call engineer.'", []).unwrap();
    db.execute("UPDATE messages SET subject='Community newsletter', body_text='Read our latest articles and attend our webinar.' WHERE id=4", []).unwrap();
    db.execute("DELETE FROM message_folders WHERE message_id=5", [])
        .unwrap();
    write(&mut db, |tx| {
        mark_dirty(tx, &[1, 3, 4, 5], DirtyReason::Semantic)
    });
    let generation = runtime(&db).unwrap().generation;
    assert!(next_page(&db, generation).unwrap().is_none());

    let read = SplitTeachReadRequest {
        thread: thread_ref(&db, 1).unwrap().unwrap(),
        expected_revision: snapshot.revision.clone(),
    };
    let selected = teach_read(&db, &read).unwrap();
    let request = SplitTeachApplyRequest {
        thread: read.thread,
        split_id: split,
        decision: RuleDecision::Include,
        learn_similar: true,
        forget_example: false,
        expected_revision: snapshot.revision,
        expected_rules_revision: selected.rules.rules_revision,
        expected_epoch: selected.epoch,
    };
    let result = write(&mut db, |tx| rules::teach_apply(tx, &request, 1));
    let old_page = next_page(&db, generation).unwrap().unwrap();
    assert!(
        old_page
            .inputs
            .iter()
            .any(|(input, _)| input.thread.thread_id == 3)
    );
    assert!(
        !old_page
            .inputs
            .iter()
            .any(|(input, _)| [2, 5].contains(&input.thread.thread_id))
    );
    let jobs = |db: &Connection| {
        db.prepare(
            "SELECT thread_id,state,attempts,request_reserved FROM split_jobs ORDER BY thread_id",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
    };
    let before = jobs(&db);
    while let Some(page) = next_page(&db, generation).unwrap() {
        write(&mut db, |tx| apply_page(tx, &page));
    }
    let future = view::resolve_thread(&db, 3, &[]).unwrap()[&split].clone();
    assert_eq!(
        (future.kind, future.source),
        (ResolutionKind::Included, ResolutionSource::Personal)
    );
    assert_ne!(
        view::resolve_thread(&db, 4, &[]).unwrap()[&split].source,
        ResolutionSource::Personal
    );
    assert_eq!(before, jobs(&db), "review does not change Jev work");

    let undo = SplitTeachUndoRequest {
        thread: request.thread,
        split_id: split,
        undo_token: result.undo_token,
        expected_revision: request.expected_revision,
        expected_rules_revision: result.rules_revision,
        expected_epoch: request.expected_epoch,
    };
    write(&mut db, |tx| rules::teach_undo(tx, &undo, 2));
    write(&mut db, |tx| apply_page(tx, &old_page));
    assert_ne!(
        view::resolve_thread(&db, 3, &[]).unwrap()[&split].source,
        ResolutionSource::Personal
    );
    assert!(next_page(&db, generation).unwrap().is_none());
}
