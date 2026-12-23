use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;
use uuid::Uuid;

use super::types::StoreResult;
use super::{RuntimeState, SplitStoreError};
use crate::splits::{
    ConfigRevision, InputHash, RulesRevision, RuntimeGeneration, SplitViewRevision, ThreadRef,
};

pub fn runtime(conn: &Connection) -> StoreResult<RuntimeState> {
    let row = conn
        .query_row(
            "SELECT config_revision,generation,view_revision,next_rule_revision,
        enabled,ready,daily_request_limit FROM split_runtime WHERE singleton=1",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, bool>(4)?,
                    row.get::<_, bool>(5)?,
                    row.get::<_, u32>(6)?,
                ))
            },
        )
        .optional()?
        .ok_or(SplitStoreError::NotReady)?;
    Ok(RuntimeState {
        revision: row
            .0
            .parse::<ConfigRevision>()
            .map_err(|_| SplitStoreError::InvalidInput)?,
        generation: RuntimeGeneration(row.1),
        view_revision: SplitViewRevision(row.2),
        rules_revision: RulesRevision(row.3 - 1),
        enabled: row.4,
        ready: row.5,
        daily_request_limit: row.6,
    })
}

pub fn thread_ref(conn: &Connection, thread_id: i64) -> StoreResult<Option<ThreadRef>> {
    let row = conn
        .query_row(
            "SELECT t.account_id,a.address,t.remote_id,s.incarnation
        FROM threads t JOIN accounts a ON a.id=t.account_id
        JOIN split_thread_state s ON s.thread_id=t.id WHERE t.id=?1",
            [thread_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    row.map(
        |(account_id, account_address, remote_thread_id, incarnation)| {
            Ok(ThreadRef {
                account_id,
                account_address,
                thread_id,
                remote_thread_id,
                incarnation: Uuid::parse_str(&incarnation)
                    .map_err(|_| SplitStoreError::InvalidInput)?,
            })
        },
    )
    .transpose()
}

pub(super) fn check_thread(conn: &Connection, expected: &ThreadRef) -> StoreResult<()> {
    if thread_ref(conn, expected.thread_id)?.as_ref() != Some(expected) {
        return Err(SplitStoreError::Conflict);
    }
    Ok(())
}

/// A failed command rolls back its own writes even if its outer writer commits other work.
pub(super) fn atomic<T>(
    tx: &Transaction<'_>,
    operation: impl FnOnce() -> StoreResult<T>,
) -> StoreResult<T> {
    tx.execute_batch("SAVEPOINT rail_split_command")?;
    match operation() {
        Ok(value) => {
            tx.execute_batch("RELEASE rail_split_command")?;
            Ok(value)
        }
        Err(error) => {
            tx.execute_batch("ROLLBACK TO rail_split_command; RELEASE rail_split_command")?;
            Err(error)
        }
    }
}

/// Reuse a caller's snapshot, or open a deferred read transaction on an autocommit reader.
pub(super) fn snapshot_read<T>(
    conn: &Connection,
    read: impl FnOnce(&Connection) -> StoreResult<T>,
) -> StoreResult<T> {
    if !conn.is_autocommit() {
        return read(conn);
    }
    let tx = conn.unchecked_transaction()?;
    let value = read(&tx)?;
    tx.commit()?;
    Ok(value)
}

pub(super) fn bump_view(conn: &Connection) -> StoreResult<()> {
    if conn.execute(
        "UPDATE split_runtime SET view_revision=view_revision+1
        WHERE singleton=1 AND view_revision<9223372036854775807",
        [],
    )? != 1
    {
        return Err(SplitStoreError::InvalidInput);
    }
    Ok(())
}

pub(super) fn next_rule_revision(conn: &Connection) -> StoreResult<i64> {
    conn.query_row(
        "UPDATE split_runtime SET next_rule_revision=next_rule_revision+1
        WHERE singleton=1 AND next_rule_revision<9223372036854775807
        RETURNING next_rule_revision-1",
        [],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

pub(super) fn consented(conn: &Connection, account_id: i64) -> StoreResult<bool> {
    let current = super::consent::current_sql("a");
    let sql = format!("SELECT 1 FROM split_accounts a WHERE account_id=?1 AND {current}");
    Ok(conn.prepare_cached(&sql)?.exists([account_id])?)
}

/// What must stay the same from a user's review of a conversation until its save.
#[derive(Clone, PartialEq, Serialize)]
pub(super) struct ReviewedMail {
    /// Each change of the mail raises this number.
    version: i64,
    /// The store holds another text for this version than the review read.
    other_text: Option<String>,
}

/// The worker prepares conversations for their next question while the user reads a review. It
/// then stores the hash of the same text, and that must not make the review invalid.
pub(super) fn reviewed_mail(
    conn: &Connection,
    thread_id: i64,
    text: Option<&InputHash>,
) -> StoreResult<Option<ReviewedMail>> {
    let Some((version, prepared, stored)) = current_input(conn, thread_id)? else {
        return Ok(None);
    };
    let is_of_older_mail = (1..version).contains(&prepared);
    let other_text = stored.filter(|stored| {
        !is_of_older_mail && text.is_some_and(|text| text.as_str() != stored.as_str())
    });
    Ok(Some(ReviewedMail {
        version,
        other_text,
    }))
}

pub(super) fn current_input(
    conn: &Connection,
    thread_id: i64,
) -> StoreResult<Option<(i64, i64, Option<String>)>> {
    Ok(conn
        .query_row(
            "SELECT dirty_revision,prepared_revision,input_hash FROM split_thread_state
        WHERE thread_id=?1",
            params![thread_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?)
}
