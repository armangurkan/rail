//! What the job knows about one conversation in one split.

use super::plan::{Owners, Questions};
use crate::splits::personalization::{Question, noted_hash};
use crate::splits::{RuleDecision, RulesRevision};
use crate::store::splits::{consent, personal, types::StoreResult};
use rusqlite::{Connection, Params, Row};

pub(super) struct Entry {
    pub thread: i64,
    pub account: i64,
    pub split: String,
    /// The revision of the mail today.
    pub dirty: i64,
    /// The standing choice for this conversation.
    pub choice: Option<Choice>,
    pub lesson: Option<Lesson>,
    pub note: Option<Note>,
}

pub(super) struct Choice {
    pub decision: RuleDecision,
    pub revision: i64,
    /// The two choices of one move have the same time.
    pub at: i64,
}

pub(super) struct Lesson {
    pub decision: RuleDecision,
    /// The job wrote it from a choice. The person saved each other lesson.
    pub derived: bool,
    /// It holds the same words as the note.
    pub as_noted: bool,
}

/// What the mail of a choice said when the job read it.
pub(super) struct Note {
    /// The mail was read for what teaches today: for the saved example, or for the choice.
    pub own: bool,
    /// The revision of the choice; 0 for a saved example without a standing choice.
    pub revision: i64,
    /// The revision of the mail.
    pub input: i64,
    /// The hash of the question, with the rules that found its names.
    pub question: String,
    /// Why the choice teaches nothing.
    pub reason: Option<String>,
    pub names: i64,
    pub features: Option<Vec<u8>>,
}

/// Each conversation with a standing choice, a lesson or a note, newest choice first. The mail of
/// an account without a consent is left out.
pub(super) fn all(conn: &Connection) -> StoreResult<Vec<Entry>> {
    read(conn, &list(), [])
}

/// The standing choices for one conversation.
pub(super) fn chosen(conn: &Connection, thread: i64) -> StoreResult<Vec<Entry>> {
    read(conn, &list_for_one(), [thread])
}

/// The standing choices with a revision after `since`, up to `through`.
pub(super) fn chosen_between(
    conn: &Connection,
    since: RulesRevision,
    through: RulesRevision,
) -> StoreResult<Vec<Entry>> {
    read(conn, &list_between(), [since.0, through.0])
}

fn read(conn: &Connection, list: &str, params: impl Params) -> StoreResult<Vec<Entry>> {
    let mut statement = conn.prepare_cached(list)?;
    let mut rows = statement.query(params)?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        entries.push(entry(row)?);
    }
    Ok(entries)
}

const STANDING_CHOICES: &str = "SELECT thread_id,split_id FROM split_rules
    WHERE scope='conversation' AND decision<>'cleared'";

pub(super) fn list() -> String {
    list_of(&format!(
        "{STANDING_CHOICES}
         UNION SELECT thread_id,split_id FROM split_personal_examples
         UNION SELECT thread_id,split_id FROM split_choice_notes"
    ))
}

pub(super) fn list_for_one() -> String {
    list_of(&format!("{STANDING_CHOICES} AND thread_id=?1"))
}

pub(super) fn list_between() -> String {
    list_of(&format!(
        "{STANDING_CHOICES} AND revision>?1 AND revision<=?2"
    ))
}

/// `CROSS JOIN` makes SQLite start at the choices. By itself it starts at all conversations.
///
/// The time comes before the revision: an Undo gives an old choice a new revision and its old time.
fn list_of(pairs: &str) -> String {
    let consent = consent::current_sql("a");
    let own = personal::OWN_NOTE;
    format!(
        "WITH pairs(thread_id,split_id) AS ({pairs})
         SELECT p.thread_id,t.account_id,p.split_id,s.dirty_revision,
            CASE r.decision WHEN 'include' THEN 1 WHEN 'exclude' THEN -1 END,
            r.revision,r.updated_at,
            e.decision,e.fact IS 'choice',e.features IS n.features,
            n.rule_revision,n.input_revision,n.question_hash,n.reason,n.names,n.features,{own}
         FROM pairs p
         CROSS JOIN threads t ON t.id=p.thread_id
         JOIN split_thread_state s ON s.thread_id=p.thread_id
         JOIN split_accounts a ON a.account_id=t.account_id AND {consent}
         LEFT JOIN split_rules r ON r.account_id=t.account_id AND r.split_id=p.split_id
            AND r.scope='conversation' AND r.subject=t.remote_id AND r.thread_id=p.thread_id
            AND r.decision<>'cleared'
         LEFT JOIN split_personal_examples e ON e.thread_id=p.thread_id AND e.split_id=p.split_id
         LEFT JOIN split_choice_notes n ON n.thread_id=p.thread_id AND n.split_id=p.split_id
         ORDER BY coalesce(r.updated_at,0) DESC,coalesce(r.revision,0) DESC,
            coalesce(e.ordinal,0) DESC,p.thread_id DESC"
    )
}

fn entry(row: &Row<'_>) -> StoreResult<Entry> {
    Ok(Entry {
        thread: row.get(0)?,
        account: row.get(1)?,
        split: row.get(2)?,
        dirty: row.get(3)?,
        choice: match decision(row, 4)? {
            Some(decision) => Some(Choice {
                decision,
                revision: row.get(5)?,
                at: row.get(6)?,
            }),
            None => None,
        },
        lesson: match decision(row, 7)? {
            Some(decision) => Some(Lesson {
                decision,
                derived: row.get(8)?,
                as_noted: row.get(9)?,
            }),
            None => None,
        },
        note: match row.get(10)? {
            Some(revision) => Some(Note {
                own: row.get(16)?,
                revision,
                input: row.get(11)?,
                question: row.get(12)?,
                reason: row.get(13)?,
                names: row.get(14)?,
                features: row.get(15)?,
            }),
            None => None,
        },
    })
}

fn decision(row: &Row<'_>, column: usize) -> StoreResult<Option<RuleDecision>> {
    let sign: Option<i64> = row.get(column)?;
    sign.map(personal::decision).transpose()
}

pub(super) fn questions(conn: &Connection) -> StoreResult<Questions> {
    Ok(conn
        .prepare_cached(
            "SELECT id,question_hash,question FROM split_definitions
             WHERE enabled=1 AND question_hash<>''",
        )?
        .query_map([], |row| {
            let (hash, question): (String, String) = (row.get(1)?, row.get(2)?);
            Ok((row.get(0)?, (noted_hash(&hash), Question::of(&question))))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub(super) fn owners(conn: &Connection) -> StoreResult<Owners> {
    Ok(conn
        .prepare_cached("SELECT id,address FROM accounts")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}
