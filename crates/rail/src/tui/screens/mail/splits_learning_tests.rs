//! What the Learning page reads, offers and sends. Each test uses the keys and the replies of the
//! window, and looks at the screen as a person does.

use crossterm::event::KeyEventKind;

use super::*;
use crate::tui::data::splits_link::SplitEffect;
use crate::tui::screens::mail::splits::UiOutcome;

#[path = "splits_learning_failure_tests.rs"]
mod failures;

pub(super) const WORK: &str = "work@example.test";
pub(super) const HOME: &str = "home@example.test";

const READ_FAILED: &str = "Rail could not read what your choices teach. r reads again.";
const LOADING: &str = "Loading what your choices teach...";

pub(super) fn row(n: u8, hint: SplitHintState) -> SplitLearningRow {
    SplitLearningRow {
        split_id: id(n),
        choices: 12,
        examples: 4,
        training: None,
        hint,
    }
}

pub(super) fn account(
    address: &str,
    hints_allowed: bool,
    splits: Vec<SplitLearningRow>,
) -> SplitLearningAccount {
    SplitLearningAccount {
        account: address.into(),
        hints_allowed,
        splits,
    }
}

pub(super) fn answer(accounts: Vec<SplitLearningAccount>) -> SplitLearningResponse {
    SplitLearningResponse {
        view_revision: SplitViewRevision(1),
        teaches_similar: true,
        accounts,
    }
}

pub(super) fn tested() -> HintTest {
    HintTest {
        pairs: 20,
        wrong_with: 1,
        wrong_without: 18,
    }
}

/// Work allows hints and has two splits. Home does not allow them and has one split.
pub(super) fn two_accounts() -> SplitLearningResponse {
    answer(vec![
        account(
            WORK,
            true,
            vec![
                row(1, SplitHintState::Planned),
                row(2, SplitHintState::NotBetter { test: tested() }),
            ],
        ),
        account(HOME, false, vec![row(3, SplitHintState::Off)]),
    ])
}

fn list(view_revision: i64) -> SplitListResponse {
    let mut list = listing();
    list.view_revision = SplitViewRevision(view_revision);
    list.definitions.push(definition(3, "Travel"));
    list
}

/// The page after its first answer.
pub(super) fn page(answer: SplitLearningResponse) -> SplitUi {
    let mut ui = SplitUi::new(list(1), FieldKeys::Readline);
    let read = ui.open_learning().effect.expect("the first read");
    reply(&mut ui, &read, SplitReply::Learning(answer));
    ui
}

pub(super) fn reply(ui: &mut SplitUi, effect: &SplitEffect, reply: SplitReply) -> UiOutcome {
    ui.finish(effect.ticket, Ok(reply))
}

pub(super) fn screen_of(ui: &SplitUi, width: u16, height: u16, icons: Icons) -> String {
    snapshot(width, height, |frame| {
        ui.view(frame, frame.area(), &Theme::default(), icons)
    })
}

fn screen(ui: &SplitUi) -> String {
    screen_of(ui, 90, 24, Icons::Ascii)
}

pub(super) fn press(ui: &mut SplitUi, letter: char) -> UiOutcome {
    ui.key(key(KeyCode::Char(letter)))
}

/// The line of the selected split.
fn selected(ui: &SplitUi) -> String {
    let screen = screen(ui);
    let marked: Vec<_> = screen
        .lines()
        .filter_map(|line| line.split_once("> ").map(|(_, rest)| rest.trim_end()))
        .collect();
    assert_eq!(marked.len(), 1, "one row is selected:\n{screen}");
    marked[0].to_owned()
}

fn is_read(effect: Option<&SplitEffect>) -> bool {
    effect.is_some_and(|effect| {
        matches!(
            effect.command,
            SplitCommand::Learning(SplitLearningRequest {})
        )
    })
}

fn sends_nothing(outcome: &UiOutcome) -> bool {
    outcome.effect.is_none() && !outcome.close && outcome.teach.is_none()
}

