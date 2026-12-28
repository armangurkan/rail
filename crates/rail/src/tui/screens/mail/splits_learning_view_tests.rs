//! How the Learning page looks: its table, its details and its two questions, at each size.

use ratatui::{Terminal, backend::TestBackend, style::Style};

use super::learning::{HOME, WORK, account, answer, page, reply, row, screen_of, tested};
use super::*;
use crate::tui::clock::Clock;
use crate::tui::screens::mail::splits::TeachUndo;
use crate::tui::test_util::NOW;

#[path = "splits_learning_layout_tests.rs"]
mod layout;

const DAY: i64 = 86_400;
const SIZES: [(u16, u16); 4] = [(90, 24), (150, 40), (60, 18), (40, 12)];
const SETS: [(&str, Icons); 2] = [("unicode", Icons::Unicode), ("ascii", Icons::Ascii)];

fn drawn(ui: &SplitUi, width: u16, height: u16, icons: Icons) -> String {
    let clock = Clock::fixed(NOW, jiff::tz::TimeZone::UTC);
    snapshot(width, height, |frame| {
        ui.view_at(
            frame,
            frame.area(),
            &Theme::default(),
            icons,
            &clock,
            TeachUndo::default(),
        );
    })
}

fn at_90x24(ui: &SplitUi) -> String {
    drawn(ui, 90, 24, Icons::Ascii)
}

