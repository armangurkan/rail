//! The small steps that keep the answers with a hint in line with the choices of the person.
//!
//! The worker does one step in one write, so no other write waits long. Each step looks for its
//! work again under the lock, because a choice can come between the look and the write.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use super::evidence::{Tally, direction_number, tallies};
use super::plan::{self, Unplanned};
use super::uses::{self, HintUse};
use super::{HintInUse, allowed, in_use, installed};
use crate::store::splits::common::{atomic, bump_view, runtime, snapshot_read};
use crate::store::splits::rules::reproject_action;
use crate::store::splits::types::StoreResult;

/// The most conversations that one write puts into their splits again. With twice as many, the
/// write lock is held for longer than 10 ms.
const PAGE: i64 = 16;

/// The next work, in the order in which it is done.
enum Work {
    /// Some answers do not have the effect that they should have now.
    Settle(Unsettled),
    /// A test compares a choice that the person took back or changed.
    EndOldChoices,
    /// A test has all its answers.
    Judge(HintUse),
    /// A hint in use makes more errors than the plain question.
    TakeBack(HintUse),
    /// The choices in a split can start a test, or are too few for one.
    Plan(Unplanned),
}

/// The statements of a look that read answers. A test counts their steps.
#[cfg(test)]
pub(in crate::store::splits) const READS_ANSWERS: [&str; 5] = [
    CONCERNS,
    NEXT_HABIT,
    WRONG_EFFECT,
    uses::CORRECTED,
    uses::ASKED,
];

const CONCERNS: &str = "SELECT EXISTS(SELECT 1 FROM split_hint_accounts)
    OR EXISTS(SELECT 1 FROM split_hint_answers WHERE in_use=1)";

/// The first habit behind these values, among the answers with a hint that decide now.
const NEXT_HABIT: &str = "SELECT account_id,split_id,sender,direction>0,form,question_hash
    FROM split_hint_answers
    WHERE in_use=1 AND arm='hint'
      AND (account_id,split_id,sender,direction,form,question_hash)>(?1,?2,?3,?4,?5,?6)
    ORDER BY account_id,split_id,sender,direction,form,question_hash LIMIT 1";

/// Conversations with the wrong effect: the answer that should decide, and the text that it is
/// about.
const WRONG_EFFECT: &str = "SELECT thread_id,CASE WHEN in_use THEN plain ELSE hinted END,input_hash
     FROM split_hint_answers
     WHERE in_use=?7 AND arm='hint' AND account_id=?1 AND split_id=?2 AND sender=?3
       AND direction=?4 AND form=?5 AND question_hash=?6
     LIMIT ?8";

/// Whether a small step is left to do.
pub(crate) fn needs_step(conn: &Connection, now: i64) -> StoreResult<bool> {
    snapshot_read(conn, |conn| Ok(next(conn, now)?.is_some()))
}

/// Do the next small step. `false`: nothing was left to do.
pub(in crate::store::splits) fn step(tx: &Transaction<'_>, now: i64) -> StoreResult<bool> {
    let Some(work) = next(tx, now)? else {
        return Ok(false);
    };
    atomic(tx, || {
        match work {
            Work::Settle(answers) => settle(tx, &answers)?,
            Work::EndOldChoices => uses::end_old_choices(tx)?,
            Work::Judge(test) => uses::judge(tx, &test, now)?,
            Work::TakeBack(hint) => uses::take_back(tx, &hint, now)?,
            Work::Plan(split) => plan::plan(tx, &split, now)?,
        }
        bump_view(tx)
    })?;
    Ok(true)
}

/// A key that the provider refuses stops no step: none of them asks Jev, and the person can still
/// end a hint.
fn next(conn: &Connection, now: i64) -> StoreResult<Option<Work>> {
    let state = runtime(conn)?;
    if !(state.enabled && state.ready && installed(conn)? && concerns_someone(conn)?) {
        return Ok(None);
    }
    if let Some(answers) = unsettled(conn)? {
        return Ok(Some(Work::Settle(answers)));
    }
    if uses::has_old_choice(conn)? {
        return Ok(Some(Work::EndOldChoices));
    }
    if let Some(test) = uses::finished_test(conn)? {
        return Ok(Some(Work::Judge(test)));
    }
    if let Some(hint) = uses::worse_hint(conn)? {
        return Ok(Some(Work::TakeBack(hint)));
    }
    Ok(plan::unplanned(conn, now)?.map(Work::Plan))
}

/// For a person who never agreed to hints the look ends here.
fn concerns_someone(conn: &Connection) -> StoreResult<bool> {
    let mut statement = conn.prepare_cached(CONCERNS)?;
    Ok(statement.query_row([], |row| row.get(0))?)
}

/// The answers of one habit: mail of one sender, whose questions had the same words.
struct Group {
    account: i64,
    split: String,
    sender: String,
    direction: bool,
    form: i64,
    question_hash: String,
}

/// A group in which some answers have the wrong effect.
struct Unsettled {
    group: Group,
    /// Whether the answers with the hint should decide now.
    is_in_force: bool,
}

