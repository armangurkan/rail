//! Jev says with a hint the opposite of a lesson or of a trained vote. The mail stays in the Inbox
//! and waits for a word of the person.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::answers::hinted;
use super::evidence::OWN;
use super::installed;
use crate::error::ErrorClass;
use crate::ops::splits::{WaitingConversation, WaitingMail};
use crate::splits::{
    HintArm, HintAsk, LeaseToken, PreparedInput, ResolutionKind, RuleDecision, SplitId, ThreadRef,
    ValidatedBatch, kind_of_answer,
};
use crate::store::splits::common::{runtime, thread_ref};
use crate::store::splits::personal::{self, decision, sign};
use crate::store::splits::rules::decision_word;
use crate::store::splits::types::{SplitStoreError, StoreResult};
use crate::store::splits::{reward, view};

/// After this many answers of the person against Jev, its doubts must be right at least as often
/// as they are wrong.
const WRONG_DOUBTS: i64 = 3;

/// Most mail leaves the Inbox without an answer, and its doubt stays in the store. So the number of
/// doubts grows for years, and Rail looks only at the newest ones.
const NEWEST: i64 = 200;

/// A window that shows one waiting conversation can name another one.
const NAMED: i64 = 2;

/// Whether the doubts of Jev help in this split. When the person says too often that the lesson was
/// right, they only disturb, and Rail asks no more checks there. The next test of the hint starts
/// the count again. Doubts that ended count too. An answer about a doubt behind the newest ones
/// does not count.
pub(in crate::store::splits) fn help(
    conn: &Connection,
    account: i64,
    split: &str,
) -> StoreResult<bool> {
    let (wrong, right): (i64, i64) = conn
        .prepare_cached(&help_sql())?
        .query_row(params![account, split, NEWEST], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    Ok(wrong < WRONG_DOUBTS || wrong <= right)
}

/// From the doubts to their choices, because a split can have a lot of choices and no doubt.
pub(in crate::store::splits) fn help_sql() -> String {
    format!(
        "SELECT count(*) FILTER (WHERE (r.decision='include')=(h.doubted>0)),
            count(*) FILTER (WHERE (r.decision='include')<>(h.doubted>0))
         FROM (SELECT thread_id,split_id,doubted FROM split_hint_answers
               WHERE account_id=?1 AND split_id=?2 AND doubted IS NOT NULL
                 AND answered_at>=(SELECT decided_at FROM split_hint_uses
                                   WHERE account_id=?1 AND split_id=?2)
               ORDER BY answered_at DESC LIMIT ?3) h
         CROSS JOIN split_rules r ON r.thread_id=h.thread_id AND r.split_id=h.split_id AND {OWN}"
    )
}

/// The doubts that this answer starts. Each value is the number of the newest choice of now, with
/// the sign of the lesson.
pub(in crate::store::splits) fn starting(
    conn: &Connection,
    lease: &LeaseToken,
    batch: &ValidatedBatch,
    standing: &BTreeMap<SplitId, HintAsk>,
) -> StoreResult<BTreeMap<SplitId, i64>> {
    let mut doubts = BTreeMap::new();
    for (split, ask) in standing {
        if ask.arm != HintArm::Check {
            continue;
        }
        let with_hint = hinted(batch, *split, ask);
        let (Some(plain), Some(with_hint)) = (batch.answers.get(split), with_hint) else {
            continue;
        };
        if let Some(lesson) = lesson(conn, lease.thread.thread_id, *split)?
            && speaks_against(lesson, with_hint, *plain)
        {
            let newest = runtime(conn)?.rules_revision.0;
            doubts.insert(*split, sign(lesson) * newest);
        }
    }
    Ok(doubts)
}

/// Where a lesson or a trained vote files this conversation. The caller knows that it still holds.
fn lesson(conn: &Connection, thread_id: i64, split: SplitId) -> StoreResult<Option<RuleDecision>> {
    let revision: Option<i64> = conn
        .prepare_cached(
            "SELECT personal_revision FROM split_memberships WHERE thread_id=?1 AND split_id=?2",
        )?
        .query_row(params![thread_id, split.to_string()], |row| row.get(0))
        .optional()?
        .flatten();
    revision.map(|signed| decision(signed.signum())).transpose()
}

/// With the hint Jev is sure of the opposite, and without it Jev is not sure of the same. The plain
/// answer alone starts no doubt: it is against many choices of the person too.
fn speaks_against(lesson: RuleDecision, with_hint: f64, plain: f64) -> bool {
    let (same, opposite) = match lesson {
        RuleDecision::Include => (ResolutionKind::Included, ResolutionKind::Excluded),
        RuleDecision::Exclude => (ResolutionKind::Excluded, ResolutionKind::Included),
    };
    kind_of_answer(with_hint) == opposite && kind_of_answer(plain) != same
}

/// From now on the plain answer of Jev decides about this mail, and no lesson files it. A lesson
/// that keeps the mail out goes on, because then the mail is in the Inbox already.
pub(in crate::store::splits) fn hold(
    tx: &Transaction<'_>,
    thread_id: i64,
    doubts: &BTreeMap<SplitId, i64>,
) -> StoreResult<()> {
    let mut release = tx.prepare_cached(
        "UPDATE split_memberships
         SET personal_revision=NULL,personal_opposition=NULL,reward_version=NULL
         WHERE thread_id=?1 AND split_id=?2",
    )?;
    for (split, _) in doubts.iter().filter(|(_, doubted)| **doubted > 0) {
        release.execute(params![thread_id, split.to_string()])?;
    }
    Ok(())
}

/// The effect of a doubt about this mail changed, so what the lessons and the trained votes said
/// before does not count. The lessons decide now, and the worker computes the votes again. When
/// the mail cannot be read, nothing can decide, and nothing changes.
pub(in crate::store::splits) fn decide_again(
    tx: &Transaction<'_>,
    thread_id: i64,
) -> StoreResult<()> {
    let Some(thread) = thread_ref(tx, thread_id)? else {
        return Ok(());
    };
    // Mail that comes back into the Inbox is decided then.
    if !view::eligible_thread(tx, thread_id)? {
        return Ok(());
    }
    let Some(input) = readable(tx, &thread)? else {
        return Ok(());
    };
    reward::evidence_available(tx, &thread)?;
    personal::classify(tx, &thread, &input.canonical)
}

/// One mail that can never be read must not stop the end of the other doubts. When the disk fails,
/// SQLite ends the transaction by itself, and that is no fault of the mail.
fn readable(tx: &Transaction<'_>, thread: &ThreadRef) -> StoreResult<Option<PreparedInput>> {
    match personal::bounded_input(tx, thread) {
        Err(error) if error.class() == ErrorClass::Permanent && !tx.is_autocommit() => {
            tracing::warn!(
                code = error.code(),
                "a mail cannot be read, so the lessons do not decide about it again"
            );
            Ok(None)
        }
        input => input,
    }
}

/// Whether the person filed this conversation in this way after a doubt started. A choice for a
/// sender or a domain names no conversation.
pub(in crate::store::splits) const CHOICE_AFTER: &str = "SELECT 1 FROM split_rules
     WHERE thread_id=?1 AND split_id=?2 AND decision=?3 AND revision>?4 AND updated_at>=?5";

/// A doubt about mail that a lesson would file into a split.
pub(in crate::store::splits) struct Doubt<'a> {
    split: &'a str,
    /// The number of the newest choice when the doubt started.
    revision: i64,
    at: i64,
}

