use super::super::hints::consent as grants;
use super::*;

const BANK: &str = "bank@example.test";
const SHOP: &str = "shop@example.test";

/// Rail starts a test of the same question by itself at most once in this time.
const REST: i64 = 24 * 60 * 60;

/// A mail of this sender came, Jev answered, and the person filed it at this time.
fn choice(
    conn: &mut Connection,
    snapshot: &SplitSnapshot,
    (id, sender): (i64, &str),
    included: bool,
    at: i64,
) {
    asked_and_answered(conn, snapshot, (1, id, sender), [0.1, 0.1]);
    let filed = change(conn, snapshot, id, snapshot.definitions[0].id, included);
    write(conn, |tx| route(tx, &filed, at));
}

/// Account 1 agreed to hints, and the person put this many mails of `NEWS` into the only split.
pub(super) fn chosen(count: i64) -> (Connection, SplitSnapshot, SplitId) {
    let (mut conn, mut snapshot) = fixture();
    let split = snapshot.definitions[0].id;
    keep_only(&mut conn, &mut snapshot, split);
    allow(&conn, 1);
    more(&mut conn, &snapshot, 101..=100 + count);
    (conn, snapshot, split)
}

fn more(conn: &mut Connection, snapshot: &SplitSnapshot, ids: impl Iterator<Item = i64>) {
    for id in ids {
        choice(conn, snapshot, (id, NEWS), true, NOW - 5_000 + id);
    }
}

/// The conversations of the test: what the hint says, and what the person chose.
fn tested(conn: &Connection, split: SplitId) -> BTreeMap<i64, (i64, i64)> {
    conn.prepare("SELECT thread_id,direction,choice FROM split_hint_tests WHERE split_id=?1")
        .unwrap()
        .query_map([split.to_string()], |row| {
            Ok((row.get(0)?, (row.get(1)?, row.get(2)?)))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn numbers(conn: &Connection, split: SplitId) -> Vec<i64> {
    tested(conn, split).into_keys().collect()
}

/// What Rail knows about a split whose test did not end yet.
fn begun(state: &str, choices: i64) -> Option<(String, Option<i64>, i64, [i64; 4])> {
    Some((state.to_owned(), None, choices, [0; 4]))
}

/// The test of the split ended at this time, and this state followed.
fn end_with(conn: &Connection, state: &str, at: i64) {
    let ended = "UPDATE split_hint_uses SET state=?1,decided_at=?2,tested_at=?2
                 WHERE state='testing'";
    assert_eq!(conn.execute(ended, params![state, at]).unwrap(), 1);
    conn.execute("DELETE FROM split_hint_tests", []).unwrap();
}

#[test]
fn the_newest_choice_of_each_sender_comes_first() {
    let (mut conn, snapshot, split) = chosen(18);
    // Two senders with older and fewer choices.
    for (first, sender) in [(20, BANK), (30, SHOP)] {
        for id in first..first + 3 {
            choice(&mut conn, &snapshot, (id, sender), true, NOW - 9_000 + id);
        }
    }
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split), begun("testing", 24));
    let expected: Vec<i64> = (20..23).chain(30..33).chain(105..=118).collect();
    assert_eq!(numbers(&conn, split), expected);
    let rows = tested(&conn, split);
    assert!(rows.values().all(|row| *row == (1, 1)));
}

#[test]
fn one_sender_alone_fills_the_test() {
    let (mut conn, _, split) = chosen(22);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(numbers(&conn, split), (103..=122).collect::<Vec<_>>());
}

#[test]
fn a_habit_to_leave_the_split_is_tested_as_one() {
    let (mut conn, snapshot, split) = chosen(0);
    for id in 101..=105 {
        choice(&mut conn, &snapshot, (id, NEWS), false, NOW);
    }
    assert_eq!(steps(&mut conn), 1);
    let rows = tested(&conn, split);
    assert_eq!(rows.len(), 5);
    assert!(rows.values().all(|row| *row == (-1, -1)));
}

/// The test must hold the mail for which the habit is wrong. Else every hint would pass it.
#[test]
fn a_choice_that_was_set_aside_or_forgotten_is_tested() {
    for reason in ["set_aside", "forgotten"] {
        let (mut conn, snapshot, split) = chosen(5);
        choice(&mut conn, &snapshot, (50, NEWS), false, NOW - 100);
        note(&conn, 50, split, Some(reason));
        assert_eq!(steps(&mut conn), 1);
        let rows = tested(&conn, split);
        assert_eq!(rows.get(&50), Some(&(1, -1)), "{reason}");
        assert_eq!(rows.len(), 6, "{reason}");
    }
}

/// Without a mark this choice speaks against the habit of the other five.
#[test]
fn a_choice_against_the_others_leaves_too_little_to_test() {
    let (mut conn, snapshot, split) = chosen(5);
    choice(&mut conn, &snapshot, (50, NEWS), false, NOW - 100);
    note(&conn, 50, split, None);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split), begun("few", 6));
    assert!(numbers(&conn, split).is_empty());
}

