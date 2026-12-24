//! Keys while Rail renews a preview by itself: the window is not busy for the user, and a kept
//! Enter belongs to the main control only.

use super::*;

/// Rail's own renewal is running, with the focus on the main control.
fn renewing() -> (SplitUi, u64) {
    let mut ui = sender_route();
    due(&mut ui);
    let ticket = preview_ticket(ui.renew_preview(100));
    (ui, ticket)
}

/// The same choice with vi keys in the fields.
fn vi_route() -> SplitUi {
    let mut ui = SplitUi::new(listing(), FieldKeys::Vi);
    assert!(ui.open_route(vec![thread(1)], Some(id(1)), Some(rules())));
    let route = ui.route_mut().unwrap();
    route.destination = Some(id(2));
    assert!(route.set_scope(SplitScope::Sender));
    route.focus = RouteFocus::Submit;
    ui
}

fn focus(ui: &SplitUi) -> RouteFocus {
    ui.route().unwrap().focus
}

#[test]
fn split_renewal_cancel_stays_reachable_while_rail_renews() {
    let (mut ui, ticket) = renewing();
    assert!(ui.key(key(KeyCode::BackTab)).effect.is_none());
    assert_eq!(focus(&ui), RouteFocus::Cancel, "Shift-Tab moves the focus");
    assert!(enter(&mut ui).is_none(), "Cancel sends nothing");
    assert!(!wished(&ui), "an Enter on Cancel is no Enter on Move");
    assert_eq!(ui.page(), Page::Manage, "Cancel leaves the route");
    assert!(ui.route().is_none());
    let late = ui.finish(ticket, Ok(answer(2, 4)));
    assert!(late.effect.is_none(), "the same number applies nothing");
    assert_eq!(ui.page(), Page::Manage);
}

#[test]
fn split_renewal_leaving_the_main_control_takes_a_kept_enter_back() {
    let (mut ui, ticket) = renewing();
    assert!(enter(&mut ui).is_none());
    assert!(wished(&ui));
    ui.key(key(KeyCode::BackTab));
    assert_eq!(focus(&ui), RouteFocus::Cancel);
    assert!(!wished(&ui), "the Enter belonged to the main control");
    assert!(!drawn(&ui).contains(KEPT), "{}", drawn(&ui));
    let answered = ui.finish(ticket, Ok(answer(2, 4)));
    assert!(
        answered.effect.is_none(),
        "nothing the user took back is applied"
    );
    let frame = drawn(&ui);
    assert!(
        frame.contains("Preview: 4 conversations affected."),
        "{frame}"
    );
    assert!(
        !frame.contains("Updating..."),
        "the renewal still lands: {frame}"
    );
}

#[test]
fn split_renewal_field_keys_work_while_rail_renews() {
    let (mut ui, old) = renewing();
    ui.key(key(KeyCode::BackTab));
    ui.key(key(KeyCode::BackTab));
    assert_eq!(focus(&ui), RouteFocus::Scope);
    let effect = ui.key(key(KeyCode::Right)).effect;
    let SplitCommand::Preview(request) = effect.expect("the new scope is read at once").command
    else {
        panic!("only a read is sent");
    };
    assert_eq!(request.scope, SplitScope::Domain);
    assert_eq!(last(&ui), None, "the number was for the other scope");
    let late = ui.finish(old, Ok(answer(2, 4)));
    assert!(late.effect.is_none());
    assert!(
        ui.route().unwrap().preview.is_none(),
        "the old read answers for another scope"
    );

    let (mut typed, _) = renewing();
    typed.key(key(KeyCode::Tab));
    assert_eq!(focus(&typed), RouteFocus::Destination);
    for character in "Ne".chars() {
        typed.key(key(KeyCode::Char(character)));
    }
    assert_eq!(typed.route().unwrap().query.value(), "Ne", "no key is lost");
    let (mut pasted, _) = renewing();
    pasted.key(key(KeyCode::Tab));
    pasted.paste("Ne");
    pasted.key(key(KeyCode::Char('e')));
    assert_eq!(
        pasted.route().unwrap().query.value(),
        "Nee",
        "no paste is lost"
    );
}

