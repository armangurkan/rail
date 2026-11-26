use super::test_support::*;
use super::*;
use crate::splits::*;

#[test]
fn split_question_version_survives_reopen_and_legacy_overwrite() {
    use crate::splits::input::{
        BASELINE_QUESTION_TEMPLATE, QuestionTemplate, evaluation_request_with_template,
    };

    let (dir, mut conn, snapshot) = persisted_fixture();
    let first = prepared(&conn, 1);
    write(&mut conn, |tx| prepare(tx, &first));
    let request = evaluation_request_with_template(
        &first.canonical,
        &snapshot.definitions,
        &snapshot.model,
        &BASELINE_QUESTION_TEMPLATE,
    )
    .unwrap();
    let baseline = write(&mut conn, |tx| {
        jobs::claim_with_template(tx, &first, &request, 10, &BASELINE_QUESTION_TEMPLATE)
    })
    .unwrap();
    reserved(write(&mut conn, |tx| {
        reserve_request(tx, &baseline.lease, "1970-01-01", 10)
    }));
    assert!(write(&mut conn, |tx| complete(
        tx,
        &baseline.lease,
        &answers(&snapshot),
        11
    )));
    assert!(!prediction_version::installed(&conn).unwrap());

    let alternate: QuestionTemplate = serde_json::from_value(serde_json::json!({
        "version": 2, "task": "Apply the saved criterion.", "context_rule": "Read in order."
    }))
    .unwrap();
    let second = prepared(&conn, 2);
    write(&mut conn, |tx| prepare(tx, &second));
    let request = evaluation_request_with_template(
        &second.canonical,
        &snapshot.definitions,
        &snapshot.model,
        &alternate,
    )
    .unwrap();
    let claimed = write(&mut conn, |tx| {
        jobs::claim_with_template(tx, &second, &request, 12, &alternate)
    })
    .unwrap();
    assert_eq!(claimed.lease.question_template_version, 2);
    reserved(write(&mut conn, |tx| {
        reserve_request(tx, &claimed.lease, "1970-01-01", 12)
    }));
    let mut wrong_producer = claimed.lease.clone();
    wrong_producer.question_template_version = 1;
    assert!(!write(&mut conn, |tx| complete(
        tx,
        &wrong_producer,
        &answers(&snapshot),
        13
    )));
    assert!(!prediction_version::installed(&conn).unwrap());
    // An authentic v2 completion records the wording in the original lease.
    assert!(write(&mut conn, |tx| complete(
        tx,
        &claimed.lease,
        &answers(&snapshot),
        13
    )));
    drop(conn);

    let conn = crate::store::Store::open(&dir.path().join("db"))
        .unwrap()
        .into_connection();
    let thread1 = &baseline.lease.thread;
    let thread2 = &claimed.lease.thread;
    let before = rules_list_with_versions(&conn, thread1, true).unwrap();
    assert_eq!(before.question_versions.len(), snapshot.definitions.len());
    assert!(
        before
            .question_versions
            .values()
            .all(|&version| version == 1)
    );
    let upgraded = rules_list_with_versions(&conn, thread2, true).unwrap();
    assert_eq!(upgraded.question_versions.len(), snapshot.definitions.len());
    assert!(
        upgraded
            .question_versions
            .values()
            .all(|&version| version == 2)
    );
    assert!(
        rules_list(&conn, thread2)
            .unwrap()
            .question_versions
            .is_empty()
    );
    assert!(due_threads(&conn, 14, 10).unwrap().is_empty());

    // The previous executable writes these eight columns. Even two identical predictions
    // within one second must give the overwritten split its actual producer again.
    let split = snapshot.definitions[0].id;
    conn.execute("INSERT INTO split_predictions(thread_id,split_id,input_hash,question_hash,requested_model,returned_model,probability,computed_at)
        SELECT thread_id,split_id,input_hash,question_hash,requested_model,returned_model,probability,computed_at
        FROM split_predictions WHERE thread_id=?1 AND split_id=?2 ON CONFLICT(thread_id,split_id) DO UPDATE SET
        input_hash=excluded.input_hash,question_hash=excluded.question_hash,requested_model=excluded.requested_model,
        returned_model=excluded.returned_model,probability=excluded.probability,computed_at=excluded.computed_at",
        rusqlite::params![thread2.thread_id, split.to_string()]).unwrap();
    let after = rules_list_with_versions(&conn, thread2, true).unwrap();
    assert_eq!(after.resolutions, upgraded.resolutions);
    assert_eq!(after.question_versions[&split], 1);
    assert_eq!(after.question_versions[&snapshot.definitions[1].id], 2);
    assert!(due_threads(&conn, 14, 10).unwrap().is_empty());
    assert_eq!(dispatch_status(&conn, 14).unwrap().requests_started, 2);
    conn.execute_batch("DROP TRIGGER split_predictions_legacy_question_version")
        .unwrap();
    let missing = rules_list_with_versions(&conn, thread2, true).unwrap();
    assert_eq!(missing.resolutions, after.resolutions);
    assert!(missing.question_versions.is_empty());
    assert!(prediction_version::ensure_installed(&conn).is_err());
    conn.execute_batch(
        "CREATE TRIGGER split_predictions_legacy_question_version
        AFTER UPDATE ON split_predictions BEGIN SELECT 1; END",
    )
    .unwrap();
    assert!(
        rules_list_with_versions(&conn, thread2, true)
            .unwrap()
            .question_versions
            .is_empty()
    );
    assert!(prediction_version::ensure_installed(&conn).is_err());
}

