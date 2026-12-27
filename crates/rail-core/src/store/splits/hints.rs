//! The hint in a question to Jev: which mail is asked with it, and what its answer does.

pub(crate) mod answers;
pub(crate) mod evidence;

use rusqlite::{Connection, OptionalExtension, params};

use super::common::{consented, runtime};
use super::status::{effective_day, requests_started};
use super::types::StoreResult;
use crate::config::splits::UNLIMITED_DAILY_REQUESTS;
use crate::splits::HintForm;
use crate::splits::hosted_consent::HINT_CONSENT_VERSION;

/// Whether this store has the tables of the hint. Without them every question is a plain one.
fn installed(conn: &Connection) -> StoreResult<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT count(*)=4 FROM main.sqlite_schema WHERE type='table' AND name IN
             ('split_hint_accounts','split_hint_uses','split_hint_tests','split_hint_answers')",
        )?
        .query_row([], |row| row.get(0))?)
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

/// The hint that passed its test in this split, while the split still has the question of the test.
fn in_use(conn: &Connection, account: i64, split: &str) -> StoreResult<Option<HintForm>> {
    let number: Option<i64> = conn
        .prepare_cached(
            "SELECT u.form FROM split_hint_uses u JOIN split_definitions d
             ON d.id=u.split_id AND d.question_hash=u.question_hash AND d.enabled=1
             WHERE u.account_id=?1 AND u.split_id=?2 AND u.state='in_use'",
        )?
        .query_row(params![account, split], |row| row.get(0))
        .optional()?;
    Ok(number.and_then(HintForm::from_number))
}

/// Fewer than half of the requests of the day are used, or the day has no limit. New mail keeps the
/// other half.
pub(super) fn budget_has_room(conn: &Connection, now: i64) -> StoreResult<bool> {
    let limit = runtime(conn)?.daily_request_limit;
    if limit == UNLIMITED_DAILY_REQUESTS {
        return Ok(true);
    }
    let started = requests_started(conn, &effective_day(conn, now)?)?;
    Ok(u64::from(started) * 2 < u64::from(limit))
}
