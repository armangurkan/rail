//! Lessons from the choices about one conversation. The standing choices are the record; a
//! background job keeps one lesson for each choice that can teach.

mod apply;
mod entries;
mod plan;
mod read;
mod report;

#[cfg(test)]
mod tests;

use super::common::{snapshot_read, thread_ref};
use super::types::{RuntimeState, SplitStoreError, StoreResult};
use crate::splits::{RuleDecision, RulesRevision, RuntimeGeneration, SplitViewRevision, ThreadRef};
use entries::Entry;
use plan::{Change, NoteChange, Questions, Step};
use rusqlite::Connection;

pub(super) use apply::apply_page;
pub(crate) use report::report;
pub(super) use report::teaching;

/// The state of the store in which the job looked for work. In the same state it finds the same.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stamp {
    generation: RuntimeGeneration,
    rules: RulesRevision,
    lessons: i64,
    view: SplitViewRevision,
    teach_similar: bool,
}

/// What the job writes in one transaction.
#[derive(Clone)]
pub struct ChoicePage {
    stamp: Stamp,
    work: Work,
}

#[derive(Clone)]
enum Work {
    Notes(Vec<ReadNote>),
    Lessons(Vec<LessonChange>),
}

/// One conversation in one split, as the job saw it.
#[derive(Clone)]
struct Item {
    thread: ThreadRef,
    split: String,
    /// The revision of the mail.
    dirty: i64,
}

/// What the mail of a choice or of a saved example says.
#[derive(Clone)]
struct ReadNote {
    item: Item,
    /// The revision of the choice; 0 without one.
    revision: i64,
    question: String,
    reading: read::Reading,
}

#[derive(Clone)]
struct LessonChange {
    item: Item,
    remove: bool,
    /// The decision of the new lesson. The note holds its words.
    put: Option<RuleDecision>,
    note: NoteChange,
}

pub(crate) fn stamp(
    conn: &Connection,
    runtime: &RuntimeState,
    teach_similar: bool,
) -> StoreResult<Stamp> {
    let lessons = conn
        .prepare_cached("SELECT revision FROM split_personal_clock WHERE id=1")?
        .query_row([], |row| row.get(0))?;
    Ok(Stamp {
        generation: runtime.generation,
        rules: runtime.rules_revision,
        lessons,
        view: runtime.view_revision,
        teach_similar,
    })
}

/// `None` when each choice that can teach has its lesson.
pub(crate) fn next_page(conn: &Connection, stamp: Stamp) -> StoreResult<Option<ChoicePage>> {
    snapshot_read(conn, |conn| {
        let entries = entries::all(conn)?;
        let splits = entries::questions(conn)?;
        let owners = entries::owners(conn)?;
        let work = match plan::next(&entries, &splits, &owners, stamp.teach_similar) {
            Step::Read(unread) => Work::Notes(
                unread
                    .into_iter()
                    .map(|at| read_note(conn, &entries[at], &splits))
                    .collect::<StoreResult<_>>()?,
            ),
            Step::Change(changes) => Work::Lessons(
                changes
                    .iter()
                    .map(|change| lesson_change(conn, &entries[change.entry], change))
                    .collect::<StoreResult<_>>()?,
            ),
            Step::Settled => return Ok(None),
        };
        Ok(Some(ChoicePage { stamp, work }))
    })
}

fn item(conn: &Connection, entry: &Entry) -> StoreResult<Item> {
    Ok(Item {
        thread: thread_ref(conn, entry.thread)?.ok_or(SplitStoreError::Conflict)?,
        split: entry.split.clone(),
        dirty: entry.dirty,
    })
}

fn read_note(conn: &Connection, entry: &Entry, splits: &Questions) -> StoreResult<ReadNote> {
    let Some((hash, Ok(question))) = splits.get(&entry.split) else {
        return Err(SplitStoreError::Conflict);
    };
    let item = item(conn, entry)?;
    let at = entry.choice.as_ref().map(|choice| choice.at);
    let reading = read::read(conn, &item.thread, question, at)?;
    Ok(ReadNote {
        item,
        revision: entry.choice.as_ref().map_or(0, |choice| choice.revision),
        question: hash.clone(),
        reading,
    })
}

fn lesson_change(conn: &Connection, entry: &Entry, change: &Change) -> StoreResult<LessonChange> {
    let choice = entry.choice.as_ref().filter(|_| change.put);
    Ok(LessonChange {
        item: item(conn, entry)?,
        remove: change.remove,
        put: choice.map(|choice| choice.decision),
        note: change.note,
    })
}
