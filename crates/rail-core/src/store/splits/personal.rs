//! Retained evidence comes from the answers and the group actions in **Teach me**. The job in
//! `choices` also makes it from plain choices. Readers inspect a revision on the normal filing
//! row and never classify mail.
use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};

use super::hints::doubts::{Doubt, respecting_doubt};
use super::types::StoreResult;
use super::{SplitStoreError, input, thread_ref};
use crate::ops::splits::SplitTeachApplyRequest;
use crate::splits::personalization::{self, Features, Lesson, Question, noted_hash};
use crate::splits::{
    CanonicalInput, MailEvidence, PreparedInput, RuleDecision, SplitId, ThreadRef, UndoToken,
};

pub(super) fn sign(decision: RuleDecision) -> i64 {
    match decision {
        RuleDecision::Include => 1,
        RuleDecision::Exclude => -1,
    }
}

pub(super) fn decision(value: i64) -> StoreResult<RuleDecision> {
    match value {
        1 => Ok(RuleDecision::Include),
        -1 => Ok(RuleDecision::Exclude),
        _ => Err(SplitStoreError::InvalidInput),
    }
}

/// The `fact` of a lesson that the background job wrote for a standing choice. Such a lesson comes
/// back from its choice, so no Undo keeps a copy of it, and it leaves a full split first.
pub(super) const FROM_CHOICE: &str = "choice";

/// The reason in the note of a choice that must not teach.
pub(super) const FORGOTTEN: &str = "forgotten";

/// Which lesson leaves a full split, account or store. A `WHERE` can follow.
pub(super) const FIRST_TO_LEAVE: &str =
    "SELECT coalesce(min(CASE WHEN fact='choice' THEN ordinal END),min(ordinal))
     FROM split_personal_examples";

/// Note `n` was read for what teaches today: for the saved example `e`, or for the choice.
pub(super) const OWN_NOTE: &str =
    "n.example IS CASE WHEN e.fact IS NOT 'choice' THEN e.ordinal END";

/// The names that lesson `e` brings into a comparison for the question with this hash, from its
/// note `n`. NULL: nobody has read them.
pub(super) fn noted_names(hash: &str) -> String {
    format!(
        "CASE WHEN n.features IS NOT NULL AND n.question_hash={hash} AND {OWN_NOTE}
            THEN n.names END"
    )
}

/// The examples that the user saved with one conversation. The `+` keeps SQLite from walking every
/// lesson of the account.
pub(super) const LESSONS: &str = "SELECT split_id,decision FROM split_personal_examples
     WHERE thread_id=?1 AND +account_id=?2 AND fact IS NOT 'choice'";

pub(super) fn lessons(
    conn: &Connection,
    thread: &ThreadRef,
) -> StoreResult<BTreeMap<SplitId, RuleDecision>> {
    conn.prepare_cached(LESSONS)?
        .query_and_then(params![thread.thread_id, thread.account_id], |r| {
            let key: String = r.get(0)?;
            Ok((
                key.parse().map_err(|_| SplitStoreError::InvalidInput)?,
                decision(r.get(1)?)?,
            ))
        })?
        .collect()
}

