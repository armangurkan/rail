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
