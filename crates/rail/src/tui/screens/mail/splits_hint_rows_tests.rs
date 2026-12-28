//! What Teach me says about a hint to Jev and about a disagreement between Jev and a lesson from
//! similar mail, and the way to the next mail that waits for an answer.

use super::super::render::assert_label_style;
use super::*;
use crate::tui::theme::choice::{Accent, ColorDepth, ThemeChoice};
use crate::tui::theme::scheme::scheme;

const COMPARED: &str =
    "Rail asked Jev without your hint, to compare. One new conversation in five is asked so.";
const CHECKED: &str = "Rail also asked Jev about this mail, to find a wrong lesson.";
const JEV_DECIDES: &str = "Your choices for similar mail decide nothing here, so Jev does.";
const PLAIN_COUNTS: &str = "Rail uses the answer without the hint now.";
const BOTH: &str = "With the hint Jev says: in this split. Without it: unsure.";
const FOR_IT: &str = "Your choices for similar mail say: in this split. Jev says: not in this \
                      split. Your answer decides.";
const AGAINST_IT: &str = "Your choices for similar mail say: not in this split. Jev says: in this \
                          split. Your answer decides.";

/// What Rail knows after a question of this kind, while the hint is in use. Jev is only sure with
/// the hint.
fn seen(arm: HintArm) -> HintSeen {
    HintSeen {
        included: true,
        form: HintForm::Soft,
        arm,
        with: (arm != HintArm::Plain).then_some(JevSays::In),
        without: JevSays::Unsure,
        in_use: arm == HintArm::Hint,
        doubts_lesson: None,
    }
}

/// Jev is certain against the lesson from similar mail, which says this about the mail.
fn doubt(lesson: bool) -> HintSeen {
    let against = if lesson { JevSays::Out } else { JevSays::In };
    HintSeen {
        with: Some(against),
        without: against,
        in_use: true,
        doubts_lesson: Some(lesson),
        ..seen(HintArm::Check)
    }
}

/// What stands beside a doubt. For mail that a lesson would file, the plain answer of Jev counts.
/// Mail that a lesson keeps out stays out.
fn questioned(lesson: bool) -> SplitResolution {
    let source = if lesson {
        ResolutionSource::Model
    } else {
        ResolutionSource::Personal
    };
    resolution(ResolutionKind::Excluded, source)
}

/// Teach me with three splits. The last one, "Updates", has this decision.
fn window(decided: SplitResolution, hints: &[(u8, HintSeen)], source: Option<u8>) -> SplitUi {
    let mut list = listing();
    list.definitions.push(definition(3, "Updates"));
    let mut rules = teaching_rules();
    rules.resolutions.insert(id(3), decided);
    let mut ui = SplitUi::new(list, FieldKeys::Readline);
    ui.open_teach(thread(1), rules, source.map(id));
    ui.set_teach_epoch(test_teach_epoch());
    ui.set_teaching(Default::default(), true);
    let hints = hints.iter().map(|(split, seen)| (id(*split), *seen));
    ui.set_hints(hints.collect(), source.is_none());
    ui.set_teach_subject(Some("April receipt".into()));
    ui
}

fn by_jev(kind: ResolutionKind) -> SplitResolution {
    resolution(kind, ResolutionSource::Model)
}

/// Teach me for mail about which Jev and a lesson for "Updates" disagree.
fn doubted(source: Option<u8>) -> SplitUi {
    window(questioned(true), &[(3, doubt(true))], source)
}

fn drawn(ui: &SplitUi, width: u16, height: u16) -> String {
    snapshot(width, height, |frame| {
        ui.view(frame, frame.area(), &Theme::default(), Icons::Ascii);
    })
}

/// The text of the window without its border and its line ends.
fn words(ui: &SplitUi) -> String {
    let page = drawn(ui, 150, 40);
    let inside = page.lines().map(|line| line.trim().trim_matches('│'));
    let words: Vec<_> = inside.flat_map(str::split_whitespace).collect();
    words.join(" ")
}

