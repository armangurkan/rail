//! What the window about learning and the details in Teach me tell the person.

use SplitHintState::*;
use grants::follow_switch;

use super::super::hints::consent as grants;
use super::super::hints::read::{learning, seen};
use super::doubts::{
    Store, agree_again, alert_from, asked, check, disagreement, doubted, withdraw,
};
use super::live::compared;
use super::plan::chosen;
use super::*;
use crate::ops::splits::{
    HintAnswers, HintLive, HintSeen, HintTest, JevSays, SplitHintState, SplitLearningRow,
};

/// The addresses of the accounts that the window lists.
fn listed(conn: &Connection) -> Vec<String> {
    let accounts = learning(conn).unwrap().into_iter();
    accounts.map(|account| account.account).collect()
}

/// The rows of the splits in this account.
fn rows(conn: &Connection, account: i64) -> Vec<SplitLearningRow> {
    let address = format!("owner{account}@example.test");
    let accounts = learning(conn).unwrap().into_iter();
    let mut found = accounts.filter(|found| found.account == address);
    found.next().unwrap().splits
}

/// The only row of account 1.
fn row(conn: &Connection) -> SplitLearningRow {
    let [row] = <[_; 1]>::try_from(rows(conn, 1)).unwrap();
    row
}

/// The test of six choices ended in this way. The numbers are those that `judge` writes.
fn ended(conn: &Connection, state: &str, form: Option<HintForm>) {
    conn.execute("DELETE FROM split_hint_tests", []).unwrap();
    let result = "UPDATE split_hint_uses SET state=?1,form=?2,model=?3,pairs=6,wrong_plain=4,
        wrong_soft=2,wrong_firm=1,decided_at=?4,tested_at=?4";
    let values = params![state, form.map(HintForm::number), MODEL, NOW - 40];
    assert_eq!(conn.execute(result, values).unwrap(), 1);
}

#[test]
fn a_hint_begins_with_a_yes_and_a_look_at_the_choices() {
    let (mut conn, _, _) = chosen(6);
    assert!(write(&mut conn, |tx| grants::stop(tx, 1)));
    assert_eq!(row(&conn).hint, Off);
    assert!(!learning(&conn).unwrap()[0].hints_allowed);
    write(&mut conn, |tx| grants::allow(tx, 1, true, NOW));
    assert!(learning(&conn).unwrap()[0].hints_allowed);
    assert_eq!(row(&conn).hint, Planned);
    steps(&mut conn);
    assert_eq!(row(&conn).hint, Testing { answered: 0, of: 6 });
}

/// A conversation that Jev could not answer never becomes ready, so the person does not wait
/// for it.
#[test]
fn a_running_test_tells_how_many_answers_are_ready() {
    let (mut conn, _, _) = chosen(6);
    steps(&mut conn);
    let answers = "UPDATE split_hint_tests SET state='answered',plain=0.1,soft=0.9,firm=0.9,tries=1
        WHERE thread_id IN (101,102)";
    assert_eq!(conn.execute(answers, []).unwrap(), 2);
    let failed = "UPDATE split_hint_tests SET state='failed',tries=3 WHERE thread_id=103";
    assert_eq!(conn.execute(failed, []).unwrap(), 1);
    assert_eq!(row(&conn).hint, Testing { answered: 2, of: 5 });
}

/// A test runs in both splits of account 1 and in the first split of account 2. No row tells the
/// numbers of another one.
#[test]
fn a_running_test_is_told_for_its_own_split_and_account() {
    let (mut conn, mut snapshot) = fixture();
    without_a_limit(&mut conn, &mut snapshot);
    let [first, second] = [0, 1].map(|at| snapshot.definitions[at].id);
    allow(&conn, 1);
    allow(&conn, 2);
    for (account, split, ids) in [
        (1, first, 11..=16),
        (1, second, 21..=25),
        (2, first, 31..=37),
    ] {
        for id in ids {
            asked_and_answered(&mut conn, &snapshot, (account, id, NEWS), [0.1, 0.1]);
            file(&mut conn, &snapshot, id, split, true);
        }
    }
    steps(&mut conn);
    let told = |account| -> Vec<SplitHintState> {
        let rows = rows(&conn, account).into_iter();
        rows.map(|row| row.hint).collect()
    };
    let testing = |of| Testing { answered: 0, of };
    assert_eq!(told(1), [testing(6), testing(5)]);
    assert_eq!(told(2), [testing(7), Few]);
}

#[test]
fn four_choices_and_none_are_told_as_too_few() {
    for count in [4, 0] {
        let (mut conn, _, _) = chosen(count);
        steps(&mut conn);
        assert_eq!(row(&conn).hint, Few, "{count}");
    }
}