/// Reads the text of the consent step to its end, as a person does.
pub(super) fn read_on(ui: &mut SplitUi) {
    for _ in 0..80 {
        if screen(ui).contains("y Allow hints") {
            return;
        }
        assert!(sends_nothing(&ui.key(key(KeyCode::Down))));
    }
    panic!("the text has no end:\n{}", screen(ui));
}

/// Selects the row of Home, which is the last one, and says yes to its hints.
fn allow_home(ui: &mut SplitUi) -> SplitEffect {
    for _ in 0..3 {
        ui.key(key(KeyCode::Down));
    }
    assert!(sends_nothing(&press(ui, 'h')));
    let text = screen(ui);
    assert!(text.contains(HOME) && !text.contains(WORK), "{text}");
    read_on(ui);
    let effect = press(ui, 'y').effect.expect("the yes goes out");
    let SplitCommand::HintConsent(request) = &effect.command else {
        panic!("the yes is a consent for hints")
    };
    assert_eq!((request.account.as_str(), request.allow), (HOME, true));
    effect
}

/// Work is selected at the start and has an approval.
fn stop_work(ui: &mut SplitUi) -> SplitEffect {
    assert!(sends_nothing(&press(ui, 'h')));
    let text = screen(ui);
    assert!(text.contains(WORK) && !text.contains(HOME), "{text}");
    let effect = press(ui, 'y').effect.expect("the stop goes out");
    let SplitCommand::HintConsent(request) = &effect.command else {
        panic!("the stop is a consent for hints")
    };
    assert_eq!((request.account.as_str(), request.allow), (WORK, false));
    effect
}

/// The second split of Work can get a new test.
fn new_test(ui: &mut SplitUi) -> SplitEffect {
    ui.key(key(KeyCode::Down));
    let effect = press(ui, 'x').effect.expect("the wish for a test goes out");
    let SplitCommand::HintReset(request) = &effect.command else {
        panic!("x asks for a new test")
    };
    assert_eq!((request.account.as_str(), request.split_id), (WORK, id(2)));
    effect
}

#[test]
fn the_page_reads_once_and_again_after_a_change_of_the_view() {
    let mut ui = SplitUi::new(list(1), FieldKeys::Readline);
    let first = ui.open_learning();
    assert!(is_read(first.effect.as_ref()));
    assert_eq!(ui.page(), Page::Learning);
    assert!(screen(&ui).contains(LOADING), "{}", screen(&ui));
    assert!(ui.renew_learning().is_none(), "a read is on its way");

    let outcome = reply(
        &mut ui,
        &first.effect.unwrap(),
        SplitReply::Learning(two_accounts()),
    );
    assert!(sends_nothing(&outcome));
    assert!(!screen(&ui).contains(LOADING), "{}", screen(&ui));
    assert!(screen(&ui).contains("Billing"), "{}", screen(&ui));
    assert!(ui.renew_learning().is_none(), "the rows are current");

    ui.refresh(list(2));
    let again = ui.renew_learning();
    assert!(is_read(again.as_ref()), "the list is newer than the rows");
    assert!(screen(&ui).contains("Billing"), "the old rows stay");
    let mut newer = two_accounts();
    newer.view_revision = SplitViewRevision(2);
    newer.accounts[0].splits[0].choices = 4_321;
    reply(&mut ui, &again.unwrap(), SplitReply::Learning(newer));
    assert!(screen(&ui).contains("4,321"), "{}", screen(&ui));
    assert!(ui.renew_learning().is_none());
}

#[test]
fn a_page_that_is_not_open_reads_nothing() {
    let mut ui = page(two_accounts());
    ui.key(key(KeyCode::Esc));
    ui.refresh(list(2));
    assert!(ui.renew_learning().is_none());

    let mut manage = SplitUi::new(list(1), FieldKeys::Readline);
    manage.refresh(list(2));
    assert!(manage.renew_learning().is_none());
}

