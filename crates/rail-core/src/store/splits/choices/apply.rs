//! Writes one page of the job. A page for an older state writes nothing: the next one is for the
//! state of then.

use super::plan::{NoteChange, SET_ASIDE};
use super::{ChoicePage, Item, LessonChange, ReadNote, Stamp, Work, stamp};
use crate::splits::RuleDecision;
use crate::store::splits::common::{atomic, bump_view, runtime, thread_ref};
use crate::store::splits::types::{SplitStoreError, StoreResult};
use crate::store::splits::{personal, personal_review};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::collections::BTreeSet;

pub(in crate::store::splits) fn apply_page(
    tx: &Transaction<'_>,
    page: &ChoicePage,
) -> StoreResult<bool> {
    atomic(tx, || {
        let state = runtime(tx)?;
        let today = stamp(tx, &state, page.stamp.teach_similar)?;
        // A sync raises the revision of the view all the time.
        let today = Stamp {
            view: page.stamp.view,
            ..today
        };
        if !state.enabled || !state.ready || today != page.stamp {
            return Ok(false);
        }
        match &page.work {
            Work::Notes(notes) => write_notes(tx, notes)?,
            Work::Lessons(changes) => write_lessons(tx, changes)?,
        }
        Ok(true)
    })
}

impl Item {
    /// The mail is still the one that the job read.
    fn is_current(&self, conn: &Connection) -> StoreResult<bool> {
        let dirty: Option<i64> = conn
            .prepare_cached("SELECT dirty_revision FROM split_thread_state WHERE thread_id=?1")?
            .query_row([self.thread.thread_id], |row| row.get(0))
            .optional()?;
        Ok(dirty == Some(self.dirty)
            && thread_ref(conn, self.thread.thread_id)?.as_ref() == Some(&self.thread))
    }

    fn scope(&self) -> (i64, &str) {
        (self.thread.account_id, &self.split)
    }
}

fn write_notes(conn: &Connection, notes: &[ReadNote]) -> StoreResult<()> {
    let mut accounts = BTreeSet::new();
    for note in notes {
        let (item, reading) = (&note.item, &note.reading);
        if !item.is_current(conn)? {
            continue;
        }
        if changes_a_lesson(conn, note)? {
            accounts.insert(item.thread.account_id);
        }
        conn.prepare_cached(
            "INSERT INTO split_choice_notes(thread_id,split_id,rule_revision,input_revision,
                question_hash,reason,names,features) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
             ON CONFLICT(thread_id,split_id) DO UPDATE SET rule_revision=excluded.rule_revision,
                input_revision=excluded.input_revision,question_hash=excluded.question_hash,
                reason=excluded.reason,names=excluded.names,features=excluded.features",
        )?
        .execute(params![
            item.thread.thread_id,
            item.split,
            note.revision,
            item.dirty,
            note.question,
            reading.reason,
            reading.names,
            reading.features
        ])?;
    }
    for account in accounts {
        personal_review::request(conn, account)?;
    }
    Ok(())
}

/// Each comparison with a lesson reads the names of its note, as long as the note is for this
/// question. Other names need another look at the Inbox. No trigger asks for it, because the
/// lesson itself stays the same.
fn changes_a_lesson(conn: &Connection, note: &ReadNote) -> StoreResult<bool> {
    let (thread, split) = (note.item.thread.thread_id, &note.item.split);
    Ok(conn
        .prepare_cached(
            "SELECT 1 FROM split_personal_examples e LEFT JOIN split_choice_notes n
                ON n.thread_id=e.thread_id AND n.split_id=e.split_id AND n.question_hash=?3
             WHERE e.thread_id=?1 AND e.split_id=?2 AND n.names IS NOT ?4",
        )?
        .exists(params![thread, split, note.question, note.reading.names])?)
}

