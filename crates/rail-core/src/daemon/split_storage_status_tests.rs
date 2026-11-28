use std::time::Duration;

use crate::auth::jev_key::{FileJevKeyStore, JevApiKey, JevKeyStore};
use crate::daemon::splits_tests::TestDaemon;
use crate::daemon::{DaemonClient, DaemonContext};
use crate::ops::op;
use crate::ops::splits::{
    SplitApplyState, SplitEnableRequest, SplitFeatureState, SplitListRequest, SplitPauseReason,
    SplitStatusNotice,
};
use crate::paths::Paths;
use crate::splits::service::SplitService;
use crate::splits::{ConfigRevision, CredentialRef};
use crate::store::Store;
use crate::test_support::daemon_context;

const LIMIT: Duration = Duration::from_secs(5);

fn write_config(paths: &Paths) -> ConfigRevision {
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
    ConfigRevision::from_bytes(config.as_bytes())
}

async fn ready_service(ctx: &DaemonContext) -> SplitService {
    let runtime = &ctx.splits;
    runtime.reconcile(ctx).await.unwrap();
    tokio::time::timeout(LIMIT, async {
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
    .unwrap()
}

async fn fail_budget_admission(store: &Store, service: &SplitService) {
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
}

async fn assert_paused(
    client: &DaemonClient,
    service: &SplitService,
    saved: SplitApplyState,
) -> ConfigRevision {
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
    tokio::time::timeout(LIMIT, async {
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
    paused.revision
}

async fn restore_admission(client: &DaemonClient, revision: ConfigRevision) {
    let disabled = client
        .call::<op::SplitEnable>(&SplitEnableRequest {
            enabled: false,
            expected_revision: revision,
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
    tokio::time::timeout(LIMIT, async {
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
}

#[tokio::test]
async fn split_daemon_storage_failure_stays_public_until_admission_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::all_in(dir.path());
    let revision = write_config(&paths);
    let (ctx, _) = daemon_context(&paths);
    let service = ready_service(&ctx).await;
    let store = Store::open(&paths.db_file()).unwrap();
    fail_budget_admission(&store, &service).await;
    let saved = ctx.splits.repair_current(&ctx, &revision).await.unwrap();
    let daemon = TestDaemon::start(ctx).await;
    let client = daemon.connect().await;
    let paused_revision = assert_paused(&client, &service, saved).await;
    restore_admission(&client, paused_revision).await;
    daemon.stop().await;
}
