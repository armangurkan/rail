//! The approval for hints through the daemon: only the window of Rail can say yes, a stop asks
//! for nothing, and no question holds a hint before the yes.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::TestDaemon;
use crate::auth::jev_key::{FileJevKeyStore, JevApiKey, JevKeyStore};
use crate::daemon::DaemonClient;
use crate::ops::{
    DaemonInfo, DaemonInfoRequest, OpError, StatusRequest, SyncNowRequest, op, splits::*,
};
use crate::paths::Paths;
use crate::provider::mock::{MockProvider, envelope};
use crate::splits::hosted_consent::{HintChoice, confirm_hint, record_fixture_consent};
use crate::splits::jev::JevError;
use crate::splits::service::{SplitEvaluator, SystemClock};
use crate::splits::{
    CredentialRef, EvaluationRequest, HintForm, SplitId, SplitScope, ThreadRef, ValidatedBatch,
    question_id,
};
use crate::store::{Store, splits};
use crate::sync::ProviderFactory;
use crate::test_support::{daemon_context, logged};

#[path = "split_hint_tests/approval.rs"]
mod approval;
#[path = "split_hint_tests/learning.rs"]
mod learning;
#[path = "split_hint_tests/new_test.rs"]
mod new_test;

const ACCOUNT: &str = "owner@example.test";
/// An account of Rail whose mail is not sorted by Jev.
const OTHER: &str = "other@example.test";
/// Conversations of one sender. A test of a hint needs at least five choices.
const MAILS: usize = 5;
/// With this split, Jev gets the plain question alone about the ninth conversation, and a hint
/// about each other one from the sixth to the twentieth.
const NINTH_IS_PLAIN: &str = "00000000-0000-4000-8000-000000000015";
const ANSWERED: &str = "SELECT count(*) FROM split_predictions";
const APPROVED: &str = "SELECT count(*) FROM split_hint_accounts";
const TESTED: &str = "SELECT count(*) FROM split_hint_uses WHERE state='in_use'";
const NOT_BETTER: &str = "SELECT count(*) FROM split_hint_uses WHERE state='not_better'";
const ACTIVE: &str = "SELECT count(*) FROM split_hint_accounts WHERE enabled=1";

/// Jev says no to each plain question and yes to each question with a hint.
struct Jev {
    /// Jev says no also to a question with a hint.
    is_deaf: AtomicBool,
    split: SplitId,
    /// The number of hints in each request, in the order of the requests.
    hints: Mutex<Vec<usize>>,
    /// Jev takes each request with a hint, and gives no answer to it.
    is_silent: AtomicBool,
    /// How many of these requests wait for an answer.
    open: AtomicUsize,
}

