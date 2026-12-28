//! A look for the next step reads only a few answers, however many there are, and it still finds
//! each one with the wrong effect.

use std::ops::Range;

use rusqlite::StatementStatus;

use super::super::hints::doubts::{
    CHOICE_AFTER, UNREAD, decide_again, help, help_sql, unread, waiting, waiting_sql,
};
use super::super::hints::read::learning;
use super::super::hints::settle::READS_ANSWERS;
use super::doubts::{asked, doubted};
use super::*;
use crate::ops::splits::{HintAnswers, HintLive, SplitHintState};

const SHOP: &str = "shop@example.test";

/// Answers to open questions about mail of one sender, one for each number.
#[derive(Clone, Copy)]
struct Answers<'a> {
    split: SplitId,
    sender: &'a str,
    arm: &'a str,
    decides: bool,
    at: i64,
}

impl Answers<'_> {
    fn store(self, conn: &mut Connection, numbers: Range<i64>) {
        let tx = conn.transaction().unwrap();
        for number in numbers {
            let thread = "INSERT INTO threads(id,account_id,remote_id) VALUES (?1,1,'many' || ?1)";
            tx.prepare_cached(thread)
                .unwrap()
                .execute([number])
                .unwrap();
            let stored = tx
                .prepare_cached(
                    "INSERT INTO split_hint_answers
                         (thread_id,split_id,account_id,sender,direction,arm,form,input_hash,
                          question_hash,plain,hinted,in_use,answered_at)
                     SELECT ?1,id,1,?3,1,?4,1,'text',question_hash,0.1,
                            CASE ?4 WHEN 'hint' THEN 0.9 END,?5,?6
                     FROM split_definitions WHERE id=?2",
                )
                .unwrap()
                .execute(params![
                    number,
                    self.split.to_string(),
                    self.sender,
                    self.arm,
                    self.decides,
                    self.at
                ])
                .unwrap();
            assert_eq!(stored, 1);
        }
        tx.commit().unwrap();
    }
}

/// The person corrected three answers with the hint and three plain ones, so the hint stays in
/// use. Mail of a shop has a habit too.
fn corrected_on_both_sides() -> live::Compared {
    let mut all = live::compared(6, 6);
    assert_eq!(all.choose(all.plain[..3].to_vec(), true), "in_use");
    assert_eq!(all.choose(all.hinted[..3].to_vec(), false), "in_use");
    for id in [21, 22] {
        mail(&mut all.conn, 1, id, SHOP);
    }
    assert_eq!(all.choose(vec![21, 22], true), "in_use");
    all
}

/// The steps of SQLite's machine for the statements of one look.
fn cost(conn: &Connection, statements: &[&str]) -> Vec<i32> {
    steps_during(conn, statements, || {
        assert!(!needs_step(conn, NOW).unwrap(), "something to do");
    })
}

/// The steps of SQLite's machine for each of these statements in this work.
fn steps_during(conn: &Connection, statements: &[&str], work: impl FnOnce()) -> Vec<i32> {
    let count = |sql: &&str| {
        let statement = conn.prepare_cached(sql).unwrap();
        assert!(statement.reset_status(StatementStatus::Run) > 0, "{sql}");
        statement.reset_status(StatementStatus::VmStep)
    };
    for sql in statements {
        conn.prepare_cached(sql)
            .unwrap()
            .reset_status(StatementStatus::VmStep);
    }
    work();
    statements.iter().map(count).collect()
}

#[test]
fn a_look_costs_the_same_with_four_times_as_many_answers() {
    let mut all = corrected_on_both_sides();
    let mut answers = Answers {
        split: all.split,
        sender: SHOP,
        arm: "hint",
        decides: true,
        at: NOW,
    };
    answers.store(&mut all.conn, 10_000..11_200);
    let few = cost(&all.conn, &READS_ANSWERS);
    answers.at = NOW - 1;
    answers.store(&mut all.conn, 11_200..14_800);
    assert_eq!(cost(&all.conn, &READS_ANSWERS), few);
}

