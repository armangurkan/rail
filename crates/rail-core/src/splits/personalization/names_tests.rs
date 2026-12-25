//! Names in a split question: addresses, domains, other dotted words, and numbers. A lesson stores
//! none of them, so Rail looks for each one in the mail of the lesson and in the new mail.

use super::names::{Question, QuestionProblem};
use super::tests::mail;
use super::{
    Features, Lesson, MAX_EXAMPLES_PER_SCOPE, MAX_TERMS, criterion, decide_named, extract,
    strongly_matches,
};
use crate::splits::{
    CanonicalInput, RawConversation, RawMessage, RuleDecision, ThreadRef, canonical_input,
};
use uuid::Uuid;

mod places;
mod spelling;
mod stored;
mod words;

const OWNER: &str = "reader@example.test";
const NOTICE: (&str, &str) = (
    "Kiln report",
    "The blue kiln reached cone six overnight. Collect glazed bowls from the drying shelf.",
);

/// Two incidents in other words.
const OUTAGE: (&str, &str) = (
    "Pager alert INC-4237",
    "Production checkout is failing. Requests are timing out. Page the on-call engineer.",
);
const OTHER_OUTAGE: (&str, &str) = (
    "Immediate intervention needed",
    "The live database is unreachable. Customers cannot complete purchases. Investigate urgently.",
);

/// One message of a conversation.
#[derive(Clone, Copy)]
struct Letter<'a> {
    from: &'a str,
    to: &'a str,
    cc: &'a str,
    text: (&'a str, &'a str),
}

const LETTER: Letter<'static> = Letter {
    from: "studio@b.example",
    to: OWNER,
    cc: "",
    text: NOTICE,
};