// Reject dense conversations and large related fields before ordering or decoding them.
pub(super) fn is_too_large(
    conn: &Connection,
    thread: &ThreadRef,
    at: Option<i64>,
) -> StoreResult<bool> {
    let there = input::there_at("?2");
    let many = format!("SELECT 1 FROM messages WHERE thread_id=?1 AND {there} LIMIT 1 OFFSET 24");
    let large = format!(
        "SELECT 1 FROM messages WHERE thread_id=?1 AND {there} AND
            (octet_length(remote_id)>2048 OR
             octet_length(from_json)+octet_length(to_json)+octet_length(cc_json)>16384) LIMIT 1"
    );
    for sql in [many, large] {
        if conn
            .prepare_cached(&sql)?
            .exists(params![thread.thread_id, at])?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn bounded_input(
    conn: &Connection,
    thread: &ThreadRef,
) -> StoreResult<Option<PreparedInput>> {
    if is_too_large(conn, thread, None)? {
        return Ok(None);
    }
    let raw = input::checked_raw_snapshot(conn, thread)?;
    let Ok(canonical) = crate::splits::input::canonical_input(&raw) else {
        return Ok(None);
    };
    Ok(Some(PreparedInput {
        thread: raw.thread,
        expected_dirty_revision: raw.dirty_revision,
        canonical,
        anchor: raw.anchor,
    }))
}

pub(super) fn remember(
    conn: &Connection,
    request: &SplitTeachApplyRequest,
    token: UndoToken,
    feedback: Option<&super::reward::Captured>,
) -> StoreResult<()> {
    let account = request.thread.account_id;
    let thread = request.thread.thread_id;
    let split = request.split_id.to_string();
    let previous = lesson_of(conn, &request.thread, &split)?;
    let features = lesson_features(conn, request, &split, feedback)?;
    // The selected Undo CAS admits only the latest rules revision. Its previous
    // example or the displaced oldest example share one compact, expiring slot.
    conn.execute("DELETE FROM split_personal_undo", [])?;
    if request.forget_example {
        mark_forgotten(conn, thread, &split)?;
    }
    let displaced = if previous.is_some() || features.is_none() {
        previous
    } else {
        oldest_at_capacity(conn, account, &split)?
    };
    let mut gone = None;
    if let Some(ordinal) = displaced {
        let example = stored(conn, ordinal)?;
        if !example.from_choice {
            backup_example(conn, ordinal, token, &example.words)?;
        }
        let answer = (sign(request.decision), feedback.map(|f| sign(f.shown)));
        if previous == Some(ordinal) && example.has(answer, features.as_ref()) {
            // The lesson of a choice becomes a saved example. The mail that it filed stays.
            conn.execute(
                "UPDATE split_personal_examples SET fact=NULL WHERE ordinal=?1 AND fact='choice'",
                [ordinal],
            )?;
            // The words are the same, but the mail of today can have other names.
            return drop_note(conn, thread, &split);
        }
        gone = withdraw(conn, ordinal)?;
    }
    if let Some(features) = features {
        conn.execute("INSERT INTO split_personal_examples(thread_id,split_id,account_id,decision,features,ordinal,shown,fact)
            SELECT ?1,?2,?3,?4,?5,revision+1,?6,?7 FROM split_personal_clock WHERE id=1",
            params![thread,split,account,sign(request.decision),features.encode(),feedback.map(|f| sign(f.shown)),
                feedback.map(|f| f.fact.key())])?;
    }
    gone.map_or(Ok(()), |gone| hand_over(conn, &gone))
}

/// A Forget also ends what the standing choice teaches, with or without a lesson. The mark holds
/// until the choice changes.
pub(super) fn mark_forgotten(conn: &Connection, thread: i64, split: &str) -> StoreResult<()> {
    conn.prepare_cached(
        "INSERT OR REPLACE INTO split_choice_notes
            (thread_id,split_id,rule_revision,input_revision,question_hash,reason)
         SELECT s.thread_id,?2,coalesce((SELECT r.revision FROM split_rules r
                WHERE r.account_id=t.account_id AND r.split_id=?2 AND r.scope='conversation'
                  AND r.subject=t.remote_id AND r.thread_id=t.id AND r.decision<>'cleared'),0),
            s.dirty_revision,'',?3
         FROM split_thread_state s JOIN threads t ON t.id=s.thread_id WHERE s.thread_id=?1",
    )?
    .execute(params![thread, split, FORGOTTEN])?;
    Ok(())
}

/// Without its note the job reads the mail again for what stands then.
pub(super) fn drop_note(conn: &Connection, thread: i64, split: &str) -> StoreResult<()> {
    conn.prepare_cached("DELETE FROM split_choice_notes WHERE thread_id=?1 AND split_id=?2")?
        .execute(params![thread, split])?;
    Ok(())
}

fn lesson_of(conn: &Connection, thread: &ThreadRef, split: &str) -> StoreResult<Option<i64>> {
    Ok(conn
        .prepare_cached(
            "SELECT ordinal FROM split_personal_examples
             WHERE thread_id=?1 AND split_id=?2 AND account_id=?3",
        )?
        .query_row(params![thread.thread_id, split, thread.account_id], |r| {
            r.get(0)
        })
        .optional()?)
}

/// A lesson that is gone. The mail that it filed still names it.
pub(super) struct Gone {
    pub(super) thread: i64,
    pub(super) account: i64,
    pub(super) split: String,
    pub(super) decision: i64,
    pub(super) ordinal: i64,
    pub(super) used: bool,
}

/// Delete a lesson. `None` when no lesson has this number.
pub(super) fn withdraw(conn: &Connection, ordinal: i64) -> StoreResult<Option<Gone>> {
    Ok(conn
        .prepare_cached(
            "DELETE FROM split_personal_examples WHERE ordinal=?1
             RETURNING thread_id,account_id,split_id,decision,ordinal,used",
        )?
        .query_row([ordinal], |r| {
            Ok(Gone {
                thread: r.get(0)?,
                account: r.get(1)?,
                split: r.get(2)?,
                decision: r.get(3)?,
                ordinal: r.get(4)?,
                used: r.get(5)?,
            })
        })
        .optional()?)
}

/// Delete the lesson that the job wrote for a choice after a saved example of the same conversation
/// had left. The saved example can then come back.
pub(super) fn withdraw_from_choice(
    conn: &Connection,
    thread: i64,
    split: &str,
) -> StoreResult<Option<Gone>> {
    let lesson = conn
        .prepare_cached(
            "SELECT ordinal FROM split_personal_examples
             WHERE thread_id=?1 AND split_id=?2 AND fact='choice'",
        )?
        .query_row(params![thread, split], |r| r.get(0))
        .optional()?;
    lesson.map_or(Ok(None), |ordinal| withdraw(conn, ordinal))
}

/// Lesson ?2 takes what lesson ?4 filed. Both have the direction ?1 and the split ?3.
pub(super) const HAND_OVER: &str = "
    UPDATE split_memberships SET personal_revision=?1*?2
    WHERE split_id=?3 AND personal_revision=?1*?4 AND reward_version IS NULL";

/// The newest plain lesson of the same account, split and decision takes the mail that a deleted
/// lesson filed, so the mail stays where it is until the review looks at it. Call this after all
/// changes of the lessons: a lesson that only gets new words then takes its own mail back.
pub(super) fn hand_over(conn: &Connection, gone: &Gone) -> StoreResult<()> {
    if !gone.used {
        return Ok(());
    }
    let heir: Option<i64> = conn
        .prepare_cached(
            "SELECT max(ordinal) FROM split_personal_examples
             WHERE account_id=?1 AND split_id=?2 AND decision=?3 AND shown IS NULL",
        )?
        .query_row(params![gone.account, gone.split, gone.decision], |r| {
            r.get(0)
        })?;
    let Some(heir) = heir else { return Ok(()) };
    let moved = conn.prepare_cached(HAND_OVER)?.execute(params![
        gone.decision,
        heir,
        gone.split,
        gone.ordinal
    ])?;
    if moved > 0 {
        // The counts of the sidebar watch only the lessons that filed mail.
        conn.prepare_cached("UPDATE split_personal_examples SET used=1 WHERE ordinal=?1")?
            .execute([heir])?;
    }
    Ok(())
}

fn lesson_features(
    conn: &Connection,
    request: &SplitTeachApplyRequest,
    split: &str,
    feedback: Option<&super::reward::Captured>,
) -> StoreResult<Option<Features>> {
    if let Some(feedback) = feedback {
        return Ok(Some(feedback.features.clone()));
    }
    if request.learn_similar
        && conn
            .prepare_cached(
                "SELECT 1 FROM split_definitions WHERE id=?1 AND enabled=1 AND question_hash<>''",
            )?
            .exists([split])?
    {
        Ok(bounded_input(conn, &request.thread)?
            .and_then(|input| personalization::extract(&input.canonical)))
    } else {
        Ok(None)
    }
}

struct Stored {
    words: Vec<u8>,
    decision: i64,
    shown: Option<i64>,
    from_choice: bool,
}

impl Stored {
    fn has(&self, (decision, shown): (i64, Option<i64>), words: Option<&Features>) -> bool {
        self.decision == decision
            && self.shown == shown
            && words.is_some_and(|words| words.encode() == self.words)
    }
}

fn stored(conn: &Connection, ordinal: i64) -> StoreResult<Stored> {
    Ok(conn.query_row(
        "SELECT features,decision,shown,fact IS 'choice'
         FROM split_personal_examples WHERE ordinal=?1",
        [ordinal],
        |r| {
            Ok(Stored {
                words: r.get(0)?,
                decision: r.get(1)?,
                shown: r.get(2)?,
                from_choice: r.get(3)?,
            })
        },
    )?)
}

fn backup_example(
    conn: &Connection,
    ordinal: i64,
    token: UndoToken,
    words: &[u8],
) -> StoreResult<()> {
    let fingerprint = Sha256::digest(words);
    conn.execute(
            "INSERT INTO split_personal_undo(id,token,thread_id,split_id,account_id,ordinal,decision,fingerprint,used,shown,fact)
            SELECT 1,?1,thread_id,split_id,account_id,ordinal,decision,?3,used,shown,fact
            FROM split_personal_examples WHERE ordinal=?2",
            params![token.to_string(), ordinal, &fingerprint[..]],
        )?;
    Ok(())
}

fn oldest_at_capacity(conn: &Connection, account: i64, split: &str) -> StoreResult<Option<i64>> {
    // The narrowest saturated scope also frees one slot in every broader cap.
    Ok(conn
        .prepare_cached(&format!(
            "SELECT coalesce(
                ({FIRST_TO_LEAVE} WHERE account_id=?1 AND split_id=?2 HAVING count(*)>=128),
                ({FIRST_TO_LEAVE} WHERE account_id=?1 HAVING count(*)>=512),
                ({FIRST_TO_LEAVE} HAVING count(*)>=2048))"
        ))?
        .query_row(params![account, split], |r| r.get(0))?)
}

pub(super) fn restore(
    conn: &Connection,
    thread: &ThreadRef,
    split: SplitId,
    token: UndoToken,
) -> StoreResult<()> {
    let key = split.to_string();
    let mut gone = Vec::new();
    if let Some(ordinal) = lesson_of(conn, thread, &key)? {
        gone.extend(withdraw(conn, ordinal)?);
    }
    // This also ends a Forget.
    drop_note(conn, thread.thread_id, &key)?;
    let prior: Option<(i64, String, Vec<u8>, Option<String>)> = conn
        .query_row(
            "SELECT thread_id,split_id,fingerprint,fact FROM split_personal_undo WHERE token=?1",
            [token.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    if let Some((id, prior_split, fingerprint, fact)) = prior {
        let original = thread_ref(conn, id)?.ok_or(SplitStoreError::UndoConflict)?;
        let features = bounded_input(conn, &original)?
            .and_then(|input| match fact.as_deref() {
                None => personalization::extract(&input.canonical),
                Some(key) => MailEvidence::ALL
                    .into_iter()
                    .find(|e| e.key() == key)
                    .and_then(|e| personalization::extract_with_evidence(&input.canonical, e)),
            })
            .ok_or(SplitStoreError::UndoConflict)?
            .encode();
        if Sha256::digest(&features)[..] != fingerprint {
            return Err(SplitStoreError::UndoConflict);
        }
        gone.extend(withdraw_from_choice(conn, id, &prior_split)?);
        conn.execute("INSERT INTO split_personal_examples(thread_id,split_id,account_id,ordinal,decision,features,used,shown,fact)
            SELECT thread_id,split_id,account_id,ordinal,decision,?2,used,shown,fact FROM split_personal_undo WHERE token=?1",
            params![token.to_string(),features])?;
    }
    conn.execute(
        "DELETE FROM split_personal_undo WHERE token=?1",
        [token.to_string()],
    )?;
    gone.iter().try_for_each(|lesson| hand_over(conn, lesson))
}

pub(super) fn on_arrival(tx: &Transaction<'_>, id: i64) -> StoreResult<()> {
    if !tx
        .prepare_cached(
            "SELECT 1 FROM threads t JOIN split_personal_examples p ON p.account_id=t.account_id AND p.shown IS NULL
        JOIN split_runtime r ON r.singleton=1 AND r.enabled=1 AND r.ready=1 WHERE t.id=?1 LIMIT 1",
        )?
        .exists([id])?
        || !super::view::eligible_thread(tx, id)?
    {
        return Ok(());
    }
    let Some(thread) = thread_ref(tx, id)? else {
        return Ok(());
    };
    if let Some(input) = bounded_input(tx, &thread)? {
        apply_current(tx, &input)?;
    }
    Ok(())
}

pub(super) fn has_examples(conn: &Connection) -> StoreResult<bool> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM split_personal_scopes LIMIT 1")?
        .exists([])?)
}

pub(super) fn has_unsigned(conn: &Connection) -> StoreResult<bool> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM split_personal_examples WHERE shown IS NULL LIMIT 1")?
        .exists([])?)
}