/// The window about learning reads again after each change of the view.
#[test]
fn the_window_about_learning_costs_the_same_with_four_times_as_many_answers() {
    let mut all = corrected_on_both_sides();
    let answers = Answers {
        split: all.split,
        sender: SHOP,
        arm: "hint",
        decides: true,
        at: NOW,
    };
    let [.., corrected, asked] = READS_ANSWERS;
    let read = |conn: &Connection| {
        steps_during(conn, &[corrected, asked], || {
            learning(conn).unwrap();
        })
    };
    answers.store(&mut all.conn, 10_000..11_200);
    let few = read(&all.conn);
    answers.store(&mut all.conn, 11_200..14_800);
    assert_eq!(read(&all.conn), few);
}

/// Jev questioned a lot of mail. These doubts have no effect after an earlier hint and for a sender
/// without a habit, and the others stand.
#[test]
fn a_look_costs_the_same_with_four_times_as_many_doubts() {
    for (sender, kind) in [
        (SHOP, "form=2"),
        ("letters@example.test", "in_use=0"),
        (SHOP, "in_use=1"),
    ] {
        let mut all = corrected_on_both_sides();
        let answers = Answers {
            split: all.split,
            sender,
            arm: "check",
            decides: false,
            at: NOW,
        };
        let doubts = format!(
            "UPDATE split_hint_answers SET doubted=1,hinted=0.05,{kind}
             WHERE arm='check' AND doubted IS NULL"
        );
        answers.store(&mut all.conn, 10_000..10_300);
        assert_eq!(all.conn.execute(&doubts, []).unwrap(), 300);
        let few = cost(&all.conn, &READS_ANSWERS);
        answers.store(&mut all.conn, 10_300..11_200);
        assert_eq!(all.conn.execute(&doubts, []).unwrap(), 900);
        assert_eq!(cost(&all.conn, &READS_ANSWERS), few, "{sender} {kind}");
    }
}

/// The plan names each column that makes a habit, so a step reads no doubt of another one.
#[test]
fn a_step_finds_the_doubts_of_one_habit_by_an_index() {
    let (conn, ..) = hint_in_use();
    let [_, _, _, doubts, ..] = READS_ANSWERS;
    let explained = format!("EXPLAIN QUERY PLAN {doubts}");
    let mut statement = conn.prepare(&explained).unwrap();
    let mut rows = statement.raw_query();
    let plan: String = rows.next().unwrap().unwrap().get(3).unwrap();
    let columns = "split_hint_answers_doubted (in_use=? AND account_id=? AND split_id=? \
        AND sender=? AND direction=? AND form=? AND question_hash=?)";
    assert!(plan.ends_with(columns), "{plan}");
}

/// The hint decides about a lot of mail. Jev also checks a lot of mail and questions little of it,
/// and most of these doubts end later.
#[test]
fn the_waiting_mail_costs_the_same_with_four_times_as_many_answers() {
    let (mut conn, _, split) = doubted();
    let (list, useful) = (waiting_sql(), help_sql());
    let cost = |conn: &Connection| {
        steps_during(conn, &[&list, &useful], || {
            assert_eq!(asked(conn), (vec![20], 1));
            assert!(help(conn, 1, &split.to_string()).unwrap());
        })
    };
    let checks = Answers {
        split,
        sender: SHOP,
        arm: "check",
        decides: false,
        at: NOW,
    };
    let hinted = Answers {
        arm: "hint",
        decides: true,
        ..checks
    };
    checks.store(&mut conn, 10_000..10_300);
    hinted.store(&mut conn, 20_000..20_300);
    let few = cost(&conn);
    checks.store(&mut conn, 10_300..11_200);
    hinted.store(&mut conn, 20_300..21_200);
    assert_eq!(cost(&conn), few);
    let ended = "UPDATE split_hint_answers SET doubted=1,hinted=0.05
        WHERE arm='check' AND doubted IS NULL";
    assert_eq!(conn.execute(ended, []).unwrap(), 1_200);
    assert_eq!(cost(&conn)[0], few[0]);
}