/// The rows that name a split, in the order of the window.
fn order(ui: &SplitUi) -> Vec<String> {
    let page = drawn(ui, 90, 24);
    let inside = page.lines().map(|line| line.trim().trim_matches('│'));
    let names = ["Billing", "Needs reply", "Updates"];
    let rows = inside.map(|line| line.trim_end().strip_prefix(' ').unwrap_or(line));
    rows.filter(|row| names.iter().any(|name| row.ends_with(name)))
        .map(str::to_owned)
        .collect()
}

fn selected(ui: &SplitUi) -> String {
    let rows = order(ui);
    let row = rows.iter().find(|row| row.starts_with('>'));
    row.expect("a selected split").clone()
}

/// What stands below the name of "Updates", which is selected.
fn details(decided: SplitResolution, hint: HintSeen) -> String {
    let page = words(&window(decided, &[(3, hint)], Some(3)));
    let (_, below) = page.split_once("Updates ").expect("the split");
    let ends = ["Included Billing", "i Include"].map(|next| below.find(next));
    let end = ends
        .into_iter()
        .flatten()
        .min()
        .expect("the next split or the keys");
    below[..end].trim_end().to_owned()
}

fn hint_words(form: HintForm, included: bool) -> String {
    format!("Hint to Jev: \"{}\"", habit(form, included))
}

#[test]
fn a_split_with_a_doubt_stands_first_and_is_selected() {
    assert_eq!(
        order(&doubted(None)),
        [
            "> Excluded  Updates",
            "  Included  Billing",
            "  Pending   Needs reply"
        ]
    );
    // The person opened the window for another split, so that one stays selected.
    assert_eq!(
        order(&doubted(Some(2))),
        [
            "  Excluded  Updates",
            "  Included  Billing",
            "> Pending   Needs reply"
        ]
    );
    // A hint alone is no reason for another order.
    let hinted = window(
        by_jev(ResolutionKind::Included),
        &[(3, seen(HintArm::Hint))],
        None,
    );
    assert_eq!(
        order(&hinted),
        [
            "> Included  Billing",
            "  Pending   Needs reply",
            "  Included  Updates"
        ]
    );
}

/// The window opens at the first split that Rail decided.
#[test]
fn a_hint_without_a_doubt_does_not_move_the_selection() {
    let mut rules = teaching_rules();
    rules.resolutions.remove(&id(1));
    let mut ui = SplitUi::new(listing(), FieldKeys::Readline);
    ui.open_teach(thread(1), rules, None);
    ui.set_teach_epoch(test_teach_epoch());
    assert_eq!(selected(&ui), "> Pending   Needs reply");
    ui.set_hints([(id(2), seen(HintArm::Hint))].into(), true);
    assert_eq!(selected(&ui), "> Pending   Needs reply");
}

#[test]
fn a_split_that_is_off_has_no_row() {
    let mut list = listing();
    list.definitions.push(SplitDefinition {
        enabled: false,
        ..definition(3, "Updates")
    });
    let mut ui = SplitUi::new(list, FieldKeys::Readline);
    ui.open_teach(thread(1), teaching_rules(), None);
    ui.set_teach_epoch(test_teach_epoch());
    ui.set_hints([(id(3), doubt(true))].into(), true);
    assert_eq!(
        order(&ui),
        ["> Included  Billing", "  Pending   Needs reply"]
    );
}

/// The window opened while each split was off, so it has no selection.
#[test]
fn without_a_selection_up_starts_at_the_end_and_down_at_the_start() {
    for (code, row) in [
        (KeyCode::Up, "> Pending   Needs reply"),
        (KeyCode::Down, "> Included  Billing"),
    ] {
        let mut off = listing();
        for split in &mut off.definitions {
            split.enabled = false;
        }
        let mut ui = SplitUi::new(off, FieldKeys::Readline);
        ui.open_teach(thread(1), teaching_rules(), None);
        ui.set_teach_epoch(test_teach_epoch());
        ui.refresh(listing());
        ui.key(key(code));
        assert_eq!(selected(&ui), row, "{code:?}");
    }
}

#[test]
fn up_and_down_follow_the_shown_order() {
    let mut ui = doubted(None);
    let mut steps = Vec::new();
    for code in [
        KeyCode::Down,
        KeyCode::Tab,
        KeyCode::Down,
        KeyCode::Up,
        KeyCode::BackTab,
    ] {
        ui.key(key(code));
        steps.push(selected(&ui));
    }
    assert_eq!(
        steps,
        [
            "> Included  Billing",
            "> Pending   Needs reply",
            "> Excluded  Updates",
            "> Pending   Needs reply",
            "> Included  Billing",
        ]
    );
}

