//! A keychain or 1Password can ask the user at each read of the Jev key, and Rail cannot take back
//! an open question. Settings that change meanwhile must not open another one for the same key.

use super::*;
use crate::auth::jev_key::open_jev_key_store;
use crate::config::{Config, SecretsBackend};
use crate::ops::ErrorCode;
use crate::sync::CONFIG_CHECK;
use crate::test_support::FakeOp;

/// Rail looks at the file every two seconds. Only a failing test waits this long.
const BY_HAND: Duration = Duration::from_secs(30);

/// After this time a daemon that asks again for changed settings has done so. The tests pass
/// without it, so a slow computer can only hide a fault here, not report a false one.
const ASKS_AGAIN: Duration = CONFIG_CHECK.saturating_add(Duration::from_millis(500));

type Listing = tokio::task::JoinHandle<Result<SplitListResponse, OpError>>;

async fn until(done: impl Fn() -> bool, what: &str) {
    let waiting = async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    if tokio::time::timeout(BY_HAND, waiting).await.is_err() {
        panic!("not in time: {what}");
    }
}

/// A daemon that reads the Jev key from 1Password.
struct Vault {
    op: FakeOp,
    s: Session,
    /// How often the daemon had asked for the key before the test.
    asked: usize,
}

impl Vault {
    async fn start() -> Self {
        Self::with_jev(true).await
    }

    /// A repair shows the key to Jev, which accepts it or not. No request leaves the test.
    async fn with_jev(accepts: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::all_in(dir.path());
        let (split, provider) = fixture(&paths);
        let op = FakeOp::install(dir.path());
        let file = paths.config_file();
        let text = std::fs::read_to_string(&file).unwrap();
        let text = text.replace(
            "credential_backend='file'",
            "credential_backend='1password'",
        );
        std::fs::write(&file, text + &op.config_toml()).unwrap();
        let config = config::load(&file).unwrap();
        let setup = config.split_inboxes.setup.as_ref().unwrap();
        let key = JevApiKey::new("local-fixture-key").unwrap();
        open_jev_key_store(setup.credential_backend, &config, &paths)
            .put(&setup.credential_ref, &key)
            .unwrap();
        hosted_consent::record_fixture_consent(&paths, &config.split_inboxes).unwrap();
        let jev = Arc::new(super::super::super::teach::FixedVerifier(accepts));
        let daemon = start_held_with(daemon_context(&paths).0, &provider, jev).await;
        let s = Session::with(dir, paths, split, daemon).await;
        let asked = op.lookups();
        Self { op, s, asked }
    }

    /// The questions since the start of the test.
    fn questions(&self) -> usize {
        self.op.lookups() - self.asked
    }

    /// Rail keeps a question and its answer only for settings that it still has to apply.
    async fn forgets_the_question(&self) {
        let kept = || self.s.daemon.runtime.keeps_a_key_question();
        until(|| !kept(), "the question for the key is dropped").await;
    }

    fn edit(&self, from: &str, to: &str) -> ConfigRevision {
        self.s.edit_by_hand(from, to)
    }

    /// Change the store through a connection of the test. Rail builds no index meanwhile.
    fn sql(&self, text: &str) {
        let store = crate::store::Store::open(&self.s.paths.db_file()).unwrap();
        store.conn().execute_batch(text).unwrap();
    }

    /// Jev has refused the key, and the user saves the setup to repair that. The repair looks
    /// for the key once more.
    fn repair(&self) -> tokio::task::JoinHandle<Result<SplitApplyState, OpError>> {
        self.repair_with(self.s.listed.revision.clone())
    }

    /// The same for a setup that was saved with these settings.
    fn repair_with(
        &self,
        saved: ConfigRevision,
    ) -> tokio::task::JoinHandle<Result<SplitApplyState, OpError>> {
        self.sql("UPDATE split_runtime SET dispatch_pause='auth_failed',pause_epoch=pause_epoch+1");
        let ctx = self.s.daemon.ctx.clone();
        tokio::spawn(async move { ctx.splits.repair_current(&ctx, &saved).await })
    }

    /// Rail sorts with these settings. It can still build their index when it answers.
    async fn sorts_with(&self, listed: &SplitListResponse) {
        let paused = listed.service_status.pause_reason;
        let sorts = matches!(paused, None | Some(SplitPauseReason::ReconcilePending));
        assert!(sorts, "{paused:?}");
        self.s.wait_for_pause(None).await;
    }

