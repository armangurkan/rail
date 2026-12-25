//! What the mail of one choice can teach.

use super::plan::{NO_TEXT, NUMBER, OWN_MESSAGE, TOO_LONG, TOO_SHORT, UNREADABLE};
use crate::error::ErrorClass;
use crate::splits::personalization::{Question, extract};
use crate::splits::{CanonicalInput, InputCompleteness, PartialReason, ThreadRef};
use crate::store::splits::{personal, types::StoreResult};
use rusqlite::Connection;

/// The words and names of a mail, or the reason why it teaches nothing.
#[derive(Clone)]
pub(super) struct Reading {
    pub reason: Option<&'static str>,
    pub names: i64,
    pub features: Option<Vec<u8>>,
}

/// An error only when a later try can end in another way. One mail that can never be read must not
/// stop the lessons of all other mail.
pub(super) fn read(
    conn: &Connection,
    thread: &ThreadRef,
    question: &Question,
) -> StoreResult<Reading> {
    let input = match personal::bounded_input(conn, thread) {
        Ok(input) => input,
        Err(error) if error.class() == ErrorClass::Permanent => {
            tracing::warn!(
                code = error.code(),
                "a mail cannot be read, so the choice about it teaches nothing"
            );
            return Ok(nothing(UNREADABLE));
        }
        Err(error) => return Err(error),
    };
    let Some(input) = input.map(|input| input.canonical) else {
        return Ok(nothing(TOO_LONG));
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
