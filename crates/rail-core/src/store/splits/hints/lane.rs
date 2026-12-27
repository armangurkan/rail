//! The lane of the test: questions about mail that the person filed already. Most of it is not in
//! the Inbox, so the queue for mail refuses it. The lane has its own claim. It shares the lease,
//! the daily limit and the handling of an outage with the queue.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use uuid::Uuid;

use super::evidence::stands;
use super::{allowed, budget_has_room};
use crate::splits::input::ACTIVE_QUESTION_TEMPLATE;
use crate::splits::jev::every_hint_fits;
use crate::splits::{
    ClaimedEvaluation, EvaluationRequest, HintForm, LeasePurpose, LeaseToken, PreparedInput,
    QuestionHash, SplitId, ThreadRef, ValidatedBatch, question_id, with_habit,
};
use crate::store::splits::common::{
    atomic, bump_view, check_thread, current_input, runtime, snapshot_read, thread_ref,
};
use crate::store::splits::types::StoreResult;
use crate::store::splits::{FailureKind, SplitStoreError, jobs, recovery, status};

/// How long a row rests after each try, in seconds. After the third try it fails.
const TEST_WAITS: [i64; 3] = [60 * 60, 24 * 60 * 60, 60 * 60];

const TRIES: i64 = 3;

/// The splits of one request. Each has three questions, and Jev takes 20 questions.
const TEST_SPLITS: usize = 6;

/// A row of a running test that waits for its answer. The split has the question of the test.
struct Waiting {
    split: SplitId,
    question: String,
    question_hash: QuestionHash,
    input: String,
    included: bool,
    tries: i64,
}

/// What the queue for mail says about a conversation that a test wants to ask.
enum Place {
    /// Nothing in the queue needs it.
    Free,
    /// Its last request failed for good. The window shows that, and the person can try it again.
    Failed,
}

/// The next conversation of a running test that may be asked now.
pub(crate) fn due_test(
    conn: &Connection,
    accounts: &[i64],
    now: i64,
) -> StoreResult<Option<ThreadRef>> {
    snapshot_read(conn, |conn| {
        if !is_sorting(conn)? {
            return Ok(None);
        }
        let mut agreed = Vec::new();
        for account in accounts {
            if allowed(conn, *account)? {
                agreed.push(*account);
            }
        }
        if agreed.is_empty() || !may_ask(conn, now)? {
            return Ok(None);
        }
        // One request of a test at a time, so tests never take every place from new mail.
        let next: Option<i64> = conn
            .prepare_cached(
                "SELECT t.thread_id FROM split_hint_uses u
                 JOIN split_hint_tests t ON t.account_id=u.account_id AND t.split_id=u.split_id
                     AND t.state='waiting' AND t.next_at<=?2
                 JOIN split_definitions d ON d.id=u.split_id AND d.enabled=1
                     AND d.question_hash=u.question_hash
                 LEFT JOIN split_jobs j ON j.thread_id=t.thread_id
                 WHERE u.state='testing' AND u.account_id IN (SELECT value FROM json_each(?1))
                 AND (j.thread_id IS NULL OR (j.suspended=0 AND j.state='error')
                     OR (j.suspended=1 AND j.next_attempt_at<=?2
                         AND (j.state<>'leased' OR j.lease_until<=?2)))
                 AND NOT EXISTS (SELECT 1 FROM split_jobs l
                     WHERE l.state='leased' AND l.suspended=1 AND l.lease_until>?2)
                 ORDER BY u.decided_at,t.next_at,t.thread_id LIMIT 1",
            )?
            .query_row(params![serde_json::to_string(&agreed)?, now], |row| {
                row.get(0)
            })
            .optional()?;
        next.map_or(Ok(None), |id| thread_ref(conn, id))
    })
}

/// Whether Rail may send mail to Jev at all: sorting is on and ready, and the key works.
fn is_sorting(conn: &Connection) -> StoreResult<bool> {
    let state = runtime(conn)?;
    Ok(state.enabled && state.ready && status::pause(conn)?.is_none())
}

/// A test takes at most half of the daily limit. It rests while the provider does not answer, or
/// while the provider wants Rail to wait.
fn may_ask(conn: &Connection, now: i64) -> StoreResult<bool> {
    Ok(budget_has_room(conn, now)?
        && status::provider_retry_after(conn, now)?.is_none()
        && recovery::hold(conn, now, None)?.is_none())
}

