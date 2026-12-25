//! The store's writer can work on one long job, and a move can wait there for its turn. A save of
//! settings and a read for another window must not wait for them.

use std::sync::atomic::Ordering;

use super::*;
use crate::config;
use crate::ops::op::Operation;
use crate::ops::{OpError, SavedSearchPutRequest};
use crate::splits::{RuleDecision, SplitDefinition, SplitScope, ThreadRef, hosted_consent};

#[path = "split_key_question_tests.rs"]
mod key_question;
#[path = "split_learned_tests.rs"]
mod learned;
#[path = "split_overtaken_settings_tests.rs"]
mod overtaken_settings;

/// The store or the read is held during the whole wait, so this limit only bounds a failing run.
const LIMIT: Duration = Duration::from_secs(5);

/// A daemon with one published split, two conversations and two windows.
struct Session {
    _dir: tempfile::TempDir,
    paths: Paths,
    daemon: TestDaemon,
    client: DaemonClient,
    other: DaemonClient,
    split: SplitId,
    listed: SplitListResponse,
}

async fn answer<O: Operation>(
    client: &DaemonClient,
    request: &O::Request,
    what: &str,
) -> O::Response {
    match tokio::time::timeout(LIMIT, client.call::<O>(request)).await {
        Ok(answer) => answer.unwrap(),
        Err(_) => panic!("{what} must answer without waiting"),
    }
}

