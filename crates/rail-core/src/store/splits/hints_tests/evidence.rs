use super::*;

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
