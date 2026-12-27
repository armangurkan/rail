//! The small steps that keep the answers with a hint in line with the choices of the person.
//!
//! The worker does one step in one write, so no other write waits long. Each step looks for its
//! work again under the lock, because a choice can come between the look and the write.

use std::collections::BTreeMap;

use rusqlite::{Connection, Transaction, params};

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
    let mut statement = conn.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM split_hint_accounts)
             OR EXISTS(SELECT 1 FROM split_hint_answers WHERE in_use=1)",
    )?;
    Ok(statement.query_row([], |row| row.get(0))?)
}

/// The answers of one habit: mail of one sender, whose questions had the same words.
#[derive(Clone)]
struct Group {
    account: i64,
    split: String,
    sender: String,
    direction: bool,
    form: i64,
    question_hash: String,
    /// Whether the answer with the hint decides about some of the mail, and about all of it.
    decides_some: bool,
    decides_all: bool,
}

/// A group in which some answers have the wrong effect.
struct Unsettled {
    group: Group,
    /// Whether the answers with the hint should decide now.
    is_in_force: bool,
}

/// The first group with an answer that has the wrong effect.
fn unsettled(conn: &Connection) -> StoreResult<Option<Unsettled>> {
    let mut statement = conn.prepare_cached(
        "SELECT account_id,split_id,sender,direction>0,form,question_hash,max(in_use),min(in_use)
         FROM split_hint_answers WHERE arm='hint'
         GROUP BY account_id,split_id,sender,direction,form,question_hash",
    )?;
    let groups = statement
        .query_map([], |row| {
            Ok(Group {
                account: row.get(0)?,
                split: row.get(1)?,
                sender: row.get(2)?,
                direction: row.get(3)?,
                form: row.get(4)?,
                question_hash: row.get(5)?,
                decides_some: row.get(6)?,
                decides_all: row.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for split in groups.chunk_by(|a, b| a.account == b.account && a.split == b.split) {
        let hint = InForce::read(conn, split[0].account, &split[0].split)?;
        for group in split {
            let is_in_force = hint.as_ref().is_some_and(|hint| hint.covers(group));
            let is_right = if is_in_force {
                group.decides_all
            } else {
                !group.decides_some
            };
            if !is_right {
                return Ok(Some(Unsettled {
                    group: group.clone(),
                    is_in_force,
                }));
            }
        }
    }
    Ok(None)
}

/// The hint that new questions of a split get now, and the choices that it rests on.
struct InForce {
    hint: HintInUse,
    habits: BTreeMap<String, Tally>,
}

impl InForce {
    fn read(conn: &Connection, account: i64, split: &str) -> StoreResult<Option<Self>> {
        if !allowed(conn, account)? {
            return Ok(None);
        }
        let Some(hint) = in_use(conn, account, split)? else {
            return Ok(None);
        };
        let habits = tallies(conn, account, split)?;
        Ok(Some(Self { hint, habits }))
    }

    /// Whether a new question about mail of this sender would get the same words.
    fn covers(&self, group: &Group) -> bool {
        let habit = self.habits.get(&group.sender);
        self.hint.form.number() == group.form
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

/// Conversations with the wrong effect: the answer that should decide, and the text that it is
/// about.
fn next_page(conn: &Connection, answers: &Unsettled) -> StoreResult<Vec<(i64, f64, String)>> {
    let Unsettled { group, is_in_force } = answers;
    let mut statement = conn.prepare_cached(
        "SELECT thread_id,CASE WHEN in_use THEN plain ELSE hinted END,input_hash
         FROM split_hint_answers
         WHERE account_id=?1 AND split_id=?2 AND sender=?3 AND direction=?4 AND form=?5
           AND question_hash=?6 AND arm='hint' AND in_use=?7
         LIMIT ?8",
    )?;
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
