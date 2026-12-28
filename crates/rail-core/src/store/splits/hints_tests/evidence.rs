use super::*;
use crate::ops::splits::{
    SplitTeachAction, SplitTeachBulkApplyRequest, SplitTeachBulkItem, SplitTeachBulkReadRequest,
    SplitTeachProposal,
};

/// What the earlier mail of this sender says about conversation 10.
fn direction(conn: &Connection, split: SplitId, sender: &str) -> Option<bool> {
    let split = split.to_string();
    tally(conn, 1, &split, sender, Some(10))
        .unwrap()
        .direction()
}

fn counted(conn: &Connection, split: SplitId, without: Option<i64>) -> (i64, i64) {
    let found = tally(conn, 1, &split.to_string(), NEWS, without).unwrap();
    (found.included, found.excluded)
}

/// Mail 10 to 13 of one sender. The person has filed nothing yet.
fn newsletters() -> (Connection, SplitSnapshot, SplitId) {
    let (mut conn, snapshot) = fixture();
    for id in 10..=13 {
        mail(&mut conn, 1, id, NEWS);
    }
    let split = snapshot.definitions[0].id;
    (conn, snapshot, split)
}

#[test]
fn two_choices_for_the_sender_in_one_direction_give_a_hint() {
    for included in [true, false] {
        let (mut conn, snapshot, split) = newsletters();
        file(&mut conn, &snapshot, 11, split, included);
        assert_eq!(direction(&conn, split, NEWS), None, "one choice");
        file(&mut conn, &snapshot, 12, split, included);
        assert_eq!(direction(&conn, split, NEWS), Some(included));
        assert_eq!(direction(&conn, split, "other@example.test"), None);
    }
}

#[test]
fn choices_in_two_directions_give_no_hint() {
    let (mut conn, snapshot, split) = newsletters();
    file(&mut conn, &snapshot, 11, split, true);
    file(&mut conn, &snapshot, 12, split, true);
    file(&mut conn, &snapshot, 13, split, false);
    assert_eq!(counted(&conn, split, None), (2, 1));
    assert_eq!(direction(&conn, split, NEWS), None);
}

#[test]
fn the_conversation_itself_does_not_count() {
    let (mut conn, snapshot, split) = newsletters();
    file(&mut conn, &snapshot, 10, split, true);
    file(&mut conn, &snapshot, 11, split, true);
    assert_eq!(counted(&conn, split, None), (2, 0));
    assert_eq!(counted(&conn, split, Some(10)), (1, 0));
    assert_eq!(direction(&conn, split, NEWS), None);
}

#[test]
fn a_choice_that_is_an_exception_or_was_forgotten_does_not_count() {
    for reason in ["set_aside", "forgotten"] {
        let (mut conn, snapshot, split) = newsletters();
        for id in 11..=13 {
            file(&mut conn, &snapshot, id, split, true);
            note(&conn, id, split, None);
        }
        assert_eq!(
            counted(&conn, split, None),
            (3, 0),
            "a plain note changes nothing"
        );
        note(&conn, 12, split, Some(reason));
        assert_eq!(counted(&conn, split, None), (2, 0), "{reason}");
        note(&conn, 13, split, Some(reason));
        assert_eq!(direction(&conn, split, NEWS), None, "{reason}");
        // The mark belongs to the choice that stood then. A new choice counts.
        file(&mut conn, &snapshot, 13, split, false);
        assert_eq!(counted(&conn, split, None), (1, 1), "{reason}");
    }
}

#[test]
fn a_choice_that_was_undone_does_not_count() {
    let (mut conn, snapshot, split) = newsletters();
    file(&mut conn, &snapshot, 11, split, true);
    let filed = file(&mut conn, &snapshot, 12, split, true);
    assert_eq!(counted(&conn, split, None), (2, 0));
    write(&mut conn, |tx| undo(tx, filed.undo_token, NOW + 1));
    assert_eq!(counted(&conn, split, None), (1, 0));
}

#[test]
fn choices_of_another_account_or_split_do_not_count() {
    let (mut conn, snapshot, split) = newsletters();
    let other = snapshot.definitions[1].id;
    for id in 20..=21 {
        mail(&mut conn, 2, id, NEWS);
        file(&mut conn, &snapshot, id, split, true);
    }
    for id in 11..=12 {
        file(&mut conn, &snapshot, id, other, true);
    }
    assert_eq!(counted(&conn, split, None), (0, 0));
    assert_eq!(direction(&conn, split, NEWS), None);
    assert_eq!(direction(&conn, other, NEWS), Some(true));
}

/// A rule for a sender or a domain files the mail alone. It is no choice about one mail.
#[test]
fn a_rule_for_the_sender_does_not_count() {
    let (mut conn, snapshot, split) = newsletters();
    file(&mut conn, &snapshot, 11, split, true);
    let mut change = change(&conn, &snapshot, 12, split, true);
    for scope in [SplitScope::Sender, SplitScope::Domain] {
        change.scope = scope;
        change.expected_rules_revision = runtime(&conn).unwrap().rules_revision;
        write(&mut conn, |tx| route(tx, &change, NOW));
    }
    assert_eq!(counted(&conn, split, None), (1, 0));
}

