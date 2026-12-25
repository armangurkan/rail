use super::*;
use crate::splits::MailEvidence;

const OWNER: &str = "reader@example.test";
#[path = "fit_tests.rs"]
mod fit_tests;

const CRITERION: &str = "Active operational incidents";
const DRILL: (&str, &str) = (
    "Game day at the warehouse",
    "Practice the standby procedure together during the afternoon exercise.",
);
const OTHER_DRILL: (&str, &str) = (
    "Quarterly readiness rehearsal",
    "Everyone will practice the fallback checklist with the regional coordinators.",
);

fn observed(id: i64, text: (&str, &str), fact: MailEvidence) -> Features {
    extract_with_evidence(&mail(id, SENDER, text.0, text.1), fact).unwrap()
}

fn feedback(features: Features, shown: RuleDecision, reward: HumanReward) -> BanditFeedback {
    BanditFeedback {
        features,
        shown,
        reward,
    }
}

fn trained(events: &[BanditFeedback]) -> BanditModel {
    let mut policy = BanditModel::default();
    for event in events {
        policy.update(event);
    }
    policy
}

#[test]
fn only_human_feedback_on_the_displayed_arm_changes_the_policy() {
    use HumanReward::{Accept, Reverse};
    use RuleDecision::{Exclude, Include};
    let drill = observed(1, DRILL, MailEvidence::Drill);
    let next_drill = observed(2, OTHER_DRILL, MailEvidence::Drill);
    let outage = observed(3, INCIDENT, MailEvidence::ActiveIncident);
    for (shown, reward, expected) in [
        (Include, Reverse, Exclude),
        (Exclude, Reverse, Include),
        (Include, Accept, Include),
        (Exclude, Accept, Exclude),
    ] {
        let event = feedback(drill.clone(), shown, reward);
        let policy = trained(std::slice::from_ref(&event));
        let fresh = BanditModel::default();
        assert!(
            fresh
                .propose(&next_drill, std::slice::from_ref(&event), CRITERION, OWNER)
                .is_none()
        );
        assert!(policy.propose(&next_drill, &[], CRITERION, OWNER).is_none());
        assert!(
            policy
                .propose(&outage, std::slice::from_ref(&event), CRITERION, OWNER)
                .is_none()
        );
        assert_eq!(
            policy.propose(&next_drill, std::slice::from_ref(&event), CRITERION, OWNER),
            Some((expected, 0))
        );
        let frozen = policy.encode();
        assert_arm_counters(&frozen, shown, reward);
        let restored = BanditModel::decode(&frozen).unwrap();
        assert_eq!(restored.encode(), frozen);
        assert_eq!(
            restored.propose(&next_drill, &[event], CRITERION, OWNER),
            Some((expected, 0))
        );
    }
}

fn assert_arm_counters(frozen: &[u8], shown: RuleDecision, reward: HumanReward) {
    let payload = &frozen[13..];
    let (include, exclude) = payload.split_at(payload.len() / 2);
    let (trained_arm, untouched_arm) = if shown == RuleDecision::Include {
        (include, exclude)
    } else {
        (exclude, include)
    };
    assert!(untouched_arm.iter().all(|value| *value == 0));
    assert!(
        trained_arm
            .as_chunks::<2>()
            .0
            .iter()
            .any(|counts| match reward {
                HumanReward::Accept => *counts == [1, 0],
                HumanReward::Reverse => *counts == [0, 1],
            })
    );
}