#[test]
fn split_renewal_tab_to_find_destination_takes_a_kept_enter_back() {
    let mut ui = vi_route();
    shown(&mut ui, 1, 4);
    retire(&mut ui, 2);
    assert!(enter(&mut ui).is_none());
    assert!(wished(&ui), "kept while the list is read");
    ui.key(key(KeyCode::Tab));
    assert_eq!(focus(&ui), RouteFocus::Destination);
    assert!(!wished(&ui), "the Enter belonged to the main control");
    assert!(ui.route().unwrap().query.takes_esc(), "the field takes Esc");
    assert!(!ui.key(key(KeyCode::Esc)).close);
    assert_eq!(ui.page(), Page::Route, "Esc changed the field mode");
    fresh(&mut ui, 2);
    let ticket = preview_ticket(ui.renew_preview(0));
    let answered = ui.finish(ticket, Ok(answer(2, 4)));
    assert!(answered.effect.is_none(), "the Tab took the Enter back");
}

#[test]
fn split_renewal_escape_goes_back_one_page_while_rail_renews() {
    let (mut ui, ticket) = renewing();
    ui.refresh_view();
    assert!(
        drawn(&ui).contains("Refreshing split choices... Esc goes back."),
        "{}",
        drawn(&ui)
    );
    let left = ui.key(key(KeyCode::Esc));
    assert!(!left.close, "a read of Rail does not change what Esc does");
    assert!(left.effect.is_none());
    assert_eq!(ui.page(), Page::Manage, "Esc does what Cancel does");
    assert!(ui.route().is_none());
    let late = ui.finish(ticket, Ok(answer(2, 4)));
    assert!(late.effect.is_none(), "the late answer applies nothing");
    assert_eq!(ui.page(), Page::Manage);
    assert!(ui.key(key(KeyCode::Esc)).close, "the next Esc closes");
}

#[test]
fn split_renewal_escape_leaves_insert_mode_first_while_rail_renews() {
    let mut ui = vi_route();
    due(&mut ui);
    let ticket = preview_ticket(ui.renew_preview(100));
    ui.key(key(KeyCode::Tab));
    assert!(ui.route().unwrap().query.takes_esc(), "the field takes Esc");
    assert!(!ui.key(key(KeyCode::Esc)).close);
    assert_eq!(ui.page(), Page::Route, "Esc changed the field mode only");
    assert!(!ui.route().unwrap().query.takes_esc());
    assert!(ui.finish(ticket, Ok(answer(2, 4))).effect.is_none());
    let frame = drawn(&ui);
    assert!(
        frame.contains("Preview: 4 conversations affected.") && !frame.contains("Updating..."),
        "the renewal still lands: {frame}"
    );
    assert!(!ui.key(key(KeyCode::Esc)).close);
    assert_eq!(ui.page(), Page::Manage, "the next Esc goes back");
}

#[test]
fn split_renewal_escape_returns_to_mail_while_a_move_is_saved() {
    let mut ui = sender_route();
    shown(&mut ui, 1, 4);
    let saving = enter(&mut ui).expect("Move");
    assert!(matches!(saving.command, SplitCommand::Route(_)));
    retire(&mut ui, 2);
    assert!(drawn(&ui).contains("Saving or loading... Esc returns to mail."));
    assert!(ui.key(key(KeyCode::Esc)).close, "as the window says");
}

/// The last line of the window names what Esc does in this state, and Esc does it.
fn last_line_names_esc(state: &str, mut ui: SplitUi, closes: bool) {
    let (named, other) = if closes {
        ("Esc: close", "Esc: back")
    } else {
        ("Esc: back", "Esc: close")
    };
    let frame = drawn(&ui);
    assert!(
        frame.contains(named) && !frame.contains(other),
        "{state}: {frame}"
    );
    assert_eq!(ui.key(key(KeyCode::Esc)).close, closes, "{state}");
}