#[test]
fn the_direction_leaves_the_choice_itself_out() {
    let (mut conn, snapshot, split) = chosen(5);
    // Two choices for this sender: without the tested one, only one is left.
    for id in [20, 21] {
        choice(&mut conn, &snapshot, (id, SHOP), true, NOW);
    }
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(numbers(&conn, split), (101..=105).collect::<Vec<_>>());
}

#[test]
fn mail_that_jev_never_got_is_not_tested() {
    let (mut conn, snapshot, split) = chosen(5);
    // The person filed this mail before Jev saw it. It still shows the habit.
    mail(&mut conn, 1, 50, NEWS);
    file(&mut conn, &snapshot, 50, split, true);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split), begun("testing", 6));
    assert_eq!(numbers(&conn, split), (101..=105).collect::<Vec<_>>());
}

/// A rule for a sender is no choice about one mail.
#[test]
fn only_choices_about_one_mail_are_counted_and_tested() {
    let (mut conn, snapshot, split) = chosen(4);
    asked_and_answered(&mut conn, &snapshot, (1, 50, NEWS), [0.1, 0.1]);
    let mut rule = change(&conn, &snapshot, 50, split, true);
    rule.scope = SplitScope::Sender;
    write(&mut conn, |tx| route(tx, &rule, NOW));
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split), begun("few", 4));
    // An older choice that the person took back is none either.
    let filed = file(&mut conn, &snapshot, 50, split, true);
    write(&mut conn, |tx| undo(tx, filed.undo_token, NOW));
    assert_eq!(steps(&mut conn), 0);
}

#[test]
fn only_an_allowed_account_and_a_split_with_a_question_get_a_test() {
    let (mut conn, _, split) = chosen(6);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split), begun("testing", 6));
    for change in [
        "DELETE FROM split_hint_accounts",
        "UPDATE split_hint_accounts SET enabled=0",
        "UPDATE split_hint_accounts SET consent_version=consent_version+1",
        "UPDATE split_definitions SET enabled=0",
        "UPDATE split_definitions SET question_hash=''",
        "UPDATE split_runtime SET enabled=0",
        "UPDATE split_runtime SET ready=0",
    ] {
        let (mut conn, _, split) = chosen(6);
        conn.execute(change, []).unwrap();
        assert_eq!(steps(&mut conn), 0, "{change}");
        assert_eq!(known(&conn, split), None, "{change}");
    }
}

/// Account 2 has a hint in use for the same split. Its result and its choices belong to no test of
/// account 1.
#[test]
fn a_test_is_about_one_account() {
    let (mut conn, snapshot, split) = chosen(5);
    allow(&conn, 2);
    for id in [201, 202] {
        asked_and_answered(&mut conn, &snapshot, (2, id, NEWS), [0.1, 0.1]);
        file(&mut conn, &snapshot, id, split, true);
    }
    put_in_use_for(&conn, 2, split, HintForm::Soft);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split), begun("testing", 5));
    assert_eq!(numbers(&conn, split), (101..=105).collect::<Vec<_>>());
    let results: Vec<(i64, String, i64)> = conn
        .prepare("SELECT account_id,state,decided_at FROM split_hint_uses ORDER BY account_id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let expected = [
        (1, "testing".to_owned(), NOW),
        (2, "in_use".to_owned(), NOW - 50),
    ];
    assert_eq!(results, expected);
}

/// The person filed mail of one sender into both splits.
#[test]
fn a_test_is_about_one_split() {
    let (mut conn, mut snapshot) = fixture();
    without_a_limit(&mut conn, &mut snapshot);
    allow(&conn, 1);
    let splits = [0, 1].map(|index| snapshot.definitions[index].id);
    for (split, first) in splits.into_iter().zip([101, 201]) {
        for id in first..first + 5 {
            asked_and_answered(&mut conn, &snapshot, (1, id, NEWS), [0.1, 0.1]);
            file(&mut conn, &snapshot, id, split, true);
        }
    }
    assert_eq!(steps(&mut conn), 2);
    for (split, first) in splits.into_iter().zip([101, 201]) {
        assert_eq!(known(&conn, split), begun("testing", 5));
        assert_eq!(
            numbers(&conn, split),
            (first..first + 5).collect::<Vec<_>>()
        );
    }
}