#[test]
fn an_answer_that_is_already_old_is_read_again_once() {
    let mut ui = SplitUi::new(list(1), FieldKeys::Readline);
    let first = ui.open_learning().effect.unwrap();
    ui.observe_changed(SplitViewRevision(3));
    let mut old = two_accounts();
    old.view_revision = SplitViewRevision(2);

    let second = reply(&mut ui, &first, SplitReply::Learning(old.clone())).effect;
    assert!(is_read(second.as_ref()), "the view changed during the read");
    let third = reply(&mut ui, &second.unwrap(), SplitReply::Learning(old));
    assert!(
        sends_nothing(&third),
        "an equal answer starts no third read"
    );
    assert!(screen(&ui).contains("Billing"), "{}", screen(&ui));

    ui.refresh(list(3));
    assert!(is_read(ui.renew_learning().as_ref()), "the next list does");
}

#[test]
fn moves_stop_at_the_ends_and_cross_the_accounts() {
    let mut ui = page(two_accounts());
    assert!(selected(&ui).starts_with("Billing"));
    ui.key(key(KeyCode::Up));
    assert!(selected(&ui).starts_with("Billing"), "no wrap at the start");
    ui.key(key(KeyCode::Down));
    assert!(selected(&ui).starts_with("Needs reply"));
    ui.key(key(KeyCode::Tab));
    assert!(selected(&ui).starts_with("Travel"), "the next account");
    ui.key(key(KeyCode::Down));
    assert!(selected(&ui).starts_with("Travel"), "no wrap at the end");
    ui.key(key(KeyCode::BackTab));
    assert!(selected(&ui).starts_with("Needs reply"));
}

#[test]
fn moves_work_while_a_read_runs() {
    let mut ui = page(two_accounts());
    ui.refresh(list(2));
    let read = ui.renew_learning().expect("a newer list");
    assert!(sends_nothing(&ui.key(key(KeyCode::Down))));
    assert!(selected(&ui).starts_with("Needs reply"));
    assert!(sends_nothing(&press(&mut ui, 'h')));
    assert!(screen(&ui).contains("Stop hints for work@example.test?"));

    let mut newer = two_accounts();
    newer.view_revision = SplitViewRevision(2);
    reply(&mut ui, &read, SplitReply::Learning(newer));
    assert!(
        screen(&ui).contains("Stop hints for work@example.test?"),
        "an answer that settles nothing leaves the question open:\n{}",
        screen(&ui)
    );
}

#[test]
fn the_selected_split_stays_selected_in_a_new_answer() {
    let mut ui = page(two_accounts());
    ui.key(key(KeyCode::Down));
    let next = |ui: &mut SplitUi, change: &dyn Fn(&mut SplitLearningResponse), view: i64| {
        ui.refresh(list(view));
        let read = ui.renew_learning().expect("a newer list");
        let mut newer = two_accounts();
        newer.view_revision = SplitViewRevision(view);
        change(&mut newer);
        reply(ui, &read, SplitReply::Learning(newer));
    };

    next(&mut ui, &|answer| answer.accounts[0].splits.reverse(), 2);
    assert!(selected(&ui).starts_with("Needs reply"), "the same split");
    next(&mut ui, &|answer| answer.accounts.reverse(), 3);
    assert!(selected(&ui).starts_with("Needs reply"), "the same account");
    let without_it = |answer: &mut SplitLearningResponse| {
        answer.accounts[0].splits.pop();
        answer.accounts.reverse();
    };
    next(&mut ui, &without_it, 4);
    assert!(
        selected(&ui).starts_with("Billing"),
        "its account comes next"
    );
    next(&mut ui, &|_| (), 5);
    assert!(
        selected(&ui).starts_with("Needs reply"),
        "a split that comes back is selected again, because the person made no other move"
    );
    next(&mut ui, &|answer| _ = answer.accounts.remove(0), 6);
    assert!(
        selected(&ui).starts_with("Travel"),
        "then the first row of all"
    );
}