impl Doubt<'_> {
    /// Whether the person filed this other conversation in this way after the doubt started. The
    /// number of the choice does not say it alone: an Undo writes an older choice again, with a new
    /// number and with its old time. The lesson does not say it at all: Rail writes the lesson of
    /// an old choice again too.
    pub(in crate::store::splits) fn has_later_choice(
        &self,
        conn: &Connection,
        thread_id: i64,
        choice: RuleDecision,
    ) -> StoreResult<bool> {
        Ok(conn.prepare_cached(CHOICE_AFTER)?.exists(params![
            thread_id,
            self.split,
            decision_word(Some(choice)),
            self.revision,
            self.at
        ])?)
    }
}

/// The doubt that stands for the present text and question.
fn standing<'a>(
    conn: &Connection,
    thread_id: i64,
    split: &'a str,
) -> StoreResult<Option<Doubt<'a>>> {
    if !installed(conn)? {
        return Ok(None);
    }
    let mut statement = conn.prepare_cached(
        "SELECT h.doubted,h.answered_at FROM split_hint_answers h
         JOIN split_thread_state s ON s.thread_id=h.thread_id AND s.input_hash=h.input_hash
         JOIN split_definitions d ON d.id=h.split_id AND d.question_hash=h.question_hash
         WHERE h.thread_id=?1 AND h.split_id=?2 AND h.in_use=1 AND h.doubted>0",
    )?;
    let doubt = |row: &rusqlite::Row<'_>| {
        Ok(Doubt {
            split,
            revision: row.get(0)?,
            at: row.get(1)?,
        })
    };
    Ok(statement
        .query_row(params![thread_id, split], doubt)
        .optional()?)
}

