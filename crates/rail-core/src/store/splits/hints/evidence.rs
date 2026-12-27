//! How the person filed the earlier mail of a sender.

use rusqlite::{Connection, params};

use super::super::types::StoreResult;

/// One choice can be an accident. Two in the same direction, and none in the other, are a habit.
const EVIDENCE_CHOICES: i64 = 2;

/// Choices that show a habit: the person's own choices about one conversation, without the
/// exceptions and without those that Rail had to forget. Such a mark belongs to one choice, so a
/// newer choice about the same mail counts again.
const COUNTED: &str = "r.scope='conversation' AND NOT EXISTS(SELECT 1 FROM split_choice_notes n
    WHERE n.thread_id=r.thread_id AND n.split_id=r.split_id AND n.rule_revision=r.revision
    AND n.reason IN ('set_aside','forgotten'))";

/// The number of choices to put mail of a sender into a split, and to take it out.
#[derive(Clone, Copy, Default)]
pub(in crate::store::splits) struct Tally {
    pub included: i64,
    pub excluded: i64,
}

impl Tally {
    /// Whether mail of this sender belongs into the split. `None`: the choices show no habit.
    pub(in crate::store::splits) fn direction(self) -> Option<bool> {
        match (self.included, self.excluded) {
            (EVIDENCE_CHOICES.., 0) => Some(true),
            (0, EVIDENCE_CHOICES..) => Some(false),
            _ => None,
        }
    }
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
        "SELECT count(*) FILTER (WHERE r.decision='include'),
            count(*) FILTER (WHERE r.decision='exclude')
         FROM split_rules r JOIN split_thread_state s ON s.thread_id=r.thread_id
         WHERE r.account_id=?1 AND r.split_id=?2 AND r.thread_id IS NOT ?3 AND s.anchor_sender=?4
           AND {COUNTED}"
    );
    Ok(conn
        .prepare_cached(&sql)?
        .query_row(params![account, split, without, sender], |row| {
            Ok(Tally {
                included: row.get(0)?,
                excluded: row.get(1)?,
            })
        })?)
}
