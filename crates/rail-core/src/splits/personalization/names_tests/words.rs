//! Sites in letters of another alphabet, and questions that hold no usable words.

use super::*;

/// Whether a choice about the first mail decides the second one. Both hold the notice and a
/// sentence of their own. A split whose question cannot be compared takes no part.
fn decides(asked: &str, taught: &str, new: &str) -> bool {
    let [taught, new] = [taught, new].map(|sentence| {
        let body = format!("{} {sentence}", NOTICE.1);
        about(1, "sales@c.example", (NOTICE.0, &body))
    });
    Question::of(asked).is_ok() && follows(asked, &taught, &new)
}

#[test]
fn a_site_in_another_alphabet_must_stand_in_both_mails() {
    for site in ["café.example", "пример.рф"] {
        let asked = format!("Kiln mail from {site}");
        let named = format!("Read {site} first.");
        assert!(decides(&asked, &named, &named), "{site}");
        assert!(!decides(&asked, &named, "Read it first."), "{site}");
        assert!(!decides(&asked, "Read it first.", &named), "{site}");
    }
}

#[test]
fn a_blank_or_a_very_long_question_decides_nothing() {
    let asked = |text: &str| decides(text, "Read it first.", "Read it first.");
    assert!(asked("Kiln mail"));
    assert!(!asked(" \n"));
    let longest = "kiln ".repeat(400);
    assert!(asked(&longest));
    assert!(!asked(&format!("{longest}k")));
}
