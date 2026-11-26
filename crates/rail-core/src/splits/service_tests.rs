use std::sync::atomic::Ordering;
use std::time::Duration;

use futures_util::FutureExt;

use super::jev::JevErrorKind;
use super::service_test_support::{Fixture, NOW, key, seed};
use super::{ConfigRevision, ResolutionKind, ResolutionSource};
use crate::ops::splits::SplitPauseReason;
use crate::store::splits::{DirtyReason, SplitWrite};

#[tokio::test]
async fn split_service_expires_group_undo_on_its_clock_while_routing_is_paused_and_after_restart() {
    use crate::ops::splits::{
        SplitTeachBulkApplyRequest, SplitTeachBulkItem, SplitTeachBulkReadRequest,
    };
    use crate::splits::RuleDecision;
    use crate::store::splits as repo;
    async fn save(fixture: &Fixture, now: i64) {
        let (request, admission) = fixture.read(|conn| {
            let read = repo::teach_bulk_read(
                conn,
                &SplitTeachBulkReadRequest {
                    threads: [1, 2]
                        .into_iter()
                        .map(|id| repo::thread_ref(conn, id).unwrap().unwrap())
                        .collect(),
                    split_id: fixture.snapshot.definitions[0].id,
                    expected_revision: fixture.snapshot.revision.clone(),
                },
            )
            .unwrap();
            let request = SplitTeachBulkApplyRequest {
                split_id: read.split_id,
                decision: RuleDecision::Include,
                expected_revision: read.revision,
                expected_epoch: read.epoch,
                expected_rules_revision: read.rules_revision,
                items: read
                    .rows
                    .into_iter()
                    .map(|r| SplitTeachBulkItem {
                        thread: r.thread,
                        review_token: r.review_token,
                        proposal: None,
                    })
                    .collect(),
            };
            let proof = repo::prepare_bulk_feedback(conn, &request).unwrap();
            (request, proof)
        });
        let mut commits = fixture.writer.subscribe_changes();
        fixture
            .writer
            .split_at(
                SplitWrite::TeachBulkApply {
                    request,
                    admission: Box::new(admission),
                },
                now,
            )
            .await
            .unwrap();
        commits.changed().await.unwrap();
        // Deliver the same writer notification that the daemon observer forwards.
        fixture.service.wake().await.unwrap();
    }
    async fn wait_for_erasure(fixture: &Fixture) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while fixture.scalar("SELECT count(*) FROM split_bulk_teach_undo") != 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect(
            "the service timer must erase the slot without a new client or provider notification",
        );
    }
    let mut fixture = Fixture::new(2, 100);
    fixture
        .service
        .reconcile(fixture.snapshot.clone(), None)
        .await
        .unwrap();
    save(&fixture, NOW).await;
    fixture.clock.set(NOW + 10);
    save(&fixture, NOW + 10).await;
    fixture.service.close_gate().await.unwrap();
    fixture.clock.set(NOW + 600);
    assert_eq!(
        fixture.scalar("SELECT expires_at FROM split_bulk_teach_undo"),
        NOW + 610
    );
    fixture.clock.set(NOW + 610);
    wait_for_erasure(&fixture).await;
    save(&fixture, NOW + 610).await;
    fixture.reopen_with_clock(Some(NOW + 1211)).await;
    wait_for_erasure(&fixture).await;
    assert_eq!(fixture.dispatch_counts(), (0, 0));
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_w05_bounds_concurrency_and_shares_one_daemon_handle() {
    let mut fixture = Fixture::new(6, 100);
    fixture.enable().await;
    let first = fixture.call().await;
    let second = fixture.call().await;
    let client = fixture.service.clone();
    client.wake().await.unwrap();
    fixture.no_call().await;
    assert_eq!(fixture.evaluator.maximum.load(Ordering::SeqCst), 2);
    assert!(first.complete());
    let third = fixture.call().await;
    assert_eq!(fixture.evaluator.maximum.load(Ordering::SeqCst), 2);
    drop((second, third, client));
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_w05_large_account_does_not_starve_later_account() {
    let mut fixture = Fixture::with_seed(1, 100, |conn| {
        for thread in 2..=105 {
            seed(conn, 1, thread);
        }
        seed(conn, 2, 106);
    });
    fixture.enable().await;
    let calls = (fixture.call().await, fixture.call().await);
    assert_eq!(fixture.scalar("SELECT COUNT(DISTINCT t.account_id) FROM split_jobs j JOIN threads t ON t.id=j.thread_id WHERE j.state='leased'"), 2);
    fixture.no_call().await;
    assert_eq!(fixture.evaluator.maximum.load(Ordering::SeqCst), 2);
    drop(calls);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_w03_disable_cancels_and_ack_prevents_later_starts() {
    let mut fixture = Fixture::new(3, 100);
    fixture.enable().await;
    let first = fixture.call().await;
    let second = fixture.call().await;
    let mut disabled = fixture.snapshot.clone();
    disabled.enabled = false;
    disabled.revision = ConfigRevision::from_bytes(b"disabled");
    fixture
        .service
        .reconcile(disabled, Some(key()))
        .await
        .unwrap();
    assert!(!first.complete());
    assert!(!second.complete());
    fixture.clock.set(NOW + 100);
    fixture.service.wake().await.unwrap();
    fixture.no_call().await;
    assert_eq!(fixture.evaluator.active.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.scalar("SELECT COUNT(*) FROM split_predictions"), 0);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_w03_consent_removal_cancels_old_generation_and_only_restarts_consented_work()
{
    let mut fixture = Fixture::new(2, 100);
    fixture.enable().await;
    let old = (fixture.call().await, fixture.call().await);
    fixture.snapshot.consented_accounts = vec![2];
    fixture.snapshot.revision = ConfigRevision::from_bytes(b"consent-revoked");
    fixture.enable().await;
    assert!(!old.0.complete());
    assert!(!old.1.complete());
    let permitted = fixture.call().await;
    assert_eq!(fixture.scalar("SELECT COUNT(*) FROM split_jobs j JOIN threads t ON t.id=j.thread_id WHERE j.state='leased' AND t.account_id=1"), 0);
    assert_eq!(fixture.scalar("SELECT COUNT(*) FROM split_jobs j JOIN threads t ON t.id=j.thread_id WHERE j.state='leased' AND t.account_id=2"), 1);
    fixture.clock.set(NOW + 100);
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (3, 3));
    drop(permitted);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_w08_shutdown_joins_blocked_attempts_before_writer_finishes() {
    let mut fixture = Fixture::new(5, 100);
    fixture.enable().await;
    let first = fixture.call().await;
    let second = fixture.call().await;
    fixture.shutdown().await;
    assert!(!first.complete());
    assert!(!second.complete());
}

#[tokio::test]
async fn split_service_w02_manual_move_wins_over_late_probabilities() {
    let mut fixture = Fixture::new(1, 100);
    fixture.enable().await;
    let response = fixture.call().await;
    fixture.route().await;
    let rules_revision = fixture.scalar("SELECT next_rule_revision FROM split_runtime");
    assert!(response.complete());
    fixture
        .until(|conn| {
            conn.query_row("SELECT COUNT(*) FROM split_predictions", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
                == 2
        })
        .await;
    let resolved = fixture.resolutions();
    assert_eq!(
        resolved[&fixture.snapshot.definitions[0].id].kind,
        ResolutionKind::Excluded
    );
    assert_eq!(
        resolved[&fixture.snapshot.definitions[1].id].kind,
        ResolutionKind::Included
    );
    assert_eq!(
        resolved[&fixture.snapshot.definitions[0].id].source,
        ResolutionSource::Conversation
    );
    assert_eq!(
        fixture.scalar("SELECT next_rule_revision FROM split_runtime"),
        rules_revision
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_w01_dirty_before_prepare_rejects_old_response() {
    let mut fixture = Fixture::new(1, 100);
    fixture.enable().await;
    let old = fixture.call().await;
    fixture.dirty(DirtyReason::Semantic).await;
    assert!(fixture.resolutions().values().all(|r| !r.removal_safe));
    assert!(old.complete());
    let fresh = fixture.call().await;
    assert_eq!(fixture.scalar("SELECT COUNT(*) FROM split_predictions"), 0);
    assert!(fresh.complete());
    fixture
        .until(|conn| {
            conn.query_row("SELECT COUNT(*) FROM split_predictions", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
                == 2
        })
        .await;
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_w02_manual_decision_after_reservation_blocks_first_evaluator_poll() {
    let mut fixture = Fixture::new(1, 100);
    let (reserved, release) = fixture.service.pause_before_admission(0);
    let client = fixture.service.clone();
    let snapshot = fixture.snapshot.clone();
    let reconcile = tokio::spawn(async move { client.reconcile(snapshot, Some(key())).await });
    tokio::time::timeout(Duration::from_secs(3), reserved)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fixture.dispatch_counts(), (0, 1));
    fixture.route().await;
    release.send(()).unwrap();
    reconcile.await.unwrap().unwrap();
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (0, 1));
    assert_eq!(fixture.scalar("SELECT COUNT(*) FROM split_predictions"), 0);
    let resolved = fixture.resolutions();
    assert_eq!(
        resolved[&fixture.snapshot.definitions[0].id].kind,
        ResolutionKind::Excluded
    );
    assert_eq!(
        resolved[&fixture.snapshot.definitions[1].id].kind,
        ResolutionKind::Included
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_w02_no_deferred_first_poll_after_manual_decision_between_slots() {
    let mut fixture = Fixture::new(2, 100);
    let (second_reserved, release) = fixture.service.pause_before_admission(1);
    let client = fixture.service.clone();
    let snapshot = fixture.snapshot.clone();
    let reconcile = tokio::spawn(async move { client.reconcile(snapshot, Some(key())).await });
    tokio::time::timeout(Duration::from_secs(3), second_reserved)
        .await
        .unwrap()
        .unwrap();
    let (started_before_route, reserved) = fixture.dispatch_counts();
    assert_eq!(reserved, 2);
    assert!(started_before_route <= 1);
    let earlier = if started_before_route == 1 {
        Some(fixture.call().await)
    } else {
        None
    };
    fixture.route().await;
    release.send(()).unwrap();
    reconcile.await.unwrap().unwrap();
    assert_eq!(fixture.dispatch_counts(), (started_before_route + 1, 2));
    assert!(fixture.call().await.complete());
    fixture
        .until(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM split_predictions WHERE thread_id=2",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
                == 2
        })
        .await;
    fixture.no_call().await;
    fixture.shutdown().await;
    if let Some(earlier) = earlier {
        assert!(!earlier.complete());
    }
}

#[tokio::test]
async fn split_service_immediately_ready_attempt_commits_before_reconcile_ack() {
    let mut fixture = Fixture::new(1, 100);
    fixture.evaluator.immediate.store(true, Ordering::SeqCst);
    fixture.enable().await;
    assert_eq!(fixture.dispatch_counts(), (1, 1));
    assert_eq!(fixture.scalar("SELECT COUNT(*) FROM split_predictions"), 2);
    assert_eq!(fixture.evaluator.active.load(Ordering::SeqCst), 0);
    assert_eq!(
        fixture.scalar("SELECT COUNT(*) FROM split_jobs WHERE state='leased'"),
        0
    );
    fixture.no_call().await;
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_cold_start_reuses_enabled_and_disabled_publications_behind_admission_gate() {
    for enabled in [true, false] {
        let mut fixture = Fixture::new(1, 100);
        if !enabled {
            fixture.snapshot.enabled = false;
            fixture.snapshot.setup = None;
            fixture.snapshot.consented_accounts.clear();
            fixture.snapshot.definitions.clear();
        }
        let published = fixture
            .service
            .reconcile(fixture.snapshot.clone(), None)
            .await
            .unwrap();
        assert!(published.ready);
        let publication = |conn: &rusqlite::Connection| {
            conn.query_row("SELECT rebuild_id FROM split_reconcile_state", [], |row| {
                row.get::<_, String>(0)
            })
            .unwrap()
        };
        let id = fixture.read(publication);
        fixture.reopen_service().await;
        let work = fixture
            .service
            .start_reconcile_paused(fixture.snapshot.clone(), Some(key()))
            .await
            .unwrap();
        let epoch = work.admission_epoch();
        assert_eq!(
            fixture.read(|conn| crate::store::splits::runtime(conn).unwrap()),
            published
        );
        assert_eq!(fixture.read(publication), id);
        assert_eq!(work.finish().await.unwrap(), published);
        fixture.no_call().await;
        assert_eq!(fixture.dispatch_counts(), (0, 0));
        fixture.service.resume_reconcile(epoch).await.unwrap();
        if enabled {
            let call = fixture.call().await;
            assert_eq!(fixture.dispatch_counts(), (1, 1));
            assert!(call.complete());
        } else {
            fixture.no_call().await;
        }
        fixture.shutdown().await;
    }
}

#[tokio::test]
async fn split_service_w04_restart_reclaims_fresh_lease_without_refund() {
    let mut fixture = Fixture::new(1, 100);
    fixture.enable().await;
    let old = fixture.call().await;
    let old_lease: String = fixture.read(|conn| {
        conn.query_row("SELECT lease_id FROM split_jobs", [], |r| r.get(0))
            .unwrap()
    });
    fixture.restart_service().await;
    assert!(!old.complete());
    fixture.service.wake().await.unwrap();
    fixture.no_call().await;
    assert_eq!(
        fixture.scalar("SELECT SUM(requests_started) FROM split_budget"),
        1
    );
    fixture.clock.set(NOW + 44);
    fixture.no_call().await;
    fixture.clock.set(NOW + 45);
    fixture.service.wake().await.unwrap();
    let fresh = fixture.call().await;
    let new_lease: String = fixture.read(|conn| {
        conn.query_row("SELECT lease_id FROM split_jobs", [], |r| r.get(0))
            .unwrap()
    });
    assert_ne!(old_lease, new_lease);
    assert_eq!(
        fixture.scalar("SELECT SUM(requests_started) FROM split_budget"),
        2
    );
    drop(fresh);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_unlimited_requests_resume_at_one_hundred_and_remain_counted() {
    let mut fixture = Fixture::with_seed(1, 100, |conn| {
        conn.execute(
            "INSERT INTO split_budget VALUES(date(?1,'unixepoch'),100)",
            [NOW],
        )
        .unwrap();
    });
    fixture.enable().await;
    fixture
        .status_until(|s| s.pause_reason == Some(SplitPauseReason::BudgetPaused))
        .await;
    fixture.snapshot.daily_request_limit = 0;
    fixture.snapshot.revision = ConfigRevision::from_bytes(b"unlimited");
    fixture.enable().await;
    assert!(fixture.call().await.complete());
    fixture
        .status_until(|s| {
            s.requests_started_today == 101 && s.pending_count == 0 && s.pause_reason.is_none()
        })
        .await;
    fixture.restart_service().await;
    fixture
        .status_until(|s| s.requests_started_today == 101 && s.pause_reason.is_none())
        .await;
    fixture.no_call().await;
    fixture.snapshot.daily_request_limit = 100;
    fixture.snapshot.revision = ConfigRevision::from_bytes(b"restore-finite-cap");
    fixture.enable().await;
    fixture
        .status_until(|s| {
            s.requests_started_today == 101
                && s.pause_reason == Some(SplitPauseReason::BudgetPaused)
        })
        .await;
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_w06_budget_retry_restart_and_clock_rollback_keep_accounting() {
    let mut fixture = Fixture::new(3, 2);
    fixture.enable().await;
    let first = fixture.call().await;
    let second = fixture.call().await;
    assert!(first.complete());
    assert!(second.complete());
    fixture
        .status_until(|s| s.pause_reason == Some(SplitPauseReason::BudgetPaused))
        .await;
    fixture
        .writer
        .split_at(SplitWrite::Retry { thread: None }, NOW)
        .await
        .unwrap();
    fixture.clock.set(NOW - 86400);
    fixture.restart_service().await;
    fixture.service.wake().await.unwrap();
    fixture.no_call().await;
    assert_eq!(
        fixture.scalar("SELECT SUM(requests_started) FROM split_budget"),
        2
    );
    fixture.clock.set((NOW.div_euclid(86400) + 1) * 86400);
    fixture.service.wake().await.unwrap();
    let next = fixture.call().await;
    assert_eq!(
        fixture.scalar("SELECT SUM(requests_started) FROM split_budget"),
        3
    );
    drop(next);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_w07_metadata_refresh_reuses_semantic_probability() {
    let mut fixture = Fixture::new(1, 100);
    fixture.enable().await;
    assert!(fixture.call().await.complete());
    fixture
        .until(|conn| {
            conn.query_row("SELECT COUNT(*) FROM split_predictions", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
                == 2
        })
        .await;
    fixture.dirty(DirtyReason::LocalFilter).await;
    fixture.service.wake().await.unwrap();
    assert_eq!(
        fixture.scalar("SELECT SUM(requests_started) FROM split_budget"),
        1
    );
    fixture.no_call().await;
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_retries_are_finite_with_two_then_eight_second_backoff() {
    let mut fixture = Fixture::new(1, 100);
    fixture.enable().await;
    assert!(fixture.call().await.fail(JevErrorKind::Timeout));
    fixture
        .status_until(|s| s.next_retry_at == Some(NOW + 2))
        .await;
    fixture.clock.set(NOW + 1);
    fixture.service.wake().await.unwrap();
    fixture.no_call().await;
    fixture.clock.set(NOW + 2);
    fixture.service.wake().await.unwrap();
    assert!(fixture.call().await.fail(JevErrorKind::Unavailable));
    fixture
        .status_until(|s| s.next_retry_at == Some(NOW + 10))
        .await;
    fixture.clock.set(NOW + 10);
    fixture.service.wake().await.unwrap();
    assert!(fixture.call().await.fail(JevErrorKind::Timeout));
    fixture
        .status_until(|s| s.error_count == 1 && s.next_retry_at.is_none())
        .await;
    fixture.clock.set(NOW + 86400);
    fixture.service.wake().await.unwrap();
    fixture.no_call().await;
    assert_eq!(fixture.evaluator.started.load(Ordering::SeqCst), 3);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_outage_allows_one_recovery_call_across_accounts_and_restart() {
    let mut fixture = Fixture::new(12, 0);
    fixture.enable().await;
    let first = fixture.call().await;
    let already_sent = fixture.call().await;
    assert!(first.fail(JevErrorKind::Transport));
    fixture
        .status_until(|status| {
            status.pause_reason == Some(SplitPauseReason::ProviderUnavailable)
                && status.next_retry_at == Some(NOW + 2)
        })
        .await;
    assert!(already_sent.complete());
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (2, 2));

    fixture.route().await;
    fixture.restart_service().await;
    fixture.no_call().await;
    fixture.clock.set(NOW + 2);
    let probe = fixture.call().await;
    fixture.no_call().await;
    fixture
        .status_until(|status| {
            status.pause_reason == Some(SplitPauseReason::ProviderUnavailable)
                && status.next_retry_at.is_none()
        })
        .await;
    assert!(probe.fail(JevErrorKind::Unavailable));
    fixture.service.wake().await.unwrap();
    fixture.clock.set(NOW + 9);
    fixture.no_call().await;
    fixture.clock.set(NOW + 10);
    let recovered = fixture.call().await;
    fixture.no_call().await;
    assert!(recovered.complete());
    let resumed = (fixture.call().await, fixture.call().await);
    assert_eq!(fixture.dispatch_counts(), (6, 6));
    assert_eq!(fixture.evaluator.maximum.load(Ordering::SeqCst), 2);
    assert_eq!(
        fixture.scalar("SELECT count(*) FROM split_provider_recovery"),
        0
    );
    drop(resumed);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_outage_probe_preserves_an_overlapping_server_deadline() {
    let mut fixture = Fixture::new(8, 0);
    fixture.enable().await;
    let first = fixture.call().await;
    let older = fixture.call().await;
    assert!(first.fail(JevErrorKind::Transport));
    fixture
        .status_until(|s| s.next_retry_at == Some(NOW + 2))
        .await;
    fixture.clock.set(NOW + 2);
    let probe = fixture.call().await;
    assert!(older.fail_after(JevErrorKind::Unavailable, Duration::from_secs(90)));
    fixture
        .status_until(|s| s.next_retry_at == Some(NOW + 92))
        .await;
    assert!(probe.complete());
    fixture.no_call().await;
    fixture.clock.set(NOW + 91);
    fixture.no_call().await;
    fixture.clock.set(NOW + 92);
    let next = fixture.call().await;
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (4, 4));
    assert!(next.complete());
    let resumed = (fixture.call().await, fixture.call().await);
    drop(resumed);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_outage_caps_backoff_and_recovers_an_interrupted_probe() {
    let mut fixture = Fixture::new(24, 0);
    fixture.enable().await;
    let first = fixture.call().await;
    let sibling = fixture.call().await;
    assert!(first.fail(JevErrorKind::Timeout));
    assert!(sibling.fail(JevErrorKind::Timeout));
    let mut now = NOW;
    for delay in [2, 8, 32, 128, 300, 300] {
        let deadline = now + delay;
        fixture
            .status_until(|s| s.next_retry_at == Some(deadline))
            .await;
        fixture.clock.set(deadline - 1);
        fixture.no_call().await;
        fixture.clock.set(deadline);
        let probe = fixture.call().await;
        fixture.no_call().await;
        assert!(probe.fail(JevErrorKind::Unavailable));
        now = deadline;
    }
    fixture
        .status_until(|s| s.next_retry_at == Some(now + 300))
        .await;
    fixture.clock.set(now + 300);
    let interrupted = fixture.call().await;
    fixture.restart_service().await;
    assert!(!interrupted.complete());
    fixture.clock.set(now + 344);
    fixture.no_call().await;
    fixture.clock.set(now + 345);
    let replacement = fixture.call().await;
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (10, 10));
    assert_eq!(
        fixture.scalar("SELECT count(*) FROM split_provider_recovery"),
        1
    );
    assert!(replacement.complete());
    let resumed = (fixture.call().await, fixture.call().await);
    assert_eq!(
        fixture.scalar("SELECT count(*) FROM split_provider_recovery"),
        0
    );
    drop(resumed);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_provider_retry_after_holds_other_threads_across_restart() {
    let mut fixture = Fixture::new(4, 0);
    fixture.enable().await;
    let first = fixture.call().await;
    let second = fixture.call().await;
    assert!(first.rate_limited(Duration::from_secs(9)));
    fixture
        .status_until(|s| {
            s.pause_reason == Some(SplitPauseReason::RateLimited)
                && s.next_retry_at == Some(NOW + 9)
        })
        .await;
    assert!(second.rate_limited(Duration::from_secs(4)));
    fixture
        .until(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM split_jobs WHERE state='retry'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
                == 2
        })
        .await;
    fixture.restart_service().await;
    fixture.clock.set(NOW + 8);
    fixture.no_call().await;
    assert_eq!(
        fixture.scalar("SELECT SUM(requests_started) FROM split_budget"),
        2
    );
    fixture.clock.set(NOW + 9);
    fixture.service.wake().await.unwrap();
    let resumed = fixture.call().await;
    assert!(resumed.complete());
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_retry_after_is_capped_and_never_shortens_backoff() {
    let mut fixture = Fixture::new(1, 100);
    fixture.enable().await;
    assert!(
        fixture
            .call()
            .await
            .rate_limited(Duration::from_secs(2 * 86400))
    );
    fixture
        .status_until(|status| status.next_retry_at == Some(NOW + 86400))
        .await;
    fixture.clock.set(NOW + 86399);
    fixture.no_call().await;
    fixture.clock.set(NOW + 86400);
    fixture.service.wake().await.unwrap();
    assert!(fixture.call().await.rate_limited(Duration::from_secs(1)));
    fixture
        .status_until(|status| status.next_retry_at == Some(NOW + 86408))
        .await;
    fixture.clock.set(NOW + 86407);
    fixture.no_call().await;
    fixture.clock.set(NOW + 86408);
    fixture.service.wake().await.unwrap();
    let last = fixture.call().await;
    assert_eq!(fixture.dispatch_counts(), (3, 3));
    drop(last);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_auth_latch_survives_same_config_restart_with_two_pending_threads() {
    let mut fixture = Fixture::new(3, 100);
    fixture.enable().await;
    let rejected = fixture.call().await;
    let other = fixture.call().await;
    assert!(rejected.fail(JevErrorKind::AuthFailed));
    fixture
        .status_until(|s| s.pause_reason == Some(SplitPauseReason::AuthFailed))
        .await;
    assert!(!other.complete());
    fixture.restart_service().await;
    fixture.clock.set(NOW + 100);
    fixture.service.wake().await.unwrap();
    fixture.no_call().await;
    assert_eq!(fixture.evaluator.started.load(Ordering::SeqCst), 2);
    assert_eq!(
        fixture.service.subscribe_status().borrow().pause_reason,
        Some(SplitPauseReason::AuthFailed)
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_j08_unconsented_and_manually_decided_work_never_dispatches() {
    let mut fixture = Fixture::new(2, 100);
    fixture.snapshot.consented_accounts = vec![1];
    fixture
        .service
        .reconcile(fixture.snapshot.clone(), None)
        .await
        .unwrap();
    fixture.route().await;
    fixture.enable().await;
    fixture.service.wake().await.unwrap();
    fixture.no_call().await;
    assert_eq!(fixture.evaluator.started.load(Ordering::SeqCst), 0);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_j08_archived_only_work_never_dispatches() {
    let mut fixture = Fixture::with_seed(2, 100, |conn| {
        conn.execute("DELETE FROM message_folders", []).unwrap();
    });
    fixture.enable().await;
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (0, 0));
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_unusable_input_is_terminal_without_charge_or_dispatch() {
    let mut fixture = Fixture::with_seed(1, 100, |conn| {
        conn.execute(
            "UPDATE messages SET date=9223372036854775807,internal_date=9223372036854775807",
            [],
        )
        .unwrap();
    });
    fixture.enable().await;
    fixture.status_until(|status| status.error_count == 1).await;
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (0, 0));
    assert!(
        fixture
            .resolutions()
            .values()
            .all(|resolution| !resolution.removal_safe)
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_published_activation_failures_report_their_specific_pause() {
    for (case, expected) in [
        (0, SplitPauseReason::SetupRequired),
        (1, SplitPauseReason::UnsupportedSetup),
        (2, SplitPauseReason::InvalidConfig),
    ] {
        let mut fixture = Fixture::new(2, 100);
        match case {
            0 => fixture.snapshot.setup = None,
            1 => fixture.snapshot.setup.as_mut().unwrap().setup_version = 2,
            _ => fixture.snapshot.consented_accounts.clear(),
        }
        fixture.enable().await;
        assert_eq!(
            fixture.service.subscribe_status().borrow().pause_reason,
            Some(expected)
        );
        fixture.no_call().await;
        assert_eq!(fixture.dispatch_counts(), (0, 0));
        fixture.shutdown().await;
    }
}

#[tokio::test]
async fn split_service_staged_reconcile_yields_writer_and_stays_closed_until_guarded_resume() {
    let mut fixture = Fixture::new(3, 100);
    let work = fixture
        .service
        .start_reconcile_paused(fixture.snapshot.clone(), Some(key()))
        .await
        .unwrap();
    let epoch = work.admission_epoch();
    assert_eq!(fixture.scalar("SELECT ready FROM split_runtime"), 0);
    fixture
        .writer
        .split_at(
            SplitWrite::MarkDirty {
                threads: vec![1],
                reason: DirtyReason::Semantic,
            },
            NOW,
        )
        .await
        .unwrap();
    assert_eq!(
        fixture.scalar("SELECT COUNT(*) FROM split_reconcile_dirty WHERE thread_id=1"),
        1
    );
    assert!(work.finish().await.unwrap().ready);
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (0, 0));
    fixture.service.resume_reconcile(epoch).await.unwrap();
    let calls = (fixture.call().await, fixture.call().await);
    assert_eq!(fixture.dispatch_counts(), (2, 2));
    drop(calls);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_close_preempts_staged_reconcile_before_pages() {
    let mut fixture = Fixture::new(3, 100);
    let work = fixture
        .service
        .start_reconcile_paused(fixture.snapshot.clone(), Some(key()))
        .await
        .unwrap();
    fixture.service.close_gate().await.unwrap();
    assert!(work.finish().await.is_err());
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (0, 0));
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_stale_staged_completion_cannot_reopen_a_newer_close() {
    let mut fixture = Fixture::new(2, 100);
    let work = fixture
        .service
        .start_reconcile_paused(fixture.snapshot.clone(), Some(key()))
        .await
        .unwrap();
    let epoch = work.admission_epoch();
    assert!(work.finish().await.unwrap().ready);
    fixture.service.close_gate().await.unwrap();
    assert!(fixture.service.resume_reconcile(epoch).await.is_err());
    fixture.no_call().await;
    assert_eq!(fixture.dispatch_counts(), (0, 0));
    fixture.enable().await;
    let calls = (fixture.call().await, fixture.call().await);
    assert_eq!(fixture.dispatch_counts(), (2, 2));
    drop(calls);
    fixture.shutdown().await;
}

#[tokio::test]
async fn split_service_dropped_staged_work_resolves_waiters_without_dispatch() {
    for start_pages in [false, true] {
        let mut fixture = Fixture::new(3, 100);
        let work = fixture
            .service
            .start_reconcile_paused(fixture.snapshot.clone(), Some(key()))
            .await
            .unwrap();
        let client = fixture.service.clone();
        let mut waiting = Box::pin(client.wake());
        assert!(waiting.as_mut().now_or_never().is_none());
        if start_pages {
            let mut finishing = Box::pin(work.finish());
            assert!(finishing.as_mut().now_or_never().is_none());
            drop(finishing);
        } else {
            drop(work);
        }
        let result = tokio::time::timeout(Duration::from_secs(3), waiting)
            .await
            .unwrap();
        assert!(result.is_ok() || result.unwrap_err().code == crate::ops::ErrorCode::Cancelled);
        fixture.no_call().await;
        assert_eq!(fixture.dispatch_counts(), (0, 0));
        fixture.enable().await;
        let calls = (fixture.call().await, fixture.call().await);
        assert_eq!(fixture.dispatch_counts(), (2, 2));
        drop(calls);
        fixture.shutdown().await;
    }
}

#[tokio::test]
async fn split_service_explicit_current_repair_is_required_after_auth_or_model_failure() {
    use crate::store::splits::{SplitWriteOutcome, repair_context};
    for (failure, pause) in [
        (JevErrorKind::AuthFailed, SplitPauseReason::AuthFailed),
        (
            JevErrorKind::ModelMismatch,
            SplitPauseReason::UnsupportedModel,
        ),
    ] {
        let mut fixture = Fixture::new(2, 100);
        fixture.enable().await;
        let rejected = fixture.call().await;
        let other = fixture.call().await;
        let stale = fixture.read(|conn| repair_context(conn).unwrap());
        assert!(rejected.fail(failure));
        fixture
            .status_until(|status| status.pause_reason == Some(pause))
            .await;
        assert!(!other.complete());
        let refused = fixture
            .writer
            .split_at(SplitWrite::RepairVerified { context: stale }, NOW)
            .await
            .unwrap();
        assert!(matches!(refused, SplitWriteOutcome::Applied(false)));
        fixture.service.resume().await.unwrap();
        fixture.no_call().await;
        assert_eq!(fixture.dispatch_counts(), (2, 2));
        let current = fixture.read(|conn| repair_context(conn).unwrap());
        let repaired = fixture
            .writer
            .split_at(SplitWrite::RepairVerified { context: current }, NOW)
            .await
            .unwrap();
        assert!(matches!(repaired, SplitWriteOutcome::Applied(true)));
        fixture.service.resume().await.unwrap();
        let repaired_attempt = fixture.call().await;
        assert_eq!(
            fixture.service.subscribe_status().borrow().pause_reason,
            None
        );
        drop(repaired_attempt);
        fixture.shutdown().await;
    }
}
