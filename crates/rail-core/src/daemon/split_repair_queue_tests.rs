//! A conversation waits in the queue for a hosted answer while hosted sorting is paused for an
//! authentication error. A failed credential repair must leave it there; a repair that the
//! credential probe accepts sends it once.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;

use super::{LIMIT, ready_service};
use crate::auth::jev_key::{FileJevKeyStore, JevApiKey, JevKeyStore};
use crate::daemon::splits_runtime::SplitRuntime;
use crate::daemon::splits_tests::TestDaemon;
use crate::daemon::{DaemonClient, DaemonContext, SplitCredentialVerifier};
use crate::ops::op;
use crate::ops::splits::{SplitApplyState, SplitTeachApplyRequest, SplitTeachReadRequest};
use crate::paths::Paths;
use crate::provider::Body;
use crate::provider::mock::{self, MockProvider};
use crate::splits::jev::{JevError, JevErrorKind};
use crate::splits::service::{SplitEvaluator, SplitService, SystemClock};
use crate::splits::{
    ConfigRevision, CredentialRef, EvaluationRequest, RuleDecision, SplitId, ThreadRef,
    ValidatedBatch,
};
use crate::store::{Store, splits};
use crate::sync::batch::Batch;
use crate::test_support::{daemon_context, mock_factory};

/// The hosted model of the test: it counts the requests that reach it and answers each question
/// at once.
#[derive(Default)]
struct Hosted {
    calls: AtomicUsize,
}

impl Hosted {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl SplitEvaluator for Hosted {
    async fn evaluate(
        &self,
        request: &EvaluationRequest,
        _: &JevApiKey,
    ) -> Result<ValidatedBatch, JevError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let answers = request.questions.keys().map(|id| {
            let split = id.strip_prefix("split_").unwrap().parse().unwrap();
            (split, 0.9)
        });
        Ok(ValidatedBatch {
            mail_evidence: None,
            answers: answers.collect(),
            hinted: std::collections::BTreeMap::default(),
            model: "jev-1.14.0".into(),
            usage: None,
        })
    }
}

/// A credential probe with a fixed answer that counts how often it was asked.
struct Probe {
    accepts: bool,
    asked: AtomicUsize,
}

