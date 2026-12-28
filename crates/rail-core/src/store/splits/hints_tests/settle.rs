use super::*;

/// A hint in use, and this many new mails that it filed: Jev says 0.1 without it and 0.9 with it.
fn filed_with_a_hint(count: usize) -> (Connection, SplitSnapshot, SplitId, Vec<i64>) {
    let (mut conn, mut snapshot, split) = hint_in_use();
    keep_only(&mut conn, &mut snapshot, split);
    let ids: Vec<i64> = conversations(split, false).take(count).collect();
    for id in &ids {
        asked_and_answered(&mut conn, &snapshot, (1, *id, NEWS), [0.1, 0.9]);
    }
    assert_eq!(steps(&mut conn), 0, "nothing to settle yet");
    (conn, snapshot, split, ids)
}

/// The person takes another mail of this sender out of the split.
fn choose_against(
    conn: &mut Connection,
    snapshot: &SplitSnapshot,
    split: SplitId,
) -> SplitRouteResponse {
    mail(conn, 1, 13, NEWS);
    file(conn, snapshot, 13, split, false)
}

/// The person of account 1 takes the approval for hints back.
fn disagree(conn: &Connection) {
    let gone = "DELETE FROM split_hint_accounts WHERE account_id=1";
    assert_eq!(conn.execute(gone, []).unwrap(), 1);
}

/// The answer that decides about each conversation, where the conversation stands, and whether the
/// answer is the one with the hint.
fn shown(conn: &Connection, ids: &[i64], split: SplitId) -> Vec<(Option<f64>, String, bool)> {
    let kind = |id| kinds(conn, id)[&split.to_string()].clone();
    ids.iter()
        .map(|id| {
            let in_use = stored(conn, *id, split).unwrap().3;
            (decides(conn, *id, split), kind(*id), in_use)
        })
        .collect()
}

fn with_hint() -> (Option<f64>, String, bool) {
    (Some(0.9), "included".to_owned(), true)
}

fn without_hint() -> (Option<f64>, String, bool) {
    (Some(0.1), "excluded".to_owned(), false)
}

#[test]
fn a_choice_against_the_habit_brings_the_plain_answers_back() {
    let (mut conn, snapshot, split, ids) = filed_with_a_hint(2);
    assert_eq!(shown(&conn, &ids, split), [with_hint(), with_hint()]);
    choose_against(&mut conn, &snapshot, split);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(shown(&conn, &ids, split), [without_hint(), without_hint()]);
}

/// The window shows the new places at once, so each step tells it that the view changed.
#[test]
fn a_step_changes_the_revision_of_the_view() {
    let (mut conn, snapshot, split, _) = filed_with_a_hint(1);
    choose_against(&mut conn, &snapshot, split);
    let before = runtime(&conn).unwrap().view_revision;
    assert_eq!(steps(&mut conn), 1);
    assert_ne!(runtime(&conn).unwrap().view_revision, before);
}

#[test]
fn undo_of_that_choice_brings_the_answers_with_the_hint_back() {
    let (mut conn, snapshot, split, ids) = filed_with_a_hint(2);
    let choice = choose_against(&mut conn, &snapshot, split);
    assert_eq!(steps(&mut conn), 1);
    write(&mut conn, |tx| undo(tx, choice.undo_token, NOW));
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(shown(&conn, &ids, split), [with_hint(), with_hint()]);
}

/// The two earlier choices stand in the other direction now. That is a habit as well, but these
/// questions named the older one.
#[test]
fn a_habit_that_turned_brings_the_plain_answers_back() {
    let (mut conn, snapshot, split, ids) = filed_with_a_hint(2);
    for id in [11, 12] {
        file(&mut conn, &snapshot, id, split, false);
    }
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(shown(&conn, &ids, split), [without_hint(), without_hint()]);
}

/// An exception from the habit changes nothing for the other mail of this sender.
#[test]
fn a_choice_that_is_set_aside_keeps_the_answers_with_the_hint() {
    let (mut conn, snapshot, split, ids) = filed_with_a_hint(2);
    choose_against(&mut conn, &snapshot, split);
    note(&conn, 13, split, Some("set_aside"));
    assert_eq!(steps(&mut conn), 0);
    assert_eq!(shown(&conn, &ids, split), [with_hint(), with_hint()]);
    note(&conn, 13, split, None);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(shown(&conn, &ids, split), [without_hint(), without_hint()]);
}

/// In the last case the split has two choices and no result, so one more step says what is missing.
#[test]
fn the_end_of_a_hint_brings_every_plain_answer_back() {
    for (end, count) in [
        ("DELETE FROM split_hint_accounts", 1),
        ("UPDATE split_hint_accounts SET enabled=0", 1),
        (
            "UPDATE split_hint_accounts SET consent_version=consent_version+1",
            1,
        ),
        ("UPDATE split_hint_uses SET state='taken_back'", 1),
        ("UPDATE split_hint_uses SET state='model_changed'", 1),
        ("UPDATE split_hint_uses SET form=2", 1),
        ("DELETE FROM split_hint_uses", 2),
    ] {
        let (mut conn, _, split, ids) = filed_with_a_hint(2);
        assert_eq!(conn.execute(end, []).unwrap(), 1, "{end}");
        assert_eq!(steps(&mut conn), count, "{end}");
        assert_eq!(
            shown(&conn, &ids, split),
            [without_hint(), without_hint()],
            "{end}"
        );
    }
}

