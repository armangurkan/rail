//! G1 pure-state acceptance: no live daemon, key store, or evaluator is used here.

use std::collections::BTreeMap;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rail_core::config::{FieldKeys, Icons};
use rail_core::ops::splits::*;
use rail_core::splits::*;

use super::splits::{EditorField, ManageAction, Page, SplitUi, visible_splits};
use crate::tui::data::splits_link::{SplitCommand, SplitReply};
use crate::tui::test_util::{key, snapshot};
use crate::tui::theme::Theme;

#[path = "splits_render_tests.rs"]
mod render;
use render::assert_styled;

#[path = "splits_creation_tests.rs"]
mod creation;
#[path = "splits_input_tests.rs"]
mod input;
#[path = "splits_interaction_tests.rs"]
mod interactions;
#[path = "splits_ipc_tests.rs"]
mod ipc;
#[path = "splits_link_tests.rs"]
mod link;
#[path = "splits_readiness_tests.rs"]
mod readiness;
#[path = "splits_reconnect_tests.rs"]
mod reconnect;
#[path = "splits_teach_tests.rs"]
mod teach;
#[path = "splits_teach_bulk_tests.rs"]
mod teach_bulk;

fn fitted_box_size(page: &str) -> (usize, usize) {
    let lines: Vec<_> = page.lines().collect();
    let top = lines
        .iter()
        .position(|line| line.contains('┌'))
        .expect("top border");
    let bottom = lines
        .iter()
        .position(|line| line.contains('└'))
        .expect("bottom border");
    for line in &lines[top + 1..bottom] {
        assert!(
            !line.trim().trim_matches('│').trim().is_empty(),
            "Empty row inside dialog:\n{page}"
        );
    }
    (lines[top].trim().chars().count(), bottom - top + 1)
}

fn id(n: u8) -> SplitId {
    format!("00000000-0000-4000-8000-{n:012}").parse().unwrap()
}

fn definition(n: u8, name: &str) -> SplitDefinition {
    SplitDefinition {
        id: id(n),
        name: name.into(),
        question: "Invoices and receipts".into(),
        filter: String::new(),
        enabled: true,
        hide_empty: false,
        remove_from_unsorted: true,
        lower: 0.3,
        upper: 0.7,
    }
}

fn listing() -> SplitListResponse {
    SplitListResponse {
        revision: ConfigRevision::from_bytes(b"original"),
        view_revision: SplitViewRevision(1),
        rules_revision: RulesRevision(1),
        feature_state: SplitFeatureState::Ready,
        definitions: vec![definition(1, "Billing"), definition(2, "Needs reply")],
        counts: SplitCounts {
            unsorted: Some(3),
            splits: BTreeMap::from([(id(1), Some(1)), (id(2), None)]),
        },
        service_status: SplitServiceStatus {
            pause_reason: None,
            model: "jev-1.14.0".into(),
            pending_count: 2,
            error_count: 0,
            requests_started_today: 1,
            daily_request_limit: 100,
            next_retry_at: None,
            budget_reset_at: 1_800_000_000,
        },
    }
}

fn thread(n: i64) -> ThreadRef {
    serde_json::from_value(
        serde_json::json!({"account_id":1,"account_address":"reader@example.test",
        "thread_id":n,"remote_thread_id":format!("thread-{n}"),
        "incarnation":"00000000-0000-4000-8000-000000000099"}),
    )
    .unwrap()
}

fn rules() -> SplitRulesListResponse {
    SplitRulesListResponse {
        revision: listing().revision,
        view_revision: SplitViewRevision(1),
        rules_revision: RulesRevision(1),
        routing_sender: Some(RoutingSender {
            address: "billing@example.test".into(),
            domain: "example.test".into(),
        }),
        applicable_rules: vec![],
        question_versions: Default::default(),
        resolutions: BTreeMap::new(),
    }
}

fn ui() -> SplitUi {
    SplitUi::new(listing(), FieldKeys::Readline)
}

fn included_outcome() -> RouteOutcome {
    RouteOutcome {
        thread: thread(1),
        source_resolution: None,
        destination_resolution: Some(SplitResolution {
            kind: ResolutionKind::Included,
            source: ResolutionSource::Sender,
            probability: None,
            removal_safe: true,
        }),
        requested_effect_applied: true,
    }
}

