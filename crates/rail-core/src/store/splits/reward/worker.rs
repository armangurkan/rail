use std::cell::LazyCell;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::{
    BanditModel, Events, MailEvidence, Policy, RuleDecision, SplitStoreError, StoreResult,
    ThreadRef, events, extract_with_evidence, mail_evidence, personal, record_training,
};
use crate::ops::daemon::SplitTrainingStatus;
use crate::splits::{PreparedInput, personalization};
use crate::store::splits::{
    common::{bump_view, consented, current_input, snapshot_read},
    hints::doubts::questions_vote,
    personal_review,
    schema::{has_local_decision, refresh_background_job},
    thread_ref, view,
};

/// No database connection or writer permit escapes the read snapshot.
pub(crate) struct Batch {
    account: i64,
    split: String,
    revision: i64,
    events: Events,
}

#[derive(Clone)]
pub struct Trained {
    account: i64,
    split: String,
    revision: i64,
    last: i64,
    weights: Option<Vec<u8>>,
    /// The training that gave these weights, and its length. A model without an example has none.
    fit: Option<(SplitTrainingStatus, Duration)>,
}

impl Batch {
    pub(crate) fn needs_fit(&self) -> bool {
        self.events.supported && !self.events.feedback.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn train(self) -> Trained {
        self.train_with_status().0
    }

    pub(crate) fn train_with_status(self) -> (Trained, Option<SplitTrainingStatus>) {
        if !self.needs_fit() {
            return (self.with_model(BanditModel::default()), None);
        }
        let begun = Instant::now();
        let model = BanditModel::fit(&self.events.feedback);
        let length = begun.elapsed();
        let signed_examples = model.update_count();
        let status = (signed_examples != 0).then(|| SplitTrainingStatus {
            backend: "cpu".into(),
            device_name: None,
            fallback_reason: None,
            signed_examples,
        });
        let mut trained = self.with_model(model);
        trained.fit = status.clone().map(|status| (status, length));
        (trained, status)
    }

    fn with_model(self, model: BanditModel) -> Trained {
        Trained {
            account: self.account,
            split: self.split,
            revision: self.revision,
            last: self.events.ordinals.last().copied().unwrap_or(0),
            weights: self.events.supported.then(|| model.encode()),
            fit: None,
        }
    }
}

pub(crate) fn candidate(conn: &Connection) -> StoreResult<Option<Batch>> {
    snapshot_read(conn, |conn| {
        let current = crate::store::splits::consent::current_sql("a");
        let scope = conn
            .prepare_cached(&format!(
                "SELECT m.account_id,m.split_id,m.wanted FROM split_reward_models m
            JOIN split_runtime r ON r.singleton=1 AND r.enabled=1 AND r.ready=1
            JOIN split_accounts a ON a.account_id=m.account_id
            WHERE {current} AND m.wanted<>m.active ORDER BY m.wanted LIMIT 1",
            ))?
            .query_row([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .optional()?;
        let Some((account, split, revision)) = scope else {
            return Ok(None);
        };
        let events = events(conn, (account, &split), i64::MAX, None, None, None)?;
        Ok(Some(Batch {
            account,
            split,
            revision,
            events,
        }))
    })
}

pub(crate) fn publish(tx: &Transaction<'_>, model: &Trained) -> StoreResult<bool> {
    let current = crate::store::splits::consent::current_sql("a");
    let changed =
        tx.prepare_cached(&format!(
            "UPDATE split_reward_models SET active=?3,last_ordinal=?4,weights=?5
        WHERE account_id=?1 AND split_id=?2 AND wanted=?3 AND active<>?3
        AND EXISTS(SELECT 1 FROM split_accounts a WHERE a.account_id=?1 AND {current})
        AND EXISTS(SELECT 1 FROM split_runtime WHERE singleton=1 AND enabled=1 AND ready=1)",
        ))?
        .execute(params![
            model.account,
            model.split,
            model.revision,
            model.last,
            model.weights
        ])? != 0;
    if changed {
        record_training(tx, (model.account, &model.split), model.fit.as_ref())?;
        personal_review::request(tx, model.account)?;
        bump_view(tx)?;
    }
    Ok(changed)
}

/// One coalesced point per thread, with an indexed Inbox cursor for overflow.
pub(crate) fn evidence_available(tx: &Transaction<'_>, thread: &ThreadRef) -> StoreResult<()> {
    if !tx
        .prepare_cached("SELECT 1 FROM split_reward_models WHERE account_id=?1 LIMIT 1")?
        .exists([thread.account_id])?
    {
        return Ok(());
    }
    // A previously presented vote cannot survive a change of factual context.
    tx.prepare_cached(
        "UPDATE split_memberships SET personal_revision=NULL,personal_opposition=NULL,
        reward_version=NULL WHERE thread_id=?1 AND reward_version IS NOT NULL",
    )?
    .execute([thread.thread_id])?;
    if tx
        .prepare_cached("UPDATE split_reward_recheck SET nonce=randomblob(16) WHERE thread_id=?1")?
        .execute([thread.thread_id])?
        != 0
    {
        return Ok(());
    }
    if tx
        .prepare_cached("SELECT 1 FROM split_reward_recheck LIMIT 1 OFFSET 255")?
        .exists([])?
    {
        if tx
            .prepare_cached("SELECT 1 FROM split_personal_reviews WHERE account_id=?1")?
            .exists([thread.account_id])?
        {
            tx.prepare_cached(
                "INSERT OR IGNORE INTO split_reward_overflow(account_id) VALUES(?1)",
            )?
            .execute([thread.account_id])?;
        } else {
            personal_review::request(tx, thread.account_id)?;
        }
    } else {
        tx.prepare_cached(
            "INSERT INTO split_reward_recheck(thread_id,nonce) VALUES(?1,randomblob(16))",
        )?
        .execute([thread.thread_id])?;
    }
    Ok(())
}

pub(crate) fn finish_overflow(conn: &Connection, account: i64) -> StoreResult<()> {
    if conn
        .prepare_cached("DELETE FROM split_reward_overflow WHERE account_id=?1")?
        .execute([account])?
        != 0
    {
        personal_review::request(conn, account)?;
    }
    Ok(())
}

#[derive(Clone)]
struct Vote {
    split: String,
    version: i64,
    witness: Option<(RuleDecision, i64)>,
}

#[derive(Clone)]
pub(crate) struct Scores {
    thread: ThreadRef,
    input_version: (i64, i64, Option<String>),
    fact: MailEvidence,
    votes: Vec<Vote>,
}

pub(crate) fn rescore(conn: &Connection, input: &PreparedInput) -> StoreResult<Option<Scores>> {
    let thread = &input.thread;
    let mut query = conn.prepare_cached(
        "SELECT split_id FROM split_reward_models
        WHERE account_id=?1 AND active=wanted AND weights IS NOT NULL ORDER BY split_id LIMIT 20",
    )?;
    let scopes = query
        .query_map([thread.account_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if scopes.is_empty() {
        return Ok(None);
    }
    let fact = mail_evidence::for_thread(conn, thread)?;
    let input_version = current_input(conn, thread.thread_id)?.ok_or(SplitStoreError::Conflict)?;
    let mail = &input.canonical;
    let features = extract_with_evidence(mail, fact);
    let words = LazyCell::new(|| personalization::extract(mail));
    let mut votes = Vec::with_capacity(scopes.len());
    for split in scopes {
        let Some(policy) = Policy::read(conn, thread.account_id, &split)? else {
            continue;
        };
        let mut witness = features
            .as_ref()
            .map(|f| policy.vote(conn, thread, &split, (f, mail)))
            .transpose()?
            .flatten();
        if let Some((vote, _)) = witness
            && let Some(words) = &*words
            && policy.is_overruled(conn, thread, &split, (words, mail), vote)?
        {
            witness = None;
        }
        votes.push(Vote {
            split,
            version: policy.active,
            witness,
        });
    }
    Ok(Some(Scores {
        thread: thread.clone(),
        input_version,
        fact,
        votes,
    }))
}

pub(crate) fn apply_scores(tx: &Transaction<'_>, scores: &Scores) -> StoreResult<bool> {
    let thread = &scores.thread;
    if thread_ref(tx, thread.thread_id)?.as_ref() != Some(thread)
        || !consented(tx, thread.account_id)?
        || !view::eligible_thread(tx, thread.thread_id)?
        || mail_evidence::for_thread(tx, thread)? != scores.fact
        || current_input(tx, thread.thread_id)?.as_ref() != Some(&scores.input_version)
    {
        return Ok(false);
    }
    let mut changed = false;
    for vote in &scores.votes {
        if !vote_is_current(tx, thread, vote)? {
            continue;
        }
        if let Some(witness) = vote.witness
            && questions_vote(tx, thread, &vote.split, witness)?
        {
            continue;
        }
        let signed = vote
            .witness
            .map(|(label, ordinal)| personal::sign(label) * ordinal);
        let count=tx.prepare_cached("UPDATE split_memberships SET personal_revision=?3,
              personal_opposition=(SELECT CASE WHEN ?3 IS NULL THEN NULL WHEN ?3>0 THEN last_exclude ELSE last_include END
                 FROM split_personal_scopes WHERE account_id=?4 AND split_id=?2),
              reward_version=CASE WHEN ?3 IS NULL THEN NULL ELSE ?5 END
              WHERE thread_id=?1 AND split_id=?2 AND source IN ('none','model')
                AND (?3 IS NOT NULL OR reward_version IS NOT NULL)
                AND (personal_revision IS NOT ?3 OR reward_version IS NOT CASE WHEN ?3 IS NULL THEN NULL ELSE ?5 END
                 OR personal_opposition IS NOT (SELECT CASE WHEN ?3 IS NULL THEN NULL WHEN ?3>0 THEN last_exclude ELSE last_include END
                     FROM split_personal_scopes WHERE account_id=?4 AND split_id=?2))")?
            .execute(params![thread.thread_id,vote.split,signed,thread.account_id,vote.version])?;
        if let Some((_, ordinal)) = vote.witness {
            tx.prepare_cached(
                "UPDATE split_personal_examples SET used=1 WHERE ordinal=?1 AND used=0",
            )?
            .execute([ordinal])?;
            changed |= tx
                .prepare_cached(
                    "UPDATE split_thread_state SET personal_input_revision=dirty_revision
                WHERE thread_id=?1 AND personal_input_revision IS NOT dirty_revision",
                )?
                .execute([thread.thread_id])?
                != 0;
        }
        changed |= count != 0;
    }
    Ok(changed)
}

fn vote_is_current(tx: &Transaction<'_>, thread: &ThreadRef, vote: &Vote) -> StoreResult<bool> {
    let current = tx
            .prepare_cached(
                "SELECT active FROM split_reward_models WHERE account_id=?1 AND split_id=?2 AND active=wanted",
            )?
            .query_row(params![thread.account_id, vote.split], |r| {
                r.get::<_, i64>(0)
            })
        .optional()?;
    Ok(current.is_some_and(|version| version != 0 && version == vote.version))
}

#[derive(Clone)]
pub struct Point {
    id: i64,
    nonce: Vec<u8>,
    /// The state of the lessons that the votes were compared with.
    lessons: i64,
    scores: Option<Scores>,
}

pub(crate) fn pending_point(conn: &Connection) -> StoreResult<Option<Point>> {
    snapshot_read(conn, |conn| {
        let first=conn.prepare_cached("SELECT q.thread_id,q.nonce FROM split_reward_recheck q
            JOIN split_runtime r ON r.singleton=1 AND r.enabled=1 AND r.ready=1 ORDER BY q.thread_id LIMIT 1")?
            .query_row([],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,Vec<u8>>(1)?))).optional()?;
        let Some((id, nonce)) = first else {
            return Ok(None);
        };
        let scores = if let Some(thread) = thread_ref(conn, id)?
            && consented(conn, thread.account_id)?
            && view::eligible_thread(conn, id)?
            && let Some(input) = personal::bounded_input(conn, &thread)?
        {
            rescore(conn, &input)?
        } else {
            None
        };
        Ok(Some(Point {
            id,
            nonce,
            lessons: personal_review::lesson_clock(conn)?,
            scores,
        }))
    })
}

/// `false`: the mail or a lesson changed meanwhile. The point stays, and the worker computes it
/// again.
pub(crate) fn apply_point(tx: &Transaction<'_>, point: &Point) -> StoreResult<bool> {
    if personal_review::lesson_clock(tx)? != point.lessons {
        return Ok(false);
    }
    if tx
        .prepare_cached(
            "DELETE FROM split_reward_recheck WHERE thread_id=?1 AND nonce=?2
        AND EXISTS(SELECT 1 FROM split_runtime WHERE singleton=1 AND enabled=1 AND ready=1)",
        )?
        .execute(params![point.id, point.nonce])?
        == 0
    {
        return Ok(false);
    }
    let had_decision = has_local_decision(tx, point.id)?;
    if let Some(scores) = &point.scores
        && apply_scores(tx, scores)?
    {
        refresh_background_job(tx, point.id, had_decision)?;
        bump_view(tx)?;
    }
    Ok(true)
}