/// The answer to a read after the person put the mail into "Updates", with this about the split
/// "Needs reply".
fn answered(second: Option<(SplitResolution, HintSeen)>) -> SplitReply {
    let mut rules = teaching_rules();
    let own = resolution(ResolutionKind::Included, ResolutionSource::Conversation);
    rules.resolutions.insert(id(3), own);
    let told = HintSeen {
        doubts_lesson: None,
        ..doubt(true)
    };
    let mut hints = BTreeMap::from([(id(3), told)]);
    if let Some((decided, hint)) = second {
        rules.resolutions.insert(id(2), decided);
        hints.insert(id(2), hint);
    }
    let SplitReply::TeachRead(answer) = test_teach_reply(thread(1), rules) else {
        unreachable!()
    };
    SplitReply::TeachRead(Box::new(SplitTeachReadResponse { hints, ..*answer }))
}

#[test]
fn the_rows_keep_their_places_after_an_answer() {
    let mut ui = doubted(None);
    assert!(words(&ui).contains(FOR_IT), "{}", words(&ui));
    let read = ui.learned().expect("a new read");
    ui.finish(read.ticket, Ok(answered(None)));
    assert_eq!(
        order(&ui),
        [
            "> Included  Updates",
            "  Included  Billing",
            "  Pending   Needs reply"
        ]
    );
    assert!(!words(&ui).contains("Your answer decides."));

    // A doubt that starts while the window is open is told, and no row jumps for it.
    let read = ui.learned().expect("a new read");
    let second = Some((questioned(false), doubt(false)));
    ui.finish(read.ticket, Ok(answered(second)));
    assert!(words(&ui).contains(AGAINST_IT), "{}", words(&ui));
    assert_eq!(
        order(&ui),
        [
            "> Included  Updates",
            "  Included  Billing",
            "  Excluded  Needs reply"
        ]
    );
}

#[test]
fn a_doubt_takes_the_place_of_the_reason() {
    for (lesson, sentence, reason) in [
        (true, FOR_IT, "Jev did not match your criterion."),
        (
            false,
            AGAINST_IT,
            "A local example for this account and split excludes it.",
        ),
    ] {
        for source in [None, Some(2)] {
            let hints = [(3, doubt(lesson))];
            let page = words(&window(questioned(lesson), &hints, source));
            assert!(page.contains(&format!("Updates {sentence}")), "{page}");
            assert!(!page.contains(reason), "{page}");
        }
        let page = words(&window(questioned(lesson), &[], None));
        assert!(page.contains(&format!("Updates {reason}")), "{page}");
    }
}

/// The words tell the person that they must answer, and they stand out too.
#[test]
fn a_doubt_stands_out() {
    let light = ThemeChoice {
        scheme: Some(scheme("Builtin Light").unwrap()),
        accent: Accent::SchemeDefault,
    };
    let theme = Theme::from_choice(light, ColorDepth::TrueColor);
    assert_ne!(theme.text.fg, theme.muted.fg);
    for (label, style) in [
        ("Your choices for similar mail say:", theme.text),
        (CHECKED, theme.muted),
        ("Hint to Jev:", theme.muted),
        ("With the hint Jev says:", theme.muted),
    ] {
        assert_label_style(
            &doubted(None),
            &theme,
            Icons::Ascii,
            (150, 40),
            label,
            style,
        );
    }
}

/// While the choices must be read again, the doubt can be gone.
#[test]
fn an_unconfirmed_choice_shows_no_doubt_and_no_hint() {
    let mut ui = doubted(None);
    assert!(words(&ui).contains(FOR_IT), "{}", words(&ui));
    assert!(words(&ui).contains("Hint to Jev:"), "{}", words(&ui));
    ui.observe_revisions(SplitViewRevision(99), RulesRevision(99));
    let page = words(&ui);
    assert!(
        page.contains("Updates Current membership has not been confirmed."),
        "{page}"
    );
    assert!(!page.contains("Your answer decides."), "{page}");
    assert!(!page.contains("Hint to Jev:"), "{page}");
}

