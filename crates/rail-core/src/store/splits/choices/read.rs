//! What the mail of one choice can teach.

use super::plan::{NO_TEXT, NUMBER, OWN_MESSAGE, TOO_LONG, TOO_SHORT, UNREADABLE};
use crate::error::ErrorClass;
use crate::splits::input::canonical_input;
use crate::splits::personalization::{Question, extract};
use crate::splits::{CanonicalInput, InputCompleteness, PartialReason, ThreadRef};
use crate::store::splits::{input, personal, types::StoreResult};
use rusqlite::{Connection, params};

/// The words and names of a mail, or the reason why it teaches nothing.
#[derive(Clone)]
pub(super) struct Reading {
    pub reason: Option<&'static str>,
    pub names: i64,
    pub features: Option<Vec<u8>>,
}

/// `at` is the time of the choice. Without a choice all mail of the conversation counts.
///
/// An error only when a later try can end in another way. One mail that can never be read must not
/// stop the lessons of all other mail.
pub(super) fn read(
    conn: &Connection,
    thread: &ThreadRef,
    question: &Question,
    at: Option<i64>,
) -> StoreResult<Reading> {
    let input = match mail(conn, thread, at) {
        Ok(Ok(input)) => input,
        Ok(Err(reason)) => return Ok(nothing(reason)),
        Err(error) if error.class() == ErrorClass::Permanent => {
            tracing::warn!(
                code = error.code(),
                "a mail cannot be read, so the choice about it teaches nothing"
            );
            return Ok(nothing(UNREADABLE));
        }
        Err(error) => return Err(error),
    };
    if let Some(reason) = why_not(&input) {
        return Ok(nothing(reason));
    }
    let Some(words) = extract(&input) else {
        return Ok(nothing(TOO_SHORT));
    };
    let names = question.seen_in(&input);
    if !question.has_every_number(names) {
        return Ok(nothing(NUMBER));
    }
    Ok(Reading {
        reason: None,
        names,
        features: Some(words.encode()),
    })
}

/// The mail that the choice is about, or the reason why there is none to read.
fn mail(
    conn: &Connection,
    thread: &ThreadRef,
    at: Option<i64>,
) -> StoreResult<Result<CanonicalInput, &'static str>> {
    if personal::is_too_large(conn, thread)? {
        return Ok(Err(TOO_LONG));
    }
    let mut raw = input::checked_raw_snapshot(conn, thread)?;
    if let Some(at) = at {
        let there = there_at(conn, thread, at)?;
        raw.messages
            .retain(|message| there.contains(&message.local_id));
    }
    if raw.messages.is_empty() {
        return Ok(Err(NO_TEXT));
    }
    Ok(canonical_input(&raw).map_err(|_| TOO_LONG))
}

/// The messages that the provider had received or Rail had stored at this time. A later message is
/// no part of the choice: its sender would decide what the choice teaches. The date in the header
/// is the word of the sender, so it proves nothing.
fn there_at(conn: &Connection, thread: &ThreadRef, at: i64) -> StoreResult<Vec<i64>> {
    let there = conn
        .prepare_cached(
            "SELECT id FROM messages
                WHERE thread_id=?1 AND (internal_date/1000<=?2 OR synced_at<=?2)",
        )?
        .query_map(params![thread.thread_id, at], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(there)
}

fn nothing(reason: &'static str) -> Reading {
    Reading {
        reason: Some(reason),
        names: 0,
        features: None,
    }
}

fn why_not(input: &CanonicalInput) -> Option<&'static str> {
    if let InputCompleteness::Partial { reasons } = &input.completeness {
        let missing = reasons.contains(&PartialReason::BodyMissing);
        return Some(if missing { NO_TEXT } else { TOO_LONG });
    }
    let newest = input.state["messages"].as_array()?.last()?;
    (newest["direction"] != "received").then_some(OWN_MESSAGE)
}