#[test]
fn split_provider_cooldown_defers_an_already_claimed_job_without_charging_it() {
    let (mut conn, snapshot) = fixture();
    let first = lease(&mut conn, &snapshot, 1, 10);
    let waiting = lease(&mut conn, &snapshot, 2, 10);
    reserved(write(&mut conn, |tx| {
        reserve_request(tx, &first.lease, "1970-01-01", 10)
    }));
    assert!(write(&mut conn, |tx| fail(
        tx,
        &first.lease,
        FailureKind::RateLimited,
        Some(30),
        11
    )));
    assert!(!lease_is_current(&conn, &waiting.lease, 12).unwrap());
    assert_eq!(
        write(&mut conn, |tx| reserve_request(
            tx,
            &waiting.lease,
            "1970-01-01",
            12
        )),
        RequestReservation::ProviderDeferred { retry_at: 30 }
    );
    assert_eq!(dispatch_status(&conn, 12).unwrap().requests_started, 1);
    let resumed = lease(&mut conn, &snapshot, 2, 30);
    assert_eq!(resumed.attempt, 1);
    assert_eq!(
        reserved(write(&mut conn, |tx| reserve_request(
            tx,
            &resumed.lease,
            "1970-01-01",
            30
        )))
        .requests_started,
        2
    );
}

#[test]
fn split_retry_releases_expired_lease_but_never_cancels_live_dispatch() {
    let (mut conn, snapshot) = fixture();
    let claimed = lease(&mut conn, &snapshot, 1, 10);
    reserved(write(&mut conn, |tx| {
        reserve_request(tx, &claimed.lease, "2026-11-13", 10)
    }));
    let before = dump(&conn);
    assert_eq!(
        write(&mut conn, |tx| retry(tx, Some(&claimed.lease.thread), 54)),
        0
    );
    assert_eq!(dump(&conn), before);
    assert_eq!(
        write(&mut conn, |tx| retry(tx, Some(&claimed.lease.thread), 55)),
        1
    );
    assert!(!write(&mut conn, |tx| complete(
        tx,
        &claimed.lease,
        &answers(&snapshot),
        55
    )));
    let fresh = lease(&mut conn, &snapshot, 1, 56);
    assert_eq!(fresh.attempt, 1);
    assert_ne!(fresh.lease.lease_id, claimed.lease.lease_id);
    assert_eq!(
        conn.query_row("SELECT requests_started FROM split_budget", [], |row| row
            .get::<_, i64>(
            0
        ))
        .unwrap(),
        1
    );
}

#[test]
fn split_increased_request_limit_resumes_budget_pause_without_resetting_attempts() {
    check_resuming_budget_pause(3);
}

#[test]
fn split_unlimited_requests_resume_budget_pause_without_resetting_attempts() {
    check_resuming_budget_pause(0);
}