#[test]
fn a_hint_that_counts_is_told_with_both_answers() {
    assert_eq!(
        details(by_jev(ResolutionKind::Included), seen(HintArm::Hint)),
        format!(
            "Jev matched your criterion. Criterion: Invoices and receipts {JEV_DECIDES} {} {BOTH}",
            hint_words(HintForm::Soft, true)
        )
    );
}

#[test]
fn a_hint_that_does_not_count_says_which_answer_does() {
    let hint = HintSeen {
        in_use: false,
        ..seen(HintArm::Hint)
    };
    let uncertain = by_jev(ResolutionKind::Uncertain);
    assert_eq!(
        details(uncertain, hint),
        format!(
            "Jev is uncertain about this split. Criterion: Invoices and receipts {JEV_DECIDES} \
             {} {BOTH} {PLAIN_COUNTS}",
            hint_words(HintForm::Soft, true)
        )
    );
}

#[test]
fn a_plain_question_says_that_rail_compares() {
    let plain = HintSeen {
        without: JevSays::Out,
        ..seen(HintArm::Plain)
    };
    assert_eq!(
        details(by_jev(ResolutionKind::Excluded), plain),
        format!(
            "Jev did not match your criterion. Criterion: Invoices and receipts {JEV_DECIDES} \
             {COMPARED}"
        )
    );
}

#[test]
fn a_check_says_what_rail_looks_for() {
    let lesson = resolution(ResolutionKind::Included, ResolutionSource::Personal);
    assert_eq!(
        details(lesson, seen(HintArm::Check)),
        format!(
            "A local example for this account and split includes it. Criterion: Invoices and \
             receipts {CHECKED} {} {BOTH}",
            hint_words(HintForm::Soft, true)
        )
    );
}

/// The lesson that filed the mail can be gone. Then Jev decides, with the plain answer.
#[test]
fn a_check_without_its_lesson_says_which_answer_counts() {
    for in_use in [false, true] {
        let check = HintSeen {
            in_use,
            ..seen(HintArm::Check)
        };
        assert_eq!(
            details(by_jev(ResolutionKind::Uncertain), check),
            format!(
                "Jev is uncertain about this split. Criterion: Invoices and receipts \
                 {JEV_DECIDES} {CHECKED} {} {BOTH} {PLAIN_COUNTS}",
                hint_words(HintForm::Soft, true)
            ),
            "the hint is in use: {in_use}"
        );
    }
}

/// The question of the split stands above the words of the hint: it counts for the answer. The
/// hint is about the sender, so it can say the opposite of the lesson from similar mail.
#[test]
fn a_doubt_names_the_question_before_the_hint() {
    for included in [true, false] {
        let hint = HintSeen {
            included,
            ..doubt(true)
        };
        assert_eq!(
            details(questioned(true), hint),
            format!(
                "{FOR_IT} Criterion: Invoices and receipts {CHECKED} {} With the hint Jev says: \
                 not in this split. Without it: not in this split.",
                hint_words(HintForm::Soft, included)
            )
        );
    }
}

/// Jev answered the plain question of this check, and its answer to the hint was not usable.
#[test]
fn a_missing_answer_is_not_named() {
    let check = HintSeen {
        with: None,
        ..seen(HintArm::Check)
    };
    let hint = hint_words(HintForm::Soft, true);
    let said = format!("{CHECKED} {hint} Without the hint Jev says: unsure.");
    for (decided, told) in [
        (
            resolution(ResolutionKind::Included, ResolutionSource::Personal),
            said.clone(),
        ),
        // The lesson is gone, and only one answer can count.
        (
            by_jev(ResolutionKind::Uncertain),
            format!("{JEV_DECIDES} {said}"),
        ),
    ] {
        let page = details(decided, check);
        let (_, below) = page.split_once("receipts ").expect("the criterion");
        assert_eq!(below, told);
    }
}