#[test]
fn the_first_row_stays_selected_when_another_one_comes_before_it() {
    let mut ui = page(two_accounts());
    ui.refresh(list(2));
    let read = ui.renew_learning().expect("a newer list");
    let mut newer = two_accounts();
    newer.view_revision = SplitViewRevision(2);
    newer.accounts[0].splits.reverse();
    reply(&mut ui, &read, SplitReply::Learning(newer));
    assert!(
        selected(&ui).starts_with("Billing"),
        "a key must not reach another split than the one on the screen before:\n{}",
        screen(&ui)
    );
}

#[test]
fn h_offers_allow_or_stop_for_the_account_of_the_row() {
    let mut ui = page(two_accounts());
    assert!(screen(&ui).contains("h Stop hints"), "{}", screen(&ui));
    assert!(sends_nothing(&press(&mut ui, 'h')));
    assert!(
        screen(&ui).contains("Stop hints for work@example.test?"),
        "{}",
        screen(&ui)
    );
    ui.key(key(KeyCode::Esc));

    for _ in 0..2 {
        ui.key(key(KeyCode::Down));
    }
    assert!(screen(&ui).contains("h Hints for Jev"), "{}", screen(&ui));
    assert!(sends_nothing(&press(&mut ui, 'h')));
    let text = screen(&ui);
    assert!(text.contains("With hints on, Jev also gets this"), "{text}");
    assert!(text.contains(HOME) && !text.contains(WORK), "{text}");
}

#[test]
fn h_works_for_an_account_without_a_split_with_a_question() {
    let mut ui = page(answer(vec![account(HOME, false, Vec::new())]));
    assert!(selected(&ui).starts_with("No enabled split with a question."));
    assert!(sends_nothing(&press(&mut ui, 'h')));
    read_on(&mut ui);
    let effect = press(&mut ui, 'y').effect.expect("the yes goes out");
    assert!(matches!(
        effect.command,
        SplitCommand::HintConsent(SplitHintConsentRequest { account, allow: true })
            if account == HOME
    ));
}

#[test]
fn h_offers_only_stop_while_choices_teach_nothing() {
    let mut paused = two_accounts();
    paused.teaches_similar = false;
    let mut ui = page(paused);
    assert!(screen(&ui).contains("h Stop hints"), "{}", screen(&ui));
    stop_work(&mut ui);

    let mut off = two_accounts();
    off.teaches_similar = false;
    let mut ui = page(off);
    for _ in 0..2 {
        ui.key(key(KeyCode::Down));
    }
    let text = screen(&ui);
    assert!(!text.contains("h Hints for Jev"), "{text}");
    assert!(sends_nothing(&press(&mut ui, 'h')));
    assert_eq!(screen(&ui), text, "h does nothing here");
}

#[test]
fn only_an_approved_account_is_called_paused() {
    let mut paused = two_accounts();
    paused.teaches_similar = false;
    let text = screen(&page(paused));
    let line = |account: &str| {
        text.lines()
            .find(|line| line.contains(account))
            .unwrap_or_else(|| panic!("{account} has a line:\n{text}"))
    };
    assert!(line(WORK).contains("Hints for Jev: paused, :teach-similar is off"));
    assert!(line(HOME).contains("Hints for Jev: off"), "{text}");
    assert!(!line(HOME).contains("paused"), "{text}");
}

