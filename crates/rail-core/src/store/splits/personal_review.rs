//! Revisit existing Inbox mail locally, for example after a new lesson or a newly trained model.
//! A durable cursor walks folder membership, so archive size does not determine the work per turn.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::common::{atomic, bump_view, consented, current_input, snapshot_read};
use super::schema::CURRENT_DECISION;
use super::types::StoreResult;
use super::{personal, reward, runtime, schema, thread_ref, view};
use crate::splits::{PreparedInput, RuntimeGeneration};
use crate::store::view::IN_INBOX;

const PAGE: u16 = 4;

#[cfg(test)]
mod tests;

#[derive(Clone)]
struct Cursor {
    account: i64,
    token: Vec<u8>,
    folder: i64,
    row: i64,
    until: i64,
}

#[derive(Clone)]
pub struct PersonalReviewPage {
    generation: RuntimeGeneration,
    cursor: Cursor,
    next: Option<(i64, i64)>,
    inputs: Vec<(PreparedInput, Option<reward::Scores>)>,
}

/// Look at the Inbox of an account again from the start.
pub(super) fn request(conn: &Connection, account: i64) -> StoreResult<()> {
    conn.prepare_cached(
        "INSERT INTO split_personal_reviews(account_id,token,until_row)
        VALUES(?1,randomblob(16),(SELECT coalesce(max(rowid),0) FROM message_folders))
        ON CONFLICT(account_id) DO UPDATE SET token=excluded.token,folder=0,cursor=0,
        until_row=excluded.until_row,pages=0",
    )?
    .execute([account])?;
    Ok(())
}

pub(crate) fn next_page(
    conn: &Connection,
    generation: RuntimeGeneration,
) -> StoreResult<Option<PersonalReviewPage>> {
    snapshot_read(conn, |conn| {
        let current = super::consent::current_sql("a");
        let cursor = conn
            .prepare_cached(&format!(
                "SELECT q.account_id, q.token, q.folder, q.cursor, q.until_row
            FROM split_personal_reviews q JOIN split_accounts a ON a.account_id=q.account_id
            WHERE {current} ORDER BY q.pages,q.account_id LIMIT 1",
            ))?
            .query_row([], |r| {
                Ok(Cursor {
                    account: r.get(0)?,
                    token: r.get(1)?,
                    folder: r.get(2)?,
                    row: r.get(3)?,
                    until: r.get(4)?,
                })
            })
            .optional()?;
        let Some(cursor) = cursor else {
            return Ok(None);
        };
        let mut page = PersonalReviewPage {
            generation,
            cursor,
            next: None,
            inputs: Vec::new(),
        };
        let folder = conn
            .prepare_cached(
                "SELECT id FROM folders WHERE account_id=?1 AND kind='inbox'
            AND id>=?2 ORDER BY id LIMIT 1",
            )?
            .query_row(params![page.cursor.account, page.cursor.folder], |r| {
                r.get::<_, i64>(0)
            })
            .optional()?;
        if let Some(folder) = folder {
            read_folder(conn, &mut page, folder)?;
        }
        Ok(Some(page))
    })
}

