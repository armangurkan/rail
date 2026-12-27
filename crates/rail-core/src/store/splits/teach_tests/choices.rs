//! The background job that keeps one lesson for each standing choice.

use super::filings::{
    NOW, ask_for_incidents, restore_together, restore_together_at, review, save, teach_together,
};
use super::*;
use crate::ops::splits::SplitRulesResetRequest;
use crate::splits::RuleDecision::{Exclude, Include};
use crate::splits::{ResolutionKind, ResolutionSource};
use crate::store::splits::choices;
use crate::store::splits::view::resolve_thread;

mod doubts;
mod filings;
mod forget;
mod job;
mod later_mail;
mod left_out;
mod names;
mod paths;
mod report;
mod states;
mod undo;
mod votes;
mod walk;
mod window;

/// What the background job would write next.
fn next_page(db: &Connection, config: &SplitSnapshot) -> Option<choices::ChoicePage> {
    let state = runtime(db).unwrap();
    let stamp = choices::stamp(db, &state, config.teach_similar).unwrap();
    choices::next_page(db, stamp).unwrap()
}

/// Works like the background job until nothing is left to do. Gives the number of pages.
fn teach_choices(db: &mut Connection, config: &SplitSnapshot) -> usize {
    teach_choices_and(db, config, |_| {})
}

/// The same, with a look at the store after each page.
fn teach_choices_and(
    db: &mut Connection,
    config: &SplitSnapshot,
    look: impl Fn(&Connection),
) -> usize {
    for pages in 0..500 {
        let Some(page) = next_page(db, config) else {
            return pages;
        };
        assert!(write(db, |tx| choices::apply_page(tx, &page)));
        look(db);
    }
    panic!("the job finds work again and again");
}

/// Which of these conversations stand in the first split and not in the Inbox.
fn inside(db: &Connection, config: &SplitSnapshot, ids: &[i64]) -> Vec<i64> {
    let split = listed(db, 1, Some(config.definitions[0].id));
    let inbox = listed(db, 1, None);
    let mut ids = ids.to_vec();
    ids.retain(|id| split.contains(id) && !inbox.contains(id));
    ids
}

/// One lesson: the conversation, the place of its split in the settings, the decision, and whether
/// it comes from a choice.
type Lesson = (i64, usize, i64, bool);

/// What the lessons say about a conversation in the first split.
fn verdict(db: &Connection, config: &SplitSnapshot, id: i64) -> Option<ResolutionKind> {
    let resolutions = resolve_thread(db, id, &[]).unwrap();
    let resolution = &resolutions[&config.definitions[0].id];
    (resolution.source == ResolutionSource::Personal).then_some(resolution.kind)
}

fn lessons(db: &Connection, config: &SplitSnapshot) -> Vec<Lesson> {
    let place = |split: &str| {
        let mut splits = config.definitions.iter();
        splits.position(|d| d.id.to_string() == split).unwrap()
    };
    let mut lessons: Vec<Lesson> = db
        .prepare("SELECT thread_id,split_id,decision,fact IS 'choice' FROM split_personal_examples")
        .unwrap()
        .query_map([], |r| {
            let split: String = r.get(1)?;
            Ok((r.get(0)?, place(&split), r.get(2)?, r.get(3)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    lessons.sort_unstable();
    lessons
}

/// Conversation, ordinal, decision, shown suggestion, fact and words of a lesson.
type Saved = (i64, i64, i64, Option<i64>, Option<String>, Vec<u8>);

/// Every lesson with everything that it holds.
fn saved(db: &Connection) -> Vec<Saved> {
    db.prepare(
        "SELECT thread_id,ordinal,decision,shown,fact,features FROM split_personal_examples
         ORDER BY thread_id",
    )
    .unwrap()
    .query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
        ))
    })
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

/// The conversation and the reason of each note.
fn notes(db: &Connection) -> Vec<(i64, Option<String>)> {
    db.prepare("SELECT thread_id,reason FROM split_choice_notes ORDER BY thread_id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// The number of accounts whose Inbox waits for a look.
fn reviews(db: &Connection) -> i64 {
    let waiting = "SELECT count(*) FROM split_personal_reviews";
    db.query_row(waiting, [], |row| row.get(0)).unwrap()
}

/// Rail has another text for a conversation.
fn changed(db: &mut Connection, id: i64) {
    mark_fetched_thread_bodies(db, id);
    write(db, |tx| mark_dirty(tx, &[id], DirtyReason::Semantic));
}

/// Another message comes into a conversation. The provider receives it at this time.
fn reply(db: &mut Connection, thread: i64, id: i64, sender: &str, at: i64, body: &str) {
    db.execute(
        "INSERT INTO messages(id,account_id,thread_id,remote_id,subject,from_json,to_json,date,
            internal_date,synced_at,snippet,body_text,body_fetched_at)
         SELECT ?2,account_id,thread_id,CAST(?2 AS TEXT),subject,
            json_array(json_object('address',?3)),to_json,?4,?4*1000,?4,snippet,?5,1
            FROM messages WHERE id=?1",
        params![thread, id, sender, at, body],
    )
    .unwrap();
    changed(db, thread);
}

/// The answer for this conversation only, without **Teach similar mail**.
fn choose(
    db: &mut Connection,
    config: &SplitSnapshot,
    id: i64,
    answer: RuleDecision,
) -> SplitTeachUndoRequest {
    save(db, config, id, answer, false, false)
}

fn undo_answer(db: &mut Connection, answer: &SplitTeachUndoRequest) {
    write(db, |tx| rules::teach_undo(tx, answer, NOW + 24));
}

fn reset(db: &mut Connection, config: &SplitSnapshot, id: i64) {
    reset_at(db, config, (id, 0), NOW + 21);
}

/// Ends the choice about a conversation in one split, given by its place in the settings.
fn reset_at(
    db: &mut Connection,
    config: &SplitSnapshot,
    (id, place): (i64, usize),
    now: i64,
) -> UndoToken {
    let reset = SplitRulesResetRequest {
        thread: thread_ref(db, id).unwrap().unwrap(),
        split_id: Some(config.definitions[place].id),
        scope: SplitScope::Conversation,
        expected_rules_revision: runtime(db).unwrap().rules_revision,
        expected_revision: config.revision.clone(),
    };
    write(db, |tx| reset_rules(tx, &reset, now)).undo_token
}

/// Two splits with plain questions. Conversations 1 and 3 have a text that can teach.
fn readable() -> (Connection, SplitSnapshot) {
    let (mut db, config) = fixture();
    contents(&db, 1, "Pager alert 0101", ALERT);
    arrive(&mut db, 1, 3, "Pager alert 0103", ALERT);
    (db, config)
}