/// Jev questioned a lot of other mail in the same way as alert 20, and this mail left the Inbox
/// without an answer. `at` is the time of its doubts, as SQL.
fn question_old_mail(conn: &Connection, numbers: Range<i64>, at: &str) {
    let count = usize::try_from(numbers.end - numbers.start).unwrap();
    let insert = |copy: &str| {
        let sql = format!(
            "WITH RECURSIVE old(id) AS (SELECT ?1 UNION ALL SELECT id+1 FROM old WHERE id+1<?2)
             INSERT INTO {copy}"
        );
        conn.execute(&sql, [numbers.start, numbers.end]).unwrap()
    };
    insert("threads(id,account_id,remote_id) SELECT id,1,'many' || id FROM old");
    insert(
        "split_thread_state(thread_id,incarnation,prepared_revision,input_hash)
         SELECT id,'many' || id,1,input_hash FROM old,split_thread_state WHERE thread_id=20",
    );
    insert(
        "split_memberships(thread_id,split_id,definition_hash,input_hash,kind,source,removal_safe)
         SELECT id,split_id,definition_hash,input_hash,kind,source,removal_safe
         FROM old,split_memberships WHERE thread_id=20",
    );
    let stored = insert(&format!(
        "split_hint_answers(thread_id,split_id,account_id,sender,direction,arm,form,input_hash,
                            question_hash,plain,hinted,in_use,doubted,answered_at)
         SELECT id,split_id,account_id,sender,direction,arm,form,input_hash,
                question_hash,plain,hinted,in_use,doubted,{at}
         FROM old,split_hint_answers WHERE thread_id=20"
    ));
    assert_eq!(stored, count);
}

/// Jev questioned mail 9,999 at the same time as alert 20, and each next one a second earlier.
const EARLIER: &str = "answered_at-(id-9999)";

/// Most mail leaves the Inbox without an answer, and its doubt stays in the store for years.
#[test]
fn the_waiting_mail_costs_the_same_with_four_times_as_many_doubts() {
    let (conn, ..) = doubted();
    let list = waiting_sql();
    let cost = || {
        steps_during(&conn, &[&list], || {
            assert_eq!(asked(&conn), (vec![20], 1));
        })
    };
    question_old_mail(&conn, 10_000..10_300, EARLIER);
    let few = cost();
    question_old_mail(&conn, 10_300..11_200, EARLIER);
    assert_eq!(cost(), few);
}

/// Rail looks at the two hundred newest doubts of each account. Mail behind them stays in the
/// Inbox, but the list does not name it.
#[test]
fn the_waiting_list_ends_after_two_hundred_newer_doubts_of_the_account() {
    let (conn, ..) = doubted();
    question_old_mail(&conn, 10_000..10_199, "answered_at+1");
    assert_eq!(asked(&conn), (vec![20], 1));
    question_old_mail(&conn, 10_199..10_200, "answered_at+1");
    assert_eq!(asked(&conn), (vec![], 0));
    // A doubt of another account takes no place of this one.
    let other = "UPDATE split_hint_answers SET account_id=2 WHERE thread_id=10199";
    assert_eq!(conn.execute(other, []).unwrap(), 1);
    assert_eq!(waiting(&conn, &[1, 2]).unwrap().total, 1);
}

/// The person answered a lot of doubts since the hint passed its test.
#[test]
fn the_use_of_doubts_costs_the_same_with_four_times_as_many_answers() {
    let (mut conn, _, split) = doubted();
    let useful = help_sql();
    let cost = |conn: &Connection| {
        steps_during(conn, &[&useful], || {
            assert!(!help(conn, 1, &split.to_string()).unwrap());
        })
    };
    let answer = |conn: &mut Connection, numbers: Range<i64>| {
        question_old_mail(conn, numbers.clone(), "answered_at");
        choose_many(conn, split, numbers);
    };
    answer(&mut conn, 10_000..10_300);
    let few = cost(&conn);
    answer(&mut conn, 10_300..11_200);
    assert_eq!(cost(&conn), few);
}

/// Two answers were against Jev, and the person left a lot of later doubts without an answer. The
/// third answer ends the checks only when all three are about the two hundred newest doubts of the
/// split.
#[test]
fn answers_about_the_two_hundred_newest_doubts_say_whether_checks_help() {
    for (end, goes_on) in [(10_199, false), (10_200, true)] {
        let (mut conn, _, split) = doubted();
        let helps = |conn: &Connection| help(conn, 1, &split.to_string()).unwrap();
        question_old_mail(&conn, 10_000..10_002, EARLIER);
        choose_many(&mut conn, split, 10_000..10_002);
        assert!(helps(&conn), "two answers");
        // Alert 20 is one of the later doubts too.
        question_old_mail(&conn, 10_002..end, "answered_at");
        choose_many(&mut conn, split, 10_002..10_003);
        assert_eq!(helps(&conn), goes_on, "{end}");
    }
}

