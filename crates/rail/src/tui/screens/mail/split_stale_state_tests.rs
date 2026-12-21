//! Config-only List answers from an inactive daemon after a Ready list, with a choice waiting.

use rail_core::splits::SplitViewRevision;

use super::*;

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