#[test]
fn split_u03_reorder_uses_current_ids_and_keeps_selection_after_refresh() {
    let mut ui = ui();
    ui.select(id(2));
    let mut updated = listing();
    updated.definitions.reverse();
    updated.definitions[0].name = "Answered".into();
    updated.revision = ConfigRevision::from_bytes(b"external edit");
    ui.refresh(updated.clone());
    assert_eq!(ui.selected_id(), Some(id(2)));
    let effect = ui.manage(ManageAction::Down).unwrap();
    let SplitCommand::Reorder(request) = effect.command else {
        panic!("reorder required")
    };
    assert_eq!(request.split_ids, vec![id(1), id(2)]);
    assert_eq!(request.expected_revision, updated.revision);
    assert!(
        ui.manage(ManageAction::Down).is_none(),
        "busy is single flight"
    );
}

#[test]
fn split_u03_remote_delete_does_not_write_replacement_index() {
    let mut ui = ui();
    ui.select(id(2));
    ui.manage(ManageAction::Edit);
    let mut updated = listing();
    updated.definitions[1] = definition(3, "Replacement");
    ui.refresh(updated);
    assert!(ui.save_editor().is_none());
    assert!(ui.error().is_some());
    assert_eq!(ui.editor().unwrap().id, id(2));
}

#[test]
fn split_u03_failed_save_retains_draft_and_requires_deliberate_reapply() {
    let mut ui = ui();
    ui.manage(ManageAction::Edit);
    ui.editor_mut().unwrap().set(EditorField::Name, "Receipts");
    let effect = ui.save_editor().unwrap();
    let outcome = ui.finish(effect.ticket, Err(SplitErrorCode::Conflict));
    assert!(outcome.notice.is_none());
    assert_eq!(ui.editor().unwrap().name.value(), "Receipts");
    assert!(
        ui.save_editor().is_none(),
        "a conflict requires fresh state first"
    );
    let mut next = listing();
    next.revision = ConfigRevision::from_bytes(b"new");
    ui.refresh(next);
    assert!(ui.save_editor().is_some());
}

#[test]
fn split_editor_rechecks_peer_changes_after_reconnect_and_before_reapply() {
    let mut ui = ui();
    ui.manage(ManageAction::Edit);
    let draft = ui.editor_mut().unwrap();
    draft.set(EditorField::Name, "My receipts");
    draft.set(EditorField::Lower, "-");
    draft.focus = EditorField::Save;
    ui.connection_lost();
    assert!(ui.save_editor().is_none());

    let mut peer = listing();
    peer.revision = ConfigRevision::from_bytes(b"local filter and disabled");
    peer.definitions[0].question.clear();
    peer.definitions[0].filter = "from:receipts@example.test".into();
    peer.definitions[0].enabled = false;
    peer.definitions[0].hide_empty = true;
    peer.definitions[0].remove_from_unsorted = false;
    peer.definitions[0].upper = 0.9;
    ui.refresh(peer.clone());
    assert!(ui.key(key(KeyCode::Enter)).effect.is_none());
    let reviewed = ui.editor().unwrap();
    assert!(!reviewed.fields().contains(&EditorField::Question));
    assert_eq!(reviewed.filter.value(), peer.definitions[0].filter);
    assert_eq!(reviewed.focus, EditorField::Name);
    assert!(ui.key(key(KeyCode::Enter)).effect.is_none());

    ui.editor_mut().unwrap().focus = EditorField::Save;
    assert!(ui.key(key(KeyCode::Enter)).effect.is_none());
    let incomplete = ui.editor().unwrap();
    assert_eq!(incomplete.focus, EditorField::Lower);
    assert!(incomplete.fields().contains(&EditorField::Lower));
    let frame = snapshot(110, 40, |frame| {
        ui.view(frame, frame.area(), &Theme::default(), Icons::Ascii)
    });
    assert!(frame.contains("Below this: no") && frame.contains("Enter a finite value"));
    ui.editor_mut().unwrap().set(EditorField::Lower, "0.4");

    peer.revision = ConfigRevision::from_bytes(b"semantic criterion restored");
    peer.definitions[0].question = "Does the sender attach a receipt?".into();
    ui.refresh(peer.clone());
    ui.editor_mut().unwrap().focus = EditorField::Save;
    assert!(ui.key(key(KeyCode::Enter)).effect.is_none());
    assert!(
        ui.editor()
            .unwrap()
            .fields()
            .contains(&EditorField::Question)
    );
    ui.editor_mut().unwrap().focus = EditorField::Save;
    let effect = ui.key(key(KeyCode::Enter)).effect.unwrap();
    let SplitCommand::Put(request) = effect.command else {
        panic!("reviewed draft should save once");
    };
    assert_eq!(request.expected_revision, peer.revision);
    let expected = SplitDefinition {
        name: "My receipts".into(),
        lower: 0.4,
        ..peer.definitions.remove(0)
    };
    assert_eq!(request.definition, expected);
}

