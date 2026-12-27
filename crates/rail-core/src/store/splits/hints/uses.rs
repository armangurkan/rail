//! What Rail found out about the hint of a split: the result of its test, and the comparison with
//! the plain question while the hint is in use.

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::evidence::{OWN, stands};
use crate::splits::{HintForm, INCLUDED_ABOVE};
use crate::store::splits::types::StoreResult;

/// With fewer answers to compare, one of them decides too much.
pub(super) const MIN_PAIRS: u8 = 5;

/// Rail takes no hint back for fewer corrections of its answers.
const MIN_CORRECTED: i64 = 3;

/// A use that still speaks about its split: the split is on and has the question of the use.
const PRESENT: &str = "split_hint_uses u JOIN split_definitions d
    ON d.id=u.split_id AND d.question_hash=u.question_hash AND d.enabled=1";

/// The hint of one split of an account.
pub(super) struct HintUse {
    account: i64,
    split: String,
}

/// Whether a test compares a choice that the person took back or changed.
pub(super) fn has_old_choice(conn: &Connection) -> StoreResult<bool> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM split_hint_tests t WHERE t.state<>'failed' AND NOT {})",
        stands()
    );
    let mut statement = conn.prepare_cached(&sql)?;
    Ok(statement.query_row([], |row| row.get(0))?)
}

/// These conversations leave their test. What Jev said about them does not count either.
pub(super) fn end_old_choices(tx: &Transaction<'_>) -> StoreResult<()> {
    let sql = format!(
        "UPDATE split_hint_tests AS t SET state='failed',plain=NULL,soft=NULL,firm=NULL
         WHERE t.state<>'failed' AND NOT {}",
        stands()
    );
    tx.execute(&sql, [])?;
    Ok(())
}

/// A test in which no conversation waits for an answer.
pub(super) fn finished_test(conn: &Connection) -> StoreResult<Option<HintUse>> {
    let sql = format!(
        "SELECT u.account_id,u.split_id FROM {PRESENT}
         WHERE u.state='testing' AND NOT EXISTS(SELECT 1 FROM split_hint_tests t
             WHERE t.account_id=u.account_id AND t.split_id=u.split_id AND t.state='waiting')
         LIMIT 1"
    );
    let found = conn.prepare_cached(&sql)?.query_row([], |row| {
        Ok(HintUse {
            account: row.get(0)?,
            split: row.get(1)?,
        })
    });
    Ok(found.optional()?)
}

/// The errors of a test: the answer put the mail into the split and the person did not, or the
/// other way round.
struct Errors {
    /// The conversations that Jev answered. The others failed, and say nothing.
    pairs: i64,
    plain: i64,
    soft: i64,
    firm: i64,
}

fn errors(conn: &Connection, test: &HintUse) -> StoreResult<Errors> {
    let mut statement = conn.prepare_cached(
        "SELECT count(*),count(*) FILTER (WHERE (plain>?3)<>(choice>0)),
             count(*) FILTER (WHERE (soft>?3)<>(choice>0)),
             count(*) FILTER (WHERE (firm>?3)<>(choice>0))
         FROM split_hint_tests WHERE account_id=?1 AND split_id=?2 AND state='answered'",
    )?;
    Ok(
        statement.query_row(params![test.account, test.split, INCLUDED_ABOVE], |row| {
            Ok(Errors {
                pairs: row.get(0)?,
                plain: row.get(1)?,
                soft: row.get(2)?,
                firm: row.get(3)?,
            })
        })?,
    )
}

/// The hint comes into use when one of its forms made fewer errors than the plain question. When
/// both forms made the same number, the soft one leaves Jev more room.
pub(super) fn judge(tx: &Transaction<'_>, test: &HintUse, now: i64) -> StoreResult<()> {
    let errors = errors(tx, test)?;
    let (form, wrong) = if errors.firm < errors.soft {
        (HintForm::Firm, errors.firm)
    } else {
        (HintForm::Soft, errors.soft)
    };
    let (state, form) = if errors.pairs < i64::from(MIN_PAIRS) {
        ("few", None)
    } else if wrong < errors.plain {
        ("in_use", Some(form.number()))
    } else {
        ("not_better", None)
    };
    let choices = own_choices(tx, test.account, &test.split)?;
    tx.prepare_cached(
        "UPDATE split_hint_uses SET state=?3,form=?4,choices=?5,pairs=?6,wrong_plain=?7,
             wrong_soft=?8,wrong_firm=?9,decided_at=?10,tested_at=?10
         WHERE account_id=?1 AND split_id=?2",
    )?
    .execute(params![
        test.account,
        test.split,
        state,
        form,
        choices,
        errors.pairs,
        errors.plain,
        errors.soft,
        errors.firm,
        now
    ])?;
    tx.prepare_cached("DELETE FROM split_hint_tests WHERE account_id=?1 AND split_id=?2")?
        .execute(params![test.account, test.split])?;
    Ok(())
}

