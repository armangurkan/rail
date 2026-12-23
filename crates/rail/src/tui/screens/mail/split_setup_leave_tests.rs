//! The setup window over mounted mail: the user can leave it while the daemon still works.

use super::*;
use crate::tui::modals::Modal;
use crate::tui::test_util::{ctrl, render_lines};
use crate::tui::theme::Theme;

const SIZES: [(u16, u16); 2] = [(90, 24), (150, 40)];
const HEADINGS: [&str; 6] = [
    "JEV SETUP",
    "1  DATA AND ACCOUNTS",
    "2  CONNECT JEV",
    "3  REVIEW",
    "SETUP SAVED",
    "SETUP CLOSED",
];
const LEFT: &str = "Saving the Jev setup in the background.";
const PREPARING: &str =
    "Settings saved. Rail is preparing your split inboxes. You can read mail now.";

fn drawn(screen: &MailScreen, (width, height): (u16, u16)) -> String {
    render_lines(width, height, |frame| screen.view(frame, &Theme::default())).join("\n")
}

fn window_drawn(screen: &MailScreen) -> bool {
    let [small, large] = SIZES.map(|size| {
        let text = drawn(screen, size);
        HEADINGS.iter().any(|heading| text.contains(heading))
    });
    assert_eq!(small, large, "both sizes show the same window");
    small
}

/// No window covers the mail, and the mail takes the keys.
fn assert_mail_is_back(screen: &mut MailScreen) {
    assert!(!window_drawn(screen));
    assert!(press(screen, KeyCode::Char('?')).is_empty());
    assert!(matches!(screen.modal, Some(Modal::Help(_))));
    assert!(press(screen, KeyCode::Esc).is_empty());
    assert!(screen.modal.is_none());
}

fn answer(replies: &mut [TaskResult]) -> &mut SetupReply {
    let [TaskResult::Mail(MailEvent::Split(event))] = replies else {
        panic!("expected one answer")
    };
    let SplitEvent::Setup {
        event: SetupEvent::Response { reply, .. },
        ..
    } = event.as_mut()
    else {
        panic!("expected an answer to the setup")
    };
    reply
}

fn committed(replies: &mut [TaskResult]) -> &mut SplitSetupCommitResponse {
    let SetupReply::Committed(saved) = answer(replies) else {
        panic!("expected a saved setup")
    };
    saved
}

/// The daemon has saved the first setup. Its answer, with `state`, has not arrived yet.
async fn first_save(f: &mut Fixture, state: SplitApplyState) -> Vec<TaskResult> {
    let opening = f.opening().await;
    settle(&mut f.screen, opening).await;
    review(f).await;
    let commit = activate(&mut f.screen, SetupFocus::Primary);
    let mut replies = execute(commit).await;
    committed(&mut replies).state = state;
    assert_eq!(setup(&f.screen).model().busy(), Some(SetupBusy::Saving));
    replies
}

async fn until_ready(f: &mut Fixture) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while feature_state(&f.screen) != SplitFeatureState::Ready {
            let refresh = f.screen.read_split_snapshot();
            settle(&mut f.screen, refresh).await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("sorting is ready after the setup");
}

/// The daemon has saved a change of the finished setup. Its answer has not arrived yet.
async fn settings_save(f: &mut Fixture) -> Vec<TaskResult> {
    let replies = first_save(f, SplitApplyState::Applied).await;
    let refresh = deliver(&mut f.screen, replies);
    settle(&mut f.screen, refresh).await;
    let close = activate(&mut f.screen, SetupFocus::Read);
    settle(&mut f.screen, close).await;
    until_ready(f).await;
    let open = f.screen.split_action(Action::SplitSetup).unwrap();
    settle(&mut f.screen, open).await;
    assert_eq!(setup(&f.screen).model().mode(), SplitSetupMode::Settings);
    assert!(activate(&mut f.screen, SetupFocus::Account(0)).is_empty());
    assert!(activate(&mut f.screen, SetupFocus::Primary).is_empty());
    let verify = activate(&mut f.screen, SetupFocus::Reuse);
    settle(&mut f.screen, verify).await;
    assert!(activate(&mut f.screen, SetupFocus::Primary).is_empty());
    let commit = activate(&mut f.screen, SetupFocus::Primary);
    let mut replies = execute(commit).await;
    committed(&mut replies).state = SplitApplyState::Applied;
    assert_eq!(setup(&f.screen).model().busy(), Some(SetupBusy::Saving));
    replies
}