#[test]
fn y_is_refused_until_the_last_sentence_was_visible() {
    let mut ui = page(answer(vec![account(HOME, false, Vec::new())]));
    press(&mut ui, 'h');
    let small = |ui: &SplitUi| screen_of(ui, 40, 12, Icons::Ascii);
    assert!(small(&ui).contains("Down Read on"), "{}", small(&ui));
    assert!(!small(&ui).contains("y Allow hints"), "{}", small(&ui));
    assert!(
        sends_nothing(&press(&mut ui, 'y')),
        "the text goes on below"
    );

    let mut lines = 0;
    while !small(&ui).contains("already sent.") {
        assert!(sends_nothing(&press(&mut ui, 'y')), "after {lines} lines");
        ui.key(key(KeyCode::Down));
        lines += 1;
        assert!(lines < 80, "the text has an end:\n{}", small(&ui));
    }
    assert!(small(&ui).contains("y Allow hints"), "{}", small(&ui));
    ui.key(key(KeyCode::Up));
    assert!(
        small(&ui).contains("y Allow hints"),
        "a sentence that was read stays read:\n{}",
        small(&ui)
    );
    assert!(press(&mut ui, 'y').effect.is_some());
}

#[test]
fn esc_in_the_consent_step_sends_nothing() {
    for account_is_allowed in [false, true] {
        let mut ui = page(answer(vec![account(
            HOME,
            account_is_allowed,
            vec![row(1, SplitHintState::Off)],
        )]));
        let table = screen(&ui);
        press(&mut ui, 'h');
        assert_ne!(screen(&ui), table, "a question is open");
        assert!(
            sends_nothing(&ui.key(key(KeyCode::Esc))),
            "back to the table"
        );
        assert_eq!(screen(&ui), table);
        assert_eq!(ui.page(), Page::Learning);
        assert!(ui.key(key(KeyCode::Esc)).close, "then the window closes");
    }
}

#[test]
fn a_step_ends_when_a_new_answer_settles_its_question() {
    let settled = |rows: usize, change: &dyn Fn(&mut SplitLearningResponse)| {
        let mut ui = page(two_accounts());
        for _ in 0..rows {
            ui.key(key(KeyCode::Down));
        }
        press(&mut ui, 'h');
        assert!(!screen(&ui).contains("CHOICES"), "{}", screen(&ui));
        ui.refresh(list(2));
        let read = ui.renew_learning().expect("a newer list");
        let mut newer = two_accounts();
        newer.view_revision = SplitViewRevision(2);
        change(&mut newer);
        reply(&mut ui, &read, SplitReply::Learning(newer));
        assert!(sends_nothing(&press(&mut ui, 'y')), "no question is open");
        screen(&ui)
    };
    let stopped = settled(0, &|answer| answer.accounts[0].hints_allowed = false);
    assert!(stopped.contains("CHOICES"), "{stopped}");
    let allowed = settled(2, &|answer| answer.accounts[1].hints_allowed = true);
    assert!(allowed.contains("CHOICES"), "{allowed}");
    let other_way = settled(2, &|answer| {
        answer.accounts[0].hints_allowed = false;
        answer.accounts[1].hints_allowed = true;
    });
    assert!(other_way.contains("CHOICES"), "{other_way}");
    let switched_off = settled(2, &|answer| answer.teaches_similar = false);
    assert!(switched_off.contains("CHOICES"), "{switched_off}");
    let gone = settled(0, &|answer| _ = answer.accounts.remove(0));
    assert!(gone.contains("CHOICES"), "{gone}");
}

#[test]
fn x_is_offered_only_for_a_hint_that_is_not_in_use() {
    let live = HintLive {
        with_corrected: 1,
        without_corrected: 2,
        answers: Some(HintAnswers {
            with: 14,
            without: 5,
        }),
    };
    let test = tested();
    for (state, offered) in [
        (SplitHintState::Off, false),
        (SplitHintState::Paused, false),
        (SplitHintState::Planned, false),
        (SplitHintState::Few, false),
        (SplitHintState::Testing { answered: 3, of: 8 }, false),
        (
            SplitHintState::InUse {
                form: HintForm::Soft,
                since: 1,
                test,
                live,
            },
            false,
        ),
        (SplitHintState::NotBetter { test }, true),
        (SplitHintState::TakenBack { since: 1, test }, true),
        (SplitHintState::ModelChanged { test }, true),
    ] {
        let name = format!("{state:?}");
        let mut ui = page(answer(vec![account(WORK, true, vec![row(1, state)])]));
        let text = screen(&ui);
        assert_eq!(text.contains("x New test"), offered, "{name}\n{text}");
        let sent = press(&mut ui, 'x').effect;
        assert_eq!(sent.is_some(), offered, "{name}");
        if let Some(effect) = sent {
            assert!(matches!(
                effect.command,
                SplitCommand::HintReset(SplitHintResetRequest { account, split_id })
                    if account == WORK && split_id == id(1)
            ));
        }
    }
}

