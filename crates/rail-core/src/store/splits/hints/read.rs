//! What the windows tell a person about the hints: what the choices of an account taught, and what
//! a hint did for one conversation.

use std::collections::BTreeMap;

use rusqlite::{Connection, Row, params};

use super::doubts::UNANSWERED;
use super::uses::{live, own_choices};
use super::{HintForm, StoreResult, installed};
use crate::ops::splits::{
    HintSeen, HintTest, JevSays, SplitHintState, SplitLearningAccount, SplitLearningRow,
};
use crate::splits::hosted_consent::HINT_CONSENT_VERSION;
use crate::splits::{HintArm, ResolutionKind, SplitId, kind_of_answer};
use crate::store::splits::consent::current_sql;
use crate::store::splits::reward::last_training;
use crate::store::splits::types::SplitStoreError;

/// What the choices taught in each account with hosted sorting, in the order of the addresses.
pub(crate) fn learning(conn: &Connection) -> StoreResult<Vec<SplitLearningAccount>> {
    let mut told = Vec::new();
    if !installed(conn)? {
        return Ok(told);
    }
    for account in accounts(conn)? {
        told.push(SplitLearningAccount {
            splits: rows(conn, &account)?,
            hints_allowed: account.allowed,
            account: account.address,
        });
    }
    Ok(told)
}

/// An account with hosted sorting.
struct Account {
    id: i64,
    address: String,
    /// The person agreed to hints, with the words of today.
    allowed: bool,
    /// Choices teach now, so they can also give a hint.
    teaches: bool,
}

fn accounts(conn: &Connection) -> StoreResult<Vec<Account>> {
    let current = current_sql("a");
    let sql = format!(
        "SELECT a.account_id,o.address,h.account_id IS NOT NULL,coalesce(h.enabled,0)
         FROM split_accounts a JOIN accounts o ON o.id=a.account_id
         LEFT JOIN split_hint_accounts h
           ON h.account_id=a.account_id AND h.consent_version=?1
         WHERE {current} ORDER BY o.address"
    );
    let mut statement = conn.prepare_cached(&sql)?;
    let accounts = statement.query_map([HINT_CONSENT_VERSION], |row| {
        Ok(Account {
            id: row.get(0)?,
            address: row.get(1)?,
            allowed: row.get(2)?,
            teaches: row.get(3)?,
        })
    })?;
    Ok(accounts.collect::<rusqlite::Result<_>>()?)
}

/// What Rail knows about the hint of a split with its question of today.
struct Known {
    state: String,
    form: Option<HintForm>,
    since: i64,
    test: HintTest,
}

/// The enabled splits with a question.
fn rows(conn: &Connection, account: &Account) -> StoreResult<Vec<SplitLearningRow>> {
    let mut statement = conn.prepare_cached(
        "SELECT d.id,(SELECT count(*) FROM split_personal_examples e
                      WHERE e.account_id=?1 AND e.split_id=d.id),
             u.state,u.form,u.decided_at,u.pairs,u.wrong_plain,u.wrong_soft,u.wrong_firm
         FROM split_definitions d LEFT JOIN split_hint_uses u
           ON u.account_id=?1 AND u.split_id=d.id AND u.question_hash=d.question_hash
         WHERE d.enabled=1 AND d.question_hash<>'' ORDER BY d.position",
    )?;
    let mut found = statement.query([account.id])?;
    let mut told = Vec::new();
    while let Some(row) = found.next()? {
        let split: String = row.get(0)?;
        let choices = own_choices(conn, account.id, &split)?;
        told.push(SplitLearningRow {
            split_id: split.parse().map_err(|_| SplitStoreError::InvalidInput)?,
            choices: u32::try_from(choices).unwrap_or(u32::MAX),
            examples: row.get(1)?,
            training: last_training(conn, account.id, &split)?,
            hint: hint(conn, account, &split, known(row)?)?,
        });
    }
    Ok(told)
}

fn known(row: &Row<'_>) -> StoreResult<Option<Known>> {
    let Some(state) = row.get(2)? else {
        return Ok(None);
    };
    let form = row.get::<_, Option<i64>>(3)?;
    let form = form.and_then(HintForm::from_number);
    let (soft, firm): (u32, u32) = (row.get(7)?, row.get(8)?);
    let test = HintTest {
        pairs: row.get(5)?,
        wrong_with: match form {
            Some(HintForm::Soft) => soft,
            Some(HintForm::Firm) => firm,
            None => soft.min(firm),
        },
        wrong_without: row.get(6)?,
    };
    Ok(Some(Known {
        state,
        form,
        since: row.get(4)?,
        test,
    }))
}

