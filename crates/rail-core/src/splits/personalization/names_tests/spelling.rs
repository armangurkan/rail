//! Spellings of a name in a question, and the places where a mail holds the name.

use super::*;

fn seen(asked: &str, sender: &str) -> i64 {
    question(asked).seen_in(&from(1, sender))
}

/// Whether the question holds both senders, each as a name of its own.
fn names_both(asked: &str) -> bool {
    let asked = question(asked);
    let held = ["studio@b.example", "sales@c.example"].map(|sender| {
        let seen = asked.seen_in(&from(1, sender));
        assert!(!asked.has_every_name(seen), "one name for both");
        seen
    });
    held.iter().all(|seen| *seen != 0) && !asked.agree(held[0], held[1])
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
    ] {
        assert_eq!(seen(asked, "studio@b.example"), 1, "{asked}");
        assert_eq!(seen(asked, "sales@c.example"), 0, "{asked}");
    }
    for closing in "\"'’‘“”«»‹›".chars() {
        let asked = format!("Kiln mail of the b.example{closing}-Team");
        assert_eq!(seen(&asked, "studio@b.example"), 1, "{asked}");
    }
    for (asked, other) in [
        ("Kiln mail from my-shop.example", "studio@shop.example"),
        ("Kiln mail from mail.my-shop.example", "studio@mail.my"),
        ("Kiln mail from jo.kiln-b@shop", "jo.kiln@c.example"),
        ("Kiln mail from b.example-shop.test", "studio@b.example"),
        ("Kiln mail about b.example/new-kiln", "studio@b.example"),
    ] {
        assert_eq!(seen(asked, other), 0, "{asked}");
    }
    for word in ["node.js-lib", "kiln_report.pdf", "kiln-report.pdf"] {
        let asked = question(&format!("Kiln mail about {word}"));
        let held = telling(1, &format!("Read about {word} today."));
        assert!(asked.has_every_name(asked.seen_in(&held)), "{word}");
    }
    let asked = question("Kiln bowls of 7.5-10 inches");
    for other in ["7.5 inches", "7.5 inches and 10 handles"] {
        let other = telling(1, &format!("Its bowls have {other}."));
        assert!(!asked.has_every_number(asked.seen_in(&other)));
    }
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
    assert_eq!(seen("Kiln mail from www.example", "studio@www.example"), 1);
    let list = "Kiln mail from https://b.example,https://c.example";
    assert!(names_both(list));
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
        assert!(question(&asked).has_names(), "{name}");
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

/// A person can quote or name the sender of the question in a mail with the same words.
#[test]
fn a_mention_is_not_a_sender() {
    let asked = "Kiln mail from studio@b.example";
    let quoting = |id| {
        let body = format!("{}\n\nOn Monday studio@b.example wrote:\n> Hi", NOTICE.1);
        mail(id, "sales@c.example", NOTICE.0, &body)
    };
    let naming = |id, sender: &str| {
        let body = format!("{} Write to studio@b.example.", NOTICE.1);
        mail(id, sender, NOTICE.0, &body)
    };
    let taught = from(1, "studio@b.example");
    assert!(!follows(asked, &taught, &quoting(2)));
    assert!(!follows(asked, &quoting(1), &from(2, "studio@b.example")));
    assert!(!follows(asked, &taught, &naming(2, "sales@c.example")));
    assert!(follows(asked, &quoting(1), &naming(2, "sales@c.example")));
    assert!(
        follows(asked, &taught, &naming(2, "studio@b.example")),
        "the sender counts, whatever the text says"
    );
}

#[test]
fn a_number_counts_wherever_it_stands() {
    let asked = "Kiln mail about order 4412";
    let address = from(1, "4412@b.example");
    let text = telling(2, "The shelf is 4412.");
    assert!(follows(asked, &address, &text));
    assert!(follows(asked, &text, &address));
}

#[test]
fn the_last_of_the_names_keeps_its_place_too() {
    let names: Vec<_> = (0..21).map(|i| format!("s{i}@b.example")).collect();
    let asked = format!("Kiln mail from {}", names.join(" "));
    let taught = from(1, "s20@b.example");
    let mention = telling(2, "Write to s20@b.example.");
    assert!(follows(&asked, &taught, &from(2, "s20@b.example")));
    assert!(!follows(&asked, &taught, &mention));
    assert!(follows(&asked, &mention, &telling(3, "Ask s20@b.example.")));
    let first_and_last = Letter {
        from: "s0@b.example",
        to: "s20@b.example",
        ..LETTER
    };
    let people = conversation(4, &[first_and_last]);
    assert!(!follows(&asked, &telling(5, "Ask s0@b.example."), &people));
}

