//! The questions of one claim: which of them still want an answer, and which have a hint.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::super::hints::{answers, budget_has_room};
use super::super::schema::refresh_job;
use super::super::types::StoreResult;
use super::super::{SplitStoreError, view};
use crate::splits::input::QuestionTemplate;
use crate::splits::{
    EvaluationRequest, HintArm, HintAsk, HintForm, InputHash, PreparedInput, Question,
    QuestionHash, RuleDecision, SplitId, ThreadRef, question_id, with_habit,
};

pub(super) struct Pending {
    pub request: EvaluationRequest,
    pub questions: BTreeMap<SplitId, QuestionHash>,
    pub hints: BTreeMap<SplitId, HintAsk>,
}

impl Pending {
    /// The form in which a queue row keeps the questions of its lease.
    pub fn encoded(&self) -> StoreResult<String> {
        Ok(serde_json::to_string(&self.questions)?)
    }

    fn add_hint(&mut self, split: SplitId, question: &Question, ask: HintAsk) {
        if ask.arm != HintArm::Plain {
            let included = ask.direction == RuleDecision::Include;
            let hinted = with_habit(question, ask.form, included);
            let id = question_id(split, ask.form);
            self.request.hinted.insert(id, hinted);
        }
        self.hints.insert(split, ask);
    }

    fn remove(&mut self, split: SplitId, form: HintForm) {
        self.hints.remove(&split);
        self.questions.remove(&split);
        self.request.questions.remove(&split.question_id());
        self.request.hinted.remove(&question_id(split, form));
    }
}

/// The questions of this request that are open, and those about mail that a lesson filed and that
/// Jev has to check.
pub(super) fn pending_request(
    conn: &Connection,
    thread: &ThreadRef,
    request: &EvaluationRequest,
    template: &QuestionTemplate,
) -> StoreResult<Pending> {
    let resolutions = view::resolve_thread(conn, thread.thread_id, &[])?;
    let mut pending = Pending {
        request: EvaluationRequest {
            collect_mail_evidence: false,
            state: request.state.clone(),
            questions: BTreeMap::new(),
            hinted: BTreeMap::new(),
        },
        questions: BTreeMap::new(),
        hints: BTreeMap::new(),
    };
    for (key, value) in &request.questions {
        let id = requested_split(key)?;
        let (question, hash, enabled) = request_definition(conn, id)?;
        if *value != template.compile(&question) {
            return Err(SplitStoreError::InvalidInput);
        }
        let resolution = resolutions.get(&id).ok_or(SplitStoreError::Conflict)?;
        if !enabled || question.is_empty() {
            continue;
        }
        let ask = answers::ask(conn, thread, id, resolution.is_open())?;
        if ask.is_none() && !resolution.is_open() {
            continue;
        }
        let hash = hash.parse().map_err(|_| SplitStoreError::InvalidInput)?;
        pending.questions.insert(id, hash);
        pending.request.questions.insert(key.clone(), value.clone());
        if let Some(ask) = ask {
            pending.add_hint(id, value, ask);
        }
    }
    Ok(pending)
}

fn requested_split(key: &str) -> StoreResult<SplitId> {
    let id: SplitId = key
        .strip_prefix("split_")
        .ok_or(SplitStoreError::InvalidInput)?
        .parse()
        .map_err(|_| SplitStoreError::InvalidInput)?;
    if id.question_id() != key {
        return Err(SplitStoreError::InvalidInput);
    }
    Ok(id)
}

fn request_definition(conn: &Connection, id: SplitId) -> StoreResult<(String, String, bool)> {
    let definition: Option<(String, String, bool)> = conn
        .query_row(
            "SELECT question,question_hash,enabled
            FROM split_definitions WHERE id=?1",
            [id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    definition.ok_or(SplitStoreError::Conflict)
}

/// Mail that a lesson filed never uses the second half of a daily limit: new mail needs it. The
/// checks leave the request, and nobody asks them again. The worker reserves each request before it
/// claims the next one, so the count of the day is right here.
pub(super) fn leave_room_for_new_mail(
    tx: &Transaction<'_>,
    input: &PreparedInput,
    pending: &mut Pending,
    now: i64,
) -> StoreResult<()> {
    let checks = checks_of(&pending.hints);
    if checks.is_empty() || budget_has_room(tx, now)? {
        return Ok(());
    }
    for (split, ask) in &checks {
        pending.remove(*split, ask.form);
    }
    answers::give_up(tx, &input.thread, &input.canonical.hash, &checks, now)?;
    if pending.questions.is_empty() {
        refresh_job(tx, input.thread.thread_id)?;
    }
    Ok(())
}

/// The questions of this request about mail that a lesson filed.
fn checks_of(hints: &BTreeMap<SplitId, HintAsk>) -> BTreeMap<SplitId, HintAsk> {
    let mut checks = hints.clone();
    checks.retain(|_, ask| ask.arm == HintArm::Check);
    checks
}

/// A request failed for good. Its checks end without an error, because their mail is filed, and
/// nobody asks them again. The error stays for the questions that are left.
pub(super) fn end_checks(
    tx: &Transaction<'_>,
    (thread, input): (&ThreadRef, &InputHash),
    (questions, hints): (
        &BTreeMap<SplitId, QuestionHash>,
        &BTreeMap<SplitId, HintAsk>,
    ),
    now: i64,
) -> StoreResult<()> {
    let checks = checks_of(hints);
    if checks.is_empty() {
        return Ok(());
    }
    answers::give_up(tx, thread, input, &checks, now)?;
    let mut left = questions.clone();
    left.retain(|split, _| !checks.contains_key(split));
    if left.is_empty() {
        tx.execute(
            "UPDATE split_jobs SET state='queued',lease_id=NULL,lease_until=NULL,
            request_reserved=0,attempts=0,next_attempt_at=0,error_code=NULL WHERE thread_id=?1",
            [thread.thread_id],
        )?;
        return refresh_job(tx, thread.thread_id);
    }
    // After a restart the queue compares this list with the open questions. A failed question is
    // sent again only when the two differ.
    tx.execute(
        "UPDATE split_jobs SET question_hashes_json=?2 WHERE thread_id=?1",
        params![thread.thread_id, serde_json::to_string(&left)?],
    )?;
    Ok(())
}
