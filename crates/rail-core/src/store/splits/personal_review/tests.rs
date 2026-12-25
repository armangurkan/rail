use super::*;
use crate::ops::splits::{SplitTeachApplyRequest, SplitTeachReadRequest, SplitTeachUndoRequest};
use crate::splits::{
    ConfigRevision, ResolutionKind, ResolutionSource, RuleDecision, SplitSnapshot,
};
use crate::store::splits::test_support::{fixture, prepared, seed, write};
use crate::store::splits::{DirtyReason, mark_dirty, prepare, reconcile, rules, teach_read};

fn inbox_fixture() -> (Connection, SplitSnapshot) {
    let (mut db, mut snapshot) = fixture();
    snapshot.definitions.truncate(1);
    snapshot.definitions[0].question = "Is this an active operational incident?".into();
    snapshot.revision = ConfigRevision::from_bytes(b"existing inbox");
    write(&mut db, |tx| reconcile(tx, &snapshot));
    for id in [3, 4, 5] {
        seed(&db, 1, id);
    }
    db.execute("UPDATE messages SET subject='Alert INC-' || id, body_text='Production checkout is unavailable. Customers cannot place orders. Page the on-call engineer.'", []).unwrap();
    db.execute("UPDATE messages SET subject='Community newsletter', body_text='Read our latest articles and attend our webinar.' WHERE id=4", []).unwrap();
    crate::store::mark_split_fixture_bodies(&db).unwrap();
    db.execute("DELETE FROM message_folders WHERE message_id=5", [])
        .unwrap();
    write(&mut db, |tx| {
        mark_dirty(tx, &[1, 3, 4, 5], DirtyReason::Semantic)
    });
    (db, snapshot)
}

fn teach_first_thread(db: &mut Connection, snapshot: SplitSnapshot) -> SplitTeachUndoRequest {
    let read = SplitTeachReadRequest {
        thread: thread_ref(db, 1).unwrap().unwrap(),
        expected_revision: snapshot.revision.clone(),
    };
    let selected = teach_read(db, &read).unwrap();
    let request = SplitTeachApplyRequest {
        thread: read.thread,
        split_id: snapshot.definitions[0].id,
        decision: RuleDecision::Include,
        learn_similar: true,
        forget_example: false,
        expected_revision: snapshot.revision,
        expected_rules_revision: selected.rules.rules_revision,
        expected_epoch: selected.epoch,
    };
    let result = write(db, |tx| rules::teach_apply(tx, &request, 1));
    SplitTeachUndoRequest {
        thread: request.thread,
        split_id: request.split_id,
        undo_token: result.undo_token,
        expected_revision: request.expected_revision,
        expected_rules_revision: result.rules_revision,
        expected_epoch: request.expected_epoch,
    }
}

fn jobs(db: &Connection) -> Vec<(i64, String, i64, i64)> {
    db.prepare(
        "SELECT thread_id,state,attempts,request_reserved FROM split_jobs ORDER BY thread_id",
    )
    .unwrap()
    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
    .unwrap()
    .collect::<rusqlite::Result<Vec<_>>>()
    .unwrap()
}

#[test]
fn changed_disclosure_blocks_mail_reads_for_queued_review() {
    let (mut db, snapshot) = inbox_fixture();
    let generation = runtime(&db).unwrap().generation;
    teach_first_thread(&mut db, snapshot);
    assert!(next_page(&db, generation).unwrap().is_some());
    db.execute(
        "UPDATE split_accounts SET consent_version=consent_version+1 WHERE account_id=1",
        [],
    )
    .unwrap();
    assert!(next_page(&db, generation).unwrap().is_none());
}

#[test]
fn existing_inbox_is_revisited_after_teaching_and_stale_pages_cannot_revive_undo() {
    let (mut db, snapshot) = inbox_fixture();
    let split = snapshot.definitions[0].id;
    let generation = runtime(&db).unwrap().generation;
    assert!(next_page(&db, generation).unwrap().is_none());
    let undo = teach_first_thread(&mut db, snapshot);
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
    assert_eq!(before, jobs(&db), "review preserves queued evaluations");

    write(&mut db, |tx| rules::teach_undo(tx, &undo, 2));
    write(&mut db, |tx| apply_page(tx, &old_page));
    assert_ne!(
        view::resolve_thread(&db, 3, &[]).unwrap()[&split].source,
        ResolutionSource::Personal
    );
    assert!(next_page(&db, generation).unwrap().is_none());
}