#[test]
fn only_the_newest_text_counts() {
    let asked = question("Kiln mail from studio@b.example");
    let newest = Letter {
        from: "sales@c.example",
        ..LETTER
    };
    let naming = Letter {
        text: (NOTICE.0, "Write to studio@b.example."),
        ..newest
    };
    assert_eq!(asked.seen_in(&conversation(1, &[naming, newest])), 0);
    assert_ne!(asked.seen_in(&conversation(1, &[newest, naming])), 0);
}

#[test]
fn a_row_of_dots_ties_no_words_to_a_name() {
    assert!(!question("Kiln mail..glazed bowls").has_names());
}

/// Chinese, Japanese and Korean text can stand beside a name without a space.
#[test]
fn text_of_another_script_does_not_hide_a_name() {
    for asked in [
        "studio@b.exampleからのメールですか",
        "b.exampleから の メール",
        "差出人はstudio@b.exampleですか",
        "来自「studio@b.example」的邮件",
        "b.example의 메일",
    ] {
        assert_eq!(seen(asked, "studio@b.example"), 1, "{asked}");
        assert_eq!(seen(asked, "sales@c.example"), 0, "{asked}");
    }
    assert!(names_both("studio@b.exampleとsales@c.exampleからのメール"));
    let asked = question("b.exampleについてのメール");
    let held = telling(1, "詳しくはb.exampleまで。");
    assert!(asked.has_every_name(asked.seen_in(&held)), "in a mail");
    let asked = question("studio@b.exampleからの注文4412のメール");
    assert!(!asked.has_every_number(asked.seen_in(&from(1, "studio@b.example"))));
    assert!(asked.has_every_number(asked.seen_in(&telling(1, "注文4412の件"))));
}

#[test]
fn a_mark_that_no_name_can_hold_ends_the_name() {
    let marks = "、，。；：！？（）「」『』【】・…•·¿¡†|\\^`\"*~,;‒–—―\u{200b}\u{ad}";
    for mark in marks.chars() {
        for (left, right) in [
            ("studio@b.example", "sales@c.example"),
            ("b.example", "c.example"),
        ] {
            let asked = format!("Kiln mail of {left}{mark}{right}");
            assert!(names_both(&asked), "{asked}");
        }
        let asked = format!("Kiln mail that is b.example{mark}related");
        assert_eq!(seen(&asked, "studio@b.example"), 1, "{asked}");
    }
    let asked = "Kiln mail from mailto:studio@b.example?subject=Kiln";
    assert_eq!(seen(asked, "studio@b.example"), 1);
    assert_eq!(seen(asked, "sales@c.example"), 0);
}

#[test]
fn an_address_keeps_the_marks_before_its_at_sign() {
    for (asked, sender, others) in [
        (
            "r&d@b.example",
            "r&d@b.example",
            ["d@b.example", "x&d@b.example"],
        ),
        (
            "o'brien@b.example",
            "o'brien@b.example",
            ["brien@b.example", "d'brien@b.example"],
        ),
        (
            "O’Brien@b.example",
            "o'brien@b.example",
            ["brien@b.example", "d'brien@b.example"],
        ),
        (
            "o‘brien@b.example",
            "o'brien@b.example",
            ["brien@b.example", "d'brien@b.example"],
        ),
        (
            "oʼbrien@b.example",
            "o'brien@b.example",
            ["brien@b.example", "d'brien@b.example"],
        ),
        (
            "'studio@b.example'",
            "studio@b.example",
            ["my'studio@b.example", "my&studio@b.example"],
        ),
    ] {
        for asked in [asked.to_owned(), format!("jo@b.example,{asked}")] {
            assert_ne!(seen(&asked, sender), 0, "{asked}");
            for other in others {
                assert_eq!(seen(&asked, other), 0, "{asked}: {other}");
            }
        }
    }
    for mark in "._-+&".chars() {
        let person = format!("jane{mark}doe@b.example");
        let asked = format!("Kiln mail from {person}");
        assert_eq!(seen(&asked, &person), 1, "{asked}");
        assert_eq!(seen(&asked, "doe@b.example"), 0, "{asked}");
    }
    for mark in ['&', '+'] {
        let asked = format!("Kiln mail from studio@b.example{mark}sales@c.example");
        assert!(names_both(&asked), "{asked}");
    }
}

