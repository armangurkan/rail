use super::*;

#[test]
fn without_a_hint_in_use_a_claim_is_the_one_of_today() {
    let (mut conn, snapshot, split) = hint_in_use();
    let id = conversation(split, false);
    mail(&mut conn, 1, id, NEWS);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    assert!(
        claimed.lease.hints.contains_key(&split),
        "no change, so a hint"
    );
    for change in [
        "DELETE FROM split_hint_accounts",
        "UPDATE split_hint_accounts SET enabled=0",
        "UPDATE split_hint_accounts SET consent_version=consent_version+1",
        "DELETE FROM split_hint_uses",
        "UPDATE split_hint_uses SET state='few'",
        "UPDATE split_hint_uses SET state='testing'",
        "UPDATE split_hint_uses SET state='not_better'",
        "UPDATE split_hint_uses SET state='taken_back'",
        "UPDATE split_hint_uses SET question_hash='another question'",
        "DROP TABLE split_hint_answers",
        "DROP TABLE split_hint_uses",
        "DROP TABLE split_hint_accounts",
    ] {
        let (mut conn, snapshot, split) = hint_in_use();
        let id = conversation(split, false);
        mail(&mut conn, 1, id, NEWS);
        conn.execute_batch(&format!("PRAGMA foreign_keys=OFF; {change};"))
            .unwrap();
        let claimed = ask(&mut conn, &snapshot, id).expect(change);
        assert_eq!(claimed.request.questions.len(), 2, "{change}");
        assert!(claimed.request.hinted.is_empty(), "{change}");
        assert!(claimed.lease.hints.is_empty(), "{change}");
        assert_eq!(claimed.lease.purpose, LeasePurpose::Mail);
        assert!(reply(&mut conn, &claimed, 0.9, None), "{change}");
        assert_eq!(decides(&conn, id, split), Some(0.9), "{change}");
    }
}

#[test]
fn an_open_question_gets_the_hint_and_its_answer_decides() {
    let (mut conn, snapshot, split) = hint_in_use();
    let id = conversation(split, false);
    mail(&mut conn, 1, id, NEWS);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    let plain = &claimed.request.questions[&split.question_id()];
    assert_eq!(
        claimed.request.hinted,
        BTreeMap::from([(
            question_id(split, HintForm::Soft),
            with_habit(plain, HintForm::Soft, true)
        )])
    );
    assert_eq!(
        claimed.lease.hints,
        BTreeMap::from([(
            split,
            HintAsk {
                sender: NEWS.to_owned(),
                direction: RuleDecision::Include,
                form: HintForm::Soft,
                arm: HintArm::Hint,
            }
        )])
    );
    assert!(reply(&mut conn, &claimed, 0.1, Some(0.9)));
    let expected = ("hint".to_owned(), Some(0.1), Some(0.9), true);
    assert_eq!(stored(&conn, id, split), Some(expected));
    assert_eq!(decides(&conn, id, split), Some(0.9));
    // The split without a hint keeps the plain answer and gets no row.
    let other = snapshot.definitions[1].id;
    assert_eq!(decides(&conn, id, other), Some(0.1));
    assert_eq!(stored(&conn, id, other), None);
    assert!(!waits(&conn, id));
}

#[test]
fn a_habit_to_leave_the_split_says_so() {
    let (mut conn, snapshot, split) = hint_in_use();
    for id in [11, 12] {
        file(&mut conn, &snapshot, id, split, false);
    }
    let id = conversation(split, false);
    mail(&mut conn, 1, id, NEWS);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    let plain = &claimed.request.questions[&split.question_id()];
    assert_eq!(
        claimed.request.hinted.values().next(),
        Some(&with_habit(plain, HintForm::Soft, false))
    );
    assert_eq!(claimed.lease.hints[&split].direction, RuleDecision::Exclude);
}

#[test]
fn a_sender_without_a_habit_is_asked_as_today() {
    let (mut conn, snapshot, split) = hint_in_use();
    let mut ids = conversations(split, false);
    let (id, known) = (ids.next().unwrap(), ids.next().unwrap());
    mail(&mut conn, 1, id, "stranger@example.test");
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    assert!(claimed.request.hinted.is_empty() && claimed.lease.hints.is_empty());
    mail(&mut conn, 1, known, NEWS);
    let claimed = ask(&mut conn, &snapshot, known).unwrap();
    assert_eq!(claimed.lease.hints[&split].arm, HintArm::Hint);
}

