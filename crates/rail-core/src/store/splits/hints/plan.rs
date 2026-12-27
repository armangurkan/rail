//! Which split gets a test of its hint, and the conversations of that test.

use std::collections::BTreeMap;

use rusqlite::{Connection, Transaction, params};

use super::allowed;
use super::evidence::{MARKED, OWN, direction_number, tallies};
use super::uses::{MIN_PAIRS, own_choices};
use crate::store::splits::types::StoreResult;

/// The most conversations of one test. Jev gets each of them again.
const TEST_CHOICES: usize = 20;

/// The choices that a split needs for a new test after the plain question was as good.
const MORE_CHOICES: i64 = 10;

/// Rail starts a test of the same question by itself at most once in this time, because each test
/// sends its conversations again.
const TEST_REST: i64 = 24 * 60 * 60;

/// A split of an account that needs a look at its choices.
pub(super) struct Unplanned {
    account: i64,
    split: String,
    question_hash: String,
    choices: i64,
}

/// What the last look at a split said.
struct Known {
    state: String,
    question_hash: String,
    choices: i64,
    tested_at: Option<i64>,
}

impl Known {
    /// Another question makes each earlier result worthless. Rail took a hint back for errors in
    /// real use, so more choices do not bring it back.
    fn is_outdated(&self, split: &Unplanned, now: i64) -> bool {
        if self.question_hash != split.question_hash {
            return true;
        }
        !self.rests(now)
            && match self.state.as_str() {
                "few" => self.choices != split.choices,
                "not_better" => split.choices >= self.choices + MORE_CHOICES,
                "model_changed" => true,
                _ => false,
            }
    }

    /// A test that ended in the future ended under a wrong clock, and holds no other one.
    fn rests(&self, now: i64) -> bool {
        self.tested_at
            .is_some_and(|at| (0..TEST_REST).contains(&(now - at)))
    }
}

/// The next split whose choices can start a test, or are too few for one.
pub(super) fn unplanned(conn: &Connection, now: i64) -> StoreResult<Option<Unplanned>> {
    let mut statement = conn.prepare_cached(
        "SELECT a.account_id,d.id,d.question_hash,u.state,u.question_hash,u.choices,u.tested_at
         FROM split_hint_accounts a CROSS JOIN split_definitions d
         LEFT JOIN split_hint_uses u ON u.account_id=a.account_id AND u.split_id=d.id
         WHERE d.enabled=1 AND d.question_hash<>''
         ORDER BY a.account_id,d.position",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let (account, split): (i64, String) = (row.get(0)?, row.get(1)?);
        let choices = own_choices(conn, account, &split)?;
        let split = Unplanned {
            account,
            split,
            question_hash: row.get(2)?,
            choices,
        };
        let known = match row.get(3)? {
            Some(state) => Some(Known {
                state,
                question_hash: row.get(4)?,
                choices: row.get(5)?,
                tested_at: row.get(6)?,
            }),
            None => None,
        };
        if known.is_none_or(|known| known.is_outdated(&split, now)) && allowed(conn, account)? {
            return Ok(Some(split));
        }
    }
    Ok(None)
}

/// A choice about mail that Jev already received.
struct Candidate {
    thread: i64,
    sender: String,
    included: bool,
    input_hash: String,
    /// It is an exception, or the person told Rail to forget it. It shows no habit, but it is
    /// tested: it is the mail for which the habit can be wrong.
    is_marked: bool,
}

/// One conversation of a test, with what the hint would say about it.
struct Tested {
    choice: Candidate,
    direction: bool,
}

/// Start the test of a split, or write that it has too few choices for one. An older result goes
/// with the rows of its test: they would count in the new one, or hold it back.
pub(super) fn plan(tx: &Transaction<'_>, split: &Unplanned, now: i64) -> StoreResult<()> {
    let mut tests = in_turn(candidates(tx, split)?);
    let state = if tests.len() < usize::from(MIN_PAIRS) {
        tests.clear();
        "few"
    } else {
        "testing"
    };
    tx.prepare_cached("DELETE FROM split_hint_uses WHERE account_id=?1 AND split_id=?2")?
        .execute(params![split.account, split.split])?;
    tx.prepare_cached(
        "INSERT INTO split_hint_uses(account_id,split_id,question_hash,state,choices,decided_at)
         VALUES(?1,?2,?3,?4,?5,?6)",
    )?
    .execute(params![
        split.account,
        split.split,
        split.question_hash,
        state,
        split.choices,
        now
    ])?;
    let mut insert = tx.prepare_cached(
        "INSERT INTO split_hint_tests(thread_id,split_id,account_id,input_hash,direction,choice)
         VALUES(?1,?2,?3,?4,?5,?6)",
    )?;
    for Tested { choice, direction } in tests {
        insert.execute(params![
            choice.thread,
            split.split,
            split.account,
            choice.input_hash,
            direction_number(direction),
            direction_number(choice.included)
        ])?;
    }
    Ok(())
}

/// The choices that can be tested, newest first. The other choices about the same sender must show
/// a habit, because the question of the test names it.
fn candidates(conn: &Connection, split: &Unplanned) -> StoreResult<Vec<Tested>> {
    let habits = tallies(conn, split.account, &split.split)?;
    let sql = format!(
        "SELECT r.thread_id,s.anchor_sender,r.decision='include',p.input_hash,{MARKED}
         FROM split_rules r JOIN split_thread_state s ON s.thread_id=r.thread_id
         JOIN split_predictions p ON p.thread_id=r.thread_id AND p.split_id=r.split_id
         WHERE r.account_id=?1 AND r.split_id=?2 AND {OWN} AND s.anchor_sender IS NOT NULL
         ORDER BY r.updated_at DESC,r.id DESC"
    );
    let mut statement = conn.prepare_cached(&sql)?;
    let rows = statement.query_map(params![split.account, split.split], |row| {
        Ok(Candidate {
            thread: row.get(0)?,
            sender: row.get(1)?,
            included: row.get(2)?,
            input_hash: row.get(3)?,
            is_marked: row.get(4)?,
        })
    })?;
    let mut tests = Vec::new();
    for choice in rows {
        let choice = choice?;
        let mut others = habits.get(&choice.sender).copied().unwrap_or_default();
        if !choice.is_marked {
            others = others.without(choice.included);
        }
        if let Some(direction) = others.direction() {
            tests.push(Tested { choice, direction });
        }
    }
    Ok(tests)
}

/// The newest choice about each sender, then the second newest of each, and so on. So one busy
/// sender does not fill the test while there are others.
fn in_turn(tests: Vec<Tested>) -> Vec<Tested> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut turns: Vec<(usize, Tested)> = tests
        .into_iter()
        .map(|test| {
            let turn = seen.entry(test.choice.sender.clone()).or_default();
            *turn += 1;
            (*turn, test)
        })
        .collect();
    turns.sort_by_key(|(turn, _)| *turn);
    turns.truncate(TEST_CHOICES);
    turns.into_iter().map(|(_, test)| test).collect()
}
