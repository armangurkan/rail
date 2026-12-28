//! The columns of the table on the Learning page, and the size of its box.

use super::*;

#[test]
fn columns_go_at_their_named_widths() {
    let ui = learned_page();
    let headings = |width: u16| {
        let text = drawn(&ui, width, 24, Icons::Ascii);
        let line = text.lines().find(|line| line.contains("SPLIT"));
        let line = line.unwrap_or_else(|| panic!("the headings at {width}:\n{text}"));
        assert!(
            text.contains("> Billing"),
            "the name stays at {width}\n{text}"
        );
        assert!(
            text.contains("in use"),
            "the state stays at {width}\n{text}"
        );
        line.trim_matches([' ', '│'])
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let all = ["SPLIT", "CHOICES", "HINT", "WRONG", "WITH", "WITHOUT"];
    // The box takes six cells of the window for its border and its margins.
    assert_eq!(headings(68), all);
    assert_eq!(headings(67), all[..3]);
    // A small window has no box.
    assert_eq!(headings(36), all[..3]);
    assert_eq!(headings(35), ["SPLIT", "HINT"]);
}

#[test]
fn a_larger_number_or_word_moves_no_column() {
    let columns = |choices, hint| {
        let split = SplitLearningRow {
            choices,
            ..row(1, hint)
        };
        let text = at_90x24(&page(answer(vec![account(WORK, true, vec![split])])));
        let line = |needle: &str| {
            let line = text.lines().find(|line| line.contains(needle));
            line.unwrap_or_else(|| panic!("{needle}:\n{text}"))
                .to_owned()
        };
        (line("SPLIT"), line("> Billing"))
    };
    let test = |wrong, pairs| SplitHintState::NotBetter {
        test: HintTest {
            pairs,
            wrong_with: wrong,
            wrong_without: wrong,
        },
    };
    let (headings, small) = columns(9, test(1, 9));
    let (same, large) = columns(123_456, test(100, 120));
    assert_eq!(headings, same);
    let end_of = |line: &str, needle: &str| line.find(needle).unwrap() + needle.len();
    assert_eq!(end_of(&headings, "CHOICES"), end_of(&small, " 9 ") - 1);
    assert_eq!(end_of(&headings, "CHOICES"), end_of(&large, "123,456"));
    assert_eq!(end_of(&headings, "WRONG WITH"), end_of(&small, "1/9"));
    assert_eq!(end_of(&headings, "WRONG WITH"), end_of(&large, "100/120"));
    assert_eq!(
        small.find("not better"),
        headings.find("HINT"),
        "the word starts below its heading"
    );
    assert_eq!(small.find("not better"), large.find("not better"));
}

#[test]
fn a_control_character_in_an_address_is_drawn_as_its_name() {
    let rows = vec![row(1, SplitHintState::Planned)];
    let accounts = vec![account("work\u{202e}@example.test", true, rows)];
    let text = at_90x24(&page(answer(accounts)));
    assert!(!text.contains('\u{202e}'), "{text}");
    let line = "work\\u{202e}@example.test   Hints for Jev: on";
    assert!(text.contains(line), "{text}");
}

#[test]
fn up_goes_back_in_the_text_of_the_question() {
    let mut ui = consent_page();
    let small = |ui: &SplitUi| drawn(ui, 40, 12, Icons::Ascii);
    let mut shown = vec![small(&ui)];
    for _ in 0..3 {
        press(&mut ui, KeyCode::Down);
        shown.push(small(&ui));
    }
    assert_ne!(shown[0], shown[3], "the text is longer than the window");
    while let Some(text) = shown.pop() {
        assert_eq!(small(&ui), text);
        press(&mut ui, KeyCode::Up);
    }
}

#[test]
fn the_details_stay_on_the_screen_with_their_row() {
    for (width, height) in [(90, 24), (150, 40), (60, 18)] {
        let mut ui = many_splits();
        for n in 1..=12 {
            let text = drawn(&ui, width, height, Icons::Ascii);
            assert!(
                text.contains(&format!("> Split {n:02}")),
                "{width}x{height}, row {n}\n{text}"
            );
            let last = if n == 3 || n == 12 {
                "34 examples, 8 ms."
            } else {
                "to its suggestions."
            };
            assert!(
                words(&text).contains(last),
                "{width}x{height}, row {n}: the end of its details\n{text}"
            );
            assert!(text.contains("Esc Close"), "{width}x{height}\n{text}");
            press(&mut ui, KeyCode::Down);
        }
    }
    let mut ui = many_splits();
    for n in 1..=12 {
        let text = drawn(&ui, 40, 12, Icons::Ascii);
        assert!(text.contains(&format!("> Split {n:02}")), "row {n}\n{text}");
        let first = if n == 3 || n == 12 {
            "In use since:"
        } else {
            "A test needs"
        };
        assert!(text.contains(first), "row {n}: its first detail\n{text}");
        press(&mut ui, KeyCode::Down);
    }
}

const TESTED: &str = "Test: 1 of 20 answers wrong with the hint, 18 of 20 without it.";
const TRAINED: &str = "Last training of the local model: Sep 18, CPU, 34 examples, 8 ms.";

/// A page that is as full as it gets: its split has choices, a training and this hint, and mail
/// waits. The training can have a reason why it used no GPU.
fn full_page(hint: SplitHintState, reason: Option<&str>) -> SplitUi {
    let mut trained = training(22, 34);
    trained.status.fallback_reason = reason.map(ToOwned::to_owned);
    let split = SplitLearningRow {
        choices: 1_323,
        examples: 104,
        training: Some(trained),
        ..row(1, hint)
    };
    page_with_waiting_mail(answer(vec![account(WORK, true, vec![split])]))
}

fn uses(form: HintForm) -> SplitHintState {
    SplitHintState::InUse {
        form,
        since: NOW - 22 * DAY,
        test: tested(),
        live: some_answers(),
    }
}

/// The page promises both facts for each split. The words that explain them can go.
#[test]
fn a_low_window_keeps_the_errors_of_the_test_and_the_last_training() {
    let (since, test) = (NOW - 22 * DAY, tested());
    for hint in [
        uses(HintForm::Soft),
        uses(HintForm::Firm),
        SplitHintState::NotBetter { test: tested() },
        SplitHintState::TakenBack { since, test },
        SplitHintState::ModelChanged { test: tested() },
    ] {
        for reason in [None, Some("no_hardware"), Some("device_error")] {
            let ui = full_page(hint.clone(), reason);
            for (width, height) in [(60, 18), (40, 12)] {
                let page = drawn(&ui, width, height, Icons::Ascii);
                for fact in [TESTED, TRAINED] {
                    assert!(
                        words(&page).contains(fact),
                        "{width}x{height}, {reason:?}: {fact}\n{page}"
                    );
                }
            }
        }
    }
    for form in [HintForm::Soft, HintForm::Firm] {
        let page = drawn(&full_page(uses(form), None), 60, 18, Icons::Ascii);
        let hint = format!("Hint: \"{}\"", rail_core::splits::habit(form, true));
        assert!(words(&page).contains(&hint), "{hint}\n{page}");
    }
}

/// Without a training there is no fact to keep. The words about the hint come first then.
#[test]
fn a_low_window_says_why_a_split_has_no_hint() {
    let few = answer(vec![account(WORK, true, vec![row(1, SplitHintState::Few)])]);
    let page = drawn(&page_with_waiting_mail(few), 40, 12, Icons::Ascii);
    assert!(
        words(&page).contains("Rail looks again after your next choice."),
        "{page}"
    );
}

/// Why the CPU trained the model is a fact too: it gets its line before the words that explain.
#[test]
fn a_low_window_gives_the_reason_for_the_cpu_before_the_examples() {
    let ui = full_page(uses(HintForm::Soft), Some("no_hardware"));
    let lowest = |text: &str| {
        (6..=24).find(|height| words(&drawn(&ui, 60, *height, Icons::Ascii)).contains(text))
    };
    let reason = lowest("Rail found no usable hardware GPU.");
    let examples = lowest("Examples: 104 of these choices");
    assert!(
        reason.is_some() && reason < examples,
        "{reason:?} {examples:?}"
    );
}

/// A sentence that ends in the middle can say something else.
#[test]
fn each_text_below_a_split_is_whole_or_absent() {
    for form in [HintForm::Soft, HintForm::Firm] {
        let hint = rail_core::splits::habit(form, true);
        let texts = [
            format!("In use since: Sep 18. {TESTED}"),
            "New mail: you corrected 1 of 14 answers with the hint and 2 of 5 without it.".into(),
            format!(
                "Hint: \"{hint}\" For senders whose mail you keep out of the split, the hint says \
                 \"do not belong\"."
            ),
            "Examples: 104 of these choices compare new mail.".into(),
            TRAINED.into(),
            "Rail found no usable hardware GPU.".into(),
        ];
        let ui = full_page(uses(form), Some("no_hardware"));
        let all = words(&at_90x24(&ui));
        assert!(texts.iter().all(|text| all.contains(text)), "{all}");
        for width in [36, 40, 60, 80, 90] {
            for height in 6..=24 {
                let page = drawn(&ui, width, height, Icons::Ascii);
                let words = words(&page);
                assert!(words.contains("> Billing"), "{width}x{height}\n{page}");
                for text in &texts {
                    assert_eq!(
                        words.contains(&text[..8]),
                        words.contains(text),
                        "{width}x{height}: {text}\n{page}"
                    );
                }
            }
        }
    }
}

#[test]
fn the_box_keeps_its_height_when_another_row_is_selected() {
    let mut off = learned();
    off.teaches_similar = false;
    for mut ui in [learned_page(), page(off)] {
        let first = box_lines(&at_90x24(&ui));
        for _ in 0..2 {
            press(&mut ui, KeyCode::Down);
            assert_eq!(box_lines(&at_90x24(&ui)), first, "{}", at_90x24(&ui));
        }
    }
}

/// The lines of the screen on which the box starts and ends.
fn box_lines(page: &str) -> (usize, usize) {
    let line = |corner: char| {
        page.lines()
            .position(|line| line.contains(corner))
            .unwrap_or_else(|| panic!("{corner}:\n{page}"))
    };
    (line('┌'), line('└'))
}