#[test]
fn split_u03_delete_cancel_is_safe_and_toggle_is_reversible() {
    let mut ui = ui();
    assert!(ui.manage(ManageAction::Delete).is_none());
    assert!(matches!(ui.page(), Page::Delete { confirm: false, .. }));
    assert!(ui.key(key(KeyCode::Enter)).effect.is_none());
    assert!(matches!(ui.page(), Page::Manage));
    let effect = ui.manage(ManageAction::Toggle).unwrap();
    let SplitCommand::Put(request) = effect.command else {
        panic!("put required")
    };
    assert!(!request.create);
    assert!(!request.definition.enabled);
    assert_eq!(request.definition.id, id(1));
}

#[test]
fn split_u04_route_is_one_atomic_request_and_defaults_to_conversation() {
    let mut ui = ui();
    assert!(ui.open_route(vec![thread(1)], Some(id(1)), Some(rules())));
    ui.route_mut().unwrap().destination = Some(id(2));
    let effect = ui.submit_route().unwrap();
    let SplitCommand::Route(request) = effect.command else {
        panic!("route required")
    };
    assert_eq!(request.source_split_id, Some(id(1)));
    assert_eq!(request.destination_split_id, Some(id(2)));
    assert_eq!(request.scope, SplitScope::Conversation);
    assert_eq!(request.threads, vec![thread(1)]);
}

#[test]
fn split_u04_unsorted_add_has_no_synthetic_source_and_remove_has_no_destination() {
    let mut ui = ui();
    ui.open_route(vec![thread(1)], None, Some(rules()));
    ui.route_mut().unwrap().destination = Some(id(2));
    let SplitCommand::Route(add) = ui.submit_route().unwrap().command else {
        panic!()
    };
    assert!(add.source_split_id.is_none());
    let mut ui = self::ui();
    ui.open_remove(vec![thread(1)], id(1), Some(rules()));
    let SplitCommand::Route(remove) = ui.submit_route().unwrap().command else {
        panic!()
    };
    assert!(remove.destination_split_id.is_none());
}

#[test]
fn split_u04_bulk_and_missing_anchor_cannot_widen_scope() {
    let mut ui = ui();
    ui.open_route(vec![thread(1), thread(2)], None, Some(rules()));
    assert!(!ui.route_mut().unwrap().set_scope(SplitScope::Sender));
    assert_eq!(ui.route().unwrap().scope, SplitScope::Conversation);
    let mut ui = self::ui();
    ui.open_route(vec![thread(1)], None, None);
    assert!(!ui.route_mut().unwrap().set_scope(SplitScope::Domain));
}

#[test]
fn split_u04_broad_scope_requires_matching_preview_and_truthful_outcome() {
    let mut ui = ui();
    ui.open_route(vec![thread(1)], Some(id(1)), Some(rules()));
    let route = ui.route_mut().unwrap();
    route.destination = Some(id(2));
    assert!(route.set_scope(SplitScope::Sender));
    assert!(ui.submit_route().is_none());
    let preview = ui.preview_route().unwrap();
    let outcome = RouteOutcome {
        thread: thread(1),
        source_resolution: None,
        destination_resolution: Some(SplitResolution {
            kind: ResolutionKind::Excluded,
            source: ResolutionSource::Conversation,
            probability: None,
            removal_safe: false,
        }),
        requested_effect_applied: false,
    };
    ui.finish(
        preview.ticket,
        Ok(SplitReply::Preview(SplitRoutePreviewResponse {
            revision: listing().revision,
            view_revision: SplitViewRevision(2),
            rules_revision: RulesRevision(1),
            affected_conversations: 7,
            selected_outcomes: vec![outcome.clone()],
        })),
    );
    let effect = ui.submit_route().unwrap();
    let result = ui.finish(
        effect.ticket,
        Ok(SplitReply::Route(SplitRouteResponse {
            view_revision: SplitViewRevision(3),
            rules_revision: RulesRevision(2),
            undo_token: UndoToken::new(),
            affected_conversations: 7,
            selected_outcomes: vec![outcome],
        })),
    );
    let notice = result.notice.unwrap();
    assert_eq!(
        notice.text,
        "Rule saved. A conversation choice takes priority."
    );
    assert!(notice.undo_token.is_some());
    assert!(!notice.text.starts_with("Moved"));
}

#[test]
fn split_u04_changed_destination_invalidates_preview() {
    let mut ui = ui();
    ui.open_route(vec![thread(1)], None, Some(rules()));
    ui.route_mut().unwrap().destination = Some(id(1));
    ui.route_mut().unwrap().set_scope(SplitScope::Domain);
    let effect = ui.preview_route().unwrap();
    ui.route_mut().unwrap().destination = Some(id(2));
    ui.finish(
        effect.ticket,
        Ok(SplitReply::Preview(SplitRoutePreviewResponse {
            revision: listing().revision,
            view_revision: SplitViewRevision(1),
            rules_revision: RulesRevision(1),
            affected_conversations: 4,
            selected_outcomes: vec![included_outcome()],
        })),
    );
    assert!(ui.submit_route().is_none());
}