/// Without a result about the question of today the next look at the choices plans a test.
fn hint(
    conn: &Connection,
    account: &Account,
    split: &str,
    known: Option<Known>,
) -> StoreResult<SplitHintState> {
    if !account.allowed {
        return Ok(SplitHintState::Off);
    }
    if !account.teaches {
        return Ok(SplitHintState::Paused);
    }
    let Some(Known {
        state,
        form,
        since,
        test,
    }) = known
    else {
        return Ok(SplitHintState::Planned);
    };
    Ok(match (state.as_str(), form) {
        ("few", _) => SplitHintState::Few,
        ("testing", _) => testing(conn, account.id, split)?,
        ("in_use", Some(form)) => SplitHintState::InUse {
            form,
            since,
            test,
            live: live(conn, account.id, split, since)?,
        },
        ("not_better", _) => SplitHintState::NotBetter { test },
        ("taken_back", _) => SplitHintState::TakenBack { since, test },
        ("model_changed", _) => SplitHintState::ModelChanged { test },
        // A later Rail wrote a state or a form that this one does not know.
        _ => SplitHintState::Planned,
    })
}

/// How many conversations of a running test have their answers.
fn testing(conn: &Connection, account: i64, split: &str) -> StoreResult<SplitHintState> {
    let mut statement = conn.prepare_cached(
        "SELECT count(*) FILTER (WHERE state='answered'),count(*) FROM split_hint_tests
         WHERE account_id=?1 AND split_id=?2 AND state<>'failed'",
    )?;
    Ok(statement.query_row(params![account, split], |row| {
        Ok(SplitHintState::Testing {
            answered: row.get(0)?,
            of: row.get(1)?,
        })
    })?)
}

/// What a hint did for this conversation, in each split whose question had one. An answer about an
/// older text, or to another question, says nothing about the mail on the screen. A check that Rail
/// gave up has no answer at all.
pub(crate) fn seen(conn: &Connection, thread_id: i64) -> StoreResult<BTreeMap<SplitId, HintSeen>> {
    let mut told = BTreeMap::new();
    if !installed(conn)? {
        return Ok(told);
    }
    let mut statement = conn.prepare_cached(&format!(
        "SELECT h.split_id,h.form,h.arm,h.direction>0,h.hinted,h.plain,h.in_use,
             CASE WHEN h.doubted IS NOT NULL AND h.in_use=1 AND {UNANSWERED} THEN h.doubted>0 END
         FROM split_hint_answers h
         JOIN split_thread_state s ON s.thread_id=h.thread_id AND s.input_hash=h.input_hash
         JOIN split_definitions d
           ON d.id=h.split_id AND d.question_hash=h.question_hash AND d.enabled=1
         LEFT JOIN split_memberships m ON m.thread_id=h.thread_id AND m.split_id=h.split_id
         WHERE h.thread_id=?1 AND h.plain IS NOT NULL"
    ))?;
    let mut rows = statement.query([thread_id])?;
    while let Some(row) = rows.next()? {
        let split: String = row.get(0)?;
        // A later Rail can have forms and reasons that this one has no words for.
        let form = HintForm::from_number(row.get(1)?);
        let (Some(form), Some(arm)) = (form, arm(&row.get::<_, String>(2)?)) else {
            continue;
        };
        let seen = HintSeen {
            included: row.get(3)?,
            form,
            arm,
            with: row.get::<_, Option<f64>>(4)?.map(says),
            without: says(row.get(5)?),
            in_use: row.get(6)?,
            doubts_lesson: row.get(7)?,
        };
        let split = split.parse().map_err(|_| SplitStoreError::InvalidInput)?;
        told.insert(split, seen);
    }
    Ok(told)
}

fn arm(word: &str) -> Option<HintArm> {
    match word {
        "hint" => Some(HintArm::Hint),
        "plain" => Some(HintArm::Plain),
        "check" => Some(HintArm::Check),
        _ => None,
    }
}

fn says(answer: f64) -> JevSays {
    match kind_of_answer(answer) {
        ResolutionKind::Included => JevSays::In,
        ResolutionKind::Excluded => JevSays::Out,
        _ => JevSays::Unsure,
    }
}