#[test]
fn a_list_can_hold_domains_and_addresses() {
    for asked in [
        "Kiln mail from b.example,d.example,sales@c.example",
        "Kiln mail from d.example,b.example,sales@c.example",
        "Kiln mail from sales@c.example,b.example,d.example",
        "Kiln mail from sales@c.example,d.example,b.example",
        "Kiln mail of b.example=new:https://c.example",
    ] {
        assert!(names_both(asked), "{asked}");
    }
}

/// French and Italian tie an article to the next word with an apostrophe.
#[test]
fn an_article_before_an_address_does_not_hide_it() {
    for asked in ["Les mails d'anna@b.example", "La posta dell’anna@b.example"] {
        assert_eq!(seen(asked, "anna@b.example"), 1, "{asked}");
        assert_eq!(seen(asked, "hanna@b.example"), 0, "{asked}");
        assert_eq!(seen(asked, "sales@c.example"), 0, "{asked}");
    }
    let asked = "Les mails d'o'brien@b.example";
    assert_eq!(seen(asked, "o'brien@b.example"), 1, "only the article");
    assert_eq!(seen(asked, "brien@b.example"), 0);
    let asked = "Kiln mail from d'anna@b.example-related people";
    assert_eq!(seen(asked, "d'anna@b.example"), 1, "it can be the address");
    assert_eq!(seen(asked, "anna@b.example"), 1);
    for (asked, person) in [
        ("Kiln mail from sean.o'brien@b.example", "sean.o'brien"),
        ("Kiln mail from sean.d'anna@b.example", "sean.d'anna"),
    ] {
        assert_eq!(seen(asked, &format!("{person}@b.example")), 1, "{asked}");
        for other in ["brien", "o'brien", "anna", "d'anna"] {
            assert_eq!(seen(asked, &format!("{other}@b.example")), 0, "{asked}");
        }
    }
}

#[test]
fn a_top_level_name_in_ascii_form_is_not_cut() {
    for asked in [
        "Kiln mail from b.xn--p1ai",
        "Kiln mail from studio@b.xn--p1ai",
    ] {
        assert_eq!(seen(asked, "studio@b.xn--p1ai"), 1, "{asked}");
        assert_eq!(seen(asked, "studio@b.xn--90ais"), 0, "{asked}");
    }
}

/// Many scripts write an accent, a vowel or a tone behind its letter as a character of its own.
#[test]
fn a_sign_belongs_to_the_letter_before_it() {
    for (name, sender, other) in [
        ("cafe\u{301}.example", "café.example", "cafe.example"),
        ("и\u{306}од.рф", "йод.рф", "од.рф"),
        ("हिन्दी.भारत", "हिन्दी.भारत", "दी.भारत"),
    ] {
        let asked = format!("Kiln mail from {name}");
        assert_eq!(seen(&asked, &format!("studio@{sender}")), 1, "{asked}");
        assert_eq!(seen(&asked, &format!("studio@{other}")), 0, "{asked}");
        let asked = question(&asked);
        let held = telling(1, &format!("The shop {name} sent it."));
        let without = telling(1, &format!("The shop {other} sent it."));
        assert!(asked.has_every_name(asked.seen_in(&held)), "{name}");
        assert_eq!(asked.seen_in(&without), 0, "{name}");
    }
    let asked = question("Kiln mail about b.cafe");
    let other = telling(1, "The shop b.cafe\u{301} sent it.");
    assert_eq!(asked.seen_in(&other), 0, "the sign makes another word");
    let held = ["b.cafe\u{301}の件", "b.cafe\u{301} ist da"];
    let held = held.map(|text| telling(1, &format!("Die Post von {text}")));
    for asked in [
        "Kiln mail about b.cafe\u{301}-related bowls",
        "Kiln mail about b.cafe\u{301}",
        "b.cafe\u{301}の件",
    ] {
        let question = question(asked);
        for held in &held {
            assert!(question.has_every_name(question.seen_in(held)), "{asked}");
        }
    }
    let picture = "✉\u{fe0f}";
    assert!(names_both(&format!(
        "Kiln mail of b.example{picture}c.example"
    )));
    assert!(names_both(&format!(
        "Kiln mail of studio@b.example{picture}sales@c.example"
    )));
    let asked = question("Kiln mail about b.example");
    let held = telling(1, &format!("{picture}b.example"));
    assert!(
        asked.has_every_name(asked.seen_in(&held)),
        "a sign of a picture"
    );
}