/// The person files a lot of other mail into the split, and Jev questions none of it.
#[test]
fn a_doubt_costs_the_same_with_four_times_as_many_choices() {
    let (mut conn, _, split) = doubted();
    let useful = help_sql();
    let cost = |conn: &Connection| {
        steps_during(conn, &[&useful, CHOICE_AFTER], || {
            assert!(help(conn, 1, &split.to_string()).unwrap());
            let not_kept = conn.unchecked_transaction().unwrap();
            decide_again(&not_kept, 20).unwrap();
        })
    };
    choose_many(&mut conn, split, 10_000..10_300);
    let few = cost(&conn);
    choose_many(&mut conn, split, 10_300..11_200);
    assert_eq!(cost(&conn), few);
}

/// Choices of the person about other mail, one for each number. Some of it can be in the store.
fn choose_many(conn: &mut Connection, split: SplitId, numbers: Range<i64>) {
    let tx = conn.transaction().unwrap();
    for number in numbers {
        let thread = "INSERT OR IGNORE INTO threads(id,account_id,remote_id)
            VALUES (?1,1,'many' || ?1)";
        tx.execute(thread, [number]).unwrap();
        let choice = "INSERT INTO split_rules
                (id,account_id,split_id,scope,subject,thread_id,decision,revision,updated_at)
            VALUES ('many' || ?1,1,?2,'conversation','many' || ?1,?1,'include',?1,?3)";
        tx.execute(choice, params![number, split.to_string(), NOW])
            .unwrap();
    }
    tx.commit().unwrap();
}

/// Jev questions a lot of other mail. The queue asks for each changed mail whether a doubt about it
/// needs the new text.
#[test]
fn the_doubt_about_one_mail_costs_the_same_with_four_times_as_many_doubts() {
    let (mut conn, _, split) = doubted();
    let changed = "UPDATE split_thread_state SET dirty_revision=dirty_revision+1";
    assert!(conn.execute(changed, []).unwrap() > 1);
    let another = "SELECT min(thread_id) FROM split_thread_state WHERE thread_id<>20";
    let another: i64 = conn.query_row(another, [], |row| row.get(0)).unwrap();
    let cost = |conn: &Connection| {
        steps_during(conn, &[UNREAD], || {
            assert!(unread(conn, 20).unwrap());
            assert!(!unread(conn, another).unwrap());
        })
    };
    let question = |conn: &mut Connection, numbers: Range<i64>| {
        let count = usize::try_from(numbers.end - numbers.start).unwrap();
        let checks = Answers {
            split,
            sender: SHOP,
            arm: "check",
            decides: false,
            at: NOW,
        };
        checks.store(conn, numbers);
        let doubts = "UPDATE split_hint_answers SET doubted=1,hinted=0.05,in_use=1
            WHERE arm='check' AND doubted IS NULL";
        assert_eq!(conn.execute(doubts, []).unwrap(), count);
    };
    question(&mut conn, 10_000..10_300);
    let few = cost(&conn);
    question(&mut conn, 10_300..11_200);
    assert_eq!(cost(&conn), few);
}

/// The answers stay when the person stops the hints. A look must not read them all for nothing.
#[test]
fn after_a_stop_a_look_costs_the_same_with_four_times_as_many_answers() {
    let (mut conn, _, split) = hint_in_use();
    let answers = Answers {
        split,
        sender: SHOP,
        arm: "hint",
        decides: false,
        at: NOW,
    };
    answers.store(&mut conn, 10_000..11_200);
    let stop = "DELETE FROM split_hint_accounts";
    assert_eq!(conn.execute(stop, []).unwrap(), 1);
    let few = cost(&conn, &READS_ANSWERS[..1]);
    answers.store(&mut conn, 11_200..14_800);
    assert_eq!(cost(&conn, &READS_ANSWERS[..1]), few);
}