/// The look over a whole split counts like the question about one mail.
#[test]
fn every_sender_of_a_split_has_the_count_of_its_own_look() {
    const SHOP: &str = "shop@example.test";
    let (mut conn, snapshot, split) = newsletters();
    let other = snapshot.definitions[1].id;
    for id in 20..=22 {
        mail(&mut conn, 1, id, SHOP);
    }
    mail(&mut conn, 1, 30, "bank@example.test");
    mail(&mut conn, 2, 40, NEWS);
    let choices = [
        (11, split, true),
        (12, split, true),
        (13, split, false),
        (20, split, false),
        (21, split, true),
        (22, split, false),
        (30, other, true),
        (40, split, true),
    ];
    for (id, of, included) in choices {
        file(&mut conn, &snapshot, id, of, included);
    }
    note(&conn, 21, split, Some("set_aside"));
    let split = split.to_string();
    let found = tallies(&conn, 1, &split).unwrap();
    let numbers: Vec<_> = found
        .iter()
        .map(|(sender, tally)| (sender.as_str(), tally.included, tally.excluded))
        .collect();
    assert_eq!(numbers, [(NEWS, 2, 1), (SHOP, 0, 2)]);
    for (sender, all) in &found {
        let one = tally(&conn, 1, &split, sender, None).unwrap();
        assert_eq!(
            (one.included, one.excluded),
            (all.included, all.excluded),
            "{sender}"
        );
    }
}

/// Like `choices_in_two_directions_give_no_hint`, the other way round.
#[test]
fn one_choice_for_the_split_ends_a_habit_against_it() {
    let (mut conn, snapshot, split) = newsletters();
    file(&mut conn, &snapshot, 11, split, true);
    file(&mut conn, &snapshot, 12, split, false);
    file(&mut conn, &snapshot, 13, split, false);
    assert_eq!(counted(&conn, split, None), (1, 2));
    assert_eq!(direction(&conn, split, NEWS), None);
}

/// One action moves two mails from one split to another. A mark belongs to one of its four choices.
#[test]
fn a_mark_takes_out_one_choice_of_an_action() {
    let (mut conn, snapshot, split) = newsletters();
    let other = snapshot.definitions[1].id;
    let mut moved = change(&conn, &snapshot, 11, other, true);
    moved.source_split_id = Some(split);
    moved.threads.push(thread_ref(&conn, 12).unwrap().unwrap());
    write(&mut conn, |tx| route(tx, &moved, NOW));
    assert_eq!(counted(&conn, split, None), (0, 2));
    assert_eq!(counted(&conn, other, None), (2, 0));
    note(&conn, 11, split, Some("set_aside"));
    assert_eq!(counted(&conn, split, None), (0, 1));
    assert_eq!(counted(&conn, other, None), (2, 0));
}

/// One answer in Teach me can file several mails, and then all its choices have one revision. A
/// mark still belongs to one mail.
#[test]
fn a_mark_takes_out_one_mail_of_an_answer_about_several() {
    let (mut conn, snapshot, split) = newsletters();
    let threads = [11, 12, 13].map(|id| thread_ref(&conn, id).unwrap().unwrap());
    let shown = SplitTeachBulkReadRequest {
        threads: threads.to_vec(),
        split_id: split,
        expected_revision: snapshot.revision.clone(),
    };
    let shown = teach_bulk_read(&conn, &shown).unwrap();
    let is_answered = |shown: &SplitTeachProposal| shown.action != SplitTeachAction::Abstain;
    let answer = SplitTeachBulkApplyRequest {
        split_id: split,
        decision: RuleDecision::Include,
        expected_revision: shown.revision,
        expected_rules_revision: shown.rules_revision,
        expected_epoch: shown.epoch,
        items: shown
            .rows
            .into_iter()
            .map(|row| SplitTeachBulkItem {
                thread: row.thread,
                review_token: row.review_token,
                proposal: row.proposal.filter(is_answered),
            })
            .collect(),
    };
    let proof = prepare_bulk_feedback(&conn, &answer).unwrap();
    write(&mut conn, |tx| {
        rules::teach_bulk_apply(tx, &answer, &proof, NOW)
    });
    let revisions = "SELECT count(DISTINCT revision) FROM split_rules";
    let revisions: i64 = conn.query_row(revisions, [], |row| row.get(0)).unwrap();
    assert_eq!((revisions, counted(&conn, split, None)), (1, (3, 0)));
    note(&conn, 11, split, Some("set_aside"));
    assert_eq!(counted(&conn, split, None), (2, 0));
}

/// A mail can come with a broken header. The person can file it, and it shows no habit.
#[test]
fn mail_without_a_sender_shows_no_habit() {
    let (mut conn, snapshot, split) = newsletters();
    seed(&conn, 1, 50);
    conn.execute("UPDATE messages SET from_json='[]' WHERE thread_id=50", [])
        .unwrap();
    look(&mut conn, 50);
    let sender = "SELECT anchor_sender IS NULL FROM split_thread_state WHERE thread_id=50";
    assert!(
        conn.query_row(sender, [], |row| row.get::<_, bool>(0))
            .unwrap()
    );
    for id in [11, 12, 50] {
        file(&mut conn, &snapshot, id, split, true);
    }
    let found = tallies(&conn, 1, &split.to_string()).unwrap();
    let numbers: Vec<_> = found
        .iter()
        .map(|(sender, tally)| (sender.as_str(), tally.included, tally.excluded))
        .collect();
    assert_eq!(numbers, [(NEWS, 2, 0)]);
}
