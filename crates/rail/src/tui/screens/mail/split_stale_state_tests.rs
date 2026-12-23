//! Config-only List answers from an inactive daemon after a Ready list, with a choice waiting,
//! and an older List of the running feature, palette split toggles that a List landing while the
//! palette is up must not reverse, and the cleanup entry, offered while saved split data remains.

use rail_core::auth::jev_key::{FileJevKeyStore, JevApiKey, JevKeyStore};
use rail_core::ops::op;
use rail_core::paths::write_private_atomic;
use rail_core::splits::{CredentialRef, SplitId, SplitViewRevision, hosted_consent};

use super::*;
use crate::cmd::mail::tests::built;
use crate::tui::modals::Modal;
use crate::tui::screens::mail::MailContext;

/// Accepts a Ready list at view revision 7, then chooses Jev setup settings, which stores the
/// choice and sends a List. Returns the Ready list the inactive answers are built from.
async fn settings_waiting_after_ready() -> (Fixture, SplitListResponse) {
    let mut f = Fixture::new().await;
    let read = f.screen.read_split_snapshot();
    settle(&mut f.screen, read).await;
    let mut ready = f.screen.split.snapshot.clone().unwrap();
    ready.view_revision.0 = 7;
    ready.feature_state = SplitFeatureState::Ready;
    f.screen.ctx.split_setup_recorded = true;
    drop(f.screen.split_listed(ready.clone()));
    let before = f.screen.split.latest_list;
    drop(f.screen.split_action(Action::SplitSetup).unwrap());
    assert!(
        matches!(f.screen.split.intent, Some(Intent::Settings)),
        "the settings choice waits for a List"
    );
    assert_ne!(
        f.screen.split.latest_list, before,
        "the choice sends a List"
    );
    (f, ready)
}

/// The inactive daemon's answer: configuration only, view revision 0.
fn inactive(
    ready: &SplitListResponse,
    state: SplitFeatureState,
    reason: SplitPauseReason,
) -> SplitListResponse {
    let mut answer = ready.clone();
    answer.view_revision.0 = 0;
    answer.feature_state = state;
    answer.service_status.pause_reason = Some(reason);
    answer
}

/// Delivers `list` as the answer to the newest List the screen sent.
fn answer_list(screen: &mut MailScreen, list: SplitListResponse) {
    let seq = screen.split.latest_list;
    drop(screen.split_event(SplitEvent::Command {
        seq,
        result: Ok(SplitReply::List(list)),
    }));
}

#[tokio::test]
async fn setup_required_after_ready_opens_settings_and_stops_rereading() {
    let (mut f, ready) = settings_waiting_after_ready().await;
    let setup = inactive(
        &ready,
        SplitFeatureState::SetupRequired,
        SplitPauseReason::SetupRequired,
    );
    answer_list(&mut f.screen, setup);
    assert!(f.screen.split.setup.is_some(), "setup opens");
    assert!(f.screen.split.intent.is_none());
    assert!(!f.screen.split.snapshot_due, "no reread is scheduled");
    f.stop().await;
}

#[tokio::test]
async fn paused_setup_after_ready_opens_repair_and_stops_rereading() {
    let (mut f, ready) = settings_waiting_after_ready().await;
    let paused = inactive(
        &ready,
        SplitFeatureState::Paused,
        SplitPauseReason::UnsupportedSetup,
    );
    answer_list(&mut f.screen, paused);
    assert!(f.screen.split.setup.is_some(), "repair opens");
    assert!(!f.screen.split.snapshot_due, "no reread is scheduled");
    f.stop().await;
}

#[tokio::test]
async fn inactive_reply_during_a_notification_is_read_again() {
    let (mut f, ready) = settings_waiting_after_ready().await;
    drop(f.screen.split_changed(SplitChangedNotice {
        view_revision: SplitViewRevision(8),
    }));
    let setup = inactive(
        &ready,
        SplitFeatureState::SetupRequired,
        SplitPauseReason::SetupRequired,
    );
    answer_list(&mut f.screen, setup.clone());
    assert!(
        f.screen.split.setup.is_none(),
        "a reply that a notification overtook is not applied"
    );
    assert!(
        f.screen.split.snapshot_due,
        "the overtaken reply is read again"
    );
    let overtaken = f.screen.split.latest_list;
    drop(f.screen.refresh_split_snapshot());
    assert_ne!(
        f.screen.split.latest_list, overtaken,
        "the reread sends a List"
    );
    answer_list(&mut f.screen, setup);
    assert!(f.screen.split.setup.is_some(), "the reread opens setup");
    assert!(
        !f.screen.split.snapshot_due,
        "no further reread is scheduled"
    );
    f.stop().await;
}