#[test]
fn split_last_line_says_whether_escape_closes_the_window_or_goes_back() {
    let mut counting = sender_route();
    preview_ticket(enter(&mut counting));
    last_line_names_esc("the first number is counted", counting, true);

    let mut counted = sender_route();
    shown(&mut counted, 1, 4);
    last_line_names_esc("the number is shown", counted, false);

    let (renewing, _) = renewing();
    last_line_names_esc("Rail renews the number", renewing, false);

    let mut moving = sender_route();
    shown(&mut moving, 1, 4);
    route_request(enter(&mut moving));
    last_line_names_esc("a Move is saved", moving, true);

    let mut reasons = ui();
    reasons.open_rules(thread(1), rules());
    last_line_names_esc("the reasons are shown", reasons, false);

    let mut resetting = ui();
    resetting.open_rules(thread(1), rules());
    let reset = enter(&mut resetting).expect("a reset is sent");
    assert!(matches!(reset.command, SplitCommand::Reset(_)));
    last_line_names_esc("a reset is saved", resetting, true);
}

#[test]
fn split_renewal_a_kept_enter_does_not_rename_the_control_between_two_renewals() {
    let mut ui = sender_route();
    due(&mut ui);
    let ticket = preview_ticket(ui.renew_preview(0));
    retire(&mut ui, 3);
    ui.finish(ticket, Ok(answer(2, 4)));
    assert!(enter(&mut ui).is_none(), "the list is still read");
    fresh(&mut ui, 3);
    assert!(ui.renew_preview(1).is_none(), "the interval is not over");
    let frame = drawn(&ui);
    assert!(frame.contains(KEPT) && frame.contains("> Move"), "{frame}");
    assert!(enter(&mut ui).is_none(), "it is kept already");
    let ticket = preview_ticket(ui.renew_preview(PREVIEW_RENEWAL_TICKS));
    let request = route_request(ui.finish(ticket, Ok(answer(3, 4))).effect);
    assert_eq!(request.destination_split_id, Some(id(2)));
}

#[test]
fn split_renewal_keys_wait_while_a_move_is_saved() {
    let mut ui = sender_route();
    shown(&mut ui, 1, 4);
    let saving = enter(&mut ui).expect("Move");
    assert!(matches!(saving.command, SplitCommand::Route(_)));
    retire(&mut ui, 2);
    ui.key(key(KeyCode::BackTab));
    assert_eq!(
        focus(&ui),
        RouteFocus::Submit,
        "only a read runs beside keys"
    );
    assert!(ui.is_busy(), "the Move is still being saved");
}

#[test]
fn split_renewal_enter_while_a_move_is_saved_is_not_kept() {
    let mut ui = sender_route();
    shown(&mut ui, 1, 4);
    let saving = enter(&mut ui).expect("Move");
    retire(&mut ui, 2);
    let frame = drawn(&ui);
    assert!(frame.contains("Saving or loading"), "{frame}");
    assert!(frame.contains("(unavailable)"), "{frame}");
    assert!(enter(&mut ui).is_none());
    assert!(!wished(&ui), "an Enter while the Move is saved is not kept");
    ui.finish(saving.ticket, Err(SplitErrorCode::StorageFailed));
    let error = ui.error().expect("the failed Move is shown");
    fresh(&mut ui, 2);
    let ticket = preview_ticket(ui.renew_preview(0));
    let answered = ui.finish(ticket, Ok(answer(2, 4)));
    assert!(answered.effect.is_none(), "the failed Move waits for a key");
    assert_eq!(ui.error(), Some(error), "its error stays");
}

#[test]
fn split_renewal_a_failed_move_is_not_sent_again_by_itself() {
    let mut ui = sender_route();
    due(&mut ui);
    let ticket = preview_ticket(ui.renew_preview(0));
    assert!(enter(&mut ui).is_none());
    retire(&mut ui, 3);
    let fenced = ui.finish(ticket, Ok(answer(3, 4)));
    assert!(fenced.effect.is_none(), "the list is still read");
    fresh(&mut ui, 3);
    let saving = enter(&mut ui).expect("the user's Enter before the tick");
    assert!(matches!(saving.command, SplitCommand::Route(_)));
    ui.finish(saving.ticket, Err(SplitErrorCode::StorageFailed));
    assert!(ui.error().is_some(), "the failed Move is shown");
    for tick in 1..PREVIEW_RENEWAL_TICKS * 2 {
        assert!(
            ui.renew_preview(tick).is_none(),
            "tick {tick} sends nothing"
        );
    }
}