fn write_lessons(conn: &Connection, changes: &[LessonChange]) -> StoreResult<()> {
    let mut current = Vec::new();
    for change in changes {
        if change.item.is_current(conn)? {
            current.push(change);
        }
    }
    let scopes: BTreeSet<_> = current.iter().map(|change| change.item.scope()).collect();
    let fences = scopes
        .into_iter()
        .map(|scope| Fence::read(conn, scope))
        .collect::<StoreResult<Vec<_>>>()?;
    let mut gone = Vec::new();
    for change in &current {
        let (thread, split) = (change.item.thread.thread_id, &change.item.split);
        if change.remove {
            gone.extend(personal::withdraw_from_choice(conn, thread, split)?);
        }
        if let Some(decision) = change.put {
            put(conn, &change.item, decision)?;
        }
        change_note(conn, &change.item, change.note)?;
    }
    for lesson in &gone {
        personal::hand_over(conn, lesson)?;
    }
    for fence in fences.into_iter().flatten() {
        fence.write_back(conn)?;
    }
    if current
        .iter()
        .any(|change| change.remove || change.put.is_some())
    {
        bump_view(conn)?;
    }
    Ok(())
}

/// The lesson takes its words from the note, so both hold the same.
fn put(conn: &Connection, item: &Item, decision: RuleDecision) -> StoreResult<()> {
    let added = conn
        .prepare_cached(
            "INSERT INTO split_personal_examples
                (thread_id,split_id,account_id,decision,features,ordinal,fact)
             SELECT n.thread_id,n.split_id,?3,?4,n.features,c.revision+1,'choice'
             FROM split_choice_notes n JOIN split_personal_clock c ON c.id=1
             WHERE n.thread_id=?1 AND n.split_id=?2 AND n.features IS NOT NULL",
        )?
        .execute(params![
            item.thread.thread_id,
            item.split,
            item.thread.account_id,
            personal::sign(decision)
        ])?;
    if added == 1 {
        Ok(())
    } else {
        Err(SplitStoreError::Conflict)
    }
}

fn change_note(conn: &Connection, item: &Item, change: NoteChange) -> StoreResult<()> {
    let reason = match change {
        NoteChange::Keep => return Ok(()),
        NoteChange::Delete => {
            conn.prepare_cached(
                "DELETE FROM split_choice_notes WHERE thread_id=?1 AND split_id=?2",
            )?
            .execute(params![item.thread.thread_id, item.split])?;
            return Ok(());
        }
        NoteChange::SetAside => Some(SET_ASIDE),
        NoteChange::Teach => None,
    };
    conn.prepare_cached(
        "UPDATE split_choice_notes SET reason=?3 WHERE thread_id=?1 AND split_id=?2",
    )?
    .execute(params![item.thread.thread_id, item.split, reason])?;
    Ok(())
}

/// A saved example opens each filing of the opposite decision at once: a trigger raises the two
/// values, and a filing counts only while they are the same. One plain choice about other mail
/// must not empty a split, so the job puts the values back. The review then looks at each
/// conversation of the Inbox with the lessons of today.
struct Fence<'a> {
    scope: (i64, &'a str),
    include: i64,
    exclude: i64,
}

impl<'a> Fence<'a> {
    /// `None` for a split without a lesson: no filing depends on its values.
    fn read(conn: &Connection, scope: (i64, &'a str)) -> StoreResult<Option<Self>> {
        Ok(conn
            .prepare_cached(
                "SELECT last_include,last_exclude FROM split_personal_scopes
                 WHERE account_id=?1 AND split_id=?2",
            )?
            .query_row(scope, |row| {
                Ok(Self {
                    scope,
                    include: row.get(0)?,
                    exclude: row.get(1)?,
                })
            })
            .optional()?)
    }

    fn write_back(&self, conn: &Connection) -> StoreResult<()> {
        conn.prepare_cached(
            "UPDATE split_personal_scopes SET last_include=?3,last_exclude=?4
             WHERE account_id=?1 AND split_id=?2",
        )?
        .execute(params![
            self.scope.0,
            self.scope.1,
            self.include,
            self.exclude
        ])?;
        Ok(())
    }
}