/// The number of a conversation decides whether it gets the plain question. So after a thousand
/// answers Rail knows the share, one in five, and no older answer changes it.
#[test]
fn after_a_thousand_answers_the_share_of_the_plain_question_is_one_in_five() {
    let mut all = live::compared(8, 1);
    assert_eq!(all.choose(all.plain.clone(), true), "in_use");
    assert_eq!(all.choose(all.hinted.clone(), false), "in_use");
    let mut answers = Answers {
        split: all.split,
        sender: SHOP,
        arm: "hint",
        decides: false,
        at: NOW,
    };
    answers.store(&mut all.conn, 10_000..10_792);
    answers.arm = "plain";
    answers.store(&mut all.conn, 10_792..10_991);
    // Of the newest 1,000 answers, 8 of 800 are corrected. With one more corrected plain answer
    // that would be 2 of 200: as many of each hundred.
    assert_eq!(all.state(), "in_use");
    answers.at = NOW - 1;
    answers.store(&mut all.conn, 11_000..12_000);
    assert_eq!(all.state(), "in_use");
}

/// Rail counts at most one thousand answers. From there on the window names no number.
#[test]
fn the_number_of_answers_is_told_up_to_nine_hundred_and_ninety_nine() {
    let mut all = live::compared(6, 5);
    assert_eq!(all.choose(all.hinted[..1].to_vec(), false), "in_use");
    let told = |conn: &Connection| match learning(conn).unwrap()[0].splits[0].hint {
        SplitHintState::InUse { live, .. } => live,
        ref other => panic!("{other:?}"),
    };
    let answers = Answers {
        split: all.split,
        sender: SHOP,
        arm: "hint",
        decides: false,
        at: NOW,
    };
    answers.store(&mut all.conn, 10_000..10_988);
    let mut expected = HintLive {
        with_corrected: 1,
        without_corrected: 0,
        answers: Some(HintAnswers {
            with: 994,
            without: 5,
        }),
    };
    assert_eq!(told(&all.conn), expected);
    answers.store(&mut all.conn, 10_988..10_989);
    expected.answers = None;
    assert_eq!(told(&all.conn), expected);
}

/// Of 1,600 answers with the hint 8 are corrected, of 400 plain ones 1. With one more corrected
/// plain answer that is as many of each hundred. Among some of these answers the plain ones are
/// more than one in five, by chance or by the order inside one second. That says nothing about the
/// hint.
#[test]
fn an_uneven_part_of_the_answers_takes_no_hint_back() {
    for older in [NOW - 1, NOW] {
        let mut all = live::compared(9, 1);
        assert_eq!(all.choose(all.plain.clone(), true), "in_use");
        assert_eq!(all.choose(all.hinted[..8].to_vec(), false), "in_use");
        let hinted = Answers {
            split: all.split,
            sender: SHOP,
            arm: "hint",
            decides: false,
            at: older,
        };
        let plain = Answers {
            arm: "plain",
            ..hinted
        };
        hinted.store(&mut all.conn, 10_000..10_850);
        plain.store(&mut all.conn, 10_850..11_000);
        Answers { at: NOW, ..hinted }.store(&mut all.conn, 11_000..11_741);
        Answers { at: NOW, ..plain }.store(&mut all.conn, 11_741..11_990);
        assert_eq!(all.state(), "in_use", "the older answers are from {older}");
        // One more correction makes the hint worse.
        assert_eq!(all.choose(all.hinted[8..].to_vec(), false), "taken_back");
    }
}

#[test]
fn a_correction_of_an_older_answer_counts() {
    let mut all = live::compared(5, 1);
    assert_eq!(all.choose(all.hinted.clone(), false), "in_use");
    for id in all.hinted.iter().chain(&all.plain) {
        all.change(*id, "answered_at=answered_at-1");
    }
    let mut answers = Answers {
        split: all.split,
        sender: SHOP,
        arm: "hint",
        decides: false,
        at: NOW,
    };
    answers.store(&mut all.conn, 10_000..10_800);
    assert_eq!(all.state(), "in_use");
    answers.arm = "plain";
    answers.store(&mut all.conn, 10_800..11_000);
    assert_eq!(all.state(), "taken_back");
}

/// One generated answer, and what its effect should be.
type Row = (i64, bool, bool);