/// The worker stores the sender of a conversation when it prepares it, and a move of all mail of
/// a sender needs that. Both must be prepared before a test holds the store.
async fn wait_for_senders(paths: &Paths) {
    let reader = Store::open_reader(&paths.db_file()).unwrap();
    let known = "SELECT count(*)=2 FROM split_thread_state WHERE anchor_sender IS NOT NULL";
    tokio::time::timeout(LIMIT, async {
        while !reader
            .conn()
            .query_row(known, [], |row| row.get::<_, bool>(0))
            .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the worker prepares both conversations");
}

impl Session {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::all_in(dir.path());
        let (split, provider) = fixture(&paths);
        Self::start_in(dir, paths, split, &provider).await
    }

    async fn start_in(
        dir: tempfile::TempDir,
        paths: Paths,
        split: SplitId,
        provider: &crate::provider::mock::MockProvider,
    ) -> Self {
        let daemon = start_held(&paths, provider).await;
        Self::with(dir, paths, split, daemon).await
    }

    /// A session with a daemon that serves the settings in `dir`.
    async fn with(
        dir: tempfile::TempDir,
        paths: Paths,
        split: SplitId,
        daemon: TestDaemon,
    ) -> Self {
        let client = daemon.connect().await;
        let other = daemon.connect().await;
        let listed = super::super::teach::published(&client).await;
        wait_for_senders(&paths).await;
        Self {
            _dir: dir,
            paths,
            daemon,
            client,
            other,
            split,
            listed,
        }
    }

    /// Keep the writer on one long job until the returned sender drops.
    async fn hold_the_store(&self) -> std::sync::mpsc::Sender<()> {
        let writer = self.daemon.runtime.store_writer().await;
        writer.hold_the_store().await
    }

    /// The list can say that the splits are ready a moment before the worker takes over the
    /// settings.
    async fn wait_for_settings(&self) {
        let runtime = &self.daemon.runtime;
        tokio::time::timeout(LIMIT, async {
            while !runtime.has_taken_over(&self.listed.revision).await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the worker takes over the settings");
    }

    /// Keep the split worker on one pass until the returned sender drops.
    async fn hold_the_worker(&self) -> tokio::sync::oneshot::Sender<()> {
        self.wait_for_settings().await;
        let worker = self.daemon.runtime.actor().await;
        let (busy, go_on) = worker.pause_before_pass();
        worker.notify();
        busy.await.expect("the worker starts a pass");
        go_on
    }

    /// File all mail of the sender of `arrival` in the split.
    fn sender_move(&self) -> SplitRouteRequest {
        SplitRouteRequest {
            threads: vec![self.thread("arrival")],
            source_split_id: None,
            destination_split_id: Some(self.split),
            scope: SplitScope::Sender,
            expected_rules_revision: self.listed.rules_revision,
            expected_revision: self.listed.revision.clone(),
        }
    }

    fn thread(&self, name: &str) -> ThreadRef {
        let reader = Store::open_reader(&self.paths.db_file()).unwrap();
        selected(&reader, &self.listed.revision, name).thread
    }

    fn teach_request(&self, name: &str) -> SplitTeachReadRequest {
        SplitTeachReadRequest {
            thread: self.thread(name),
            expected_revision: self.listed.revision.clone(),
        }
    }

    async fn correction(&self) -> SplitTeachApplyRequest {
        let read = self.teach_request("example");
        let current = answer::<op::SplitTeachRead>(&self.client, &read, "Teach me").await;
        SplitTeachApplyRequest {
            thread: read.thread,
            split_id: self.split,
            decision: RuleDecision::Include,
            learn_similar: false,
            forget_example: false,
            expected_revision: read.expected_revision,
            expected_rules_revision: current.rules.rules_revision,
            expected_epoch: current.epoch,
        }
    }

    /// Each read that a window of the split inboxes needs, on another connection.
    async fn every_window_reads(&self) {
        let client = &self.other;
        let listed = answer::<op::SplitList>(client, &Default::default(), "the list").await;
        assert_eq!(listed.revision, self.listed.revision);
        let arrival = self.teach_request("arrival");
        let preview: SplitRoutePreviewRequest = self.sender_move();
        let preview = answer::<op::SplitRoutePreview>(client, &preview, "a preview").await;
        assert_eq!(preview.view_revision, listed.view_revision);
        let rules = SplitRulesListRequest {
            thread: arrival.thread.clone(),
            include_question_versions: false,
        };
        answer::<op::SplitRulesList>(client, &rules, "the rules").await;
        answer::<op::SplitTeachRead>(client, &arrival, "Teach me").await;
        let selection = SplitTeachBulkReadRequest {
            threads: vec![self.thread("example"), arrival.thread],
            split_id: self.split,
            expected_revision: self.listed.revision.clone(),
        };
        answer::<op::SplitTeachBulkRead>(client, &selection, "Teach me for a selection").await;
    }

    /// Start a read of a conversation and hold it before its answer.
    async fn held_read(&self) -> tokio::task::JoinHandle<Result<SplitTeachReadResponse, OpError>> {
        let gate = &self.daemon.runtime.before_bulk_read_return;
        gate.armed.store(true, Ordering::SeqCst);
        let (client, read) = (self.other.clone(), self.teach_request("arrival"));
        let reading = tokio::spawn(async move { client.call::<op::SplitTeachRead>(&read).await });
        tokio::time::timeout(LIMIT, gate.reached.notified())
            .await
            .expect("the read is held before its answer");
        reading
    }

    fn release_the_read(&self) {
        let gate = &self.daemon.runtime.before_bulk_read_return;
        gate.armed.store(false, Ordering::SeqCst);
        gate.release.notify_one();
    }

    fn key_store(&self) -> (FileJevKeyStore, CredentialRef) {
        let setup = self.file().split_inboxes.setup.unwrap();
        let store = FileJevKeyStore::new(&self.paths.data_dir);
        (store, setup.credential_ref)
    }

    fn remove_the_key(&self) {
        let (store, key) = self.key_store();
        store.delete(&key).unwrap();
    }

    fn put_the_key_back(&self) {
        let (store, key) = self.key_store();
        let secret = JevApiKey::new("local-fixture-key").unwrap();
        store.put(&key, &secret).unwrap();
    }

    /// Change the file as an editor or `:time` does. The daemon does not know it.
    fn edit_by_hand(&self, from: &str, to: &str) -> ConfigRevision {
        let file = self.paths.config_file();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains(from), "the file has {from}");
        let text = text.replace(from, to);
        std::fs::write(&file, &text).unwrap();
        ConfigRevision::from_bytes(text.as_bytes())
    }

    async fn wait_for_pause(&self, paused: Option<SplitPauseReason>) {
        tokio::time::timeout(LIMIT, async {
            let request = SplitListRequest::default();
            while self
                .client
                .call::<op::SplitList>(&request)
                .await
                .unwrap()
                .service_status
                .pause_reason
                != paused
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the list tells the reason");
    }

    fn new_split(&self) -> SplitPutRequest {
        SplitPutRequest {
            create: true,
            definition: SplitDefinition {
                name: "Bills".into(),
                ..super::super::definition()
            },
            expected_revision: self.listed.revision.clone(),
        }
    }

    fn file(&self) -> config::Config {
        config::load(&self.paths.config_file()).unwrap()
    }
}

#[tokio::test]
async fn a_split_edit_answers_while_the_store_is_busy() {
    let s = Session::start().await;
    let job = s.hold_the_store().await;

    let saved = answer::<op::SplitPut>(&s.client, &s.new_split(), "a split edit").await;

    assert_eq!(saved.state, SplitApplyState::SavedPendingReconcile);
    assert!(s.file().split_inboxes.splits.contains(&saved.definition));
    drop(job);
    let listed = super::super::teach::published(&s.client).await;
    assert_eq!(
        listed.revision, saved.revision,
        "the edit takes effect later"
    );
    s.daemon.stop().await;
}

#[tokio::test]
async fn a_saved_search_answers_while_the_store_is_busy() {
    let s = Session::start().await;
    let job = s.hold_the_store().await;

    let request = SavedSearchPutRequest {
        name: "Outages".into(),
        query: Some("subject:outage".into()),
        replaces: None,
    };
    answer::<op::SavedSearchPut>(&s.client, &request, "a saved search").await;

    assert_eq!(s.file().saved_searches.len(), 1);
    drop(job);
    let listed = super::super::teach::published(&s.client).await;
    assert_ne!(listed.revision, s.listed.revision);
    s.daemon.stop().await;
}

/// A pass of the worker prepares and asks about several conversations.
#[tokio::test]
async fn a_move_of_a_sender_answers_while_the_worker_is_busy() {
    let s = Session::start().await;
    let busy = s.hold_the_worker().await;

    let moved = answer::<op::SplitRoute>(&s.client, &s.sender_move(), "a move").await;

    assert_eq!(moved.affected_conversations, 2);
    drop(busy);
    s.daemon.stop().await;
}

#[tokio::test]
async fn a_reset_of_a_sender_answers_while_the_worker_is_busy() {
    let s = Session::start().await;
    let moved = answer::<op::SplitRoute>(&s.client, &s.sender_move(), "a move").await;
    let busy = s.hold_the_worker().await;

    let reset = SplitRulesResetRequest {
        thread: s.thread("arrival"),
        split_id: Some(s.split),
        scope: SplitScope::Sender,
        expected_rules_revision: moved.rules_revision,
        expected_revision: s.listed.revision.clone(),
    };
    let reset = answer::<op::SplitRulesReset>(&s.client, &reset, "a reset").await;

    assert_ne!(reset.rules_revision, moved.rules_revision);
    drop(busy);
    s.daemon.stop().await;
}

#[tokio::test]
async fn a_retry_answers_while_the_worker_is_busy() {
    let s = Session::start().await;
    let busy = s.hold_the_worker().await;

    let retry = SplitRetryRequest { thread: None };
    answer::<op::SplitRetry>(&s.client, &retry, "a retry").await;

    drop(busy);
    s.daemon.stop().await;
}

#[tokio::test]
async fn windows_read_while_a_correction_waits_for_the_store() {
    let s = Session::start().await;
    let gate = &s.daemon.runtime.before_teach_write;
    gate.armed.store(true, Ordering::SeqCst);
    let (client, request) = (s.client.clone(), s.correction().await);
    let correcting =
        tokio::spawn(async move { client.call::<op::SplitTeachApply>(&request).await });
    tokio::time::timeout(LIMIT, gate.reached.notified())
        .await
        .expect("the correction has locked the settings and is about to write");
    let job = s.hold_the_store().await;
    gate.armed.store(false, Ordering::SeqCst);
    gate.release.notify_one();

    s.every_window_reads().await;

    assert!(!correcting.is_finished(), "the correction still waits");
    drop(job);
    let corrected = correcting.await.unwrap().unwrap();
    assert!(corrected.selected_outcomes[0].requested_effect_applied);
    s.daemon.stop().await;
}

#[tokio::test]
async fn a_split_edit_does_not_wait_for_a_long_read_and_the_old_read_shows_nothing() {
    let s = Session::start().await;
    let reading = s.held_read().await;

    let saved = answer::<op::SplitPut>(&s.client, &s.new_split(), "a split edit").await;

    assert!(s.file().split_inboxes.splits.contains(&saved.definition));
    s.release_the_read();
    let old = reading.await.unwrap().unwrap_err();
    assert_eq!(
        old.detail.unwrap().get(),
        "conflict",
        "the read belongs to the settings before the edit"
    );
    s.daemon.stop().await;
}

/// The settings are the same again after that, but an account can have lost its consent in
/// between.
#[tokio::test]
async fn a_read_that_a_closed_gate_overtook_shows_nothing() {
    let s = Session::start().await;
    let reading = s.held_read().await;

    s.daemon.runtime.withdraw().await;
    let listed = super::super::teach::published(&s.client).await;
    assert_eq!(listed.revision, s.listed.revision);

    s.release_the_read();
    let old = reading.await.unwrap().unwrap_err();
    assert_eq!(old.detail.unwrap().get(), "conflict");
    s.daemon.stop().await;
}

/// The store keeps the refusal of a key, so a save can tell it without a new index.
#[tokio::test]
async fn a_split_edit_tells_at_once_that_a_refused_key_needs_a_repair() {
    let s = Session::start().await;
    let store = Store::open(&s.paths.db_file()).unwrap();
    let refuse = "UPDATE split_runtime SET dispatch_pause='auth_failed',pause_epoch=pause_epoch+1";
    assert_eq!(store.conn().execute(refuse, []).unwrap(), 1);
    let job = s.hold_the_store().await;

    let saved = answer::<op::SplitPut>(&s.client, &s.new_split(), "a split edit").await;

    assert_eq!(saved.state, SplitApplyState::RepairRequired);
    drop(job);
    s.daemon.stop().await;
}

/// Only the index of the saved settings reads the key again. Until then nobody knows if the key
/// is still missing, for example after the user has unlocked the keychain.
#[tokio::test]
async fn a_split_edit_asks_for_no_repair_before_rail_has_looked_for_the_key_again() {
    let s = Session::start().await;
    s.remove_the_key();
    let first = answer::<op::SplitPut>(&s.client, &s.new_split(), "a split edit").await;
    s.wait_for_pause(Some(SplitPauseReason::CredentialUnavailable))
        .await;
    s.put_the_key_back();
    let job = s.hold_the_store().await;
    let mut second = s.new_split();
    second.definition.name = "Receipts".into();
    second.expected_revision = first.revision;

    let saved = answer::<op::SplitPut>(&s.client, &second, "a split edit").await;

    assert_eq!(saved.state, SplitApplyState::SavedPendingReconcile);
    drop(job);
    s.wait_for_pause(None).await;
    s.daemon.stop().await;
}

/// The answer of the save does not know it yet, but the list after it does.
#[tokio::test]
async fn a_split_edit_with_a_key_that_is_still_missing_is_saved_and_the_list_says_so() {
    let s = Session::start().await;
    s.remove_the_key();
    let first = answer::<op::SplitPut>(&s.client, &s.new_split(), "a split edit").await;
    s.wait_for_pause(Some(SplitPauseReason::CredentialUnavailable))
        .await;
    let mut second = s.new_split();
    second.definition.name = "Receipts".into();
    second.expected_revision = first.revision;

    let saved = answer::<op::SplitPut>(&s.client, &second, "a split edit").await;
    let listed = answer::<op::SplitList>(&s.client, &Default::default(), "the list").await;

    assert_eq!(saved.state, SplitApplyState::SavedPendingReconcile);
    assert_eq!(listed.revision, saved.revision);
    assert_eq!(
        listed.service_status.pause_reason,
        Some(SplitPauseReason::CredentialUnavailable)
    );
    s.daemon.stop().await;
}

/// The file can say "disabled" before the actor has ended, for example after an edit by hand.
#[tokio::test]
async fn split_data_can_be_deleted_while_the_actor_still_runs() {
    let s = Session::start().await;
    let file = s.paths.config_file();
    let text = std::fs::read_to_string(&file).unwrap();
    let text = text.replace("enabled=true", "enabled=false");
    std::fs::write(&file, &text).unwrap();
    let request = SplitCleanupRequest {
        expected_revision: ConfigRevision::from_bytes(text.as_bytes()),
        delete_key: true,
        delete_data: true,
        confirm: true,
    };
    hosted_consent::confirm_cleanup(&s.paths, &request).unwrap();

    answer::<op::SplitCleanup>(&s.client, &request, "the deletion").await;

    assert!(s.file().split_inboxes.setup.is_none());
    let reader = Store::open_reader(&s.paths.db_file()).unwrap();
    assert!(!crate::store::migrations::splits_installed(reader.conn()).unwrap());
    let listed = answer::<op::SplitList>(&s.client, &Default::default(), "the list").await;
    assert_eq!(listed.feature_state, SplitFeatureState::Disabled);
    let mail = "SELECT count(*) FROM messages";
    let mail: i64 = reader.conn().query_row(mail, [], |row| row.get(0)).unwrap();
    assert_eq!(mail, 2, "the mail itself stays");
    s.daemon.stop().await;
}