#[test]
fn review_suspends_the_job_its_lesson_resolves() {
    let (mut db, snapshot) = inbox_fixture();
    assert_eq!(
        db.execute(
            "UPDATE split_jobs SET state='retry', next_attempt_at=CASE thread_id WHEN 3 THEN 10 ELSE 20 END WHERE thread_id IN (3,4)",
            [],
        )
        .unwrap(),
        2
    );
    let generation = runtime(&db).unwrap().generation;
    teach_first_thread(&mut db, snapshot);
    while let Some(page) = next_page(&db, generation).unwrap() {
        write(&mut db, |tx| apply_page(tx, &page));
    }
    let suspended: bool = db
        .query_row(
            "SELECT suspended FROM split_jobs WHERE thread_id=3",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(suspended, "the review resolved thread 3 locally");
    assert_eq!(
        crate::store::splits::due_threads_for_account(&db, 1, 30, 10)
            .unwrap()
            .iter()
            .map(|t| t.thread_id)
            .collect::<Vec<_>>(),
        vec![4]
    );
}

#[test]
fn review_resolved_jobs_never_fill_the_dispatch_candidates() {
    let (mut db, snapshot) = inbox_fixture();
    seed(&db, 1, 6);
    seed(&db, 1, 7);
    db.execute("UPDATE messages SET subject='Alert INC-' || id, body_text='Production checkout is unavailable. Customers cannot place orders. Page the on-call engineer.' WHERE thread_id IN (6,7)", []).unwrap();
    crate::store::mark_split_fixture_bodies(&db).unwrap();
    write(&mut db, |tx| mark_dirty(tx, &[6, 7], DirtyReason::Semantic));
    assert_eq!(
        db.execute(
            "UPDATE split_jobs SET state='retry', next_attempt_at=CASE thread_id WHEN 3 THEN 10 WHEN 6 THEN 11 WHEN 7 THEN 12 ELSE 20 END WHERE thread_id IN (3,4,6,7)",
            [],
        )
        .unwrap(),
        4
    );
    let generation = runtime(&db).unwrap().generation;
    teach_first_thread(&mut db, snapshot);
    while let Some(page) = next_page(&db, generation).unwrap() {
        write(&mut db, |tx| apply_page(tx, &page));
    }
    assert_eq!(
        crate::store::splits::due_threads_for_account(&db, 1, 30, 3)
            .unwrap()
            .iter()
            .map(|t| t.thread_id)
            .collect::<Vec<_>>(),
        vec![4]
    );
}

#[test]
fn review_never_clears_a_suspension_on_a_pending_job() {
    let (mut db, snapshot) = inbox_fixture();
    let split = snapshot.definitions[0].id;
    assert_eq!(
        db.execute("UPDATE split_jobs SET suspended=1 WHERE thread_id=4", [])
            .unwrap(),
        1
    );
    let generation = runtime(&db).unwrap().generation;
    teach_first_thread(&mut db, snapshot);
    while let Some(page) = next_page(&db, generation).unwrap() {
        write(&mut db, |tx| apply_page(tx, &page));
    }
    assert_ne!(
        view::resolve_thread(&db, 4, &[]).unwrap()[&split].source,
        ResolutionSource::Personal
    );
    assert!(
        db.query_row(
            "SELECT suspended FROM split_jobs WHERE thread_id=4",
            [],
            |r| r.get::<_, bool>(0)
        )
        .unwrap(),
        "a background pass never clears a suspension"
    );
}

/// Saves a lesson for one conversation, or forgets it, in the first split, and returns the
/// request that undoes this.
fn teach(
    db: &mut Connection,
    snapshot: &SplitSnapshot,
    id: i64,
    decision: RuleDecision,
    forget: bool,
) -> SplitTeachUndoRequest {
    let read = SplitTeachReadRequest {
        thread: thread_ref(db, id).unwrap().unwrap(),
        expected_revision: snapshot.revision.clone(),
    };
    let selected = teach_read(db, &read).unwrap();
    let request = SplitTeachApplyRequest {
        thread: read.thread,
        split_id: snapshot.definitions[0].id,
        decision,
        learn_similar: !forget,
        forget_example: forget,
        expected_revision: read.expected_revision,
        expected_rules_revision: selected.rules.rules_revision,
        expected_epoch: selected.epoch,
    };
    let saved = write(db, |tx| rules::teach_apply(tx, &request, 1));
    SplitTeachUndoRequest {
        thread: request.thread,
        split_id: request.split_id,
        undo_token: saved.undo_token,
        expected_revision: request.expected_revision,
        expected_rules_revision: saved.rules_revision,
        expected_epoch: request.expected_epoch,
    }
}

/// What the dispatch does first with a due conversation. Its mail is always the same here.
fn visit(db: &mut Connection, id: i64) {
    let input = prepared(db, id);
    assert!(write(db, |tx| prepare(tx, &input)), "conversation {id}");
}

fn review(db: &mut Connection) {
    let generation = runtime(db).unwrap().generation;
    while let Some(page) = next_page(db, generation).unwrap() {
        write(db, |tx| apply_page(tx, &page));
    }
}

fn due(db: &Connection) -> Vec<i64> {
    crate::store::splits::due_threads_for_account(db, 1, 30, 10)
        .unwrap()
        .iter()
        .map(|thread| thread.thread_id)
        .collect()
}

/// `inbox_fixture` with one more incident, so that two conversations can teach.
fn two_teachers() -> (Connection, SplitSnapshot) {
    let (mut db, snapshot) = inbox_fixture();
    seed(&db, 1, 6);
    db.execute("UPDATE messages SET subject='Alert INC-' || id, body_text='Production checkout is unavailable. Customers cannot place orders. Page the on-call engineer.' WHERE thread_id=6", []).unwrap();
    crate::store::mark_split_fixture_bodies(&db).unwrap();
    write(&mut db, |tx| mark_dirty(tx, &[6], DirtyReason::Semantic));
    (db, snapshot)
}

#[test]
fn an_opposing_lesson_gives_a_reviewed_conversation_back_to_the_hosted_model() {
    let (mut db, snapshot) = two_teachers();
    teach(&mut db, &snapshot, 1, RuleDecision::Include, false);
    review(&mut db);
    assert_eq!(due(&db), vec![4], "the lesson files conversation 3");
    teach(&mut db, &snapshot, 6, RuleDecision::Exclude, false);
    review(&mut db);
    assert_eq!(due(&db), vec![3, 4], "no lesson decides conversation 3");
}

#[test]
fn the_check_of_recorded_decisions_leaves_an_account_to_its_review() {
    let (mut db, snapshot) = two_teachers();
    for id in [1, 6] {
        teach(&mut db, &snapshot, id, RuleDecision::Include, false);
    }
    review(&mut db);
    // Conversation 3 names the newer lesson. The review files it again by the older one.
    teach(&mut db, &snapshot, 6, RuleDecision::Include, true);
    write(&mut db, settle_jobs);
    assert_eq!(due(&db), vec![4]);
    review(&mut db);
    write(&mut db, settle_jobs);
    assert_eq!(due(&db), vec![4]);
}

#[test]
fn the_check_of_recorded_decisions_covers_an_account_without_a_lesson() {
    let (mut db, snapshot) = inbox_fixture();
    let undo = teach_first_thread(&mut db, snapshot);
    review(&mut db);
    assert_eq!(due(&db), vec![4]);
    write(&mut db, |tx| rules::teach_undo(tx, &undo, 2));
    // The review of another account does not hold this one.
    db.execute(
        "INSERT INTO split_personal_reviews(account_id,token,until_row) VALUES(2,randomblob(16),0)",
        [],
    )
    .unwrap();
    write(&mut db, settle_jobs);
    assert_eq!(due(&db), vec![1, 3, 4]);
}

#[test]
fn the_check_of_recorded_decisions_needs_a_recorded_decision() {
    let (mut db, _) = inbox_fixture();
    assert_eq!(due(&db), vec![1, 3, 4]);
    db.execute("UPDATE split_jobs SET suspended=1 WHERE thread_id=4", [])
        .unwrap();
    write(&mut db, settle_jobs);
    assert_eq!(due(&db), vec![1, 3]);
}

#[test]
fn a_visit_takes_a_job_with_no_open_question_out_of_the_queue() {
    let (mut db, snapshot) = inbox_fixture();
    visit(&mut db, 3);
    teach(&mut db, &snapshot, 1, RuleDecision::Include, false);
    review(&mut db);
    let undo = teach(&mut db, &snapshot, 1, RuleDecision::Include, true);
    write(&mut db, settle_jobs);
    write(&mut db, |tx| rules::teach_undo(tx, &undo, 2));
    write(&mut db, settle_jobs);
    assert_eq!(
        due(&db),
        vec![3, 4],
        "the lesson files 3 again, and its review still waits"
    );

    visit(&mut db, 3);

    assert_eq!(due(&db), vec![4], "4 is the next one to be asked about");
}

/// More mails with the alert of conversation 3 arrive in the Inbox of the first account.
fn alerts_arrive(db: &mut Connection, ids: &[i64]) {
    for &id in ids {
        seed(db, 1, id);
    }
    db.execute(
        "UPDATE messages SET (subject,body_text)=(SELECT 'Alert INC-' || messages.id,body_text
          FROM messages WHERE id=3) WHERE id>=10",
        [],
    )
    .unwrap();
    crate::store::mark_split_fixture_bodies(db).unwrap();
    write(db, |tx| mark_dirty(tx, ids, DirtyReason::Semantic));
}