#[test]
fn split_u04_reset_names_scope_and_undo_is_an_effect_not_a_second_stack() {
    let mut ui = ui();
    ui.open_rules(thread(1), rules());
    let effect = ui.reset_rules(None, SplitScope::Conversation).unwrap();
    let SplitCommand::Reset(request) = effect.command else {
        panic!()
    };
    assert!(request.split_id.is_none());
    assert_eq!(request.scope, SplitScope::Conversation);
    ui.finish(effect.ticket, Err(SplitErrorCode::StorageFailed));
    let token = UndoToken::new();
    let effect = ui.undo(token).unwrap();
    let SplitCommand::Undo(request) = effect.command else {
        panic!()
    };
    assert_eq!(request.undo_token, token);
    let outcome = ui.finish(effect.ticket, Err(SplitErrorCode::UndoConflict));
    assert!(outcome.notice.is_none());
    assert!(ui.error().unwrap().contains("choices changed"));
}

#[test]
fn split_u05_busy_escape_closes_and_late_reply_cannot_reopen_or_report_success() {
    let mut ui = ui();
    let effect = ui.manage(ManageAction::Toggle).unwrap();
    assert!(ui.key(key(KeyCode::Esc)).close);
    let result = ui.finish(
        effect.ticket,
        Ok(SplitReply::Put(SplitPutResponse {
            revision: listing().revision,
            definition: definition(1, "Billing"),
            state: SplitApplyState::Applied,
        })),
    );
    assert!(result.notice.is_none());
}

#[test]
fn split_u06_unknown_counts_and_selected_empty_rows_remain_visible() {
    let mut listing = listing();
    for split in &mut listing.definitions {
        split.hide_empty = true;
    }
    listing.counts.splits.insert(id(1), Some(0));
    assert_eq!(visible_splits(&listing, Some(id(1))), vec![id(1), id(2)]);
    assert_eq!(visible_splits(&listing, None), vec![id(2)]);
    let ui = SplitUi::new(listing, FieldKeys::Readline);
    let rendered = snapshot(90, 24, |frame| {
        ui.view(frame, frame.area(), &Theme::default(), Icons::Ascii)
    });
    assert!(rendered.contains("..."));
    assert!(rendered.contains('0'));
}

#[test]
fn split_u08_text_input_multiline_save_focus_and_discard_are_modal() {
    let mut ui = ui();
    ui.manage(ManageAction::New);
    ui.editor_mut()
        .unwrap()
        .set(EditorField::Name, "Billing two");
    ui.editor_mut().unwrap().focus = EditorField::Question;
    ui.key(key(KeyCode::Char('q')));
    ui.key(key(KeyCode::Enter));
    ui.key(key(KeyCode::Char('m')));
    assert_eq!(ui.editor().unwrap().question.value(), "q\nm");
    assert!(ui.key(key(KeyCode::Esc)).effect.is_none());
    assert!(matches!(ui.page(), Page::Discard { discard: false }));
    ui.key(key(KeyCode::Enter));
    assert_eq!(ui.editor().unwrap().question.value(), "q\nm");
}

#[test]
fn split_u07_every_control_is_reachable_and_tiny_rendering_never_panics() {
    let mut ui = ui();
    ui.manage(ManageAction::New);
    ui.editor_mut().unwrap().advanced = true;
    for (width, height) in [
        (0, 0),
        (1, 1),
        (6, 3),
        (2, 2),
        (40, 10),
        (60, 18),
        (80, 24),
        (90, 24),
        (120, 40),
        (150, 40),
        (160, 48),
    ] {
        for icons in [Icons::Ascii, Icons::Unicode] {
            for _ in 0..16 {
                ui.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
                let drawn = snapshot(width, height, |frame| {
                    ui.view(frame, frame.area(), &Theme::default(), icons)
                });
                if width >= 40 && height >= 10 {
                    assert!(drawn.contains('>'), "focus lost at {width}x{height}");
                }
            }
        }
    }
}

