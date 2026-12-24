//! The store's writer can work on one job for longer than another connection waits for the store.
//! An account's save must wait for its turn then, and not fail with "database is locked".

use futures_util::FutureExt;

use super::*;
use crate::store::BUSY_TIMEOUT;
use crate::sync::writer::WriterHandle;

/// A harness, and a handle of the writer that its daemon uses.
async fn harness_and_writer(config: &str) -> (Harness, WriterHandle) {
    let mut writer = None;
    let harness = harness_with(config, |_, ctx| {
        // Nothing else uses the context yet, so this is ready at once.
        writer = ctx.sync.writer(&ctx).now_or_never();
        ctx
    })
    .await;
    (harness, writer.unwrap().unwrap())
}

/// The end of a begun login whose save meets a long job of the writer.
async fn saved_after_a_long_job(
    h: &mut Harness,
    writer: &WriterHandle,
    id: &PendingId,
) -> PendingState {
    let job = writer.hold_the_store().await;
    browser(&mut h.urls, &format!("code={CODE}")).await;
    let longer_than_a_connection_waits = BUSY_TIMEOUT.as_secs() + 1;
    let meanwhile = wait(&h.client, id, longer_than_a_connection_waits).await;
    assert_eq!(meanwhile.state, PendingState::Saving);
    drop(job);
    wait(&h.client, id, 10).await.state
}

fn stored_addresses(h: &Harness) -> Vec<String> {
    let store = Store::open_reader(&h.paths.db_file()).unwrap();
    let accounts = store.list_accounts().unwrap();
    accounts
        .into_iter()
        .map(|account| account.address)
        .collect()
}

#[tokio::test]
async fn a_login_waits_for_a_long_job_of_the_store() {
    let (mut h, writer) = harness_and_writer(WORK).await;
    let request = LoginBeginRequest {
        account: "work".into(),
        open_browser: true,
    };
    let begun = h.client.call::<AccountLoginBegin>(&request).await.unwrap();
    let state = saved_after_a_long_job(&mut h, &writer, &begun.id).await;
    assert!(
        matches!(
            state,
            PendingState::Done {
                outcome: PendingOutcome::LoggedIn { .. }
            }
        ),
        "{state:?}"
    );
    assert_eq!(stored_addresses(&h), ["me@example.com"]);
}

#[tokio::test]
async fn an_account_add_waits_for_a_long_job_of_the_store() {
    let (mut h, writer) = harness_and_writer(FILE_BACKEND).await;
    let request = add_request("me@example.com");
    let begun = h.client.call::<AccountAddBegin>(&request).await.unwrap();
    let state = saved_after_a_long_job(&mut h, &writer, &begun.id).await;
    assert!(
        matches!(
            state,
            PendingState::Done {
                outcome: PendingOutcome::Added { .. }
            }
        ),
        "{state:?}"
    );
    assert_eq!(stored_addresses(&h), ["me@example.com"]);
    assert_eq!(load(&h.paths.config_file()).unwrap().accounts.len(), 1);
}

/// Rail stops while the save of a login runs: the save can still use the writer, so an account
/// whose row was lost gets it back.
#[tokio::test]
async fn stop_lets_a_running_login_save_its_row() {
    let mut h = harness(WORK).await;
    h.gate.armed.store(true, Ordering::SeqCst);
    let request = LoginBeginRequest {
        account: "work".into(),
        open_browser: true,
    };
    h.client.call::<AccountLoginBegin>(&request).await.unwrap();
    browser(&mut h.urls, &format!("code={CODE}")).await;
    tokio::time::timeout(Duration::from_secs(5), h.gate.reached.notified())
        .await
        .expect("the save started");
    let store = Store::open(&h.paths.db_file()).unwrap();
    let lost = store.conn().execute("DELETE FROM accounts", []).unwrap();
    assert_eq!(lost, 1, "the row that the login must bring back");

    stop(&h.client).await;
    h.gate.release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), &mut h.daemon)
        .await
        .expect("the daemon stops once the save is done")
        .unwrap()
        .unwrap();
    assert_eq!(stored_addresses(&h), ["me@example.com"]);
}

/// Without a writer the row cannot be saved. The login says so, and the new tokens stay.
#[tokio::test]
async fn a_login_whose_store_cannot_open_fails_and_keeps_its_tokens() {
    let mut h = harness_with(WORK, |paths, ctx| {
        std::fs::create_dir_all(paths.db_file()).unwrap();
        ctx
    })
    .await;
    let request = LoginBeginRequest {
        account: "work".into(),
        open_browser: true,
    };
    let begun = h.client.call::<AccountLoginBegin>(&request).await.unwrap();
    browser(&mut h.urls, &format!("code={CODE}")).await;
    let state = wait(&h.client, &begun.id, 10).await.state;
    let PendingState::Failed { error } = state else {
        panic!("a login without a store must fail: {state:?}")
    };
    assert_eq!(error.code, ErrorCode::Store, "{error:?}");
    let secrets = FileSecretStore::new(h.paths.secrets_file());
    let tokens = secrets.get_tokens("me@example.com").unwrap().unwrap();
    assert_eq!(tokens.access_token, ACCESS);
}

/// Without a writer no account can be added. Its tokens must not stay: no account would use them,
/// and nothing would remove them.
#[tokio::test]
async fn an_account_add_whose_store_cannot_open_fails_and_keeps_no_tokens() {
    let mut h = harness_with(FILE_BACKEND, |paths, ctx| {
        std::fs::create_dir_all(paths.db_file()).unwrap();
        ctx
    })
    .await;
    let request = add_request("me@example.com");
    let begun = h.client.call::<AccountAddBegin>(&request).await.unwrap();

    browser(&mut h.urls, &format!("code={CODE}")).await;

    let state = wait(&h.client, &begun.id, 10).await.state;
    let PendingState::Failed { error } = state else {
        panic!("an account add without a store must fail: {state:?}")
    };
    assert_eq!(error.code, ErrorCode::Store, "{error:?}");
    let secrets = FileSecretStore::new(h.paths.secrets_file());
    assert!(secrets.get_tokens("me@example.com").unwrap().is_none());
    let config = std::fs::read_to_string(h.paths.config_file()).unwrap();
    assert_eq!(config, FILE_BACKEND, "the file names no new account");
}
