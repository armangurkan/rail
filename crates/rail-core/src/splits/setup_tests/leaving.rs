//! A setup window that the user leaves while its request is open, and opens again.

use super::*;

fn saving() -> (SetupWizard, SetupEffect) {
    let mut wizard = verified();
    assert!(wizard.handle(SetupInput::Continue).is_empty());
    let save = wizard.handle(SetupInput::Continue).remove(0);
    assert!(matches!(save.request, SetupRequest::Commit(_)));
    (wizard, save)
}

fn saved(state: SplitApplyState) -> SetupReply {
    SetupReply::Committed(SplitSetupCommitResponse {
        revision: ConfigRevision::from_bytes(b"saved"),
        state,
    })
}

fn begun(mode: SplitSetupMode) -> SetupReply {
    SetupReply::Begun(SplitSetupBeginResponse {
        session_id: SetupSessionId::new(),
        current_nonsecret_settings: settings(mode),
    })
}

fn cancelled() -> SetupReply {
    SetupReply::Cancelled(SplitSetupCancelResponse {
        cancelled: true,
        cleanup_warning: None,
    })
}

/// What the settings are when the user opens the setup again.
fn fresh() -> SetupWizard {
    SetupWizard::new(
        SplitSetupMode::Settings,
        ConfigRevision::from_bytes(b"newest settings"),
    )
}

#[test]
fn a_setup_is_left_from_escape_until_its_open_request_is_answered() {
    let (mut wizard, save) = saving();
    assert!(!wizard.leaving(), "an open window is not left");

    assert!(wizard.handle(SetupInput::Back).is_empty());

    assert!(wizard.leaving());
    assert_eq!(wizard.busy(), Some(SetupBusy::Saving), "the save goes on");
    respond(&mut wizard, &save, saved(SplitApplyState::Applied));
    assert_eq!(wizard.step(), SetupStep::Closed);
    assert!(!wizard.leaving(), "nothing is open any more");
    assert!(wizard.completed());
}

#[test]
fn a_setup_opened_again_during_its_save_shows_the_result_of_that_save() {
    let (mut wizard, save) = saving();
    wizard.handle(SetupInput::Back);

    assert!(wizard.reopen(None));

    assert!(!wizard.leaving());
    assert_eq!(wizard.busy(), Some(SetupBusy::Saving));
    assert_eq!(wizard.step(), SetupStep::Review);
    respond(&mut wizard, &save, saved(SplitApplyState::Applied));
    assert_eq!(wizard.step(), SetupStep::Done);
}

#[test]
fn a_setup_opened_again_during_its_first_read_goes_on_with_that_read() {
    let mut wizard = SetupWizard::new(SplitSetupMode::Settings, revision());
    let begin = wizard.handle(SetupInput::Start);
    assert!(wizard.handle(SetupInput::Cancel).is_empty());
    assert!(wizard.leaving());

    assert!(wizard.reopen(None));

    let effects = respond(&mut wizard, &begin[0], begun(SplitSetupMode::Settings));
    assert!(effects.is_empty(), "the session stays open: {effects:?}");
    assert_eq!(wizard.step(), SetupStep::Consent);
}

#[test]
fn a_setup_opened_again_while_it_closes_starts_with_the_newest_settings() {
    let mut wizard = connect();
    let cancel = wizard.handle(SetupInput::Cancel);
    assert!(wizard.leaving());
    assert!(
        !wizard.reopen(None),
        "a session that is being closed cannot come back"
    );
    assert!(wizard.leaving());

    assert!(wizard.reopen(Some(&fresh())));

    assert!(!wizard.leaving());
    assert_eq!(wizard.step(), SetupStep::Loading, "no form of the old one");
    let begin = respond(&mut wizard, &cancel[0], cancelled());
    let [
        SetupEffect {
            request: SetupRequest::Begin(request),
            ..
        },
    ] = begin.as_slice()
    else {
        panic!("expected a new session, got {begin:?}");
    };
    assert_eq!(request.mode, SplitSetupMode::Settings);
    assert_eq!(
        request.expected_revision,
        ConfigRevision::from_bytes(b"newest settings")
    );
    respond(&mut wizard, &begin[0], begun(SplitSetupMode::Settings));
    assert_eq!(wizard.step(), SetupStep::Consent);
}

/// A form with a changed limit whose settings another window has changed meanwhile.
fn conflicted() -> SetupWizard {
    let mut wizard = verified();
    wizard.handle(SetupInput::Continue);
    wizard.handle(SetupInput::DailyLimit("42".into()));
    wizard.handle(SetupInput::Back);
    let verify = wizard.handle(SetupInput::Verify(Some("synthetic-setup-key".into())));
    respond(
        &mut wizard,
        &verify[0],
        SetupReply::Failed(SetupFailure::Conflict),
    );
    assert!(wizard.requires_reload());
    assert_eq!(wizard.draft().daily_limit, "42");
    wizard
}

fn assert_starts_from_the_saved_settings(mut wizard: SetupWizard, cancel: &SetupEffect) {
    assert!(matches!(cancel.request, SetupRequest::Cancel(_)));
    assert!(wizard.leaving());
    assert!(wizard.reopen(Some(&fresh())));
    assert_eq!(wizard.error(), None, "the old form's error is gone at once");

    let begin = respond(&mut wizard, cancel, cancelled());
    respond(&mut wizard, &begin[0], begun(SplitSetupMode::Settings));

    assert_eq!(wizard.draft().daily_limit, "100");
    assert!(wizard.draft().accounts.is_empty(), "consent is given again");
    assert!(!wizard.requires_reload());
    wizard.handle(SetupInput::ToggleAccount(0));
    assert!(wizard.can_continue());
}

#[test]
fn a_setup_opened_again_while_a_conflicted_form_closes_starts_from_the_saved_settings() {
    let mut wizard = conflicted();
    let cancel = wizard.handle(SetupInput::Cancel).remove(0);
    assert_starts_from_the_saved_settings(wizard, &cancel);
}

/// Retry keeps the form while Rail closes the old session. A user who leaves at that moment and
/// opens the setup again wants the saved settings, not the old form.
#[test]
fn a_setup_opened_again_while_a_retry_closes_its_session_starts_from_the_saved_settings() {
    let mut wizard = conflicted();
    let reload = wizard.handle(SetupInput::Retry);
    let cancel = respond(
        &mut wizard,
        &reload[0],
        SetupReply::Revision(ConfigRevision::from_bytes(b"changed")),
    )
    .remove(0);
    assert!(wizard.handle(SetupInput::Back).is_empty());
    assert_starts_from_the_saved_settings(wizard, &cancel);
}

#[test]
fn only_a_setup_that_was_left_is_opened_again() {
    let mut open = connect();
    assert!(
        !open.reopen(Some(&fresh())),
        "an open window stays as it is"
    );
    assert_eq!(open.step(), SetupStep::Connect);
    assert_eq!(open.mode(), SplitSetupMode::Initial);

    let mut closed = connect();
    let cancel = closed.handle(SetupInput::Cancel);
    respond(&mut closed, &cancel[0], cancelled());
    assert_eq!(closed.step(), SetupStep::Closed);
    assert!(!closed.reopen(Some(&fresh())));
    assert_eq!(closed.step(), SetupStep::Closed);
}