/// Whether a running test wants to ask about this conversation. Only then may the worker read a
/// text that is not in the Inbox.
pub(in crate::store::splits) fn is_waiting(
    conn: &Connection,
    thread: &ThreadRef,
) -> StoreResult<bool> {
    Ok(allowed(conn, thread.account_id)?
        && conn
            .prepare_cached(
                "SELECT 1 FROM split_hint_tests t JOIN split_hint_uses u
                 ON u.account_id=t.account_id AND u.split_id=t.split_id AND u.state='testing'
                 WHERE t.thread_id=?1 AND t.account_id=?2 AND t.state='waiting'",
            )?
            .exists(params![thread.thread_id, thread.account_id])?)
}

/// Lease the waiting questions of one conversation. Without an `input` nobody can read the
/// conversation any more, and its rows fail.
pub(in crate::store::splits) fn claim(
    tx: &Transaction<'_>,
    thread: &ThreadRef,
    input: Option<&PreparedInput>,
    now: i64,
) -> StoreResult<Option<ClaimedEvaluation>> {
    atomic(tx, || {
        if !is_open(tx, thread, now)? {
            return Ok(None);
        }
        let Some(place) = place(tx, thread, now)? else {
            return Ok(None);
        };
        let rows = waiting(tx, thread, now)?;
        let Some(input) = input else {
            end(tx, thread, &rows)?;
            return Ok(None);
        };
        // A message came after the worker read the text. The next look reads it again.
        let dirty = current_input(tx, thread.thread_id)?.map(|(dirty, ..)| dirty);
        if dirty != Some(input.expected_dirty_revision) {
            return Ok(None);
        }
        let (mut asked, over): (Vec<_>, Vec<_>) = rows
            .into_iter()
            .partition(|row| row.tries < TRIES && row.input == input.canonical.hash.as_str());
        end(tx, thread, &over)?;
        if matches!(place, Place::Failed) {
            count_try(tx, thread, asked.iter().map(|row| &row.split), now)?;
            asked.retain(|row| row.tries + 1 >= TRIES);
            end(tx, thread, &asked)?;
            return Ok(None);
        }
        let Some(request) = request_with_room(tx, input, &mut asked)? else {
            return Ok(None);
        };
        lease(tx, input, &asked, request, now).map(Some)
    })
}

/// Whether Rail may ask Jev now about a filed conversation of this account.
fn is_open(conn: &Connection, thread: &ThreadRef, now: i64) -> StoreResult<bool> {
    match check_thread(conn, thread) {
        Err(SplitStoreError::Conflict) => return Ok(false),
        checked => checked?,
    }
    Ok(is_sorting(conn)? && allowed(conn, thread.account_id)? && may_ask(conn, now)?)
}