/// The first group with an answer that has the wrong effect. This runs after each change of the
/// view, so it asks once for each habit and does not read all answers.
fn unsettled(conn: &Connection) -> StoreResult<Option<Unsettled>> {
    let hints = InForce::all(conn)?;
    let mut last = None;
    while let Some(group) = next_habit(conn, last.as_ref())? {
        if !hints.iter().any(|hint| hint.covers(&group)) {
            return Ok(Some(Unsettled {
                group,
                is_in_force: false,
            }));
        }
        last = Some(group);
    }
    for group in hints.iter().flat_map(InForce::groups) {
        let answers = Unsettled {
            group,
            is_in_force: true,
        };
        if !next_page(conn, &answers)?.is_empty() {
            return Ok(Some(answers));
        }
    }
    Ok(None)
}

/// The habit after `last` in which an answer with a hint decides now.
fn next_habit(conn: &Connection, last: Option<&Group>) -> StoreResult<Option<Group>> {
    let read = |row: &Row<'_>| {
        Ok(Group {
            account: row.get(0)?,
            split: row.get(1)?,
            sender: row.get(2)?,
            direction: row.get(3)?,
            form: row.get(4)?,
            question_hash: row.get(5)?,
        })
    };
    let mut statement = conn.prepare_cached(NEXT_HABIT)?;
    let Some(last) = last else {
        let first = params![i64::MIN, "", "", 0, 0, ""];
        return Ok(statement.query_row(first, read).optional()?);
    };
    // SQLite starts to read at these values, and it would read all answers of the last habit
    // again. With one more character the start lies behind them, however many there are.
    let behind = format!("{}\u{1}", last.question_hash);
    let values = params![
        last.account,
        last.split,
        last.sender,
        direction_number(last.direction),
        last.form,
        behind
    ];
    Ok(statement.query_row(values, read).optional()?)
}

/// A hint that new questions of a split get now, and the choices that it rests on.
struct InForce {
    account: i64,
    split: String,
    hint: HintInUse,
    habits: BTreeMap<String, Tally>,
}

impl InForce {
    fn all(conn: &Connection) -> StoreResult<Vec<Self>> {
        let mut statement = conn.prepare_cached(
            "SELECT account_id,split_id FROM split_hint_uses WHERE state='in_use'",
        )?;
        let splits = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut all = Vec::new();
        for (account, split) in splits {
            all.extend(Self::read(conn, account, split)?);
        }
        Ok(all)
    }

    fn read(conn: &Connection, account: i64, split: String) -> StoreResult<Option<Self>> {
        if !allowed(conn, account)? {
            return Ok(None);
        }
        let Some(hint) = in_use(conn, account, &split)? else {
            return Ok(None);
        };
        let habits = tallies(conn, account, &split)?;
        Ok(Some(Self {
            account,
            split,
            hint,
            habits,
        }))
    }

    /// The groups whose answers with the hint should all decide.
    fn groups(&self) -> impl Iterator<Item = Group> {
        self.habits.iter().filter_map(|(sender, tally)| {
            Some(Group {
                account: self.account,
                split: self.split.clone(),
                sender: sender.clone(),
                direction: tally.direction()?,
                form: self.hint.form.number(),
                question_hash: self.hint.question_hash.clone(),
            })
        })
    }

    /// Whether a new question about mail of this sender would get the same words.
    fn covers(&self, group: &Group) -> bool {
        let habit = self.habits.get(&group.sender);
        self.account == group.account
            && self.split == group.split
            && self.hint.form.number() == group.form
            && self.hint.question_hash == group.question_hash
            && habit.and_then(|tally| tally.direction()) == Some(group.direction)
    }
}

/// Give the next answers of a group their right effect. Both answers to a question stand in its
/// row, so nothing goes to Jev. The lessons do not decide again: the question was open, so none of
/// them had decided it.
fn settle(tx: &Transaction<'_>, answers: &Unsettled) -> StoreResult<()> {
    let Unsettled { group, is_in_force } = answers;
    let page = next_page(tx, answers)?;
    // An older Rail does not know these rows. It can have asked again, about a newer text.
    let mut decide = tx.prepare_cached(
        "UPDATE split_predictions SET probability=?3
         WHERE thread_id=?1 AND split_id=?2 AND input_hash=?4 AND question_hash=?5",
    )?;
    let mut mark = tx.prepare_cached(
        "UPDATE split_hint_answers SET in_use=?3 WHERE thread_id=?1 AND split_id=?2",
    )?;
    for (id, answer, input_hash) in &page {
        decide.execute(params![
            id,
            group.split,
            answer,
            input_hash,
            group.question_hash
        ])?;
        mark.execute(params![id, group.split, is_in_force])?;
    }
    let ids: Vec<i64> = page.into_iter().map(|(id, ..)| id).collect();
    reproject_action(tx, &ids)
}

/// The next conversations of a group with the wrong effect.
fn next_page(conn: &Connection, answers: &Unsettled) -> StoreResult<Vec<(i64, f64, String)>> {
    let Unsettled { group, is_in_force } = answers;
    let mut statement = conn.prepare_cached(WRONG_EFFECT)?;
    let values = params![
        group.account,
        group.split,
        group.sender,
        direction_number(group.direction),
        group.form,
        group.question_hash,
        !is_in_force,
        PAGE
    ];
    let rows = statement.query_map(values, |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