#[test]
fn same_sender_feedback_splits_live_incidents_and_exercises_and_replays_undo() {
    let outage = feedback(
        observed(1, LESSON, MailEvidence::Unknown),
        RuleDecision::Include,
        HumanReward::Accept,
    );
    let drill = feedback(
        observed(2, DRILL, MailEvidence::Drill),
        RuleDecision::Include,
        HumanReward::Reverse,
    );
    let future_outage = observed(3, INCIDENT, MailEvidence::Unknown);
    let future_drill = observed(4, OTHER_DRILL, MailEvidence::Drill);
    let events = [outage.clone(), drill.clone()];
    let mut policy = trained(&events[..1]);
    let before_drill = policy.encode();
    assert!(
        policy
            .propose(&future_drill, &events[..1], CRITERION, OWNER)
            .is_none()
    );
    policy.update(&drill);
    assert_eq!(
        policy.propose(&future_outage, &events, CRITERION, OWNER),
        Some((RuleDecision::Include, 0))
    );
    assert_eq!(
        policy.propose(&future_drill, &events, CRITERION, OWNER),
        Some((RuleDecision::Exclude, 1))
    );
    assert_eq!(policy.encode(), trained(&[drill, outage.clone()]).encode());
    let after_undo = trained(&[outage]);
    assert_eq!(before_drill, after_undo.encode());
    assert!(
        after_undo
            .propose(&future_drill, &events[..1], CRITERION, OWNER)
            .is_none()
    );
}

#[test]
fn each_account_can_choose_the_opposite_action_on_identical_mail() {
    let other_owner = "other@example.test";
    let other_mail = mail_for(other_owner, 9, SENDER, LESSON.0, LESSON.1);
    let two = extract_with_evidence(&other_mail, MailEvidence::ActiveIncident).unwrap();
    let first = feedback(
        observed(1, LESSON, MailEvidence::ActiveIncident),
        RuleDecision::Include,
        HumanReward::Accept,
    );
    let second = feedback(two.clone(), RuleDecision::Include, HumanReward::Reverse);
    let mut policy = trained(std::slice::from_ref(&first));
    let original = policy.encode();
    policy.update(&second);
    assert_eq!(original, policy.encode());
    assert!(
        policy
            .propose(&two, std::slice::from_ref(&first), CRITERION, other_owner)
            .is_none()
    );
    assert!(
        policy
            .propose(&two, std::slice::from_ref(&second), CRITERION, other_owner)
            .is_none()
    );
    assert!(
        policy
            .propose(
                &first.features,
                std::slice::from_ref(&first),
                CRITERION,
                other_owner
            )
            .is_none()
    );
    assert_eq!(
        trained(std::slice::from_ref(&second)).propose(&two, &[second], CRITERION, other_owner),
        Some((RuleDecision::Exclude, 0))
    );
}

#[test]
fn named_criteria_and_opposing_evidence_can_withhold_otherwise_confident_actions() {
    let checkout = observed(1, LESSON, MailEvidence::ActiveIncident);
    let unrelated = observed(2, INCIDENT, MailEvidence::ActiveIncident);
    let positive = feedback(checkout.clone(), RuleDecision::Include, HumanReward::Accept);
    let other = feedback(
        unrelated.clone(),
        RuleDecision::Include,
        HumanReward::Reverse,
    );
    let criterion = "Incidents affecting checkout";
    let events = [positive.clone(), other.clone(), other.clone(), other];
    let policy = trained(&events[..1]);
    assert_eq!(
        policy.propose(&checkout, &events[..1], criterion, OWNER),
        Some((RuleDecision::Include, 0))
    );
    assert!(
        policy
            .propose(&unrelated, &events[..1], criterion, OWNER)
            .is_none()
    );
    // A compatible witness alone cannot overcome a weak or opposing learned margin.
    assert!(
        trained(&events)
            .propose(&checkout, &events, criterion, OWNER)
            .is_none()
    );
    let mut events = vec![positive; MAX_EXAMPLES_PER_SCOPE];
    events.last_mut().unwrap().reward = HumanReward::Reverse;
    assert!(
        trained(&events)
            .propose(&checkout, &events, criterion, OWNER)
            .is_none()
    );
    events.reverse();
    assert!(
        trained(&events)
            .propose(&checkout, &events, criterion, OWNER)
            .is_none()
    );
}