#[test]
fn t_is_offered_only_when_mail_waits() {
    let mut ui = page(two_accounts());
    assert!(!screen(&ui).contains("t Teach me"), "{}", screen(&ui));
    assert!(sends_nothing(&press(&mut ui, 't')));

    let first = WaitingConversation {
        thread: thread(7),
        subject: "Invoice of April".into(),
        split_id: id(2),
    };
    let mut waiting = list(1);
    waiting.waiting = WaitingMail {
        total: 3,
        first: vec![first.clone()],
    };
    ui.refresh(waiting);
    let text = screen(&ui);
    assert!(text.contains("t Teach me"), "{text}");
    assert!(
        text.contains("3 conversations wait for your answer. Press t."),
        "{text}"
    );
    let outcome = press(&mut ui, 't');
    assert_eq!(outcome.teach, Some(first), "the newest one");
    assert!(outcome.effect.is_none());
}

#[test]
fn a_saved_change_is_named_and_read_again() {
    let notice = |outcome: &UiOutcome| {
        assert!(is_read(outcome.effect.as_ref()), "the rows are read again");
        assert!(!outcome.close);
        outcome.notice.as_ref().map(|notice| notice.text.clone())
    };
    let consent = |accounts: &[&str]| {
        SplitReply::HintConsent(SplitHintConsentResponse {
            accounts: accounts.iter().map(|&account| account.into()).collect(),
        })
    };

    let mut ui = page(two_accounts());
    let yes = allow_home(&mut ui);
    let outcome = reply(&mut ui, &yes, consent(&[HOME, WORK]));
    assert_eq!(
        notice(&outcome).as_deref(),
        Some("Hints are on for home@example.test. Rail tests them before use.")
    );
    assert!(screen(&ui).contains("CHOICES"), "the table is back");

    let mut ui = page(two_accounts());
    let stop = stop_work(&mut ui);
    let outcome = reply(&mut ui, &stop, consent(&[]));
    assert_eq!(
        notice(&outcome).as_deref(),
        Some("Hints are off for work@example.test.")
    );
    assert!(screen(&ui).contains("CHOICES"), "the table is back");

    let reset = |done: bool| {
        let mut ui = page(two_accounts());
        let wish = new_test(&mut ui);
        let answer = SplitReply::HintReset(SplitHintResetResponse { reset: done });
        notice(&reply(&mut ui, &wish, answer))
    };
    assert_eq!(
        reset(true).as_deref(),
        Some("Rail plans a new test of the hint.")
    );
    assert_eq!(reset(false), None, "nothing was there to forget");
}

#[test]
fn only_y_answers_the_question_before_a_stop() {
    let mut ui = page(two_accounts());
    assert!(sends_nothing(&press(&mut ui, 'h')));
    let question = screen(&ui);
    assert!(question.contains("Stop hints for Jev"), "{question}");
    for letter in ['h', 'n', 'r', 's', 't', 'x'] {
        assert!(sends_nothing(&press(&mut ui, letter)), "{letter}");
        assert_eq!(screen(&ui), question, "{letter}");
    }
}

