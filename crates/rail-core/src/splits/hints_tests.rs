use serde_json::{Value, json};

use super::*;
use crate::splits::{LeaseToken, Question, QuestionInstructions};

const SENDER: &str = "private.person@secret.example";

fn split() -> SplitId {
    "a0000000-0000-4000-8000-00000000000b".parse().unwrap()
}

fn ask() -> HintAsk {
    HintAsk {
        sender: SENDER.to_owned(),
        direction: RuleDecision::Include,
        form: HintForm::Soft,
        arm: HintArm::Hint,
    }
}

/// The stored form of a lease from before the hint.
fn old_lease() -> Value {
    json!({
        "thread": {
            "account_id": 1,
            "account_address": "owner@example.test",
            "thread_id": 2,
            "remote_thread_id": "synthetic",
            "incarnation": "00000000-0000-0000-0000-000000000001",
        },
        "lease_id": "00000000-0000-0000-0000-000000000002",
        "generation": 1,
        "dirty_revision": 1,
        "input_hash": "0".repeat(64),
        "question_template_version": 1,
        "question_hashes": {},
    })
}

/// A new text needs a new number, because stored answers name the number only.
#[test]
fn each_form_and_direction_has_its_own_fixed_words() {
    let texts = [
        (
            HintForm::Soft,
            true,
            "Past choices of the user: conversations from the sender of the first received \
             message belong to this criterion. Weigh this together with the text of the messages.",
        ),
        (
            HintForm::Firm,
            true,
            "Past choices of the user: conversations from the sender of the first received \
             message belong to this criterion, also when their text does not say so. Answer yes \
             unless the text of this conversation clearly speaks against it.",
        ),
        (
            HintForm::Soft,
            false,
            "Past choices of the user: conversations from the sender of the first received \
             message do not belong to this criterion. Weigh this together with the text of the \
             messages.",
        ),
        (
            HintForm::Firm,
            false,
            "Past choices of the user: conversations from the sender of the first received \
             message do not belong to this criterion, also when their text seems to fit. Answer \
             no unless the text of this conversation clearly speaks for it.",
        ),
    ];
    for (form, included, text) in texts {
        assert_eq!(habit(form, included), text);
        assert!(!text.contains(|c: char| c.is_ascii_digit() || "@\"'`".contains(c)));
    }
}

#[test]
fn a_hint_changes_nothing_else_in_its_question() {
    let plain = Question {
        instructions: QuestionInstructions {
            task: "the task".to_owned(),
            criterion: "the criterion".to_owned(),
            context_rule: "the rule".to_owned(),
            user_habit: None,
        },
    };
    let hinted = with_habit(&plain, HintForm::Firm, false);
    assert_eq!(
        serde_json::to_value(&hinted).unwrap(),
        json!({"instructions": {
            "task": "the task",
            "criterion": "the criterion",
            "context_rule": "the rule",
            "user_habit": habit(HintForm::Firm, false),
        }})
    );
    let stored = serde_json::to_value(&plain).unwrap();
    assert!(stored["instructions"].get("user_habit").is_none());
}

#[test]
fn a_question_id_with_a_hint_reads_back_and_refuses_every_other_text() {
    let plain = split().question_id();
    assert_eq!(
        question_id(split(), HintForm::Soft),
        format!("{plain}_soft")
    );
    assert_eq!(
        question_id(split(), HintForm::Firm),
        format!("{plain}_firm")
    );
    for form in HintForm::ALL {
        let id = question_id(split(), form);
        assert_eq!(parse_question_id(&id), Some((split(), form)));
    }
    let hyphens = format!("split_{}_soft", "a0000000-0000-4000-8000-00000000000b");
    let upper = format!("split_{}_soft", plain["split_".len()..].to_uppercase());
    for other in [
        String::new(),
        "_soft".to_owned(),
        "split__soft".to_owned(),
        plain.clone(),
        format!("{plain}_"),
        format!("{plain}_other"),
        format!("{plain}_Soft"),
        format!("{plain}_soft_firm"),
        format!("{plain}_soft "),
        hyphens,
        upper,
    ] {
        assert_eq!(parse_question_id(&other), None, "{other:?}");
    }
}

#[test]
fn the_number_of_a_form_reads_back() {
    assert_eq!(HintForm::ALL.map(HintForm::number), [1, 2]);
    for form in HintForm::ALL {
        assert_eq!(HintForm::from_number(form.number()), Some(form));
    }
    for other in [i64::MIN, -1, 0, 3, i64::MAX] {
        assert_eq!(HintForm::from_number(other), None);
    }
}

#[test]
fn a_hint_never_shows_its_sender_in_debug_output() {
    let mut lease: LeaseToken = serde_json::from_value(old_lease()).unwrap();
    lease.hints.insert(split(), ask());
    for shown in [format!("{:?}", ask()), format!("{lease:?}")] {
        assert!(!shown.contains("private.person"), "{shown}");
        assert!(!shown.contains("secret.example"), "{shown}");
    }
}

#[test]
fn a_lease_from_before_the_hint_still_reads() {
    let mut lease: LeaseToken = serde_json::from_value(old_lease()).unwrap();
    assert_eq!(lease.purpose, LeasePurpose::Mail);
    assert!(lease.hints.is_empty());
    let written = serde_json::to_value(&lease).unwrap();
    assert!(written.get("hints").is_none());
    lease.purpose = LeasePurpose::HintTest;
    lease.hints.insert(split(), ask());
    let written = serde_json::to_value(&lease).unwrap();
    assert_eq!(
        serde_json::from_value::<LeaseToken>(written).unwrap(),
        lease
    );
}