#[test]
fn no_answer_of_jev_counts_when_somebody_else_decides() {
    for source in [
        ResolutionSource::Conversation,
        ResolutionSource::Sender,
        ResolutionSource::Domain,
        ResolutionSource::Filter,
        ResolutionSource::Personal,
    ] {
        let hint = HintSeen {
            in_use: false,
            ..seen(HintArm::Hint)
        };
        let page = details(resolution(ResolutionKind::Included, source), hint);
        assert!(page.ends_with(BOTH), "{source:?}: {page}");
        assert!(!page.contains(JEV_DECIDES), "{source:?}: {page}");
    }
}

#[test]
fn the_words_are_those_that_jev_got() {
    for form in HintForm::ALL {
        for included in [true, false] {
            let hint = HintSeen {
                form,
                included,
                ..seen(HintArm::Hint)
            };
            let page = details(by_jev(ResolutionKind::Included), hint);
            let told = hint_words(form, included);
            assert!(page.contains(&told), "{told}\n{page}");
        }
    }
}

#[test]
fn only_the_selected_split_tells_about_its_hint() {
    let hints = [(1, seen(HintArm::Hint)), (3, seen(HintArm::Plain))];
    let mut ui = window(by_jev(ResolutionKind::Uncertain), &hints, Some(1));
    // The second split had no question with a hint.
    for (hinted, compared) in [(true, false), (false, false), (false, true)] {
        let page = words(&ui);
        assert_eq!(page.contains("Hint to Jev:"), hinted, "{page}");
        assert_eq!(page.contains(COMPARED), compared, "{page}");
        assert_eq!(page.contains(JEV_DECIDES), hinted || compared, "{page}");
        ui.key(key(KeyCode::Down));
    }
}

/// Mail that waits, with the conversation of the window among them or not.
fn waiting(total: u32, first: &[i64]) -> WaitingMail {
    let first = first.iter().map(|number| WaitingConversation {
        thread: thread(*number),
        subject: format!("Waiting {number}"),
        split_id: id(1),
    });
    WaitingMail {
        total,
        first: first.collect(),
    }
}

/// Teach me for conversation 1 while this mail waits. The conversation has a doubt itself, or its
/// person answered it.
fn beside(mail: WaitingMail, has_doubt: bool) -> SplitUi {
    let mut ui = if has_doubt {
        doubted(None)
    } else {
        let answered = HintSeen {
            doubts_lesson: None,
            ..doubt(true)
        };
        let own = resolution(ResolutionKind::Included, ResolutionSource::Conversation);
        window(own, &[(3, answered)], None)
    };
    let mut list = listing();
    list.definitions.push(definition(3, "Updates"));
    list.waiting = mail;
    ui.refresh(list);
    ui
}

#[test]
fn n_names_how_many_others_wait() {
    for (mail, has_doubt, line) in [
        (
            waiting(3, &[1, 5]),
            true,
            "n Next: 2 more wait for your answer",
        ),
        // The list is older than the answer of the person.
        (
            waiting(2, &[5, 1]),
            false,
            "n Next: 1 more waits for your answer",
        ),
        (
            waiting(2, &[5, 6]),
            false,
            "n Next: 2 more wait for your answer",
        ),
        // The window shows a doubt that the list does not name, because two others are newer.
        (
            waiting(4, &[5, 6]),
            true,
            "n Next: 3 more wait for your answer",
        ),
        (
            waiting(4, &[5, 6]),
            false,
            "n Next: 4 more wait for your answer",
        ),
        // The list is older than the doubt in the window.
        (
            waiting(1, &[5]),
            true,
            "n Next: 1 more waits for your answer",
        ),
        (
            waiting(1_235, &[1, 5]),
            true,
            "n Next: 1,234 more wait for your answer",
        ),
    ] {
        let page = words(&beside(mail, has_doubt));
        assert!(page.contains(line), "{line}\n{page}");
    }
    for (mail, has_doubt) in [(waiting(0, &[]), false), (waiting(1, &[1]), true)] {
        let page = words(&beside(mail, has_doubt));
        assert!(!page.contains("n Next"), "{page}");
    }
}