fn pin_anchor(conn: &Connection, input: &PreparedInput) -> StoreResult<bool> {
    let Some(anchor) = &input.anchor else {
        return Ok(false);
    };
    Ok(conn
        .prepare_cached(
            "UPDATE split_thread_state SET anchor_sender=?2,anchor_domain=?3
        WHERE thread_id=?1 AND anchor_sender IS NULL AND anchor_domain IS NULL",
        )?
        .execute(params![
            input.thread.thread_id,
            anchor.address,
            anchor.domain
        ])?
        != 0)
}

/// The writer has verified the input identity and dirty revision in this transaction.
pub(super) fn apply_current(tx: &Transaction<'_>, input: &PreparedInput) -> StoreResult<()> {
    if pin_anchor(tx, input)? {
        super::view::reproject(tx, &[input.thread.thread_id])?;
    }
    classify(tx, &input.thread, &input.canonical)
}

/// Flag only new delivery work on the existing rebuild queue. Historical scan rows
/// never acquire this flag. Saturated work retains its regular classification path.
/// Twelve conversations times the maximum twenty splits fits 240 pending pairs.
pub(super) fn mark_arrivals(conn: &Connection, changes: &[i64]) -> StoreResult<()> {
    conn.execute("UPDATE split_reconcile_dirty SET personal_arrival=1 WHERE thread_id IN (
        SELECT q.thread_id FROM json_each(?1) x JOIN split_reconcile_dirty q ON q.thread_id=x.value
        JOIN threads t ON t.id=q.thread_id WHERE q.personal_arrival=0
          AND EXISTS(SELECT 1 FROM split_personal_examples p WHERE p.account_id=t.account_id AND p.shown IS NULL)
        ORDER BY q.thread_id LIMIT max(0,12-(SELECT count(*) FROM split_reconcile_dirty WHERE personal_arrival=1)))",
        [serde_json::to_string(changes)?])?;
    Ok(())
}