#[test]
fn a_conversation_of_the_plain_part_is_recorded_without_a_hint() {
    let (mut conn, snapshot, split) = hint_in_use();
    let id = conversation(split, true);
    mail(&mut conn, 1, id, NEWS);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    assert!(claimed.request.hinted.is_empty());
    assert_eq!(claimed.lease.hints[&split].arm, HintArm::Plain);
    assert!(reply(&mut conn, &claimed, 0.2, None));
    let expected = ("plain".to_owned(), Some(0.2), None, false);
    assert_eq!(stored(&conn, id, split), Some(expected));
    assert_eq!(decides(&conn, id, split), Some(0.2));
}

#[test]
fn one_conversation_in_five_stays_plain() {
    // A change of this rule would mix the two parts of a comparison that runs.
    for (split, first, of_a_thousand) in [
        (
            "10000000-0000-4000-8000-000000000001",
            vec![2, 4, 5, 10, 18, 23, 24, 26, 28],
            197,
        ),
        (
            "10000000-0000-4000-8000-000000000002",
            vec![10, 13, 16, 20],
            209,
        ),
    ] {
        let plain: Vec<i64> = (1..=1_000).filter(|id| plain_part(*id, split)).collect();
        assert_eq!(plain.len(), of_a_thousand);
        assert_eq!(plain[..first.len()], first);
        assert!(plain[first.len()] > 30);
    }
}

/// The answer to the hint counts only for the habit that the question named.
#[test]
fn a_choice_between_the_question_and_the_answer_makes_the_plain_answer_count() {
    let (mut conn, snapshot, split) = hint_in_use();
    let id = conversation(split, false);
    mail(&mut conn, 1, id, NEWS);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    assert_eq!(claimed.lease.hints[&split].arm, HintArm::Hint);
    file(&mut conn, &snapshot, 12, split, false);
    assert!(reply(&mut conn, &claimed, 0.1, Some(0.9)));
    assert_eq!(decides(&conn, id, split), Some(0.1));
    assert_eq!(stored(&conn, id, split), None);
}

/// The provider can put another model behind the same name at any time.
#[test]
fn another_model_ends_the_use_and_the_plain_answer_decides() {
    let (mut conn, snapshot, split) = hint_in_use();
    let other = snapshot.definitions[1].id;
    put_in_use(&conn, other, HintForm::Soft);
    allow(&conn, 2);
    put_in_use_for(&conn, 2, split, HintForm::Soft);
    let mut ids = conversations(split, false);
    let (first, second) = (ids.next().unwrap(), ids.next().unwrap());
    mail(&mut conn, 1, first, NEWS);
    let claimed = ask(&mut conn, &snapshot, first).unwrap();
    assert_eq!(claimed.lease.hints.keys().collect::<Vec<_>>(), [&split]);
    let mut batch = answers_of(&claimed, 0.1, Some(0.9));
    batch.model = "jev-1.16.0".into();
    assert!(finish(&mut conn, &claimed, &batch));
    assert_eq!(decides(&conn, first, split), Some(0.1));
    assert_eq!(stored(&conn, first, split), None);
    // The answer says nothing about the hint of another split or another account.
    assert_eq!(uses(&conn), [(1, other), (2, split)]);
    mail(&mut conn, 1, second, NEWS);
    let claimed = ask(&mut conn, &snapshot, second).unwrap();
    assert!(claimed.lease.hints.is_empty());
}

/// The splits with a hint in use, with the account of each.
fn uses(conn: &Connection) -> Vec<(i64, SplitId)> {
    conn.prepare("SELECT account_id,split_id FROM split_hint_uses WHERE state='in_use' ORDER BY 1")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))
        .unwrap()
        .map(|row| row.map(|(account, split)| (account, split.parse().unwrap())))
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn a_withdrawn_consent_stops_the_request_before_it_leaves() {
    let (mut conn, snapshot, split) = hint_in_use();
    let id = conversation(split, false);
    mail(&mut conn, 1, id, NEWS);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    conn.execute("DELETE FROM split_hint_accounts", []).unwrap();
    let tx = conn.transaction().unwrap();
    assert_eq!(
        reserve_request(&tx, &claimed.lease, DAY, NOW).unwrap_err(),
        SplitStoreError::StaleLease
    );
}

#[test]
fn a_hint_that_did_not_fit_leaves_no_row() {
    let (mut conn, snapshot, split) = hint_in_use();
    let id = conversation(split, false);
    mail(&mut conn, 1, id, NEWS);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    assert_eq!(claimed.lease.hints[&split].arm, HintArm::Hint);
    assert!(reply(&mut conn, &claimed, 0.8, None));
    assert_eq!(decides(&conn, id, split), Some(0.8));
    assert_eq!(stored(&conn, id, split), None);
}