/// Each answer of the store with its effect now, and the effect that the rules give it. These
/// rules are written down again here, without the statements of the look.
fn effects(conn: &Connection, habits: &BTreeMap<&str, i64>, split: SplitId) -> Vec<Row> {
    let mut statement = conn
        .prepare(
            "SELECT a.thread_id,a.in_use,a.account_id=1 AND a.split_id=?1 AND a.arm='hint'
                    AND a.form=1 AND a.question_hash=d.question_hash,a.sender,a.direction
             FROM split_hint_answers a JOIN split_definitions d ON d.id=a.split_id
             ORDER BY a.thread_id",
        )
        .unwrap();
    let rows = statement
        .query_map([split.to_string()], |row| {
            let (sender, direction): (String, i64) = (row.get(3)?, row.get(4)?);
            let has_habit = habits.get(sender.as_str()) == Some(&direction);
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get::<_, bool>(2)? && has_habit,
            ))
        })
        .unwrap();
    rows.collect::<rusqlite::Result<_>>().unwrap()
}

/// The next number of a fixed series, below `end`.
fn next_below(series: &mut u64, end: u64) -> u64 {
    *series = series
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    (*series >> 33) % end
}

/// Answers of every kind: two accounts, two splits, senders with and without a habit, both
/// directions and forms, the question of now and an older one, with and without an effect.
fn scatter(conn: &mut Connection, splits: [SplitId; 2], senders: &[&str]) {
    let mut series = 7;
    let mut pick = |end| next_below(&mut series, end);
    let tx = conn.transaction().unwrap();
    for id in 10_000..10_400_i64 {
        let account = if pick(8) == 0 { 2 } else { 1 };
        let thread = "INSERT INTO threads(id,account_id,remote_id) VALUES (?1,?2,'any' || ?1)";
        tx.execute(thread, [id, account]).unwrap();
        let arm = ["hint", "hint", "hint", "plain"][usize::try_from(pick(4)).unwrap()];
        let split = splits[usize::from(pick(8) == 0)].to_string();
        let sender = senders[usize::try_from(pick(senders.len() as u64)).unwrap()];
        let direction = if pick(4) == 0 { -1 } else { 1 };
        let form = if pick(8) == 0 { 2 } else { 1 };
        let older = if pick(8) == 0 { "older" } else { "" };
        let decides = arm == "hint" && pick(2) == 0;
        let stored = tx
            .execute(
                "INSERT INTO split_hint_answers
                     (thread_id,split_id,account_id,sender,direction,arm,form,input_hash,
                      question_hash,plain,hinted,in_use,answered_at)
                 SELECT ?1,id,?3,?4,?5,?6,?7,'text',?8 || question_hash,0.1,
                        CASE ?6 WHEN 'hint' THEN 0.9 END,?9,?10
                 FROM split_definitions WHERE id=?2",
                params![
                    id, split, account, sender, direction, arm, form, older, decides, NOW
                ],
            )
            .unwrap();
        assert_eq!(stored, 1);
    }
    tx.commit().unwrap();
}

#[test]
fn each_answer_of_many_kinds_gets_its_right_effect() {
    let senders = ["a@x.test", "b@x.test", NEWS, SHOP, "z@x.test"];
    let (mut conn, snapshot, split) = hint_in_use();
    for (id, sender, included) in [
        (21, "a@x.test", true),
        (22, "a@x.test", true),
        (23, "z@x.test", false),
        (24, "z@x.test", false),
        (25, SHOP, true),
    ] {
        mail(&mut conn, 1, id, sender);
        file(&mut conn, &snapshot, id, split, included);
    }
    // The split without a hint gets its first plan.
    assert_eq!(steps(&mut conn), 1);
    let habits = BTreeMap::from([("a@x.test", 1), (NEWS, 1), ("z@x.test", -1)]);
    scatter(&mut conn, [split, snapshot.definitions[1].id], &senders);
    let wrong = |conn: &Connection| {
        let rows = effects(conn, &habits, split);
        let wrong = rows.iter().filter(|(_, now, right)| now != right).count();
        (rows.len(), wrong, rows.iter().filter(|row| row.2).count())
    };
    let (all, before, right) = wrong(&conn);
    assert_eq!(all, 400);
    assert!(before > 100 && right > 50, "{before} wrong, {right} decide");
    assert!(steps(&mut conn) > 5);
    assert_eq!(wrong(&conn), (400, 0, right));
}

