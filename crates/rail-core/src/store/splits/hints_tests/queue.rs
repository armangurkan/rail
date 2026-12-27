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
fn a_split_that_is_switched_off_is_not_asked_with_a_hint() {
    let (mut conn, mut snapshot, split) = hint_in_use();
    let id = conversation(split, false);
    mail(&mut conn, 1, id, NEWS);
    switch_off(&mut conn, &mut snapshot, split);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    let other = snapshot.definitions[1].id;
    assert!(claimed.lease.question_hashes.keys().eq([&other]));
    assert!(claimed.request.hinted.is_empty());
    assert!(claimed.lease.hints.is_empty());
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

/// The comparison of the two parts and the limit for doubts read this row later.
#[test]
fn the_row_of_an_answer_says_what_was_asked_and_when() {
    let (mut conn, snapshot, split) = hint_in_use();
    conn.execute(
        "UPDATE split_hint_uses SET form=?1",
        [HintForm::Firm.number()],
    )
    .unwrap();
    for id in [11, 12] {
        file(&mut conn, &snapshot, id, split, false);
    }
    let id = conversation(split, false);
    mail(&mut conn, 1, id, NEWS);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    assert!(reply(&mut conn, &claimed, 0.1, Some(0.2)));
    let columns = "account_id,direction,form,answered_at,sender,input_hash,question_hash";
    let (numbers, texts): ([i64; 4], [String; 3]) = conn
        .query_row(
            &format!("SELECT {columns} FROM split_hint_answers"),
            [],
            |row| {
                Ok((
                    [row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?],
                    [row.get(4)?, row.get(5)?, row.get(6)?],
                ))
            },
        )
        .unwrap();
    assert_eq!(numbers, [1, -1, HintForm::Firm.number(), NOW]);
    let lease = &claimed.lease;
    assert_eq!(texts[0], NEWS);
    assert_eq!(texts[1], lease.input_hash.as_str());
    assert_eq!(texts[2], lease.question_hashes[&split].as_str());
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

#[test]
fn a_habit_that_turned_during_the_request_makes_the_plain_answer_count() {
    let (mut conn, snapshot, split) = hint_in_use();
    let id = conversation(split, false);
    mail(&mut conn, 1, id, NEWS);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    for earlier in [11, 12] {
        file(&mut conn, &snapshot, earlier, split, false);
    }
    assert!(reply(&mut conn, &claimed, 0.1, Some(0.9)));
    assert_eq!(decides(&conn, id, split), Some(0.1));
    assert_eq!(stored(&conn, id, split), None);
}

#[test]
fn an_answer_to_a_hint_that_the_lease_did_not_ask_is_refused() {
    for (what, is_plain, split, form, answer) in [
        ("another form", false, 0, HintForm::Firm, 0.9),
        ("another split", false, 1, HintForm::Soft, 0.9),
        ("no probability", false, 0, HintForm::Soft, 1.5),
        ("the plain part", true, 0, HintForm::Soft, 0.9),
    ] {
        let (mut conn, snapshot, asked) = hint_in_use();
        mail(&mut conn, 1, conversation(asked, is_plain), NEWS);
        let claimed = ask(&mut conn, &snapshot, conversation(asked, is_plain)).unwrap();
        assert_eq!(claimed.lease.hints.keys().collect::<Vec<_>>(), [&asked]);
        reserved(write(&mut conn, |tx| {
            reserve_request(tx, &claimed.lease, DAY, NOW)
        }));
        let mut batch = answers_of(&claimed, 0.1, None);
        let split = snapshot.definitions[split].id;
        batch.hinted.insert(split, [(form, answer)].into());
        let tx = conn.transaction().unwrap();
        let refused = complete(&tx, &claimed.lease, &batch, NOW).unwrap_err();
        assert_eq!(refused, SplitStoreError::InvalidInput, "{what}");
    }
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
    let ended: (String, i64, i64) = conn
        .query_row(
            "SELECT state,decided_at,tested_at FROM split_hint_uses
             WHERE account_id=1 AND split_id=?1",
            [split.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(ended, ("model_changed".to_owned(), NOW, NOW - 50));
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

/// The hint was taken back and a new test began, while a question with the hint was on its way.
#[test]
fn an_answer_of_another_model_leaves_a_test_that_began_meanwhile() {
    let (mut conn, snapshot, split) = hint_in_use();
    let id = conversation(split, false);
    mail(&mut conn, 1, id, NEWS);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    assert_eq!(claimed.lease.hints[&split].arm, HintArm::Hint);
    conn.execute("UPDATE split_hint_uses SET state='testing'", [])
        .unwrap();
    let mut batch = answers_of(&claimed, 0.1, Some(0.9));
    batch.model = "jev-1.16.0".into();
    assert!(finish(&mut conn, &claimed, &batch));
    assert_eq!(decides(&conn, id, split), Some(0.1));
    let tests: i64 = conn
        .query_row(
            "SELECT count(*) FROM split_hint_uses WHERE state='testing'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tests, 1);
}

#[test]
fn a_withdrawn_consent_stops_the_request_before_it_leaves() {
    let (mut conn, snapshot, split) = hint_in_use();
    let id = conversation(split, false);
    mail(&mut conn, 1, id, NEWS);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    assert!(lease_is_current(&conn, &claimed.lease, NOW).unwrap());
    conn.execute("DELETE FROM split_hint_accounts", []).unwrap();
    assert!(!lease_is_current(&conn, &claimed.lease, NOW).unwrap());
    let tx = conn.transaction().unwrap();
    assert_eq!(
        reserve_request(&tx, &claimed.lease, DAY, NOW).unwrap_err(),
        SplitStoreError::StaleLease
    );
}

/// The approval for hints is an addition to the one for split sorting. New words of the first
/// one ask the person again, and until then nobody may use a hint.
#[test]
fn a_hint_also_needs_the_current_consent_for_split_sorting() {
    let (conn, _, _) = hint_in_use();
    assert!(hints::allowed(&conn, 1).unwrap());
    conn.execute(
        "UPDATE split_accounts SET consent_version=consent_version+1",
        [],
    )
    .unwrap();
    assert!(!hints::allowed(&conn, 1).unwrap());
}

/// The question of the plain part is the one of today, so it needs no approval for hints.
#[test]
fn the_plain_part_leaves_after_the_consent_was_withdrawn() {
    let (mut conn, snapshot, split) = hint_in_use();
    let id = conversation(split, true);
    mail(&mut conn, 1, id, NEWS);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    assert_eq!(claimed.lease.hints[&split].arm, HintArm::Plain);
    conn.execute("DELETE FROM split_hint_accounts", []).unwrap();
    assert!(lease_is_current(&conn, &claimed.lease, NOW).unwrap());
    assert!(reply(&mut conn, &claimed, 0.2, None));
    assert_eq!(decides(&conn, id, split), Some(0.2));
    assert_eq!(stored(&conn, id, split), None);
}

/// The open of a damaged store can leave a table out. Its mail still goes to Jev.
#[test]
fn a_store_that_lacks_a_table_of_the_hint_asks_as_today() {
    for table in [
        "split_hint_accounts",
        "split_hint_uses",
        "split_hint_tests",
        "split_hint_answers",
    ] {
        let (mut conn, snapshot, split) = hint_in_use();
        conn.execute_batch(&format!("DROP TABLE {table}")).unwrap();
        let id = conversation(split, false);
        mail(&mut conn, 1, id, NEWS);
        let claimed = ask(&mut conn, &snapshot, id).expect(table);
        assert!(claimed.request.hinted.is_empty() && claimed.lease.hints.is_empty());
        assert!(reply(&mut conn, &claimed, 0.8, None));
        assert_eq!(decides(&conn, id, split), Some(0.8), "{table}");
    }
}

/// A row belongs to the text that Jev read.
#[test]
fn an_answer_without_a_hint_removes_the_row_of_the_older_text() {
    let (mut conn, snapshot, split) = hint_in_use();
    let id = conversation(split, false);
    mail(&mut conn, 1, id, NEWS);
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    assert!(reply(&mut conn, &claimed, 0.1, Some(0.9)));
    assert!(stored(&conn, id, split).is_some());

    conn.execute(
        "UPDATE messages SET body_text='A correction.' WHERE thread_id=?1",
        [id],
    )
    .unwrap();
    look(&mut conn, id);
    conn.execute("DELETE FROM split_hint_accounts", []).unwrap();
    let claimed = ask(&mut conn, &snapshot, id).unwrap();
    assert!(claimed.lease.hints.is_empty());
    assert!(reply(&mut conn, &claimed, 0.3, None));
    assert_eq!(stored(&conn, id, split), None);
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
