use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Notify;

use super::{CONFIG, TestDaemon, definition};
use crate::auth::jev_key::{FileJevKeyStore, JevApiKey, JevKeyStore};
use crate::daemon::DaemonClient;
use crate::daemon::SplitCredentialVerifier;
use crate::ops::{op, splits::*};
use crate::paths::Paths;
use crate::provider::mock::MockProvider;
use crate::splits::jev::{JevError, JevErrorKind};
use crate::splits::{
    ConfigRevision, CredentialRef, ResolutionKind, RuleDecision, SplitId, ThreadRef,
};
use crate::store::{Store, splits};
use crate::test_support::{daemon_context, mock_factory};

pub(super) async fn published(client: &DaemonClient) -> SplitListResponse {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let listed = client
                .call::<op::SplitList>(&SplitListRequest::default())
                .await
                .unwrap();
            if listed.feature_state == SplitFeatureState::Ready {
                return listed;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the real store publishes its counts")
}

fn configure(paths: &Paths, first: SplitId, overlap: SplitId) {
    crate::paths::create_private_dir(&paths.config_dir).unwrap();
    let credential = CredentialRef::new();
    FileJevKeyStore::new(&paths.data_dir)
        .put(&credential, &JevApiKey::new("synthetic-local-key").unwrap())
        .unwrap();
    let text = format!(
        "{CONFIG}
[split_inboxes]
enabled=true
accounts=['owner@example.test']
[split_inboxes.setup]
setup_version=1
credential_backend='file'
credential_ref='{credential}'
[[split_inboxes.splits]]
id='{first}'
name='Senders'
question=''
filter='from:<sender@example.com>'
[[split_inboxes.splits]]
id='{overlap}'
name='Unread'
question=''
filter='is:unread'
"
    );
    std::fs::write(paths.config_file(), text).unwrap();
    let config = crate::config::load(&paths.config_file()).unwrap();
    crate::splits::hosted_consent::record_fixture_consent(paths, &config.split_inboxes).unwrap();
}

fn seed_selected(paths: &Paths) -> (MockProvider, i64) {
    let config = crate::config::load(&paths.config_file()).unwrap();
    let provider = MockProvider::new();
    let now = crate::auth::unix_now();
    let message = crate::provider::mock::envelope("m1", "selected", (now - 60) * 1000);
    provider.seed(message.clone());
    let mut store = Store::open(&paths.db_file()).unwrap();
    let account = store.sync_accounts_from_config(&config).unwrap()[0];
    let mut batch = crate::sync::batch::Batch::new(account);
    batch.folders = Some(provider.with(|mailbox| mailbox.folders.clone()));
    batch.upserts.push(message);
    store.apply(&batch, now).unwrap();
    let thread_id = store
        .conn()
        .query_row(
            "SELECT id FROM threads WHERE remote_id='selected'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    (provider, thread_id)
}

struct TeachSession {
    daemon: TestDaemon,
    client: DaemonClient,
    observer: DaemonClient,
    store: Store,
    first: SplitId,
    overlap: SplitId,
}

impl TeachSession {
    async fn before_first_scan(paths: &Paths) -> (Self, SplitTeachReadRequest) {
        let first = SplitId::new();
        let overlap = SplitId::new();
        configure(paths, first, overlap);
        let (provider, thread_id) = seed_selected(paths);
        let (ctx, _urls) = daemon_context(paths);
        let ctx = ctx.with_provider_factory(mock_factory(&provider));
        let daemon = TestDaemon::start(ctx).await;
        let client = daemon.connect().await;
        let observer = daemon.connect().await;
        let initial = published(&client).await;
        let store = Store::open_reader(&paths.db_file()).unwrap();
        assert_eq!(initial.counts.splits[&first], Some(1));
        let thread = splits::thread_ref(store.conn(), thread_id)
            .unwrap()
            .expect("the published Inbox has a durable reference for its selected conversation");
        let session = Self {
            daemon,
            client,
            observer,
            store,
            first,
            overlap,
        };
        let read = session.hold_rebuild(thread, initial.revision).await;
        (session, read)
    }

    async fn hold_rebuild(
        &self,
        thread: ThreadRef,
        revision: ConfigRevision,
    ) -> SplitTeachReadRequest {
        let gate = &self.daemon.runtime.before_rebuild_scan;
        gate.armed.store(true, Ordering::SeqCst);
        let mut extra = definition();
        extra.name = "Receipts".into();
        extra.question.clear();
        extra.filter = "from:<store@example.test>".into();
        let saved = self
            .client
            .call::<op::SplitPut>(&SplitPutRequest {
                create: true,
                definition: extra,
                expected_revision: revision,
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), gate.reached.notified())
            .await
            .expect("rebuild began and is held before its first page");
        SplitTeachReadRequest {
            thread,
            expected_revision: saved.revision,
        }
    }

    async fn assert_rebuild_pending(&self) {
        let building = self
            .observer
            .call::<op::SplitList>(&SplitListRequest::default())
            .await
            .unwrap();
        assert_eq!(
            building.service_status.pause_reason,
            Some(SplitPauseReason::ReconcilePending)
        );
        assert_eq!(
            building.counts.splits.get(&self.first).copied().flatten(),
            None
        );
    }

    fn exclusion_request(
        &self,
        read: &SplitTeachReadRequest,
        current: &SplitTeachReadResponse,
    ) -> SplitTeachApplyRequest {
        SplitTeachApplyRequest {
            thread: read.thread.clone(),
            split_id: self.first,
            decision: RuleDecision::Exclude,
            learn_similar: false,
            forget_example: false,
            expected_revision: read.expected_revision.clone(),
            expected_rules_revision: current.rules.rules_revision,
            expected_epoch: current.epoch,
        }
    }

    async fn correct_and_undo(&self, read: &SplitTeachReadRequest) -> SplitTeachEpoch {
        self.assert_rebuild_pending().await;
        let before = self.client.call::<op::SplitTeachRead>(read).await.unwrap();
        assert_eq!(before.thread, read.thread);
        assert_eq!(
            before.rules.resolutions[&self.first].kind,
            ResolutionKind::Included
        );
        let change = self.exclusion_request(read, &before);
        let saved = self
            .client
            .call::<op::SplitTeachApply>(&change)
            .await
            .unwrap();
        let after = self
            .observer
            .call::<op::SplitTeachRead>(read)
            .await
            .unwrap();
        assert_eq!(
            after.rules.resolutions[&self.first].kind,
            ResolutionKind::Excluded
        );
        assert_eq!(
            after.rules.resolutions[&self.overlap].kind,
            ResolutionKind::Included
        );
        assert!(
            self.client
                .call::<op::SplitTeachApply>(&change)
                .await
                .is_err()
        );
        self.undo_correction(read, saved, after.epoch).await;
        let restored = self
            .observer
            .call::<op::SplitTeachRead>(read)
            .await
            .unwrap();
        assert_eq!(
            restored.rules.resolutions[&self.first].kind,
            ResolutionKind::Included
        );
        assert_eq!(restored.epoch, before.epoch);
        assert!(!splits::runtime(self.store.conn()).unwrap().ready);
        before.epoch
    }

    async fn undo_correction(
        &self,
        read: &SplitTeachReadRequest,
        saved: SplitRouteResponse,
        epoch: SplitTeachEpoch,
    ) {
        assert!(
            self.client
                .call::<op::SplitUndo>(&SplitUndoRequest {
                    undo_token: saved.undo_token
                })
                .await
                .is_err()
        );
        self.client
            .call::<op::SplitTeachUndo>(&SplitTeachUndoRequest {
                thread: read.thread.clone(),
                split_id: self.first,
                undo_token: saved.undo_token,
                expected_revision: read.expected_revision.clone(),
                expected_rules_revision: saved.rules_revision,
                expected_epoch: epoch,
            })
            .await
            .unwrap();
    }

    async fn read_after_publication(
        &self,
        read: &SplitTeachReadRequest,
        epoch: SplitTeachEpoch,
    ) -> SplitTeachReadResponse {
        let final_list = published(&self.observer).await;
        assert_eq!(final_list.counts.splits[&self.first], Some(1));
        assert_eq!(final_list.counts.splits[&self.overlap], Some(1));
        assert_eq!(final_list.service_status.requests_started_today, 0);
        let current = self.client.call::<op::SplitTeachRead>(read).await.unwrap();
        assert_eq!(current.epoch, epoch);
        current
    }

    async fn fence_disconnected_write(
        &self,
        read: &SplitTeachReadRequest,
        change: SplitTeachApplyRequest,
    ) {
        // A peer disconnects after admission. A credential repair fences the actor
        // while the same configuration is still published in SQLite.
        let runtime = &self.daemon.runtime;
        let gate = &runtime.before_teach_write;
        gate.armed.store(true, Ordering::SeqCst);
        let peer = self.daemon.connect().await;
        let in_flight =
            tokio::spawn(async move { peer.call::<op::SplitTeachApply>(&change).await });
        tokio::time::timeout(Duration::from_secs(3), gate.reached.notified())
            .await
            .expect("the selected correction was admitted");
        in_flight.abort();
        let _ = in_flight.await;
        let mut closing = Box::pin(runtime.fence(false));
        assert!(
            tokio::time::timeout(Duration::from_millis(75), &mut closing)
                .await
                .is_err(),
            "suspension waits for the admitted single-writer command"
        );
        gate.armed.store(false, Ordering::SeqCst);
        gate.release.notify_one();
        tokio::time::timeout(Duration::from_secs(3), closing)
            .await
            .unwrap()
            .unwrap();
        assert!(splits::runtime(self.store.conn()).unwrap().ready);
        assert!(
            self.observer
                .call::<op::SplitTeachRead>(read)
                .await
                .is_err()
        );
        assert_eq!(
            splits::rules_list(self.store.conn(), &read.thread)
                .unwrap()
                .resolutions[&self.first]
                .kind,
            ResolutionKind::Excluded
        );
    }
}

#[tokio::test]
async fn split_daemon_teaches_selected_conversation_before_any_scan_page() {
    let dir = tempfile::tempdir().unwrap();
    let (session, read) = TeachSession::before_first_scan(&Paths::all_in(dir.path())).await;
    let while_held =
        tokio::time::timeout(Duration::from_secs(5), session.correct_and_undo(&read)).await;
    let gate = &session.daemon.runtime.before_rebuild_scan;
    gate.armed.store(false, Ordering::SeqCst);
    gate.release.notify_one();
    let epoch =
        while_held.expect("read, correction, and Undo complete before the scan is released");
    let current = session.read_after_publication(&read, epoch).await;
    let change = session.exclusion_request(&read, &current);
    session.fence_disconnected_write(&read, change).await;
    session.daemon.stop().await;
}

/// A credential probe with a fixed answer: `true` accepts the key.
pub(super) struct FixedVerifier(pub(super) bool);

#[async_trait]
impl SplitCredentialVerifier for FixedVerifier {
    async fn verify(&self, _: &JevApiKey) -> Result<(), JevError> {
        if self.0 {
            Ok(())
        } else {
            Err(JevError::new(JevErrorKind::AuthFailed))
        }
    }
}

/// Splits published by a first daemon, then hosted sorting paused by an authentication
/// failure (`apply_provider_failure` writes the same latch). Returns a fresh, unserved context
/// whose credential probe answers `accepts`, the first split, the selected conversation and the
/// published revision.
async fn auth_paused(
    paths: &Paths,
    accepts: bool,
) -> (
    crate::daemon::DaemonContext,
    SplitId,
    ThreadRef,
    ConfigRevision,
) {
    let first = SplitId::new();
    configure(paths, first, SplitId::new());
    let (provider, thread_id) = seed_selected(paths);
    let (ctx, _urls) = daemon_context(paths);
    let daemon = TestDaemon::start(ctx.with_provider_factory(mock_factory(&provider))).await;
    let listed = published(&daemon.connect().await).await;
    daemon.stop().await;
    let store = Store::open(&paths.db_file()).unwrap();
    store
        .conn()
        .execute(
            "UPDATE split_runtime SET dispatch_pause='auth_failed',pause_epoch=pause_epoch+1",
            [],
        )
        .unwrap();
    let thread = splits::thread_ref(store.conn(), thread_id)
        .unwrap()
        .unwrap();
    let (mut ctx, _urls) = daemon_context(paths);
    ctx.split_verifier = Some(Arc::new(FixedVerifier(accepts)));
    (
        ctx.with_provider_factory(mock_factory(&provider)),
        first,
        thread,
        listed.revision,
    )
}

#[tokio::test]
async fn split_daemon_failed_repair_keeps_local_teaching_open() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::all_in(dir.path());
    let (ctx, first, thread, revision) = auth_paused(&paths, false).await;
    let state = ctx.splits.repair_current(&ctx, &revision).await.unwrap();
    assert_eq!(state, SplitApplyState::RepairRequired);
    let daemon = TestDaemon::start(ctx).await; // serve the context the repair left behind
    let client = daemon.connect().await;
    let read = SplitTeachReadRequest {
        thread: thread.clone(),
        expected_revision: revision.clone(),
    };
    let current = client
        .call::<op::SplitTeachRead>(&read)
        .await
        .expect("local Teach me reads after a failed repair");
    client
        .call::<op::SplitTeachApply>(&SplitTeachApplyRequest {
            thread,
            split_id: first,
            decision: RuleDecision::Exclude,
            learn_similar: false,
            forget_example: false,
            expected_revision: revision,
            expected_rules_revision: current.rules.rules_revision,
            expected_epoch: current.epoch,
        })
        .await
        .expect("local Teach me applies after a failed repair");
    let store = Store::open_reader(&paths.db_file()).unwrap();
    let leased: i64 = store
        .conn()
        .query_row(
            "SELECT count(*) FROM split_jobs WHERE state='leased'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(leased, 0, "no hosted request leaves the queue");
    let pause: String = store
        .conn()
        .query_row("SELECT dispatch_pause FROM split_runtime", [], |r| r.get(0))
        .unwrap();
    assert_eq!(pause, "auth_failed", "hosted sorting stays paused");
    daemon.stop().await;
}

#[tokio::test]
async fn split_daemon_failed_repair_write_keeps_local_teaching_open() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::all_in(dir.path());
    let (ctx, _first, _thread, revision) = auth_paused(&paths, true).await;
    ctx.splits.reconcile(&ctx).await.unwrap();
    let store = Store::open(&paths.db_file()).unwrap();
    let ready: i64 = store
        .conn()
        .query_row("SELECT ready FROM split_runtime", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ready, 1, "repair_verified needs the published runtime");
    store
        .conn()
        .execute_batch(
            "CREATE TRIGGER reject_split_repair BEFORE UPDATE OF dispatch_pause ON split_runtime
             WHEN NEW.dispatch_pause IS NULL
             BEGIN SELECT RAISE(ABORT,'synthetic repair failure'); END;",
        )
        .unwrap();
    assert!(ctx.splits.repair_current(&ctx, &revision).await.is_err());
    let pause: String = store
        .conn()
        .query_row("SELECT dispatch_pause FROM split_runtime", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        pause, "auth_failed",
        "the failed write left hosted sorting paused"
    );
    assert!(
        ctx.splits.teach_permit(&revision).await.is_ok(),
        "local Teach me stays open after a failed repair write"
    );
    ctx.splits.shutdown().await;
    ctx.sync.shutdown(Duration::from_secs(1)).await;
}

/// A credential probe that answers only after the test releases it.
#[derive(Default)]
struct HeldVerifier {
    entered: Notify,
    release: Notify,
}

#[async_trait]
impl SplitCredentialVerifier for HeldVerifier {
    async fn verify(&self, _: &JevApiKey) -> Result<(), JevError> {
        self.entered.notify_one();
        self.release.notified().await;
        Err(JevError::new(JevErrorKind::AuthFailed))
    }
}

#[tokio::test]
async fn split_daemon_repair_of_replaced_settings_probes_no_credential() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::all_in(dir.path());
    // This verifier accepts the key, so a probe would lift the pause.
    let (ctx, _first, _thread, _current) = auth_paused(&paths, true).await;
    let replaced = ConfigRevision::from_bytes(b"settings that a newer save replaced");
    let state = ctx.splits.repair_current(&ctx, &replaced).await.unwrap();
    assert_eq!(state, SplitApplyState::SavedPendingReconcile);
    let store = Store::open_reader(&paths.db_file()).unwrap();
    let pause: String = store
        .conn()
        .query_row("SELECT dispatch_pause FROM split_runtime", [], |r| r.get(0))
        .unwrap();
    assert_eq!(pause, "auth_failed", "hosted sorting stays paused");
    ctx.splits.shutdown().await;
    ctx.sync.shutdown(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn split_daemon_close_during_repair_keeps_local_teaching_closed() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::all_in(dir.path());
    let (mut ctx, _first, _thread, revision) = auth_paused(&paths, false).await;
    let held = Arc::new(HeldVerifier::default());
    ctx.split_verifier = Some(held.clone());
    // A newer control change (the gate a configuration write closes) lands while the probe waits.
    let close = async {
        held.entered.notified().await;
        ctx.splits.close_gate().await.unwrap();
        held.release.notify_one();
    };
    let (state, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(ctx.splits.repair_current(&ctx, &revision), close)
    })
    .await
    .expect("the repair ends once a newer close supersedes it");
    assert_eq!(state.unwrap(), SplitApplyState::SavedPendingReconcile);
    assert!(
        ctx.splits.teach_permit(&revision).await.is_err(),
        "the newer close keeps local Teach me closed"
    );
    let store = Store::open_reader(&paths.db_file()).unwrap();
    let pause: String = store
        .conn()
        .query_row("SELECT dispatch_pause FROM split_runtime", [], |r| r.get(0))
        .unwrap();
    assert_eq!(pause, "auth_failed", "hosted sorting stays paused");
    ctx.splits.shutdown().await;
    ctx.sync.shutdown(Duration::from_secs(1)).await;
}