#[test]
fn denials_missing_context_and_contradictory_provider_facts_defer() {
    for (body, fact) in [
        (
            "This is not a drill. The production gateway is down and customers cannot pay.",
            MailEvidence::Drill,
        ),
        (
            "No current outage is affecting the production gateway. Customers can pay.",
            MailEvidence::ActiveIncident,
        ),
        (
            "The service has not yet recovered. Customers cannot connect to the database.",
            MailEvidence::Recovery,
        ),
        (
            "This demo simulates a production outage. The team will rehearse recovery.",
            MailEvidence::ActiveIncident,
        ),
    ] {
        assert!(
            extract_with_evidence(&mail(1, SENDER, "Service bulletin", body), fact).is_none(),
            "{body}"
        );
    }
    let confirmed_drill = mail(
        2,
        SENDER,
        "Service bulletin",
        "A simulated exercise is underway. No live incident is affecting customers.",
    );
    assert!(extract_with_evidence(&confirmed_drill, MailEvidence::Drill).is_some());
    let mut partial = mail(3, SENDER, LESSON.0, LESSON.1);
    partial.completeness = InputCompleteness::partial([PartialReason::BodyTruncated]);
    assert!(extract_with_evidence(&partial, MailEvidence::ActiveIncident).is_none());
}

#[test]
fn quoted_history_and_feedback_without_evidence_cannot_train_the_policy() {
    assert!(
        extract_with_evidence(
            &mail(
                4,
                SENDER,
                "Re: issue",
                "Thanks!\n> Production service is down. Page on call."
            ),
            MailEvidence::ActiveIncident
        )
        .is_none()
    );
    let ordinary = feedback(
        features(5, SENDER, LESSON),
        RuleDecision::Include,
        HumanReward::Accept,
    );
    assert_eq!(
        trained(&[ordinary]).encode(),
        BanditModel::default().encode()
    );
}

#[test]
fn a_healthy_service_during_an_exercise_is_compatible_with_its_purpose() {
    let bulletin = mail(
        1,
        SENDER,
        "Team simulation",
        "Tomorrow we will rehearse failover in a scheduled exercise. The customer gateway is healthy throughout.",
    );
    let arrived = mail(
        2,
        SENDER,
        "Tabletop practice",
        "We are conducting a drill. The incident commander and customer support are practicing together.",
    );
    for fact in [MailEvidence::Drill, MailEvidence::Unknown] {
        let lesson = extract_with_evidence(&bulletin, fact).expect("clear simulation context");
        let event = feedback(lesson, RuleDecision::Include, HumanReward::Reverse);
        let query = extract_with_evidence(&arrived, fact).expect("current drill context");
        let policy = trained(std::slice::from_ref(&event));
        assert_eq!(
            policy.propose(&query, &[event], CRITERION, OWNER),
            Some((RuleDecision::Exclude, 0))
        );
    }
    let mixed = mail(
        3,
        SENDER,
        "Team simulation",
        "The database outage was just resolved. Our exercise will begin after the recovery review.",
    );
    assert!(extract_with_evidence(&mixed, MailEvidence::Drill).is_none());
}

#[test]
fn an_incidental_word_on_the_same_sender_cannot_stand_in_for_a_factual_description() {
    let event = feedback(
        observed(1, DRILL, MailEvidence::Drill),
        RuleDecision::Include,
        HumanReward::Reverse,
    );
    let policy = trained(std::slice::from_ref(&event));
    let delivery = observed(
        2,
        (
            "Tool order at reception",
            "The replacement cordless drill arrived this afternoon. The machinist signed for the parcel.",
        ),
        MailEvidence::Unknown,
    );
    assert!(
        policy
            .propose(&delivery, &[event], CRITERION, OWNER)
            .is_none()
    );
}