/// The form in use has its own number. When none is in use, the better one of the two speaks for
/// the hint.
#[test]
fn every_result_is_told_with_the_numbers_of_its_test() {
    let (mut conn, _, _) = chosen(6);
    steps(&mut conn);
    let since = NOW - 40;
    let result = |wrong_with| HintTest {
        pairs: 6,
        wrong_with,
        wrong_without: 4,
    };
    let live = HintLive {
        with_corrected: 0,
        without_corrected: 0,
        answers: Some(HintAnswers {
            with: 0,
            without: 0,
        }),
    };
    for (form, wrong) in [(HintForm::Soft, 2), (HintForm::Firm, 1)] {
        let test = result(wrong);
        for (state, expected) in [
            (
                "in_use",
                InUse {
                    form,
                    since,
                    test,
                    live,
                },
            ),
            ("taken_back", TakenBack { since, test }),
            ("model_changed", ModelChanged { test }),
        ] {
            ended(&conn, state, Some(form));
            assert_eq!(row(&conn).hint, expected, "{state} {form:?}");
        }
    }
    let test = result(1);
    ended(&conn, "not_better", None);
    assert_eq!(row(&conn).hint, NotBetter { test });
    let soft = "UPDATE split_hint_uses SET wrong_soft=1,wrong_firm=2";
    assert_eq!(conn.execute(soft, []).unwrap(), 1);
    assert_eq!(row(&conn).hint, NotBetter { test });
}

/// The next look starts a new test, because the old one asked something else.
#[test]
fn a_result_about_an_earlier_question_is_not_told() {
    let (mut conn, _, _) = chosen(6);
    steps(&mut conn);
    ended(&conn, "in_use", Some(HintForm::Soft));
    let earlier = "UPDATE split_hint_uses SET question_hash='earlier'";
    assert_eq!(conn.execute(earlier, []).unwrap(), 1);
    assert_eq!(row(&conn).hint, Planned);
}

#[test]
fn an_approval_is_paused_while_choices_teach_nothing() {
    let (mut conn, _, _) = chosen(6);
    steps(&mut conn);
    ended(&conn, "in_use", Some(HintForm::Soft));
    let in_use = row(&conn).hint;
    write(&mut conn, |tx| follow_switch(tx, false));
    assert_eq!(row(&conn).hint, Paused);
    assert!(learning(&conn).unwrap()[0].hints_allowed);
    write(&mut conn, |tx| follow_switch(tx, true));
    assert_eq!(row(&conn).hint, in_use);
}

/// The person agreed to other words than those of today.
#[test]
fn an_approval_of_other_words_counts_as_none() {
    let (mut conn, _, _) = chosen(6);
    steps(&mut conn);
    let other = "UPDATE split_hint_accounts SET consent_version=consent_version+1";
    assert_eq!(conn.execute(other, []).unwrap(), 1);
    assert!(!learning(&conn).unwrap()[0].hints_allowed);
    assert_eq!(row(&conn).hint, Off);
}

#[test]
fn only_accounts_with_hosted_sorting_are_listed() {
    let (conn, _) = fixture();
    allow(&conn, 2);
    assert_eq!(
        listed(&conn),
        ["owner1@example.test", "owner2@example.test"]
    );
    let order = "UPDATE accounts SET address='a@example.test' WHERE id=2";
    assert_eq!(conn.execute(order, []).unwrap(), 1);
    assert_eq!(listed(&conn), ["a@example.test", "owner1@example.test"]);
    let other = "UPDATE split_accounts SET consent_version=consent_version+1 WHERE account_id=2";
    assert_eq!(conn.execute(other, []).unwrap(), 1);
    assert_eq!(listed(&conn), ["owner1@example.test"]);
}

/// The account stays in the list: the person can allow or stop its hints there.
#[test]
fn a_split_without_a_question_is_not_listed() {
    let (conn, snapshot) = fixture();
    let ids: Vec<_> = snapshot.definitions.iter().map(|split| split.id).collect();
    let told = |conn: &Connection| -> Vec<SplitId> {
        rows(conn, 1).iter().map(|row| row.split_id).collect()
    };
    assert_eq!(told(&conn), ids);
    let turned = "UPDATE split_definitions SET position=1-position";
    assert_eq!(conn.execute(turned, []).unwrap(), 2);
    assert_eq!(told(&conn), [ids[1], ids[0]]);
    let off = "UPDATE split_definitions SET enabled=0 WHERE id=?1";
    assert_eq!(conn.execute(off, [ids[0].to_string()]).unwrap(), 1);
    assert_eq!(told(&conn), [ids[1]]);
    let no_question = "UPDATE split_definitions SET question_hash='' WHERE id=?1";
    assert_eq!(conn.execute(no_question, [ids[1].to_string()]).unwrap(), 1);
    assert!(told(&conn).is_empty());
    assert_eq!(listed(&conn).len(), 2);
}