#[test]
fn split_u07_ui_debug_does_not_expose_criteria_or_addresses() {
    let criterion = "qa-ui-criteria-08";
    let sender = "qa-ui-sender-08@example.test";
    let mut listing = listing();
    listing.definitions[0].question = criterion.into();
    let mut rules = rules();
    rules.routing_sender.as_mut().unwrap().address = sender.into();
    assert!(serde_json::to_string(&listing).unwrap().contains(criterion));
    assert!(serde_json::to_string(&rules).unwrap().contains(sender));
    let mut ui = SplitUi::new(listing, FieldKeys::Readline);
    ui.open_route(vec![thread(1)], None, Some(rules));
    ui.route_mut().unwrap().destination = Some(id(1));
    let effect = ui.preview_route().unwrap();
    let debug = format!("{ui:?} {effect:?}");
    ui.finish(effect.ticket, Err(SplitErrorCode::StorageFailed));
    let error = ui.error().expect("actual error path reached");
    assert!(error.contains("Could not save"));
    for private in [sender, criterion, "reader@example.test"] {
        assert!(!debug.contains(private) && !error.contains(private));
    }
}

#[test]
fn split_u03_invalid_fields_focus_the_error_without_dispatch() {
    let mut ui = ui();
    ui.manage(ManageAction::New);
    assert!(ui.save_editor().is_none());
    assert_eq!(ui.editor().unwrap().focus, EditorField::Name);
    ui.editor_mut().unwrap().set(EditorField::Name, "Billing");
    ui.editor_mut()
        .unwrap()
        .set(EditorField::Question, "Invoices");
    assert!(ui.save_editor().is_none(), "duplicate names refused");
    ui.editor_mut().unwrap().set(EditorField::Name, "Other");
    ui.editor_mut().unwrap().set(EditorField::Lower, "NaN");
    assert!(ui.save_editor().is_none());
    assert_eq!(ui.editor().unwrap().focus, EditorField::Lower);
    ui.editor_mut().unwrap().set(EditorField::Lower, "0.3");
    assert!(ui.save_editor().is_some());
}

#[test]
fn split_u04_error_keeps_route_selection_and_stale_ticket_cannot_clear_busy() {
    let mut ui = ui();
    ui.open_route(vec![thread(1)], None, Some(rules()));
    ui.route_mut().unwrap().destination = Some(id(2));
    let effect = ui.submit_route().unwrap();
    assert!(
        ui.finish(effect.ticket + 1, Err(SplitErrorCode::StorageFailed))
            .notice
            .is_none()
    );
    assert!(
        ui.submit_route().is_none(),
        "unrelated reply must not release busy"
    );
    ui.finish(effect.ticket, Err(SplitErrorCode::StorageFailed));
    assert_eq!(ui.route().unwrap().destination, Some(id(2)));
    assert_eq!(ui.route().unwrap().threads, vec![thread(1)]);
    assert!(ui.submit_route().is_some());
}

#[test]
fn split_u04_revision_refresh_invalidates_broad_preview() {
    let mut ui = ui();
    ui.open_route(vec![thread(1)], None, Some(rules()));
    ui.route_mut().unwrap().destination = Some(id(1));
    ui.route_mut().unwrap().set_scope(SplitScope::Sender);
    let effect = ui.preview_route().unwrap();
    ui.finish(
        effect.ticket,
        Ok(SplitReply::Preview(SplitRoutePreviewResponse {
            revision: listing().revision,
            view_revision: SplitViewRevision(1),
            rules_revision: RulesRevision(1),
            affected_conversations: 2,
            selected_outcomes: vec![included_outcome()],
        })),
    );
    assert!(ui.route().unwrap().preview.is_some());
    let mut refreshed = listing();
    refreshed.rules_revision = RulesRevision(2);
    ui.refresh(refreshed);
    assert!(ui.submit_route().is_none());
}

#[test]
fn split_u08_backtab_reaches_save_and_paste_never_dispatches_global_actions() {
    for keys in [FieldKeys::Basic, FieldKeys::Readline, FieldKeys::Vi] {
        let mut ui = SplitUi::new(listing(), keys);
        ui.manage(ManageAction::New);
        assert!(ui.paste("q:split-toggle\u{1b}[31m").effect.is_none());
        assert!(ui.editor().unwrap().name.value().contains("split-toggle"));
        let mut visited = Vec::new();
        for _ in 0..16 {
            ui.key(key(KeyCode::BackTab));
            visited.push(ui.editor().unwrap().focus);
        }
        assert!(visited.contains(&EditorField::Save));
        assert!(visited.contains(&EditorField::Cancel));
    }
}

