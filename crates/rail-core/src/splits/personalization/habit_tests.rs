//! An exception to a habit, and a change of habit.

use super::habit::{Choice, set_aside};
use super::names::Question;
use super::tests::mail;
use super::{Lesson, decide_named, extract};
use crate::splits::{CanonicalInput, RuleDecision};

const OWNER: &str = "reader@example.test";
const SENDER: &str = "studio@b.example";
const ASKED: &str = "Kiln mail from studio@b.example";
const NOTICE: (&str, &str) = (
    "Kiln report",
    "The blue kiln reached cone six overnight. Collect glazed bowls from the drying shelf.",
);

const IN: RuleDecision = RuleDecision::Include;
const OUT: RuleDecision = RuleDecision::Exclude;

/// A choice about a mail that says the same as the other mails of this file.
fn choice(decision: RuleDecision) -> Choice {
    choice_about(decision, &mail(1, SENDER, NOTICE.0, NOTICE.1))
}

fn choice_about(decision: RuleDecision, mail: &CanonicalInput) -> Choice {
    Choice {
        decision,
        features: extract(mail).unwrap(),
        names: Question::of(ASKED).unwrap().seen_in(mail),
        explicit: false,
    }
}

/// The answer of **Teach similar mail**.
fn taught(decision: RuleDecision) -> Choice {
    Choice {
        explicit: true,
        ..choice(decision)
    }
}

fn many(decision: RuleDecision, count: usize) -> Vec<Choice> {
    (0..count).map(|_| choice(decision)).collect()
}

/// Newest first, as the store reads them.
fn aside(groups: Vec<Vec<Choice>>) -> Vec<bool> {
    let choices: Vec<_> = groups.into_iter().flatten().collect();
    let aside = set_aside(&choices, &Question::of(ASKED).unwrap(), OWNER);
    assert_eq!(aside.len(), choices.len());
    aside
}

/// What the choices that still teach say about one more mail like theirs.
fn next_mail(groups: Vec<Vec<Choice>>) -> Option<RuleDecision> {
    let choices: Vec<_> = groups.into_iter().flatten().collect();
    let question = Question::of(ASKED).unwrap();
    let aside = set_aside(&choices, &question, OWNER);
    let lessons: Vec<_> = choices
        .into_iter()
        .zip(aside)
        .filter(|(_, aside)| !aside)
        .map(|(choice, _)| Lesson {
            decision: choice.decision,
            features: choice.features,
            names: Some(choice.names),
        })
        .collect();
    let new = mail(99, SENDER, NOTICE.0, NOTICE.1);
    let query = extract(&new).unwrap();
    decide_named((&query, question.seen_in(&new)), &lessons, &question, OWNER)
        .map(|(decision, _)| decision)
}

#[test]
fn one_exception_leaves_a_habit_alone() {
    let choices = || vec![many(OUT, 1), many(IN, 5)];
    assert_eq!(aside(choices()), [true, false, false, false, false, false]);
    assert_eq!(next_mail(choices()), Some(IN));
}

#[test]
fn two_exceptions_leave_a_habit_alone() {
    let choices = || vec![many(OUT, 2), many(IN, 5)];
    assert_eq!(
        aside(choices()),
        [true, true, false, false, false, false, false]
    );
    assert_eq!(next_mail(choices()), Some(IN));
}

#[test]
fn three_exceptions_leave_the_decision_to_jev() {
    let choices = || vec![many(OUT, 3), many(IN, 5)];
    assert_eq!(aside(choices()), [false; 8]);
    assert_eq!(next_mail(choices()), None);
}

#[test]
fn four_exceptions_turn_the_habit() {
    let choices = || vec![many(OUT, 4), many(IN, 5)];
    let expected = [false, false, false, false, true, true, true, true, true];
    assert_eq!(aside(choices()), expected);
    assert_eq!(next_mail(choices()), Some(OUT));
}

#[test]
fn fewer_than_four_votes_never_set_a_choice_aside() {
    let choices = || vec![many(OUT, 1), many(IN, 3)];
    assert_eq!(aside(choices()), [false; 4]);
    assert_eq!(next_mail(choices()), None);
    assert_eq!(
        aside(vec![many(OUT, 1), many(IN, 4)]),
        [true, false, false, false, false]
    );
}

#[test]
fn one_explicit_lesson_turns_the_habit_at_once() {
    let choices = || vec![vec![taught(OUT)], many(IN, 5)];
    assert_eq!(aside(choices()), [false, true, true, true, true, true]);
    assert_eq!(next_mail(choices()), Some(OUT));
}

#[test]
fn an_explicit_lesson_is_never_set_aside() {
    assert_eq!(aside(vec![many(IN, 6), vec![taught(OUT)]]), [false; 7]);
    assert_eq!(
        aside(vec![vec![taught(OUT)], vec![taught(IN), taught(IN)]]),
        [false; 3]
    );
}

#[test]
fn only_similar_mail_votes() {
    let other_text = mail(
        2,
        SENDER,
        "Kiln fees",
        "Studio membership renews in March. Pay the annual invoice before Friday.",
    );
    let other_sender = mail(3, "shop@b.example", NOTICE.0, NOTICE.1);
    let denied = mail(
        4,
        SENDER,
        NOTICE.0,
        "The blue kiln has not reached cone six overnight. Collect glazed bowls from the drying shelf.",
    );
    for other in [other_text, other_sender, denied] {
        let votes = (0..6).map(|_| choice_about(IN, &other)).collect();
        assert_eq!(aside(vec![many(OUT, 1), votes]), [false; 7]);
    }
}

#[test]
fn the_newest_votes_count() {
    let choices = || vec![many(OUT, 5), many(IN, 20)];
    let expected: Vec<_> = (0..25).map(|index| index >= 5).collect();
    assert_eq!(aside(choices()), expected);
    assert_eq!(next_mail(choices()), Some(OUT));
}

#[test]
fn one_or_two_newer_choices_are_exceptions_to_an_explicit_lesson() {
    for count in [1, 2] {
        let choices = || vec![many(IN, count), vec![taught(OUT)]];
        let expected: Vec<_> = (0..=count).map(|index| index < count).collect();
        assert_eq!(aside(choices()), expected, "{count}");
        assert_eq!(next_mail(choices()), Some(OUT), "{count}");
    }
}

#[test]
fn more_newer_choices_against_an_explicit_lesson_leave_the_decision_to_jev() {
    for count in 3..=6 {
        let choices = || vec![many(IN, count), vec![taught(OUT)]];
        assert_eq!(
            aside(choices()),
            vec![false; count + 1],
            "{count}: the explicit lesson has only the votes that are left of five"
        );
        assert_eq!(next_mail(choices()), None, "{count}");
    }
}

#[test]
fn a_question_that_compares_nothing_sets_nothing_aside() {
    let choices: Vec<_> = [many(OUT, 1), many(IN, 5)].into_iter().flatten().collect();
    let blank = Question::of("").unwrap();
    assert_eq!(set_aside(&choices, &blank, OWNER), [false; 6]);
    assert_eq!(
        set_aside(&choices, &Question::of(ASKED).unwrap(), ""),
        [false; 6]
    );
    assert!(set_aside(&[], &blank, OWNER).is_empty());
}
