//! Hints next to each other: one split in two accounts, or two splits of one account. What happens
//! to one of them changes nothing for the other.

use super::super::hints::consent as grants;
use super::*;

/// The person of this account puts two mails of `NEWS` into the split, and the hint passes its
/// test.
fn one_more_hint(
    conn: &mut Connection,
    snapshot: &SplitSnapshot,
    (account, split): (i64, SplitId),
    ids: [i64; 2],
) {
    for id in ids {
        mail(conn, account, id, NEWS);
        file(conn, snapshot, id, split, true);
    }
    put_in_use_for(conn, account, split, HintForm::Soft);
}

/// Accounts 1 and 2 have a hint in use for the first split, the only one with a question.
fn two_accounts() -> (Connection, SplitSnapshot, SplitId) {
    let (mut conn, mut snapshot, split) = hint_in_use();
    keep_only(&mut conn, &mut snapshot, split);
    allow(&conn, 2);
    one_more_hint(&mut conn, &snapshot, (2, split), [21, 22]);
    (conn, snapshot, split)
}

/// Both splits of account 1 have a hint in use.
fn two_splits(have_one_question: bool) -> (Connection, SplitSnapshot, [SplitId; 2]) {
    let (mut conn, mut snapshot, first) = hint_in_use();
    if have_one_question {
        snapshot.definitions[1].question = snapshot.definitions[0].question.clone();
    }
    without_a_limit(&mut conn, &mut snapshot);
    let second = snapshot.definitions[1].id;
    one_more_hint(&mut conn, &snapshot, (1, second), [13, 14]);
    (conn, snapshot, [first, second])
}

/// The conversations that are, or are not, in the plain part of each of the two splits.
fn in_both(splits: [SplitId; 2], plain: [bool; 2]) -> impl Iterator<Item = i64> {
    (100..).filter(move |id| splits.map(|split| plain_part(*id, &split.to_string())) == plain)
}

/// New mail comes. With a hint Jev says "in this split", and without one "not in this split".
fn answered(conn: &mut Connection, snapshot: &SplitSnapshot, account: i64, ids: &[i64]) {
    for id in ids {
        asked_and_answered(conn, snapshot, (account, *id, NEWS), [0.1, 0.9]);
    }
}

/// The person takes these mails out of the split. Rail looks at its hints after each choice.
fn correct(conn: &mut Connection, snapshot: &SplitSnapshot, split: SplitId, ids: &[i64]) {
    for id in ids {
        file(conn, snapshot, *id, split, false);
        steps(conn);
    }
}

