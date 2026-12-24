//! The route window's renewal: what a newer view keeps, what a change forgets, when Rail asks
//! again by itself, what an Enter pressed meanwhile may apply, and why a control is unavailable.

use super::*;
use crate::tui::data::splits_link::SplitEffect;
use crate::tui::screens::mail::splits::{PREVIEW_RENEWAL_TICKS, RouteFocus};

#[path = "splits_renewal_keys_tests.rs"]
mod keys;
#[path = "splits_renewal_view_tests.rs"]
mod view;

const UPDATING: &str = "Preview: 4 conversations affected. Updating...";
const KEPT: &str = "Kept: Rail applies this when the update shows the same number.";
const CHANGED: &str = "The number changed. Enter applies the new number.";

/// A named change made to a window whose renewal is under way.
type Change = (&'static str, fn(&mut SplitUi));

fn sender_route() -> SplitUi {
    let mut ui = ui();
    assert!(ui.open_route(vec![thread(1)], Some(id(1)), Some(rules())));
    let route = ui.route_mut().unwrap();
    route.destination = Some(id(2));
    assert!(route.set_scope(SplitScope::Sender));
    route.focus = RouteFocus::Submit;
    ui
}

fn answer(view: i64, affected: u64) -> SplitReply {
    SplitReply::Preview(SplitRoutePreviewResponse {
        revision: listing().revision,
        view_revision: SplitViewRevision(view),
        rules_revision: RulesRevision(1),
        affected_conversations: affected,
        selected_outcomes: vec![included_outcome()],
    })
}

fn preview_ticket(effect: Option<SplitEffect>) -> u64 {
    let effect = effect.expect("a Preview is sent");
    assert!(
        matches!(effect.command, SplitCommand::Preview(_)),
        "only a read is sent"
    );
    effect.ticket
}

fn route_request(effect: Option<SplitEffect>) -> SplitRouteRequest {
    match effect.expect("a Route is sent").command {
        SplitCommand::Route(request) => request,
        _ => panic!("the confirmed preview is applied as a Route"),
    }
}

/// A current preview of `affected` conversations at `view`.
fn shown(ui: &mut SplitUi, view: i64, affected: u64) {
    let ticket = preview_ticket(ui.preview_route());
    assert!(
        ui.finish(ticket, Ok(answer(view, affected)))
            .effect
            .is_none()
    );
    assert!(ui.route().unwrap().preview.is_some());
}

/// A notice of a newer view, as the parent forwards it.
fn retire(ui: &mut SplitUi, view: i64) {
    assert!(ui.observe_changed(SplitViewRevision(view)).refresh);
    ui.refresh_view();
}

fn at(view: i64) -> SplitListResponse {
    let mut value = listing();
    value.view_revision = SplitViewRevision(view);
    value
}

fn fresh(ui: &mut SplitUi, view: i64) {
    ui.refresh(at(view));
}

fn drawn(ui: &SplitUi) -> String {
    snapshot(90, 24, |frame| {
        ui.view(frame, frame.area(), &Theme::default(), Icons::Ascii);
    })
}

fn last(ui: &SplitUi) -> Option<u64> {
    ui.route()?.renewal.last.as_ref().map(|last| last.affected)
}

fn wished(ui: &SplitUi) -> bool {
    ui.route().is_some_and(|route| route.renewal.wish.is_some())
}

fn enter(ui: &mut SplitUi) -> Option<SplitEffect> {
    ui.key(key(KeyCode::Enter)).effect
}

/// A newer view and the fresh list after it: the renewal is due.
fn due(ui: &mut SplitUi) {
    shown(ui, 1, 4);
    retire(ui, 2);
    fresh(ui, 2);
}

#[test]
fn split_renewal_newer_view_keeps_the_number_marked_as_updating() {
    let mut ui = sender_route();
    shown(&mut ui, 1, 4);
    retire(&mut ui, 2);
    assert!(ui.route().unwrap().preview.is_none(), "no current preview");
    assert_eq!(last(&ui), Some(4));
    let frame = drawn(&ui);
    assert!(frame.contains(UPDATING), "{frame}");
    assert!(!frame.contains("Preview required"), "{frame}");
    assert!(ui.submit_route().is_none(), "the old number is not applied");
    let mut counted = sender_route();
    shown(&mut counted, 1, 4);
    counted.invalidate_route_preview();
    counted.refresh_view();
    assert_eq!(last(&counted), Some(4), "a counter notice keeps it too");
    assert!(drawn(&counted).contains(UPDATING));
}

#[test]
fn split_renewal_a_change_of_a_field_or_of_the_rules_forgets_the_number() {
    let changes: [Change; 7] = [
        ("typing", |ui| {
            ui.route_mut().unwrap().focus = RouteFocus::Destination;
            ui.key(key(KeyCode::Char('N')));
        }),
        ("destination", |ui| {
            ui.route_mut().unwrap().focus = RouteFocus::Destination;
            ui.key(key(KeyCode::Down));
        }),
        ("paste", |ui| {
            ui.route_mut().unwrap().focus = RouteFocus::Destination;
            ui.paste("Needs");
        }),
        ("scope", |ui| {
            ui.route_mut().unwrap().focus = RouteFocus::Scope;
            ui.key(key(KeyCode::Left));
        }),
        ("rules", |ui| {
            let mut value = at(2);
            value.rules_revision = RulesRevision(2);
            ui.refresh(value);
        }),
        ("snapshot", |ui| ui.require_snapshot()),
        ("connection", |ui| drop(ui.connection_lost())),
    ];
    for (name, change) in changes {
        let mut ui = sender_route();
        shown(&mut ui, 1, 4);
        retire(&mut ui, 2);
        assert!(enter(&mut ui).is_none());
        assert!(wished(&ui), "{name}: Enter while updating is kept");
        change(&mut ui);
        assert_eq!(last(&ui), None, "{name} forgets the number");
        assert!(!wished(&ui), "{name} forgets the wish");
        assert!(!drawn(&ui).contains("Updating..."), "{name}");
        assert!(!drawn(&ui).contains(KEPT), "{name}");
    }
}

#[test]
fn split_renewal_waits_for_the_fresh_list_and_asks_for_the_same_choice() {
    let mut ui = sender_route();
    shown(&mut ui, 1, 4);
    retire(&mut ui, 2);
    for tick in 0..PREVIEW_RENEWAL_TICKS * 2 {
        assert!(ui.renew_preview(tick).is_none(), "the list is still read");
    }
    fresh(&mut ui, 2);
    assert!(drawn(&ui).contains(UPDATING));
    let effect = ui.renew_preview(100).expect("the fresh list renews it");
    let SplitCommand::Preview(request) = effect.command else {
        panic!("only a read is sent");
    };
    assert_eq!(request.threads, vec![thread(1)]);
    assert_eq!(request.source_split_id, Some(id(1)));
    assert_eq!(request.destination_split_id, Some(id(2)));
    assert_eq!(request.scope, SplitScope::Sender);
    assert_eq!(request.expected_revision, listing().revision);
    assert!(ui.renew_preview(101).is_none(), "one preview runs");
    assert!(drawn(&ui).contains(UPDATING), "still marked while it runs");
    assert!(ui.finish(effect.ticket, Ok(answer(2, 6))).effect.is_none());
    let frame = drawn(&ui);
    assert!(
        frame.contains("Preview: 6 conversations affected."),
        "{frame}"
    );
    assert!(!frame.contains("Updating..."), "{frame}");
    assert!(frame.contains("> Move") && !frame.contains("(unavailable)"));
    assert!(
        ui.renew_preview(200).is_none(),
        "a current preview is not renewed"
    );
}

#[test]
fn split_renewal_runs_at_most_once_per_interval() {
    const {
        assert!(
            PREVIEW_RENEWAL_TICKS > 1,
            "the interval spans several ticks"
        )
    };
    for start in [40, usize::MAX - 1] {
        let mut ui = sender_route();
        due(&mut ui);
        let ticket = preview_ticket(ui.renew_preview(start));
        retire(&mut ui, 3);
        assert!(ui.finish(ticket, Ok(answer(2, 4))).effect.is_none());
        assert!(
            ui.route().unwrap().preview.is_none(),
            "an older answer is kept out"
        );
        assert_eq!(last(&ui), Some(4));
        fresh(&mut ui, 3);
        for after in 1..PREVIEW_RENEWAL_TICKS {
            let tick = start.wrapping_add(after);
            assert!(
                ui.renew_preview(tick).is_none(),
                "tick {after} is too early"
            );
        }
        preview_ticket(ui.renew_preview(start.wrapping_add(PREVIEW_RENEWAL_TICKS)));
    }
}

#[test]
fn split_renewal_enter_on_preview_asks_at_once_and_applies_nothing() {
    let mut ui = sender_route();
    due(&mut ui);
    let ticket = preview_ticket(ui.renew_preview(0));
    retire(&mut ui, 3);
    ui.finish(ticket, Ok(answer(2, 4)));
    fresh(&mut ui, 3);
    assert!(drawn(&ui).contains("> Preview"));
    let ticket = preview_ticket(enter(&mut ui));
    assert!(
        ui.finish(ticket, Ok(answer(3, 4))).effect.is_none(),
        "a preview the user asked for applies nothing"
    );
    assert!(drawn(&ui).contains("> Move"));
}

#[test]
fn split_renewal_keeps_enter_while_the_list_is_read() {
    let mut ui = sender_route();
    shown(&mut ui, 1, 4);
    retire(&mut ui, 2);
    let frame = drawn(&ui);
    assert!(
        frame.contains("> Move") && !frame.contains("(unavailable)"),
        "{frame}"
    );
    assert!(enter(&mut ui).is_none(), "nothing is sent at once");
    assert!(wished(&ui));
    assert!(drawn(&ui).contains(KEPT), "{}", drawn(&ui));
    fresh(&mut ui, 2);
    let ticket = preview_ticket(ui.renew_preview(0));
    let request = route_request(ui.finish(ticket, Ok(answer(2, 4))).effect);
    assert_eq!(request.scope, SplitScope::Sender);
    assert_eq!(request.source_split_id, Some(id(1)));
    assert_eq!(request.destination_split_id, Some(id(2)));
    assert!(!wished(&ui));
    assert!(enter(&mut ui).is_none(), "one Enter applies once");
}

#[test]
fn split_renewal_keeps_enter_while_the_renewal_runs() {
    let mut ui = sender_route();
    due(&mut ui);
    let ticket = preview_ticket(ui.renew_preview(0));
    assert!(enter(&mut ui).is_none());
    assert!(wished(&ui));
    assert!(drawn(&ui).contains(KEPT));
    route_request(ui.finish(ticket, Ok(answer(2, 4))).effect);
}

#[test]
fn split_renewal_never_applies_a_number_the_user_has_not_seen() {
    let mut ui = sender_route();
    due(&mut ui);
    let ticket = preview_ticket(ui.renew_preview(0));
    assert!(enter(&mut ui).is_none());
    assert!(ui.finish(ticket, Ok(answer(2, 5))).effect.is_none());
    assert!(!wished(&ui));
    let frame = drawn(&ui);
    assert!(
        frame.contains("Preview: 5 conversations affected."),
        "{frame}"
    );
    assert!(frame.contains(CHANGED), "{frame}");
    let request = route_request(enter(&mut ui));
    assert_eq!(request.scope, SplitScope::Sender);
    assert!(!drawn(&ui).contains(CHANGED), "the Enter it asked for came");
}

/// The renewal answered 5 after the user saw 4, and the list is read once more.
fn second_number(ui: &mut SplitUi) {
    due(ui);
    let ticket = preview_ticket(ui.renew_preview(0));
    assert!(ui.finish(ticket, Ok(answer(2, 5))).effect.is_none());
    ui.refresh_view();
    let frame = drawn(ui);
    assert!(
        frame.contains("Preview: 5 conversations affected."),
        "{frame}"
    );
}

#[test]
fn split_renewal_an_enter_is_kept_for_the_number_on_the_screen() {
    let mut ui = sender_route();
    second_number(&mut ui);
    assert!(enter(&mut ui).is_none());
    assert!(drawn(&ui).contains(KEPT), "{}", drawn(&ui));
    retire(&mut ui, 3);
    fresh(&mut ui, 3);
    let ticket = preview_ticket(ui.renew_preview(PREVIEW_RENEWAL_TICKS));
    assert!(
        ui.finish(ticket, Ok(answer(3, 4))).effect.is_none(),
        "the user pressed Enter at 5, not at 4"
    );
    assert!(!wished(&ui));
    assert!(drawn(&ui).contains(CHANGED), "{}", drawn(&ui));
}

#[test]
fn split_renewal_an_enter_during_a_list_read_applies_when_the_number_stays() {
    let mut ui = sender_route();
    second_number(&mut ui);
    assert!(enter(&mut ui).is_none());
    fresh(&mut ui, 2);
    route_request(ui.renew_preview(1));
    assert!(!wished(&ui));
}

#[test]
fn split_renewal_an_enter_is_not_kept_while_the_window_shows_no_number() {
    let mut ui = sender_route();
    second_number(&mut ui);
    ui.observe_revisions(SplitViewRevision(3), RulesRevision(1));
    assert!(!drawn(&ui).contains("Preview:"), "{}", drawn(&ui));
    assert!(enter(&mut ui).is_none());
    assert!(!wished(&ui));
}

#[test]
fn split_renewal_a_newer_view_retires_the_changed_note_with_the_number() {
    let mut ui = sender_route();
    due(&mut ui);
    let ticket = preview_ticket(ui.renew_preview(0));
    assert!(enter(&mut ui).is_none());
    assert!(ui.finish(ticket, Ok(answer(2, 5))).effect.is_none());
    assert!(drawn(&ui).contains(CHANGED));
    retire(&mut ui, 3);
    let frame = drawn(&ui);
    assert!(
        frame.contains("Preview: 5 conversations affected. Updating..."),
        "{frame}"
    );
    assert!(
        !frame.contains(CHANGED),
        "the note was about a number now updating"
    );
}

/// The precedence reason of the last preview stays below its number while Rail renews it.
#[test]
fn split_renewal_keeps_the_reason_of_the_last_number() {
    let mut ui = sender_route();
    let ticket = preview_ticket(ui.preview_route());
    let SplitReply::Preview(mut value) = answer(1, 4) else {
        unreachable!("built as a Preview");
    };
    value.selected_outcomes[0].requested_effect_applied = false;
    value.selected_outcomes[0].destination_resolution = Some(SplitResolution {
        kind: ResolutionKind::Excluded,
        source: ResolutionSource::Conversation,
        probability: None,
        removal_safe: false,
    });
    assert!(
        ui.finish(ticket, Ok(SplitReply::Preview(value)))
            .effect
            .is_none()
    );
    let reason = "A conversation choice takes priority.";
    let before = drawn(&ui);
    assert!(before.contains(reason), "{before}");
    retire(&mut ui, 2);
    let after = drawn(&ui);
    assert!(after.contains(UPDATING), "{after}");
    let row = |frame: &str| frame.lines().position(|line| line.contains(reason));
    assert_eq!(row(&after), row(&before), "{after}");
}

#[test]
fn split_renewal_kept_enter_waits_for_the_list_when_its_preview_arrives_first() {
    let mut ui = sender_route();
    due(&mut ui);
    let ticket = preview_ticket(ui.renew_preview(0));
    assert!(enter(&mut ui).is_none());
    // The notice of the preview's own view arrives first; its list is still read.
    retire(&mut ui, 3);
    assert!(
        ui.finish(ticket, Ok(answer(3, 4))).effect.is_none(),
        "fenced"
    );
    assert!(wished(&ui), "kept while the list is read");
    assert!(ui.renew_preview(1).is_none());
    fresh(&mut ui, 3);
    route_request(ui.renew_preview(2));
    assert!(!wished(&ui));
}

#[test]
fn split_renewal_keeps_an_error_the_window_shows() {
    let mut ui = sender_route();
    shown(&mut ui, 1, 4);
    let effect = enter(&mut ui).expect("Move");
    assert!(matches!(effect.command, SplitCommand::Route(_)));
    ui.finish(effect.ticket, Err(SplitErrorCode::StorageFailed));
    let error = ui.error().expect("the failed Move is shown");
    retire(&mut ui, 2);
    fresh(&mut ui, 2);
    preview_ticket(ui.renew_preview(0));
    assert_eq!(ui.error(), Some(error), "Rail's own read keeps it");
    assert!(drawn(&ui).contains(error));
}

#[test]
fn split_renewal_wish_ends_with_escape_an_error_or_a_refused_list() {
    let mut escaped = sender_route();
    shown(&mut escaped, 1, 4);
    retire(&mut escaped, 2);
    assert!(enter(&mut escaped).is_none());
    assert!(!escaped.key(key(KeyCode::Esc)).close);
    assert_eq!(escaped.page(), Page::Manage);
    assert!(escaped.route().is_none());

    let mut refused = sender_route();
    shown(&mut refused, 1, 4);
    retire(&mut refused, 2);
    assert!(enter(&mut refused).is_none());
    refused.snapshot_failed();
    assert!(!wished(&refused) && last(&refused).is_none());
    refused.snapshot_refreshing();
    fresh(&mut refused, 2);
    assert!(
        refused.renew_preview(0).is_none(),
        "a failed list is not renewed"
    );
}

#[test]
fn split_renewal_failed_preview_shows_its_error_once() {
    for (name, result) in [
        ("error", Err(SplitErrorCode::StorageFailed)),
        ("invalid", Ok(invalid(answer(2, 4)))),
    ] {
        let mut ui = sender_route();
        due(&mut ui);
        let ticket = preview_ticket(ui.renew_preview(0));
        assert!(enter(&mut ui).is_none());
        assert!(ui.finish(ticket, result).effect.is_none(), "{name}");
        assert!(!wished(&ui), "{name} drops the wish");
        assert!(ui.error().is_some(), "{name} is shown");
        let frame = drawn(&ui);
        assert!(frame.contains(ui.error().unwrap()), "{frame}");
        assert!(frame.contains("> Preview"), "{frame}");
        for tick in 1..PREVIEW_RENEWAL_TICKS * 4 {
            assert!(ui.renew_preview(tick).is_none(), "{name} is not repeated");
        }
        preview_ticket(enter(&mut ui));
    }
}

fn invalid(reply: SplitReply) -> SplitReply {
    let SplitReply::Preview(mut value) = reply else {
        unreachable!("built as a Preview");
    };
    value.revision = ConfigRevision::from_bytes(b"other definitions");
    SplitReply::Preview(value)
}

#[test]
fn split_renewal_remove_only_renews_and_applies_the_kept_enter() {
    let mut ui = ui();
    assert!(ui.open_remove(vec![thread(1)], id(1), Some(rules())));
    let route = ui.route_mut().unwrap();
    assert!(route.set_scope(SplitScope::Sender));
    route.focus = RouteFocus::Submit;
    shown(&mut ui, 1, 4);
    retire(&mut ui, 2);
    let frame = drawn(&ui);
    assert!(frame.contains(UPDATING), "{frame}");
    assert!(
        frame.contains("> Remove") && !frame.contains("(unavailable)"),
        "{frame}"
    );
    assert!(enter(&mut ui).is_none());
    fresh(&mut ui, 2);
    let ticket = preview_ticket(ui.renew_preview(0));
    let request = route_request(ui.finish(ticket, Ok(answer(2, 4))).effect);
    assert_eq!(request.destination_split_id, None);
    assert_eq!(request.source_split_id, Some(id(1)));
}

#[test]
fn split_renewal_destination_removed_during_the_renewal_stops_it() {
    let mut ui = sender_route();
    shown(&mut ui, 1, 4);
    retire(&mut ui, 2);
    assert!(enter(&mut ui).is_none());
    let mut value = at(2);
    value.revision = ConfigRevision::from_bytes(b"destination deleted");
    value.definitions.retain(|split| split.id != id(2));
    ui.refresh(value);
    assert!(!wished(&ui) && last(&ui).is_none());
    for tick in 0..PREVIEW_RENEWAL_TICKS * 2 {
        assert!(ui.renew_preview(tick).is_none());
    }
    let frame = drawn(&ui);
    assert!(!frame.contains("Updating..."), "{frame}");
    assert!(frame.contains("Move (unavailable)"), "{frame}");
    assert!(
        frame.contains("No split chosen. Tab to Find destination, then type a name."),
        "{frame}"
    );
}

#[test]
fn split_renewal_scope_change_during_the_renewal_asks_for_the_new_scope() {
    let mut ui = sender_route();
    shown(&mut ui, 1, 4);
    retire(&mut ui, 2);
    ui.route_mut().unwrap().focus = RouteFocus::Scope;
    assert!(
        ui.key(key(KeyCode::Right)).effect.is_none(),
        "fenced by the list"
    );
    assert_eq!(ui.route().unwrap().scope, SplitScope::Domain);
    assert_eq!(last(&ui), None);
    assert!(drawn(&ui).contains("Preview required before applying this rule."));
    fresh(&mut ui, 2);
    let effect = ui.renew_preview(0).expect("the scope change asked for it");
    let SplitCommand::Preview(request) = effect.command else {
        panic!("only a read is sent");
    };
    assert_eq!(request.scope, SplitScope::Domain);
}

#[test]
fn split_renewal_closed_window_sends_nothing() {
    let mut ui = sender_route();
    due(&mut ui);
    let ticket = preview_ticket(ui.renew_preview(0));
    assert!(!ui.key(key(KeyCode::Esc)).close, "back to Manage splits");
    assert!(ui.key(key(KeyCode::Esc)).close, "then back to the mail");
    for tick in 1..PREVIEW_RENEWAL_TICKS * 2 {
        assert!(ui.renew_preview(tick).is_none());
    }
    assert!(ui.finish(ticket, Ok(answer(2, 4))).effect.is_none());
}

const REASONS: [&str; 6] = [
    "No split chosen. Tab to Find destination, then type a name.",
    "Sorting is paused. Manage splits shows why.",
    "Select at most 100 conversations.",
    "A sender or domain rule needs one conversation.",
    "The source split is no longer available.",
    "Choose a different split.",
];

const READINESS: [&str; 3] = [
    "Refreshing split choices... Esc goes back.",
    "Saving or loading... Esc returns to mail.",
    "Manage splits to try again.",
];

/// The start of a sentence, which stays on one row when a narrow frame wraps or cuts it.
fn opening(sentence: &str) -> &str {
    &sentence[..16]
}

/// Every unavailable control in the window has its reason on the row before or after it.
fn assert_says_why(frame: &str, expected: &str, width: u16) {
    let lines: Vec<_> = frame.lines().collect();
    let mut found = false;
    for (at, line) in lines.iter().enumerate() {
        if !line.contains("(unavailable)") {
            continue;
        }
        found = true;
        let before = at.checked_sub(1).map_or("", |before| lines[before]);
        let after = lines.get(at + 1).copied().unwrap_or("");
        assert!(
            READINESS
                .iter()
                .any(|reason| before.contains(opening(reason)))
                || REASONS.iter().any(|reason| after.contains(opening(reason))),
            "a bare (unavailable):\n{frame}"
        );
    }
    assert!(found, "the control is unavailable:\n{frame}");
    let whole = crate::tui::text::width(expected) + 2 <= usize::from(width);
    let shown = if whole { expected } else { opening(expected) };
    assert!(frame.contains(shown), "{expected}:\n{frame}");
}

fn reason_states() -> Vec<(&'static str, SplitUi)> {
    let mut states = Vec::new();
    let mut chosen = ui();
    assert!(chosen.open_route(vec![thread(1)], Some(id(1)), Some(rules())));
    chosen.route_mut().unwrap().focus = RouteFocus::Submit;
    states.push((REASONS[0], chosen));
    let mut paused = sender_route();
    let mut value = listing();
    value.feature_state = SplitFeatureState::Paused;
    value.service_status.pause_reason = Some(SplitPauseReason::BudgetPaused);
    paused.refresh(value);
    states.push((REASONS[1], paused));
    let mut many = sender_route();
    let route = many.route_mut().unwrap();
    route.scope = SplitScope::Conversation;
    route.threads = (1..=101).map(thread).collect();
    states.push((REASONS[2], many));
    let mut two = sender_route();
    two.route_mut().unwrap().threads = vec![thread(1), thread(2)];
    states.push((REASONS[3], two));
    let mut gone = sender_route();
    let mut value = listing();
    value.definitions[0].enabled = false;
    gone.refresh(value);
    states.push((REASONS[4], gone));
    let mut pending = sender_route();
    preview_ticket(pending.preview_route());
    states.push((READINESS[1], pending));
    let mut refreshing = sender_route();
    refreshing.require_snapshot();
    states.push((READINESS[0], refreshing));
    states
}

#[test]
fn split_renewal_unavailable_main_control_says_why() {
    for (expected, ui) in reason_states() {
        for (width, height) in [(90, 24), (150, 40), (60, 18), (40, 10)] {
            for icons in [Icons::Ascii, Icons::Unicode] {
                let frame = snapshot(width, height, |frame| {
                    ui.view(frame, frame.area(), &Theme::default(), icons)
                });
                assert_says_why(&frame, expected, width);
            }
        }
    }
}

#[test]
fn split_renewal_no_split_reason_waits_until_the_focus_leaves_find_destination() {
    let mut ui = ui();
    assert!(ui.open_route(vec![thread(1)], Some(id(1)), Some(rules())));
    let frame = drawn(&ui);
    assert!(frame.contains("Move (unavailable)"), "{frame}");
    assert!(
        !frame.contains(REASONS[0]),
        "kept as the pinned snapshot draws it"
    );
    for _ in 0..3 {
        ui.key(key(KeyCode::Tab));
        assert_says_why(&drawn(&ui), REASONS[0], 90);
    }
}

/// A counter notice retires a running renewal; if that read then fails, its error is shown once
/// and Rail stops renewing, as for any failed preview.
#[test]
fn split_renewal_a_preview_retired_by_a_counter_notice_still_shows_its_failure() {
    for through_daemon in [false, true] {
        let mut ui = sender_route();
        due(&mut ui);
        let ticket = preview_ticket(ui.renew_preview(0));
        ui.invalidate_route_preview();
        ui.refresh_view();
        fresh(&mut ui, 2);
        ui.command_failed(ticket + 1, Some(SplitErrorCode::StorageFailed), "other");
        assert_eq!(
            ui.error(),
            None,
            "another ticket's failure is not this read's"
        );
        if through_daemon {
            ui.command_failed(ticket, Some(SplitErrorCode::StorageFailed), "store busy");
        } else {
            ui.finish(ticket, Err(SplitErrorCode::StorageFailed));
        }
        let error = ui.error().expect("the failure is shown");
        assert!(drawn(&ui).contains(error), "{}", drawn(&ui));
        for tick in 1..PREVIEW_RENEWAL_TICKS * 4 {
            assert!(ui.renew_preview(tick).is_none(), "tick {tick} asks nothing");
        }
        preview_ticket(enter(&mut ui));
    }
}

/// The retired read failed after the user changed the choice: the failure was for another
/// request, so the new choice keeps its own preview.
#[test]
fn split_renewal_a_retired_preview_of_an_old_choice_fails_quietly() {
    let mut ui = sender_route();
    due(&mut ui);
    let old = preview_ticket(ui.renew_preview(0));
    ui.invalidate_route_preview();
    ui.refresh_view();
    fresh(&mut ui, 2);
    ui.route_mut().unwrap().focus = RouteFocus::Scope;
    let new = preview_ticket(ui.key(key(KeyCode::Right)).effect);
    ui.command_failed(old, Some(SplitErrorCode::StorageFailed), "store busy");
    assert_eq!(ui.error(), None, "the failure was for the old choice");
    assert!(ui.finish(new, Ok(answer(2, 3))).effect.is_none());
    assert!(drawn(&ui).contains("Preview: 3 conversations affected."));
}

/// In Find destination the list under the field explains a name that matches no split.
#[test]
fn split_renewal_find_destination_says_when_no_split_matches() {
    let mut ui = ui();
    assert!(ui.open_route(vec![thread(1)], Some(id(1)), Some(rules())));
    for character in "Zzz".chars() {
        ui.key(key(KeyCode::Char(character)));
    }
    for (width, height) in [(90, 24), (150, 40)] {
        let frame = snapshot(width, height, |frame| {
            ui.view(frame, frame.area(), &Theme::default(), Icons::Ascii);
        });
        assert!(frame.contains("> Zzz"), "{frame}");
        assert!(frame.contains("Move (unavailable)"), "{frame}");
        assert!(frame.contains("No matching enabled splits."), "{frame}");
    }
}
