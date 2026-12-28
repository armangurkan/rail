//! What Rail found out about the hint of a split: the result of its test, and the comparison with
//! the plain question while the hint is in use.

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use super::answers::PLAIN_ONE_IN;
use super::evidence::{OWN, stands};
use crate::ops::splits::{HintAnswers, HintLive};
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

/// Up to this number Rail counts the answers of a hint. One look reads no more of them.
const COUNTED: i64 = 1_000;

/// The answers with the hint and without it.
struct Arms {
    hinted: i64,
    plain: i64,
}

impl Arms {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            hinted: row.get(0)?,
            plain: row.get(1)?,
        })
    }
}

/// The answers that the person corrected. The choices lead to them, because a person makes fewer
/// choices than Jev gives answers.
///
/// An answer counts as the one that its question got, also when the habit ended since then: the
/// correction itself can end the habit. The times are not compared. Such an answer is stored only
/// while its question is open, so each standing choice is newer.
pub(super) const CORRECTED: &str =
    "SELECT count(*) FILTER (WHERE h.arm='hint'),count(*) FILTER (WHERE h.arm='plain')
     FROM split_rules r CROSS JOIN split_hint_answers h
       ON h.thread_id=r.thread_id AND h.split_id=r.split_id AND h.account_id=r.account_id
     WHERE r.account_id=?1 AND r.split_id=?2 AND r.scope='conversation'
       AND h.answered_at>=?3 AND h.arm<>'check'
       AND r.decision=CASE
           WHEN (CASE h.arm WHEN 'hint' THEN h.hinted ELSE h.plain END)>?4 THEN 'exclude'
           ELSE 'include' END";

/// The answers to open questions, at most `?4` of them.
pub(super) const ASKED: &str =
    "SELECT count(*) FILTER (WHERE arm='hint'),count(*) FILTER (WHERE arm='plain')
     FROM (SELECT arm FROM split_hint_answers
           WHERE account_id=?1 AND split_id=?2 AND arm<>'check' AND answered_at>=?3 LIMIT ?4)";

fn corrected(conn: &Connection, hint: &HintUse, since: i64) -> StoreResult<Arms> {
    Ok(conn.prepare_cached(CORRECTED)?.query_row(
        params![hint.account, hint.split, since, INCLUDED_ABOVE],
        Arms::read,
    )?)
}

/// How many questions had the hint, and how many had none. After many answers Rail counts no
/// further: their exact number would cost a longer read with each new answer.
fn counted(conn: &Connection, hint: &HintUse, since: i64) -> StoreResult<Option<Arms>> {
    let counted = conn.prepare_cached(ASKED)?.query_row(
        params![hint.account, hint.split, since, COUNTED],
        Arms::read,
    )?;
    Ok((counted.hinted + counted.plain < COUNTED).then_some(counted))
}

/// Their numbers, or after many answers the share that Rail chose. The share among some of them
/// goes up and down by chance: Rail would take back a good hint for that.
fn asked(conn: &Connection, hint: &HintUse, since: i64) -> StoreResult<Arms> {
    let plain = COUNTED / i64::from(PLAIN_ONE_IN);
    Ok(counted(conn, hint, since)?.unwrap_or(Arms {
        hinted: COUNTED - plain,
        plain,
    }))
}

/// What became of new mail since the hint of this split came into use.
pub(super) fn live(
    conn: &Connection,
    account: i64,
    split: &str,
    since: i64,
) -> StoreResult<HintLive> {
    let split = split.to_owned();
    let hint = HintUse { account, split };
    let told = |count| u32::try_from(count).unwrap_or(u32::MAX);
    let corrected = corrected(conn, &hint, since)?;
    Ok(HintLive {
        with_corrected: told(corrected.hinted),
        without_corrected: told(corrected.plain),
        answers: counted(conn, &hint, since)?.map(|all| HintAnswers {
            with: told(all.hinted),
            without: told(all.plain),
        }),
    })
}

/// Whether the person corrected a larger part of the answers with the hint than of the plain ones
/// since the hint is in use, and there are enough of both to say so. Rail asks the plain question
/// so rarely that chance alone often corrects some answers of a good hint before the first plain
/// one. So the hint must also be worse with one more corrected plain answer.
fn is_worse(conn: &Connection, hint: &HintUse, since: i64) -> StoreResult<bool> {
    let corrected = corrected(conn, hint, since)?;
    if corrected.hinted < MIN_CORRECTED {
        return Ok(false);
    }
    let asked = asked(conn, hint, since)?;
    Ok(asked.plain >= i64::from(MIN_PAIRS)
        && corrected.hinted * asked.plain > (corrected.plain + 1) * asked.hinted)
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
        if is_worse(conn, &hint, row.get(2)?)? {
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
