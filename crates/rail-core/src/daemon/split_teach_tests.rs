use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::{CONFIG, definition};
use crate::auth::jev_key::{FileJevKeyStore, JevApiKey, JevKeyStore};
use crate::daemon::{Connector, DaemonClient, ServeConfig, Server};
use crate::ops::{op, splits::*};
use crate::paths::Paths;
use crate::splits::{CredentialRef, ResolutionKind};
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

#[tokio::test]
async fn split_daemon_teaches_selected_conversation_before_any_scan_page() {
    use crate::splits::{RuleDecision, SplitId};

    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::all_in(dir.path());
    crate::paths::create_private_dir(&paths.config_dir).unwrap();
    let credential = CredentialRef::new();
    FileJevKeyStore::new(&paths.data_dir)
        .put(&credential, &JevApiKey::new("synthetic-local-key").unwrap())
        .unwrap();
    let first = SplitId::new();
    let overlap = SplitId::new();
    let text = format!(
        "{CONFIG}
[split_inboxes]
enabled=true
accounts=['owner@example.test']
[split_inboxes.setup]
setup_version=1
consent_version=1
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
    let provider = crate::provider::mock::MockProvider::new();
    let now = crate::auth::unix_now();
    let message = crate::provider::mock::envelope("m1", "selected", (now - 60) * 1000);
    provider.seed(message.clone());
    let thread_id: i64 = {
        let mut store = Store::open(&paths.db_file()).unwrap();
        let account = store.sync_accounts_from_config(&config).unwrap()[0];
        let mut batch = crate::sync::batch::Batch::new(account);
        batch.folders = Some(provider.with(|mailbox| mailbox.folders.clone()));
        batch.upserts.push(message);
        store.apply(&batch, now).unwrap();
        store
            .conn()
            .query_row(
                "SELECT id FROM threads WHERE remote_id='selected'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    let (ctx, _urls) = daemon_context(&paths);
    let ctx = ctx.with_provider_factory(mock_factory(&provider));
    let runtime = ctx.splits.clone();
    let server = Server::bind(ctx, ServeConfig::default()).await.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(server.run_until(async {
        let _ = stopped.await;
    }));
    let connect = || Connector::new(paths.clone(), Arc::new(|| Ok(())));
    let client = connect().connect().await.unwrap();
    let observer = connect().connect().await.unwrap();
    let initial = published(&client).await;
    let store = Store::open_reader(&paths.db_file()).unwrap();
    assert_eq!(initial.counts.splits[&first], Some(1));
    let thread = splits::thread_ref(store.conn(), thread_id)
        .unwrap()
        .expect("the published Inbox has a durable reference for its selected conversation");

    runtime
        .before_rebuild_scan
        .armed
        .store(true, Ordering::SeqCst);
    let mut extra = definition();
    extra.name = "Receipts".into();
    extra.question.clear();
    extra.filter = "from:<store@example.test>".into();
    let saved = client
        .call::<op::SplitPut>(&SplitPutRequest {
            create: true,
            definition: extra,
            expected_revision: initial.revision,
        })
        .await
        .unwrap();
    let gate = &runtime.before_rebuild_scan;
    tokio::time::timeout(Duration::from_secs(5), gate.reached.notified())
        .await
        .expect("rebuild began and is held before its first page");
    let read = SplitTeachReadRequest {
        thread: thread.clone(),
        expected_revision: saved.revision,
    };
    let while_held = tokio::time::timeout(Duration::from_secs(5), async {
        let building = observer
            .call::<op::SplitList>(&SplitListRequest::default())
            .await
            .unwrap();
        assert_eq!(
            building.service_status.pause_reason,
            Some(SplitPauseReason::ReconcilePending)
        );
        assert_eq!(building.counts.splits.get(&first).copied().flatten(), None);
        let before = client.call::<op::SplitTeachRead>(&read).await.unwrap();
        assert_eq!(before.thread, thread);
        assert_eq!(
            before.rules.resolutions[&first].kind,
            ResolutionKind::Included
        );
        let change = SplitTeachApplyRequest {
            thread: thread.clone(),
            split_id: first,
            decision: RuleDecision::Exclude,
            learn_similar: false,
            forget_example: false,
            expected_revision: read.expected_revision.clone(),
            expected_rules_revision: before.rules.rules_revision,
            expected_epoch: before.epoch,
        };
        let saved = client.call::<op::SplitTeachApply>(&change).await.unwrap();
        let after = observer.call::<op::SplitTeachRead>(&read).await.unwrap();
        assert_eq!(
            after.rules.resolutions[&first].kind,
            ResolutionKind::Excluded
        );
        assert_eq!(
            after.rules.resolutions[&overlap].kind,
            ResolutionKind::Included
        );
        assert!(client.call::<op::SplitTeachApply>(&change).await.is_err());
        assert!(
            client
                .call::<op::SplitUndo>(&SplitUndoRequest {
                    undo_token: saved.undo_token
                })
                .await
                .is_err()
        );
        client
            .call::<op::SplitTeachUndo>(&SplitTeachUndoRequest {
                thread,
                split_id: first,
                undo_token: saved.undo_token,
                expected_revision: read.expected_revision.clone(),
                expected_rules_revision: saved.rules_revision,
                expected_epoch: after.epoch,
            })
            .await
            .unwrap();
        let restored = observer.call::<op::SplitTeachRead>(&read).await.unwrap();
        assert_eq!(
            restored.rules.resolutions[&first].kind,
            ResolutionKind::Included
        );
        assert_eq!(restored.epoch, before.epoch);
        assert!(!splits::runtime(store.conn()).unwrap().ready);
        before.epoch
    })
    .await;
    gate.armed.store(false, Ordering::SeqCst);
    gate.release.notify_one();
    let epoch =
        while_held.expect("read, correction, and Undo complete before the scan is released");
    let final_list = published(&observer).await;
    assert_eq!(final_list.counts.splits[&first], Some(1));
    assert_eq!(final_list.counts.splits[&overlap], Some(1));
    assert_eq!(final_list.service_status.requests_started_today, 0);
    let current = client.call::<op::SplitTeachRead>(&read).await.unwrap();
    assert_eq!(current.epoch, epoch);

    // A peer disconnects after admission. A credential repair fences the actor
    // while the same configuration is still published in SQLite.
    let change = SplitTeachApplyRequest {
        thread: read.thread.clone(),
        split_id: first,
        decision: RuleDecision::Exclude,
        learn_similar: false,
        forget_example: false,
        expected_revision: read.expected_revision.clone(),
        expected_rules_revision: current.rules.rules_revision,
        expected_epoch: current.epoch,
    };
    let gate = &runtime.before_teach_write;
    gate.armed.store(true, Ordering::SeqCst);
    let peer = connect().connect().await.unwrap();
    let in_flight = tokio::spawn(async move { peer.call::<op::SplitTeachApply>(&change).await });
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
    assert!(splits::runtime(store.conn()).unwrap().ready);
    assert!(observer.call::<op::SplitTeachRead>(&read).await.is_err());
    assert_eq!(
        splits::rules_list(store.conn(), &read.thread)
            .unwrap()
            .resolutions[&first]
            .kind,
        ResolutionKind::Excluded
    );
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
