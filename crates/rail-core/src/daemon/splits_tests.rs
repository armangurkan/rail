//! Split operations through the actual daemon socket and configuration boundary.

use std::sync::Arc;
use std::time::Duration;

use super::splits_runtime::SplitRuntime;
use super::{Connector, DaemonClient, DaemonContext, ServeConfig, Server};
use crate::config;
use crate::ops::op;
use crate::ops::splits::*;
use crate::paths::Paths;
use crate::splits::{SplitDefinition, SplitId};
use crate::test_support::{daemon_context, start_daemon};

#[path = "split_reward_tests.rs"]
mod reward;
#[path = "split_teach_tests.rs"]
mod teach;

const CONFIG: &str = "# preserved\n[general]\nsecrets = 'file'\n\n[[accounts]]\nname = 'work'\nkind = 'gmail'\naddress = 'owner@example.test'\nclient_id = 'synthetic-client'\n";

/// A real daemon with separate client sockets and bounded shutdown.
pub(super) struct TestDaemon {
    connector: Connector,
    pub(super) runtime: Arc<SplitRuntime>,
    stop: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<Result<(), crate::ops::OpError>>,
}

impl TestDaemon {
    pub(super) async fn start(ctx: DaemonContext) -> Self {
        let connector = Connector::new(ctx.paths.clone(), Arc::new(|| Ok(())));
        let runtime = ctx.splits.clone();
        let server = Server::bind(ctx, ServeConfig::default()).await.unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(server.run_until(async {
            let _ = stopped.await;
        }));
        Self {
            connector,
            runtime,
            stop,
            task,
        }
    }

    pub(super) async fn connect(&self) -> DaemonClient {
        self.connector.connect().await.unwrap()
    }

    pub(super) async fn stop(self) {
        self.stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), self.task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

async fn fixture(dir: &tempfile::TempDir) -> (Paths, DaemonClient) {
    fixture_text(dir, CONFIG).await
}

async fn fixture_text(dir: &tempfile::TempDir, text: &str) -> (Paths, DaemonClient) {
    let paths = Paths::all_in(dir.path());
    crate::paths::create_private_dir(&paths.config_dir).unwrap();
    std::fs::write(paths.config_file(), text).unwrap();
    let (context, _) = daemon_context(&paths);
    start_daemon(context, ServeConfig::default()).await;
    let client = Connector::new(paths.clone(), Arc::new(|| Ok(())))
        .connect()
        .await
        .unwrap();
    (paths, client)
}

fn definition() -> SplitDefinition {
    SplitDefinition {
        id: SplitId::new(),
        name: "Bills".into(),
        question: "Does this need payment?".into(),
        filter: String::new(),
        enabled: true,
        hide_empty: false,
        remove_from_unsorted: true,
        lower: 0.3,
        upper: 0.7,
    }
}

#[test]
fn split_daemon_registers_all_local_operations_and_only_retries_reads() {
    let registry = super::handlers::registry().names();
    for name in [
        "split.list",
        "split.enable",
        "split.put",
        "split.delete",
        "split.reorder",
        "split.route",
        "split.route.preview",
        "split.rules.list",
        "split.rules.reset",
        "split.teach.read",
        "split.teach.apply",
        "split.teach.undo",
        "split.teach.bulk.read",
        "split.teach.bulk.apply",
        "split.teach.bulk.undo",
        "split.undo",
        "split.retry",
        "split.setup.begin",
        "split.setup.verify",
        "split.setup.commit",
        "split.setup.cancel",
    ] {
        assert!(registry.contains(&name), "missing local operation {name}");
        assert_eq!(
            super::connect::retry_safe(name),
            matches!(
                name,
                "split.list"
                    | "split.route.preview"
                    | "split.rules.list"
                    | "split.teach.read"
                    | "split.teach.bulk.read"
            )
        );
    }
}

#[tokio::test]
async fn split_daemon_first_explicit_list_initializes_an_empty_store() {
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::all_in(dir.path());
    let (context, _) = daemon_context(&paths);
    let server = super::Server::bind(context, ServeConfig::default())
        .await
        .unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let mut task = tokio::spawn(server.run_until(async {
        let _ = stopped.await;
    }));
    let connector = Connector::new(
        paths.clone(),
        Arc::new(|| Err(crate::ops::OpError::internal("fixture stopped"))),
    );
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        let client = connector.connect().await?;
        client
            .call::<op::SplitList>(&SplitListRequest::default())
            .await
    })
    .await;
    let _ = stop.send(());
    let joined = tokio::time::timeout(Duration::from_secs(5), &mut task).await;
    if joined.is_err() {
        task.abort();
        let _ = task.await;
    }
    joined.expect("bounded daemon stop").unwrap().unwrap();
    let response = result
        .expect("bounded first explicit list")
        .expect("first explicit list succeeds");
    assert_eq!(response.feature_state, SplitFeatureState::Disabled);
    assert!(response.definitions.is_empty());
    assert!(
        paths.db_file().exists(),
        "explicit request initializes its projection"
    );
    assert!(
        !paths.config_file().exists(),
        "read does not create account configuration"
    );
}

