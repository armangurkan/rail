//! Which question to Jev has a hint, and what the answer to it does.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};

use super::super::common::thread_ref;
use super::super::input::SENT_BY_ACCOUNT;
use super::super::personal::sign;
use super::super::schema::CURRENT_DECISION;
use super::super::types::{SplitStoreError, StoreResult};
use super::super::view;
use super::{HintInUse, allowed, doubts, evidence, in_use, installed};
use crate::splits::{
    HintArm, HintAsk, HintForm, InputHash, LeaseToken, RuleDecision, SplitId, SplitResolution,
    ThreadRef, ValidatedBatch,
};

/// One conversation in five gets the plain question only, so that Rail can compare both parts.
/// After many answers Rail takes this share for granted (`uses::asked`). The answers that are in
/// the store keep the older share after a change here, so the comparison must then start again.
pub(super) const PLAIN_ONE_IN: u32 = 5;

/// Splits into which a lesson or a trained vote filed conversation `?1`, and in which a hint is in
/// use since before a message that somebody sent to the person. Jev was not asked yet about the
/// present text. Until the worker prepares a changed conversation, its `input_hash` is still the
/// one of the older text.
///
/// The queue runs this for each conversation. The `+` hides the bound value from the planner of
/// SQLite. Without it, SQLite prepares the statement again each time that it comes out of the
/// statement cache, also in a store without statistics.
pub(in crate::store::splits) fn unasked_checks() -> String {
    format!(
        "SELECT m.split_id FROM split_hint_uses u
         JOIN split_definitions d
            ON d.id=u.split_id AND d.question_hash=u.question_hash AND d.enabled=1
         JOIN threads c ON c.id=+?1 AND c.account_id=u.account_id
            AND EXISTS(SELECT 1 FROM messages
              WHERE messages.thread_id=c.id AND messages.internal_date>=1000*u.decided_at
                AND messages.is_draft=0 AND NOT {SENT_BY_ACCOUNT})
         JOIN split_memberships m
            ON m.thread_id=c.id AND m.split_id=u.split_id AND m.source IN ('none','model')
         JOIN split_thread_state i ON i.thread_id=c.id
         WHERE u.state='in_use' AND {CURRENT_DECISION}
           AND NOT EXISTS(SELECT 1 FROM split_hint_answers h
             WHERE h.thread_id=m.thread_id AND h.split_id=m.split_id AND h.input_hash=i.input_hash
               AND h.question_hash=d.question_hash AND i.prepared_revision=i.dirty_revision)"
    )
}

/// What a hint tells Jev: where the person files the mail of this sender.
struct Habit {
    sender: String,
    direction: RuleDecision,
    form: HintForm,
}

/// The habit that a hint in use would name for this conversation. A choice for the conversation
/// itself does not count.
fn habit(conn: &Connection, thread: &ThreadRef, split: &str) -> StoreResult<Option<Habit>> {
    if !allowed(conn, thread.account_id)? {
        return Ok(None);
    }
    let Some(HintInUse { form, .. }) = in_use(conn, thread.account_id, split)? else {
        return Ok(None);
    };
    let Some(sender) = sender(conn, thread.thread_id)? else {
        return Ok(None);
    };
    let without = Some(thread.thread_id);
    let earlier = evidence::tally(conn, thread.account_id, split, &sender, without)?;
    let Some(included) = earlier.direction() else {
        return Ok(None);
    };
    let direction = match included {
        true => RuleDecision::Include,
        false => RuleDecision::Exclude,
    };
    Ok(Some(Habit {
        sender,
        direction,
        form,
    }))
}

/// The hint for one question about a conversation. `None`: the question is asked without a hint.
pub(in crate::store::splits) fn ask(
    conn: &Connection,
    thread: &ThreadRef,
    split: SplitId,
    is_open: bool,
) -> StoreResult<Option<HintAsk>> {
    let id = split.to_string();
    let Some(habit) = habit(conn, thread, &id)? else {
        return Ok(None);
    };
    let arm = match is_open {
        true if plain_part(thread.thread_id, &id) => HintArm::Plain,
        true => HintArm::Hint,
        false
            if is_unasked_check(conn, thread.thread_id, &id)?
                && doubts::help(conn, thread.account_id, &id)? =>
        {
            HintArm::Check
        }
        false => return Ok(None),
    };
    Ok(Some(HintAsk {
        sender: habit.sender,
        direction: habit.direction,
        form: habit.form,
        arm,
    }))
}