/// Word processors and web pages have a hyphen and an apostrophe of their own.
#[test]
fn a_typographic_hyphen_is_a_hyphen() {
    for hyphen in ['\u{2010}', '\u{2011}'] {
        let asked = format!("Kiln mail from my{hyphen}shop.example");
        assert_eq!(seen(&asked, "studio@my-shop.example"), 1, "{asked}");
        assert_eq!(seen(&asked, "studio@shop.example"), 0, "{asked}");
        let asked = format!("Kiln mail that is b.example{hyphen}related");
        assert_eq!(seen(&asked, "studio@b.example"), 1, "{asked}");
        let asked = question("Kiln mail about my-shop.example");
        let held = telling(1, &format!("See my{hyphen}shop.example."));
        assert!(asked.has_every_name(asked.seen_in(&held)), "{hyphen:?}");
    }
}

#[test]
fn a_link_keeps_the_marks_inside_it() {
    let other = telling(1, "Read https://b.example/a b first.");
    for mark in "._-/~:?#&=%+!$*".chars() {
        let link = format!("https://b.example/a{mark}b");
        let asked = question(&format!("Kiln mail about {link}"));
        let held = telling(1, &format!("Read {link} first."));
        assert!(asked.has_every_name(asked.seen_in(&held)), "{mark}");
        assert_eq!(asked.seen_in(&other), 0, "{mark}");
    }
}

/// `b.example-overnight` says the same as `b.example overnight`.
#[test]
fn a_word_tied_to_a_name_is_a_word_of_the_question() {
    let taught = from(1, "studio@b.example");
    let body = NOTICE.1.replace(" overnight", "");
    let shorter = about(2, "studio@b.example", (NOTICE.0, &body));
    assert!(follows("Kiln mail that is b.example", &taught, &shorter));
    let asked = "Kiln mail that is b.example-overnight";
    assert!(!follows(asked, &taught, &shorter));
    let asked = "Kiln mail from jane.doe-smith";
    assert_eq!(seen(asked, "jane.doe-smith@b.example"), 3, "a double name");
    let asked = question("Kiln mail about b.example-4412");
    assert!(!asked.has_every_number(asked.seen_in(&taught)));
}

/// `no.4412` is a word and a number. The mail can write them in another way.
#[test]
fn a_number_beside_its_label_is_a_number() {
    for (label, number, other) in [
        ("order no.", "4412", "9999"),
        ("Auftrag Nr.", "4412", "44"),
        ("Art.Nr.", "4412", "4413"),
        ("order#", "4412", "9999"),
        ("ticket:", "4,412", "4"),
        ("§ 5 Abs.", "12a", "12"),
        ("Antwort i.d.R.", "3", "4"),
    ] {
        let asked = question(&format!("Kiln mail about {label}{number}"));
        let held = telling(1, &format!("See § 5, order {number} for it."));
        let without = telling(1, &format!("See § 5, order {other} for it."));
        assert!(asked.has_every_number(asked.seen_in(&held)), "{label}");
        assert!(!asked.has_every_number(asked.seen_in(&without)), "{label}");
    }
    for asked in [
        "Kiln mail no.4412,studio@b.example",
        "Kiln mail studio@b.example,no.4412",
        "Kiln mail from b.example.4412",
    ] {
        let asked = question(asked);
        let held = asked.seen_in(&about(1, "studio@b.example", ("Order", "It is 4412.")));
        assert!(asked.has_every_name(held));
        assert!(!asked.has_every_name(asked.seen_in(&from(1, "studio@b.example"))));
    }
    let asked = "Kiln mail from kiln.3d.example";
    assert_eq!(seen(asked, "studio@kiln.3d.example"), 1);
    assert_eq!(seen(asked, "studio@3d.example"), 0);
    let asked = question("Kiln mail about b.example/order/4412");
    let other = telling(1, "Read c.example/order/4412 first.");
    assert_eq!(asked.seen_in(&other), 0, "the number belongs to the link");
}

#[test]
fn a_label_is_a_word_of_the_question() {
    let asked = "Kiln mail about ticket#4412";
    let ticket = telling(1, "See ticket 4412 for it.");
    assert!(follows(asked, &ticket, &telling(2, "Read ticket 4412.")));
    assert!(!follows(asked, &ticket, &telling(2, "Read order 4412.")));
}