#[tokio::test]
async fn split_daemon_config_cas_preserves_comments_and_rejects_stale_edits() {
    let dir = tempfile::tempdir().unwrap();
    let (paths, client) = fixture(&dir).await;
    let initial = client
        .call::<op::SplitList>(&SplitListRequest::default())
        .await
        .unwrap();
    assert_eq!(initial.feature_state, SplitFeatureState::Disabled);
    let definition = definition();
    let saved = client
        .call::<op::SplitPut>(&SplitPutRequest {
            create: true,
            definition: definition.clone(),
            expected_revision: initial.revision.clone(),
        })
        .await
        .unwrap();
    assert_ne!(saved.revision, initial.revision);
    let error = client
        .call::<op::SplitDelete>(&SplitDeleteRequest {
            split_id: definition.id,
            expected_revision: initial.revision,
        })
        .await
        .unwrap_err();
    assert_eq!(error.detail.unwrap().get(), "conflict");
    let current = client
        .call::<op::SplitList>(&SplitListRequest::default())
        .await
        .unwrap();
    assert_eq!(current.definitions, vec![definition]);
    assert_eq!(current.revision, saved.revision);
    assert!(
        std::fs::read_to_string(paths.config_file())
            .unwrap()
            .contains("# preserved")
    );
}

#[tokio::test]
async fn split_daemon_enable_requires_completed_setup_without_writing_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let (paths, client) = fixture(&dir).await;
    let initial = client
        .call::<op::SplitList>(&SplitListRequest::default())
        .await
        .unwrap();
    let result = client
        .call::<op::SplitEnable>(&SplitEnableRequest {
            enabled: true,
            expected_revision: initial.revision,
        })
        .await
        .unwrap();
    assert_eq!(result.state, SplitApplyState::SetupRequired);
    assert!(
        !config::load(&paths.config_file())
            .unwrap()
            .split_inboxes
            .enabled
    );
}

#[tokio::test]
async fn split_daemon_saved_config_reports_pending_when_reconcile_cannot_commit() {
    let dir = tempfile::tempdir().unwrap();
    let (paths, client) = fixture(&dir).await;
    let initial = client
        .call::<op::SplitList>(&SplitListRequest::default())
        .await
        .unwrap();
    let store = crate::store::Store::open(&paths.db_file()).unwrap();
    store
        .conn()
        .execute_batch(
            "CREATE TRIGGER reject_split_reconcile BEFORE UPDATE ON split_runtime
         BEGIN SELECT RAISE(ABORT,'synthetic split reconciliation failure'); END;",
        )
        .unwrap();
    let definition = definition();
    let saved = client
        .call::<op::SplitPut>(&SplitPutRequest {
            create: true,
            definition: definition.clone(),
            expected_revision: initial.revision,
        })
        .await
        .unwrap();
    assert_eq!(saved.state, SplitApplyState::SavedPendingReconcile);
    assert_eq!(
        config::load(&paths.config_file())
            .unwrap()
            .split_inboxes
            .splits,
        vec![definition]
    );
    assert_eq!(
        saved.revision,
        crate::splits::ConfigRevision::from_bytes(
            std::fs::read(paths.config_file()).unwrap().as_slice()
        )
    );
    store
        .conn()
        .execute_batch("DROP TRIGGER reject_split_reconcile")
        .unwrap();
}

#[tokio::test]
async fn split_daemon_enable_existing_setup_requires_repair_without_rewriting() {
    for (setup_version, consent_version) in [(99, 1), (1, 99), (1, 1)] {
        let text = format!(
            "{CONFIG}\n[split_inboxes]\nenabled = false\naccounts = ['owner@example.test']\n\n\
             [split_inboxes.setup]\nsetup_version = {setup_version}\n\
             consent_version = {consent_version}\ncredential_backend = 'file'\n\
             credential_ref = '00000000-0000-4000-8000-000000000001'\n"
        );
        let dir = tempfile::tempdir().unwrap();
        let (paths, client) = fixture_text(&dir, &text).await;
        let revision = crate::splits::ConfigRevision::from_bytes(text.as_bytes());
        let result = client
            .call::<op::SplitEnable>(&SplitEnableRequest {
                enabled: true,
                expected_revision: revision.clone(),
            })
            .await
            .unwrap();
        assert_eq!(result.state, SplitApplyState::RepairRequired);
        assert_eq!(result.revision, revision);
        assert_eq!(std::fs::read_to_string(paths.config_file()).unwrap(), text);
    }
}