/// No hint can say anything about this mail. It is still a choice of the person.
#[test]
fn mail_without_a_sender_is_counted_and_not_tested() {
    let (mut conn, snapshot, split) = chosen(5);
    seed(&conn, 1, 50);
    conn.execute("UPDATE messages SET from_json='[]' WHERE thread_id=50", [])
        .unwrap();
    look(&mut conn, 50);
    let claimed = ask(&mut conn, &snapshot, 50).unwrap();
    assert!(reply(&mut conn, &claimed, 0.1, None));
    file(&mut conn, &snapshot, 50, split, true);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split), begun("testing", 6));
    assert_eq!(numbers(&conn, split), (101..=105).collect::<Vec<_>>());
}

/// The answers about new mail judge a hint in use, and a test would send older mail again.
#[test]
fn more_choices_start_no_new_test_of_a_hint_in_use() {
    let (mut conn, snapshot, split) = chosen(5);
    put_in_use(&conn, split, HintForm::Soft);
    for id in 106..=125 {
        asked_and_answered(&mut conn, &snapshot, (1, id, NEWS), [0.9, 0.9]);
        file(&mut conn, &snapshot, id, split, true);
    }
    assert_eq!(steps_at(&mut conn, NOW + REST), 0);
    let expected = ("in_use".to_owned(), Some(1), 5, [0; 4]);
    assert_eq!(known(&conn, split), Some(expected));
}

#[test]
fn four_choices_are_too_few_and_a_fifth_starts_the_test() {
    let (mut conn, snapshot, split) = chosen(4);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split), begun("few", 4));
    assert!(numbers(&conn, split).is_empty());
    assert_eq!(steps(&mut conn), 0);
    more(&mut conn, &snapshot, 105..=105);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split), begun("testing", 5));
    assert_eq!(numbers(&conn, split).len(), 5);
}

/// So the window can say what is missing.
#[test]
fn a_split_without_a_choice_has_too_few() {
    let (mut conn, _, split) = chosen(0);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split), begun("few", 0));
}

#[test]
fn ten_more_choices_start_a_new_test_after_not_better_and_nine_do_not() {
    let (mut conn, snapshot, split) = chosen(6);
    assert_eq!(steps(&mut conn), 1);
    end_with(&conn, "not_better", NOW - REST);
    more(&mut conn, &snapshot, 107..=115);
    assert_eq!(steps(&mut conn), 0);
    assert_eq!(known(&conn, split), begun("not_better", 6));
    more(&mut conn, &snapshot, 116..=116);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split), begun("testing", 16));
}

#[test]
fn a_taken_back_hint_stays_so_after_twenty_more_choices() {
    let (mut conn, snapshot, split) = chosen(6);
    assert_eq!(steps(&mut conn), 1);
    end_with(&conn, "taken_back", NOW - REST);
    more(&mut conn, &snapshot, 107..=126);
    assert_eq!(steps(&mut conn), 0);
    assert_eq!(known(&conn, split), begun("taken_back", 6));
}

/// Each test sends its conversations again. So none of these causes starts one right after
/// another.
#[test]
fn the_next_test_of_the_same_question_waits_a_day() {
    for (state, more_choices) in [("few", 1), ("not_better", 10), ("model_changed", 0)] {
        let (mut conn, snapshot, split) = chosen(6);
        assert_eq!(steps(&mut conn), 1);
        end_with(&conn, state, NOW);
        let choices = 6 + more_choices;
        more(&mut conn, &snapshot, 107..=100 + choices);
        assert_eq!(steps_at(&mut conn, NOW + REST - 1), 0, "{state}");
        assert_eq!(known(&conn, split), begun(state, 6), "{state}");
        assert_eq!(steps_at(&mut conn, NOW + REST), 1, "{state}");
        assert_eq!(known(&conn, split), begun("testing", choices), "{state}");
    }
}

/// A second yes keeps what Rail knows, so it starts no test. A stop forgets it, and the next yes
/// starts like the first one.
#[test]
fn only_a_yes_after_a_stop_starts_a_test_inside_the_day() {
    let (mut conn, _, split) = chosen(6);
    assert_eq!(steps(&mut conn), 1);
    end_with(&conn, "not_better", NOW);
    let later = NOW + 60;
    write(&mut conn, |tx| grants::allow(tx, 1, true, later));
    assert_eq!(steps_at(&mut conn, later), 0);
    assert_eq!(known(&conn, split), begun("not_better", 6));

    assert!(write(&mut conn, |tx| grants::stop(tx, 1)));
    write(&mut conn, |tx| grants::allow(tx, 1, true, later));
    assert_eq!(steps_at(&mut conn, later), 1);
    assert_eq!(known(&conn, split), begun("testing", 6));
}