#[test]
fn split_u07_rendered_management_editor_move_and_rules() {
    for (width, height) in [
        (40, 10),
        (60, 18),
        (80, 24),
        (90, 24),
        (120, 40),
        (150, 40),
        (160, 48),
    ] {
        for (name, icons) in [("ascii", Icons::Ascii), ("unicode", Icons::Unicode)] {
            let mut ui = ui();
            ui.snapshot.definitions[0].name = "請求書 e\u{301}".into();
            let render = |ui: &SplitUi| {
                snapshot(width, height, |f| {
                    ui.view(f, f.area(), &Theme::default(), icons)
                })
            };
            let mut frames = vec![("manage", render(&ui))];
            ui.manage(ManageAction::Edit);
            frames.push(("editor", render(&ui)));
            ui.open_route(vec![thread(1)], Some(id(1)), Some(rules()));
            frames.push(("route", render(&ui)));
            ui.open_rules(thread(1), rules());
            frames.push(("rules", render(&ui)));
            let combined = frames
                .into_iter()
                .map(|(state, frame)| format!("{state}\n{frame}"))
                .collect::<Vec<_>>()
                .join("\n\n");
            insta::assert_snapshot!(
                format!("split_management_states_{name}_{width}x{height}"),
                combined
            );
        }
    }
}

#[test]
fn split_u07_empty_manage_focus_and_compact_boundary_are_visible() {
    let mut empty = listing();
    empty.definitions.clear();
    let ui = SplitUi::new(empty, FieldKeys::Readline);
    for (width, height) in [(59, 17), (60, 18), (61, 19), (90, 24), (150, 40)] {
        let rendered = snapshot(width, height, |frame| {
            ui.view(frame, frame.area(), &Theme::default(), Icons::Ascii)
        });
        assert!(
            rendered.contains("> New"),
            "initial focus missing at {width}x{height}"
        );
    }
}

#[test]
fn split_u04_rule_resets_suppress_broad_scopes_without_anchor() {
    let mut rules = rules();
    rules.routing_sender = None;
    rules.applicable_rules.push(ApplicableRule {
        split_id: id(1),
        scope: SplitScope::Sender,
        subject: "billing@example.test".into(),
        decision: RuleDecision::Include,
        revision: RuleRevision(1),
    });
    let mut ui = ui();
    ui.open_rules(thread(1), rules);
    let rendered = snapshot(90, 24, |frame| {
        ui.view(frame, frame.area(), &Theme::default(), Icons::Ascii)
    });
    assert!(!rendered.contains("Clear sender choice"));
    ui.key(key(KeyCode::Tab));
    assert!(ui.key(key(KeyCode::Enter)).effect.is_none());
    assert!(matches!(ui.page(), Page::Manage));
}

#[test]
fn split_u04_preview_is_unsaved_and_names_the_actual_blocking_rule() {
    let mut ui = ui();
    ui.open_route(vec![thread(1)], Some(id(1)), Some(rules()));
    ui.route_mut().unwrap().destination = Some(id(2));
    ui.route_mut().unwrap().set_scope(SplitScope::Domain);
    let preview = ui.preview_route().unwrap();
    let mut outcome = included_outcome();
    outcome.requested_effect_applied = false;
    let excluded = |source| SplitResolution {
        kind: ResolutionKind::Excluded,
        source,
        probability: None,
        removal_safe: false,
    };
    outcome.source_resolution = Some(excluded(ResolutionSource::Conversation));
    outcome.destination_resolution = Some(excluded(ResolutionSource::Sender));
    ui.finish(
        preview.ticket,
        Ok(SplitReply::Preview(SplitRoutePreviewResponse {
            revision: listing().revision,
            view_revision: SplitViewRevision(1),
            rules_revision: RulesRevision(1),
            affected_conversations: 4,
            selected_outcomes: vec![outcome.clone()],
        })),
    );
    ui.route_mut().unwrap().focus = super::splits::RouteFocus::Submit;
    let drawn = snapshot(90, 24, |frame| {
        ui.view(frame, frame.area(), &Theme::default(), Icons::Ascii)
    });
    assert!(drawn.contains("A sender choice takes priority."));
    assert!(!drawn.contains("Rule saved"));
    let effect = ui.submit_route().unwrap();
    let result = ui.finish(
        effect.ticket,
        Ok(SplitReply::Route(SplitRouteResponse {
            view_revision: SplitViewRevision(2),
            rules_revision: RulesRevision(2),
            undo_token: UndoToken::new(),
            affected_conversations: 4,
            selected_outcomes: vec![outcome],
        })),
    );
    assert_eq!(
        result.notice.unwrap().text,
        "Rule saved. A sender choice takes priority."
    );
}

#[test]
fn split_u07_destination_selection_scrolls_in_compact_layout() {
    let mut listing = listing();
    listing.definitions = (1..=20)
        .map(|n| definition(n, &format!("Destination {n}")))
        .collect();
    let mut ui = SplitUi::new(listing, FieldKeys::Readline);
    ui.open_route(vec![thread(1)], None, Some(rules()));
    for n in 1..=20 {
        ui.key(key(KeyCode::Down));
        let drawn = snapshot(40, 10, |frame| {
            ui.view(frame, frame.area(), &Theme::default(), Icons::Ascii)
        });
        assert!(
            drawn.contains(&format!("[selected] Destination {n}")),
            "{drawn}"
        );
    }
    assert!(ui.key(key(KeyCode::Esc)).effect.is_none());
    assert!(matches!(ui.page(), Page::Manage));
}