/// While Jev limits the rate, the running feature's own List says Paused as well, but with the
/// view revision of its store. One that is older than the Ready list is a late reply, not the
/// inactive daemon's answer.
#[tokio::test]
async fn an_older_paused_list_of_the_running_feature_is_read_again_and_not_applied() {
    let (mut f, ready) = settings_waiting_after_ready().await;
    let mut older = ready.clone();
    older.view_revision.0 -= 1;
    older.feature_state = SplitFeatureState::Paused;
    older.service_status.pause_reason = Some(SplitPauseReason::RateLimited);
    answer_list(&mut f.screen, older);
    assert!(f.screen.split.snapshot_due, "the late reply is read again");
    assert!(f.screen.split.setup.is_none(), "it opens nothing");
    let shown = f.screen.split.snapshot.as_ref().expect("the Ready list");
    assert_eq!(shown.feature_state, SplitFeatureState::Ready);
    f.stop().await;
}

/// Opens the palette and types `query`, which names the split toggle's entry.
fn palette_showing(screen: &mut MailScreen, query: &str) {
    drop(screen.act(Action::GlobalPalette));
    for c in query.chars() {
        drop(screen.update(Msg::Key(key(KeyCode::Char(c)))));
    }
    assert_first_entry(screen, query);
}

/// The open palette's first entry starts with `text`.
fn assert_first_entry(screen: &MailScreen, text: &str) {
    match &screen.modal {
        Some(Modal::Palette(p)) => assert!(p.shown()[0].text.starts_with(text), "{text}"),
        _ => panic!("palette"),
    }
}

/// Whether an Enable request for `enabled` is out.
fn enable_sent(screen: &MailScreen, enabled: bool) -> bool {
    screen
        .split
        .pending
        .values()
        .any(|p| matches!(p, Pending::Enable(e) if *e == enabled))
}

#[tokio::test]
async fn palette_enable_entry_never_disables_after_a_late_ready_list() {
    let mut f = Fixture::new().await;
    let read = f.screen.read_split_snapshot();
    settle(&mut f.screen, read).await;
    let mut ready = f.screen.split.snapshot.take().unwrap();
    ready.feature_state = SplitFeatureState::Ready;
    ready.view_revision.0 = 1;
    palette_showing(&mut f.screen, "Enable split inboxes");
    drop(f.screen.split_listed(ready.clone()));
    assert_first_entry(&f.screen, "Enable split inboxes");
    drop(f.screen.update(Msg::Key(key(KeyCode::Enter))));
    drop(f.screen.split_listed(ready));
    assert!(
        !f.screen
            .split
            .pending
            .values()
            .any(|p| matches!(p, Pending::Enable(false))),
        "Enable never disables"
    );
    assert!(
        !f.screen
            .split
            .pending
            .values()
            .any(|p| matches!(p, Pending::Enable(_))),
        "nothing is sent while sorting is on"
    );
    assert_eq!(f.screen.status.notice(), Some("Split inboxes enabled."));
    f.stop().await;
}

#[tokio::test]
async fn palette_disable_entry_keeps_its_direction() {
    let mut f = Fixture::new().await;
    let read = f.screen.read_split_snapshot();
    settle(&mut f.screen, read).await;
    let mut ready = f.screen.split.snapshot.clone().unwrap();
    ready.feature_state = SplitFeatureState::Ready;
    ready.view_revision.0 = 1;
    drop(f.screen.split_listed(ready.clone()));
    palette_showing(&mut f.screen, "Disable split inboxes");
    let mut disabled = ready;
    disabled.feature_state = SplitFeatureState::Disabled;
    disabled.view_revision.0 = 0;
    drop(f.screen.split_listed(disabled.clone()));
    assert_first_entry(&f.screen, "Disable split inboxes");
    drop(f.screen.update(Msg::Key(key(KeyCode::Enter))));
    drop(f.screen.split_listed(disabled));
    assert!(enable_sent(&f.screen, false), "Disable disables");
    assert!(!enable_sent(&f.screen, true), "Disable never enables");
    f.stop().await;
}

