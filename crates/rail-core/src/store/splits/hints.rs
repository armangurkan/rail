//! The hint in a question to Jev: which mail is asked with it, and what its answer does.

pub(crate) mod answers;
pub(crate) mod consent;
pub(crate) mod doubts;
pub(crate) mod evidence;
pub(crate) mod lane;
mod plan;
pub(crate) mod read;
pub(crate) mod settle;
mod uses;

use rusqlite::{Connection, OptionalExtension, params};

use super::common::{consented, runtime};
use super::status::{effective_day, requests_started};
use super::types::StoreResult;
use crate::config::splits::UNLIMITED_DAILY_REQUESTS;
use crate::splits::HintForm;
use crate::splits::hosted_consent::HINT_CONSENT_VERSION;

const TABLES: [&str; 5] = [
    "split_hint_accounts",
    "split_hint_uses",
    "split_hint_tests",
    "split_hint_answers",
    "split_trainings",
];

/// Whether this store has the tables of the hint. Without them every question is a plain one. The
/// queue asks this for each conversation, so the answer comes from the schema that SQLite holds in
/// memory. A statement would read the list of all tables again each time. SQLite looks for a
/// changed schema when a statement uses a table, so a caller runs such a statement first.
fn installed(conn: &Connection) -> StoreResult<bool> {
    for table in TABLES {
        if !conn.table_exists(Some("main"), table)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether the person of this account agreed to hints with the words of today, and choices teach.
pub(super) fn allowed(conn: &Connection, account: i64) -> StoreResult<bool> {
    if !installed(conn)? {
        return Ok(false);
    }
    let agreed = conn
        .prepare_cached(
            "SELECT 1 FROM split_hint_accounts
             WHERE account_id=?1 AND consent_version=?2 AND enabled=1",
        )?
        .exists(params![account, HINT_CONSENT_VERSION])?;
    Ok(agreed && consented(conn, account)?)
}

/// A hint that passed its test, and the question that it passed the test with.
struct HintInUse {
    form: HintForm,
    question_hash: String,
}

/// The hint that passed its test in this split, while the split still has the question of the test.
fn in_use(conn: &Connection, account: i64, split: &str) -> StoreResult<Option<HintInUse>> {
    let found: Option<(i64, String)> = conn
        .prepare_cached(
            "SELECT u.form,u.question_hash FROM split_hint_uses u JOIN split_definitions d
             ON d.id=u.split_id AND d.question_hash=u.question_hash AND d.enabled=1
             WHERE u.account_id=?1 AND u.split_id=?2 AND u.state='in_use'",
        )?
        .query_row(params![account, split], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    Ok(found.and_then(|(form, question_hash)| {
        Some(HintInUse {
            form: HintForm::from_number(form)?,
            question_hash,
        })
    }))
}

/// One more request leaves new mail at least half of the daily limit, or the day has no limit.
pub(super) fn budget_has_room(conn: &Connection, now: i64) -> StoreResult<bool> {
    let limit = runtime(conn)?.daily_request_limit;
    if limit == UNLIMITED_DAILY_REQUESTS {
        return Ok(true);
    }
    let started = requests_started(conn, &effective_day(conn, now)?)?;
    Ok((u64::from(started) + 1) * 2 <= u64::from(limit))
}
