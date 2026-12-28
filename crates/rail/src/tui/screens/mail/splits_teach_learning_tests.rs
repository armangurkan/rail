//! What Teach me says about a choice, and the keys that depend on it.

use super::super::render::assert_label_style;
use super::*;
use crate::tui::screens::mail::splits::UiOutcome;
use crate::tui::theme::choice::{Accent, ColorDepth, ThemeChoice};
use crate::tui::theme::scheme::scheme;

const SENTENCES: [(SplitTeachingState, u32, &str); 20] = {
    use SplitTeachingState::*;
    [
        (
            Teaches,
            12,
            "12 similar conversations in the Inbox follow this choice.",
        ),
        (
            Trains,
            2,
            "2 similar conversations in the Inbox follow this choice.",
        ),
        (
            Teaches,
            1,
            "1 similar conversation in the Inbox follows this choice.",
        ),
        (
            Trains,
            1,
            "1 similar conversation in the Inbox follows this choice.",
        ),
        (
            Teaches,
            0,
            "No other conversation in the Inbox follows this choice yet. New similar mail does.",
        ),
        (
            Trains,
            0,
            "No other conversation in the Inbox follows this choice yet. Your answer trains the small local model.",
        ),
        (
            Disagrees,
            0,
            "Your choices for similar mail disagree, so Jev decides.",
        ),
        (
            SetAside,
            0,
            "Only this conversation: you usually file similar mail the other way. Press t to teach it.",
        ),
        (
            SavedExample,
            0,
            "Only this conversation: its saved example still teaches the opposite. Press t to turn it.",
        ),
        (
            Older,
            0,
            "Only this conversation: Rail learns from other choices of this split now. Press t to teach it.",
        ),
        (
            Filter,
            0,
            "Only this conversation: this split files other mail by its filter.",
        ),
        (
            Forgotten,
            0,
            "You told Rail to forget this example. Press i to teach it again.",
        ),
        (
            Off,
            0,
            "Only this conversation: learning from choices is off (:teach-similar).",
        ),
        (
            NoText,
            0,
            "Only this conversation: its text is not loaded yet.",
        ),
        (
            TooLong,
            0,
            "Only this conversation: it is too long to compare.",
        ),
        (
            OwnMessage,
            0,
            "Only this conversation: its last message is yours.",
        ),
        (
            TooShort,
            0,
            "Only this conversation: it has too few words to compare.",
        ),
        (
            Number,
            0,
            "Only this conversation: a number in the question is not in this mail.",
        ),
        (
            Amount,
            0,
            "Only this conversation: Rail cannot compare amounts, so Jev decides similar mail.",
        ),
        (
            LongQuestion,
            0,
            "Only this conversation: the question is too long to compare, so Jev decides similar mail.",
        ),
    ]
};

/// Teach me for a conversation that the person filed in "Needs reply".
fn filed(kind: ResolutionKind, state: SplitTeachingState, followers: u32) -> SplitUi {
    let mut rules = teaching_rules();
    rules
        .resolutions
        .insert(id(2), resolution(kind, ResolutionSource::Conversation));
    let mut list = listing();
    list.definitions[1].question = "Is a reply requested?".into();
    let mut ui = SplitUi::new(list, FieldKeys::Readline);
    ui.open_teach(thread(1), rules, Some(id(2)));
    ui.set_teach_epoch(test_teach_epoch());
    ui.set_teaching([(id(2), SplitTeaching { state, followers })].into(), true);
    ui.set_teach_subject(Some("April receipt".into()));
    ui
}

fn learned_from(state: SplitTeachingState, followers: u32) -> SplitUi {
    filed(ResolutionKind::Included, state, followers)
}

fn drawn(ui: &SplitUi, width: u16, height: u16, icons: Icons) -> String {
    snapshot(width, height, |frame| {
        ui.view(frame, frame.area(), &Theme::default(), icons);
    })
}

/// The text of the page without its border and its line ends.
fn words(page: &str) -> String {
    let inside = page.lines().map(|line| line.trim().trim_matches('│'));
    let words: Vec<_> = inside.flat_map(str::split_whitespace).collect();
    words.join(" ")
}

fn sent(outcome: UiOutcome) -> SplitCommand {
    outcome.effect.expect("a request to the daemon").command
}