#[tokio::test]
async fn escape_during_a_save_gives_the_mail_back_and_the_result_comes_as_a_notice() {
    for (state, result) in [
        (SplitApplyState::Applied, "Split inboxes are ready"),
        (SplitApplyState::SavedPendingReconcile, PREPARING),
    ] {
        let (mut f, _) = fixture().await;
        let replies = first_save(&mut f, state).await;
        assert!(window_drawn(&f.screen));

        assert!(press(&mut f.screen, KeyCode::Esc).is_empty());

        assert_eq!(f.screen.status.notice(), Some(LEFT));
        assert_mail_is_back(&mut f.screen);
        let refresh = deliver(&mut f.screen, replies);
        assert_eq!(f.screen.status.notice(), Some(result));
        assert!(f.screen.split.setup.is_none());
        assert!(f.screen.ctx.split_setup_recorded);
        settle(&mut f.screen, refresh).await;
        assert_mail_is_back(&mut f.screen);
        f.stop().await;
    }
}

#[tokio::test]
async fn every_way_out_of_the_window_works_during_a_save() {
    for way in ["Esc", "Ctrl-C", "Cancel"] {
        let (mut f, _) = fixture().await;
        let replies = first_save(&mut f, SplitApplyState::Applied).await;

        let effects = match way {
            "Esc" => press(&mut f.screen, KeyCode::Esc),
            "Ctrl-C" => f.screen.update(Msg::Key(ctrl('c'))),
            _ => activate(&mut f.screen, SetupFocus::Cancel),
        };

        assert!(effects.is_empty(), "{way} sends nothing during a save");
        assert_eq!(f.screen.status.notice(), Some(LEFT), "{way}");
        assert_mail_is_back(&mut f.screen);
        let refresh = deliver(&mut f.screen, replies);
        settle(&mut f.screen, refresh).await;
        f.stop().await;
    }
}

#[tokio::test]
async fn the_window_says_during_a_save_that_escape_is_safe() {
    let (mut f, _) = fixture().await;
    let replies = first_save(&mut f, SplitApplyState::Applied).await;
    for size in SIZES {
        let text = drawn(&f.screen, size);
        assert!(
            text.contains("Saving setup... Esc returns to your mail; the save goes on."),
            "{text}"
        );
        assert!(
            text.contains("[Return to mail]") && !text.contains("[Cancel]"),
            "this button does not cancel the save: {text}"
        );
    }
    let refresh = deliver(&mut f.screen, replies);
    settle(&mut f.screen, refresh).await;
    f.stop().await;
}

#[tokio::test]
async fn a_save_that_fails_after_the_window_was_left_says_so_and_is_kept_with_the_errors() {
    let (mut f, _) = fixture().await;
    let opening = f.opening().await;
    settle(&mut f.screen, opening).await;
    review(&mut f).await;
    let changed = format!("{CONFIG}# another program was here\n");
    std::fs::write(f.paths.config_file(), &changed).unwrap();
    let commit = activate(&mut f.screen, SetupFocus::Primary);
    assert!(press(&mut f.screen, KeyCode::Esc).is_empty());

    let refresh = f.layer(commit).await;

    let said = "Setup was not saved: the settings changed. Open the Jev setup again.";
    assert_eq!(f.screen.status.notice(), Some(said));
    assert!(f.screen.status.errors().any(|error| error.text == said));
    assert!(f.screen.split.setup.is_none());
    settle(&mut f.screen, refresh).await;
    assert_eq!(
        std::fs::read_to_string(f.paths.config_file()).unwrap(),
        changed
    );
    f.stop().await;
}

