//! The last training of the local model of each split. The window about learning names it.

use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::ops::daemon::SplitTrainingStatus;
use crate::ops::splits::SplitTrainingReport;
use crate::store::splits::types::StoreResult;

const TABLE: &str = "split_trainings";

/// Remember the training of a model that is used from now on. A model without an example had none,
/// and the training of the model before it says nothing any more.
pub(in crate::store::splits) fn record_training(
    tx: &Transaction<'_>,
    (account, split): (i64, &str),
    fit: Option<&(SplitTrainingStatus, Duration)>,
) -> StoreResult<()> {
    if !tx.table_exists(Some("main"), TABLE)? {
        return Ok(());
    }
    let Some((status, length)) = fit else {
        tx.prepare_cached("DELETE FROM split_trainings WHERE account_id=?1 AND split_id=?2")?
            .execute(params![account, split])?;
        return Ok(());
    };
    tx.prepare_cached(
        "INSERT OR REPLACE INTO split_trainings(account_id,split_id,finished_at,backend,
             device_name,fallback_reason,signed_examples,milliseconds)
         VALUES(?1,?2,unixepoch(),?3,?4,?5,?6,?7)",
    )?
    .execute(params![
        account,
        split,
        status.backend,
        status.device_name,
        status.fallback_reason,
        i64::try_from(status.signed_examples).unwrap_or(i64::MAX),
        i64::try_from(length.as_millis()).unwrap_or(i64::MAX),
    ])?;
    Ok(())
}

/// The training of the model that this split uses now. A model ends with its last example. It also
/// ends when the person takes an answer back, until Rail trained again.
pub(in crate::store::splits) fn last_training(
    conn: &Connection,
    account: i64,
    split: &str,
) -> StoreResult<Option<SplitTrainingReport>> {
    if !conn.table_exists(Some("main"), TABLE)? {
        return Ok(None);
    }
    let mut statement = conn.prepare_cached(
        "SELECT t.finished_at,t.milliseconds,t.backend,t.device_name,t.fallback_reason,
                t.signed_examples
         FROM split_trainings t JOIN split_reward_models m
           ON m.account_id=t.account_id AND m.split_id=t.split_id AND m.active<>0
         WHERE t.account_id=?1 AND t.split_id=?2",
    )?;
    let report = statement.query_row(params![account, split], |row| {
        Ok(SplitTrainingReport {
            finished_at: row.get(0)?,
            milliseconds: row.get::<_, u32>(1)?.into(),
            status: SplitTrainingStatus {
                backend: row.get(2)?,
                device_name: row.get(3)?,
                fallback_reason: row.get(4)?,
                signed_examples: row.get::<_, u32>(5)? as usize,
            },
        })
    });
    Ok(report.optional()?)
}