fn conversation(id: i64, letters: &[Letter<'_>]) -> CanonicalInput {
    conversation_of(OWNER, id, letters)
}

fn conversation_of(owner: &str, id: i64, letters: &[Letter<'_>]) -> CanonicalInput {
    let messages = (0..).zip(letters).map(|(index, letter)| RawMessage {
        remote_id: format!("message-{id}-{index}"),
        local_id: id * 100 + index,
        from_raw: letter.from.into(),
        to_raw: letter.to.into(),
        cc_raw: letter.cc.into(),
        subject: letter.text.0.into(),
        date: Some(1_700_000_000 + index),
        internal_date: (1_700_000_000 + index) * 1000,
        snippet: None,
        body_text: Some(letter.text.1.into()),
        body_fetched: true,
        is_draft: false,
        sent_by_account: false,
    });
    canonical_input(&RawConversation {
        thread: ThreadRef {
            account_id: 1,
            account_address: owner.into(),
            thread_id: id,
            remote_thread_id: format!("thread-{id}"),
            incarnation: Uuid::from_u128(id as u128),
        },
        dirty_revision: 1,
        owner: owner.into(),
        anchor: None,
        messages: messages.collect(),
    })
    .unwrap()
}

fn question(text: &str) -> Question {
    Question::of(text).unwrap_or_else(|problem| panic!("{text}: {problem:?}"))
}

fn lesson(decision: RuleDecision, mail: &CanonicalInput, question: &Question) -> Lesson {
    Lesson {
        decision,
        features: extract(mail).unwrap(),
        names: Some(question.seen_in(mail)),
    }
}

/// Whether the mail `new` gets the choice that the person made for the mail `taught`.
fn follows(text: &str, taught: &CanonicalInput, new: &CanonicalInput) -> bool {
    let question = question(text);
    let lessons = [lesson(RuleDecision::Include, taught, &question)];
    let query = extract(new).unwrap();
    let decision = decide_named((&query, question.seen_in(new)), &lessons, &question, OWNER);
    assert!(matches!(decision, None | Some((RuleDecision::Include, 0))));
    decision.is_some()
}

fn from(id: i64, sender: &str) -> CanonicalInput {
    about(id, sender, NOTICE)
}

fn about(id: i64, sender: &str, text: (&str, &str)) -> CanonicalInput {
    mail(id, sender, text.0, text.1)
}

#[test]
fn a_question_with_an_address_compares_like_any_other() {
    let asked = "Kiln mail from studio@b.example";
    let (taught, new) = (from(1, "studio@b.example"), from(2, "studio@b.example"));
    assert!(follows(asked, &taught, &new));
    assert!(follows("Kiln mail (from Studio@B.example).", &taught, &new));
}

#[test]
fn mail_of_another_sender_does_not_follow() {
    let asked = "Kiln mail from studio@b.example";
    let (taught, other) = (from(1, "studio@b.example"), from(2, "shop@b.example"));
    assert!(!follows(asked, &taught, &other));
    assert!(!follows(asked, &other, &taught));
    assert!(
        follows("Kiln mail", &taught, &other),
        "control: only the address of the question keeps them apart"
    );
    let third = from(3, "sales@c.example");
    assert!(
        follows(asked, &other, &third),
        "a name that stands in neither mail does not keep them apart"
    );
}

#[test]
fn a_named_list_can_stand_in_to_or_cc() {
    let asked = "Kiln mail for potters@lists.example";
    let to = Letter {
        to: "potters@lists.example",
        ..LETTER
    };
    let cc = Letter {
        cc: "Potters <potters@lists.example>",
        ..LETTER
    };
    let (first, second) = (conversation(1, &[to]), conversation(2, &[to]));
    let copied = conversation(3, &[cc]);
    let direct = conversation(4, &[LETTER]);
    assert!(follows(asked, &first, &second));
    assert!(follows(asked, &first, &copied));
    assert!(!follows(asked, &first, &direct));
}

#[test]
fn a_named_sender_can_write_any_message_but_not_only_receive_one() {
    let asked = "Kiln mail from studio@b.example";
    let other = Letter {
        from: "sales@c.example",
        ..LETTER
    };
    let taught = conversation(1, &[LETTER]);
    let joined = conversation(2, &[LETTER, other]);
    let written_to = conversation(
        3,
        &[
            Letter {
                from: OWNER,
                to: "studio@b.example",
                ..LETTER
            },
            other,
        ],
    );
    assert!(follows(asked, &taught, &joined));
    assert!(
        !follows(asked, &taught, &written_to),
        "the owner's own message to an address does not count as mail from it"
    );
}

#[test]
fn a_domain_matches_its_addresses_and_subdomains() {
    let asked = "Kiln mail from b.example";
    let taught = from(1, "studio@b.example");
    for sender in ["shop@b.example", "news@mail.b.example"] {
        assert!(follows(asked, &taught, &from(2, sender)), "{sender}");
    }
    for sender in [
        "shop@ab.example",
        "shop@a-b.example",
        "shop@b.examples.test",
        "shop@b.example.test",
    ] {
        assert!(!follows(asked, &taught, &from(2, sender)), "{sender}");
    }
}

#[test]
fn a_part_of_a_longer_address_is_another_name() {
    let asked = "Kiln mail from studio@b.example";
    let taught = from(1, "studio@b.example");
    for sender in [
        "mystudio@b.example",
        "my-studio@b.example",
        "my.studio@b.example",
        "my_studio@b.example",
        "my+studio@b.example",
        "studio@b.example.test",
        "studio@b.example-shop.test",
    ] {
        assert!(!follows(asked, &taught, &from(2, sender)), "{sender}");
    }
}

#[test]
fn an_address_in_angle_brackets_is_a_name() {
    let taught = from(1, "studio@b.example");
    for asked in [
        "Kiln mail from Studio <studio@b.example>",
        "Kiln mail from Studio<studio@b.example>",
        "Kiln mail (studio@b.example)",
        "Kiln mail(studio@b.example)",
    ] {
        assert!(
            follows(asked, &taught, &from(2, "studio@b.example")),
            "{asked}"
        );
        assert!(
            !follows(asked, &taught, &from(2, "shop@b.example")),
            "{asked}"
        );
    }
}

#[test]
fn an_address_behind_a_search_word_is_a_name() {
    let taught = from(1, "studio@b.example");
    for asked in [
        "Kiln mail from:studio@b.example",
        "Kiln mail from=studio@b.example",
    ] {
        assert!(
            follows(asked, &taught, &from(2, "studio@b.example")),
            "{asked}"
        );
        assert!(
            !follows(asked, &taught, &from(2, "shop@b.example")),
            "{asked}"
        );
    }
    let any = "Kiln mail from *@b.example";
    assert!(follows(any, &taught, &from(2, "shop@b.example")));
    assert!(!follows(any, &taught, &from(2, "shop@c.example")));
}

#[test]
fn a_name_in_the_subject_or_the_newest_body_counts() {
    let asked = "Kiln mail about studio@b.example";
    let named = |id, subject: &str, body: &str| mail(id, "sales@c.example", subject, body);
    let taught = named(1, "Kiln report studio@b.example", NOTICE.1);
    let body = format!("{} Contact studio@b.example.", NOTICE.1);
    assert!(follows(asked, &taught, &named(2, NOTICE.0, &body)));
    assert!(!follows(asked, &taught, &named(3, NOTICE.0, NOTICE.1)));
}

#[test]
fn slashes_and_abbreviations_are_words() {
    let (taught, new) = (from(1, "studio@b.example"), from(2, "sales@c.example"));
    for asked in [
        "Kiln/glazed mail",
        "kiln and/or glazed bowls",
        "Mail, e.g. kiln (i.e. pottery)",
        "Kiln mail of the evening, p.m.",
        "Kiln mail, e.g./i.e. pottery",
        "Kiln mail, e.g./pottery",
    ] {
        assert!(!question(asked).has_names(), "{asked}");
    }
    assert!(follows("Kiln/glazed mail", &taught, &new));
    let incidents = "Operational incidents, e.g. outages, i.e. failures";
    assert!(
        follows(
            incidents,
            &about(1, "a@c.example", OUTAGE),
            &about(2, "a@c.example", OTHER_OUTAGE)
        ),
        "an abbreviation is no subject word that the mail lacks"
    );
}

#[test]
fn a_list_without_spaces_holds_each_name() {
    for asked in [
        "Kiln mail from studio@b.example,shop@b.example;sales@c.example",
        "Kiln mail from studio@b.example/shop@b.example|sales@c.example",
    ] {
        let taught = from(1, "studio@b.example");
        assert!(
            follows(asked, &taught, &from(2, "studio@b.example")),
            "{asked}"
        );
        for sender in ["shop@b.example", "sales@c.example", "other@d.example"] {
            assert!(
                !follows(asked, &taught, &from(2, sender)),
                "{asked}: {sender}"
            );
        }
    }
    let asked = "Kiln mail from b.example,c.example";
    assert!(!follows(
        asked,
        &from(1, "studio@b.example"),
        &from(2, "studio@c.example")
    ));
}

#[test]
fn each_ordinary_spelling_of_a_name_is_found_in_its_mail() {
    let taught = from(1, "studio@b.example");
    for asked in [
        "Kiln mail from studio@b.example's list",
        "Kiln mail from studio@b.example’s list",
        "Kiln mail from studio@b.example—the shop",
        "Kiln mail from b.example's list",
        "Kiln mail from b.example’s list",
        "Kiln mail d'b.example",
        "Kiln mail from b.example—the shop",
        "Kiln mail from b.example–the shop",
        "Kiln mail from b.example(the shop)",
        "Kiln mail from b.example:bowls",
        "Kiln mail about bowls/b.example",
        "Kiln mail from _b.example_",
        "Kiln mail from _studio@b.example_.",
    ] {
        let question = question(asked);
        assert!(question.has_names(), "{asked}");
        assert!(
            question.has_every_name(question.seen_in(&taught)),
            "{asked}"
        );
        assert_eq!(question.seen_in(&from(2, "sales@c.example")), 0, "{asked}");
    }
}

#[test]
fn a_list_of_domains_holds_each_domain() {
    for asked in [
        "Kiln mail from b.example/c.example",
        "Kiln mail from b.example+c.example",
        "Kiln mail from b.example&c.example",
        "Kiln mail from b.example—c.example",
        "Kiln mail from bowls/b.example/c.example",
    ] {
        let question = question(asked);
        let seen = |sender| question.seen_in(&from(1, sender));
        let (first, second) = (seen("studio@b.example"), seen("sales@c.example"));
        assert_eq!((first, second), (1, 1 << 3), "{asked}");
        assert_eq!(seen("other@d.example"), 0, "{asked}");
    }
}

#[test]
fn an_address_can_begin_with_an_underscore() {
    let asked = question("Kiln mail from _kiln@b.example.");
    assert_eq!(asked.seen_in(&from(1, "_kiln@b.example")), 1);
    assert_eq!(asked.seen_in(&from(1, "kiln@b.example")), 0);
    let asked = question("Kiln mail of the _b.example shop_");
    assert_eq!(asked.seen_in(&from(1, "studio@b.example")), 1);
}

/// The stored words of a forwarded mail stop before the forwarded part.
#[test]
fn a_name_in_forwarded_text_limits_what_follows() {
    let forward = |id, sender: &str| {
        let body = format!(
            "{} Please have a look.\n\n---------- Forwarded message ---------\nFrom: {sender}",
            NOTICE.1
        );
        mail(id, "friend@d.example", NOTICE.0, &body)
    };
    let asked = "Kiln mail from studio@b.example";
    let taught = forward(1, "studio@b.example");
    assert!(follows(asked, &taught, &forward(2, "studio@b.example")));
    assert!(!follows(asked, &taught, &forward(3, "sales@c.example")));
}

#[test]
fn a_link_is_one_name() {
    let linked = |id, link: &str| {
        let body = format!("{} Read {link} first.", NOTICE.1);
        mail(id, "studio@d.example", NOTICE.0, &body)
    };
    let asked = "Kiln mail about https://b.example/kilns";
    let taught = linked(1, "https://b.example/kilns/7");
    assert!(follows(
        asked,
        &taught,
        &linked(2, "https://b.example/kilns/9")
    ));
    assert!(!follows(
        asked,
        &taught,
        &linked(3, "https://b.example/glazes/9")
    ));
    let asked = "Kiln mail about b.example/kilns/7";
    let host_only = linked(1, "https://b.example/glazes and kilns 7");
    assert_eq!(
        question(asked).seen_in(&host_only),
        0,
        "one name, not three"
    );
    let taught = linked(1, "https://b.example/kilns/7");
    assert!(follows(
        asked,
        &taught,
        &linked(2, "https://b.example/kilns/7")
    ));
    assert!(!follows(
        asked,
        &taught,
        &linked(3, "https://b.example/kilns/9")
    ));
    let asked = "Kiln mail about https://b.example/kilns?list=new";
    let taught = linked(1, "https://b.example/kilns?list=new");
    assert!(follows(
        asked,
        &taught,
        &linked(2, "https://b.example/kilns?list=new")
    ));
    assert!(!follows(
        asked,
        &taught,
        &linked(3, "https://b.example/kilns?list=old")
    ));
}

#[test]
fn a_dotted_word_is_a_name() {
    let asked = "Kiln mail about node.js";
    let runs = |id, tool: &str| {
        let body = format!("{} The controller runs {tool} today.", NOTICE.1);
        mail(id, "studio@b.example", NOTICE.0, &body)
    };
    assert!(follows(asked, &runs(1, "node.js"), &runs(2, "Node.js")));
    assert!(follows(asked, &runs(1, "deno.land"), &runs(2, "deno.land")));
    assert!(!follows(asked, &runs(1, "node.js"), &runs(2, "deno.land")));
    for longer in ["my_node.js", "my-node.js", "node.js.org", "node.js-lib"] {
        assert!(
            !follows(asked, &runs(1, "node.js"), &runs(2, longer)),
            "{longer}"
        );
    }
}

#[test]
fn a_comparison_of_values_stays_with_jev() {
    for asked in [
        "Kiln >= 5 days",
        "Fees over $100",
        "€ 20 fees",
        "x < y",
        "a = b",
        "£5",
        "¥5",
    ] {
        assert_eq!(
            Question::of(asked).err(),
            Some(QuestionProblem::Amount),
            "{asked}"
        );
    }
}

#[test]
fn a_number_must_stand_in_both_mails() {
    let asked = "Kiln orders over 100 bowls";
    let order = |id, number: &str| {
        let body = format!("{} Your orders: {number} bowls.", NOTICE.1);
        mail(id, "studio@b.example", NOTICE.0, &body)
    };
    assert!(follows(asked, &order(1, "100"), &order(2, "100")));
    assert!(!follows(asked, &order(1, "100"), &order(2, "250")));
    assert!(!follows(asked, &order(1, "250"), &order(2, "100")));
    assert!(
        !follows(asked, &order(1, "250"), &order(2, "270")),
        "two mails without the number say nothing about it"
    );
    for longer in ["2100", "1005", "1,100", "100,000", "100.5", "0.100"] {
        assert!(
            !follows(asked, &order(1, "100"), &order(2, longer)),
            "{longer}"
        );
    }
    for written in ["mugs,100", "no.100", "100, blue", "100. Blue", "(100)"] {
        assert!(
            follows(asked, &order(1, "100"), &order(2, written)),
            "{written}"
        );
    }
    assert!(follows(
        "Kiln orders over 1,000 bowls",
        &order(1, "1,000"),
        &order(2, "1,000")
    ));
    assert!(!follows(
        "Kiln orders over 1,000 bowls",
        &order(1, "1,000"),
        &order(2, "5,000")
    ));
    assert!(!follows(
        "Kiln version 2.5",
        &order(1, "2.6"),
        &order(2, "2.7")
    ));
    let asked = question(asked);
    assert!(asked.has_every_number(asked.seen_in(&order(1, "100"))));
    assert!(!asked.has_every_number(asked.seen_in(&order(1, "250"))));
    let address = question("Kiln mail from studio@b.example");
    assert!(address.has_every_number(address.seen_in(&order(1, "250"))));
}

#[test]
fn twenty_one_names_fit_and_twenty_two_do_not() {
    let list = |count: usize| -> String {
        let names: Vec<_> = (0..count).map(|i| format!("s{i}@b.example")).collect();
        format!("Kiln mail from {}", names.join(" "))
    };
    let taught = from(1, "s20@b.example");
    assert!(follows(&list(21), &taught, &from(2, "s20@b.example")));
    assert!(!follows(&list(21), &taught, &from(2, "s19@b.example")));
    assert_eq!(
        Question::of(&list(22)).err(),
        Some(QuestionProblem::TooLong)
    );
    let repeated = format!("{} s20@b.example S20@b.example", list(21));
    assert!(
        question(&repeated).has_names(),
        "a repeated name counts once"
    );
}

#[test]
fn too_many_subject_words_are_reported() {
    let words = |count: usize| -> String {
        let words: Vec<_> = (0..count)
            .map(|i| {
                format!(
                    "pot{}{}",
                    char::from(b'a' + (i / 26) as u8),
                    char::from(b'a' + (i % 26) as u8)
                )
            })
            .collect();
        words.join(" ")
    };
    assert!(Question::of(&words(MAX_TERMS)).is_ok());
    assert_eq!(
        Question::of(&words(MAX_TERMS + 1)).err(),
        Some(QuestionProblem::TooLong)
    );
    assert_eq!(
        Question::of(&"mail ".repeat(401)).err(),
        Some(QuestionProblem::TooLong)
    );
    let longest = "mail ".repeat(400);
    assert!(Question::of(&longest).is_ok());
    assert_eq!(
        Question::of(&format!("{longest}s")).err(),
        Some(QuestionProblem::TooLong)
    );
}

#[test]
fn a_question_of_names_alone_compares() {
    let taught = from(1, "studio@b.example");
    assert!(follows(
        "studio@b.example",
        &taught,
        &from(2, "studio@b.example")
    ));
    assert!(!follows(
        "studio@b.example",
        &taught,
        &from(2, "shop@b.example")
    ));
}

#[test]
fn a_blank_question_decides_nothing() {
    let taught = from(1, "studio@b.example");
    for asked in ["", "   "] {
        assert!(!follows(asked, &taught, &taught), "{asked:?}");
    }
}

#[test]
fn a_lesson_without_a_mask_is_skipped_only_when_the_question_has_names() {
    let taught = from(1, "studio@b.example");
    let unread = |features: Features| {
        [Lesson {
            decision: RuleDecision::Include,
            features,
            names: None,
        }]
    };
    for (asked, expected) in [
        ("Kiln mail from studio@b.example", None),
        ("Kiln mail", Some((RuleDecision::Include, 0))),
    ] {
        let question = question(asked);
        let query = extract(&taught).unwrap();
        let seen = question.seen_in(&taught);
        let lessons = unread(query.clone());
        assert_eq!(
            decide_named((&query, seen), &lessons, &question, OWNER),
            expected,
            "{asked}"
        );
    }
}

#[test]
fn the_newest_supporting_lesson_is_the_witness() {
    let question = question("Kiln mail from studio@b.example");
    let new = from(9, "studio@b.example");
    let lessons = [
        lesson(RuleDecision::Exclude, &from(3, "shop@b.example"), &question),
        lesson(
            RuleDecision::Include,
            &from(2, "studio@b.example"),
            &question,
        ),
        lesson(
            RuleDecision::Include,
            &from(1, "studio@b.example"),
            &question,
        ),
    ];
    let query = extract(&new).unwrap();
    let decision = decide_named((&query, question.seen_in(&new)), &lessons, &question, OWNER);
    assert_eq!(decision, Some((RuleDecision::Include, 1)));
}

#[test]
fn more_lessons_than_one_split_can_hold_decide_nothing() {
    let question = question("Kiln mail from studio@b.example");
    let new = from(1, "studio@b.example");
    let query = extract(&new).unwrap();
    let seen = question.seen_in(&new);
    for (count, expected) in [
        (MAX_EXAMPLES_PER_SCOPE, Some((RuleDecision::Include, 0))),
        (MAX_EXAMPLES_PER_SCOPE + 1, None),
    ] {
        let lessons: Vec<_> = (0..count)
            .map(|_| lesson(RuleDecision::Include, &new, &question))
            .collect();
        assert_eq!(
            decide_named((&query, seen), &lessons, &question, OWNER),
            expected,
            "{count}"
        );
    }
}

#[test]
fn similar_mail_with_the_same_names_and_opposite_choices_stays_open() {
    let question = question("Kiln mail from studio@b.example");
    let new = from(9, "studio@b.example");
    let lessons = [
        lesson(
            RuleDecision::Include,
            &from(2, "studio@b.example"),
            &question,
        ),
        lesson(
            RuleDecision::Exclude,
            &from(1, "studio@b.example"),
            &question,
        ),
    ];
    let query = extract(&new).unwrap();
    assert_eq!(
        decide_named((&query, question.seen_in(&new)), &lessons, &question, OWNER),
        None
    );
}

#[test]
fn accounts_keep_opposite_preferences() {
    let question = question("Kiln mail from studio@b.example");
    let owners = ["reader@example.test", "other@example.test"];
    let decisions = [RuleDecision::Include, RuleDecision::Exclude];
    let own = |owner: &'static str, id| {
        conversation_of(
            owner,
            id,
            &[Letter {
                to: owner,
                ..LETTER
            }],
        )
    };
    let lessons = [
        lesson(decisions[0], &own(owners[0], 1), &question),
        lesson(decisions[1], &own(owners[1], 2), &question),
    ];
    for (index, owner) in owners.into_iter().enumerate() {
        let new = own(owner, 9);
        let query = extract(&new).unwrap();
        assert_eq!(
            decide_named((&query, question.seen_in(&new)), &lessons, &question, owner),
            Some((decisions[index], index)),
            "{owner}"
        );
    }
}

#[test]
fn the_wide_comparison_of_incidents_needs_each_name() {
    let (named, other) = ("alerts@b.example", "status@c.example");
    let two = |sender, second| (about(1, sender, OUTAGE), about(2, sender, second));
    let agree =
        |asked, (taught, new): (CanonicalInput, CanonicalInput)| follows(asked, &taught, &new);

    assert!(
        agree("Operational incidents", two(other, OTHER_OUTAGE)),
        "control: incidents agree in other words too"
    );
    let asked = "Operational incidents from alerts@b.example";
    assert!(agree(asked, two(named, OTHER_OUTAGE)));
    assert!(
        !agree(asked, two(other, OTHER_OUTAGE)),
        "other incidents say nothing about the named sender"
    );
    assert!(
        agree(asked, two(other, OUTAGE)),
        "the same words still agree"
    );

    assert!(agree("Mail I want in my inbox", two(named, OTHER_OUTAGE)));
    let placed = "Mail from alerts@b.example I want in my inbox";
    assert!(
        !agree(placed, two(named, OTHER_OUTAGE)),
        "a name is the subject of a question that has no other"
    );
    assert!(agree(placed, two(named, OUTAGE)));
}

#[test]
fn a_question_without_names_compares_the_words_alone() {
    let (taught, new) = (from(1, "studio@b.example"), from(2, "shop@c.example"));
    let query = extract(&new).unwrap();
    for asked in [
        "Kiln mail",
        "Mail I want in my inbox",
        "News about my watch",
        "Active operational incidents requiring attention",
        "Glazed bowls and nothing else",
    ] {
        let question = question(asked);
        let scope = criterion::Scope::new(&query, asked, OWNER).unwrap();
        let similar = strongly_matches(&query, &extract(&taught).unwrap(), Some(&scope));
        for decision in [RuleDecision::Include, RuleDecision::Exclude] {
            let named = [lesson(decision, &taught, &question)];
            assert_eq!(
                decide_named((&query, question.seen_in(&new)), &named, &question, OWNER),
                similar.then_some((decision, 0)),
                "{asked}"
            );
        }
    }
}