    /// Read the key from another store. Both stores have it. A setup records its consent first,
    /// and it stops the worker for that: do not call this while Rail builds an index.
    fn read_the_key_from(&self, backend: SecretsBackend) -> ConfigRevision {
        let mut moved: Config = self.s.file();
        let setup = moved.split_inboxes.setup.as_mut().unwrap();
        let earlier = std::mem::replace(&mut setup.credential_backend, backend);
        hosted_consent::record_fixture_consent(&self.s.paths, &moved.split_inboxes).unwrap();
        let named = |store: SecretsBackend| format!("credential_backend='{}'", store.as_str());
        self.edit(&named(earlier), &named(backend))
    }

    /// Ask for the list of changed settings. 1Password asks the user, who does not answer yet.
    async fn list_with_an_open_question(&self) -> Listing {
        self.op.hold();
        self.edit("name='Incidents'", "name='Outages'");
        let client = self.s.other.clone();
        let listing =
            tokio::spawn(async move { client.call::<op::SplitList>(&Default::default()).await });
        until(|| self.questions() == 1, "the settings need the key").await;
        listing
    }

    /// From now on each withdrawal of the consent fails.
    fn refuse_withdrawals(&self) {
        self.sql(
            "CREATE TRIGGER reject_withdrawal BEFORE DELETE ON split_accounts
             BEGIN SELECT RAISE(ABORT,'synthetic withdrawal failure'); END;",
        );
    }

    /// 1Password gives the key after all, and Rail still cannot withdraw the consent.
    async fn drops_a_late_key(self) {
        tokio::time::sleep(ASKS_AGAIN).await;
        self.op.let_go();
        self.forgets_the_question().await;
        let store = crate::store::Store::open_reader(&self.s.paths.db_file()).unwrap();
        let grants = "SELECT count(*) FROM split_accounts";
        let grants: i64 = store
            .conn()
            .query_row(grants, [], |row| row.get(0))
            .unwrap();
        assert_eq!(grants, 1, "the withdrawal still fails");
        self.s.daemon.stop().await;
    }
}

async fn repaired(
    repair: tokio::task::JoinHandle<Result<SplitApplyState, OpError>>,
) -> SplitApplyState {
    match tokio::time::timeout(BY_HAND, repair).await {
        Ok(repaired) => repaired.unwrap().unwrap(),
        Err(_) => panic!("the repair still waits"),
    }
}

async fn listed(listing: Listing) -> SplitListResponse {
    match tokio::time::timeout(BY_HAND, listing).await {
        Ok(listed) => listed.unwrap().unwrap(),
        Err(_) => panic!("the list still waits"),
    }
}

/// Rail looks at the file after each change and starts again with the newest settings.
#[tokio::test]
async fn changes_of_other_settings_open_no_second_question() {
    let v = Vault::start().await;
    let listing = v.list_with_an_open_question().await;

    v.edit("name='Outages'", "name='Alerts'");
    tokio::time::sleep(ASKS_AGAIN).await;
    assert_eq!(v.questions(), 1);
    let newest = v.edit("name='Alerts'", "name='Alarms'");
    tokio::time::sleep(ASKS_AGAIN).await;
    assert_eq!(v.questions(), 1);
    v.op.let_go();

    let listed = listed(listing).await;
    assert_eq!(listed.revision, newest);
    v.sorts_with(&listed).await;
    assert_eq!(v.questions(), 1);
    v.s.daemon.stop().await;
}

/// Rail serves the earlier settings again without a key. The question is still on the screen.
#[tokio::test]
async fn an_undone_change_opens_no_second_question_later() {
    let v = Vault::start().await;
    let listing = v.list_with_an_open_question().await;

    let undone = v.edit("name='Outages'", "name='Incidents'");
    assert_eq!(listed(listing).await.revision, undone);
    tokio::time::sleep(ASKS_AGAIN).await;
    let newest = v.edit("name='Incidents'", "name='Alarms'");
    tokio::time::sleep(ASKS_AGAIN).await;
    assert_eq!(v.questions(), 1);
    v.op.let_go();

    let listed = answer::<op::SplitList>(&v.s.other, &Default::default(), "the list").await;
    assert_eq!(listed.revision, newest);
    v.sorts_with(&listed).await;
    assert_eq!(v.questions(), 1);
    v.s.daemon.stop().await;
}

/// The user can answer before Rail has looked at the file again.
#[tokio::test]
async fn an_answer_for_earlier_settings_serves_the_newer_ones() {
    let v = Vault::start().await;
    let listing = v.list_with_an_open_question().await;

    let newest = v.edit("name='Outages'", "name='Alerts'");
    v.op.let_go();

    let listed = listed(listing).await;
    assert_eq!(listed.revision, newest);
    v.sorts_with(&listed).await;
    assert_eq!(v.questions(), 1);
    v.forgets_the_question().await;
    v.s.daemon.stop().await;
}

