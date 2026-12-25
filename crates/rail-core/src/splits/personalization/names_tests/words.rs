//! The comparisons that do not read names. For them each part of a name is a word.

use super::super::decide_for_criterion;
use super::*;

/// Whether a choice about the first mail decides the second one. Both hold the notice and a
/// sentence of their own.
fn decides(asked: &str, taught: &str, new: &str) -> bool {
    let [taught, new] = [taught, new].map(|sentence| {
        let body = format!("{} {sentence}", NOTICE.1);
        extract(&about(1, "sales@c.example", (NOTICE.0, &body))).unwrap()
    });
    decide_for_criterion(&new, &[(RuleDecision::Include, taught)], asked, OWNER).is_some()
}

#[test]
fn a_comparison_without_names_looks_for_each_part_of_a_name() {
    for site in ["café.example", "пример.рф"] {
        let asked = format!("Kiln mail from {site}");
        let named = format!("Read {site} first.");
        assert!(decides(&asked, &named, &named), "{site}");
        assert!(!decides(&asked, &named, "Read it first."), "{site}");
        assert!(!decides(&asked, "Read it first.", &named), "{site}");
    }
}

#[test]
fn a_comparison_without_names_is_silent_for_a_blank_or_a_very_long_question() {
    let asked = |text: &str| decides(text, "Read it first.", "Read it first.");
    assert!(asked("Kiln mail"));
    assert!(!asked(" \n"));
    let longest = "kiln ".repeat(400);
    assert!(asked(&longest));
    assert!(!asked(&format!("{longest}k")));
}