pub(super) fn prepare_rebuilding(
    tx: &Transaction<'_>,
    ids: &[i64],
    token: &super::ReconcileToken,
) -> StoreResult<()> {
    let pending = tx
        .prepare_cached(
            "SELECT q.thread_id FROM split_reconcile_dirty q JOIN threads t ON t.id=q.thread_id
        WHERE q.personal_arrival=1 AND q.thread_id IN (SELECT value FROM json_each(?1))
        AND EXISTS(SELECT 1 FROM split_personal_examples e WHERE e.account_id=t.account_id AND e.shown IS NULL)",
        )?
        .query_map([serde_json::to_string(ids)?], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in pending {
        let Some(thread) = thread_ref(tx, id)? else {
            continue;
        };
        let Some(input) = bounded_input(tx, &thread)? else {
            continue;
        };
        if pin_anchor(tx, &input)? {
            super::view::reproject_rebuilding(tx, &[id], token.generation, &token.revision)?;
        }
        classify(tx, &thread, &input.canonical)?;
    }
    Ok(())
}

/// Decide every split again. The records of older lessons go first.
pub(super) fn classify(
    conn: &Connection,
    thread: &ThreadRef,
    input: &CanonicalInput,
) -> StoreResult<()> {
    conn.prepare_cached(
        "UPDATE split_memberships SET personal_revision=NULL,personal_opposition=NULL
        WHERE thread_id=?1 AND personal_revision IS NOT NULL AND reward_version IS NULL",
    )?
    .execute([thread.thread_id])?;
    let scopes = lesson_scopes(conn, thread.account_id)?;
    decide(conn, thread, input, &scopes)?;
    Ok(())
}

/// Decide only the splits that nothing else decides, and return whether a lesson decided one.
/// This clears no record: only a split that a lesson files now gets a new one.
pub(super) fn classify_open(
    conn: &Connection,
    thread: &ThreadRef,
    input: &CanonicalInput,
) -> StoreResult<bool> {
    let mut scopes = lesson_scopes(conn, thread.account_id)?;
    if scopes.is_empty() {
        return Ok(false);
    }
    let open: BTreeSet<String> = super::view::resolve_thread(conn, thread.thread_id, &[])?
        .into_iter()
        .filter(|(_, resolution)| resolution.is_open())
        .map(|(split, _)| split.to_string())
        .collect();
    scopes.retain(|scope| open.contains(&scope.split));
    decide(conn, thread, input, &scopes)
}

/// An enabled question split that has a lesson of one account.
struct LessonScope {
    split: String,
    question: Question,
    /// Stands in each note whose names were read for this question.
    hash: String,
}

/// A split whose question a comparison of words cannot check is left out.
fn lesson_scopes(conn: &Connection, account: i64) -> StoreResult<Vec<LessonScope>> {
    let mut statement = conn.prepare_cached(
        "SELECT p.split_id,d.question,d.question_hash FROM split_personal_scopes p
        JOIN split_definitions d ON d.id=p.split_id AND d.enabled=1 AND d.question_hash<>''
        WHERE p.account_id=?1 AND EXISTS(SELECT 1 FROM split_personal_examples e
          WHERE e.account_id=p.account_id AND e.split_id=p.split_id AND e.shown IS NULL)
        ORDER BY p.split_id LIMIT 20",
    )?;
    let mut rows = statement.query([account])?;
    let mut scopes = Vec::new();
    while let Some(row) = rows.next()? {
        if let Ok(question) = Question::of(&row.get::<_, String>(1)?) {
            scopes.push(LessonScope {
                split: row.get(0)?,
                question,
                hash: noted_hash(&row.get::<_, String>(2)?),
            });
        }
    }
    Ok(scopes)
}

/// Let the lessons of these splits decide, and return whether one of them did.
fn decide(
    conn: &Connection,
    thread: &ThreadRef,
    input: &CanonicalInput,
    scopes: &[LessonScope],
) -> StoreResult<bool> {
    if scopes.is_empty() {
        return Ok(false);
    }
    let Some(words) = personalization::extract(input) else {
        return Ok(false);
    };
    conn.prepare_cached(
        "UPDATE split_thread_state SET personal_input_revision=dirty_revision
        WHERE thread_id=?1 AND personal_input_revision IS NOT dirty_revision",
    )?
    .execute([thread.thread_id])?;
    let mut decided = false;
    for LessonScope {
        split,
        question,
        hash,
    } in scopes
    {
        let found = classify_scope(conn, thread, split, question, hash, (&words, input))?;
        if let Some((choice, ordinal)) = found {
            apply_scope_choice(conn, thread, split, choice, ordinal)?;
            decided = true;
        }
    }
    Ok(decided)
}

/// What the lessons of one split say about a mail, and the ordinal of the lesson that decides.
/// `hash` belongs to `question`: the names in a note with another hash do not count. A lesson from
/// before a doubt of Jev does not put the mail into the split.
pub(super) fn classify_scope(
    conn: &Connection,
    thread: &ThreadRef,
    split: &str,
    question: &Question,
    hash: &str,
    (words, input): (&Features, &CanonicalInput),
) -> StoreResult<Option<(RuleDecision, i64)>> {
    respecting_doubt(conn, thread, split, |doubt| {
        let read = lessons_about_other_mail(conn, thread, (split, hash), doubt)?;
        let Some((lessons, ordinals)) = read else {
            return Ok(None);
        };
        let query = (words, question.seen_in(input));
        let owner = &thread.account_address;
        let found = personalization::decide_named(query, &lessons, question, owner);
        Ok(found.map(|(choice, index)| (choice, ordinals[index])))
    })
}

/// The lessons of one split about other mail, newest first, and their ordinals. With a doubt, only
/// those from choices that came after it. `None`: this Rail cannot read one of them.
fn lessons_about_other_mail(
    conn: &Connection,
    thread: &ThreadRef,
    (split, hash): (&str, &str),
    doubt: Option<&Doubt<'_>>,
) -> StoreResult<Option<(Vec<Lesson>, Vec<i64>)>> {
    let names = noted_names("?4");
    let mut statement = conn.prepare_cached(&format!(
        "SELECT e.decision,e.features,e.ordinal,{names},e.thread_id
        FROM split_personal_examples e
        LEFT JOIN split_choice_notes n ON n.thread_id=e.thread_id AND n.split_id=e.split_id
        WHERE e.account_id=?1 AND e.split_id=?2 AND e.thread_id<>?3 AND e.shown IS NULL
        ORDER BY e.ordinal DESC LIMIT 128"
    ))?;
    let mut records = statement.query(params![thread.account_id, split, thread.thread_id, hash])?;
    let mut lessons = Vec::new();
    let mut ordinals = Vec::new();
    while let Some(record) = records.next()? {
        let decision = decision(record.get(0)?)?;
        if let Some(doubt) = doubt
            && !doubt.has_later_choice(conn, record.get(4)?, decision)?
        {
            continue;
        }
        let bytes = record
            .get_ref(1)?
            .as_blob()
            .map_err(|_| SplitStoreError::InvalidInput)?;
        let Some(features) = Features::decode(bytes) else {
            return Ok(None);
        };
        lessons.push(Lesson {
            decision,
            features,
            names: record.get(3)?,
        });
        ordinals.push(record.get(2)?);
    }
    Ok(Some((lessons, ordinals)))
}

fn apply_scope_choice(
    conn: &Connection,
    thread: &ThreadRef,
    split: &str,
    choice: RuleDecision,
    ordinal: i64,
) -> StoreResult<()> {
    conn.prepare_cached(
        "UPDATE split_memberships SET personal_revision=?3,reward_version=NULL,
                personal_opposition=(SELECT CASE WHEN ?3>0 THEN last_exclude ELSE last_include END
                 FROM split_personal_scopes WHERE account_id=?4 AND split_id=?2)
                WHERE thread_id=?1 AND split_id=?2",
    )?
    .execute(params![
        thread.thread_id,
        split,
        sign(choice) * ordinal,
        thread.account_id
    ])?;
    conn.prepare_cached("UPDATE split_personal_examples SET used=1 WHERE ordinal=?1 AND used=0")?
        .execute([ordinal])?;
    Ok(())
}