#[test]
fn split_teach_says_in_one_sentence_what_each_choice_does() {
    for (state, followers, sentence) in SENTENCES {
        for (width, height) in [(90, 24), (150, 40)] {
            let page = drawn(
                &learned_from(state, followers),
                width,
                height,
                Icons::Unicode,
            );
            assert!(words(&page).contains(sentence), "{state:?}\n{page}");
        }
    }
    let page = drawn(
        &learned_from(SplitTeachingState::Pending, 0),
        90,
        24,
        Icons::Ascii,
    );
    assert!(
        page.contains("Rail is still learning from this choice."),
        "{page}"
    );
}

#[test]
fn split_teach_names_the_key_that_teaches_a_forgotten_choice_again() {
    for (kind, key) in [
        (ResolutionKind::Included, "Press i to teach it again."),
        (ResolutionKind::Excluded, "Press e to teach it again."),
    ] {
        let page = drawn(
            &filed(kind, SplitTeachingState::Forgotten, 0),
            150,
            40,
            Icons::Ascii,
        );
        assert!(words(&page).contains(key), "{key}\n{page}");
    }
}

#[test]
fn split_teach_follow_snapshots() {
    let ui = learned_from(SplitTeachingState::Teaches, 12);
    for (icons, name) in [(Icons::Ascii, "ascii"), (Icons::Unicode, "unicode")] {
        for (width, height) in [(40, 12), (90, 24), (150, 40)] {
            let page = drawn(&ui, width, height, icons);
            for label in [
                "i Include",
                "e Exclude",
                "t Teach similar mail",
                "Esc Close",
            ] {
                assert!(page.contains(label), "{label}\n{page}");
            }
            insta::assert_snapshot!(format!("split_teach_follow_{name}_{width}x{height}"), page);
        }
    }
}

#[test]
fn split_teach_draws_a_choice_in_a_tiny_area() {
    for (state, followers, _) in SENTENCES {
        for (width, height) in [(0, 0), (0, 5), (1, 1), (1, 40), (3, 3), (90, 3), (2, 24)] {
            for icons in [Icons::Ascii, Icons::Unicode] {
                drawn(&learned_from(state, followers), width, height, icons);
            }
        }
    }
}

#[test]
fn split_teach_without_the_switch_keeps_the_old_words() {
    let mut ui = learned_from(SplitTeachingState::Teaches, 12);
    let page = drawn(&ui, 90, 24, Icons::Ascii);
    assert!(page.contains("Conversation: April receipt"), "{page}");
    assert!(!page.contains("Only this conversation"), "{page}");
    assert!(!page.contains("once"), "{page}");

    ui.set_teach_subject(None);
    let page = drawn(&ui, 90, 24, Icons::Ascii);
    assert!(page.contains("Conversation: #1"), "{page}");

    ui.set_teaching(Default::default(), false);
    let page = drawn(&ui, 90, 24, Icons::Ascii);
    assert!(page.contains("Only this conversation: #1"), "{page}");
    ui.set_teach_subject(Some("April receipt".into()));
    let page = drawn(&ui, 90, 24, Icons::Ascii);
    for label in [
        "Only this conversation: April receipt",
        "i Include once",
        "e Exclude once",
    ] {
        assert!(page.contains(label), "{label}\n{page}");
    }
}

/// A page that is not confirmed says nothing about similar mail: the choice can be gone.
#[test]
fn split_teach_says_nothing_about_a_choice_that_it_must_read_again() {
    let mut ui = learned_from(SplitTeachingState::Teaches, 12);
    ui.key(key(KeyCode::Char('e')));
    let page = drawn(&ui, 90, 24, Icons::Ascii);
    assert!(page.contains("follow this choice."), "{page}");

    let mut ui = learned_from(SplitTeachingState::Teaches, 12);
    ui.observe_revisions(SplitViewRevision(99), RulesRevision(99));
    let page = drawn(&ui, 90, 24, Icons::Ascii);
    assert!(!page.contains("follow this choice."), "{page}");
}