/// The recorded decisions of the lessons, current or not.
fn recorded(db: &Connection) -> i64 {
    let sql = "SELECT count(*) FROM split_memberships WHERE personal_revision IS NOT NULL";
    db.query_row(sql, [], |row| row.get(0)).unwrap()
}

/// The conversations that wait for an answer, and the rows that the check writes, after the only
/// lesson of the account has left. The lesson had filed conversation 3 and this number of
/// conversations that the person has archived since.
fn after_the_lesson_left(archived: i64) -> (Vec<i64>, u64) {
    let (mut db, snapshot) = inbox_fixture();
    let ids: Vec<i64> = (10..10 + archived).collect();
    alerts_arrive(&mut db, &ids);
    let undo = teach_first_thread(&mut db, snapshot);
    review(&mut db);
    assert_eq!(recorded(&db), 1 + archived);
    db.execute("DELETE FROM message_folders WHERE message_id>=10", [])
        .unwrap();
    write(&mut db, |tx| mark_dirty(tx, &ids, DirtyReason::Eligibility));
    write(&mut db, |tx| rules::teach_undo(tx, &undo, 2));
    let before = db.total_changes();
    write(&mut db, settle_jobs);
    (due(&db), db.total_changes() - before)
}

#[test]
fn settling_visits_only_conversations_that_can_change() {
    let (due, rows) = after_the_lesson_left(0);
    assert_eq!(due, [1, 3, 4], "conversation 3 waits for an answer again");
    assert_eq!(after_the_lesson_left(50), (due, rows));
}