#[tokio::test]
async fn each_failure_of_a_left_save_says_what_became_of_the_settings() {
    for (failure, said) in [
        (
            SetupFailure::StorageFailed,
            "Setup could not be saved. Open the Jev setup to try again.",
        ),
        (
            SetupFailure::SessionExpired,
            "Setup was not saved: its session expired. Open the Jev setup again.",
        ),
        (
            SetupFailure::AuthFailed,
            "Setup was not saved. Jev did not accept this key.",
        ),
        (
            SetupFailure::CredentialUnavailable,
            "Setup was not saved. Unlock the key store or choose a backend and key.",
        ),
        (
            SetupFailure::CommitUnknown,
            "Save outcome unknown. Reload before trying again.",
        ),
    ] {
        let (mut f, _) = fixture().await;
        let mut replies = first_save(&mut f, SplitApplyState::Applied).await;
        *answer(&mut replies) = SetupReply::Failed(failure);
        press(&mut f.screen, KeyCode::Esc);

        deliver(&mut f.screen, replies);

        assert_eq!(f.screen.status.notice(), Some(said));
        assert!(f.screen.status.errors().any(|error| error.text == said));
        assert!(f.screen.split.setup.is_none());
        f.stop().await;
    }
}

#[tokio::test]
async fn a_left_save_that_needs_a_repair_asks_for_a_review() {
    let (mut f, _) = fixture().await;
    let replies = first_save(&mut f, SplitApplyState::RepairRequired).await;
    press(&mut f.screen, KeyCode::Esc);

    deliver(&mut f.screen, replies);

    let said = "Settings saved. Open the Jev setup to review them.";
    assert_eq!(f.screen.status.notice(), Some(said));
    assert!(f.screen.status.errors().any(|error| error.text == said));
    assert!(f.screen.split_action_available(Action::SplitSetup));
    f.stop().await;
}

#[tokio::test]
async fn a_first_setup_opened_again_during_its_save_shows_that_save_at_once() {
    let (mut f, _) = fixture().await;
    let replies = first_save(&mut f, SplitApplyState::Applied).await;
    let instance = f.screen.split.setup.as_ref().unwrap().instance;
    press(&mut f.screen, KeyCode::Esc);

    let again = f.screen.split_action(Action::SplitToggle).unwrap();

    assert!(again.is_empty(), "the running save needs no new list");
    assert!(window_drawn(&f.screen));
    assert_eq!(f.screen.split.setup.as_ref().unwrap().instance, instance);
    assert_eq!(setup(&f.screen).model().busy(), Some(SetupBusy::Saving));
    let refresh = deliver(&mut f.screen, replies);
    assert_eq!(setup(&f.screen).model().step(), SetupStep::Done);
    settle(&mut f.screen, refresh).await;
    let close = activate(&mut f.screen, SetupFocus::Read);
    assert!(f.screen.split.setup.is_none());
    assert_eq!(
        f.screen.status.notice(),
        Some(LEFT),
        "the window has shown the result; no second notice says it again"
    );
    settle(&mut f.screen, close).await;
    f.stop().await;
}

/// Only the command that opens a setup shows it again. Turning sorting on or off does its own
/// work, although a setup still saves.
#[tokio::test]
async fn turning_sorting_on_or_off_does_not_open_a_left_window() {
    let (mut f, _) = fixture().await;
    let replies = first_save(&mut f, SplitApplyState::Applied).await;
    press(&mut f.screen, KeyCode::Esc);
    let off = f.screen.split_set_enabled(false);
    assert!(!window_drawn(&f.screen), "off is no wish to set up");
    let refresh = deliver(&mut f.screen, replies);
    settle(&mut f.screen, refresh).await;
    settle(&mut f.screen, off).await;
    f.stop().await;

    let (mut f, _) = fixture().await;
    let replies = settings_save(&mut f).await;
    press(&mut f.screen, KeyCode::Esc);
    let on = f.screen.split_set_enabled(true);
    assert!(!window_drawn(&f.screen), "on is no wish to see settings");
    let refresh = deliver(&mut f.screen, replies);
    settle(&mut f.screen, refresh).await;
    settle(&mut f.screen, on).await;
    f.stop().await;
}

#[tokio::test]
async fn settings_opened_again_during_their_save_show_that_save_at_once() {
    let (mut f, _) = fixture().await;
    let replies = settings_save(&mut f).await;
    press(&mut f.screen, KeyCode::Esc);

    let again = f.screen.split_action(Action::SplitSetup).unwrap();

    assert!(again.is_empty(), "the running save needs no new list");
    assert!(window_drawn(&f.screen));
    let refresh = deliver(&mut f.screen, replies);
    assert_eq!(setup(&f.screen).model().step(), SetupStep::Done);
    settle(&mut f.screen, refresh).await;
    f.stop().await;
}

