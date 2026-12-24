//! A keychain or 1Password can ask the user at each read of the Jev key, and Rail cannot take back
//! an open question. Settings that change meanwhile must not open another one for the same key.

use super::*;
use crate::auth::jev_key::open_jev_key_store;
use crate::config::Config;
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
        let s = Session::start_in(dir, paths, split, &provider).await;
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

    /// Change the file as an editor or `:time` does. The daemon does not know it.
    fn edit(&self, from: &str, to: &str) -> ConfigRevision {
        let file = self.s.paths.config_file();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains(from), "the file has {from}");
        let text = text.replace(from, to);
        std::fs::write(&file, &text).unwrap();
        ConfigRevision::from_bytes(text.as_bytes())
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
    assert_eq!(listed.service_status.pause_reason, None);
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
    assert_eq!(listed.service_status.pause_reason, None);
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
    assert_eq!(listed.service_status.pause_reason, None);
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

/// The question of the earlier settings stays open here until the end.
#[tokio::test]
async fn settings_with_another_key_do_not_wait_for_the_open_question() {
    let v = Vault::start().await;
    let listing = v.list_with_an_open_question().await;

    // The file store still has the key of the fixture. A setup records its consent first.
    let mut moved: Config = v.s.file();
    let setup = moved.split_inboxes.setup.as_mut().unwrap();
    setup.credential_backend = config::SecretsBackend::File;
    hosted_consent::record_fixture_consent(&v.s.paths, &moved.split_inboxes).unwrap();
    let newest = v.edit(
        "credential_backend='1password'",
        "credential_backend='file'",
    );

    let listed = listed(listing).await;
    assert_eq!(listed.revision, newest);
    assert_eq!(listed.service_status.pause_reason, None);
    v.op.let_go();
    v.s.daemon.stop().await;
}

#[tokio::test]
async fn a_key_that_arrives_after_the_switch_off_is_not_kept() {
    let v = Vault::start().await;
    let listing = v.list_with_an_open_question().await;

    v.edit("enabled=true", "enabled=false");

    let listed = listed(listing).await;
    assert_eq!(listed.feature_state, SplitFeatureState::Disabled);
    v.forgets_the_question().await;
    v.op.let_go();
    v.s.daemon.stop().await;
}