#[test]
fn settling_reopens_an_inbox_conversation_whose_lesson_left() {
    let (mut db, snapshot) = inbox_fixture();
    let undo = teach_first_thread(&mut db, snapshot);
    review(&mut db);
    alerts_arrive(&mut db, &[10]);
    let asked = jobs(&db).iter().any(|job| job.0 == 10);
    assert!(!asked, "the lesson filed conversation 10 when it arrived");
    write(&mut db, |tx| rules::teach_undo(tx, &undo, 2));
    write(&mut db, settle_jobs);
    assert_eq!(due(&db), [1, 3, 4, 10]);
}

#[test]
fn settling_ignores_a_disabled_split() {
    let (mut db, mut snapshot) = inbox_fixture();
    teach_first_thread(&mut db, snapshot.clone());
    review(&mut db);
    snapshot.definitions[0].enabled = false;
    snapshot.revision = ConfigRevision::from_bytes(b"disabled split");
    write(&mut db, |tx| reconcile(tx, &snapshot));
    assert_eq!((recorded(&db), due(&db)), (1, vec![]));
    let before = db.total_changes();
    write(&mut db, settle_jobs);
    assert_eq!((due(&db), db.total_changes() - before), (vec![], 0));
}

/// Whatever left the job waiting, the hosted model must not get a question that has an answer.
#[test]
fn settling_closes_a_job_whose_question_a_lesson_answers() {
    let (mut db, snapshot) = inbox_fixture();
    teach_first_thread(&mut db, snapshot);
    review(&mut db);
    assert_eq!(due(&db), [4], "the lesson files conversation 3");
    db.execute("UPDATE split_jobs SET suspended=0 WHERE thread_id=3", [])
        .unwrap();
    assert_eq!(due(&db), [3, 4]);
    write(&mut db, settle_jobs);
    assert_eq!(due(&db), [4]);
}