/// `covid-19` is one name. A mail with the word and with another 19 does not hold it.
#[test]
fn a_hyphen_or_an_underscore_ties_a_word_to_its_number() {
    for (name, apart) in [("covid-19", "covid until May 19"), ("inv_2024", "inv 2024")] {
        let asked = question(&format!("Kiln mail about {name}"));
        let held = telling(1, &format!("It is about {}.", name.to_uppercase()));
        let other = telling(1, &format!("It is about {apart}."));
        assert!(asked.has_every_number(asked.seen_in(&held)), "{name}");
        assert!(!asked.has_every_number(asked.seen_in(&other)), "{name}");
    }
}

#[test]
fn a_number_keeps_its_comma_and_its_dot() {
    let asked = question("Kiln orders of 1,000.50 pieces");
    let held = telling(1, "Send 1,000.50 pieces.");
    assert!(asked.has_every_number(asked.seen_in(&held)));
    let other = telling(1, "Send 1,000 pieces at 000.50.");
    assert!(!asked.has_every_number(asked.seen_in(&other)));
}

#[test]
fn a_slash_or_a_semicolon_divides_two_numbers() {
    for asked in ["Kiln errors 500/502", "Kiln errors (500;502)"] {
        let asked = question(asked);
        let held = |text| asked.has_every_number(asked.seen_in(&telling(1, text)));
        assert!(held("It says 500, then 502."));
        assert!(held("It says 500/502."));
        assert!(!held("It says 500."));
    }
}

#[test]
fn small_and_wide_digits_are_digits() {
    let asked = question("Kiln rooms of 50m²");
    let held = |text| asked.has_every_number(asked.seen_in(&telling(1, text)));
    assert!(held("A room of 50m² is free."));
    assert!(!held("A room is 50m long. The other one has 20m²."));
    let asked = question("Kiln order 第４４１２号");
    assert!(asked.has_every_number(asked.seen_in(&telling(1, "See ４４１２ for it."))));
}

#[test]
fn the_sign_of_a_footnote_does_not_hide_a_name() {
    for sign in "⁰¹²³⁴⁵⁶⁷⁸⁹".chars() {
        for (asked, text) in [
            ("Kiln order 4412", format!("Order 4412{sign} left.")),
            ("Kiln order 4412", format!("It is order 4412.{sign}")),
            ("Kiln order 4412", format!("Orders 4410{sign},4412 left.")),
            ("Mail about b.example", format!("See b.example{sign}.")),
            ("Mail about b.example", format!("{sign}b.example pays.")),
            (
                "Mail for studio@b.example",
                format!("Ask studio@b.example{sign}"),
            ),
        ] {
            let asked = question(asked);
            let seen = asked.seen_in(&telling(1, &text));
            let found = asked.has_every_name(seen) && asked.has_every_number(seen);
            assert!(found, "{text}");
        }
    }
    let asked = question("Kiln shelf 4");
    let held = |text| asked.has_every_number(asked.seen_in(&telling(1, text)));
    assert!(held("Shelf 4 is free."));
    assert!(!held("Shelf 4½ is free."), "another number");
    assert!(!held("Shelf 4₂ is free."), "another number");
}

/// Unicode gives the long vowel sign `ー` to no script of its own.
#[test]
fn a_word_of_another_script_stays_whole() {
    let report = |id, word: &str| {
        let body = format!("{} The {word} is down.", OUTAGE.1);
        about(id, "sales@c.example", (OUTAGE.0, &body))
    };
    let asked = "Active operational incidents with サーバー";
    let (taught, new) = (report(1, "サーバー"), report(2, "サーバー"));
    assert!(follows(asked, &taught, &new));
    assert!(!follows(asked, &taught, &report(2, "バーサー")));
}

#[test]
fn an_address_inside_a_link_is_a_name_beside_the_site() {
    assert!(names_both("https://c.example/?from=studio@b.example"));
    assert!(names_both(
        "https://c.example/list?to=studio@b.example&all=1"
    ));
}

