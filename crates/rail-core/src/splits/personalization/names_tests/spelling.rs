//! Spellings of a name in a question, and the places where a mail holds the name.

use super::*;

fn seen(asked: &str, sender: &str) -> i64 {
    question(asked).seen_in(&from(1, sender))
}

/// A mail of another sender with the words of the notice and one more sentence.
fn telling(id: i64, sentence: &str) -> CanonicalInput {
    let body = format!("{} {sentence}", NOTICE.1);
    mail(id, "sales@c.example", NOTICE.0, &body)
}

#[test]
fn a_mark_before_a_name_does_not_hide_it() {
    for (asked, sender) in [
        ("Kiln mail from +4412@b.example", "+4412@b.example"),
        ("Kiln mail from 4412@b.example", "+4412@b.example"),
        ("Kiln mail from -studio@b.example", "-studio@b.example"),
        ("Kiln mail from *studio@b.example*", "studio@b.example"),
    ] {
        assert_eq!(seen(asked, sender), 1, "{asked}");
        assert_eq!(seen(asked, "sales@c.example"), 0, "{asked}");
    }
    let asked = question("Kiln mail about the record _dmarc.b.example");
    for written in [
        "_dmarc.b.example",
        "__dmarc.b.example__",
        "-dmarc.b.example",
    ] {
        let held = telling(1, &format!("The record {written} is old."));
        assert!(asked.has_every_name(asked.seen_in(&held)), "{written}");
    }
    for longer in ["my_dmarc.b.example", "my-dmarc.b.example"] {
        let other = telling(1, &format!("The record {longer} is old."));
        assert_eq!(asked.seen_in(&other), 0, "{longer}");
    }
}

#[test]
fn a_word_tied_to_a_name_does_not_hide_it() {
    for asked in [
        "Kiln mail that is b.example-related",
        "Kiln mail that is b.example_related",
        "Kiln mail from studio@b.example-only",
        "Kiln mail that is https://b.example-related",
        "Kiln mail of the “b.example”-Team",
        "Kiln mail of the „b.example“-Team",
        "Kiln mail of the «b.example»-Team",
    ] {
        assert_eq!(seen(asked, "studio@b.example"), 1, "{asked}");
        assert_eq!(seen(asked, "sales@c.example"), 0, "{asked}");
    }
    for (asked, other) in [
        ("Kiln mail from my-shop.example", "studio@shop.example"),
        ("Kiln mail from b.example-shop.test", "studio@b.example"),
        ("Kiln mail about b.example/new-kiln", "studio@b.example"),
    ] {
        assert_eq!(seen(asked, other), 0, "{asked}");
    }
    let asked = question("Kiln mail about node.js-lib");
    let held = telling(1, "The controller runs node.js-lib today.");
    assert!(asked.has_every_name(asked.seen_in(&held)), "the whole word");
}

#[test]
fn a_link_names_its_site() {
    for asked in [
        "Kiln mail from https://b.example",
        "Kiln mail from https://b.example's shop",
        "Kiln mail from https://b.example’s shop",
        "Kiln mail from “https://www.b.example/”",
        "Kiln mail from <http://b.example>",
        "Kiln mail from www.b.example",
    ] {
        assert_eq!(seen(asked, "studio@b.example"), 1, "{asked}");
        assert_eq!(seen(asked, "sales@c.example"), 0, "{asked}");
    }
    let asked = question("Kiln mail from https://b.example,https://c.example");
    assert_eq!(asked.seen_in(&from(1, "studio@b.example")), 1);
    assert_eq!(asked.seen_in(&from(1, "sales@c.example")), 2);
    let asked = question("Kiln mail about https://b.example:8080/kilns?list=new&page=2");
    let held = telling(
        1,
        "Read https://b.example:8080/kilns?list=new&page=2 first.",
    );
    assert!(asked.has_every_name(asked.seen_in(&held)));
    let other = telling(
        1,
        "Read https://b.example:8080/kilns?list=new&page=3 first.",
    );
    assert_eq!(asked.seen_in(&other), 0, "one name with its marks");
}

#[test]
fn letters_outside_a_to_z_make_a_name_too() {
    for name in ["café.example", "b.café", "почта.рф", "7.café"] {
        let asked = format!("Kiln mail about {name}");
        let held = |id| telling(id, &format!("The shop {name} sent it."));
        let other = telling(3, "The shop shop.example sent it.");
        assert!(follows(&asked, &held(1), &held(2)), "{name}");
        assert!(!follows(&asked, &held(1), &other), "{name}");
    }
    let asked = "Kiln mail from café.example";
    let taught = from(1, "studio@café.example");
    assert!(follows(asked, &taught, &from(2, "shop@café.example")));
    assert!(!follows(asked, &taught, &from(2, "sales@c.example")));
    let asked = question("Kiln mail from studio@bücher.example-only");
    assert_eq!(asked.seen_in(&from(1, "studio@bücher.example")), 1);
    assert_eq!(asked.seen_in(&from(1, "sales@bücher.example")), 0);
    for asked in ["Kiln mail, т.е. glazed bowls", "Kiln mail, ö.ä. glazed"] {
        assert!(!question(asked).has_names(), "{asked}");
    }
}