/// The number of the person's own choices in this split.
pub(super) fn own_choices(conn: &Connection, account: i64, split: &str) -> StoreResult<i64> {
    let sql = format!(
        "SELECT count(*) FROM split_rules r WHERE r.account_id=?1 AND r.split_id=?2 AND {OWN}"
    );
    Ok(conn
        .prepare_cached(&sql)?
        .query_row(params![account, split], |row| row.get(0))?)
}

/// The answers to open questions since a hint is in use, and those that the person corrected.
struct Live {
    hinted: i64,
    hinted_corrected: i64,
    plain: i64,
    plain_corrected: i64,
}

impl Live {
    /// Whether the person corrected a larger part of the answers with the hint than of the plain
    /// ones, and there are enough of both to say so.
    fn is_worse(&self) -> bool {
        self.plain >= i64::from(MIN_PAIRS)
            && self.hinted_corrected >= MIN_CORRECTED
            && self.hinted_corrected * self.plain > self.plain_corrected * self.hinted
    }
}

/// An answer counts as the one that its question got, also when the habit ended since then: the
/// correction itself can end the habit. The times are not compared. Such an answer is stored only
/// while its question is open, so each standing choice is newer.
fn live(conn: &Connection, hint: &HintUse, since: i64) -> StoreResult<Live> {
    const CORRECTED: &str = "EXISTS(SELECT 1 FROM split_rules r
        WHERE r.thread_id=h.thread_id AND r.split_id=h.split_id AND r.account_id=h.account_id
          AND r.scope='conversation' AND r.decision=CASE
              WHEN (CASE h.arm WHEN 'hint' THEN h.hinted ELSE h.plain END)>?4 THEN 'exclude'
              ELSE 'include' END)";
    let sql = format!(
        "SELECT count(*) FILTER (WHERE h.arm='hint'),
             count(*) FILTER (WHERE h.arm='hint' AND {CORRECTED}),
             count(*) FILTER (WHERE h.arm='plain'),
             count(*) FILTER (WHERE h.arm='plain' AND {CORRECTED})
         FROM split_hint_answers h
         WHERE h.account_id=?1 AND h.split_id=?2 AND h.answered_at>=?3"
    );
    let values = params![hint.account, hint.split, since, INCLUDED_ABOVE];
    Ok(conn.prepare_cached(&sql)?.query_row(values, |row| {
        Ok(Live {
            hinted: row.get(0)?,
            hinted_corrected: row.get(1)?,
            plain: row.get(2)?,
            plain_corrected: row.get(3)?,
        })
    })?)
}

/// A hint in use that the person corrects more often than the plain question.
pub(super) fn worse_hint(conn: &Connection) -> StoreResult<Option<HintUse>> {
    let sql = format!(
        "SELECT u.account_id,u.split_id,u.decided_at FROM {PRESENT} WHERE u.state='in_use'"
    );
    let mut statement = conn.prepare_cached(&sql)?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let hint = HintUse {
            account: row.get(0)?,
            split: row.get(1)?,
        };
        if live(conn, &hint, row.get(2)?)?.is_worse() {
            return Ok(Some(hint));
        }
    }
    Ok(None)
}

/// The form and the numbers of the test stay, because the window shows them.
pub(super) fn take_back(tx: &Transaction<'_>, hint: &HintUse, now: i64) -> StoreResult<()> {
    tx.prepare_cached(
        "UPDATE split_hint_uses SET state='taken_back',decided_at=?3
         WHERE account_id=?1 AND split_id=?2",
    )?
    .execute(params![hint.account, hint.split, now])?;
    Ok(())
}