fn check_resuming_budget_pause(new_limit: u32) {
    let (mut conn, mut snapshot) = fixture();
    for attempt in 1..=2 {
        let now = attempt * 10;
        let claimed = lease(&mut conn, &snapshot, 1, now);
        reserved(write(&mut conn, |tx| {
            reserve_request(tx, &claimed.lease, "2026-11-13", now)
        }));
        write(&mut conn, |tx| {
            fail(
                tx,
                &claimed.lease,
                FailureKind::Transient,
                Some(now + 10),
                now + 1,
            )
        });
    }
    let third = lease(&mut conn, &snapshot, 1, 30);
    assert!(matches!(
        write(&mut conn, |tx| reserve_request(
            tx,
            &third.lease,
            "2026-11-13",
            30
        )),
        RequestReservation::BudgetPaused { .. }
    ));
    snapshot.daily_request_limit = new_limit;
    snapshot.revision = ConfigRevision::from_bytes(b"raise-request-limit");
    let change = write(&mut conn, |tx| begin_reconcile(tx, &snapshot));
    assert!(
        change.ready_to_finish,
        "changing only the cap must skip the mailbox scan"
    );
    assert!(write(&mut conn, |tx| finish_reconcile(tx, &change.token)).is_some());
    assert!(
        due_threads(&conn, 31, 100)
            .unwrap()
            .iter()
            .any(|thread| thread.thread_id == 1),
        "increased request limit must release the persisted pause"
    );
    let resumed = lease(&mut conn, &snapshot, 1, 31);
    assert_eq!(resumed.attempt, 3);
    assert_eq!(
        reserved(write(&mut conn, |tx| reserve_request(
            tx,
            &resumed.lease,
            "2026-11-13",
            31
        )))
        .requests_started,
        3
    );
}

#[test]
fn split_third_reserved_lease_crash_reopens_as_error_and_explicit_retry_recovers() {
    let (dir, mut conn, mut snapshot) = persisted_fixture();
    snapshot.daily_request_limit = 10;
    snapshot.revision = ConfigRevision::from_bytes(b"third-crash-budget");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    for attempt in 1..=3 {
        let now = attempt * 10;
        let claimed = lease(&mut conn, &snapshot, 1, now);
        reserved(write(&mut conn, |tx| {
            reserve_request(tx, &claimed.lease, "2026-11-13", now)
        }));
        if attempt < 3 {
            write(&mut conn, |tx| {
                fail(
                    tx,
                    &claimed.lease,
                    FailureKind::Transient,
                    Some(now + 10),
                    now + 1,
                )
            });
        }
    }
    drop(conn);
    let mut conn = crate::store::Store::open(&dir.path().join("db"))
        .unwrap()
        .into_connection();
    assert!(
        due_threads(&conn, 75, 100)
            .unwrap()
            .iter()
            .any(|thread| thread.thread_id == 1),
        "expired third lease must be reclaimed"
    );
    let input = prepared(&conn, 1);
    assert!(
        write(&mut conn, |tx| claim(
            tx,
            &input,
            &evaluation(&snapshot, &input),
            75
        ))
        .is_none()
    );
    assert_eq!(
        conn.query_row(
            "SELECT state,lease_id,attempts FROM split_jobs WHERE thread_id=1",
            [],
            |row| Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, i64>(2)?
            ))
        )
        .unwrap(),
        ("error".into(), None, 3)
    );
    assert!(
        !due_threads(&conn, 76, 100)
            .unwrap()
            .iter()
            .any(|thread| thread.thread_id == 1)
    );
    assert_eq!(write(&mut conn, |tx| retry(tx, Some(&input.thread), 76)), 1);
    assert_eq!(lease(&mut conn, &snapshot, 1, 76).attempt, 1);
    assert_eq!(
        conn.query_row("SELECT requests_started FROM split_budget", [], |row| row
            .get::<_, i64>(
            0
        ))
        .unwrap(),
        3
    );
}