/// The sender that Rail pins for a conversation: that of the first received message.
fn sender(conn: &Connection, thread_id: i64) -> StoreResult<Option<String>> {
    Ok(conn
        .prepare_cached("SELECT anchor_sender FROM split_thread_state WHERE thread_id=?1")?
        .query_row([thread_id], |row| row.get(0))
        .optional()?
        .flatten())
}

/// The same search for one split, `?2`.
pub(in crate::store::splits) fn unasked_check() -> String {
    format!("{} AND m.split_id=+?2", unasked_checks())
}

fn is_unasked_check(conn: &Connection, thread_id: i64, split: &str) -> StoreResult<bool> {
    Ok(conn
        .prepare_cached(&unasked_check())?
        .exists(params![thread_id, split])?)
}

/// The same conversation stays in the same part, also after a restart.
pub(in crate::store::splits) fn plain_part(thread_id: i64, split: &str) -> bool {
    let digest: [u8; 32] = Sha256::digest(format!("{thread_id}:{split}")).into();
    let [first, second, third, fourth, ..] = digest;
    u32::from_be_bytes([first, second, third, fourth]).is_multiple_of(PLAIN_ONE_IN)
}

/// Splits into which a lesson or a trained vote filed this conversation, and about which Rail still
/// asks Jev.
pub(crate) fn checks(conn: &Connection, thread_id: i64) -> StoreResult<Vec<SplitId>> {
    if !installed(conn)? {
        return Ok(Vec::new());
    }
    let found = conn
        .prepare_cached(&unasked_checks())?
        .query_map([thread_id], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut wanted = Vec::new();
    if found.is_empty() {
        return Ok(wanted);
    }
    let thread = thread_ref(conn, thread_id)?.ok_or(SplitStoreError::NotFound)?;
    for split in found {
        if habit(conn, &thread, &split)?.is_some() && doubts::help(conn, thread.account_id, &split)?
        {
            wanted.push(split.parse().map_err(|_| SplitStoreError::InvalidInput)?);
        }
    }
    Ok(wanted)
}

/// What Rail learned about a hint belongs to the model of its test. When another model answers, the
/// use of each hint of this lease ends, and only a new test can start it again.
pub(in crate::store::splits) fn end_uses_of_another_model(
    tx: &Transaction<'_>,
    lease: &LeaseToken,
    model: &str,
    now: i64,
) -> StoreResult<()> {
    for split in lease.hints.keys() {
        tx.prepare_cached(
            "UPDATE split_hint_uses SET state='model_changed',decided_at=?4
             WHERE account_id=?1 AND split_id=?2 AND state='in_use' AND model<>?3",
        )?
        .execute(params![
            lease.thread.account_id,
            split.to_string(),
            model,
            now
        ])?;
    }
    Ok(())
}

/// Whether each answer to a hint belongs to a question of this lease.
pub(in crate::store::splits) fn fits(lease: &LeaseToken, batch: &ValidatedBatch) -> bool {
    batch.hinted.iter().all(|(split, answers)| {
        lease.hints.get(split).is_some_and(|ask| {
            ask.arm != HintArm::Plain
                && answers
                    .iter()
                    .all(|(form, answer)| *form == ask.form && (0.0..=1.0).contains(answer))
        })
    })
}

/// The hints of this lease that Rail would ask again in the same way. A choice of the person during
/// the request can change the habit or file the mail. Then only the plain answer counts.
pub(in crate::store::splits) fn standing(
    conn: &Connection,
    lease: &LeaseToken,
) -> StoreResult<BTreeMap<SplitId, HintAsk>> {
    let mut standing = BTreeMap::new();
    if lease.hints.is_empty() {
        return Ok(standing);
    }
    let resolutions = view::resolve_thread(conn, lease.thread.thread_id, &[])?;
    for (split, sent) in &lease.hints {
        let is_open = resolutions.get(split).is_some_and(SplitResolution::is_open);
        if ask(conn, &lease.thread, *split, is_open)?.as_ref() == Some(sent) {
            standing.insert(*split, sent.clone());
        }
    }
    Ok(standing)
}

/// What Jev said to the question with this hint.
pub(super) fn hinted(batch: &ValidatedBatch, split: SplitId, ask: &HintAsk) -> Option<f64> {
    batch.hinted.get(&split)?.get(&ask.form).copied()
}

/// The answer that decides each question: the one to the hint of an open question, else the plain
/// one.
pub(in crate::store::splits) fn deciding(
    batch: &ValidatedBatch,
    standing: &BTreeMap<SplitId, HintAsk>,
) -> BTreeMap<SplitId, f64> {
    let decide = |(split, plain): (&SplitId, &f64)| {
        let with_hint = standing
            .get(split)
            .filter(|ask| ask.arm == HintArm::Hint)
            .and_then(|ask| hinted(batch, *split, ask));
        (*split, with_hint.unwrap_or(*plain))
    };
    batch.answers.iter().map(decide).collect()
}

/// What Jev said to one question, and the doubt that starts with it.
#[derive(Default)]
struct Said {
    plain: Option<f64>,
    hinted: Option<f64>,
    doubted: Option<i64>,
}

/// Keep what Jev said to each question with a hint, and the doubts that start now. A question
/// without a hint has no row: an older row belongs to an older text.
pub(in crate::store::splits) fn record(
    tx: &Transaction<'_>,
    lease: &LeaseToken,
    batch: &ValidatedBatch,
    standing: &BTreeMap<SplitId, HintAsk>,
    doubts: &BTreeMap<SplitId, i64>,
    now: i64,
) -> StoreResult<()> {
    if !installed(tx)? {
        return Ok(());
    }
    for (split, plain) in &batch.answers {
        let kept = standing
            .get(split)
            .map(|ask| (ask, hinted(batch, *split, ask)))
            .filter(|(ask, hinted)| ask.arm != HintArm::Hint || hinted.is_some());
        if let Some((ask, hinted)) = kept {
            let of = (&lease.thread, &lease.input_hash);
            let said = Said {
                plain: Some(*plain),
                hinted,
                doubted: doubts.get(split).copied(),
            };
            store(tx, of, *split, ask, &said, now)?;
        } else {
            tx.prepare_cached("DELETE FROM split_hint_answers WHERE thread_id=?1 AND split_id=?2")?
                .execute(params![lease.thread.thread_id, split.to_string()])?;
        }
    }
    Ok(())
}

/// These checks are not asked. Their rows have no answer, so nobody asks about this text again.
pub(in crate::store::splits) fn give_up(
    tx: &Transaction<'_>,
    thread: &ThreadRef,
    input: &InputHash,
    asks: &BTreeMap<SplitId, HintAsk>,
    now: i64,
) -> StoreResult<()> {
    for (split, ask) in asks {
        store(tx, (thread, input), *split, ask, &Said::default(), now)?;
    }
    Ok(())
}

fn store(
    tx: &Transaction<'_>,
    (thread, input): (&ThreadRef, &InputHash),
    split: SplitId,
    ask: &HintAsk,
    said: &Said,
    now: i64,
) -> StoreResult<()> {
    let arm = match ask.arm {
        HintArm::Hint => "hint",
        HintArm::Plain => "plain",
        HintArm::Check => "check",
    };
    tx.prepare_cached(
        "INSERT OR REPLACE INTO split_hint_answers(thread_id,split_id,account_id,sender,direction,
            arm,form,input_hash,question_hash,plain,hinted,in_use,doubted,answered_at)
         SELECT ?1,id,?3,?4,?5,?6,?7,?8,question_hash,?9,?10,?11,?12,?13
         FROM split_definitions WHERE id=?2",
    )?
    .execute(params![
        thread.thread_id,
        split.to_string(),
        thread.account_id,
        ask.sender,
        sign(ask.direction),
        arm,
        ask.form.number(),
        input.as_str(),
        said.plain,
        said.hinted,
        said.doubted.is_some() || (ask.arm == HintArm::Hint && said.hinted.is_some()),
        said.doubted,
        now
    ])?;
    Ok(())
}

/// Forget the next hundred answers about splits that are not in the settings any more. `kept` is
/// the JSON list of the splits that are. Returns how many answers went.
pub(in crate::store::splits) fn forget_removed_splits(
    tx: &Transaction<'_>,
    kept: &str,
) -> StoreResult<usize> {
    if !installed(tx)? {
        return Ok(0);
    }
    let mut statement = tx.prepare_cached(
        "DELETE FROM split_hint_answers WHERE rowid IN (
             SELECT a.rowid
             FROM split_definitions d CROSS JOIN split_hint_answers a ON a.split_id=d.id
             WHERE d.id NOT IN (SELECT value FROM json_each(?1)) LIMIT 100)",
    )?;
    Ok(statement.execute([kept])?)
}