#[tokio::test]
async fn a_save_opens_no_second_question() {
    let v = Vault::start().await;
    v.op.hold();
    let older = answer::<op::SplitPut>(&v.s.client, &v.s.new_split(), "a split edit").await;
    until(|| v.questions() == 1, "the settings need the key").await;
    let mut edit = v.s.new_split();
    edit.definition.name = "Receipts".into();
    edit.expected_revision = older.revision;

    let newer = answer::<op::SplitPut>(&v.s.client, &edit, "a newer split edit").await;
    v.op.let_go();

    let listed = answer::<op::SplitList>(&v.s.other, &Default::default(), "the list").await;
    assert_eq!(listed.revision, newer.revision);
    v.sorts_with(&listed).await;
    assert_eq!(v.questions(), 1);
    v.s.daemon.stop().await;
}

/// Who refuses the key is not asked again at once, only because the file has changed.
#[tokio::test]
async fn a_refused_key_is_refused_for_the_newer_settings_too() {
    let v = Vault::start().await;
    let listing = v.list_with_an_open_question().await;

    let newest = v.edit("name='Outages'", "name='Alerts'");
    v.op.lock();
    v.op.let_go();

    let listed = listed(listing).await;
    assert_eq!(listed.revision, newest);
    let paused = listed.service_status.pause_reason;
    assert_eq!(paused, Some(SplitPauseReason::CredentialUnavailable));
    assert_eq!(v.questions(), 1);
    v.s.daemon.stop().await;
}

/// The user can unlock 1Password while the file has an error. Later settings ask again.
#[tokio::test]
async fn a_refusal_does_not_outlive_an_error_in_the_file() {
    let v = Vault::start().await;
    let listing = v.list_with_an_open_question().await;

    v.edit("enabled=true", "enabled=yes");
    let refused = tokio::time::timeout(BY_HAND, listing).await.unwrap();
    refused.unwrap().unwrap_err();
    v.op.lock();
    v.op.let_go();
    v.forgets_the_question().await;
    v.op.unlock();
    let newest = v.edit("enabled=yes", "enabled=true");

    let listed = answer::<op::SplitList>(&v.s.other, &Default::default(), "the list").await;
    assert_eq!(listed.revision, newest);
    v.sorts_with(&listed).await;
    v.s.daemon.stop().await;
}

/// The user takes the change back and refuses the question that is still on the screen. Rail
/// needs no key then. A change that comes later, maybe hours later, must not get that refusal.
#[tokio::test]
async fn a_refusal_that_no_settings_wait_for_does_not_count_later() {
    let v = Vault::start().await;
    let listing = v.list_with_an_open_question().await;
    let undone = v.edit("name='Outages'", "name='Incidents'");
    assert_eq!(listed(listing).await.revision, undone);

    v.op.lock();
    v.op.let_go();
    let open = || v.s.daemon.runtime.has_an_open_key_question();
    until(|| !open(), "the refusal arrives").await;
    v.op.unlock();
    let newest = v.edit("name='Incidents'", "name='Alarms'");

    let listed = answer::<op::SplitList>(&v.s.other, &Default::default(), "the list").await;
    assert_eq!(listed.revision, newest);
    v.sorts_with(&listed).await;
    assert_eq!(v.questions(), 2);
    v.s.daemon.stop().await;
}

/// Rail tries the same settings again every two seconds until the store takes them.
#[tokio::test]
async fn a_failure_of_the_store_opens_no_second_question() {
    let v = Vault::start().await;
    let listing = v.list_with_an_open_question().await;
    v.sql(
        "CREATE TRIGGER reject_split_reconcile BEFORE UPDATE OF config_revision ON split_runtime
         WHEN NEW.config_revision <> OLD.config_revision
         BEGIN SELECT RAISE(ABORT,'synthetic split reconciliation failure'); END;",
    );

    v.op.let_go();
    let refused = tokio::time::timeout(BY_HAND, listing).await.unwrap();
    assert_eq!(refused.unwrap().unwrap_err().code, ErrorCode::Store);
    tokio::time::sleep(ASKS_AGAIN).await;
    v.sql("DROP TRIGGER reject_split_reconcile");

    v.s.wait_for_pause(None).await;
    assert_eq!(v.questions(), 1);
    v.s.daemon.stop().await;
}