/// The person teaches Rail with two of three choices. The third one only files its mail.
#[test]
fn choices_and_their_examples_are_counted_for_each_split_and_account() {
    let (mut conn, snapshot) = fixture();
    let split = snapshot.definitions[0].id;
    for id in [11, 12, 13] {
        alert_from(&mut conn, id, NEWS, NOW);
    }
    mail(&mut conn, 2, 14, NEWS);
    teach(&mut conn, &snapshot, 11, split);
    teach(&mut conn, &snapshot, 12, split);
    file(&mut conn, &snapshot, 13, split, true);
    file(&mut conn, &snapshot, 14, split, true);
    let counts = |account| -> Vec<(u32, u32)> {
        let rows = rows(&conn, account);
        rows.iter().map(|row| (row.choices, row.examples)).collect()
    };
    assert_eq!(counts(1), [(3, 2), (0, 0)]);
    assert_eq!(counts(2), [(1, 0), (0, 0)]);
}

/// The person corrects two answers with the hint and one without it.
#[test]
fn corrected_answers_are_told_for_both_kinds_since_the_start_of_use() {
    let mut all = compared(6, 5);
    assert_eq!(all.choose(all.hinted[..2].to_vec(), false), "in_use");
    assert_eq!(all.choose(all.plain[..1].to_vec(), true), "in_use");
    let told = |conn: &Connection| match row(conn).hint {
        InUse { live, .. } => live,
        other => panic!("{other:?}"),
    };
    let live = |with_corrected, with| HintLive {
        with_corrected,
        without_corrected: 1,
        answers: Some(HintAnswers { with, without: 5 }),
    };
    assert_eq!(told(&all.conn), live(2, 6));
    all.change(all.hinted[0], "answered_at=1");
    assert_eq!(told(&all.conn), live(1, 5));
}

#[test]
fn without_the_tables_nothing_is_told() {
    for table in [
        "split_hint_answers",
        "split_hint_tests",
        "split_hint_uses",
        "split_hint_accounts",
        "split_trainings",
    ] {
        let (conn, _, _) = doubted();
        assert!(!learning(&conn).unwrap().is_empty());
        assert!(!seen(&conn, 20).unwrap().is_empty());
        conn.execute_batch(&format!("PRAGMA foreign_keys=OFF; DROP TABLE {table};"))
            .unwrap();
        assert!(learning(&conn).unwrap().is_empty(), "{table}");
        assert!(seen(&conn, 20).unwrap().is_empty(), "{table}");
    }
}

/// What the hint did for one conversation in the first split of account 1.
fn detail(conn: &Connection, id: i64, split: SplitId) -> HintSeen {
    let all = seen(conn, id).unwrap();
    assert_eq!(all.keys().collect::<Vec<_>>(), [&split]);
    all[&split]
}

#[test]
fn the_details_name_the_answers_of_jev_in_words() {
    let answers = [
        ([0.1, 0.9], (JevSays::Out, JevSays::In)),
        ([0.5, 0.1], (JevSays::Unsure, JevSays::Out)),
        ([0.9, 0.5], (JevSays::In, JevSays::Unsure)),
    ];
    for (answer, (without, with)) in answers {
        let (mut conn, snapshot, split) = hint_in_use();
        let id = conversation(split, false);
        asked_and_answered(&mut conn, &snapshot, (1, id, NEWS), answer);
        let expected = HintSeen {
            included: true,
            form: HintForm::Soft,
            arm: HintArm::Hint,
            with: Some(with),
            without,
            in_use: true,
            doubts_lesson: None,
        };
        let told = detail(&conn, id, split);
        assert_eq!(told, expected, "{answer:?}");
        let words = serde_json::to_string(&told).unwrap();
        assert!(!words.contains(|c: char| c.is_ascii_digit()), "{words}");
    }
}

/// One new conversation in five is asked without the hint, so there is nothing to say about it.
#[test]
fn a_plain_question_has_no_answer_with_the_hint() {
    let (mut conn, snapshot, split) = hint_in_use();
    let id = conversation(split, true);
    asked_and_answered(&mut conn, &snapshot, (1, id, NEWS), [0.1, 0.9]);
    let expected = HintSeen {
        included: true,
        form: HintForm::Soft,
        arm: HintArm::Plain,
        with: None,
        without: JevSays::Out,
        in_use: false,
        doubts_lesson: None,
    };
    assert_eq!(detail(&conn, id, split), expected);
}