/// Rail asks no question for a split that is off. So its hint is not in use, and the answers with
/// this hint do not count.
#[test]
fn a_split_that_is_switched_off_gets_its_plain_answers_back() {
    let (mut conn, mut snapshot, split, ids) = filed_with_a_hint(2);
    switch_off(&mut conn, &mut snapshot, split);
    assert_eq!(steps(&mut conn), 1);
    for id in ids {
        assert_eq!(decides(&conn, id, split), Some(0.1));
        assert!(!stored(&conn, id, split).unwrap().3);
    }
}

/// The approval for hints ends with the consent for hosted sorting. The rows stay, because the
/// plain answers must come back first.
#[test]
fn the_end_of_hosted_sorting_for_an_account_ends_its_hint() {
    let (mut conn, _, split, ids) = filed_with_a_hint(2);
    conn.execute("DELETE FROM split_accounts WHERE account_id=1", [])
        .unwrap();
    assert_eq!(steps(&mut conn), 1);
    for id in ids {
        assert_eq!(decides(&conn, id, split), Some(0.1));
        assert!(!stored(&conn, id, split).unwrap().3);
    }
}

/// The new question passed its test as well. The older answers are answers to another question.
#[test]
fn a_changed_question_ends_the_hint_of_the_older_answers() {
    let (mut conn, mut snapshot, split, ids) = filed_with_a_hint(1);
    snapshot.definitions[0].question = "Is this a newsletter?".to_owned();
    snapshot.revision = ConfigRevision::from_bytes(b"another question");
    write(&mut conn, |tx| reconcile(tx, &snapshot));
    conn.execute("DELETE FROM split_hint_uses", []).unwrap();
    put_in_use(&conn, split, HintForm::Soft);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(decides(&conn, ids[0], split), Some(0.1));
    assert!(!stored(&conn, ids[0], split).unwrap().3);
}

/// No request can leave, but the person can still end the hint.
#[test]
fn a_refused_key_does_not_keep_a_hint() {
    let (mut conn, _, split, ids) = filed_with_a_hint(1);
    let refused = "UPDATE split_runtime SET dispatch_pause='auth_failed'";
    conn.execute(refused, []).unwrap();
    disagree(&conn);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(shown(&conn, &ids, split), [without_hint()]);
}

#[test]
fn another_account_keeps_its_answers() {
    let (mut conn, snapshot, split, ids) = filed_with_a_hint(1);
    allow(&conn, 2);
    put_in_use_for(&conn, 2, split, HintForm::Soft);
    for id in [31, 32] {
        mail(&mut conn, 2, id, NEWS);
        file(&mut conn, &snapshot, id, split, true);
    }
    let other = conversations(split, false).nth(1).unwrap();
    asked_and_answered(&mut conn, &snapshot, (2, other, NEWS), [0.1, 0.9]);
    disagree(&conn);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(
        shown(&conn, &[ids[0], other], split),
        [without_hint(), with_hint()]
    );
}

/// One write takes at most 8 conversations, so no other write waits long.
#[test]
fn a_group_of_seventy_needs_nine_steps() {
    let (mut conn, _, split, ids) = filed_with_a_hint(70);
    disagree(&conn);
    let left = |conn: &Connection| -> i64 {
        conn.query_row(
            "SELECT count(*) FROM split_hint_answers WHERE in_use=1",
            [],
            |row| row.get(0),
        )
        .unwrap()
    };
    for expected in [62, 54, 46, 38, 30, 22, 14, 6, 0] {
        assert!(needs_step(&conn, NOW).unwrap());
        assert!(write(&mut conn, |tx| step(tx, NOW)));
        assert_eq!(left(&conn), expected);
    }
    assert!(!needs_step(&conn, NOW).unwrap());
    assert_eq!(shown(&conn, &ids, split), vec![without_hint(); 70]);
}

/// An older Rail answered this mail in between, for a newer text or a newer question. It does not
/// know the rows of the hint.
#[test]
fn an_answer_for_another_text_or_question_is_not_replaced() {
    for newer in ["input_hash='newer'", "question_hash='newer'"] {
        let (mut conn, _, split, ids) = filed_with_a_hint(1);
        let answer = format!("UPDATE split_predictions SET {newer},probability=0.5");
        conn.execute(&format!("{answer} WHERE thread_id=?1"), [ids[0]])
            .unwrap();
        disagree(&conn);
        assert_eq!(steps(&mut conn), 1);
        assert_eq!(decides(&conn, ids[0], split), Some(0.5), "{newer}");
        assert!(!stored(&conn, ids[0], split).unwrap().3, "{newer}");
    }
}

/// Both answers stand in the row, so nothing goes to Jev.
#[test]
fn settling_asks_jev_nothing() {
    let (mut conn, snapshot, _, ids) = filed_with_a_hint(2);
    disagree(&conn);
    assert_eq!(steps(&mut conn), 1);
    for id in ids {
        assert!(!waits(&conn, id));
        assert!(ask(&mut conn, &snapshot, id).is_none());
    }
}

#[test]
fn a_settled_store_is_left_alone() {
    let (mut conn, _, _, _) = filed_with_a_hint(2);
    disagree(&conn);
    assert_eq!(steps(&mut conn), 1);
    let before = dump(&conn);
    assert_eq!(steps(&mut conn), 0);
    assert!(before == dump(&conn), "a step without work wrote something");
}

/// An older Rail made this store, or took the tables out.
#[test]
fn a_store_without_the_tables_has_no_step() {
    let (mut conn, _) = fixture();
    allow(&conn, 1);
    assert!(needs_step(&conn, NOW).unwrap());
    conn.execute_batch(
        "DROP TABLE split_hint_answers; DROP TABLE split_hint_tests;
         DROP TABLE split_hint_uses; DROP TABLE split_hint_accounts;",
    )
    .unwrap();
    assert_eq!(steps(&mut conn), 0);
}