#[test]
fn bounded_versioned_features_and_weights_reject_malformed_storage() {
    let context = observed(1, DRILL, MailEvidence::Drill);
    let bytes = context.encode();
    assert!(bytes.len() <= MAX_TERMS * 8);
    assert!(Features::decode(&bytes).is_some_and(|restored| restored == context));
    let mut invalid = bytes;
    invalid[6] = 255;
    assert!(Features::decode(&invalid).is_none());
    let event = feedback(context.clone(), RuleDecision::Include, HumanReward::Reverse);
    let mut events = vec![event.clone(); MAX_EXAMPLES_PER_SCOPE];
    let mut policy = trained(&events);
    let frozen = policy.encode();
    assert_eq!(frozen.len(), 553);
    for _ in 0..1000 {
        policy.update(&event);
    }
    assert_eq!(frozen, policy.encode());
    assert_eq!(BanditModel::decode(&frozen).unwrap().encode(), frozen);
    events.push(event);
    assert!(
        policy
            .propose(&context, &events, CRITERION, OWNER)
            .is_none()
    );
    assert!(BanditModel::decode(&frozen[1..]).is_none());
    for (offset, value) in [(3, 3), (4, 129), (13, 200)] {
        let mut malformed = frozen.clone();
        malformed[offset] = value;
        assert!(BanditModel::decode(&malformed).is_none());
    }
}

/// Two newsletters in nearly the same words, and one in other words. None of them is about
/// ceramics by name.
const SPRING: (&str, &str) = (
    "Studio newsletter for spring",
    "New glazes arrived this week. Visit the workshop on Saturday and bring a friend along.",
);
const SPRING_AGAIN: (&str, &str) = (
    "Studio newsletter for spring",
    "New glazes arrived this week. Visit the workshop on Sunday and bring a friend along.",
);
const AUTUMN: (&str, &str) = (
    "Studio newsletter for autumn",
    "Wheel courses start in October. Reserve a place at reception before the last seats go.",
);

#[test]
fn similar_mail_carries_an_answer_over_without_every_word_of_the_question() {
    use HumanReward::{Accept, Reverse};
    use RuleDecision::{Exclude, Include};
    for fact in [MailEvidence::Publication, MailEvidence::Unknown] {
        for (reward, expected) in [(Accept, Include), (Reverse, Exclude)] {
            let event = feedback(observed(1, SPRING, fact), Include, reward);
            let policy = trained(std::slice::from_ref(&event));
            let next = observed(2, SPRING_AGAIN, fact);
            assert_eq!(
                policy.propose(&next, &[event], "Ceramics newsletter", OWNER),
                Some((expected, 0)),
                "{fact:?}"
            );
        }
    }
}

/// One newsletter stands for the others only when each mail has the words of the question.
#[test]
fn mail_of_the_same_kind_alone_does_not() {
    let kind = MailEvidence::Publication;
    let answered = observed(1, SPRING, kind);
    let event = feedback(answered, RuleDecision::Include, HumanReward::Accept);
    let policy = trained(std::slice::from_ref(&event));
    let next = observed(2, AUTUMN, kind);
    let vote = |question| policy.propose(&next, std::slice::from_ref(&event), question, OWNER);
    assert_eq!(vote("Studio newsletter"), Some((RuleDecision::Include, 0)));
    assert_eq!(vote("Ceramics newsletter"), None);
}

/// What the model says about a mail after the answer "in" about another one.
fn vote_with_names(
    question: &str,
    kind: MailEvidence,
    (answered, next): (&CanonicalInput, &CanonicalInput),
    names: impl Fn(&Question) -> Vec<Option<i64>>,
) -> Option<(RuleDecision, usize)> {
    let question = Question::of(question).unwrap();
    let words = |mail| extract_with_evidence(mail, kind).unwrap();
    let event = feedback(words(answered), RuleDecision::Include, HumanReward::Accept);
    let policy = trained(std::slice::from_ref(&event));
    policy.propose_named(
        (&words(next), question.seen_in(next)),
        &[event],
        &names(&question),
        &question,
        next.state["account_owner"].as_str().unwrap(),
    )
}

#[test]
fn an_answer_works_for_a_question_with_an_address() {
    let from = |id, sender, text: (&str, &str)| mail(id, sender, text.0, text.1);
    let answered = from(1, "studio@b.example", SPRING);
    let asked = "Ceramics newsletter from studio@b.example";
    for kind in [MailEvidence::Publication, MailEvidence::Unknown] {
        let vote = |next: &CanonicalInput, names: &dyn Fn(&Question) -> Vec<Option<i64>>| {
            vote_with_names(asked, kind, (&answered, next), names)
        };
        let read = |question: &Question| vec![Some(question.seen_in(&answered))];
        let same = from(2, "studio@b.example", SPRING_AGAIN);
        assert_eq!(vote(&same, &read), Some((RuleDecision::Include, 0)));
        let other = from(3, "shop@b.example", SPRING_AGAIN);
        assert_eq!(vote(&other, &read), None, "mail of another sender");
        assert_eq!(vote(&same, &|_| vec![None]), None, "names nobody has read");
        assert_eq!(vote(&same, &|_| Vec::new()), None, "no names at all");
    }
}