/// The question of the earlier settings stays open here until the end.
#[tokio::test]
async fn settings_with_another_key_do_not_wait_for_the_open_question() {
    let v = Vault::start().await;
    let listing = v.list_with_an_open_question().await;

    let newest = v.read_the_key_from(SecretsBackend::File);

    let listed = listed(listing).await;
    assert_eq!(listed.revision, newest);
    v.sorts_with(&listed).await;
    v.op.let_go();
    v.s.daemon.stop().await;
}

#[tokio::test]
async fn the_way_back_to_an_earlier_key_waits_for_its_open_question() {
    let v = Vault::start().await;
    let listing = v.list_with_an_open_question().await;
    v.read_the_key_from(SecretsBackend::File);
    let listed = listed(listing).await;
    v.sorts_with(&listed).await;

    let newest = v.read_the_key_from(SecretsBackend::OnePassword);
    tokio::time::sleep(ASKS_AGAIN).await;
    assert_eq!(v.questions(), 1);
    v.op.let_go();

    let listed = answer::<op::SplitList>(&v.s.other, &Default::default(), "the list").await;
    assert_eq!(listed.revision, newest);
    v.sorts_with(&listed).await;
    assert_eq!(v.questions(), 1);
    v.s.daemon.stop().await;
}

#[tokio::test]
async fn a_key_that_arrives_after_the_switch_off_is_not_kept() {
    let v = Vault::start().await;
    let listing = v.list_with_an_open_question().await;

    v.edit("enabled=true", "enabled=false");

    let listed = listed(listing).await;
    assert_eq!(listed.feature_state, SplitFeatureState::Disabled);
    tokio::time::sleep(ASKS_AGAIN).await;
    v.op.let_go();
    v.forgets_the_question().await;
    v.s.daemon.stop().await;
}

/// The withdrawal of the consent fails again and again here. The key does not wait for it.
#[tokio::test]
async fn a_key_is_not_kept_while_rail_cannot_withdraw_the_consent() {
    let v = Vault::start().await;
    v.op.hold();
    v.edit("name='Incidents'", "name='Outages'");
    until(|| v.questions() == 1, "the watch of the file needs the key").await;
    v.refuse_withdrawals();

    v.edit("enabled=true", "enabled=false");
    // The list waits until the watch gives up its question for the new settings. Then it applies
    // them itself, so it meets the failure and reports it.
    let request = Default::default();
    let listing = v.s.other.call::<op::SplitList>(&request);
    let listed = tokio::time::timeout(BY_HAND, listing).await;
    let error = listed.expect("the list still waits").unwrap_err();
    assert_eq!(error.detail.unwrap().get(), "storage_failed");
    v.drops_a_late_key().await;
}

/// The same when the list asked for the key itself. It reads in the file that the splits are off,
/// or it applies that and meets the failure.
#[tokio::test]
async fn a_key_for_a_list_is_not_kept_while_rail_cannot_withdraw_the_consent() {
    let v = Vault::start().await;
    let listing = v.list_with_an_open_question().await;
    v.refuse_withdrawals();

    v.edit("enabled=true", "enabled=false");
    let answer = tokio::time::timeout(BY_HAND, listing).await;
    match answer.expect("the list still waits").unwrap() {
        Ok(listed) => assert_eq!(listed.feature_state, SplitFeatureState::Disabled),
        Err(error) => assert_eq!(error.detail.unwrap().get(), "storage_failed"),
    }
    v.drops_a_late_key().await;
}

/// A repair asks for the key too. Settings that change meanwhile wait for the same answer.
#[tokio::test]
async fn the_question_of_a_repair_serves_newer_settings_too() {
    let v = Vault::start().await;
    v.op.hold();
    let repair = v.repair();
    until(|| v.questions() == 1, "the repair needs the key").await;

    let newest = v.edit("name='Incidents'", "name='Alarms'");
    tokio::time::sleep(ASKS_AGAIN).await;
    assert_eq!(v.questions(), 1);
    v.op.let_go();

    let state = repaired(repair).await;
    assert_eq!(state, SplitApplyState::SavedPendingReconcile);
    let listed = answer::<op::SplitList>(&v.s.other, &Default::default(), "the list").await;
    assert_eq!(listed.revision, newest);
    assert_eq!(v.questions(), 1);
    v.forgets_the_question().await;
    v.s.daemon.stop().await;
}