/// A hint that has no effect any more is still told, because the mail was asked with it.
#[test]
fn a_hint_that_was_taken_back_is_told_as_one_without_an_effect() {
    let (mut conn, snapshot, split) = hint_in_use();
    let id = conversation(split, false);
    asked_and_answered(&mut conn, &snapshot, (1, id, NEWS), [0.1, 0.9]);
    assert!(detail(&conn, id, split).in_use);
    let ended = "UPDATE split_hint_uses SET state='taken_back'";
    assert_eq!(conn.execute(ended, []).unwrap(), 1);
    steps(&mut conn);
    assert!(!detail(&conn, id, split).in_use);
}

/// The stop deletes what Rail found out about the hint. What Jev said about this mail stays.
#[test]
fn an_answer_is_told_after_the_stop_as_one_without_an_effect() {
    let (mut conn, snapshot, split) = hint_in_use();
    let id = conversation(split, false);
    asked_and_answered(&mut conn, &snapshot, (1, id, NEWS), [0.1, 0.9]);
    let before = detail(&conn, id, split);
    assert!(before.in_use);
    assert!(write(&mut conn, |tx| grants::stop(tx, 1)));
    steps(&mut conn);
    assert_eq!(known(&conn, split), None);
    let expected = HintSeen {
        in_use: false,
        ..before
    };
    assert_eq!(detail(&conn, id, split), expected);
}

/// The sync brought a new message, and the worker did not read it yet. For this moment the details
/// tell what Jev said about the text before, because the list still names the mail.
#[test]
fn a_doubt_is_told_as_long_as_the_list_names_its_mail() {
    let (mut conn, _, split) = doubted();
    let more = "UPDATE messages SET body_text=body_text||' It works again.' WHERE thread_id=20";
    assert_eq!(conn.execute(more, []).unwrap(), 1);
    touch(&mut conn, 20);
    assert_eq!(asked(&conn), (vec![20], 1));
    assert_eq!(detail(&conn, 20, split).doubts_lesson, Some(true));
    look(&mut conn, 20);
    assert_eq!(asked(&conn), (vec![], 0));
    assert!(seen(&conn, 20).unwrap().is_empty());
}

/// The mail got a new message, the split got another question, or it is off.
#[test]
fn a_hint_about_another_text_or_question_is_not_told() {
    for change in [
        "UPDATE split_thread_state SET input_hash='newer'",
        "UPDATE split_definitions SET question_hash='newer'",
        "UPDATE split_definitions SET enabled=0",
    ] {
        let (mut conn, snapshot, split) = hint_in_use();
        let id = conversation(split, false);
        asked_and_answered(&mut conn, &snapshot, (1, id, NEWS), [0.1, 0.9]);
        assert!(detail(&conn, id, split).in_use);
        conn.execute(change, []).unwrap();
        assert!(seen(&conn, id).unwrap().is_empty(), "{change}");
    }
}

/// A form of a later Rail has words that this one does not know.
#[test]
fn a_hint_with_an_unknown_form_is_not_told() {
    let (conn, _, _) = doubted();
    assert_eq!(seen(&conn, 20).unwrap().len(), 1);
    let later = "UPDATE split_hint_answers SET form=3";
    assert_eq!(conn.execute(later, []).unwrap(), 1);
    assert!(seen(&conn, 20).unwrap().is_empty());
}

/// The value is what the lessons say. It goes with each answer, also with one that agrees with
/// them.
#[test]
fn a_doubt_is_told_until_the_person_answers_it() {
    for lesson in [true, false] {
        for answer in [true, false] {
            let (mut conn, snapshot, split) = questioned(lesson);
            let told = detail(&conn, 20, split);
            assert_eq!(told.doubts_lesson, Some(lesson));
            assert_eq!((told.arm, told.included), (HintArm::Check, !lesson));
            file(&mut conn, &snapshot, 20, split, answer);
            let told = detail(&conn, 20, split);
            assert_eq!(told.doubts_lesson, None, "{lesson} {answer}");
        }
    }
}

/// A lesson that keeps the mail out of the split stays at the mail during the doubt, so only the
/// hint can tell that the doubt has ended.
#[test]
fn a_doubt_is_told_only_while_its_hint_counts() {
    for lesson in [true, false] {
        let (mut conn, _, split) = questioned(lesson);
        withdraw(&mut conn);
        assert_eq!(detail(&conn, 20, split).doubts_lesson, None, "{lesson}");
        agree_again(&mut conn, split);
        let told = detail(&conn, 20, split);
        assert_eq!(told.doubts_lesson, Some(lesson));
    }
}

/// Two lessons decide about conversation 20, and Jev questions them.
fn questioned(lesson: bool) -> Store {
    let mut store = disagreement(lesson);
    let against = if lesson { 0.05 } else { 0.95 };
    check(&mut store, 20, NEWS, 0.5, Some(against));
    store
}