/// `None`: the queue goes first, or a request runs for this conversation or for another test.
fn place(conn: &Connection, thread: &ThreadRef, now: i64) -> StoreResult<Option<Place>> {
    let (live, tests): (i64, i64) = conn.query_row(
        "SELECT count(*),coalesce(sum(suspended),0) FROM split_jobs
         WHERE state='leased' AND lease_until>?1",
        [now],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if live >= jobs::LIVE_LEASES || tests > 0 {
        return Ok(None);
    }
    Ok(match jobs::job(conn, thread.thread_id)? {
        None => Some(Place::Free),
        Some(job) if job.suspended => (job.due <= now).then_some(Place::Free),
        Some(job) => (job.state == "error").then_some(Place::Failed),
    })
}

/// The rows of this conversation that are due, the oldest test first.
fn waiting(conn: &Connection, thread: &ThreadRef, now: i64) -> StoreResult<Vec<Waiting>> {
    let mut statement = conn.prepare_cached(
        "SELECT t.split_id,t.input_hash,t.direction>0,t.tries,d.question,d.question_hash
         FROM split_hint_tests t
         JOIN split_hint_uses u ON u.account_id=t.account_id AND u.split_id=t.split_id
             AND u.state='testing'
         JOIN split_definitions d ON d.id=u.split_id AND d.enabled=1
             AND d.question_hash=u.question_hash
         WHERE t.thread_id=?1 AND t.account_id=?2 AND t.state='waiting' AND t.next_at<=?3
         ORDER BY u.decided_at,t.split_id",
    )?;
    let rows = statement.query_map(params![thread.thread_id, thread.account_id, now], |row| {
        let ids: (String, String) = (row.get(0)?, row.get(5)?);
        Ok((ids, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
    })?;
    let mut waiting = Vec::new();
    for row in rows {
        let ((split, hash), input, included, tries, question) = row?;
        waiting.push(Waiting {
            split: split.parse().map_err(|_| SplitStoreError::InvalidInput)?,
            question_hash: hash.parse().map_err(|_| SplitStoreError::InvalidInput)?,
            question,
            input,
            included,
            tries,
        });
    }
    Ok(waiting)
}

/// These rows get no answer any more. The worker and the window look at a test again only when the
/// view changed.
fn end(tx: &Transaction<'_>, thread: &ThreadRef, rows: &[Waiting]) -> StoreResult<()> {
    let mut end = tx.prepare_cached(
        "UPDATE split_hint_tests SET state='failed' WHERE thread_id=?1 AND split_id=?2",
    )?;
    for row in rows {
        end.execute(params![thread.thread_id, row.split.to_string()])?;
    }
    if !rows.is_empty() {
        bump_view(tx)?;
    }
    Ok(())
}

/// One more try for each of these rows, and the rest after it.
fn count_try<'a>(
    tx: &Transaction<'_>,
    thread: &ThreadRef,
    splits: impl Iterator<Item = &'a SplitId>,
    now: i64,
) -> StoreResult<()> {
    let [first, second, third] = TEST_WAITS.map(|rest| now.saturating_add(rest));
    let mut count = tx.prepare_cached(
        "UPDATE split_hint_tests SET tries=tries+1,
             next_at=CASE tries WHEN 0 THEN ?3 WHEN 1 THEN ?4 ELSE ?5 END
         WHERE thread_id=?1 AND split_id=?2 AND state='waiting'",
    )?;
    for split in splits {
        let id = split.to_string();
        count.execute(params![thread.thread_id, id, first, second, third])?;
    }
    Ok(())
}

/// The questions of as many splits as have room in one request. The others wait for the next one.
/// A split that has no room even alone gets no answer.
fn request_with_room(
    tx: &Transaction<'_>,
    input: &PreparedInput,
    asked: &mut Vec<Waiting>,
) -> StoreResult<Option<EvaluationRequest>> {
    asked.truncate(TEST_SPLITS);
    while !asked.is_empty() {
        let request = request(input, asked);
        if every_hint_fits(&request) {
            return Ok(Some(request));
        }
        if asked.len() == 1 {
            end(tx, &input.thread, asked)?;
        }
        asked.pop();
    }
    Ok(None)
}

/// The plain question of each split, and the same question with each form of the hint.
fn request(input: &PreparedInput, asked: &[Waiting]) -> EvaluationRequest {
    let mut request = EvaluationRequest {
        collect_mail_evidence: false,
        state: input.canonical.state.clone(),
        questions: BTreeMap::new(),
        hinted: BTreeMap::new(),
    };
    for row in asked {
        let question = ACTIVE_QUESTION_TEMPLATE.compile(&row.question);
        for form in HintForm::ALL {
            let hinted = with_habit(&question, form, row.included);
            request.hinted.insert(question_id(row.split, form), hinted);
        }
        request.questions.insert(row.split.question_id(), question);
    }
    request
}

/// The job of a test stays suspended, so the queue does not see it.
fn lease(
    tx: &Transaction<'_>,
    input: &PreparedInput,
    asked: &[Waiting],
    request: EvaluationRequest,
    now: i64,
) -> StoreResult<ClaimedEvaluation> {
    tx.prepare_cached(
        "INSERT INTO split_jobs(thread_id,state,suspended) VALUES(?1,'queued',1)
         ON CONFLICT(thread_id) DO NOTHING",
    )?
    .execute([input.thread.thread_id])?;
    let questions = asked.iter();
    let lease = LeaseToken {
        thread: input.thread.clone(),
        lease_id: Uuid::new_v4(),
        generation: runtime(tx)?.generation,
        dirty_revision: input.expected_dirty_revision,
        input_hash: input.canonical.hash.clone(),
        question_template_version: ACTIVE_QUESTION_TEMPLATE.version(),
        question_hashes: questions
            .map(|row| (row.split, row.question_hash.clone()))
            .collect(),
        purpose: LeasePurpose::HintTest,
        hints: BTreeMap::new(),
    };
    let encoded = serde_json::to_string(&lease.question_hashes)?;
    jobs::grant(tx, lease, request, (&encoded, 0), now)
}

/// Whether the test still wants each answer of this request, the choices that it compares still
/// stand, and the person still agrees.
pub(in crate::store::splits) fn waits(conn: &Connection, lease: &LeaseToken) -> StoreResult<bool> {
    let account = lease.thread.account_id;
    if !allowed(conn, account)? {
        return Ok(false);
    }
    let mut waiting = conn.prepare_cached(&format!(
        "SELECT 1 FROM split_hint_tests t JOIN split_hint_uses u
         ON u.account_id=t.account_id AND u.split_id=t.split_id AND u.state='testing'
         WHERE t.thread_id=?1 AND t.split_id=?2 AND t.account_id=?3 AND t.state='waiting'
         AND t.input_hash=?4 AND u.question_hash=?5 AND {}",
        stands()
    ))?;
    for (split, question) in &lease.question_hashes {
        let (thread, input) = (lease.thread.thread_id, lease.input_hash.as_str());
        let row = params![thread, split.to_string(), account, input, question.as_str()];
        if !waiting.exists(row)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The request leaves now. A stop of Rail in the middle of it counts as a try too.
pub(in crate::store::splits) fn sent(
    tx: &Transaction<'_>,
    lease: &LeaseToken,
    now: i64,
) -> StoreResult<()> {
    count_try(tx, &lease.thread, lease.question_hashes.keys(), now)
}

/// Whether each answer to a hint belongs to a question of this lease.
pub(in crate::store::splits) fn fits(lease: &LeaseToken, batch: &ValidatedBatch) -> bool {
    batch.hinted.iter().all(|(split, answers)| {
        lease.question_hashes.contains_key(split)
            && answers.values().all(|answer| (0.0..=1.0).contains(answer))
    })
}

/// Keep the answers for the comparison. They file no mail. A row that was planned again during the
/// request has no try yet, and it waits for its own answers.
pub(in crate::store::splits) fn answered(
    tx: &Transaction<'_>,
    lease: &LeaseToken,
    batch: &ValidatedBatch,
    now: i64,
) -> StoreResult<()> {
    let mut keep = tx.prepare_cached(
        "UPDATE split_hint_tests SET state=?4,plain=?5,soft=?6,firm=?7
         WHERE thread_id=?1 AND split_id=?2 AND input_hash=?3 AND state='waiting' AND tries>0",
    )?;
    for split in lease.question_hashes.keys() {
        follow_model(tx, lease.thread.account_id, *split, &batch.model, now)?;
        let hinted = |form| batch.hinted.get(split)?.get(&form).copied();
        let plain = batch.answers.get(split).copied();
        let [soft, firm] = [HintForm::Soft, HintForm::Firm].map(hinted);
        let is_complete = plain.is_some() && soft.is_some() && firm.is_some();
        keep.execute(params![
            lease.thread.thread_id,
            split.to_string(),
            lease.input_hash.as_str(),
            if is_complete { "answered" } else { "failed" },
            plain,
            soft,
            firm
        ])?;
    }
    Ok(())
}

/// The answers of two models are not one comparison. When another model answers, the conversations
/// that have an answer wait again. Their tries stay, so a provider that changes its model again and
/// again does not keep a test alive.
fn follow_model(
    tx: &Transaction<'_>,
    account: i64,
    split: SplitId,
    model: &str,
    now: i64,
) -> StoreResult<()> {
    let split = split.to_string();
    let is_new = tx
        .prepare_cached(
            "UPDATE split_hint_uses SET model=?3
             WHERE account_id=?1 AND split_id=?2 AND state='testing' AND model IS NOT ?3",
        )?
        .execute(params![account, split, model])?
        > 0;
    if is_new {
        tx.prepare_cached(
            "UPDATE split_hint_tests
             SET state='waiting',plain=NULL,soft=NULL,firm=NULL,next_at=?3
             WHERE account_id=?1 AND split_id=?2 AND state='answered'",
        )?
        .execute(params![account, split, now])?;
    }
    Ok(())
}

/// The request brought no answer. An outage, a rate limit or a refused key says nothing about this
/// conversation, so its rows wait for the next try.
pub(in crate::store::splits) fn failed(
    tx: &Transaction<'_>,
    lease: &LeaseToken,
    kind: FailureKind,
) -> StoreResult<()> {
    let is_final = match kind {
        FailureKind::Transient | FailureKind::RateLimited | FailureKind::AuthFailed => false,
        FailureKind::InvalidResponse | FailureKind::Permanent | FailureKind::InputLimited => true,
    };
    let mut end = tx.prepare_cached(
        "UPDATE split_hint_tests SET state='failed' WHERE thread_id=?1 AND split_id=?2
         AND state='waiting' AND tries>0 AND (?3 OR tries>=?4)",
    )?;
    for split in lease.question_hashes.keys() {
        let id = split.to_string();
        end.execute(params![lease.thread.thread_id, id, is_final, TRIES])?;
    }
    Ok(())
}