/// The words of a page in one line, so that a sentence can be found across its lines.
fn words(page: &str) -> String {
    page.lines()
        .map(|line| line.trim().trim_matches('│').trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn training(days_ago: i64, signed_examples: usize) -> SplitTrainingReport {
    SplitTrainingReport {
        finished_at: NOW - days_ago * DAY,
        milliseconds: 8,
        status: rail_core::ops::daemon::SplitTrainingStatus {
            backend: "cpu".into(),
            device_name: None,
            fallback_reason: None,
            signed_examples,
        },
    }
}

fn in_use(live: HintLive) -> SplitHintState {
    SplitHintState::InUse {
        form: HintForm::Soft,
        since: NOW - 22 * DAY,
        test: tested(),
        live,
    }
}

fn some_answers() -> HintLive {
    HintLive {
        with_corrected: 1,
        without_corrected: 2,
        answers: Some(HintAnswers {
            with: 14,
            without: 5,
        }),
    }
}

/// Work uses a hint for its first split; the second one has too few choices. Home allows no hint.
fn learned() -> SplitLearningResponse {
    let billing = SplitLearningRow {
        choices: 1_323,
        examples: 104,
        training: Some(training(22, 34)),
        ..row(1, in_use(some_answers()))
    };
    let reply = SplitLearningRow {
        examples: 1,
        ..row(2, SplitHintState::Few)
    };
    let travel = SplitLearningRow {
        choices: 0,
        examples: 0,
        ..row(3, SplitHintState::Off)
    };
    answer(vec![
        account(WORK, true, vec![billing, reply]),
        account(HOME, false, vec![travel]),
    ])
}

fn learned_page() -> SplitUi {
    page_with_waiting_mail(learned())
}

/// The page with these rows while two conversations wait for an answer.
fn page_with_waiting_mail(answer: SplitLearningResponse) -> SplitUi {
    let mut ui = page(answer);
    let mut list = listing();
    list.definitions.push(definition(3, "Travel"));
    list.waiting = WaitingMail {
        total: 2,
        first: vec![WaitingConversation {
            thread: thread(7),
            subject: "Invoice of April".into(),
            split_id: id(1),
        }],
    };
    ui.refresh(list);
    ui
}

/// Two accounts with six splits each: more than one screen.
fn many_splits() -> SplitUi {
    let mut list = listing();
    list.definitions = (1..=12)
        .map(|n| definition(n, &format!("Split {n:02}")))
        .collect();
    let mut ui = SplitUi::new(list, FieldKeys::Readline);
    let read = ui.open_learning().effect.unwrap();
    let splits = |numbers: std::ops::RangeInclusive<u8>| {
        numbers
            .map(|n| match n {
                3 | 12 => SplitLearningRow {
                    training: Some(training(22, 34)),
                    ..row(n, in_use(some_answers()))
                },
                _ => row(n, SplitHintState::Few),
            })
            .collect()
    };
    let all = answer(vec![
        account(WORK, true, splits(1..=6)),
        account(HOME, true, splits(7..=12)),
    ]);
    reply(&mut ui, &read, SplitReply::Learning(all));
    ui
}

fn press(ui: &mut SplitUi, code: KeyCode) {
    let outcome = ui.key(key(code));
    assert!(outcome.effect.is_none() && !outcome.close);
}

#[test]
fn split_learning_fits_each_size_in_both_glyph_sets() {
    for (set, icons) in SETS {
        for (width, height) in SIZES {
            insta::assert_snapshot!(
                format!("split_learning_{set}_{width}x{height}"),
                drawn(&learned_page(), width, height, icons)
            );
        }
    }
}

#[test]
fn a_page_that_loads_is_empty_or_failed_says_which() {
    let mut loading = SplitUi::new(listing(), FieldKeys::Readline);
    let read = loading.open_learning().effect.unwrap();
    insta::assert_snapshot!("split_learning_loading_90x24", at_90x24(&loading));

    let mut failed = loading;
    failed.finish(read.ticket, Err(SplitErrorCode::StorageFailed));
    insta::assert_snapshot!("split_learning_failed_90x24", at_90x24(&failed));

    let empty = page(answer(Vec::new()));
    insta::assert_snapshot!("split_learning_empty_90x24", at_90x24(&empty));

    let no_question = page(answer(vec![account(HOME, false, Vec::new())]));
    insta::assert_snapshot!("split_learning_no_question_90x24", at_90x24(&no_question));
}

#[test]
fn a_paused_account_says_why() {
    let mut paused = learned();
    paused.teaches_similar = false;
    for split in &mut paused.accounts[0].splits {
        split.hint = SplitHintState::Paused;
    }
    insta::assert_snapshot!("split_learning_paused_90x24", at_90x24(&page(paused)));
}

#[test]
fn an_account_without_an_approval_says_what_to_turn_on_first() {
    let mut off = learned();
    off.teaches_similar = false;
    let mut ui = page(off);
    for _ in 0..2 {
        press(&mut ui, KeyCode::Down);
    }
    let text = at_90x24(&ui);
    assert!(text.contains("> Travel"), "{text}");
    assert!(
        words(&text).contains("Turn on :teach-similar first. Then you can allow hints here."),
        "{text}"
    );
}

#[test]
fn a_long_address_puts_the_state_of_its_hints_on_the_next_line() {
    let long = "a.person.with.a.long.name@mail.example.test";
    let split = row(1, SplitHintState::Planned);
    let ui = page(answer(vec![account(long, true, vec![split])]));
    let small = drawn(&ui, 40, 16, Icons::Ascii);
    let lines: Vec<_> = small.lines().map(str::trim_end).collect();
    let at = lines.iter().position(|line| line.starts_with("a.person."));
    let at = at.unwrap_or_else(|| panic!("the address has a line\n{small}"));
    assert!(lines[at].ends_with('…'), "{small}");
    assert_eq!(lines[at + 1], "   Hints for Jev: on", "{small}");
    let wide = at_90x24(&ui);
    assert!(
        wide.contains(&format!("{long}   Hints for Jev: on")),
        "{wide}"
    );
}

#[test]
fn both_failures_stand_above_the_rows() {
    let mut ui = learned_page();
    press(&mut ui, KeyCode::Char('h'));
    let stop = ui.key(key(KeyCode::Char('y'))).effect.expect("the stop");
    let read = ui
        .command_failed(stop.ticket, None, "the task was interrupted")
        .effect
        .expect("the rows are read again");
    ui.finish(read.ticket, Err(SplitErrorCode::StorageFailed));
    for (width, height) in [(90, 24), (40, 12)] {
        insta::assert_snapshot!(
            format!("split_learning_unconfirmed_{width}x{height}"),
            drawn(&ui, width, height, Icons::Ascii)
        );
    }
}

/// A hint that made more errors than the plain question.
const WORSE: HintTest = HintTest {
    pairs: 12,
    wrong_with: 9,
    wrong_without: 8,
};

/// The states without a hint in use: the word in the table, and the line below the split.
fn states() -> [(SplitHintState, &'static str, &'static str); 7] {
    let (test, since) = (WORSE, NOW - 22 * DAY);
    [
        (SplitHintState::Off, "off", "Press h to read what hints do."),
        (
            SplitHintState::Planned,
            "planned",
            "Rail plans the test of the hint.",
        ),
        (
            SplitHintState::Few,
            "too few",
            "A test needs Jev's answers for at least 5 of your choices from senders with a clear \
             habit. This split has fewer. Rail looks again after your next choice.",
        ),
        (
            SplitHintState::Testing {
                answered: 3,
                of: 20,
            },
            "testing",
            "Jev answers 20 of your own choices again, with the hint and without it. 3 of 20 are \
             ready.",
        ),
        (
            SplitHintState::NotBetter { test },
            "not better",
            "Test: 9 of 12 answers wrong with the hint, 8 of 12 without it. Rail asks your plain \
             question and tests again after 10 more choices.",
        ),
        (
            SplitHintState::TakenBack {
                since,
                test: tested(),
            },
            "taken back",
            "Test: 1 of 20 answers wrong with the hint, 18 of 20 without it. Taken back: Sep 18. \
             You corrected a larger part of the answers with the hint than of the plain ones. Rail \
             asks your plain question. Press x for a new test.",
        ),
        (
            SplitHintState::ModelChanged { test: tested() },
            "new model",
            "Test: 1 of 20 answers wrong with the hint, 18 of 20 without it. Another model of Jev \
             answers now. Rail asks your plain question until the hint has passed a new test. The \
             test starts at the latest a day after the last one, or press x.",
        ),
    ]
}

#[test]
fn each_state_has_its_word_and_says_what_comes_next() {
    for (state, word, says) in states() {
        let allowed = state != SplitHintState::Off;
        let numbers = match state {
            SplitHintState::NotBetter { .. } => Some(["9/12", "8/12"]),
            SplitHintState::TakenBack { .. } | SplitHintState::ModelChanged { .. } => {
                Some(["1/20", "18/20"])
            }
            _ => None,
        };
        let ui = page(answer(vec![account(WORK, allowed, vec![row(1, state)])]));
        let text = at_90x24(&ui);
        let line = text.lines().find(|line| line.contains("> Billing"));
        let line = line.unwrap_or_else(|| panic!("the row of the split:\n{text}"));
        let cells: Vec<_> = line.trim_matches([' ', '│']).split_whitespace().collect();
        let mut expected = vec![">", "Billing", "12"];
        expected.extend(word.split_whitespace());
        expected.extend(numbers.into_iter().flatten());
        assert_eq!(cells, expected, "{text}");
        assert!(words(&text).contains(says), "{word}\n{text}");
        let name = format!("split_learning_{}_90x24", word.replace(' ', "_"));
        insta::assert_snapshot!(name, text);
    }
}

/// What the page says about one split with a hint in use.
fn told_about(live: HintLive) -> String {
    let split = row(1, in_use(live));
    words(&at_90x24(&page(answer(vec![account(
        WORK,
        true,
        vec![split],
    )]))))
}

#[test]
fn a_hint_in_use_names_its_test_its_new_mail_and_its_words() {
    let text = told_about(some_answers());
    for says in [
        "In use since: Sep 18. Test: 1 of 20 answers wrong with the hint, 18 of 20 without it.",
        "New mail: you corrected 1 of 14 answers with the hint and 2 of 5 without it.",
        &format!(
            "Hint: \"{}\"",
            rail_core::splits::habit(HintForm::Soft, true)
        ),
        "For senders whose mail you keep out of the split, the hint says \"do not belong\".",
    ] {
        assert!(text.contains(says), "{says}\n{text}");
    }
    let live = |with, without, answers| HintLive {
        with_corrected: with,
        without_corrected: without,
        answers,
    };
    let answers = |with, without| Some(HintAnswers { with, without });
    for (live, says) in [
        (live(0, 0, answers(0, 0)), "New mail: no answer yet."),
        (
            live(0, 0, answers(1, 0)),
            "New mail: you corrected 0 of 1 answer with the hint and 0 of 0 without it.",
        ),
        (
            live(0, 1, answers(0, 3)),
            "New mail: you corrected 0 of 0 answers with the hint and 1 of 3 without it.",
        ),
        (
            live(3, 1, None),
            "New mail: you corrected 3 answers with the hint and 1 without it, of at least 1,000 \
             answers.",
        ),
        (
            live(1, 0, None),
            "New mail: you corrected 1 answer with the hint and 0 without it, of at least 1,000 \
             answers.",
        ),
    ] {
        let text = told_about(live);
        assert!(text.contains(says), "{says}\n{text}");
    }
}

/// The words of the page about one split with these numbers.
fn told(
    (choices, examples): (u32, u32),
    training: Option<SplitTrainingReport>,
    teaches_similar: bool,
) -> String {
    let split = SplitLearningRow {
        choices,
        examples,
        training,
        ..row(1, SplitHintState::Few)
    };
    let mut answer = answer(vec![account(WORK, true, vec![split])]);
    answer.teaches_similar = teaches_similar;
    words(&at_90x24(&page(answer)))
}

#[test]
fn the_details_tell_what_the_choices_taught() {
    for (choices, examples, on, says) in [
        (
            1_323,
            1_104,
            true,
            "Examples: 1,104 of these choices compare new mail.",
        ),
        (
            3,
            1,
            true,
            "Examples: 1 of these choices compares new mail.",
        ),
        (
            3,
            0,
            true,
            "Examples: none of these choices can compare mail yet.",
        ),
        (0, 0, true, "Examples: none yet."),
        (
            1_323,
            104,
            false,
            "Examples: 104 of these choices. They compare no mail while :teach-similar is off.",
        ),
        (
            3,
            1,
            false,
            "Examples: 1 of these choices. It compares no mail while :teach-similar is off.",
        ),
        (
            3,
            0,
            false,
            "Examples: none of these choices can compare mail yet.",
        ),
    ] {
        let text = told((choices, examples), None, on);
        assert!(text.contains(says), "{says}\n{text}");
        assert!(
            text.contains(
                "Local model: no training yet. It learns from your answers to its suggestions."
            ),
            "{text}"
        );
    }
}

#[test]
fn the_details_tell_the_last_training_and_its_device() {
    let mut on_a_gpu = training(1, 1);
    on_a_gpu.milliseconds = 1_204;
    on_a_gpu.status.backend = "metal".into();
    on_a_gpu.status.device_name = Some("Apple\u{7} M5".into());
    let mut fell_back = training(22, 34);
    fell_back.status.fallback_reason = Some("no_hardware".into());
    for (training, says) in [
        (
            training(22, 34),
            "Last training of the local model: Sep 18, CPU, 34 examples, 8 ms.",
        ),
        (
            training(0, 2),
            "Last training of the local model: 12:40, CPU, 2 examples, 8 ms.",
        ),
        (
            on_a_gpu,
            "Last training of the local model: Yesterday, Metal on Apple\\u{7} M5, 1 example, \
             1,204 ms.",
        ),
        (
            fell_back,
            "Last training of the local model: Sep 18, CPU, 34 examples, 8 ms. Rail found no \
             usable hardware GPU.",
        ),
    ] {
        let text = told((12, 4), Some(training), true);
        assert!(text.contains(says), "{says}\n{text}");
    }
}

/// The exact words of the step, in the order of the page. When their meaning changes,
/// `HINT_CONSENT_VERSION` of the core rises too, and each account has to agree again.
fn sentences(address: &str) -> [String; 8] {
    [
        "Rail can add a short hint to your question, for example \"Past choices of the user: \
         conversations from the sender of the first received message belong to this criterion.\" \
         The hint comes from your own choices."
            .into(),
        format!("With hints on, Jev also gets this for the account {address}:"),
        "- how you filed earlier mail from the sender of the mail: in the split, or not in it. \
         The hint holds no address and no text of the earlier mail."
            .into(),
        "- new mail that your lessons or the local model already filed. Without hints, Jev gets \
         this mail only when it must answer for another split, or when nothing on your computer \
         files it any more. Rail sends it to find lessons that are wrong."
            .into(),
        "- for a test before use: for each split up to 20 conversations that you filed yourself \
         and that Jev received before. They can be outside your Inbox now. A new test sends them \
         again: after a change of your question, after more choices, after a change of Jev, when \
         you allow hints again, or when you press x. In one test a conversation goes to Jev up to \
         three times, when Jev gives no answer or changes its model."
            .into(),
        "Rail uses a hint only where it made fewer errors than your plain question. One new \
         conversation in five still gets the plain question, so that Rail can compare."
            .into(),
        "Your approval for hosted sorting still applies: the same service, the same key and the \
         same rules for the data."
            .into(),
        "This holds for each split of this account, also for later ones. You can turn hints off \
         here at any time. Rail cannot call back what it already sent."
            .into(),
    ]
}

fn consent_page() -> SplitUi {
    let mut ui = page(answer(vec![account(
        HOME,
        false,
        vec![row(1, SplitHintState::Off)],
    )]));
    press(&mut ui, KeyCode::Char('h'));
    ui
}

#[test]
fn the_question_before_hints_shows_every_sentence_with_the_address() {
    let example = "Past choices of the user: conversations from the sender of the first received \
                   message belong to this criterion.";
    assert!(sentences(HOME)[0].contains(example));
    let hint = rail_core::splits::habit(HintForm::Soft, true);
    assert!(hint.starts_with(example), "Rail sends such a hint: {hint}");

    let shown = words(&drawn(&consent_page(), 150, 40, Icons::Ascii));
    let mut from = 0;
    for sentence in sentences(HOME) {
        let at = shown[from..].find(&sentence);
        from += at.unwrap_or_else(|| panic!("{sentence}\n{shown}")) + sentence.len();
    }

    // In a small window each line comes on the screen before the yes is possible.
    let mut ui = consent_page();
    let mut read = Vec::new();
    loop {
        let text = drawn(&ui, 40, 12, Icons::Ascii);
        let ready = text.contains("y Allow hints");
        for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
            if !read.iter().any(|seen| seen == line) {
                read.push(line.to_owned());
            }
        }
        if ready {
            break;
        }
        press(&mut ui, KeyCode::Down);
        assert!(read.len() < 90, "the text has an end\n{read:#?}");
    }
    let read = read.join(" ");
    for part in [
        "example \"Past choices",
        "The hint holds no address",
        "find lessons that are",
    ] {
        assert!(read.contains(part), "{part}\n{read}");
    }
}

#[test]
fn split_hint_consent_fits_each_size_in_both_glyph_sets() {
    for (set, icons) in SETS {
        for (width, height) in [(90, 24), (60, 18), (40, 12)] {
            insta::assert_snapshot!(
                format!("split_hint_consent_{set}_{width}x{height}"),
                drawn(&consent_page(), width, height, icons)
            );
        }
    }
}

#[test]
fn a_larger_window_shows_the_text_from_its_start_again() {
    let mut ui = consent_page();
    for _ in 0..80 {
        press(&mut ui, KeyCode::Down);
    }
    let small = drawn(&ui, 40, 12, Icons::Ascii);
    assert!(small.contains("already sent."), "no empty space\n{small}");
    let large = drawn(&ui, 150, 40, Icons::Ascii);
    assert!(large.contains("Rail can add a short hint"), "{large}");
    press(&mut ui, KeyCode::Up);
    let small = drawn(&ui, 40, 12, Icons::Ascii);
    assert!(
        small.contains("Rail can add a short hint"),
        "the drawing holds the line inside the text\n{small}"
    );
}

/// The keys take two lines in a narrow window. The yes still needs the end of the text on the
/// screen, also where only the keys after the end take two lines.
#[test]
fn a_narrow_window_shows_every_key_and_the_end_of_the_text() {
    let (two_lines, one_line) = ("y Allow hints Esc Back", "y Allow hints   Esc Back");
    for (width, keys) in [
        (13, two_lines),
        (20, two_lines),
        (23, two_lines),
        (24, one_line),
    ] {
        let mut ui = consent_page();
        let mut text = drawn(&ui, width, 12, Icons::Ascii);
        while !text.contains("y Allow hints") {
            assert!(text.contains("Down Read on"), "{width}\n{text}");
            assert!(text.contains("Esc Back"), "{width}\n{text}");
            press(&mut ui, KeyCode::Down);
            let next = drawn(&ui, width, 12, Icons::Ascii);
            assert_ne!(text, next, "{width}: the text goes on");
            text = next;
        }
        assert!(
            words(&text).ends_with(&format!("already sent. {keys}")),
            "{width}\n{text}"
        );
    }
    let mut stop = learned_page();
    press(&mut stop, KeyCode::Char('h'));
    let text = drawn(&stop, 20, 12, Icons::Ascii);
    assert!(
        text.contains("y Stop hints") && text.contains("Esc Back"),
        "{text}"
    );
}

/// A yes counts only after the last sentence was on the screen, however low the window is.
#[test]
fn a_low_window_makes_no_yes_possible_before_the_last_sentence() {
    let says_yes = |ui: &mut SplitUi| ui.key(key(KeyCode::Char('y'))).effect.is_some();
    for (width, height) in [(0, 24), (90, 0), (0, 0)] {
        let mut ui = consent_page();
        for _ in 0..80 {
            drawn(&ui, width, height, Icons::Ascii);
            press(&mut ui, KeyCode::Down);
        }
        drawn(&ui, width, height, Icons::Ascii);
        assert!(!says_yes(&mut ui), "nothing is drawn at {width}x{height}");
    }
    for height in [1, 2, 3, 5] {
        let mut ui = consent_page();
        let mut lines = 0;
        while !drawn(&ui, 90, height, Icons::Ascii).contains("already sent.") {
            assert!(!says_yes(&mut ui), "{height} rows, line {lines}");
            press(&mut ui, KeyCode::Down);
            lines += 1;
            assert!(lines < 80, "the text has an end");
        }
        assert!(says_yes(&mut ui), "{height} rows");
    }
}

#[test]
fn the_question_before_a_stop_says_what_goes() {
    let mut ui = learned_page();
    press(&mut ui, KeyCode::Char('h'));
    let text = at_90x24(&ui);
    assert!(
        words(&text).contains(
            "Stop hints for work@example.test? Rail asks your plain question again, and the test \
             results of this account go. Your choices still teach."
        ),
        "{text}"
    );
    insta::assert_snapshot!("split_hint_stop_90x24", text);
}

#[test]
fn a_write_shows_that_it_runs_and_keeps_esc() {
    let mut ui = learned_page();
    press(&mut ui, KeyCode::Char('h'));
    ui.key(key(KeyCode::Char('y'))).effect.expect("the stop");
    let step = at_90x24(&ui);
    assert!(step.contains("Saving...   Esc Back"), "{step}");
    assert!(!step.contains("y Stop hints"), "{step}");
    press(&mut ui, KeyCode::Esc);
    let table = at_90x24(&ui);
    assert!(table.contains("Saving..."), "{table}");
    assert!(table.contains("Esc Close"), "{table}");
    assert!(!table.contains("h Stop hints"), "{table}");
}

fn style_of(ui: &SplitUi, needle: &str) -> Style {
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
    terminal
        .draw(|frame| ui.view(frame, frame.area(), &Theme::default(), Icons::Ascii))
        .unwrap();
    let buffer = terminal.backend().buffer();
    for y in 0..buffer.area.height {
        let line: Vec<_> = (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol().to_owned())
            .collect();
        if let Some(at) = line.concat().find(needle) {
            let before = line.concat()[..at].chars().count();
            return buffer[(before as u16, y)].style();
        }
    }
    panic!("{needle} is not on the screen")
}

#[test]
fn each_part_has_its_role() {
    let theme = Theme::default();
    let same = |shown: Style, role: Style, part: &str| {
        assert_eq!(shown.fg, role.fg.or(shown.fg), "{part}");
        assert_eq!(shown.bg, role.bg.or(shown.bg), "{part}");
        assert!(shown.add_modifier.contains(role.add_modifier), "{part}");
    };
    let mut ui = learned_page();
    let bold = Style::default().add_modifier(ratatui::style::Modifier::BOLD);
    same(style_of(&ui, "> Billing"), theme.selected, "the cursor");
    same(style_of(&ui, WORK), theme.text, "an account");
    same(
        style_of(&ui, "CHOICES"),
        theme.muted.patch(bold),
        "a heading",
    );
    same(style_of(&ui, "In use since"), theme.muted, "a detail");
    same(
        style_of(&ui, "2 conversations"),
        theme.accent,
        "waiting mail",
    );
    same(style_of(&ui, "h Stop hints"), theme.accent, "a key");
    same(style_of(&ui, "Esc Close"), theme.muted, "the way out");

    press(&mut ui, KeyCode::Char('h'));
    let stop = ui.key(key(KeyCode::Char('y'))).effect.unwrap();
    ui.finish(stop.ticket, Err(SplitErrorCode::StorageFailed));
    same(style_of(&ui, "Rail could not"), theme.error, "a failure");
}

#[test]
fn no_size_panics() {
    let mut stop = learned_page();
    press(&mut stop, KeyCode::Char('h'));
    let mut last = many_splits();
    for _ in 0..12 {
        press(&mut last, KeyCode::Down);
    }
    let loading = {
        let mut ui = SplitUi::new(listing(), FieldKeys::Readline);
        ui.open_learning();
        ui
    };
    for ui in [learned_page(), consent_page(), stop, last, loading] {
        for (_, icons) in SETS {
            for width in [0, 1, 2, 3, 7, 20, 35, 40, 61, 90] {
                for height in [0, 1, 2, 3, 5, 12, 19, 24] {
                    drawn(&ui, width, height, icons);
                    screen_of(&ui, width, height, icons);
                }
            }
        }
    }
}