fn read_folder(conn: &Connection, page: &mut PersonalReviewPage, folder: i64) -> StoreResult<()> {
    let start = if page.cursor.folder == folder {
        page.cursor.row
    } else {
        0
    };
    let mut stmt = conn.prepare_cached("SELECT f.rowid,m.thread_id FROM message_folders AS f INDEXED BY message_folders_by_folder
        CROSS JOIN messages m ON m.id=f.message_id WHERE f.folder_id=?1 AND f.rowid>?2 AND f.rowid<=?3
        ORDER BY f.rowid LIMIT ?4")?;
    let rows = stmt
        .query_map(params![folder, start, page.cursor.until, PAGE], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    page.next = if rows.len() == usize::from(PAGE) {
        rows.last().map(|(row, _)| (folder, *row))
    } else {
        folder.checked_add(1).map(|next| (next, 0))
    };
    for id in rows.into_iter().map(|(_, id)| id).collect::<BTreeSet<_>>() {
        if view::eligible_thread(conn, id)?
            && let Some(thread) = thread_ref(conn, id)?
            && thread.account_id == page.cursor.account
            && let Some(input) = personal::bounded_input(conn, &thread)?
        {
            let scores = reward::rescore(conn, &input)?;
            page.inputs.push((input, scores));
        }
    }
    Ok(())
}

pub(super) fn apply_page(tx: &Transaction<'_>, page: &PersonalReviewPage) -> StoreResult<()> {
    atomic(tx, || {
        let state = runtime(tx)?;
        if state.generation != page.generation
            || !state.enabled
            || !state.ready
            || !consented(tx, page.cursor.account)?
        {
            return Ok(());
        }
        if !advance_cursor(tx, page)? {
            return Ok(());
        }
        if page.next.is_none() {
            reward::finish_overflow(tx, page.cursor.account)?;
            // The review did not read a conversation that is too long to compare.
            settle_jobs(tx)?;
        }
        let mut filed = false;
        for (input, scores) in &page.inputs {
            let id = input.thread.thread_id;
            if thread_ref(tx, id)?.as_ref() == Some(&input.thread)
                && view::eligible_thread(tx, id)?
                && current_input(tx, id)?
                    .is_some_and(|(dirty, _, _)| dirty == input.expected_dirty_revision)
            {
                let before = view::resolve_thread(tx, id, &[])?;
                let had_decision = schema::has_local_decision(tx, id)?;
                personal::apply_current(tx, input)?;
                if let Some(scores) = scores {
                    reward::apply_scores(tx, scores)?;
                }
                schema::refresh_background_job(tx, id, had_decision)?;
                filed |= before != view::resolve_thread(tx, id, &[])?;
            }
        }
        if filed {
            bump_view(tx)?;
        }
        Ok(())
    })
}

/// Say that a lesson now speaks for other mail. A vote that was compared with the lessons before
/// that is computed again.
pub(super) fn move_lesson_clock(conn: &Connection) -> StoreResult<()> {
    conn.prepare_cached("UPDATE split_personal_clock SET revision=revision+1 WHERE id=1")?
        .execute([])?;
    Ok(())
}

/// Moves with every lesson that is saved or removed, and when a note changes what a lesson says.
pub(crate) fn lesson_clock(conn: &Connection) -> StoreResult<i64> {
    Ok(conn
        .prepare_cached("SELECT revision FROM split_personal_clock WHERE id=1")?
        .query_row([], |r| r.get(0))?)
}

/// Refresh the job of every conversation with a recorded local decision, in the accounts that
/// wait for no review. A review does not reach all of them: an account without a lesson has no
/// review, and `personal::bounded_input` refuses a long conversation. A waiting review can still
/// file a conversation, so it comes first and ends with this check.
///
/// Only two kinds need a visit: a conversation whose question waits for the hosted model, and
/// one in the Inbox whose record no longer holds. A record outlives the mail in the Inbox, so
/// their number grows with each month of use.
pub(super) fn settle_jobs(tx: &Transaction<'_>) -> StoreResult<()> {
    atomic(tx, || {
        let recorded = tx
            .prepare_cached(&to_settle())?
            .query_map([], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in recorded {
            schema::refresh_background_job(tx, id, true)?;
        }
        Ok(())
    })
}

/// The conversations that `settle_jobs` visits. The index holds only what a lesson or an answer
/// filed. SQLite would read each conversation of each split instead, because that order is sorted.
pub(super) fn to_settle() -> String {
    format!(
        "SELECT DISTINCT m.thread_id
        FROM split_memberships m INDEXED BY split_memberships_by_lesson
        JOIN threads t ON t.id=m.thread_id
        JOIN split_definitions d ON d.id=m.split_id AND d.enabled=1
        WHERE m.personal_revision IS NOT NULL
        AND NOT EXISTS(SELECT 1 FROM split_personal_reviews q WHERE q.account_id=t.account_id)
        AND (EXISTS(SELECT 1 FROM split_jobs j WHERE j.thread_id=m.thread_id AND j.suspended=0)
          OR (NOT {CURRENT_DECISION} AND {IN_INBOX}))"
    )
}

fn advance_cursor(tx: &Transaction<'_>, page: &PersonalReviewPage) -> StoreResult<bool> {
    let c = &page.cursor;
    // Cursor movement and publication are one transaction. A new lesson,
    // restart, or racing reader cannot publish an obsolete page.
    let admitted = if let Some((folder, row)) = page.next {
        tx.execute(
            "UPDATE split_personal_reviews SET folder=?5,cursor=?6,pages=pages+1
                WHERE account_id=?1 AND token=?2 AND folder=?3 AND cursor=?4",
            params![c.account, c.token, c.folder, c.row, folder, row],
        )?
    } else {
        tx.execute("DELETE FROM split_personal_reviews WHERE account_id=?1 AND token=?2 AND folder=?3 AND cursor=?4",
                params![c.account,c.token,c.folder,c.row])?
    };
    Ok(admitted != 0)
}