/// Sorting on in the fixture's files: the setup record, its key, consent and one split without a
/// question, so no conversation ever waits for a hosted answer.
fn sorting_on(paths: &Paths) {
    save_settings(paths, &sorting_settings(paths));
}

/// Stores a key, and gives the settings that sort with it into one split.
fn sorting_settings(paths: &Paths) -> String {
    let credential = CredentialRef::new();
    FileJevKeyStore::new(&paths.data_dir)
        .put(
            &credential,
            &JevApiKey::new("synthetic-palette-key").unwrap(),
        )
        .unwrap();
    let split = SplitId::new();
    format!(
        "{CONFIG}[split_inboxes]\nenabled=true\naccounts=['w@example.com']\n[split_inboxes.setup]\nsetup_version=1\ncredential_backend='file'\ncredential_ref='{credential}'\n[[split_inboxes.splits]]\nid='{split}'\nname='Senders'\nquestion=''\nfilter='from:<sender@example.com>'\n"
    )
}

/// Saves the settings in one step, so that a running daemon never reads a part of them, and the
/// consent that they need.
fn save_settings(paths: &Paths, text: &str) {
    write_private_atomic(&paths.config_file(), text.as_bytes()).unwrap();
    let config = rail_core::config::load(&paths.config_file()).unwrap();
    hosted_consent::record_fixture_consent(paths, &config.split_inboxes).unwrap();
}

/// Whether the config file still has sorting on. A disable request writes it off before the daemon
/// answers.
fn sorting_on_in_config(paths: &Paths) -> bool {
    let config = rail_core::config::load(&paths.config_file()).unwrap();
    config.split_inboxes.enabled
}

