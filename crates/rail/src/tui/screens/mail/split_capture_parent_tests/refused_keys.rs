//! A split action that has a key of its own says why it cannot start.

use super::super::super::super::Focus;
use super::*;

const INDEXING: &str = "Preparing the local split index. Try again when it is ready.";

fn list(state: SplitFeatureState, reason: Option<SplitPauseReason>) -> SplitListResponse {
    let mut snapshot = listing();
    snapshot.feature_state = state;
    snapshot.service_status.pause_reason = reason;
    snapshot
}

fn indexing() -> SplitListResponse {
    let reason = SplitPauseReason::ReconcilePending;
    list(SplitFeatureState::Paused, Some(reason))
}

/// The mail screen shows a custom split, and the daemon has sent this list.
fn in_a_split(list: SplitListResponse) -> CaptureFixture {
    let mut f = CaptureFixture::new();
    f.screen.scope = ScopeChoice::Split {
        id: list.definitions[0].id,
        name: "captured".into(),
    };
    drop(f.screen.split_listed(list));
    f
}

fn assert_refused(f: &mut CaptureFixture, action: Action, text: &str) {
    let state = f.screen.split.snapshot.as_ref().unwrap().feature_state;
    assert!(!f.screen.split_action_available(action), "{action:?}");

    assert!(f.screen.act(action).is_empty(), "{state:?} {action:?}");

    assert_eq!(f.screen.status.notice(), Some(text), "{state:?} {action:?}");
    assert!(f.screen.split.capture.is_none());
}

#[test]
fn split_capture_keys_say_why_they_cannot_start() {
    let off = "Enable split inboxes before using this action.";
    let paused = "Split routing is paused. Review split inbox settings.";
    let auth = Some(SplitPauseReason::AuthFailed);
    let changes = [Action::SplitMove, Action::SplitRemove, Action::SplitReset];
    let all = [&changes[..], &[Action::SplitRetry, Action::SplitExplain]].concat();
    let states = [
        (indexing(), INDEXING, changes.to_vec()),
        (
            list(SplitFeatureState::Paused, auth),
            paused,
            changes.to_vec(),
        ),
        (list(SplitFeatureState::Disabled, None), off, all.clone()),
        (list(SplitFeatureState::SetupRequired, None), off, all),
    ];
    for (list, text, actions) in states {
        for action in actions {
            assert_refused(&mut in_a_split(list.clone()), action, text);
        }
    }
}

/// A retry can start in every other pause, because the daemon answers whether it was queued.
#[test]
fn split_capture_retry_waits_for_the_index_only() {
    assert_refused(&mut in_a_split(indexing()), Action::SplitRetry, INDEXING);

    let reason = SplitPauseReason::AuthFailed;
    let mut f = in_a_split(list(SplitFeatureState::Paused, Some(reason)));
    assert!(f.screen.split_action_available(Action::SplitRetry));
    assert_eq!(f.screen.act(Action::SplitRetry).len(), 1);
}

#[test]
fn split_capture_key_works_when_the_index_is_ready() {
    let mut f = in_a_split(indexing());
    assert_refused(&mut f, Action::SplitMove, INDEXING);

    drop(f.screen.split_listed(listing()));

    assert_eq!(f.screen.act(Action::SplitMove).len(), 1);
    assert!(f.screen.split.capture.is_some());
}

/// The text is about the mail in front of the user and about the newest list.
#[test]
fn split_capture_keys_stay_silent_elsewhere() {
    for focus in [Focus::Compose, Focus::Sidebar] {
        let mut f = in_a_split(indexing());
        f.screen.focus = focus;
        assert!(f.screen.act(Action::SplitMove).is_empty());
        assert_eq!(f.screen.status.notice(), None, "{focus:?}");
    }
    let mut f = in_a_split(indexing());
    drop(f.screen.split_reconnected());
    assert!(f.screen.act(Action::SplitMove).is_empty());
    assert_eq!(f.screen.status.notice(), None);
}
