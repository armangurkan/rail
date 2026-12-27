//! The approval for hints through the daemon: only the window of Rail can say yes, a stop asks
//! for nothing, and no question holds a hint before the yes.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::TestDaemon;
use crate::auth::jev_key::{FileJevKeyStore, JevApiKey, JevKeyStore};
use crate::daemon::DaemonClient;
use crate::ops::{DaemonInfo, DaemonInfoRequest, OpError, StatusRequest, op, splits::*};
use crate::paths::Paths;
use crate::provider::mock::{MockProvider, envelope};
use crate::splits::hosted_consent::{confirm_hint, record_fixture_consent};
use crate::splits::jev::JevError;
use crate::splits::service::{SplitEvaluator, SystemClock};
use crate::splits::{
    CredentialRef, EvaluationRequest, HintForm, SplitId, SplitScope, ThreadRef, ValidatedBatch,
    question_id,
};
use crate::store::{Store, splits};
use crate::test_support::{daemon_context, logged, mock_factory};

const ACCOUNT: &str = "owner@example.test";
/// An account of Rail whose mail is not sorted by Jev.
const OTHER: &str = "other@example.test";
/// Conversations of one sender. A test of a hint needs at least five choices.
const MAILS: usize = 5;
const APPROVED: &str = "SELECT count(*) FROM split_hint_accounts";
const TESTED: &str = "SELECT count(*) FROM split_hint_uses WHERE state='in_use'";
const ACTIVE: &str = "SELECT count(*) FROM split_hint_accounts WHERE enabled=1";

/// Jev says no to each plain question and yes to each question with a hint.
struct Jev {
    split: SplitId,
    /// The number of hints in each request, in the order of the requests.
    hints: Mutex<Vec<usize>>,
}

#[async_trait::async_trait]
impl SplitEvaluator for Jev {
    async fn evaluate(
        &self,
        request: &EvaluationRequest,
        _: &JevApiKey,
    ) -> Result<ValidatedBatch, JevError> {
        self.hints.lock().unwrap().push(request.hinted.len());
        let mut hinted: BTreeMap<_, BTreeMap<_, _>> = BTreeMap::new();
        for form in HintForm::ALL {
            if request.hinted.contains_key(&question_id(self.split, form)) {
                hinted.entry(self.split).or_default().insert(form, 0.9);
            }
        }
        Ok(ValidatedBatch {
            mail_evidence: None,
            answers: BTreeMap::from([(self.split, 0.1)]),
            hinted,
            model: "jev-1.14.0".into(),
            usage: None,
        })
    }
}

/// A daemon that sorts the mail of one account into one split, after Jev answered all mail.
struct Session {
    paths: Paths,
    daemon: TestDaemon,
    client: DaemonClient,
    jev: Arc<Jev>,
    listed: SplitListResponse,
    _dir: tempfile::TempDir,
}

fn configure(paths: &Paths) -> SplitId {
    crate::paths::create_private_dir(&paths.config_dir).unwrap();
    let key = CredentialRef::new();
    FileJevKeyStore::new(&paths.data_dir)
        .put(&key, &JevApiKey::new("synthetic-local-key").unwrap())
        .unwrap();
    let split = SplitId::new();
    let text = format!(
        "{}[[accounts]]\nname='home'\nkind='gmail'\naddress='{OTHER}'\n\
         client_id='synthetic-client'\n[split_inboxes]\nenabled=true\naccounts=['{ACCOUNT}']\n\
         [split_inboxes.setup]\nsetup_version=1\ncredential_backend='file'\n\
         credential_ref='{key}'\n[[split_inboxes.splits]]\nid='{split}'\nname='Incidents'\n\
         question='Active operational incidents'\n",
        super::CONFIG
    );
    std::fs::write(paths.config_file(), text).unwrap();
    let config = crate::config::load(&paths.config_file()).unwrap();
    record_fixture_consent(paths, &config.split_inboxes).unwrap();
    split
}

