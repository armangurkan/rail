//! The place where a mail holds a name of the question: its sender, a recipient, or its text.

use super::*;

const SALES: Letter<'static> = Letter {
    from: "sales@c.example",
    ..LETTER
};

/// Neither mail follows a choice about the other one.
fn apart(asked: &str, left: Letter<'_>, right: Letter<'_>) -> bool {
    let (left, right) = (conversation(1, &[left]), conversation(2, &[right]));
    let follow = [follows(asked, &left, &right), follows(asked, &right, &left)];
    assert_eq!(follow[0], follow[1], "{asked}");
    !follow[0]
}

/// Nearly every mail has the account itself among its recipients.
#[test]
fn the_domain_of_the_account_is_not_the_sender_of_each_mail() {
    let asked = "Kiln mail from someone at example.test";
    let colleague = Letter {
        from: "boss@example.test",
        ..LETTER
    };
    let other_colleague = Letter {
        from: "chef@example.test",
        ..LETTER
    };
    assert!(apart(asked, colleague, SALES));
    assert!(!apart(asked, colleague, other_colleague));
    assert!(!apart(asked, LETTER, SALES), "both come from outside");
}

#[test]
fn a_person_in_copy_is_not_the_sender() {
    let asked = "Kiln mail from studio@b.example";
    let copied = Letter {
        cc: "studio@b.example",
        ..SALES
    };
    let addressed = Letter {
        to: "studio@b.example",
        ..SALES
    };
    assert!(apart(asked, LETTER, copied));
    assert!(apart(asked, LETTER, addressed));
    assert!(!apart(asked, copied, addressed), "both are recipients");
    assert!(apart(asked, copied, SALES));
}

#[test]
fn a_sender_counts_before_a_copy_in_a_later_message() {
    let asked = "Kiln mail from studio@b.example";
    let answer = Letter {
        cc: "studio@b.example",
        ..SALES
    };
    let answered = conversation(1, &[LETTER, answer]);
    assert!(follows(asked, &answered, &conversation(2, &[LETTER])));
    assert!(!follows(asked, &answered, &conversation(3, &[answer])));
}

/// A sender can choose each text before the `@`.
#[test]
fn a_domain_before_the_at_sign_is_not_the_domain_of_the_sender() {
    let asked = "Kiln mail from b.example";
    for from in ["b.example@c.example", "jo.b.example@c.example"] {
        assert!(apart(asked, LETTER, Letter { from, ..LETTER }), "{from}");
    }
    let below = Letter {
        from: "studio@mail.b.example",
        ..LETTER
    };
    assert!(!apart(asked, LETTER, below), "a part of the domain");
}

#[test]
fn a_person_with_a_dotted_name_counts_in_each_place_alone() {
    let asked = "Kiln mail from jane.doe";
    let jane = Letter {
        from: "jane.doe@b.example",
        ..LETTER
    };
    let same_person = Letter {
        from: "jane.doe@c.example",
        ..LETTER
    };
    let copied = Letter {
        cc: "jane.doe@b.example",
        ..SALES
    };
    let body = format!("{} Ask jane.doe.", NOTICE.1);
    let mention = Letter {
        text: (NOTICE.0, &body),
        ..SALES
    };
    assert!(!apart(asked, jane, same_person));
    assert!(apart(asked, jane, copied));
    assert!(apart(asked, jane, mention));
    assert!(apart(asked, jane, SALES));
    assert!(apart(asked, copied, mention));
    assert!(apart(asked, copied, SALES));
}

#[test]
fn a_recipient_of_an_older_message_counts() {
    let asked = "Kiln mail to potters@c.example";
    let listed = Letter {
        cc: "potters@c.example",
        ..LETTER
    };
    let older = conversation(1, &[listed, LETTER]);
    assert!(follows(asked, &older, &conversation(2, &[listed])));
    assert!(!follows(asked, &older, &conversation(3, &[LETTER])));
}

#[test]
fn what_the_owner_sent_names_nobody() {
    let asked = "Kiln mail from studio@b.example";
    let forwarded = Letter {
        from: OWNER,
        to: "studio@b.example",
        ..LETTER
    };
    let older = conversation(1, &[forwarded, SALES]);
    assert!(follows(asked, &older, &conversation(2, &[SALES])));
    assert!(!follows(asked, &older, &conversation(3, &[LETTER])));
}

#[test]
fn an_answer_of_the_owner_does_not_make_their_domain_the_sender() {
    let asked = "Kiln mail from someone at example.test";
    let answer = Letter {
        from: OWNER,
        to: "sales@c.example",
        ..LETTER
    };
    let colleague = Letter {
        from: "boss@example.test",
        ..LETTER
    };
    let answered = conversation(1, &[answer, SALES]);
    assert!(follows(asked, &answered, &conversation(2, &[SALES])));
    assert!(!follows(asked, &answered, &conversation(3, &[colleague])));
}