#[test]
fn the_page_opens_again_without_its_old_rows() {
    let mut ui = page(two_accounts());
    ui.key(key(KeyCode::Down));
    let read = ui.open_learning().effect.expect("the page reads");
    let text = screen(&ui);
    assert!(
        text.contains(LOADING) && !text.contains("Billing"),
        "{text}"
    );
    reply(&mut ui, &read, SplitReply::Learning(two_accounts()));
    assert!(selected(&ui).starts_with("Billing"), "the first row");
}

#[test]
fn a_write_takes_the_place_of_a_running_read_and_its_late_answer_is_ignored() {
    let mut ui = page(two_accounts());
    ui.refresh(list(2));
    let read = ui.renew_learning().expect("a newer list");
    let stop = stop_work(&mut ui);
    assert!(screen(&ui).contains("Saving..."), "{}", screen(&ui));

    let mut late = two_accounts();
    late.view_revision = SplitViewRevision(2);
    late.accounts[0].splits[0].choices = 4_321;
    assert!(sends_nothing(&reply(
        &mut ui,
        &read,
        SplitReply::Learning(late)
    )));
    assert!(
        screen(&ui).contains("Saving..."),
        "the stop is still on its way"
    );
    let outcome = reply(
        &mut ui,
        &stop,
        SplitReply::HintConsent(SplitHintConsentResponse {
            accounts: Vec::new(),
        }),
    );
    assert!(
        is_read(outcome.effect.as_ref()),
        "the new read brings the rows"
    );
    assert!(!screen(&ui).contains("4,321"), "{}", screen(&ui));
}

#[test]
fn only_esc_works_during_a_write() {
    let mut ui = page(two_accounts());
    new_test(&mut ui);
    let saving = screen(&ui);
    assert!(saving.contains("Saving..."), "{saving}");
    for letter in ['h', 'x', 't', 'r', 'y'] {
        assert!(
            sends_nothing(&press(&mut ui, letter)),
            "{letter}: one write at a time"
        );
        assert_eq!(screen(&ui), saving, "{letter}");
    }
    for move_key in [KeyCode::Up, KeyCode::Down, KeyCode::Tab, KeyCode::BackTab] {
        assert!(sends_nothing(&ui.key(key(move_key))));
        assert_eq!(screen(&ui), saving, "{move_key:?}");
    }
    assert!(ui.key(key(KeyCode::Esc)).close);
}

#[test]
fn esc_during_a_write_goes_to_the_table_and_then_closes() {
    let mut ui = page(two_accounts());
    stop_work(&mut ui);
    assert!(sends_nothing(&ui.key(key(KeyCode::Esc))));
    let table = screen(&ui);
    assert!(
        table.contains("CHOICES") && table.contains("Saving..."),
        "{table}"
    );
    assert!(ui.key(key(KeyCode::Esc)).close, "the daemon ends the write");
}

#[test]
fn a_held_letter_does_nothing_and_a_held_arrow_moves() {
    let held = |code| KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Repeat);
    let mut ui = page(two_accounts());
    let table = screen(&ui);
    for letter in ['h', 'x', 't', 'r'] {
        assert!(sends_nothing(&ui.key(held(KeyCode::Char(letter)))));
        assert_eq!(screen(&ui), table, "{letter}");
    }
    press(&mut ui, 'h');
    assert!(
        sends_nothing(&ui.key(held(KeyCode::Char('y')))),
        "a yes needs its own press"
    );
    ui.key(key(KeyCode::Esc));
    ui.key(held(KeyCode::Down));
    assert_eq!(ui.page(), Page::Learning);
    assert!(selected(&ui).starts_with("Needs reply"));
}

#[test]
fn letters_with_ctrl_or_alt_do_nothing() {
    let mut ui = page(two_accounts());
    let table = screen(&ui);
    for letter in ['h', 'x', 't', 'r'] {
        for modifier in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            let outcome = ui.key(KeyEvent::new(KeyCode::Char(letter), modifier));
            assert!(sends_nothing(&outcome), "{letter} with {modifier:?}");
            assert_eq!(screen(&ui), table, "{letter} with {modifier:?}");
        }
    }
}
