use rusqlite::Connection;

use super::test_support::*;
use super::*;
use crate::splits::*;

fn scalar(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn begin(conn: &mut Connection, snapshot: &SplitSnapshot) -> ReconcileProgress {
    match write(conn, |tx| {
        apply(
            tx,
            &SplitWrite::BeginReconcile {
                snapshot: Box::new(snapshot.clone()),
            },
            10,
        )
    }) {
        SplitWriteOutcome::Reconcile(progress) => progress,
        other => panic!("unexpected outcome: {other:?}"),
    }
}

fn page(conn: &mut Connection, token: &ReconcileToken) -> ReconcileProgress {
    let progress = write(conn, |tx| reconcile_page(tx, token));
    assert!(
        progress.processed <= 100,
        "one command exceeded its page bound"
    );
    assert!(!runtime(conn).unwrap().ready, "page published readiness");
    progress
}

fn finish(conn: &mut Connection, mut progress: ReconcileProgress) -> RuntimeState {
    for _ in 0..1000 {
        if progress.ready_to_finish
            && let Some(state) = write(conn, |tx| finish_reconcile(tx, &progress.token))
        {
            return state;
        }
        progress = page(conn, &progress.token);
    }
    panic!("bounded fixture reconciliation did not finish");
}

fn scan_start(conn: &mut Connection, mut progress: ReconcileProgress) -> ReconcileProgress {
    for _ in 0..1000 {
        if progress.phase == ReconcilePhase::Scan {
            return progress;
        }
        progress = page(conn, &progress.token);
    }
    panic!("cleanup did not reach scan");
}

#[test]
fn a_reader_preference_edit_preserves_the_published_projection_and_an_active_scan_cursor() {
    let refresh = |conn: &mut Connection, snapshot: &SplitSnapshot| {
        write(conn, |tx| super::lifecycle::begin(tx, snapshot, true))
    };
    let (mut conn, mut snapshot) = fixture();
    for id in 3..=140 {
        seed(&conn, 1, id);
    }
    snapshot.definitions[0].name = "Reading".into();
    snapshot.revision = ConfigRevision::from_bytes(b"split definition edit");
    let first = begin(&mut conn, &snapshot);
    let scanning = scan_start(&mut conn, first);
    let next = page(&mut conn, &scanning.token);
    let cursor = scalar(&conn, "SELECT cursor FROM split_reconcile_state");
    assert!(cursor > 0);

    snapshot.revision = ConfigRevision::from_bytes(b"remote_images_from added while scanning");
    let resumed = refresh(&mut conn, &snapshot);
    assert_eq!(resumed.phase, next.phase);
    assert_eq!(
        scalar(&conn, "SELECT cursor FROM split_reconcile_state"),
        cursor
    );
    assert_ne!(resumed.token, next.token);
    assert_eq!(resumed.token.revision, snapshot.revision);
    assert!(finish(&mut conn, resumed).ready);

    conn.execute(
        "UPDATE split_jobs SET state='leased',lease_id='outstanding-'||thread_id,lease_until=55
        WHERE thread_id IN (1,2)",
        [],
    )
    .unwrap();
    assert_eq!(
        scalar(
            &conn,
            "SELECT count(*) FROM split_jobs WHERE state='leased'"
        ),
        2
    );
    snapshot.revision = ConfigRevision::from_bytes(b"remote_images_from removed after publication");
    let kept = refresh(&mut conn, &snapshot);
    assert_eq!(kept.phase, ReconcilePhase::Complete);
    assert!(kept.ready_to_finish);
    assert_eq!(
        scalar(
            &conn,
            "SELECT count(*) FROM split_jobs WHERE state='leased'"
        ),
        0
    );
    assert_eq!(
        scalar(
            &conn,
            "SELECT count(*) FROM split_jobs WHERE state='queued' AND next_attempt_at=55"
        ),
        2
    );
    let runtime = runtime(&conn).unwrap();
    assert!(runtime.ready);
    assert_eq!(runtime.revision, snapshot.revision);
    assert_eq!(runtime.generation, next.token.generation);
    assert_eq!(finish(&mut conn, kept).revision, snapshot.revision);
}

#[test]
fn selected_thread_teach_while_unrelated_projection_is_pending() {
    use crate::ops::splits::{
        SplitTeachApplyRequest, SplitTeachReadRequest, SplitTeachUndoRequest,
    };

    let (mut conn, mut snapshot) = fixture();
    seed(&conn, 1, 3);
    let [overlap, target] = [snapshot.definitions[0].id, snapshot.definitions[1].id];
    let mut prior = request(&conn, &snapshot, &[1]);
    prior.source_split_id = None;
    prior.destination_split_id = Some(overlap);
    write(&mut conn, |tx| route(tx, &prior, 9));
    snapshot.definitions[0].name = "Renamed".into();
    snapshot.revision = ConfigRevision::from_bytes(b"selected-before-global");
    let progress = begin(&mut conn, &snapshot);
    let read = SplitTeachReadRequest {
        thread: prior.threads[0].clone(),
        expected_revision: snapshot.revision.clone(),
    };
    let before = dump(&conn);
    let authority = teach_read(&conn, &read).unwrap();
    assert_eq!(dump(&conn), before, "opening Teach changed the store");
    assert_eq!(
        authority.rules.resolutions[&overlap].kind,
        ResolutionKind::Included
    );
    assert_eq!(
        authority.rules.resolutions[&target].kind,
        ResolutionKind::Pending
    );
    let selected = SplitTeachApplyRequest {
        thread: read.thread.clone(),
        split_id: target,
        decision: RuleDecision::Include,
        learn_similar: false,
        forget_example: false,
        expected_revision: read.expected_revision.clone(),
        expected_rules_revision: authority.rules.rules_revision,
        expected_epoch: authority.epoch,
    };
    let outcome = write(&mut conn, |tx| rules::teach_apply(tx, &selected, 10));
    assert_eq!(outcome.affected_conversations, 1);
    assert!(outcome.selected_outcomes[0].requested_effect_applied);
    assert!(!runtime(&conn).unwrap().ready);
    assert_eq!(
        scalar(&conn, "SELECT thread_id FROM split_reconcile_dirty"),
        1
    );
    assert!(
        view::counts(&conn, &[1])
            .unwrap()
            .splits
            .values()
            .all(Option::is_none)
    );
    assert!(due_threads(&conn, 12, 100).unwrap().is_empty());
    let mut broad = request(&conn, &snapshot, &[1]);
    broad.source_split_id = None;
    assert!(matches!(
        preview_route(&conn, &broad),
        Err(SplitStoreError::NotReady)
    ));
    let after = teach_read(&conn, &read).unwrap();
    assert_eq!(
        after.rules.resolutions[&target].source,
        ResolutionSource::Conversation
    );
    assert_eq!(
        after.rules.resolutions[&overlap].kind,
        ResolutionKind::Included
    );
    let undo = SplitTeachUndoRequest {
        thread: read.thread.clone(),
        split_id: target,
        undo_token: outcome.undo_token,
        expected_revision: read.expected_revision.clone(),
        expected_rules_revision: outcome.rules_revision,
        expected_epoch: authority.epoch,
    };
    assert!(finish(&mut conn, progress).ready);
    assert_eq!(kinds(&conn, 1)[&target.to_string()], "included");
    write(&mut conn, |tx| rules::teach_undo(tx, &undo, 12));
    assert_eq!(kinds(&conn, 1)[&target.to_string()], "pending");
    assert_eq!(kinds(&conn, 1)[&overlap.to_string()], "included");
}

#[test]
fn split_g2_bounded_pages_resume_after_reopen_and_publish_only_after_finish() {
    let (dir, mut conn, mut snapshot) = persisted_fixture();
    for id in 3..=252 {
        seed(&conn, 1, id);
    }
    snapshot.revision = ConfigRevision::from_bytes(b"paged-rename");
    snapshot.definitions[0].name = "Renamed".into();
    let progress = begin(&mut conn, &snapshot);
    assert!(!runtime(&conn).unwrap().ready);
    assert_eq!(scalar(&conn, "SELECT count(*) FROM split_thread_state"), 2);
    assert!(write(&mut conn, |tx| finish_reconcile(tx, &progress.token)).is_none());
    let progress = scan_start(&mut conn, progress);
    let progress = page(&mut conn, &progress.token);
    assert_eq!(progress.processed, 100);
    assert_eq!(
        scalar(&conn, "SELECT count(*) FROM split_thread_state"),
        100
    );
    // A different caller-owned writer transaction can commit between these commands.
    conn.execute(
        "UPDATE threads SET subject='ordinary writer work' WHERE id=252",
        [],
    )
    .unwrap();
    let token = progress.token.clone();
    drop(conn);
    let mut conn = crate::store::Store::open(&dir.path().join("db"))
        .unwrap()
        .into_connection();
    let resumed = begin(&mut conn, &snapshot);
    assert_eq!(resumed.token, token);
    assert_eq!(resumed.phase, progress.phase);
    let next = page(&mut conn, &token);
    assert_eq!(next.processed, 100);
    assert_eq!(
        scalar(&conn, "SELECT count(*) FROM split_thread_state"),
        200
    );
    let state = finish(&mut conn, next);
    assert!(state.ready);
    assert_eq!(
        scalar(&conn, "SELECT count(*) FROM split_thread_state"),
        252
    );
    assert_eq!(scalar(&conn, "SELECT count(*) FROM split_memberships"), 504);
    assert_eq!(
        scalar(
            &conn,
            "SELECT count(*) FROM threads WHERE subject='ordinary writer work'"
        ),
        1
    );
}

#[test]
fn split_g2_new_snapshot_rejects_old_page_and_finish_even_with_same_generation() {
    let (mut conn, mut snapshot) = fixture();
    let first = begin(&mut conn, &snapshot);
    snapshot.revision = ConfigRevision::from_bytes(b"presentation-only");
    snapshot.definitions[0].name = "Another name".into();
    let second = begin(&mut conn, &snapshot);
    assert_eq!(first.token.generation, second.token.generation);
    assert_ne!(first.token.rebuild_id, second.token.rebuild_id);
    let before = dump(&conn);
    let tx = conn.transaction().unwrap();
    assert!(matches!(
        reconcile_page(&tx, &first.token),
        Err(SplitStoreError::Conflict)
    ));
    assert!(matches!(
        finish_reconcile(&tx, &first.token),
        Err(SplitStoreError::Conflict)
    ));
    tx.commit().unwrap();
    assert_eq!(dump(&conn), before);
    snapshot.enabled = false;
    snapshot.revision = ConfigRevision::from_bytes(b"disabled-during-rebuild");
    let disabled = begin(&mut conn, &snapshot);
    let tx = conn.transaction().unwrap();
    assert!(matches!(
        finish_reconcile(&tx, &second.token),
        Err(SplitStoreError::Conflict)
    ));
    tx.commit().unwrap();
    let state = finish(&mut conn, disabled);
    assert!(state.ready);
    assert!(!state.enabled);
    assert!(due_threads(&conn, 100, 100).unwrap().is_empty());
}

#[test]
fn split_g2_dirty_drain_catches_semantic_archive_reuse_and_newly_eligible_behind_cursor() {
    let (mut conn, mut snapshot) = fixture();
    for id in 3..=120 {
        seed(&conn, 1, id);
    }
    snapshot.revision = ConfigRevision::from_bytes(b"seed-interleaved-fixture");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    let old = thread_ref(&conn, 3).unwrap().unwrap();
    let claimed = lease(&mut conn, &snapshot, 1, 10);
    reserved(write(&mut conn, |tx| {
        reserve_request(tx, &claimed.lease, "2026-11-13", 10)
    }));
    write(&mut conn, |tx| {
        complete(tx, &claimed.lease, &answers(&snapshot), 11)
    });
    snapshot.revision = ConfigRevision::from_bytes(b"interleaved");
    let progress = begin(&mut conn, &snapshot);
    let progress = scan_start(&mut conn, progress);
    let mut progress = page(&mut conn, &progress.token);
    conn.execute("DELETE FROM message_folders WHERE message_id IN (2,5)", [])
        .unwrap();
    write(&mut conn, |tx| mark_dirty(tx, &[1], DirtyReason::Semantic));
    write(&mut conn, |tx| {
        mark_dirty(tx, &[2, 5], DirtyReason::Eligibility)
    });
    conn.execute("DELETE FROM threads WHERE id=3", []).unwrap();
    seed(&conn, 1, 3);
    write(&mut conn, |tx| mark_dirty(tx, &[3], DirtyReason::Semantic));
    conn.execute("INSERT INTO message_folders VALUES(5,1)", [])
        .unwrap();
    write(&mut conn, |tx| {
        mark_dirty(tx, &[5], DirtyReason::Eligibility)
    });
    while progress.phase == ReconcilePhase::Scan {
        progress = page(&mut conn, &progress.token);
    }
    assert!(write(&mut conn, |tx| finish_reconcile(tx, &progress.token)).is_none());
    finish(&mut conn, progress);
    assert!(kinds(&conn, 1).values().all(|kind| kind == "pending"));
    assert_eq!(
        scalar(
            &conn,
            "SELECT max(removal_safe) FROM split_memberships WHERE thread_id=1"
        ),
        0
    );
    assert!(kinds(&conn, 2).values().all(|kind| kind == "excluded"));
    assert_ne!(
        thread_ref(&conn, 3).unwrap().unwrap().incarnation,
        old.incarnation
    );
    for id in [3, 5] {
        assert_eq!(kinds(&conn, id).len(), 2);
        assert!(kinds(&conn, id).values().all(|kind| kind == "pending"));
    }
    assert_eq!(
        scalar(&conn, "SELECT count(*) FROM split_reconcile_dirty"),
        0
    );
}

#[test]
fn split_g2_undo_during_rebuild_queues_current_projection() {
    let (mut conn, snapshot) = fixture();
    let request = request(&conn, &snapshot, &[1]);
    let moved = write(&mut conn, |tx| route(tx, &request, 10));
    let progress = begin(&mut conn, &snapshot);
    let progress = scan_start(&mut conn, progress);
    let progress = page(&mut conn, &progress.token);
    write(&mut conn, |tx| undo(tx, moved.undo_token, 11));
    assert!(write(&mut conn, |tx| finish_reconcile(tx, &progress.token)).is_none());
    finish(&mut conn, progress);
    assert!(kinds(&conn, 1).values().all(|kind| kind == "pending"));
    assert_eq!(
        scalar(
            &conn,
            "SELECT count(*) FROM split_rules WHERE decision<>'cleared'"
        ),
        0
    );
}

#[test]
fn split_g2_retirement_survives_superseding_readd_and_cleanup_is_bounded() {
    let (mut conn, mut snapshot) = fixture();
    for id in 3..=152 {
        seed(&conn, 1, id);
    }
    snapshot.revision = ConfigRevision::from_bytes(b"seed-retirement-fixture");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    let old_lease = lease(&mut conn, &snapshot, 1, 10);
    let cached = lease(&mut conn, &snapshot, 3, 10);
    for lease in [&old_lease.lease, &cached.lease] {
        reserved(write(&mut conn, |tx| {
            reserve_request(tx, lease, "2026-11-13", 10)
        }));
    }
    write(&mut conn, |tx| {
        complete(tx, &cached.lease, &answers(&snapshot), 11)
    });
    conn.execute("INSERT INTO split_rules(id,account_id,split_id,scope,subject,thread_id,decision,revision,updated_at)
        SELECT 'rule-'||t.id||'-'||d.id,t.account_id,d.id,'conversation',t.remote_id,t.id,'include',1,1
        FROM threads t CROSS JOIN split_definitions d WHERE t.account_id=1", []).unwrap();
    let old = thread_ref(&conn, 1).unwrap().unwrap();
    let unrelated = thread_ref(&conn, 2).unwrap().unwrap();
    let original = snapshot.clone();
    snapshot.active_accounts.retain(|a| a.account_id != 1);
    snapshot.consented_accounts.retain(|a| *a != 1);
    snapshot.revision = ConfigRevision::from_bytes(b"retire-before-complete");
    let progress = begin(&mut conn, &snapshot);
    let before = scalar(&conn, "SELECT count(*) FROM split_rules");
    let progress = page(&mut conn, &progress.token);
    assert_eq!(progress.processed, 100);
    assert_eq!(
        before - scalar(&conn, "SELECT count(*) FROM split_rules"),
        100
    );
    let mut original = original;
    original.revision = ConfigRevision::from_bytes(b"readd-before-cleanup");
    let progress = begin(&mut conn, &original);
    finish(&mut conn, progress);
    assert_eq!(scalar(&conn, "SELECT count(*) FROM split_rules"), 0);
    assert_ne!(
        thread_ref(&conn, 1).unwrap().unwrap().incarnation,
        old.incarnation
    );
    assert_eq!(
        thread_ref(&conn, 2).unwrap().unwrap().incarnation,
        unrelated.incarnation
    );
    assert!(kinds(&conn, 1).values().all(|kind| kind == "pending"));
    assert!(kinds(&conn, 3).values().all(|kind| kind == "pending"));
    assert_eq!(scalar(&conn, "SELECT count(*) FROM split_predictions"), 0);
    let before = dump(&conn);
    let mut stale_route = request(&conn, &original, &[1]);
    stale_route.threads = vec![old];
    let tx = conn.transaction().unwrap();
    assert!(matches!(
        reserve_request(&tx, &old_lease.lease, "2026-11-13", 12),
        Err(SplitStoreError::StaleLease)
    ));
    assert!(!complete(&tx, &old_lease.lease, &answers(&original), 12).unwrap());
    assert!(matches!(
        route(&tx, &stale_route, 12),
        Err(SplitStoreError::Conflict)
    ));
    tx.commit().unwrap();
    assert_eq!(dump(&conn), before);
    assert_eq!(
        scalar(&conn, "SELECT requests_started FROM split_budget"),
        2
    );
}

#[test]
fn split_g2_failed_page_rolls_back_projection_and_persisted_cursor_together() {
    let (mut conn, snapshot) = fixture();
    for id in 3..=120 {
        seed(&conn, 1, id);
    }
    let progress = begin(&mut conn, &snapshot);
    let progress = scan_start(&mut conn, progress);
    let progress = page(&mut conn, &progress.token);
    conn.execute_batch(
        "CREATE TEMP TRIGGER reject_projection BEFORE INSERT ON split_memberships
        WHEN NEW.thread_id=101 BEGIN SELECT RAISE(ABORT,'synthetic fault'); END;",
    )
    .unwrap();
    let before = dump(&conn);
    let tx = conn.transaction().unwrap();
    assert!(reconcile_page(&tx, &progress.token).is_err());
    tx.commit().unwrap();
    assert_eq!(dump(&conn), before);
    conn.execute_batch("DROP TRIGGER reject_projection")
        .unwrap();
    let progress = page(&mut conn, &progress.token);
    assert_eq!(progress.processed, 20);
    finish(&mut conn, progress);
    assert_eq!(scalar(&conn, "SELECT count(*) FROM split_memberships"), 240);
}

#[test]
fn split_cold_start_fences_unreserved_and_suspended_leases_without_resetting_ledgers() {
    let (mut conn, snapshot) = fixture();
    let unreserved = lease(&mut conn, &snapshot, 1, 10);
    let suspended = lease(&mut conn, &snapshot, 2, 10);
    reserved(write(&mut conn, |tx| {
        reserve_request(tx, &suspended.lease, "2026-11-13", 10)
    }));
    let change = request(&conn, &snapshot, &[2]);
    write(&mut conn, |tx| route(tx, &change, 11));
    let state = runtime(&conn).unwrap();
    let progress = write(&mut conn, |tx| super::lifecycle::begin(tx, &snapshot, true));
    assert!(progress.ready_to_finish);
    assert_eq!(finish(&mut conn, progress), state);
    assert_eq!(
        scalar(
            &conn,
            "SELECT count(*) FROM split_jobs WHERE state='queued' AND next_attempt_at=55
        AND lease_id IS NULL AND lease_until IS NULL AND request_reserved=0"
        ),
        2
    );
    assert_eq!(
        scalar(
            &conn,
            "SELECT count(*) FROM split_jobs WHERE thread_id=2 AND suspended=1 AND attempts=1"
        ),
        1
    );
    assert_eq!(
        scalar(&conn, "SELECT attempts FROM split_jobs WHERE thread_id=1"),
        0
    );
    assert_eq!(
        scalar(&conn, "SELECT requests_started FROM split_budget"),
        1
    );
    assert!(!lease_is_current(&conn, &unreserved.lease, 12).unwrap());
    assert!(!write(&mut conn, |tx| complete(
        tx,
        &suspended.lease,
        &answers(&snapshot),
        12
    )));
    assert!(due_threads(&conn, 54, 100).unwrap().is_empty());
    assert_eq!(
        due_threads(&conn, 55, 100).unwrap(),
        [unreserved.lease.thread]
    );
}

#[test]
fn split_cold_start_excess_leases_fall_back_to_fenced_pages() {
    let (mut conn, snapshot) = fixture();
    for id in 3..=101 {
        seed(&conn, 1, id);
    }
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    conn.execute(
        "UPDATE split_jobs SET state='leased',lease_id='old-'||thread_id,lease_until=55",
        [],
    )
    .unwrap();
    assert_eq!(
        scalar(
            &conn,
            "SELECT count(*) FROM split_jobs WHERE state='leased'"
        ),
        101
    );
    let progress = write(&mut conn, |tx| super::lifecycle::begin(tx, &snapshot, true));
    assert_eq!(progress.phase, ReconcilePhase::Rules);
    assert!(!runtime(&conn).unwrap().ready);
    assert_eq!(
        scalar(
            &conn,
            "SELECT count(*) FROM split_jobs WHERE state='leased'"
        ),
        101
    );
    assert!(finish(&mut conn, progress).ready);
    assert_eq!(
        scalar(
            &conn,
            "SELECT count(*) FROM split_jobs WHERE state='queued' AND next_attempt_at=55"
        ),
        101
    );
}

#[test]
fn split_cold_start_rebuilds_invalid_publication_markers() {
    for invalidate in [
        "UPDATE split_reconcile_state SET phase='dirty'",
        "UPDATE split_runtime SET ready=0",
        "UPDATE split_runtime SET generation=generation+1",
        "UPDATE split_runtime SET dispatch_hash='invalid'",
        "UPDATE split_reconcile_state SET active_accounts_json='[]'",
        "INSERT INTO split_reconcile_dirty(thread_id) VALUES(1)",
    ] {
        let (mut conn, snapshot) = fixture();
        conn.execute(invalidate, []).unwrap();
        let progress = write(&mut conn, |tx| super::lifecycle::begin(tx, &snapshot, true));
        assert_eq!(progress.phase, ReconcilePhase::Rules, "{invalidate}");
        assert!(!runtime(&conn).unwrap().ready);
        assert!(finish(&mut conn, progress).ready);
    }
}

#[test]
fn split_g2_unchanged_restart_preserves_lease_cooldown_and_invalidates_old_token() {
    let (dir, mut conn, snapshot) = persisted_fixture();
    let first = lease(&mut conn, &snapshot, 1, 10);
    reserved(write(&mut conn, |tx| {
        reserve_request(tx, &first.lease, "2026-11-13", 10)
    }));
    let progress = begin(&mut conn, &snapshot);
    finish(&mut conn, progress);
    let repeat = begin(&mut conn, &snapshot);
    drop(conn);
    let mut conn = crate::store::Store::open(&dir.path().join("db"))
        .unwrap()
        .into_connection();
    let resumed = begin(&mut conn, &snapshot);
    assert_eq!(resumed.token, repeat.token);
    finish(&mut conn, resumed);
    assert!(!lease_is_current(&conn, &first.lease, 11).unwrap());
    assert!(
        !due_threads(&conn, 54, 100)
            .unwrap()
            .iter()
            .any(|t| t.thread_id == 1)
    );
    assert!(
        due_threads(&conn, 55, 100)
            .unwrap()
            .iter()
            .any(|t| t.thread_id == 1)
    );
    let next = lease(&mut conn, &snapshot, 1, 55);
    assert_ne!(next.lease.lease_id, first.lease.lease_id);
    assert_eq!(next.attempt, 2);
    assert!(!write(&mut conn, |tx| fail(
        tx,
        &first.lease,
        FailureKind::AuthFailed,
        None,
        55
    )));
    assert_eq!(
        scalar(&conn, "SELECT requests_started FROM split_budget"),
        1
    );
}

#[test]
fn split_g2_auth_model_pause_survives_reload_toggle_restart_and_requires_current_repair() {
    for (kind, expected) in [
        (FailureKind::AuthFailed, DispatchPause::AuthFailed),
        (FailureKind::ModelMismatch, DispatchPause::ModelMismatch),
    ] {
        let (dir, mut conn, mut snapshot) = persisted_fixture();
        let first = lease(&mut conn, &snapshot, 1, 10);
        let second = lease(&mut conn, &snapshot, 2, 10);
        for lease in [&first.lease, &second.lease] {
            reserved(write(&mut conn, |tx| {
                reserve_request(tx, lease, "2026-11-13", 10)
            }));
        }
        let before_failure = repair_context(&conn).unwrap();
        assert!(write(&mut conn, |tx| fail(
            tx,
            &first.lease,
            kind,
            None,
            11
        )));
        assert_eq!(dispatch_status(&conn, 11).unwrap().pause, Some(expected));
        assert!(
            runtime(&conn).unwrap().ready,
            "auth pause is separate from projection readiness"
        );
        assert!(!lease_is_current(&conn, &second.lease, 11).unwrap());
        assert!(!write(&mut conn, |tx| repair_verified(tx, &before_failure)));
        for enabled in [true, false, true] {
            snapshot.enabled = enabled;
            snapshot.revision = ConfigRevision::from_bytes(format!("toggle-{enabled}").as_bytes());
            write(&mut conn, |tx| reconcile(tx, &snapshot));
            assert_eq!(dispatch_status(&conn, 12).unwrap().pause, Some(expected));
            assert!(due_threads(&conn, 100, 100).unwrap().is_empty());
        }
        drop(conn);
        let mut conn = crate::store::Store::open(&dir.path().join("db"))
            .unwrap()
            .into_connection();
        let stale_context = repair_context(&conn).unwrap();
        snapshot.setup.as_mut().unwrap().credential_ref = CredentialRef::new();
        snapshot.revision = ConfigRevision::from_bytes(b"new-binding");
        write(&mut conn, |tx| reconcile(tx, &snapshot));
        assert_eq!(dispatch_status(&conn, 12).unwrap().pause, Some(expected));
        assert!(!write(&mut conn, |tx| repair_verified(tx, &stale_context)));
        let verified = repair_context(&conn).unwrap();
        let generation = runtime(&conn).unwrap().generation;
        assert!(write(&mut conn, |tx| repair_verified(tx, &verified)));
        assert_ne!(runtime(&conn).unwrap().generation, generation);
        assert!(dispatch_status(&conn, 12).unwrap().pause.is_none());
        assert!(!write(&mut conn, |tx| repair_verified(tx, &verified)));
        assert!(!write(&mut conn, |tx| fail(
            tx,
            &second.lease,
            kind,
            None,
            12
        )));
        assert_eq!(
            scalar(&conn, "SELECT requests_started FROM split_budget"),
            2
        );
        assert!(!due_threads(&conn, 100, 100).unwrap().is_empty());
    }
}

#[test]
fn split_g2_preparation_failure_cas_prevents_spin_and_stale_input_error() {
    let (mut conn, snapshot) = fixture();
    let thread = thread_ref(&conn, 1).unwrap().unwrap();
    let input = prepared(&conn, 1);
    let generation = runtime(&conn).unwrap().generation;
    let command = SplitWrite::PreparationFailed {
        thread: thread.clone(),
        dirty_revision: input.expected_dirty_revision,
        generation,
    };
    assert!(matches!(
        write(&mut conn, |tx| apply(tx, &command, 10)),
        SplitWriteOutcome::Applied(true)
    ));
    assert!(
        !due_threads(&conn, 10, 100)
            .unwrap()
            .iter()
            .any(|t| t.thread_id == 1)
    );
    assert_eq!(dispatch_status(&conn, 10).unwrap().errors, 1);
    assert_eq!(scalar(&conn, "SELECT count(*) FROM split_budget"), 0);
    write(&mut conn, |tx| mark_dirty(tx, &[1], DirtyReason::Semantic));
    let before = dump(&conn);
    assert!(matches!(
        write(&mut conn, |tx| apply(tx, &command, 11)),
        SplitWriteOutcome::Applied(false)
    ));
    assert_eq!(dump(&conn), before);
    assert!(
        due_threads(&conn, 11, 100)
            .unwrap()
            .iter()
            .any(|t| t.thread_id == 1)
    );
    assert_eq!(lease(&mut conn, &snapshot, 1, 11).attempt, 1);
}

#[test]
fn split_g2_per_account_candidates_do_not_starve_accounts_beyond_global_page() {
    let (mut conn, mut snapshot) = fixture();
    for id in 3..=130 {
        seed(&conn, id, id);
        snapshot.active_accounts.push(SplitAccount {
            account_id: id,
            address: format!("owner{id}@example.test"),
        });
        snapshot.consented_accounts.push(id);
    }
    snapshot.revision = ConfigRevision::from_bytes(b"many-accounts");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    assert_eq!(due_threads(&conn, 10, 100).unwrap().len(), 100);
    let tail = due_threads_for_account(&conn, 130, 10, 100).unwrap();
    assert_eq!(tail.len(), 1);
    assert_eq!(tail[0].account_id, 130);
    assert_eq!(dispatch_status(&conn, 10).unwrap().pending, 130);
    assert!(
        due_threads_for_account(&conn, 999, 10, 100)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn split_g2_migration_retains_existing_auth_pause_budget_and_mail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("upgrade.sqlite");
    let old = crate::store::Store::open_at_version(&path, 13).unwrap();
    seed(old.conn(), 1, 1);
    old.conn().execute("INSERT INTO split_runtime(singleton,config_revision,dispatch_hash,generation,enabled,ready,model,daily_request_limit)
        VALUES(1,?1,?2,7,1,0,'jev-1.14.0',10)", rusqlite::params![ConfigRevision::from_bytes(b"upgrade").as_str(),DefinitionHash::from_bytes(b"dispatch").as_str()]).unwrap();
    old.conn()
        .execute(
            "INSERT INTO split_thread_state(thread_id,incarnation) VALUES(1,?1)",
            [uuid::Uuid::new_v4().to_string()],
        )
        .unwrap();
    old.conn().execute("INSERT INTO split_jobs(thread_id,state,generation,error_code,attempts) VALUES(1,'error',7,'auth_failed',1)", []).unwrap();
    old.conn()
        .execute("INSERT INTO split_budget VALUES('2026-11-13',1)", [])
        .unwrap();
    drop(old);
    let current = crate::store::Store::open(&path).unwrap();
    assert_eq!(
        current.schema_version().unwrap(),
        crate::store::migrations::LATEST_VERSION
    );
    assert_eq!(
        current
            .conn()
            .query_row(
                "SELECT dispatch_pause,pause_epoch FROM split_runtime",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            )
            .unwrap(),
        ("auth_failed".into(), 1)
    );
    assert_eq!(
        scalar(current.conn(), "SELECT requests_started FROM split_budget"),
        1
    );
    assert_eq!(
        scalar(
            current.conn(),
            "SELECT count(*) FROM messages WHERE body_text='body'"
        ),
        1
    );
    let before = dump(current.conn());
    drop(current);
    assert_eq!(
        dump(crate::store::Store::open(&path).unwrap().conn()),
        before
    );
}

#[test]
fn split_g2_reservation_crossing_midnight_uses_injected_start_clock() {
    let (mut conn, mut snapshot) = fixture();
    snapshot.daily_request_limit = 1;
    snapshot.revision = ConfigRevision::from_bytes(b"midnight-budget");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    let midnight = scalar(&conn, "SELECT unixepoch('2026-11-14')");
    let first = lease(&mut conn, &snapshot, 1, midnight - 1);
    let charged = reserved(write(&mut conn, |tx| {
        reserve_request(tx, &first.lease, "2026-11-13", midnight)
    }));
    assert_eq!(charged.utc_day, "2026-11-14");
    let second = lease(&mut conn, &snapshot, 2, midnight + 1);
    assert_eq!(
        write(&mut conn, |tx| reserve_request(
            tx,
            &second.lease,
            "2099-01-01",
            midnight + 1
        )),
        RequestReservation::BudgetPaused {
            retry_at: midnight + 86400
        }
    );
    let status = dispatch_status(&conn, midnight + 1).unwrap();
    assert_eq!(status.utc_day, "2026-11-14");
    assert_eq!(status.requests_started, 1);
    assert_eq!(status.budget_reset_at, midnight + 86400);
    assert_eq!(
        scalar(&conn, "SELECT sum(requests_started) FROM split_budget"),
        1
    );
}

#[test]
fn split_g2_semantic_mutation_can_prepare_an_exhausted_batch_without_resetting_unchanged_input() {
    let (mut conn, mut snapshot) = fixture();
    snapshot.daily_request_limit = 10;
    snapshot.revision = ConfigRevision::from_bytes(b"exhausted-semantic-batch");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    for attempt in 1..=3 {
        let now = attempt * 10;
        let claimed = lease(&mut conn, &snapshot, 1, now);
        reserved(write(&mut conn, |tx| {
            reserve_request(tx, &claimed.lease, "1970-01-01", now)
        }));
        write(&mut conn, |tx| {
            fail(
                tx,
                &claimed.lease,
                FailureKind::Transient,
                Some(now + 2),
                now + 1,
            )
        });
    }
    for changed in [false, true] {
        write(&mut conn, |tx| mark_dirty(tx, &[1], DirtyReason::Semantic));
        assert!(
            due_threads(&conn, 40, 100)
                .unwrap()
                .iter()
                .any(|thread| thread.thread_id == 1),
            "dirty evidence must reach preparation before the old attempt cap applies"
        );
        let mut input = prepared(&conn, 1);
        if changed {
            input.canonical.hash = InputHash::from_bytes(b"new-semantic-evidence");
        }
        write(&mut conn, |tx| prepare(tx, &input));
        let claimed = write(&mut conn, |tx| {
            claim(tx, &input, &evaluation(&snapshot, &input), 40)
        });
        if changed {
            assert_eq!(claimed.unwrap().attempt, 1);
        } else {
            assert!(claimed.is_none());
            assert_eq!(
                scalar(
                    &conn,
                    "SELECT count(*) FROM split_jobs WHERE thread_id=1 AND state='error' AND attempts=3"
                ),
                1
            );
            assert!(
                !due_threads(&conn, 40, 100)
                    .unwrap()
                    .iter()
                    .any(|thread| thread.thread_id == 1)
            );
        }
    }
    assert_eq!(
        scalar(&conn, "SELECT sum(requests_started) FROM split_budget"),
        3
    );
}

#[test]
fn split_g2_clock_rollback_and_future_hint_cannot_bypass_persisted_budget() {
    let (mut conn, mut snapshot) = fixture();
    snapshot.daily_request_limit = 1;
    snapshot.revision = ConfigRevision::from_bytes(b"authoritative-admission-clock");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    let day = scalar(&conn, "SELECT unixepoch('2026-11-14')");
    let first = lease(&mut conn, &snapshot, 1, day + 10);
    assert_eq!(
        reserved(write(&mut conn, |tx| reserve_request(
            tx,
            &first.lease,
            "2099-01-01",
            day + 10
        )))
        .utc_day,
        "2026-11-14"
    );
    write(&mut conn, |tx| {
        fail(tx, &first.lease, FailureKind::Permanent, None, day + 11)
    });
    let rollback = day - 86400 + 20;
    let second = lease(&mut conn, &snapshot, 2, rollback);
    assert_eq!(
        write(&mut conn, |tx| reserve_request(
            tx,
            &second.lease,
            "2026-11-13",
            rollback
        )),
        RequestReservation::BudgetPaused {
            retry_at: day + 86400
        }
    );
    assert_eq!(
        dispatch_status(&conn, rollback).unwrap().utc_day,
        "2026-11-14"
    );
    assert_eq!(scalar(&conn, "SELECT count(*) FROM split_budget"), 1);
    assert_eq!(
        scalar(&conn, "SELECT sum(requests_started) FROM split_budget"),
        1
    );
}