#[test]
fn split_teach_reads_again_after_a_report_and_keeps_its_keys() {
    let mut ui = learned_from(SplitTeachingState::Pending, 0);
    let read = ui.learned().expect("a new read");
    assert!(matches!(read.command, SplitCommand::TeachRead(_)));
    let page = drawn(&ui, 90, 24, Icons::Ascii);
    assert!(page.contains("i Include   e Exclude"), "{page}");

    // An earlier read is on its way: its answer can be older than the next report.
    let later = ui.learned().expect("a newer read");
    assert_ne!(read.ticket, later.ticket);
    let mut rules = teaching_rules();
    rules.resolutions.insert(
        id(2),
        resolution(ResolutionKind::Included, ResolutionSource::Conversation),
    );
    ui.finish(read.ticket, Ok(follow_reply(rules.clone(), 3)));
    assert!(!drawn(&ui, 90, 24, Icons::Ascii).contains("3 similar"));
    ui.finish(later.ticket, Ok(follow_reply(rules, 4)));
    let page = drawn(&ui, 90, 24, Icons::Ascii);
    assert!(page.contains("4 similar conversations"), "{page}");

    // The key works between a report and its answer.
    ui.learned().expect("a third read");
    let SplitCommand::TeachApply(choice) = sent(ui.key(key(KeyCode::Char('e')))) else {
        panic!("the key was lost")
    };
    assert_eq!(choice.decision, RuleDecision::Exclude);
    assert!(ui.learned().is_none(), "the choice stays in front");
}

#[test]
fn split_teach_opens_the_rules_while_it_reads_again() {
    let mut ui = learned_from(SplitTeachingState::Teaches, 3);
    let read = ui.learned().expect("a new read");
    ui.key(key(KeyCode::Char('r')));
    let page = drawn(&ui, 90, 24, Icons::Ascii);
    assert!(page.contains("Why is this here?"), "{page}");
    let late = ui.finish(read.ticket, Ok(follow_reply(teaching_rules(), 9)));
    assert!(!late.refresh && late.effect.is_none());
    assert_eq!(drawn(&ui, 90, 24, Icons::Ascii), page);

    // Old choices must not open as if they were the current rules.
    let mut ui = learned_from(SplitTeachingState::Teaches, 3);
    ui.observe_revisions(SplitViewRevision(2), RulesRevision(2));
    ui.refresh_teach().expect("a new read");
    ui.key(key(KeyCode::Char('r')));
    let page = drawn(&ui, 90, 24, Icons::Ascii);
    assert!(!page.contains("Why is this here?"), "{page}");
}

/// The new sentence says what the restored choice does. The old one spoke of saved examples only.
#[test]
fn split_teach_undo_is_silent_about_examples_while_choices_teach() {
    let mut ui = learned_from(SplitTeachingState::Teaches, 3);
    ui.teach_undo_committed(RulesRevision(1), Some(id(2)));
    let read = ui.refresh_teach().expect("a new read");
    let mut rules = teaching_rules();
    rules.resolutions.insert(
        id(2),
        resolution(ResolutionKind::Included, ResolutionSource::Conversation),
    );
    ui.finish(read.ticket, Ok(follow_reply(rules, 3)));
    let page = drawn(&ui, 90, 24, Icons::Ascii);
    for label in ["Split choices restored.", "3 similar conversations"] {
        assert!(page.contains(label), "{label}\n{page}");
    }
    assert!(!page.contains("No example saved"), "{page}");
}

fn follow_reply(rules: SplitRulesListResponse, followers: u32) -> SplitReply {
    let state = SplitTeachingState::Teaches;
    let SplitReply::TeachRead(answer) = test_teach_reply(thread(1), rules) else {
        unreachable!()
    };
    SplitReply::TeachRead(Box::new(SplitTeachReadResponse {
        teaching: [(id(2), SplitTeaching { state, followers })].into(),
        teaches_similar: true,
        ..*answer
    }))
}

/// On the rules page the answer would change the list under the person.
#[test]
fn split_teach_ignores_a_report_that_it_cannot_use() {
    let mut rules_page = learned_from(SplitTeachingState::Teaches, 3);
    rules_page.key(key(KeyCode::Char('r')));
    assert!(rules_page.learned().is_none(), "the rules are open");

    let mut replaced = learned_from(SplitTeachingState::Teaches, 3);
    let read = replaced.learned().expect("a new read");
    let mut other = teaching_rules();
    other.revision = ConfigRevision::from_bytes(b"other settings");
    replaced.finish(read.ticket, Ok(follow_reply(other, 3)));
    assert!(
        replaced.learned().is_none(),
        "the page must be opened again"
    );

    let mut off = learned_from(SplitTeachingState::Teaches, 3);
    let mut list = listing();
    list.feature_state = SplitFeatureState::Disabled;
    off.refresh(list);
    assert!(off.learned().is_none(), "split inboxes are off");
}