fn seed(paths: &Paths) -> MockProvider {
    let config = crate::config::load(&paths.config_file()).unwrap();
    let provider = MockProvider::new();
    let mut store = Store::open(&paths.db_file()).unwrap();
    store.install_split_schema_for_test().unwrap();
    let account = store.sync_accounts_from_config(&config).unwrap()[0];
    let now = crate::auth::unix_now();
    let mut batch = crate::sync::batch::Batch::new(account);
    batch.folders = Some(provider.with(|mailbox| mailbox.folders.clone()));
    for number in 0..MAILS {
        let id = format!("mail-{number}");
        let mail = envelope(&id, &id, (now - 60) * 1000);
        provider.seed(mail.clone());
        batch.upserts.push(mail);
    }
    store.apply(&batch, now).unwrap();
    let text = "UPDATE messages SET body_text='The weekly report is ready.',body_fetched_at=?1";
    store.conn().execute(text, [now]).unwrap();
    crate::store::mark_split_fixture_bodies(store.conn()).unwrap();
    provider
}

impl Session {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::all_in(dir.path());
        let split = configure(&paths);
        let provider = seed(&paths);
        let jev = Arc::new(Jev {
            split,
            hints: Mutex::default(),
        });
        let (ctx, _) = daemon_context(&paths);
        let verifier = ctx.split_verifier().unwrap();
        let ctx = ctx
            .with_provider_factory(mock_factory(&provider))
            .with_split_dependencies(jev.clone(), Arc::new(SystemClock), verifier);
        let daemon = TestDaemon::start(ctx).await;
        let client = daemon.connect().await;
        let listed = super::teach::published(&client).await;
        let session = Self {
            paths,
            daemon,
            client,
            jev,
            listed,
            _dir: dir,
        };
        let answered = "SELECT count(*) FROM split_predictions";
        session.until(answered, i64::try_from(MAILS).unwrap()).await;
        session
    }

    fn count(&self, sql: &str) -> i64 {
        let store = Store::open_reader(&self.paths.db_file()).unwrap();
        store.conn().query_row(sql, [], |row| row.get(0)).unwrap()
    }

    async fn until(&self, sql: &str, expected: i64) {
        let reached = tokio::time::timeout(Duration::from_secs(10), async {
            while self.count(sql) != expected {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let reached = reached.await;
        assert!(
            reached.is_ok(),
            "{sql}: {}, not {expected}",
            self.count(sql)
        );
    }

    /// The person puts each conversation into the split.
    async fn file_all(&self) {
        let threads: Vec<ThreadRef> = {
            let store = Store::open_reader(&self.paths.db_file()).unwrap();
            let sql = "SELECT thread_id FROM split_predictions ORDER BY thread_id";
            let mut statement = store.conn().prepare(sql).unwrap();
            let ids = statement.query_map([], |row| row.get(0)).unwrap();
            ids.map(|id| {
                splits::thread_ref(store.conn(), id.unwrap())
                    .unwrap()
                    .unwrap()
            })
            .collect()
        };
        let request = SplitRouteRequest {
            threads,
            source_split_id: None,
            destination_split_id: Some(self.jev.split),
            scope: SplitScope::Conversation,
            expected_rules_revision: self.listed.rules_revision,
            expected_revision: self.listed.revision.clone(),
        };
        self.client.call::<op::SplitRoute>(&request).await.unwrap();
    }

    /// What the service says about itself, in both requests that ask for it.
    async fn state(&self) -> DaemonInfo {
        let request = DaemonInfoRequest {};
        let info = self.client.call::<op::DaemonInfoOp>(&request).await;
        let status = self.client.call::<op::Status>(&StatusRequest {}).await;
        let (info, status) = (info.unwrap(), status.unwrap().daemon);
        assert_eq!(status.hint_accounts, info.hint_accounts);
        info
    }

    /// Change the settings in the file, and wait until the store follows.
    async fn edit(&self, from: &str, to: &str, active: i64) {
        let file = self.paths.config_file();
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(text.matches(from).count(), 1, "{from}");
        std::fs::write(&file, text.replace(from, to)).unwrap();
        super::teach::published(&self.client).await;
        self.until(ACTIVE, active).await;
    }

    /// Say yes or stop, as any program on this computer can.
    async fn request(&self, account: &str, allow: bool) -> Result<Vec<String>, OpError> {
        let request = SplitHintConsentRequest {
            account: account.to_owned(),
            allow,
        };
        let answer = self.client.call::<op::SplitHintConsent>(&request).await?;
        Ok(answer.accounts)
    }

    /// Say yes, as the window does after the person agreed.
    async fn agree(&self, account: &str) -> Result<Vec<String>, OpError> {
        confirm_hint(&self.paths, account).unwrap();
        self.request(account, true).await
    }

    async fn reset(&self, account: &str, split_id: SplitId) -> Result<bool, OpError> {
        let request = SplitHintResetRequest {
            account: account.to_owned(),
            split_id,
        };
        let answer = self.client.call::<op::SplitHintReset>(&request).await?;
        Ok(answer.reset)
    }

    fn hints(&self) -> Vec<usize> {
        self.jev.hints.lock().unwrap().clone()
    }
}

/// The code and the words of a refusal.
fn refused<T: std::fmt::Debug>(answer: Result<T, OpError>) -> (String, String) {
    let error = answer.unwrap_err();
    (error.detail.unwrap().get().to_owned(), error.message)
}

fn not_confirmed() -> (String, String) {
    let words = "agree to the hints in Rail first";
    ("setup_required".to_owned(), words.to_owned())
}

fn not_sorted() -> (String, String) {
    let words = "split account is not configured";
    ("not_found".to_owned(), words.to_owned())
}

#[tokio::test]
async fn no_question_holds_a_hint_before_the_yes_and_the_yes_starts_the_test() {
    let s = Session::start().await;
    s.file_all().await;
    assert_eq!(s.hints(), [0; MAILS]);
    assert_eq!(s.agree(ACCOUNT).await.unwrap(), [ACCOUNT]);
    s.until(TESTED, 1).await;
    let (before, test) = ([0; MAILS], [HintForm::ALL.len(); MAILS]);
    assert_eq!(s.hints(), [before, test].concat());
    s.daemon.stop().await;
}

#[tokio::test]
async fn a_yes_needs_the_confirmation_of_the_window() {
    let s = Session::start().await;
    assert_eq!(refused(s.request(ACCOUNT, true).await), not_confirmed());
    assert_eq!(s.count(APPROVED), 0);
    assert_eq!(s.agree(ACCOUNT).await.unwrap(), [ACCOUNT]);
    assert_eq!(s.count(APPROVED), 1);
    s.daemon.stop().await;
}

#[tokio::test]
async fn one_confirmation_counts_once() {
    let s = Session::start().await;
    assert_eq!(s.agree(ACCOUNT).await.unwrap(), [ACCOUNT]);
    assert!(s.request(ACCOUNT, false).await.unwrap().is_empty());
    assert_eq!(refused(s.request(ACCOUNT, true).await), not_confirmed());
    assert_eq!(s.count(APPROVED), 0);
    s.daemon.stop().await;
}

#[tokio::test]
async fn a_confirmation_for_another_account_is_refused_and_used_up() {
    let s = Session::start().await;
    confirm_hint(&s.paths, OTHER).unwrap();
    assert_eq!(refused(s.request(ACCOUNT, true).await), not_confirmed());
    assert_eq!(refused(s.request(OTHER, true).await), not_confirmed());
    assert_eq!(s.count(APPROVED), 0);
    s.daemon.stop().await;
}

#[tokio::test]
async fn only_an_account_that_jev_sorts_can_get_hints() {
    let s = Session::start().await;
    for account in [OTHER, "nobody@example.test"] {
        assert_eq!(refused(s.agree(account).await), not_sorted());
        let reset = s.reset(account, s.jev.split).await;
        assert_eq!(refused(reset), not_sorted());
    }
    for account in ["nobody@example.test", "no address"] {
        assert_eq!(refused(s.request(account, false).await), not_sorted());
    }
    assert_eq!(s.count(APPROVED), 0);
    s.daemon.stop().await;
}

/// The person can stop hints in each state of the split inboxes, without another question.
#[tokio::test]
async fn a_stop_works_while_the_setup_of_jev_is_missing() {
    let s = Session::start().await;
    s.agree(ACCOUNT).await.unwrap();
    std::fs::remove_file(s.paths.data_dir.join("split-hosted-consent.json")).unwrap();
    let (code, words) = refused(s.agree(ACCOUNT).await);
    assert_eq!(
        (&*code, &*words),
        ("setup_required", "split routing is not ready")
    );
    assert_eq!(s.count(APPROVED), 1, "the approval waits for the setup");
    assert!(s.request(ACCOUNT, false).await.unwrap().is_empty());
    assert_eq!(s.count(APPROVED), 0);
    s.daemon.stop().await;
}

/// Without hosted sorting there is no approval for hints, and a stop is no error.
#[tokio::test]
async fn a_stop_works_while_split_inboxes_are_off() {
    let s = Session::start().await;
    s.agree(ACCOUNT).await.unwrap();
    assert_eq!(s.count(APPROVED), 1);
    let text = std::fs::read_to_string(s.paths.config_file()).unwrap();
    let off = text.replace(
        "[split_inboxes]\nenabled=true",
        "[split_inboxes]\nenabled=false",
    );
    assert_ne!(off, text);
    std::fs::write(s.paths.config_file(), off).unwrap();
    let request = SplitListRequest::default();
    let listed = s.client.call::<op::SplitList>(&request).await.unwrap();
    assert_eq!(listed.feature_state, SplitFeatureState::Disabled);
    s.until(APPROVED, 0).await;
    assert!(s.request(ACCOUNT, false).await.unwrap().is_empty());
    s.daemon.stop().await;
}

#[tokio::test]
async fn the_status_names_the_accounts_with_hints() {
    let s = Session::start().await;
    let before = s.state().await;
    assert_eq!(before.hosted_accounts, [ACCOUNT]);
    assert!(before.hint_accounts.is_empty());
    s.agree(ACCOUNT).await.unwrap();
    assert_eq!(s.state().await.hint_accounts, [ACCOUNT]);
    // While choices teach nothing, the approval stays and no question gets a hint.
    let (on, off) = ("[general]", "[general]\nteach_similar=false");
    s.edit(on, off, 0).await;
    assert_eq!(s.count(APPROVED), 1);
    assert!(s.state().await.hint_accounts.is_empty());
    s.edit(off, on, 1).await;
    assert_eq!(s.state().await.hint_accounts, [ACCOUNT]);
    s.request(ACCOUNT, false).await.unwrap();
    assert!(s.state().await.hint_accounts.is_empty());
    s.daemon.stop().await;
}

/// The approval waits for the setup of Jev, and without it no question leaves at all.
#[tokio::test]
async fn the_status_names_no_account_with_hints_while_nothing_goes_to_jev() {
    let s = Session::start().await;
    s.agree(ACCOUNT).await.unwrap();
    assert_eq!(s.state().await.hint_accounts, [ACCOUNT]);
    std::fs::remove_file(s.paths.data_dir.join("split-hosted-consent.json")).unwrap();
    let (code, _) = refused(s.agree(ACCOUNT).await);
    assert_eq!(code, "setup_required");
    assert_eq!(s.count(ACTIVE), 1);
    let state = s.state().await;
    assert!(state.hosted_accounts.is_empty());
    assert!(state.hint_accounts.is_empty());
    s.daemon.stop().await;
}

/// The person asks for the state of the service above all when something is wrong.
#[test]
fn the_status_answers_when_the_store_cannot_be_read() {
    let ((), log) = logged(async {
        let s = Session::start().await;
        s.agree(ACCOUNT).await.unwrap();
        assert_eq!(s.state().await.hint_accounts, [ACCOUNT]);
        let store = Store::open(&s.paths.db_file()).unwrap();
        let damage = "ALTER TABLE split_hint_accounts RENAME COLUMN consent_version TO v";
        store.conn().execute_batch(damage).unwrap();
        let state = s.state().await;
        assert_eq!(state.hosted_accounts, [ACCOUNT]);
        assert!(state.hint_accounts.is_empty());
        s.daemon.stop().await;
    });
    let words = "the accounts with hints could not be read";
    let lines: Vec<_> = log.lines().filter(|line| line.contains(words)).collect();
    assert!(!lines.is_empty(), "{log}");
    assert!(
        !lines.iter().any(|line| line.contains(ACCOUNT)),
        "{lines:?}"
    );
}

#[tokio::test]
async fn a_reset_forgets_the_result_and_starts_the_test_again() {
    let s = Session::start().await;
    s.file_all().await;
    s.agree(ACCOUNT).await.unwrap();
    s.until(TESTED, 1).await;
    let one_test = s.hints().len();
    assert_eq!(one_test, 2 * MAILS);
    assert!(!s.reset(ACCOUNT, SplitId::new()).await.unwrap());
    assert_eq!(s.count(TESTED), 1, "another split keeps its result");
    assert!(s.reset(ACCOUNT, s.jev.split).await.unwrap());
    let again = async {
        while s.hints().len() < one_test + MAILS || s.count(TESTED) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let again = tokio::time::timeout(Duration::from_secs(10), again).await;
    assert!(again.is_ok(), "{:?}", s.hints());
    assert_eq!(s.hints()[one_test..], [HintForm::ALL.len(); MAILS]);
    s.daemon.stop().await;
}
