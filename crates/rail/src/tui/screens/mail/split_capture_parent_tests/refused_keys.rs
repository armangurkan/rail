//! A split action that has a key of its own says why it cannot start.

use super::super::super::super::Focus;
use super::*;

const INDEXING: &str = "Preparing the local split index. Try again when it is ready.";
const OFF: &str = "Enable split inboxes before using this action.";

fn list(state: SplitFeatureState, reason: Option<SplitPauseReason>) -> SplitListResponse {
    let mut snapshot = listing();
    snapshot.feature_state = state;
    snapshot.service_status.pause_reason = reason;
    snapshot
}

fn indexing() -> SplitListResponse {
    paused(SplitPauseReason::ReconcilePending)
}

fn paused(reason: SplitPauseReason) -> SplitListResponse {
    list(SplitFeatureState::Paused, Some(reason))
}

/// The mail screen shows this view, and the daemon has sent this list.
fn in_the_view(scope: ScopeChoice, list: SplitListResponse) -> CaptureFixture {
    let mut f = CaptureFixture::new();
    f.screen.scope = scope;
    drop(f.screen.split_listed(list));
    f
}

fn in_a_split(list: SplitListResponse) -> CaptureFixture {
    let split = ScopeChoice::Split {
        id: list.definitions[0].id,
        name: "captured".into(),
    };
    in_the_view(split, list)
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
    let details = "Split routing is paused. Open Manage split inboxes for details.";
    let changes = [Action::SplitMove, Action::SplitRemove, Action::SplitReset];
    let all = [&changes[..], &[Action::SplitRetry, Action::SplitExplain]].concat();
    let auth = paused(SplitPauseReason::AuthFailed);
    let limit = paused(SplitPauseReason::BudgetPaused);
    let wait = paused(SplitPauseReason::RateLimited);
    let states = [
        (indexing(), INDEXING, changes.to_vec()),
        (auth, details, changes.to_vec()),
        (limit, details, changes.to_vec()),
        (wait, details, changes.to_vec()),
        (list(SplitFeatureState::Disabled, None), OFF, all.clone()),
        (list(SplitFeatureState::SetupRequired, None), OFF, all),
    ];
    for (list, text, actions) in states {
        for action in actions {
            assert_refused(&mut in_a_split(list.clone()), action, text);
        }
    }
}

/// A finished index does not let Remove start in these views, so the text names the view. While
/// sorting is off there is no custom split to open, so that text comes first.
#[test]
fn split_capture_remove_names_the_view_that_it_needs() {
    let view = "Remove is available only in a custom split.";
    for scope in [ScopeChoice::Unified, ScopeChoice::Unsorted] {
        let wait = paused(SplitPauseReason::RateLimited);
        let off = list(SplitFeatureState::Disabled, None);
        let lists = [
            (listing(), view),
            (indexing(), view),
            (wait, view),
            (off, OFF),
        ];
        for (list, text) in lists {
            let mut f = in_the_view(scope.clone(), list);
            assert_refused(&mut f, Action::SplitRemove, text);
        }
    }
}

/// A retry can start in every other pause, because the daemon answers whether it was queued.
#[test]
fn split_capture_retry_waits_for_the_index_only() {
    assert_refused(&mut in_a_split(indexing()), Action::SplitRetry, INDEXING);

    let mut f = in_a_split(paused(SplitPauseReason::AuthFailed));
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