#[test]
fn split_u07_invalid_advanced_field_keeps_its_inline_error_visible() {
    let mut ui = ui();
    ui.manage(ManageAction::Edit);
    ui.editor_mut().unwrap().set(EditorField::Lower, "NaN");
    assert!(ui.save_editor().is_none());
    let drawn = snapshot(40, 10, |frame| {
        ui.view(frame, frame.area(), &Theme::default(), Icons::Ascii)
    });
    assert!(drawn.contains("> NaN"));
    assert!(
        drawn.contains("finite"),
        "inline error must remain visible: {drawn}"
    );
}

#[test]
fn split_manager_explains_local_indexing_and_classification_failures() {
    for (feature_state, reason, errors, message) in [
        (
            SplitFeatureState::Paused,
            Some(SplitPauseReason::ReconcilePending),
            0,
            "Preparing the local split index",
        ),
        (
            SplitFeatureState::Paused,
            Some(SplitPauseReason::UnsupportedModel),
            0,
            "Jev returned a different model",
        ),
        (
            SplitFeatureState::Ready,
            None,
            1,
            "1 conversation could not be sorted",
        ),
    ] {
        let mut data = listing();
        data.feature_state = feature_state;
        data.service_status.pause_reason = reason;
        data.service_status.error_count = errors;
        let ui = SplitUi::new(data, FieldKeys::Readline);
        let drawn = snapshot(100, 32, |frame| {
            ui.view(frame, frame.area(), &Theme::default(), Icons::Ascii)
        });
        assert!(drawn.contains(message), "{drawn}");
    }
}

#[test]
fn split_manager_reports_matches_only_from_published_enabled_split_counts() {
    let mut data = listing();
    data.service_status.pending_count = 0;
    let render = |data: &SplitListResponse| {
        let ui = SplitUi::new(data.clone(), FieldKeys::Readline);
        snapshot(110, 38, |frame| {
            ui.view(frame, frame.area(), &Theme::default(), Icons::Ascii)
        })
    };

    assert!(render(&data).contains("Updating split counts."));
    data.counts.splits.remove(&id(2));
    assert!(render(&data).contains("Updating split counts."));
    data.counts.splits.insert(id(2), Some(1));
    assert!(render(&data).contains("2 of 2 enabled splits have matches."));
    data.definitions[1].enabled = false;
    assert!(render(&data).contains("The enabled split has matches."));
    data.counts.splits.insert(id(1), Some(0));
    assert!(render(&data).contains("No matches in the enabled splits."));

    let mut stale = SplitUi::new(data.clone(), FieldKeys::Readline);
    stale.require_snapshot();
    let stale_frame = snapshot(110, 38, |frame| {
        stale.view(frame, frame.area(), &Theme::default(), Icons::Ascii)
    });
    assert!(!stale_frame.contains("Sorting queue empty."));
    data.definitions[0].enabled = false;
    assert!(render(&data).contains("Create or enable a split to start sorting."));
}

#[test]
fn split_manager_keeps_waiting_and_failed_counts_visible_during_a_provider_pause() {
    let mut data = listing();
    data.feature_state = SplitFeatureState::Paused;
    data.service_status.pause_reason = Some(SplitPauseReason::ProviderUnavailable);
    data.service_status.pending_count = 1;
    data.service_status.error_count = 3;
    let mut ui = SplitUi::new(data.clone(), FieldKeys::Readline);
    let screen = snapshot(110, 38, |frame| {
        ui.view(frame, frame.area(), &Theme::default(), Icons::Ascii)
    });
    assert!(
        screen.contains("Checking whether Jev is available."),
        "{screen}"
    );
    assert!(
        screen.contains("1 conversation waiting for sorting"),
        "{screen}"
    );
    assert!(
        screen.contains("3 conversations could not be sorted."),
        "{screen}"
    );
    assert!(!screen.contains("Sorting queue empty."));
    let compact = |ui: &SplitUi| {
        snapshot(32, 8, |frame| {
            ui.view(frame, frame.area(), &Theme::default(), Icons::Ascii)
        })
    };
    let screen = compact(&ui);
    assert!(screen.contains("Checking Jev availability."), "{screen}");
    assert!(screen.contains("1 waiting / 3 failed"), "{screen}");
    assert!(screen.contains("> Billing"), "{screen}");

    data.service_status.next_retry_at = Some(1_800_000_000);
    ui.refresh(data.clone());
    let screen = compact(&ui);
    assert!(screen.contains("Jev unavailable. Retry"), "{screen}");
    assert!(screen.contains("> Billing"), "{screen}");

    ui.require_snapshot();
    assert!(!compact(&ui).contains("1 waiting / 3 failed"));
    ui.refresh(data);
    ui.manage(ManageAction::Toggle).unwrap();
    let screen = compact(&ui);
    assert!(screen.contains("Saving or loading"), "{screen}");
    assert!(!screen.contains("1 waiting / 3 failed"));
}