/// What the choices of the person say about a mail, and which of them decides. `decide` looks at
/// all of them, or only at those from after a doubt. While a doubt stands, the mail goes into the
/// split only when those say so alone. "Not in this split" is what Jev says too, so nothing blocks
/// it.
pub(in crate::store::splits) fn respecting_doubt(
    conn: &Connection,
    thread: &ThreadRef,
    split: &str,
    decide: impl Fn(Option<&Doubt<'_>>) -> StoreResult<Option<(RuleDecision, i64)>>,
) -> StoreResult<Option<(RuleDecision, i64)>> {
    let found = decide(None)?;
    if !matches!(found, Some((RuleDecision::Include, _))) {
        return Ok(found);
    }
    let Some(doubt) = standing(conn, thread.thread_id, split)? else {
        return Ok(found);
    };
    decide(Some(&doubt))
}

/// Whether Jev questioned this vote after the worker computed it. The worker computes votes without
/// the write lock, so an answer of Jev can come before the vote is written. `answer` is the ordinal
/// of the answer that supports the vote.
pub(in crate::store::splits) fn questions_vote(
    conn: &Connection,
    thread: &ThreadRef,
    split: &str,
    (vote, answer): (RuleDecision, i64),
) -> StoreResult<bool> {
    if vote != RuleDecision::Include {
        return Ok(false);
    }
    let Some(doubt) = standing(conn, thread.thread_id, split)? else {
        return Ok(false);
    };
    let about: Option<i64> = conn
        .prepare_cached("SELECT thread_id FROM split_personal_examples WHERE ordinal=?1")?
        .query_row([answer], |row| row.get(0))
        .optional()?;
    Ok(match about {
        Some(other) => !doubt.has_later_choice(conn, other, vote)?,
        None => true,
    })
}

/// The sign `+` keeps SQLite from the index of the doubts, which holds those of all mail.
pub(in crate::store::splits) const UNREAD: &str = "SELECT 1 FROM split_hint_answers h
     JOIN split_thread_state s ON s.thread_id=h.thread_id AND s.input_hash=h.input_hash
     WHERE h.thread_id=?1 AND +h.in_use=1 AND h.doubted IS NOT NULL
       AND s.dirty_revision<>s.prepared_revision";

/// Whether a doubt holds, and the mail changed since. The queue must read the mail then, also when
/// no question is open: the doubt belongs to the older text.
pub(in crate::store::splits) fn unread(conn: &Connection, thread_id: i64) -> StoreResult<bool> {
    if !installed(conn)? {
        return Ok(false);
    }
    Ok(conn.prepare_cached(UNREAD)?.exists([thread_id])?)
}

/// The conversations in the Inbox about which Jev and a lesson disagree, and about which the person
/// has not decided yet, newest mail first. Each one counts once, however many splits it is about.
pub(crate) fn waiting(conn: &Connection, accounts: &[i64]) -> StoreResult<WaitingMail> {
    let mut mail = WaitingMail::default();
    if !installed(conn)? {
        return Ok(mail);
    }
    let mut statement = conn.prepare_cached(&waiting_sql())?;
    let mut rows = statement.query(params![serde_json::to_string(accounts)?, NAMED, NEWEST])?;
    while let Some(row) = rows.next()? {
        let split: String = row.get(1)?;
        mail.total = row.get(3)?;
        mail.first.push(WaitingConversation {
            thread: thread_ref(conn, row.get(0)?)?.ok_or(SplitStoreError::NotFound)?,
            subject: row.get(2)?,
            split_id: split.parse().map_err(|_| SplitStoreError::InvalidInput)?,
        });
    }
    Ok(mail)
}

/// The person has not answered this doubt. `h` is the doubt, and `m` the place of its mail in the
/// split.
pub(super) const UNANSWERED: &str = "m.source IN ('none','model')
     AND (h.doubted>0 AND m.personal_revision IS NULL OR h.doubted<0 AND m.personal_revision<0)";

/// From the newest doubts to their mail. A doubt that holds the mail in the Inbox released its
/// lesson, and any other lesson came later. The list does not ask the lessons again, so the mail
/// also waits when its lesson is gone. A lesson that keeps the mail out of the split stays at the
/// mail, and without it there is nothing to ask.
pub(in crate::store::splits) fn waiting_sql() -> String {
    let inbox = view::inbox_eligible_sql();
    format!(
        "SELECT h.thread_id,min(h.split_id),t.subject,count(*) OVER ()
         FROM json_each(?1) a
         CROSS JOIN split_hint_answers h ON h.account_id=a.value AND h.doubted IS NOT NULL
            AND h.in_use=1 AND h.answered_at>=(SELECT min(answered_at) FROM (
                SELECT answered_at FROM split_hint_answers
                WHERE account_id=a.value AND doubted IS NOT NULL AND in_use=1
                ORDER BY answered_at DESC LIMIT ?3))
         CROSS JOIN split_thread_state s ON s.thread_id=h.thread_id AND s.input_hash=h.input_hash
         CROSS JOIN split_definitions d
            ON d.id=h.split_id AND d.question_hash=h.question_hash AND d.enabled=1
         CROSS JOIN split_memberships m
            ON m.thread_id=h.thread_id AND m.split_id=h.split_id
         CROSS JOIN threads t ON t.id=h.thread_id
         WHERE {UNANSWERED} AND {inbox}
         GROUP BY h.thread_id
         ORDER BY t.last_date DESC,t.id DESC LIMIT ?2"
    )
}