/// The provider answers with one of two models in turn. Then no result holds for long, but Rail
/// does not send the conversations of the test again and again.
#[test]
fn two_models_in_turn_get_one_test_a_day() {
    let (mut conn, snapshot, split) = chosen(6);
    assert_eq!(steps(&mut conn), 1);
    for _ in 101..=106 {
        lane_ends::answer_as(&mut conn, "jev-1.16.0");
    }
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split).unwrap().0, "in_use");
    let new = conversations(split, false).find(|id| *id > 200).unwrap();
    mail(&mut conn, 1, new, NEWS);
    let claimed = ask(&mut conn, &snapshot, new).unwrap();
    assert!(claimed.lease.hints.contains_key(&split));
    assert!(reply(&mut conn, &claimed, 0.1, Some(0.9)));
    assert_eq!(steps_at(&mut conn, NOW + REST - 1), 0);
    assert_eq!(known(&conn, split).unwrap().0, "model_changed");
    assert_eq!(steps_at(&mut conn, NOW + REST), 1);
    assert_eq!(known(&conn, split), begun("testing", 6));
}

/// The clock of the computer was wrong when the test ended. That must not hold the next one for
/// years.
#[test]
fn a_test_that_ended_in_the_future_holds_no_other() {
    let (mut conn, _, split) = chosen(6);
    assert_eq!(steps(&mut conn), 1);
    end_with(&conn, "model_changed", NOW + 1);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split), begun("testing", 6));
}

/// Too few choices are no test. So the next choice does not wait.
#[test]
fn a_look_that_found_too_few_choices_holds_no_test() {
    let (mut conn, snapshot, split) = chosen(3);
    for count in [3, 4] {
        assert_eq!(steps(&mut conn), 1);
        assert_eq!(known(&conn, split), begun("few", count));
        more(&mut conn, &snapshot, 101 + count..=101 + count);
    }
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split), begun("testing", 5));
}

/// The question changes when its test has all answers, or later.
fn older_question(state: &str) -> (Connection, SplitId) {
    let (mut conn, _, split) = chosen(6);
    steps(&mut conn);
    let form = (state == "in_use").then_some(1);
    conn.execute(
        "UPDATE split_hint_uses SET state=?1,form=?2,model=?3,question_hash='older',pairs=6,
            wrong_plain=3,wrong_soft=2,wrong_firm=1,tested_at=?4",
        params![state, form, MODEL, NOW],
    )
    .unwrap();
    let answers =
        "UPDATE split_hint_tests SET state='answered',plain=0.1,soft=0.1,firm=0.1,tries=1";
    assert_eq!(conn.execute(answers, []).unwrap(), 6);
    (conn, split)
}

/// The rows of the older test go: they would count in the new one, or hold it back. The new
/// question also does not wait for the day of the older one.
#[test]
fn a_changed_question_starts_a_new_test_in_every_state() {
    const STATES: [&str; 6] = [
        "few",
        "testing",
        "in_use",
        "not_better",
        "taken_back",
        "model_changed",
    ];
    for state in STATES {
        let (mut conn, split) = older_question(state);
        assert_eq!(steps(&mut conn), 1, "{state}");
        assert_eq!(known(&conn, split), begun("testing", 6), "{state}");
        let [open, older]: [i64; 2] = [
            "SELECT count(*) FROM split_hint_tests
             WHERE state='waiting' AND plain IS NULL AND soft IS NULL AND firm IS NULL AND tries=0",
            "SELECT count(model)+count(tested_at) FROM split_hint_uses",
        ]
        .map(|sql| conn.query_row(sql, [], |row| row.get(0)).unwrap());
        assert_eq!((open, older), (6, 0), "{state}");
        assert_eq!(numbers(&conn, split).len(), 6, "{state}");
    }
}

#[test]
fn a_changed_question_with_too_few_choices_leaves_no_older_row() {
    let (mut conn, split) = older_question("testing");
    let gone = "DELETE FROM split_rules WHERE thread_id IN (101,102)";
    assert_eq!(conn.execute(gone, []).unwrap(), 2);
    // One step for the choices that are gone, and one for the new question.
    assert_eq!(steps(&mut conn), 2);
    assert_eq!(known(&conn, split), begun("few", 4));
    assert!(numbers(&conn, split).is_empty());
}

/// The person takes one choice back and makes another one. Their number is the old one again, and
/// now they can start a test.
#[test]
fn a_split_that_lost_a_choice_is_looked_at_again() {
    let (mut conn, snapshot, split) = chosen(4);
    // One choice about mail of this sender shows no habit, so four of the five can be tested.
    asked_and_answered(&mut conn, &snapshot, (1, 50, SHOP), [0.1, 0.1]);
    let filed = file(&mut conn, &snapshot, 50, split, true);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split), begun("few", 5));
    write(&mut conn, |tx| undo(tx, filed.undo_token, NOW));
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split), begun("few", 4));
    more(&mut conn, &snapshot, 105..=105);
    assert_eq!(steps(&mut conn), 1);
    assert_eq!(known(&conn, split), begun("testing", 5));
}