/// Starts the fixture's daemon again over its files with sorting on, and waits until the daemon
/// itself lists sorting as Ready. The screen has sent nothing yet.
async fn restart_daemon_with_sorting_on(f: &mut Fixture) {
    f.stop().await;
    sorting_on(&f.paths);
    let context = DaemonContext::new(f.paths.clone(), Arc::new(|_, _| Ok(())))
        .unwrap()
        .with_token_url(Some("http://127.0.0.1:9/token".into()))
        .with_gmail_url(Some("http://127.0.0.1:9/gmail/".into()))
        .with_graph_url(Some("http://127.0.0.1:9/graph/".into()));
    let server = Server::bind(context, ServeConfig::default()).await.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    f.stop = Some(stop);
    f.task = Some(tokio::spawn(server.run_until(async {
        let _ = stopped.await;
    })));
    let connector = Connector::new(
        f.paths.clone(),
        Arc::new(|| Err(OpError::internal("fixture daemon stopped"))),
    );
    let list = SplitListRequest::default();
    tokio::time::timeout(Duration::from_secs(10), async {
        while connector
            .call::<op::SplitList>(&list)
            .await
            .unwrap()
            .feature_state
            != SplitFeatureState::Ready
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the daemon lists sorting as Ready");
}

/// The issue's steps: sorting is on, the screen's first List is held, the palette opens on
/// "Enable split inboxes", the daemon's Ready answer lands while it is up, and Enter selects the
/// entry. The end checks the daemon's side, and the palette's Disable shows that check can fail.
#[tokio::test]
async fn palette_enable_never_disables_when_the_delayed_first_reply_lands_while_it_is_open() {
    let mut f = Fixture::new().await;
    restart_daemon_with_sorting_on(&mut f).await;
    let held = f.screen.read_split_snapshot();
    palette_showing(&mut f.screen, "Enable split inboxes");
    let answer = execute(held).await;
    drop(deliver(&mut f.screen, answer));
    assert!(
        f.screen.split_enabled(),
        "the delayed reply says sorting is on"
    );
    assert_first_entry(&f.screen, "Enable split inboxes");
    let read = f.screen.update(Msg::Key(key(KeyCode::Enter)));
    assert!(!enable_sent(&f.screen, false), "Enter sends no disable");
    let answer = execute(read).await;
    let rest = deliver(&mut f.screen, answer);
    assert!(!enable_sent(&f.screen, false), "Enable never disables");
    assert!(
        !enable_sent(&f.screen, true),
        "nothing is sent while sorting is on"
    );
    settle(&mut f.screen, rest).await;
    assert!(sorting_on_in_config(&f.paths), "sorting stays on");
    assert_eq!(f.screen.status.notice(), Some("Split inboxes enabled."));
    palette_showing(&mut f.screen, "Disable split inboxes");
    let disable = f.screen.update(Msg::Key(key(KeyCode::Enter)));
    settle(&mut f.screen, disable).await;
    assert!(
        !sorting_on_in_config(&f.paths),
        "the palette's Disable reaches the daemon"
    );
    f.stop().await;
}

/// A finished Jev setup without a split definition: sorting off, the settings, and the record of
/// the key. The record names the file key store, which holds no key here, so the daemon's key step
/// deletes only the record.
const SETUP_WITHOUT_SPLITS: &str = "[split_inboxes]\nenabled=false\naccounts=['w@example.com']\ndaily_request_limit=100\n[split_inboxes.setup]\nsetup_version=1\ncredential_backend='file'\ncredential_ref='00000000-0000-4000-8000-000000000001'\n";

/// Starts Rail again: a new screen, with the context `rail` builds from the config file as it is
/// now, and the daemon's answer to its first List. The links, the opener and the clock stay the
/// fixture's.
async fn restart(f: &mut Fixture) {
    let text = std::fs::read_to_string(f.paths.config_file()).unwrap();
    let ctx = MailContext {
        link: f.screen.ctx.link.clone(),
        calendar: f.screen.ctx.calendar.clone(),
        opener: f.screen.ctx.opener.clone(),
        clock: f.screen.ctx.clock.clone(),
        ..built(&f.paths, &text)
    };
    f.screen = MailScreen::new(ctx, work_and_home());
    let read = f.screen.read_split_snapshot();
    settle(&mut f.screen, read).await;
    let snapshot = f.screen.split.snapshot.as_ref().expect("a List");
    assert_eq!(snapshot.feature_state, SplitFeatureState::Disabled);
    assert!(snapshot.definitions.is_empty());
}

/// A profile with sorting off whose Jev key and saved settings remain, just after a start.
async fn disabled_with_saved_key_and_settings() -> Fixture {
    let mut f = Fixture::new().await;
    std::fs::write(
        f.paths.config_file(),
        format!("{CONFIG}{SETUP_WITHOUT_SPLITS}"),
    )
    .unwrap();
    restart(&mut f).await;
    f
}

/// Opens the cleanup dialog, selects `items` (`k`, `d`), confirms with `y` and settles the reply.
async fn clean_up(f: &mut Fixture, items: &str) {
    let open = f.screen.split_action(Action::SplitCleanup).unwrap();
    settle(&mut f.screen, open).await;
    confirm_cleanup(f, items).await;
}

/// `clean_up` in the cleanup dialog that is already open.
async fn confirm_cleanup(f: &mut Fixture, items: &str) {
    assert!(
        matches!(f.screen.modal, Some(Modal::SplitCleanup(_))),
        "the cleanup dialog opens"
    );
    for item in items.chars() {
        assert!(
            f.screen
                .update(Msg::Key(key(KeyCode::Char(item))))
                .is_empty()
        );
    }
    let confirmed = f.screen.update(Msg::Key(key(KeyCode::Char('y'))));
    settle(&mut f.screen, confirmed).await;
    assert_eq!(
        f.screen.status.notice(),
        Some("Selected split items deleted.")
    );
}

#[tokio::test]
async fn split_cleanup_stays_available_after_key_only_cleanup_until_data_is_deleted() {
    let mut f = disabled_with_saved_key_and_settings().await;
    clean_up(&mut f, "k").await;
    assert!(
        f.screen.split_action_available(Action::SplitCleanup),
        "split data remains after a key-only cleanup"
    );
    clean_up(&mut f, "d").await;
    assert!(
        !f.screen.split_action_available(Action::SplitCleanup),
        "nothing is left to delete"
    );
    f.stop().await;
}

#[tokio::test]
async fn split_cleanup_disappears_after_key_and_data_are_deleted_together() {
    let mut f = disabled_with_saved_key_and_settings().await;
    clean_up(&mut f, "kd").await;
    assert!(
        !f.screen.split_action_available(Action::SplitCleanup),
        "nothing is left to delete"
    );
    f.stop().await;
}

/// A profile with sorting off, with the startup flags as `rail` sets them for a config that holds
/// only the record of the Jev key (as a data-only cleanup leaves it): the first flag set and the
/// second one clear. The fixture's config has no `[split_inboxes]` table, so the daemon's key step
/// deletes nothing.
async fn disabled_with_only_a_saved_key() -> Fixture {
    let mut f = Fixture::new().await;
    f.screen.ctx.split_setup_recorded = true;
    let read = f.screen.read_split_snapshot();
    settle(&mut f.screen, read).await;
    assert!(!f.screen.ctx.split_saved_data);
    assert!(f.screen.split_action_available(Action::SplitCleanup));
    f
}

#[tokio::test]
async fn split_cleanup_stays_offered_for_a_saved_key_after_the_setup_wizard_is_closed() {
    let mut f = disabled_with_only_a_saved_key().await;
    let wizard = f.opening().await;
    settle(&mut f.screen, wizard).await;
    assert!(f.screen.split.setup.is_some(), "the wizard opens");
    let closed = f.screen.update(Msg::Key(key(KeyCode::Esc)));
    settle(&mut f.screen, closed).await;
    assert!(f.screen.split.setup.is_none(), "Esc closes the wizard");
    assert!(
        f.screen.split_action_available(Action::SplitCleanup),
        "the key is still saved"
    );
    f.stop().await;
}

#[tokio::test]
async fn split_cleanup_disappears_after_the_key_of_a_key_only_config_is_deleted() {
    let mut f = disabled_with_only_a_saved_key().await;
    clean_up(&mut f, "k").await;
    assert!(
        !f.screen.split_action_available(Action::SplitCleanup),
        "nothing is left to delete"
    );
    f.stop().await;
}

/// Each restart reads the config that the cleanup before it left.
#[tokio::test]
async fn split_cleanup_is_offered_after_a_restart_until_the_data_is_deleted() {
    let mut f = disabled_with_saved_key_and_settings().await;
    clean_up(&mut f, "k").await;
    restart(&mut f).await;
    assert!(
        !f.screen.ctx.split_setup_recorded,
        "the key's record is gone"
    );
    assert!(
        f.screen.split_action_available(Action::SplitCleanup),
        "split data remains after a key-only cleanup"
    );
    clean_up(&mut f, "d").await;
    restart(&mut f).await;
    assert!(
        !f.screen.split_action_available(Action::SplitCleanup),
        "nothing is left to delete"
    );
    f.stop().await;
}

/// Another front end saves the settings of `sorting_on` while the daemon runs, without the split.
/// Reads the List until the daemon has taken the settings over: its answers are all that this
/// screen learns of them.
async fn setup_saved_elsewhere(f: &mut Fixture) {
    let settings = sorting_settings(&f.paths);
    let (setup, _) = settings.split_once("[[split_inboxes.splits]]").unwrap();
    save_settings(&f.paths, setup);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let read = f.screen.read_split_snapshot();
            settle(&mut f.screen, read).await;
            let snapshot = f.screen.split.snapshot.as_ref().expect("a List");
            assert!(snapshot.definitions.is_empty());
            if snapshot.feature_state == SplitFeatureState::Ready {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the daemon lists sorting as Ready");
}

/// Rail starts with no split settings, and another front end saves a setup while it runs. Sorting
/// is then turned off here, and the dialog that follows deletes the key alone.
#[tokio::test]
async fn split_cleanup_stays_offered_for_a_setup_that_another_front_end_saved_while_rail_ran() {
    let mut f = Fixture::new().await;
    assert!(!f.screen.ctx.split_setup_recorded && !f.screen.ctx.split_saved_data);
    setup_saved_elsewhere(&mut f).await;
    let disable = f.screen.split_action(Action::SplitToggle).unwrap();
    settle(&mut f.screen, disable).await;
    confirm_cleanup(&mut f, "k").await;
    assert!(
        f.screen.split_action_available(Action::SplitCleanup),
        "split data remains after a key-only cleanup"
    );
    clean_up(&mut f, "d").await;
    assert!(
        !f.screen.split_action_available(Action::SplitCleanup),
        "nothing is left to delete"
    );
    f.stop().await;
}