/// Two incidents in other words. An address in the question is a subject like a word.
#[test]
fn the_wide_kinds_need_each_name_of_the_question() {
    let answered = mail(1, SENDER, LESSON.0, LESSON.1);
    let next = mail(2, SENDER, INCIDENT.0, INCIDENT.1);
    let supported = Some((RuleDecision::Include, 0));
    for (question, expected) in [
        ("Active operational incidents", supported),
        (
            "Active operational incidents from notices@watch.example",
            supported,
        ),
        ("Active operational incidents from pager@b.example", None),
    ] {
        let kind = MailEvidence::ActiveIncident;
        let read = |question: &Question| vec![Some(question.seen_in(&answered))];
        assert_eq!(
            vote_with_names(question, kind, (&answered, &next), read),
            expected,
            "{question}"
        );
    }
}

/// Any sender can write a name or a number into a text. One answer stands for all mail of its
/// kind only when an address holds each name of the question. An incident that the question asks
/// about is the exception: there a name counts anywhere.
#[test]
fn a_name_or_number_in_the_text_needs_nearly_the_same_wording() {
    let supported = Some((RuleDecision::Include, 0));
    let to_jane = "jane.doe@example.test";
    for (question, sender, owner, line, in_other_words) in [
        (
            "Studio newsletter of b.example",
            "studio@b.example",
            OWNER,
            "",
            supported,
        ),
        (
            "Studio newsletter to example.test",
            SENDER,
            OWNER,
            "",
            supported,
        ),
        (
            "Studio newsletter of jane.doe",
            "jane.doe@b.example",
            OWNER,
            "",
            supported,
        ),
        (
            "Studio newsletter to jane.doe",
            SENDER,
            to_jane,
            "",
            supported,
        ),
        (
            "Studio newsletter of b.example",
            SENDER,
            OWNER,
            "See b.example",
            None,
        ),
        ("Studio newsletter 4412", SENDER, OWNER, "Issue 4412", None),
    ] {
        let mail = |id, (subject, body): (&str, &str)| {
            mail_for(owner, id, sender, subject, &format!("{body} {line}"))
        };
        let answered = mail(1, SPRING);
        let vote = |next: &CanonicalInput| {
            let read = |question: &Question| vec![Some(question.seen_in(&answered))];
            vote_with_names(question, MailEvidence::Publication, (&answered, next), read)
        };
        assert_eq!(
            vote(&mail(2, SPRING_AGAIN)),
            supported,
            "{question}: {line}"
        );
        assert_eq!(vote(&mail(3, AUTUMN)), in_other_words, "{question}: {line}");
    }
}

/// A monitoring service writes the site that fails into its text. An answer about such a notice
/// covers what a lesson with the same words covers.
#[test]
fn a_notice_of_an_incident_names_the_site_in_its_text() {
    let notice = |id, (subject, body): (&str, &str)| {
        mail(id, SENDER, subject, &format!("{body} Site: b.example"))
    };
    let (answered, next) = (notice(1, LESSON), notice(2, INCIDENT));
    let read = |question: &Question| vec![Some(question.seen_in(&answered))];
    for (question, expected) in [
        (
            "Active operational incidents of b.example",
            Some((RuleDecision::Include, 0)),
        ),
        // The first word stands in no mail, the second one only in the new mail.
        ("Active payroll incidents of b.example", None),
        ("Active database incidents of b.example", None),
    ] {
        assert_eq!(
            vote_with_names(
                question,
                MailEvidence::ActiveIncident,
                (&answered, &next),
                read
            ),
            expected,
            "{question}"
        );
    }
}