/// The search goes from sender to sender in the order of their text, whatever letters they have.
#[test]
fn the_search_passes_each_unusual_sender() {
    let habits = ["%_@x.test", "o'hara@x.test", "\u{f6}@x.test"];
    let others = ["o'hara@x.test.example", "\u{fc}@x.test"];
    let (mut conn, snapshot, split) = hint_in_use();
    for (id, sender) in (21..).zip(habits.iter().flat_map(|sender| [sender; 2])) {
        mail(&mut conn, 1, id, sender);
        file(&mut conn, &snapshot, id, split, true);
    }
    for (first, sender) in (10_000..).step_by(10).zip(habits.iter().chain(&others)) {
        let answers = Answers {
            split,
            sender,
            arm: "hint",
            decides: true,
            at: NOW,
        };
        answers.store(&mut conn, first..first + 2);
    }
    steps(&mut conn);
    let decide: Vec<String> = conn
        .prepare("SELECT DISTINCT sender FROM split_hint_answers WHERE in_use=1 ORDER BY sender")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(decide, habits);
}

/// The number of answers for one split.
fn answers_for(conn: &Connection, split: SplitId) -> i64 {
    let count = "SELECT count(*) FROM split_hint_answers WHERE split_id=?1";
    conn.query_row(count, [split.to_string()], |row| row.get(0))
        .unwrap()
}

/// A split with a year of answers can leave the settings. No write takes them all away at once.
#[test]
fn the_answers_of_a_removed_split_go_page_by_page() {
    let (mut conn, mut snapshot) = fixture();
    let [kept, removed] = [0, 1].map(|index| snapshot.definitions[index].id);
    for (split, numbers) in [(kept, 10_000..10_150), (removed, 11_000..11_250)] {
        let answers = Answers {
            split,
            sender: SHOP,
            arm: "hint",
            decides: false,
            at: NOW,
        };
        answers.store(&mut conn, numbers);
    }
    let mut left = 250;
    remove_second_split(&mut conn, &mut snapshot, |conn| {
        let now = answers_for(conn, removed);
        assert!(left - now <= 100, "one write took {} answers", left - now);
        left = now;
    });
    assert_eq!((left, answers_for(&conn, kept)), (0, 150));
}

/// Take the second split out of the settings, and look at the store after each write.
fn remove_second_split(
    conn: &mut Connection,
    snapshot: &mut SplitSnapshot,
    mut look: impl FnMut(&Connection),
) {
    let removed = snapshot.definitions.remove(1).id;
    snapshot.revision = ConfigRevision::from_bytes(b"without the second split");
    let mut progress = write(conn, |tx| begin_reconcile(tx, snapshot));
    for _ in 0..100 {
        if progress.phase == ReconcilePhase::Complete {
            break;
        }
        progress = write(conn, |tx| reconcile_page(tx, &progress.token));
        look(conn);
    }
    assert_eq!(progress.phase, ReconcilePhase::Complete);
    let definition = "SELECT count(*) FROM split_definitions WHERE id=?1";
    let left: i64 = conn
        .query_row(definition, [removed.to_string()], |row| row.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

#[test]
fn a_store_without_the_tables_can_lose_a_split() {
    let (mut conn, mut snapshot) = fixture();
    conn.execute_batch(
        "DROP TABLE split_hint_answers; DROP TABLE split_hint_tests;
         DROP TABLE split_hint_uses; DROP TABLE split_hint_accounts;",
    )
    .unwrap();
    remove_second_split(&mut conn, &mut snapshot, |_| ());
}

/// The foreign key looks for the rows of a removed split. Without an index it reads all of them.
#[test]
fn the_removal_of_a_split_reads_no_answer_of_another_split() {
    let (conn, _) = fixture();
    let mut plan = conn
        .prepare("EXPLAIN QUERY PLAN DELETE FROM split_definitions WHERE rowid=1")
        .unwrap();
    let plan = plan.query_map([], |row| row.get::<_, String>(3)).unwrap();
    let plan: Vec<String> = plan.collect::<rusqlite::Result<_>>().unwrap();
    let reads: Vec<_> = plan
        .iter()
        .filter(|step| step.contains("split_hint_answers"))
        .collect();
    let seek = "SEARCH split_hint_answers USING COVERING INDEX split_hint_answers_by_split";
    assert!(
        reads.iter().all(|step| step.starts_with(seek)) && !reads.is_empty(),
        "{reads:?}"
    );
}
