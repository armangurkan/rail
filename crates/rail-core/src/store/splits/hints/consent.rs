//! The approval of a person for hints in one account.
//!
//! It stands on the approval for hosted sorting of the same account, and it ends with it. Each
//! change tells the worker and the windows that something is new.

use rusqlite::{Connection, Params, Transaction, params};

use super::super::common::{bump_view, consented};
use super::super::consent::current_sql;
use super::super::types::{SplitStoreError, StoreResult};
use super::installed;
use crate::splits::SplitId;
use crate::splits::hosted_consent::HINT_CONSENT_VERSION;

/// The person agreed to the words of today. The results of earlier tests stay.
pub(in crate::store::splits) fn allow(
    tx: &Transaction<'_>,
    account: i64,
    enabled: bool,
    now: i64,
) -> StoreResult<()> {
    if !consented(tx, account)? || !installed(tx)? {
        return Err(SplitStoreError::NotReady);
    }
    change(
        tx,
        "INSERT INTO split_hint_accounts(account_id,consent_version,approved_at,enabled)
         VALUES(?1,?2,?3,?4) ON CONFLICT(account_id) DO UPDATE SET
         consent_version=excluded.consent_version,approved_at=excluded.approved_at,
         enabled=excluded.enabled",
        params![account, HINT_CONSENT_VERSION, now, enabled],
    )?;
    Ok(())
}

/// End the approval. The results and the tests of the account go with it.
pub(in crate::store::splits) fn stop(tx: &Transaction<'_>, account: i64) -> StoreResult<bool> {
    change(
        tx,
        "DELETE FROM split_hint_accounts WHERE account_id=?1",
        [account],
    )
}

/// Forget a result without a hint in use, so that a new test begins. The window offers that only
/// for such a result, and its key press can come late: a test that runs goes on, because a new one
/// would send its conversations again, and a hint that helps stays.
pub(in crate::store::splits) fn reset(
    tx: &Transaction<'_>,
    account: i64,
    split: SplitId,
) -> StoreResult<bool> {
    change(
        tx,
        "DELETE FROM split_hint_uses WHERE account_id=?1 AND split_id=?2
         AND state IN ('not_better','taken_back','model_changed')",
        params![account, split.to_string()],
    )
}

/// While choices teach nothing, they also give no hint. The approval and the results stay.
pub(in crate::store::splits) fn follow_switch(
    tx: &Transaction<'_>,
    teach_similar: bool,
) -> StoreResult<()> {
    change(
        tx,
        "UPDATE split_hint_accounts SET enabled=?1 WHERE enabled<>?1",
        [teach_similar],
    )?;
    Ok(())
}

/// Whether the statement changed a row. A store without the tables has no approval.
fn change(tx: &Transaction<'_>, sql: &str, values: impl Params) -> StoreResult<bool> {
    let changed = installed(tx)? && tx.execute(sql, values)? != 0;
    if changed {
        bump_view(tx)?;
    }
    Ok(changed)
}

/// The addresses of the accounts whose approval holds, in their order.
pub(crate) fn accounts(conn: &Connection) -> StoreResult<Vec<String>> {
    addresses(conn, "")
}

/// Those of them whose mail can get a hint now: none while choices teach nothing.
pub(crate) fn active_accounts(conn: &Connection) -> StoreResult<Vec<String>> {
    addresses(conn, "AND h.enabled=1")
}

fn addresses(conn: &Connection, which: &str) -> StoreResult<Vec<String>> {
    if !installed(conn)? {
        return Ok(Vec::new());
    }
    let current = current_sql("a");
    let sql = format!(
        "SELECT o.address FROM split_hint_accounts h
         JOIN split_accounts a ON a.account_id=h.account_id
         JOIN accounts o ON o.id=h.account_id
         WHERE h.consent_version=?1 AND {current} {which} ORDER BY o.address"
    );
    let mut statement = conn.prepare_cached(&sql)?;
    let addresses = statement.query_map([HINT_CONSENT_VERSION], |row| row.get(0))?;
    Ok(addresses.collect::<rusqlite::Result<_>>()?)
}
