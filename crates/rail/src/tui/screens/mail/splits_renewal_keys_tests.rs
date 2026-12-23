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
fn split_renewal_escape_in_find_destination_cannot_apply_a_kept_enter() {
    let mut ui = SplitUi::new(listing(), FieldKeys::Vi);
    assert!(ui.open_route(vec![thread(1)], Some(id(1)), Some(rules())));
    let route = ui.route_mut().unwrap();
    route.destination = Some(id(2));
    assert!(route.set_scope(SplitScope::Sender));
    route.focus = RouteFocus::Submit;
    shown(&mut ui, 1, 4);
    retire(&mut ui, 2);
    assert!(enter(&mut ui).is_none());
    assert!(wished(&ui), "kept while the list is read");
    ui.key(key(KeyCode::Tab));
    assert_eq!(focus(&ui), RouteFocus::Destination);
    assert!(ui.route().unwrap().query.takes_esc(), "the field takes Esc");
    assert!(!ui.key(key(KeyCode::Esc)).close);
    assert_eq!(ui.page(), Page::Route, "Esc changed the field mode");
    fresh(&mut ui, 2);
    let ticket = preview_ticket(ui.renew_preview(0));
    let answered = ui.finish(ticket, Ok(answer(2, 4)));
    assert!(answered.effect.is_none(), "the Esc took the Enter back");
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
