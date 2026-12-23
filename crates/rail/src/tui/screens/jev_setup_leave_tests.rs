//! The setup window after the user left it and opened it again.

use super::*;

fn cancelled(id: u64) -> SetupEvent {
    SetupEvent::Response {
        id,
        reply: SetupReply::Cancelled(SplitSetupCancelResponse {
            cancelled: true,
            cleanup_warning: None,
        }),
    }
}

#[test]
fn a_window_opened_again_while_it_closes_shows_nothing_of_the_old_form() {
    let mut screen = connected();
    screen.paste(&"x".repeat(4097));
    assert!(screen.input_warning.is_some());
    screen.focus = Focus::Cancel;
    let cancel = screen.handle_key(key(KeyCode::Enter)).remove(0);
    let fresh = SetupWizard::new(SplitSetupMode::Settings, ConfigRevision::from_bytes(b"new"));
    assert!(
        !screen.reopen(None),
        "the old session cannot come back without fresh settings"
    );

    assert!(screen.reopen(Some(&fresh)));

    assert_eq!(screen.input_warning, None, "a warning about the old key");
    let text = snapshot(90, 24, |frame| {
        screen.render(frame, &Theme::default(), Icons::Ascii);
    });
    assert!(text.contains("Loading setup..."), "{text}");
    assert_eq!(screen.apply(cancelled(cancel.id)).len(), 1, "a new session");
    assert_eq!(screen.take_navigation(), None, "the window stays open");
}

/// The accounts of the old form are gone, so the focus cannot stay on one of them.
#[test]
fn a_window_opened_again_while_it_closes_has_the_focus_on_a_control_it_draws() {
    let mut screen = screen();
    assert_eq!(screen.focus, Focus::Account(0));
    assert_eq!(screen.handle_key(key(KeyCode::Esc)).len(), 1);
    let fresh = SetupWizard::new(SplitSetupMode::Settings, ConfigRevision::from_bytes(b"new"));

    assert!(screen.reopen(Some(&fresh)));

    assert_eq!(screen.model.step(), SetupStep::Loading);
    assert_eq!(screen.focus, Focus::Cancel);
}

#[test]
fn a_window_that_was_not_left_is_not_opened_again() {
    let mut screen = reviewed();
    screen.focus = Focus::Limit;
    let fresh = SetupWizard::new(SplitSetupMode::Settings, ConfigRevision::from_bytes(b"new"));

    assert!(!screen.reopen(Some(&fresh)));

    assert_eq!(screen.focus, Focus::Limit);
    assert_eq!(screen.model.step(), SetupStep::Review);
}

#[test]
fn the_window_draws_a_running_save_at_every_size() {
    let mut screen = reviewed();
    assert_eq!(screen.handle_key(key(KeyCode::Enter)).len(), 1);
    assert_eq!(screen.model.busy(), Some(SetupBusy::Saving));
    for (width, height) in SIZES.into_iter().chain([(1, 1), (1, 40), (20, 3), (3, 2)]) {
        for icons in [Icons::Ascii, Icons::Unicode] {
            snapshot(width, height, |frame| {
                screen.render(frame, &Theme::default(), icons);
            });
        }
    }
}