#[test]
fn split_u07_focus_uses_selected_role_in_every_theme() {
    use crate::tui::theme::{
        choice::{Accent, ColorDepth, ThemeChoice},
        scheme::schemes,
    };
    let configured = schemes().iter().map(|scheme| {
        let choice = ThemeChoice {
            scheme: Some(scheme),
            accent: Accent::SchemeDefault,
        };
        let theme = Theme::from_choice(choice, ColorDepth::TrueColor);
        (scheme.name, theme)
    });
    let themes = std::iter::once(("default", Theme::default())).chain(configured);
    for (name, theme) in themes {
        assert_styled(&ui(), &theme, Icons::Ascii, 40, 10);
        if !matches!(name, "default" | "Builtin Light" | "Dracula+ High Contrast") {
            continue;
        }
        for (_, ui) in feedback_states() {
            for (width, height) in [
                (0, 0),
                (1, 1),
                (6, 3),
                (40, 10),
                (60, 18),
                (80, 24),
                (90, 24),
                (120, 40),
                (150, 40),
                (160, 48),
            ] {
                for icons in [Icons::Ascii, Icons::Unicode] {
                    assert_styled(&ui, &theme, icons, width, height);
                }
            }
        }
    }
}

#[test]
fn split_u04_unready_feature_allows_explanation_but_no_rule_reset() {
    for state in [
        SplitFeatureState::Disabled,
        SplitFeatureState::Paused,
        SplitFeatureState::SetupRequired,
    ] {
        let mut listing = listing();
        listing.feature_state = state;
        let mut ui = SplitUi::new(listing, FieldKeys::Basic);
        ui.open_rules(thread(1), rules());
        assert!(ui.reset_rules(None, SplitScope::Conversation).is_none());
        let rendered = snapshot(90, 24, |frame| {
            ui.view(frame, frame.area(), &Theme::default(), Icons::Ascii)
        });
        assert!(rendered.contains("Reset conversation choices (unavailable)"));
        assert!(rendered.contains("> Close"));
        ui.key(key(KeyCode::Tab));
        assert!(ui.key(key(KeyCode::Enter)).effect.is_none());
        assert!(matches!(ui.page(), Page::Manage));
    }
}

fn feedback_states() -> Vec<(&'static str, SplitUi)> {
    let mut states = Vec::new();
    let mut empty = listing();
    empty.definitions.clear();
    states.push(("empty", SplitUi::new(empty, FieldKeys::Basic)));
    let mut paused = listing();
    paused.feature_state = SplitFeatureState::Paused;
    paused.service_status.pause_reason = Some(SplitPauseReason::BudgetPaused);
    paused.service_status.requests_started_today = paused.service_status.daily_request_limit;
    states.push(("paused", SplitUi::new(paused, FieldKeys::Basic)));
    let mut busy = ui();
    busy.manage(ManageAction::Toggle).unwrap();
    states.push(("busy", busy));
    let mut error = ui();
    let effect = error.manage(ManageAction::Toggle).unwrap();
    error.finish(effect.ticket, Err(SplitErrorCode::StorageFailed));
    states.push(("error", error));
    let mut delete = ui();
    delete.manage(ManageAction::Delete);
    states.push(("delete", delete));
    let mut discard = ui();
    discard.manage(ManageAction::Edit);
    let editor = discard.editor_mut().unwrap();
    editor.set(EditorField::Name, "Changed");
    discard.key(key(KeyCode::Esc));
    states.push(("discard", discard));
    states
}

#[test]
fn split_u07_rendered_empty_busy_error_paused_and_confirmations() {
    for (width, height) in [(40, 10), (90, 24), (150, 40)] {
        let combined = feedback_states()
            .into_iter()
            .map(|(state, ui)| {
                let rendered = snapshot(width, height, |frame| {
                    ui.view(frame, frame.area(), &Theme::default(), Icons::Ascii)
                });
                format!("{state}\n{rendered}")
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        insta::assert_snapshot!(
            format!("split_management_feedback_{width}x{height}"),
            combined
        );
    }
}