/// The state of each hint, in the order of the accounts and of their splits.
fn states(conn: &Connection) -> Vec<String> {
    conn.prepare(
        "SELECT u.state FROM split_hint_uses u JOIN split_definitions d ON d.id=u.split_id
         ORDER BY u.account_id,d.position",
    )
    .unwrap()
    .query_map([], |row| row.get(0))
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

#[test]
fn errors_in_one_account_end_the_hint_of_this_account_only() {
    for worse in [0, 1] {
        let (mut conn, snapshot, split) = two_accounts();
        let (mut hinted, mut plain) = (conversations(split, false), conversations(split, true));
        let asked = [1, 2].map(|account| {
            let with_hint: Vec<i64> = hinted.by_ref().take(6).collect();
            answered(&mut conn, &snapshot, account, &with_hint);
            let without: Vec<i64> = plain.by_ref().take(5).collect();
            answered(&mut conn, &snapshot, account, &without);
            with_hint
        });
        correct(&mut conn, &snapshot, split, &asked[worse][..3]);
        let mut expected = ["in_use"; 2];
        expected[worse] = "taken_back";
        assert_eq!(states(&conn), expected);
    }
}

/// Four plain answers are too few to judge a hint, however many another account has.
#[test]
fn plain_answers_in_another_account_judge_no_hint() {
    let (mut conn, snapshot, split) = two_accounts();
    let hinted: Vec<i64> = conversations(split, false).take(12).collect();
    let plain: Vec<i64> = conversations(split, true).take(9).collect();
    for (account, ids) in [
        (1, &hinted[..6]),
        (1, &plain[..4]),
        (2, &hinted[6..]),
        (2, &plain[4..]),
    ] {
        answered(&mut conn, &snapshot, account, ids);
    }
    correct(&mut conn, &snapshot, split, &hinted[..3]);
    assert_eq!(states(&conn), ["in_use"; 2]);
}

#[test]
fn errors_in_one_split_end_the_hint_of_this_split_only() {
    for worse in [0, 1] {
        let (mut conn, snapshot, splits) = two_splits(false);
        let hinted: Vec<i64> = in_both(splits, [false; 2]).take(6).collect();
        let plain: Vec<i64> = in_both(splits, [true; 2]).take(5).collect();
        answered(&mut conn, &snapshot, 1, &hinted);
        answered(&mut conn, &snapshot, 1, &plain);
        correct(&mut conn, &snapshot, splits[worse], &hinted[..3]);
        let mut expected = ["in_use"; 2];
        expected[worse] = "taken_back";
        assert_eq!(states(&conn), expected);
    }
}

/// Four plain answers are too few to judge a hint, however many the other split has.
#[test]
fn plain_answers_in_another_split_judge_no_hint() {
    let (mut conn, snapshot, splits) = two_splits(false);
    let hinted: Vec<i64> = in_both(splits, [false; 2]).take(6).collect();
    let plain: Vec<i64> = in_both(splits, [true; 2]).take(4).collect();
    let plain_in_the_second: Vec<i64> = in_both(splits, [false, true]).take(1).collect();
    for ids in [&hinted, &plain, &plain_in_the_second] {
        answered(&mut conn, &snapshot, 1, ids);
    }
    correct(&mut conn, &snapshot, splits[0], &hinted[..3]);
    assert_eq!(states(&conn), ["in_use"; 2]);
}

/// Two splits can ask the same question. The person makes a choice against the habit in one of
/// them, and only this one gets its plain answers back.
#[test]
fn a_choice_in_one_split_settles_no_answer_of_another_with_the_same_question() {
    for changed in [0, 1] {
        let (mut conn, snapshot, splits) = two_splits(true);
        let ids: Vec<i64> = in_both(splits, [false; 2]).take(2).collect();
        let plain = [0.1, 0.2];
        for id in &ids {
            mail(&mut conn, 1, *id, NEWS);
            let claimed = ask(&mut conn, &snapshot, *id).unwrap();
            let mut batch = answers_of(&claimed, 0.0, Some(0.9));
            batch.answers = splits.into_iter().zip(plain).collect();
            assert!(finish(&mut conn, &claimed, &batch));
        }
        assert_eq!(steps(&mut conn), 0, "nothing to settle yet");
        mail(&mut conn, 1, 15, NEWS);
        file(&mut conn, &snapshot, 15, splits[changed], false);
        assert_eq!(steps(&mut conn), 1);
        let mut expected = [Some(0.9); 2];
        expected[changed] = Some(plain[changed]);
        for id in ids {
            let decisions = splits.map(|split| decides(&conn, id, split));
            assert_eq!(decisions, expected, "conversation {id}");
        }
    }
}

/// While choices teach nothing, no answer with a hint decides. After that each of them does again.
#[test]
fn each_hint_gets_its_answers_back() {
    let (mut conn, snapshot, splits) = two_splits(false);
    let id = in_both(splits, [false; 2]).next().unwrap();
    answered(&mut conn, &snapshot, 1, &[id]);
    for (choices_teach, answer) in [(false, 0.1), (true, 0.9)] {
        write(&mut conn, |tx| grants::follow_switch(tx, choices_teach));
        assert_eq!(steps(&mut conn), 2, "one step for each split");
        let decisions = splits.map(|split| decides(&conn, id, split));
        assert_eq!(decisions, [Some(answer); 2]);
    }
}