impl Probe {
    fn new(accepts: bool) -> Arc<Self> {
        Arc::new(Self {
            accepts,
            asked: AtomicUsize::new(0),
        })
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl SplitCredentialVerifier for Probe {
    async fn verify(&self, _: &JevApiKey) -> Result<(), JevError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if self.accepts {
            Ok(())
        } else {
            Err(JevError::new(JevErrorKind::AuthFailed))
        }
    }
}

struct Fixture {
    provider: MockProvider,
    senders: SplitId,
    thread_id: i64,
    thread: ThreadRef,
    revision: ConfigRevision,
}

/// A filter split and a question split. The key is saved later, so a first daemon can publish
/// the splits without the means to send anything.
fn configure(paths: &Paths, senders: SplitId) -> CredentialRef {
    crate::paths::create_private_dir(&paths.config_dir).unwrap();
    let credential = CredentialRef::new();
    let question = SplitId::new();
    let text = format!(
        "[general]\nsecrets='file'\n[[accounts]]\nname='work'\nkind='gmail'\n\
         address='owner@example.test'\nclient_id='synthetic-client'\n[split_inboxes]\n\
         enabled=true\naccounts=['owner@example.test']\n[split_inboxes.setup]\nsetup_version=1\n\
         credential_backend='file'\ncredential_ref='{credential}'\n[[split_inboxes.splits]]\n\
         id='{senders}'\nname='Senders'\nquestion=''\nfilter='from:<sender@example.com>'\n\
         [[split_inboxes.splits]]\nid='{question}'\nname='Incidents'\n\
         question='Active operational incidents'\n"
    );
    std::fs::write(paths.config_file(), text).unwrap();
    let config = crate::config::load(&paths.config_file()).unwrap();
    crate::splits::hosted_consent::record_fixture_consent(paths, &config.split_inboxes).unwrap();
    credential
}

/// One conversation from `sender@example.com` with its body, in the store and in the mailbox.
fn seed(paths: &Paths) -> (MockProvider, i64) {
    let config = crate::config::load(&paths.config_file()).unwrap();
    let provider = MockProvider::new();
    let now = crate::auth::unix_now();
    let message = mock::envelope("waiting-1", "waiting", (now - 60) * 1000);
    let body = Body {
        text: "Production checkout is unavailable.".into(),
        ..Body::default()
    };
    provider.seed(message.clone());
    provider.with(|mailbox| mailbox.bodies.insert("waiting-1".into(), body.clone()));
    let mut store = Store::open(&paths.db_file()).unwrap();
    let account = store.sync_accounts_from_config(&config).unwrap()[0];
    let mut batch = Batch::new(account);
    batch.folders = Some(provider.with(|mailbox| mailbox.folders.clone()));
    batch.bodies.push(("waiting-1".into(), body));
    batch.upserts.push(message);
    store.apply(&batch, now).unwrap();
    let thread_id = store
        .conn()
        .query_row(
            "SELECT id FROM threads WHERE remote_id='waiting'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    (provider, thread_id)
}

fn context(
    paths: &Paths,
    provider: &MockProvider,
    hosted: &Arc<Hosted>,
    probe: &Arc<Probe>,
) -> DaemonContext {
    let (ctx, _urls) = daemon_context(paths);
    ctx.with_provider_factory(mock_factory(provider))
        .with_split_dependencies(hosted.clone(), Arc::new(SystemClock), probe.clone())
}

/// `(state, attempts, request_reserved, suspended)` of the conversation's job.
fn job(paths: &Paths, thread_id: i64) -> (String, i64, i64, i64) {
    Store::open_reader(&paths.db_file())
        .unwrap()
        .conn()
        .query_row(
            "SELECT state,attempts,request_reserved,suspended FROM split_jobs WHERE thread_id=?1",
            [thread_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
}

/// Hosted requests started on every day, and the dispatch latch.
fn budget_and_pause(paths: &Paths) -> (i64, Option<String>) {
    Store::open_reader(&paths.db_file())
        .unwrap()
        .conn()
        .query_row(
            "SELECT (SELECT coalesce(sum(requests_started),0) FROM split_budget),dispatch_pause
             FROM split_runtime",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

/// The first daemon publishes the splits without a saved key, so its queue cannot send. Then
/// hosted sorting pauses for an authentication error (the latch `apply_provider_failure` writes)
/// and the key is saved for the repair to reuse.
async fn paused_with_a_waiting_job(paths: &Paths, hosted: &Arc<Hosted>) -> Fixture {
    let senders = SplitId::new();
    let credential = configure(paths, senders);
    let (provider, thread_id) = seed(paths);
    let ctx = context(paths, &provider, hosted, &Probe::new(false));
    ready_service(&ctx).await;
    ctx.splits.shutdown().await;
    ctx.sync.shutdown(Duration::from_secs(1)).await;
    let store = Store::open(&paths.db_file()).unwrap();
    store
        .conn()
        .execute(
            "UPDATE split_runtime SET dispatch_pause='auth_failed',pause_epoch=pause_epoch+1",
            [],
        )
        .unwrap();
    FileJevKeyStore::new(&paths.data_dir)
        .put(&credential, &JevApiKey::new("synthetic-saved-key").unwrap())
        .unwrap();
    Fixture {
        provider,
        senders,
        thread_id,
        thread: splits::thread_ref(store.conn(), thread_id)
            .unwrap()
            .unwrap(),
        revision: ConfigRevision::from_bytes(&std::fs::read(paths.config_file()).unwrap()),
    }
}

/// The served actor once its rebuild has published and dispatch is permitted again.
async fn ready(runtime: &SplitRuntime) -> SplitService {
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
    .expect("the split actor publishes its rebuild")
}

/// Read the conversation in Teach me and exclude it from the filter split at the current revision.
async fn teach_locally(client: &DaemonClient, fixture: &Fixture) {
    let read = SplitTeachReadRequest {
        thread: fixture.thread.clone(),
        expected_revision: fixture.revision.clone(),
    };
    let current = client
        .call::<op::SplitTeachRead>(&read)
        .await
        .expect("local Teach me reads after a failed repair");
    client
        .call::<op::SplitTeachApply>(&SplitTeachApplyRequest {
            thread: fixture.thread.clone(),
            split_id: fixture.senders,
            decision: RuleDecision::Exclude,
            learn_similar: false,
            forget_example: false,
            expected_revision: fixture.revision.clone(),
            expected_rules_revision: current.rules.rules_revision,
            expected_epoch: current.epoch,
        })
        .await
        .expect("local Teach me applies after a failed repair");
}

/// The repair reuses the saved key and the probe refuses it. Then local Teach me reads and
/// applies a choice through the daemon that serves what the repair left behind.
async fn refused_repair_then_teach(
    paths: &Paths,
    fixture: &Fixture,
    hosted: &Arc<Hosted>,
) -> TestDaemon {
    let probe = Probe::new(false);
    let ctx = context(paths, &fixture.provider, hosted, &probe);
    let state = ctx.splits.repair_current(&ctx, &fixture.revision).await;
    assert_eq!(
        state.unwrap(),
        SplitApplyState::RepairRequired,
        "the probe refuses the saved key"
    );
    assert_eq!(probe.asked(), 1, "the repair probed the saved key");
    let daemon = TestDaemon::start(ctx).await;
    teach_locally(&daemon.connect().await, fixture).await;
    daemon
}

/// The same repair on a fresh daemon whose probe accepts the saved key.
async fn accepted_repair(paths: &Paths, fixture: &Fixture, hosted: &Arc<Hosted>) -> DaemonContext {
    let ctx = context(paths, &fixture.provider, hosted, &Probe::new(true));
    ctx.splits
        .repair_current(&ctx, &fixture.revision)
        .await
        .expect("the accepted repair completes");
    ctx
}

#[tokio::test]
async fn split_daemon_failed_repair_sends_no_queued_request_and_an_accepted_one_sends_it_once() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::all_in(dir.path());
    let hosted = Arc::new(Hosted::default());
    let fixture = paused_with_a_waiting_job(&paths, &hosted).await;
    let waiting = ("queued".to_owned(), 0, 0, 0);
    let paused = (0, Some("auth_failed".to_owned()));
    let job_now = || job(&paths, fixture.thread_id);
    assert_eq!(job_now(), waiting, "the open question waits in the queue");
    assert_eq!(
        budget_and_pause(&paths),
        paused,
        "nothing left before the pause"
    );

    let daemon = refused_repair_then_teach(&paths, &fixture, &hosted).await;
    // A whole scheduling pass that began after the Teach me choice, with dispatch permitted.
    ready(&daemon.runtime).await.wake().await.unwrap();
    assert_eq!(hosted.calls(), 0, "no hosted request leaves the queue");
    assert_eq!(
        job_now(),
        waiting,
        "the job is not leased and has no attempt"
    );
    assert_eq!(
        budget_and_pause(&paths),
        paused,
        "none started; still paused"
    );
    daemon.stop().await;

    // Positive control on the same queue: a repair that the probe accepts sends the job once.
    let ctx = accepted_repair(&paths, &fixture, &hosted).await;
    ready(&ctx.splits).await.wake().await.unwrap();
    assert_eq!(
        hosted.calls(),
        1,
        "an accepted repair sends the waiting job once"
    );
    let answered = ("queued".to_owned(), 0, 0, 1);
    assert_eq!(job_now(), answered, "the answer resolves the waiting job");
    assert_eq!(
        budget_and_pause(&paths),
        (1, None),
        "one started; pause lifted"
    );
    ctx.splits.shutdown().await;
    ctx.sync.shutdown(Duration::from_secs(1)).await;
}