#[test]
fn split_s06_reused_thread_row_rejects_old_lease_and_old_reference() {
    let (mut conn, snapshot) = fixture();
    let claimed = lease(&mut conn, &snapshot, 1, 10);
    let old = claimed.lease.thread.clone();
    conn.execute("DELETE FROM threads WHERE id=1", []).unwrap();
    seed(&conn, 1, 1);
    write(&mut conn, |tx| mark_dirty(tx, &[1], DirtyReason::Semantic));
    assert_ne!(
        thread_ref(&conn, 1).unwrap().unwrap().incarnation,
        old.incarnation
    );
    assert!(!write(&mut conn, |tx| complete(
        tx,
        &claimed.lease,
        &answers(&snapshot),
        11
    )));
    let mut req = request(&conn, &snapshot, &[1]);
    req.threads = vec![old];
    let tx = conn.transaction().unwrap();
    assert!(matches!(
        route(&tx, &req, 12),
        Err(SplitStoreError::Conflict)
    ));
}

#[test]
fn split_s08_dirty_withdraws_automatic_removal_before_preparation_and_cas_rejects() {
    let (mut conn, snapshot) = fixture();
    let claimed = lease(&mut conn, &snapshot, 1, 10);
    write(&mut conn, |tx| {
        reserve_request(tx, &claimed.lease, "2026-11-13", 10)
    });
    assert!(write(&mut conn, |tx| complete(
        tx,
        &claimed.lease,
        &answers(&snapshot),
        11
    )));
    assert_eq!(
        conn.query_row(
            "SELECT min(removal_safe) FROM split_memberships WHERE thread_id=1",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    write(&mut conn, |tx| mark_dirty(tx, &[1], DirtyReason::Semantic));
    assert!(kinds(&conn, 1).values().all(|v| v == "pending"));
    assert_eq!(
        conn.query_row(
            "SELECT max(removal_safe) FROM split_memberships WHERE thread_id=1",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert!(!write(&mut conn, |tx| complete(
        tx,
        &claimed.lease,
        &answers(&snapshot),
        12
    )));
    let input = prepared(&conn, 1);
    write(&mut conn, |tx| prepare(tx, &input));
    assert!(
        kinds(&conn, 1).values().all(|v| v == "included"),
        "unchanged canonical input reuses cache"
    );
}

#[test]
fn split_s08_metadata_only_and_archive_reproject_without_semantic_invalidation() {
    let (mut conn, snapshot) = fixture();
    let claimed = lease(&mut conn, &snapshot, 1, 10);
    write(&mut conn, |tx| {
        reserve_request(tx, &claimed.lease, "2026-11-13", 10)
    });
    write(&mut conn, |tx| {
        complete(tx, &claimed.lease, &answers(&snapshot), 11)
    });
    let input = prepared(&conn, 1);
    write(&mut conn, |tx| {
        mark_dirty(tx, &[1], DirtyReason::LocalFilter)
    });
    assert_eq!(
        prepared(&conn, 1).expected_dirty_revision,
        input.expected_dirty_revision
    );
    conn.execute("DELETE FROM message_folders WHERE message_id=1", [])
        .unwrap();
    write(&mut conn, |tx| {
        mark_dirty(tx, &[1], DirtyReason::Eligibility)
    });
    assert!(kinds(&conn, 1).values().all(|v| v == "excluded"));
    conn.execute("INSERT INTO message_folders VALUES(1,1)", [])
        .unwrap();
    write(&mut conn, |tx| {
        mark_dirty(tx, &[1], DirtyReason::Eligibility)
    });
    assert!(kinds(&conn, 1).values().all(|v| v == "included"));
}

#[test]
fn split_w04_expired_lease_gets_new_token_and_keeps_reservation() {
    let (dir, mut conn, snapshot) = persisted_fixture();
    let first = lease(&mut conn, &snapshot, 1, 10);
    let budget = write(&mut conn, |tx| {
        reserve_request(tx, &first.lease, "2026-11-13", 10)
    });
    assert_eq!(reserved(budget).requests_started, 1);
    drop(conn);
    let mut conn = crate::store::Store::open(&dir.path().join("db"))
        .unwrap()
        .into_connection();
    assert_eq!(
        conn.query_row(
            "SELECT requests_started FROM split_budget WHERE utc_day='1970-01-01'",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    let tx = conn.transaction().unwrap();
    assert!(matches!(
        reserve_request(&tx, &first.lease, "2026-11-13", 11),
        Err(SplitStoreError::AlreadyReserved)
    ));
    tx.commit().unwrap();
    let next = lease(&mut conn, &snapshot, 1, 56);
    assert_ne!(next.lease.lease_id, first.lease.lease_id);
    assert_eq!(next.attempt, 2);
    assert_eq!(
        conn.query_row(
            "SELECT requests_started FROM split_budget WHERE utc_day='1970-01-01'",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    assert!(!write(&mut conn, |tx| complete(
        tx,
        &first.lease,
        &answers(&snapshot),
        57
    )));
}

#[test]
fn split_w06_budget_persists_and_clock_rollback_cannot_evade_cap() {
    let (dir, mut conn, snapshot) = persisted_fixture();
    let day: i64 = conn
        .query_row("SELECT unixepoch('2026-11-13')", [], |r| r.get(0))
        .unwrap();
    let first = lease(&mut conn, &snapshot, 1, day + 10);
    write(&mut conn, |tx| {
        reserve_request(tx, &first.lease, "2026-11-13", day + 10)
    });
    write(&mut conn, |tx| {
        fail(
            tx,
            &first.lease,
            FailureKind::Transient,
            Some(day + 12),
            day + 11,
        )
    });
    let second = lease(&mut conn, &snapshot, 1, day + 12);
    assert_eq!(
        reserved(write(&mut conn, |tx| reserve_request(
            tx,
            &second.lease,
            "2026-11-12",
            day + 12
        )))
        .requests_started,
        2
    );
    write(&mut conn, |tx| {
        fail(
            tx,
            &second.lease,
            FailureKind::Transient,
            Some(day + 20),
            day + 13,
        )
    });
    let third = lease(&mut conn, &snapshot, 1, day + 20);
    assert_eq!(
        write(&mut conn, |tx| reserve_request(
            tx,
            &third.lease,
            "2026-11-13",
            day + 20
        )),
        RequestReservation::BudgetPaused {
            retry_at: day + 86400
        }
    );
    assert_eq!(
        conn.query_row(
            "SELECT state,lease_id,attempts FROM split_jobs WHERE thread_id=1",
            [],
            |r| Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, i64>(2)?
            ))
        )
        .unwrap(),
        ("budget_paused".into(), None, 2)
    );
    drop(conn);
    let mut conn = crate::store::Store::open(&dir.path().join("db"))
        .unwrap()
        .into_connection();
    assert_eq!(
        conn.query_row(
            "SELECT requests_started FROM split_budget WHERE utc_day='2026-11-13'",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
    assert!(
        !due_threads(&conn, day + 86399, 100)
            .unwrap()
            .iter()
            .any(|t| t.thread_id == 1)
    );
    assert!(
        !due_threads(&conn, day - 86400, 100)
            .unwrap()
            .iter()
            .any(|t| t.thread_id == 1)
    );
    let recovered = lease(&mut conn, &snapshot, 1, day + 86400);
    assert_eq!(
        reserved(write(&mut conn, |tx| reserve_request(
            tx,
            &recovered.lease,
            "2026-11-14",
            day + 86400
        )))
        .requests_started,
        1
    );
}

#[test]
fn split_expired_failures_cannot_pause_or_change_any_state() {
    let (mut conn, snapshot) = fixture();
    let claimed = lease(&mut conn, &snapshot, 1, 10);
    write(&mut conn, |tx| {
        reserve_request(tx, &claimed.lease, "2026-11-13", 10)
    });
    let before = dump(&conn);
    for kind in [
        FailureKind::AuthFailed,
        FailureKind::ModelMismatch,
        FailureKind::Transient,
    ] {
        assert!(!write(&mut conn, |tx| fail(
            tx,
            &claimed.lease,
            kind,
            Some(100),
            claimed.lease_until
        )));
        assert_eq!(dump(&conn), before);
    }
}

#[test]
fn split_success_on_third_attempt_does_not_starve_the_next_question_batch() {
    let (mut conn, mut snapshot) = fixture();
    snapshot.daily_request_limit = 10;
    snapshot.revision = ConfigRevision::from_bytes(b"larger-budget");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    let input = prepared(&conn, 1);
    write(&mut conn, |tx| prepare(tx, &input));
    let mut first = evaluation(&snapshot, &input);
    first
        .questions
        .retain(|key, _| *key == snapshot.definitions[0].id.question_id());
    for attempt in 1..=3 {
        let now = 10 * attempt;
        let claimed = write(&mut conn, |tx| claim(tx, &input, &first, now)).unwrap();
        assert_eq!(i64::from(claimed.attempt), attempt);
        reserved(write(&mut conn, |tx| {
            reserve_request(tx, &claimed.lease, "2026-11-13", now)
        }));
        if attempt < 3 {
            write(&mut conn, |tx| {
                fail(
                    tx,
                    &claimed.lease,
                    FailureKind::Transient,
                    Some(now + 10),
                    now + 1,
                )
            });
        } else {
            let mut batch = answers(&snapshot);
            batch
                .answers
                .retain(|id, _| *id == snapshot.definitions[0].id);
            assert!(write(&mut conn, |tx| complete(
                tx,
                &claimed.lease,
                &batch,
                now + 1
            )));
        }
    }
    assert!(
        due_threads(&conn, 40, 100)
            .unwrap()
            .iter()
            .any(|t| t.thread_id == 1)
    );
    let claimed = write(&mut conn, |tx| {
        claim(tx, &input, &evaluation(&snapshot, &input), 40)
    })
    .unwrap();
    assert_eq!(claimed.attempt, 1);
    assert_eq!(
        claimed
            .lease
            .question_hashes
            .keys()
            .copied()
            .collect::<Vec<_>>(),
        vec![snapshot.definitions[1].id]
    );
    assert_eq!(
        conn.query_row("SELECT requests_started FROM split_budget", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        3
    );
}

#[test]
fn split_changed_question_recovers_exhausted_batch_without_refunding_budget() {
    let (mut conn, mut snapshot) = fixture();
    snapshot.daily_request_limit = 10;
    snapshot.revision = ConfigRevision::from_bytes(b"allow-three");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    for attempt in 1..=3 {
        let now = 10 * attempt;
        let claimed = lease(&mut conn, &snapshot, 1, now);
        reserved(write(&mut conn, |tx| {
            reserve_request(tx, &claimed.lease, "2026-11-13", now)
        }));
        write(&mut conn, |tx| {
            fail(
                tx,
                &claimed.lease,
                FailureKind::Transient,
                Some(now + 10),
                now + 1,
            )
        });
    }
    assert!(
        !due_threads(&conn, 40, 100)
            .unwrap()
            .iter()
            .any(|t| t.thread_id == 1)
    );
    snapshot.definitions[0].question = "Is payment overdue?".into();
    snapshot.revision = ConfigRevision::from_bytes(b"new-question");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    assert!(
        due_threads(&conn, 40, 100)
            .unwrap()
            .iter()
            .any(|t| t.thread_id == 1)
    );
    assert_eq!(lease(&mut conn, &snapshot, 1, 40).attempt, 1);
    assert_eq!(
        conn.query_row("SELECT requests_started FROM split_budget", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        3
    );
}

#[test]
fn split_reservation_rejects_the_exact_lease_expiry_without_charging() {
    let (mut conn, snapshot) = fixture();
    let claimed = lease(&mut conn, &snapshot, 1, 10);
    let before = dump(&conn);
    let tx = conn.transaction().unwrap();
    assert!(matches!(
        reserve_request(&tx, &claimed.lease, "2026-11-13", claimed.lease_until),
        Err(SplitStoreError::StaleLease)
    ));
    tx.commit().unwrap();
    assert_eq!(dump(&conn), before);
}

#[test]
fn split_w01_generation_and_dirty_revision_prevent_stale_prepare_and_completion() {
    let (mut conn, mut snapshot) = fixture();
    let old_input = prepared(&conn, 1);
    let claimed = lease(&mut conn, &snapshot, 1, 10);
    write(&mut conn, |tx| mark_dirty(tx, &[1], DirtyReason::Semantic));
    assert!(!write(&mut conn, |tx| prepare(tx, &old_input)));
    snapshot.enabled = false;
    snapshot.revision = ConfigRevision::from_bytes(b"off");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    assert!(!write(&mut conn, |tx| complete(
        tx,
        &claimed.lease,
        &answers(&snapshot),
        11
    )));
}