/// The user unlocks 1Password and saves the setup again. The refusal from before does not count.
#[tokio::test]
async fn a_repair_after_a_refusal_asks_again() {
    let v = Vault::start().await;
    v.op.lock();
    assert_eq!(repaired(v.repair()).await, SplitApplyState::RepairRequired);
    assert_eq!(v.questions(), 1);
    v.op.unlock();

    v.op.hold();
    let repair = v.repair();
    until(|| v.questions() == 2, "the second repair needs the key").await;
    // With other settings the repair ends here and sends no request to Jev.
    v.edit("name='Incidents'", "name='Alarms'");
    v.op.let_go();

    let state = repaired(repair).await;
    assert_eq!(state, SplitApplyState::SavedPendingReconcile);
    v.s.daemon.stop().await;
}

/// Rail looks at its settings while the question is open, and applies them again at the end of
/// the repair. The whole repair needs one answer.
#[tokio::test]
async fn a_repair_with_a_late_answer_opens_no_second_question() {
    let v = Vault::start().await;
    v.op.hold();
    let repair = v.repair();
    until(|| v.questions() == 1, "the repair needs the key").await;
    tokio::time::sleep(ASKS_AGAIN).await;
    v.op.let_go();

    repaired(repair).await;
    v.s.wait_for_pause(None).await;
    assert_eq!(v.questions(), 1);
    v.forgets_the_question().await;
    v.s.daemon.stop().await;
}

/// Rail opens the local work again after a repair that Jev has refused.
#[tokio::test]
async fn a_repair_that_jev_refuses_opens_no_second_question() {
    let v = Vault::with_jev(false).await;
    v.op.hold();
    let repair = v.repair();
    until(|| v.questions() == 1, "the repair needs the key").await;
    tokio::time::sleep(ASKS_AGAIN).await;
    v.op.let_go();

    assert_eq!(repaired(repair).await, SplitApplyState::RepairRequired);
    let refused = Some(SplitPauseReason::AuthFailed);
    v.s.wait_for_pause(refused).await;
    assert_eq!(v.questions(), 1);
    v.forgets_the_question().await;
    v.s.daemon.stop().await;
}

/// Two windows can save the setup at the same time. Only one of the repairs goes on to the end.
#[tokio::test]
async fn two_repairs_at_once_open_one_question() {
    let v = Vault::start().await;
    v.op.hold();
    let repairs = [v.repair(), v.repair()];
    until(|| v.questions() == 1, "the repairs need the key").await;
    tokio::time::sleep(ASKS_AGAIN).await;
    v.op.let_go();

    for repair in repairs {
        repaired(repair).await;
    }
    v.s.wait_for_pause(None).await;
    assert_eq!(v.questions(), 1);
    v.forgets_the_question().await;
    v.s.daemon.stop().await;
}

/// Nobody answers the question. The saved setup is out of date, so its save does not wait.
#[tokio::test]
async fn a_repair_ends_when_other_settings_replace_the_saved_ones() {
    let v = Vault::start().await;
    v.op.hold();
    let repair = v.repair();
    until(|| v.questions() == 1, "the repair needs the key").await;

    let newest = v.read_the_key_from(SecretsBackend::File);

    let state = repaired(repair).await;
    assert_eq!(state, SplitApplyState::SavedPendingReconcile);
    let listed = answer::<op::SplitList>(&v.s.other, &Default::default(), "the list").await;
    assert_eq!(listed.revision, newest);
    v.op.let_go();
    v.s.daemon.stop().await;
}

/// Rail applies the saved settings first, and then shows the key to Jev.
#[tokio::test]
async fn a_repair_with_new_settings_opens_no_second_question() {
    let v = Vault::start().await;
    v.op.hold();
    let repair = v.repair_with(v.edit("name='Incidents'", "name='Alarms'"));
    until(|| v.questions() == 1, "the new settings need the key").await;
    v.op.let_go();

    repaired(repair).await;
    v.s.wait_for_pause(None).await;
    assert_eq!(v.questions(), 1);
    v.forgets_the_question().await;
    v.s.daemon.stop().await;
}

/// The user unlocks 1Password right after the refusal, and other settings are saved at once.
#[tokio::test]
async fn a_refusal_in_a_repair_does_not_count_for_the_next_settings() {
    let v = Vault::start().await;
    v.op.lock();
    assert_eq!(repaired(v.repair()).await, SplitApplyState::RepairRequired);
    assert_eq!(v.questions(), 1);
    v.op.unlock();

    let newest = v.edit("name='Incidents'", "name='Alarms'");
    let listed = answer::<op::SplitList>(&v.s.other, &Default::default(), "the list").await;

    assert_eq!(listed.revision, newest);
    assert_eq!(v.questions(), 2);
    v.s.daemon.stop().await;
}