#[tokio::test]
async fn split_daemon_disabled_save_preserves_auth_pause_without_repair() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::all_in(dir.path());
    crate::paths::create_private_dir(&paths.config_dir).unwrap();
    let text = format!(
        "{CONFIG}\n[split_inboxes]\nenabled=false\naccounts=['owner@example.test']\n\
         [split_inboxes.setup]\nsetup_version=1\nconsent_version=1\n\
         credential_backend='file'\ncredential_ref='00000000-0000-4000-8000-000000000001'\n"
    );
    std::fs::write(paths.config_file(), &text).unwrap();
    let (context, _) = daemon_context(&paths);
    let revision = crate::splits::ConfigRevision::from_bytes(text.as_bytes());
    context
        .splits
        .repair_current(&context, &revision)
        .await
        .unwrap();
    let store = crate::store::Store::open(&paths.db_file()).unwrap();
    store
        .conn()
        .execute(
            "UPDATE split_runtime SET dispatch_pause='auth_failed',pause_epoch=pause_epoch+1",
            [],
        )
        .unwrap();
    let state = context
        .splits
        .repair_current(&context, &revision)
        .await
        .unwrap();
    assert_eq!(state, SplitApplyState::Applied);
    let durable = crate::store::splits::dispatch_status(store.conn(), 1).unwrap();
    assert_eq!(
        durable.pause,
        Some(crate::store::splits::DispatchPause::AuthFailed)
    );
    assert!(!durable.runtime.enabled);
    context.splits.shutdown().await;
    context
        .sync
        .shutdown(std::time::Duration::from_secs(1))
        .await;
}

#[tokio::test]
async fn split_daemon_empty_account_scope_is_empty_and_unknown_accounts_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (_, client) = fixture(&dir).await;
    let empty = client
        .call::<op::SplitList>(&SplitListRequest {
            accounts: Some(vec![]),
        })
        .await
        .unwrap();
    assert_eq!(empty.counts.unsorted, Some(0));
    assert!(
        client
            .call::<op::SplitList>(&SplitListRequest {
                accounts: Some(vec![999])
            })
            .await
            .is_err()
    );
}

#[tokio::test]
async fn split_daemon_setup_session_is_connection_owned_and_requires_verification() {
    let dir = tempfile::tempdir().unwrap();
    let (paths, client) = fixture(&dir).await;
    let initial = client
        .call::<op::SplitList>(&SplitListRequest::default())
        .await
        .unwrap();
    let session = client
        .call::<op::SplitSetupBegin>(&SplitSetupBeginRequest {
            expected_revision: initial.revision.clone(),
            mode: SplitSetupMode::Initial,
        })
        .await
        .unwrap();
    assert_eq!(
        session.current_nonsecret_settings.available_accounts.len(),
        1
    );
    let other = Connector::new(paths.clone(), Arc::new(|| Ok(())))
        .connect()
        .await
        .unwrap();
    assert!(
        other
            .call::<op::SplitSetupCancel>(&SplitSetupCancelRequest {
                session_id: session.session_id,
            })
            .await
            .is_err()
    );
    reject_unverified_commit(&client, session.session_id, initial.revision).await;
    assert!(
        !config::load(&paths.config_file())
            .unwrap()
            .split_inboxes
            .enabled
    );
    let cancelled = client
        .call::<op::SplitSetupCancel>(&SplitSetupCancelRequest {
            session_id: session.session_id,
        })
        .await
        .unwrap();
    assert!(cancelled.cancelled);
}

async fn reject_unverified_commit(
    client: &DaemonClient,
    session_id: crate::splits::SetupSessionId,
    expected_revision: crate::splits::ConfigRevision,
) {
    assert!(
        client
            .call::<op::SplitSetupCommit>(&SplitSetupCommitRequest {
                session_id,
                accounts: vec!["owner@example.test".into()],
                model: "jev-1.14.0".into(),
                daily_request_limit: 20,
                consent_version: 1,
                enable: true,
                expected_revision,
            })
            .await
            .is_err()
    );
}
