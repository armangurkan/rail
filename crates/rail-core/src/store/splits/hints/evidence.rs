//! How the person filed the earlier mail of a sender.

use std::collections::BTreeMap;

use rusqlite::{Connection, Row, params};

use super::super::types::StoreResult;

/// One choice can be an accident. Two in the same direction, and none in the other, are a habit.
const EVIDENCE_CHOICES: i64 = 2;

/// The person's own choices about one conversation.
pub(super) const OWN: &str = "r.scope='conversation' AND r.decision IN ('include','exclude')";

/// The choice that a row `t` of a test compares still stands, in the same direction. A choice that
/// the person told Rail to forget as an example stands too: the conversation stays filed.
pub(super) fn stands() -> String {
    format!(
        "EXISTS(SELECT 1 FROM split_rules r
            WHERE r.thread_id=t.thread_id AND r.split_id=t.split_id AND r.account_id=t.account_id
            AND {OWN} AND (r.decision='include')=(t.choice>0))"
    )
}

/// A choice that shows no habit: an exception, or one that the person told Rail to forget. Such a
/// mark belongs to one choice, so a newer choice about the same mail counts again.
pub(super) const MARKED: &str = "EXISTS(SELECT 1 FROM split_choice_notes n
    WHERE n.thread_id=r.thread_id AND n.split_id=r.split_id AND n.rule_revision=r.revision
    AND n.reason IN ('set_aside','forgotten'))";

/// The first two columns of a statement that counts choices.
const COUNTS: &str = "count(*) FILTER (WHERE r.decision='include'),
    count(*) FILTER (WHERE r.decision='exclude')";

/// The number of choices to put mail of a sender into a split, and to take it out.
#[derive(Clone, Copy, Default)]
pub(in crate::store::splits) struct Tally {
    pub included: i64,
    pub excluded: i64,
}

impl Tally {
    /// The two columns of `COUNTS`.
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            included: row.get(0)?,
            excluded: row.get(1)?,
        })
    }

    /// Whether mail of this sender belongs into the split. `None`: the choices show no habit.
    pub(in crate::store::splits) fn direction(self) -> Option<bool> {
        match (self.included, self.excluded) {
            (EVIDENCE_CHOICES.., 0) => Some(true),
            (0, EVIDENCE_CHOICES..) => Some(false),
            _ => None,
        }
    }

    /// The same choices without one of them.
    pub(super) fn without(self, included: bool) -> Self {
        let one = i64::from(included);
        Self {
            included: self.included - one,
            excluded: self.excluded - (1 - one),
        }
    }
}

/// A direction as the tables hold it: 1 puts mail into the split, -1 takes it out.
pub(super) fn direction_number(included: bool) -> i64 {
    if included { 1 } else { -1 }
}

/// The choices of this account in one split that show a habit, for each sender.
pub(in crate::store::splits) fn tallies(
    conn: &Connection,
    account: i64,
    split: &str,
) -> StoreResult<BTreeMap<String, Tally>> {
    let sql = format!(
        "SELECT {COUNTS},s.anchor_sender
         FROM split_rules r JOIN split_thread_state s ON s.thread_id=r.thread_id
         WHERE r.account_id=?1 AND r.split_id=?2 AND s.anchor_sender IS NOT NULL
           AND {OWN} AND NOT {MARKED}
         GROUP BY s.anchor_sender"
    );
    let mut statement = conn.prepare_cached(&sql)?;
    let rows = statement.query_map(params![account, split], |row| {
        Ok((row.get(2)?, Tally::read(row)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The choices about mail of this sender in one split, without those about `without`.
pub(in crate::store::splits) fn tally(
    conn: &Connection,
    account: i64,
    split: &str,
    sender: &str,
    without: Option<i64>,
) -> StoreResult<Tally> {
    let sql = format!(
        "SELECT {COUNTS}
         FROM split_rules r JOIN split_thread_state s ON s.thread_id=r.thread_id
         WHERE r.account_id=?1 AND r.split_id=?2 AND r.thread_id IS NOT ?3 AND s.anchor_sender=?4
           AND {OWN} AND NOT {MARKED}"
    );
    Ok(conn
        .prepare_cached(&sql)?
        .query_row(params![account, split, without, sender], Tally::read)?)
}