#[test]
fn split_teach_follows_the_switch_while_it_is_open() {
    let mut ui = learned_from(SplitTeachingState::Teaches, 3);
    let read = ui.learned().expect("a new read");
    let mut rules = teaching_rules();
    rules.resolutions.insert(
        id(2),
        resolution(ResolutionKind::Included, ResolutionSource::Conversation),
    );
    let SplitReply::TeachRead(mut answer) = follow_reply(rules, 0) else {
        unreachable!()
    };
    answer.teaches_similar = false;
    ui.finish(read.ticket, Ok(SplitReply::TeachRead(answer)));
    let page = drawn(&ui, 90, 24, Icons::Ascii);
    let heading = "Only this conversation: April receipt";
    assert!(page.contains(heading), "{page}");
    assert!(page.contains("i Include once   e Exclude once"), "{page}");
}

/// The words carry the difference too: each muted sentence says why nothing else follows.
#[test]
fn split_teach_a_choice_that_acts_stands_out() {
    use SplitTeachingState::{Disagrees, NoText, Teaches, Trains};
    let light = ThemeChoice {
        scheme: Some(scheme("Builtin Light").unwrap()),
        accent: Accent::SchemeDefault,
    };
    let theme = Theme::from_choice(light, ColorDepth::TrueColor);
    assert_ne!(theme.text.fg, theme.muted.fg);
    for (state, followers, text, style) in [
        (Teaches, 12, "12 similar conversations", theme.text),
        (Trains, 1, "1 similar conversation", theme.text),
        (Disagrees, 0, "Your choices for similar mail", theme.muted),
        (NoText, 0, "its text is not loaded yet.", theme.muted),
    ] {
        let ui = learned_from(state, followers);
        assert_label_style(&ui, &theme, Icons::Ascii, (90, 24), text, style);
    }
}

#[test]
fn split_teach_forgets_a_choice_that_rail_learned_from() {
    use SplitTeachingState::{Disagrees, Older, Teaches};
    for (kind, state, decision) in [
        (ResolutionKind::Included, Teaches, RuleDecision::Include),
        (ResolutionKind::Excluded, Disagrees, RuleDecision::Exclude),
    ] {
        let mut ui = filed(kind, state, 0);
        ui.key(key(KeyCode::Char('t')));
        let page = drawn(&ui, 90, 24, Icons::Ascii);
        for label in [
            "Rail learned from this choice.",
            "f Forget example (keep this choice)",
        ] {
            assert!(page.contains(label), "{label}\n{page}");
        }
        assert!(!page.contains("Saved example"), "{page}");
        let SplitCommand::TeachApply(request) = sent(ui.key(key(KeyCode::Char('f')))) else {
            panic!("no request to forget")
        };
        assert!(request.forget_example && !request.learn_similar);
        assert_eq!((request.split_id, request.decision), (id(2), decision));
    }
    let mut ui = learned_from(Older, 0);
    ui.key(key(KeyCode::Char('t')));
    let page = drawn(&ui, 90, 24, Icons::Ascii);
    assert!(!page.contains("f Forget"), "{page}");
    assert!(ui.key(key(KeyCode::Char('f'))).effect.is_none());
}

#[test]
fn split_teach_teaches_a_forgotten_choice_again() {
    let mut ui = learned_from(SplitTeachingState::Teaches, 1);
    assert!(ui.key(key(KeyCode::Char('i'))).effect.is_none());
    let page = drawn(&ui, 90, 24, Icons::Ascii);
    assert!(
        page.contains("This conversation already has that choice."),
        "{page}"
    );

    let mut ui = learned_from(SplitTeachingState::Forgotten, 0);
    let SplitCommand::TeachApply(request) = sent(ui.key(key(KeyCode::Char('i')))) else {
        panic!("the choice was not saved again")
    };
    assert_eq!(request.decision, RuleDecision::Include);
    assert!(!request.learn_similar && !request.forget_example);
}