/// One request that waits. Rail drops it when it does not want the answer any more.
struct Open<'a>(&'a AtomicUsize);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl SplitEvaluator for Jev {
    async fn evaluate(
        &self,
        request: &EvaluationRequest,
        _: &JevApiKey,
    ) -> Result<ValidatedBatch, JevError> {
        self.hints.lock().unwrap().push(request.hinted.len());
        if !request.hinted.is_empty() && self.is_silent.load(Ordering::SeqCst) {
            self.open.fetch_add(1, Ordering::SeqCst);
            let _open = Open(&self.open);
            std::future::pending::<()>().await;
        }
        let with_hint = if self.is_deaf.load(Ordering::SeqCst) {
            0.1
        } else {
            0.9
        };
        let mut hinted: BTreeMap<_, BTreeMap<_, _>> = BTreeMap::new();
        for form in HintForm::ALL {
            if request.hinted.contains_key(&question_id(self.split, form)) {
                hinted
                    .entry(self.split)
                    .or_default()
                    .insert(form, with_hint);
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
    mailbox: MockProvider,
    jev: Arc<Jev>,
    listed: SplitListResponse,
    _dir: tempfile::TempDir,
}

fn configure(paths: &Paths, split: SplitId) {
    crate::paths::create_private_dir(&paths.config_dir).unwrap();
    let key = CredentialRef::new();
    FileJevKeyStore::new(&paths.data_dir)
        .put(&key, &JevApiKey::new("synthetic-local-key").unwrap())
        .unwrap();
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
}

fn seed(paths: &Paths, text: &str) -> MockProvider {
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
    let bodies = "UPDATE messages SET body_text=?1,body_fetched_at=?2";
    store.conn().execute(bodies, (text, now)).unwrap();
    crate::store::mark_split_fixture_bodies(store.conn()).unwrap();
    provider
}

/// Each account has a mailbox of its own. Nothing is in the one of `OTHER`.
fn mailboxes(mailbox: &MockProvider) -> ProviderFactory {
    let mailbox = mailbox.clone();
    Arc::new(move |request| {
        let is_sorted = request.account.address == ACCOUNT;
        let own = if is_sorted {
            mailbox.clone()
        } else {
            MockProvider::new()
        };
        Ok(Arc::new(own))
    })
}

impl Session {
    async fn start() -> Self {
        Self::start_with(SplitId::new()).await
    }

    /// This mail has too few words for a lesson.
    async fn start_with(split: SplitId) -> Self {
        Self::start_about(split, "The weekly report is ready.").await
    }

    async fn start_about(split: SplitId, text: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::all_in(dir.path());
        configure(&paths, split);
        let mailbox = seed(&paths, text);
        let jev = Arc::new(Jev {
            is_deaf: AtomicBool::default(),
            split,
            hints: Mutex::default(),
            is_silent: AtomicBool::default(),
            open: AtomicUsize::default(),
        });
        let (ctx, _) = daemon_context(&paths);
        let verifier = ctx.split_verifier().unwrap();
        let ctx = ctx
            .with_provider_factory(mailboxes(&mailbox))
            .with_split_dependencies(jev.clone(), Arc::new(SystemClock), verifier);
        let daemon = TestDaemon::start(ctx).await;
        let client = daemon.connect().await;
        let listed = super::teach::published(&client).await;
        let session = Self {
            paths,
            daemon,
            client,
            mailbox,
            jev,
            listed,
            _dir: dir,
        };
        session.until(ANSWERED, i64::try_from(MAILS).unwrap()).await;
        session
    }

    /// The person agreed, and the first request of the test waits for its answer.
    async fn start_with_an_open_test() -> Self {
        let session = Self::start().await;
        session.jev.is_silent.store(true, Ordering::SeqCst);
        session.file_all().await;
        session.agree(ACCOUNT).await.unwrap();
        session.until_open(1).await;
        session
    }

    /// The person agreed, and the test ended: Jev made as many errors with the hint.
    async fn start_with_a_hint_that_does_not_help() -> Self {
        let session = Self::start().await;
        session.jev.is_deaf.store(true, Ordering::SeqCst);
        session.file_all().await;
        session.agree(ACCOUNT).await.unwrap();
        session.until(NOT_BETTER, 1).await;
        session
    }

    /// How many requests with a hint wait for an answer.
    fn open(&self) -> usize {
        self.jev.open.load(Ordering::SeqCst)
    }

    async fn until_open(&self, expected: usize) {
        let reached = tokio::time::timeout(Duration::from_secs(10), async {
            while self.open() != expected {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        assert!(reached.await.is_ok(), "{} are open", self.open());
    }

    /// A window says stop, and closes when the daemon has begun with it. The stop waits there until
    /// `go_on`.
    async fn stop_and_close(&self) {
        let gate = &self.daemon.runtime.before_hint_stop;
        gate.armed.store(true, Ordering::SeqCst);
        let window = self.daemon.connect().await;
        let request = SplitHintConsentRequest {
            account: ACCOUNT.to_owned(),
            allow: false,
        };
        let stop = tokio::spawn(async move { window.call::<op::SplitHintConsent>(&request).await });
        tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
            .await
            .expect("the daemon began the stop");
        // The task holds the only handle of this window, so its connection closes with the task.
        stop.abort();
        assert!(stop.await.unwrap_err().is_cancelled(), "no answer came");
        self.until_alone().await;
        gate.armed.store(false, Ordering::SeqCst);
    }

    fn go_on(&self) {
        self.daemon.runtime.before_hint_stop.release.notify_one();
    }

    /// Wait until the daemon has ended each request of the other windows.
    async fn until_alone(&self) {
        let alone = tokio::time::timeout(Duration::from_secs(10), async {
            while self.state().await.clients > 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        assert!(alone.await.is_ok(), "another window is still there");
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

    /// New conversations of the same sender arrive in the mailbox. After Jev answered all: the
    /// number of hints in each request about them.
    async fn receive(&self, numbers: Range<usize>) -> Vec<usize> {
        let earlier = self.hints().len();
        let answered = i64::try_from(numbers.end).unwrap();
        for number in numbers {
            let id = format!("mail-{number}");
            let now = crate::auth::unix_now() * 1000;
            self.mailbox.add(envelope(&id, &id, now));
        }
        let request = SyncNowRequest {
            account: Some("work".into()),
            watch: false,
        };
        self.client.call::<op::SyncNow>(&request).await.unwrap();
        self.until(ANSWERED, answered).await;
        self.hints().split_off(earlier)
    }

    /// Wait until a window shows this number of conversations in the split.
    async fn until_shown(&self, expected: usize) {
        let expected = u64::try_from(expected).ok();
        let mut shown = None;
        let reached = tokio::time::timeout(Duration::from_secs(10), async {
            while shown != expected {
                let listed = super::teach::published(&self.client).await;
                shown = listed.counts.splits[&self.jev.split];
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        assert!(reached.await.is_ok(), "{shown:?}, not {expected:?}");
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
        self.write(from, to);
        super::teach::published(&self.client).await;
        self.until(ACTIVE, active).await;
    }

    /// The person changes the settings in the file. Nobody tells the daemon.
    fn write(&self, from: &str, to: &str) {
        let file = self.paths.config_file();
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(text.matches(from).count(), 1, "{from}");
        std::fs::write(&file, text.replace(from, to)).unwrap();
    }

    /// The person switches split inboxes off in the file.
    fn switch_off(&self) {
        let (on, off) = ("enabled=true", "enabled=false");
        self.write(
            &format!("[split_inboxes]\n{on}"),
            &format!("[split_inboxes]\n{off}"),
        );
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
        confirm_hint(&self.paths, account, HintChoice::Allow).unwrap();
        self.request(account, true).await
    }

    /// Ask for a new test, as the window does after the person pressed its key.
    async fn reset(&self, account: &str, split_id: SplitId) -> Result<bool, OpError> {
        confirm_hint(&self.paths, account, HintChoice::NewTest(split_id)).unwrap();
        self.request_reset(account, split_id).await
    }

    /// Ask for a new test, as any program on this computer can.
    async fn request_reset(&self, account: &str, split_id: SplitId) -> Result<bool, OpError> {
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

/// The plain answer to all this mail is no. So a new conversation stands in the split only
/// because of the hint, and only until the stop.
#[tokio::test]
async fn new_mail_is_sorted_with_the_hint_until_the_stop() {
    let s = Session::start_with(NINTH_IS_PLAIN.parse().unwrap()).await;
    s.file_all().await;
    s.agree(ACCOUNT).await.unwrap();
    s.until(TESTED, 1).await;
    s.until_shown(MAILS).await;

    let mut hints = s.receive(5..10).await;
    hints.sort_unstable();
    assert_eq!(hints, [0, 1, 1, 1, 1]);
    s.until_shown(MAILS + 4).await;

    assert!(s.request(ACCOUNT, false).await.unwrap().is_empty());
    s.until_shown(MAILS).await;
    assert_eq!(s.receive(10..12).await, [0, 0]);
    s.until_shown(MAILS).await;
    s.daemon.stop().await;
}

/// The lessons file two new conversations. Jev agrees about the first one only.
#[tokio::test]
async fn the_list_names_the_mail_that_waits_for_a_word_of_the_person() {
    let s = Session::start_with_lessons_and_a_hint().await;
    s.receive_incident(5).await;
    let listed = super::teach::published(&s.client).await;
    assert_eq!(listed.waiting, WaitingMail::default());

    s.jev.is_deaf.store(true, Ordering::SeqCst);
    s.receive_incident(6).await;
    let waiting = super::teach::published(&s.client).await.waiting;
    assert_eq!((waiting.total, waiting.first.len()), (1, 1));
    let named = &waiting.first[0];
    assert_eq!(named.thread.account_address, ACCOUNT);
    assert_eq!(named.subject, "subject mail-6");
    assert_eq!(named.split_id, s.jev.split);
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
    confirm_hint(&s.paths, OTHER, HintChoice::Allow).unwrap();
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

#[tokio::test]
async fn a_stop_answers_only_when_no_request_with_a_hint_is_open() {
    let s = Session::start_with_an_open_test().await;
    assert!(s.request(ACCOUNT, false).await.unwrap().is_empty());
    assert_eq!(s.open(), 0);
    s.daemon.stop().await;
}

/// The daemon ends a request with its window. The stop goes on, and it does all of its work.
#[tokio::test]
async fn a_stop_holds_when_its_window_closes_at_once() {
    let s = Session::start_with_an_open_test().await;
    s.stop_and_close().await;
    assert_eq!((s.count(APPROVED), s.open()), (1, 1));

    s.go_on();

    s.until(APPROVED, 0).await;
    s.until_open(0).await;
    s.daemon.stop().await;
}

/// A window that waits gets the error itself. Nobody reads it when the window is gone.
#[test]
fn the_error_of_a_stop_without_its_window_is_in_the_log() {
    let ((), log) = logged(async {
        let s = Session::start().await;
        s.agree(ACCOUNT).await.unwrap();
        let store = Store::open(&s.paths.db_file()).unwrap();
        let refuse = "CREATE TRIGGER refuse_stop BEFORE DELETE ON split_hint_accounts
            BEGIN SELECT RAISE(ABORT,'synthetic'); END";
        store.conn().execute_batch(refuse).unwrap();
        s.request(ACCOUNT, false).await.unwrap_err();
        s.stop_and_close().await;
        s.go_on();
        s.request(ACCOUNT, false).await.unwrap_err();
        assert_eq!(s.count(APPROVED), 1);
        s.daemon.stop().await;
    });
    let words = "hints were not stopped, and the window is gone";
    let lines: Vec<_> = log.lines().filter(|line| line.contains(words)).collect();
    assert_eq!(lines.len(), 1, "only one of three windows is gone: {log}");
    assert!(!lines[0].contains(ACCOUNT), "{lines:?}");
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
    s.switch_off();
    let request = SplitListRequest::default();
    let listed = s.client.call::<op::SplitList>(&request).await.unwrap();
    assert_eq!(listed.feature_state, SplitFeatureState::Disabled);
    s.until(APPROVED, 0).await;
    assert!(s.request(ACCOUNT, false).await.unwrap().is_empty());
    s.daemon.stop().await;
}

/// The new settings take the worker away. A stop that finds no worker answers at once, so then no
/// request of the old one may be open.
#[tokio::test]
async fn a_stop_while_split_inboxes_go_off_leaves_no_request_with_a_hint_open() {
    let s = Session::start_with_an_open_test().await;
    let gate = &s.daemon.runtime.before_actor_ends;
    gate.armed.store(true, Ordering::SeqCst);
    s.switch_off();
    let window = s.daemon.connect().await;
    let request = SplitListRequest::default();
    let listed = tokio::spawn(async move { window.call::<op::SplitList>(&request).await });
    tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
        .await
        .expect("the daemon takes the worker away");

    assert!(s.request(ACCOUNT, false).await.unwrap().is_empty());
    assert_eq!(s.open(), 0);

    gate.armed.store(false, Ordering::SeqCst);
    gate.release.notify_one();
    let listed = listed.await.unwrap().unwrap();
    assert_eq!(listed.feature_state, SplitFeatureState::Disabled);
    s.daemon.stop().await;
}

/// The same at the end of the daemon. The stop does not wait for the end of the worker.
#[tokio::test]
async fn a_stop_while_the_daemon_ends_leaves_no_request_with_a_hint_open() {
    let s = Session::start_with_an_open_test().await;
    let gate = &s.daemon.runtime.before_actor_ends;
    gate.armed.store(true, Ordering::SeqCst);
    let runtime = s.daemon.runtime.clone();
    let end = tokio::spawn(async move { runtime.shutdown().await });
    tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
        .await
        .expect("the daemon takes the worker away");

    let stop = tokio::time::timeout(Duration::from_secs(10), s.request(ACCOUNT, false)).await;
    let accounts = stop.expect("the worker holds up the answer").unwrap();
    assert!(accounts.is_empty());
    assert_eq!(s.open(), 0);

    gate.armed.store(false, Ordering::SeqCst);
    gate.release.notify_one();
    end.await.unwrap();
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
    let is_only_a_code = |line: &&str| {
        let code = line.split_once(words).unwrap().1.strip_prefix(" code=");
        code.is_some_and(|code| code.chars().all(char::is_alphabetic))
    };
    assert!(lines.iter().all(is_only_a_code), "{lines:?}");
    assert!(
        !lines.iter().any(|line| line.contains(ACCOUNT)),
        "{lines:?}"
    );
}

#[tokio::test]
async fn a_reset_forgets_the_result_and_starts_the_test_again() {
    let s = Session::start_with_a_hint_that_does_not_help().await;
    let one_test = s.hints().len();
    assert_eq!(one_test, 2 * MAILS);
    assert!(!s.reset(ACCOUNT, SplitId::new()).await.unwrap());
    assert_eq!(s.count(NOT_BETTER), 1, "another split keeps its result");
    assert!(s.reset(ACCOUNT, s.jev.split).await.unwrap());
    let again = async {
        while s.hints().len() < one_test + MAILS || s.count(NOT_BETTER) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let again = tokio::time::timeout(Duration::from_secs(10), again).await;
    assert!(again.is_ok(), "{:?}", s.hints());
    assert_eq!(s.hints()[one_test..], [HintForm::ALL.len(); MAILS]);
    s.daemon.stop().await;
}