#[tokio::test]
async fn a_window_opened_while_a_left_setup_saves_has_the_keys_and_stays_open() {
    fn name(screen: &MailScreen) -> &str {
        let (_, manager) = screen.split.manager.as_ref().expect("the open window");
        manager.editor().expect("its form").name.value()
    }
    let (mut f, _) = fixture().await;
    let replies = settings_save(&mut f).await;
    press(&mut f.screen, KeyCode::Esc);

    let list = f.screen.split_action(Action::SplitCreate).unwrap();
    f.screen.update(Msg::Paste("Receip".to_owned().into()));
    press(&mut f.screen, KeyCode::Char('t'));
    press(&mut f.screen, KeyCode::Char('s'));

    assert_eq!(name(&f.screen), "Receipts");
    assert!(!window_drawn(&f.screen));
    let refresh = deliver(&mut f.screen, replies);
    assert!(f.screen.split.setup.is_none());
    assert_eq!(
        f.screen.status.notice(),
        Some("Jev setup settings are saved.")
    );
    settle(&mut f.screen, list).await;
    settle(&mut f.screen, refresh).await;
    assert_eq!(name(&f.screen), "Receipts");
    f.stop().await;
}

#[tokio::test]
async fn a_window_that_waits_for_its_list_opens_although_a_left_setup_ends_first() {
    let (mut f, _) = fixture().await;
    let replies = settings_save(&mut f).await;
    press(&mut f.screen, KeyCode::Esc);
    f.screen.split.definitions_current = false;
    let list = f.screen.split_action(Action::SplitManage).unwrap();
    assert!(!list.is_empty());
    assert!(f.screen.split.manager.is_none(), "it waits for the list");

    let refresh = deliver(&mut f.screen, replies);
    settle(&mut f.screen, list).await;
    settle(&mut f.screen, refresh).await;

    assert!(f.screen.split.manager.is_some());
    f.stop().await;
}

#[tokio::test]
async fn escape_while_the_setup_loads_gives_the_mail_back_without_a_word() {
    let (mut f, _) = fixture().await;
    let connect = f.opening().await;
    assert!(window_drawn(&f.screen));

    assert!(press(&mut f.screen, KeyCode::Esc).is_empty());

    assert_mail_is_back(&mut f.screen);
    settle(&mut f.screen, connect).await;
    assert!(f.screen.split.setup.is_none());
    assert_eq!(f.screen.status.notice(), None);
    assert_mail_is_back(&mut f.screen);
    f.stop().await;
}

#[tokio::test]
async fn a_setup_that_closes_does_not_cover_the_mail() {
    let (mut f, _) = fixture().await;
    let opening = f.opening().await;
    settle(&mut f.screen, opening).await;

    let cancel = press(&mut f.screen, KeyCode::Esc);

    assert_eq!(cancel.len(), 1, "the session is closed in the background");
    assert_mail_is_back(&mut f.screen);
    settle(&mut f.screen, cancel).await;
    assert!(f.screen.split.setup.is_none());
    assert_eq!(f.screen.status.notice(), None);
    f.stop().await;
}

#[tokio::test]
async fn a_setup_opened_again_while_the_left_one_closes_starts_anew() {
    let (mut f, _) = fixture().await;
    let opening = f.opening().await;
    settle(&mut f.screen, opening).await;
    assert!(activate(&mut f.screen, SetupFocus::Account(0)).is_empty());
    assert_eq!(setup(&f.screen).model().draft().accounts.len(), 1);
    let cancel = press(&mut f.screen, KeyCode::Esc);

    let again = f.screen.split_action(Action::SplitToggle).unwrap();
    press(&mut f.screen, KeyCode::Char('g'));
    assert!(f.screen.chord.is_pending(), "half of a key command");
    settle(&mut f.screen, again).await;

    assert!(window_drawn(&f.screen));
    assert!(!f.screen.chord.is_pending(), "the window ends it");
    assert_eq!(setup(&f.screen).model().step(), SetupStep::Loading);
    settle(&mut f.screen, cancel).await;
    let model = setup(&f.screen).model();
    assert_eq!(model.step(), SetupStep::Consent);
    assert!(model.draft().accounts.is_empty(), "consent is given again");
    let close = press(&mut f.screen, KeyCode::Esc);
    settle(&mut f.screen, close).await;
    assert_eq!(
        std::fs::read_to_string(f.paths.config_file()).unwrap(),
        CONFIG
    );
    f.stop().await;
}