/// Links in a message carry `mailto:` or `https://` before an address.
#[test]
fn a_scheme_is_no_word_of_the_question() {
    let plan = |id, text: (&str, &str)| {
        let body = format!("{} Ask the kiln at c.example.", text.1);
        about(id, "sales@c.example", (text.0, &body))
    };
    let (taught, new) = (plan(1, OUTAGE), plan(2, OTHER_OUTAGE));
    for sender in [
        "sales@c.example",
        "mailto:sales@c.example",
        "sales@c.example<mailto:sales@c.example>",
        "https://c.example/@kiln",
        "@kiln,https://c.example",
        "https://,sales@c.example",
        "git+https://c.example",
        "kiln=ask:https://c.example",
    ] {
        let asked = format!("Is this an active operational incident from {sender}");
        assert!(follows(&asked, &taught, &new), "{sender}");
    }
    for sender in [
        "bowls:https://c.example",
        "bowls:https://c.example,sales@c.example",
        "bowls,https://c.example/@kiln",
        "bowls,https://c.example,sales@c.example",
        "sales@c.example,bowls,https://c.example",
    ] {
        let asked = format!("Is this an active operational incident from {sender}");
        assert!(
            !follows(&asked, &taught, &new),
            "no mail holds a bowl: {sender}"
        );
    }
}

#[test]
fn a_dot_beside_another_mark_ties_no_words() {
    for asked in ["C/.net", "St.-Martin", "Fri./Sat.", "kiln-.glaze"] {
        assert!(!question(asked).has_names(), "{asked}");
    }
}

#[test]
fn a_row_of_dots_ends_a_name_of_the_question() {
    for asked in [
        "Rechnungen von b.example...bitte",
        "Is this from studio@b.example...or the shop",
        "Is this from studio@b.example..or the shop",
        "Mail about https://b.example..or not",
        "Die Töpferei...studio@b.example",
    ] {
        assert_eq!(seen(asked, "studio@b.example"), 1, "{asked}");
    }
    let held = telling(1, "Your order 4412 is ready.");
    for dots in ["...", "..", "…"] {
        let asked = question(&format!("Kiln order 4412{dots}please"));
        assert!(asked.has_every_number(asked.seen_in(&held)), "{dots}");
    }
}

#[test]
fn a_name_ends_with_its_sentence() {
    for name in ["studio@b.example", "b.example"] {
        let asked = question(&format!("Kiln mail about {name}"));
        for after in [". Thanks", "- and more", ".", "-", "... or later"] {
            let held = telling(1, &format!("Write to {name}{after}"));
            assert!(asked.has_every_name(asked.seen_in(&held)), "{name}{after}");
        }
    }
}

/// The capital form of the Turkish `i` has a dot, which stays as a sign in lower case.
#[test]
fn a_capital_i_with_a_dot_is_an_i() {
    let asked = "Kiln mail from İnfo@b.example";
    assert_eq!(seen(asked, "info@b.example"), 1);
    assert_eq!(seen(asked, "nfo@b.example"), 0);
}

#[test]
fn each_sign_of_money_or_of_a_comparison_is_an_amount() {
    for sign in "$€£¥₹₩₽₺<>=≤≥≠".chars() {
        let asked = Question::of(&format!("Kiln mail over {sign}500"));
        assert_eq!(asked.err(), Some(QuestionProblem::Amount), "{sign}");
    }
}

#[test]
fn one_letter_is_a_word_of_the_question() {
    let plan = |id, text: (&str, &str)| {
        let body = format!("{} See the plan.", text.1);
        about(id, "sales@c.example", (text.0, &body))
    };
    let (taught, new) = (plan(1, OUTAGE), plan(2, OTHER_OUTAGE));
    let asked = "Is this an active operational incident of the plan";
    assert!(follows(asked, &taught, &new));
    assert!(!follows(&format!("{asked} B"), &taught, &new));
}

#[test]
fn a_number_beside_a_domain_is_a_number() {
    let without = telling(1, "Your order is ready.");
    for name in [
        "https://b.example/order/4412",
        "https://b.example?order=4412",
        "https://b.example:8080/orders",
        "b.example/orders-2024",
        "v2.beta.3",
        "5.c.12",
    ] {
        let asked = question(&format!("Kiln mail about {name}"));
        let held = telling(2, &format!("Read {name} first."));
        assert!(asked.has_every_number(asked.seen_in(&held)), "{name}");
        assert!(!asked.has_every_number(asked.seen_in(&without)), "{name}");
    }
}

#[test]
fn a_digit_inside_a_domain_is_no_number() {
    let other = telling(1, "Your order is ready.");
    for name in [
        "kiln24.example",
        "163.example",
        "kiln.3d.example",
        "kiln.xn--p1ai",
        "3d.example/orders",
        "studio24@b.example",
    ] {
        let asked = question(&format!("Kiln mail from {name}"));
        assert!(asked.has_every_number(asked.seen_in(&other)), "{name}");
        assert!(!asked.has_every_name(asked.seen_in(&other)), "{name}");
    }
}
