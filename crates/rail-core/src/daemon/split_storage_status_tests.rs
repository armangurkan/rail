use std::sync::Arc;
use std::time::Duration;

use crate::auth::jev_key::{FileJevKeyStore, JevApiKey, JevKeyStore};
use crate::daemon::{Connector, ServeConfig, Server};
use crate::ops::op;
use crate::ops::splits::{
    SplitApplyState, SplitEnableRequest, SplitFeatureState, SplitListRequest, SplitPauseReason,
    SplitStatusNotice,
};
use crate::paths::Paths;
use crate::splits::{ConfigRevision, CredentialRef};
use crate::store::Store;
use crate::test_support::daemon_context;

#[tokio::test]
async fn split_daemon_storage_failure_stays_public_until_admission_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::all_in(dir.path());
    crate::paths::create_private_dir(&paths.config_dir).unwrap();
    let reference = CredentialRef::new();
    FileJevKeyStore::new(&paths.data_dir)
        .put(&reference, &JevApiKey::new("synthetic-key").unwrap())
        .unwrap();
    let config = format!(
        "[general]\nsecrets='file'\n[[accounts]]\nname='a'\nkind='gmail'\n\
         address='a@example.test'\nclient_id='synthetic'\n[split_inboxes]\n\
         enabled=true\naccounts=['a@example.test']\n[split_inboxes.setup]\n\
         setup_version=1\nconsent_version=1\ncredential_backend='file'\ncredential_ref='{reference}'\n"
    );
    std::fs::write(paths.config_file(), &config).unwrap();
    let revision = ConfigRevision::from_bytes(config.as_bytes());
    let (ctx, _) = daemon_context(&paths);
    let runtime = ctx.splits.clone();
    runtime.reconcile(&ctx).await.unwrap();
    let limit = Duration::from_secs(5);
    let service = tokio::time::timeout(limit, async {
        loop {
            if let Some(active) = runtime.running.lock().await.as_ref()
                && active.ready
            {
                break active.service.clone();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    let store = Store::open(&paths.db_file()).unwrap();
    store
        .conn()
        .execute_batch("ALTER TABLE split_budget RENAME TO hidden_budget")
        .unwrap();
    service.wake().await.unwrap_err();
    assert_eq!(
        service.subscribe_status().borrow().pause_reason,
        Some(SplitPauseReason::StorageFailed)
    );
    store
        .conn()
        .execute_batch("ALTER TABLE hidden_budget RENAME TO split_budget")
        .unwrap();
    let saved = runtime.repair_current(&ctx, &revision).await.unwrap();

    let server = Server::bind(ctx, ServeConfig::default()).await.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(server.run_until(async {
        let _ = stopped.await;
    }));
    let client = Connector::new(paths, Arc::new(|| Ok(())))
        .connect()
        .await
        .unwrap();
    let mut notices = client.notifications();
    let paused = client
        .call::<op::SplitList>(&SplitListRequest::default())
        .await
        .unwrap();
    assert_eq!(paused.feature_state, SplitFeatureState::Paused);
    assert_eq!(
        paused.service_status.pause_reason,
        Some(SplitPauseReason::StorageFailed)
    );
    assert_eq!(saved, SplitApplyState::SavedPendingReconcile);
    service.wake().await.unwrap();
    tokio::time::timeout(limit, async {
        loop {
            let notice = notices.recv().await.unwrap();
            if notice.method == op::names::SPLIT_STATUS {
                let update: SplitStatusNotice = serde_json::from_value(notice.params).unwrap();
                if update.state == SplitFeatureState::Paused {
                    break;
                }
            }
        }
    })
    .await
    .unwrap();

    let disabled = client
        .call::<op::SplitEnable>(&SplitEnableRequest {
            enabled: false,
            expected_revision: paused.revision,
        })
        .await
        .unwrap();
    client
        .call::<op::SplitEnable>(&SplitEnableRequest {
            enabled: true,
            expected_revision: disabled.revision,
        })
        .await
        .unwrap();
    tokio::time::timeout(limit, async {
        loop {
            let listed = client
                .call::<op::SplitList>(&SplitListRequest::default())
                .await
                .unwrap();
            if listed.feature_state == SplitFeatureState::Ready {
                assert_eq!(listed.service_status.pause_reason, None);
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    stop.send(()).unwrap();
    tokio::time::timeout(limit, task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