#[test]
fn n_asks_for_the_first_other_conversation() {
    for (total, first, next) in [
        (3, &[1, 5][..], Some(5)),
        (2, &[5, 1], Some(5)),
        (3, &[5, 6], Some(5)),
        (1, &[1], None),
        (0, &[], None),
    ] {
        let mail = waiting(total, first);
        let expected = next.map(|number| waiting(1, &[number]).first.remove(0));
        let outcome = beside(mail, true).key(key(KeyCode::Char('n')));
        assert_eq!(outcome.teach, expected, "{first:?}");
        assert!(!outcome.close && outcome.effect.is_none());
    }
    for modifier in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
        let mut ui = beside(waiting(2, &[1, 5]), true);
        let held = KeyEvent::new(KeyCode::Char('n'), modifier);
        assert!(ui.key(held).teach.is_none(), "{modifier:?}");
    }
}

#[test]
fn n_waits_for_a_save_and_not_for_a_read() {
    let mut ui = beside(waiting(2, &[1, 5]), true);
    ui.learned().expect("a read that is on its way");
    assert!(words(&ui).contains("n Next"), "{}", words(&ui));
    assert!(ui.key(key(KeyCode::Char('n'))).teach.is_some());

    let saved = ui.key(key(KeyCode::Char('i')));
    assert!(saved.effect.is_some(), "the choice is on its way");
    assert!(!words(&ui).contains("n Next"), "{}", words(&ui));
    assert!(ui.key(key(KeyCode::Char('n'))).teach.is_none());
}

#[test]
fn no_next_mail_is_offered_during_a_question_or_a_save() {
    let mut ui = beside(waiting(2, &[1, 5]), true);
    assert!(ui.next_waiting().is_some());
    let sent = ui.key(key(KeyCode::Char('i'))).effect.expect("a choice");
    assert!(matches!(sent.command, SplitCommand::TeachApply(_)));
    assert!(ui.next_waiting().is_none(), "the choice is on its way");

    let mut ui = beside(waiting(2, &[1, 5]), true);
    let offer = SplitTeachProposal {
        action: SplitTeachAction::Include,
        source: SplitTeachProposalSource::Learned,
        token: ConfigRevision::from_bytes(b"the input and the split"),
        model_version: 7,
    };
    let epoch = test_teach_epoch();
    ui.set_teach_authority(epoch, BTreeMap::new(), [(id(3), offer)].into());
    ui.key(key(KeyCode::Char('t')));
    let question = words(&ui);
    assert!(question.contains("Enter Accept Include"), "{question}");
    assert!(ui.next_waiting().is_none(), "a question is open");
    let sent = ui.key(key(KeyCode::Enter)).effect.expect("an answer");
    assert!(matches!(sent.command, SplitCommand::TeachFeedback(_)));
    assert!(ui.next_waiting().is_none(), "the answer is on its way");
}

#[test]
fn split_teach_doubt_snapshots() {
    let hints = [(3, doubt(true)), (1, seen(HintArm::Hint))];
    let mut ui = window(questioned(true), &hints, None);
    let mut list = listing();
    list.definitions.push(definition(3, "Updates"));
    list.waiting = waiting(3, &[1, 5]);
    ui.refresh(list);
    for (width, height) in [(40, 12), (90, 24), (150, 40)] {
        let page = drawn(&ui, width, height);
        for label in [
            "Your choices for similar mail say:",
            "i Include   e Exclude",
            "n Next: 2 more wait for your answer",
            "Esc Close",
        ] {
            assert!(page.contains(label), "{label}\n{page}");
        }
        insta::assert_snapshot!(format!("split_teach_doubt_{width}x{height}"), page);
    }
}

#[test]
fn every_kind_of_a_hint_is_drawn_in_a_tiny_area() {
    for (decided, hint, told) in [
        (
            by_jev(ResolutionKind::Included),
            seen(HintArm::Hint),
            "Hint to Jev:",
        ),
        (
            by_jev(ResolutionKind::Uncertain),
            seen(HintArm::Plain),
            COMPARED,
        ),
        (questioned(true), doubt(true), FOR_IT),
    ] {
        let mut ui = window(decided, &[(3, hint)], Some(3));
        let mut list = listing();
        list.definitions.push(definition(3, "Updates"));
        list.waiting = waiting(9, &[5, 6]);
        ui.refresh(list);
        assert!(words(&ui).contains(told), "{}", words(&ui));
        for (width, height) in [(0, 0), (0, 5), (1, 1), (1, 40), (3, 3), (90, 3), (2, 24)] {
            drawn(&ui, width, height);
        }
    }
}
