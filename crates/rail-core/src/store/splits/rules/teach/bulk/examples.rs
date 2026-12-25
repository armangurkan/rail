use std::collections::BTreeMap;

use super::*;
use crate::store::splits::thread_ref;

#[derive(Serialize, Deserialize)]
struct Prior {
    thread: i64,
    account: i64,
    split: SplitId,
    identity: ConfigRevision,
    ordinal: i64,
    decision: i64,
    shown: Option<i64>,
    fact: Option<String>,
    used: bool,
    fingerprint: ConfigRevision,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Delta {
    removed: Vec<Prior>,
    inserted: Vec<(i64, i64)>,
}

impl Delta {
    /// Deletes a lesson. The image keeps only a saved example.
    fn remove(&mut self, tx: &Transaction<'_>, ordinal: i64) -> StoreResult<personal::Gone> {
        let mut statement = tx.prepare_cached(
            "SELECT thread_id,account_id,split_id,decision,shown,fact,used,features
             FROM split_personal_examples WHERE ordinal=?1",
        )?;
        let (thread, account, split, label, shown, fact, used, bytes) =
            statement.query_row([ordinal], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get::<_, String>(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get(6)?,
                    row.get::<_, Vec<u8>>(7)?,
                ))
            })?;
        if fact.as_deref() != Some(personal::FROM_CHOICE) {
            let identity = thread_ref(tx, thread)?.ok_or(SplitStoreError::Conflict)?;
            let split = split.parse().map_err(|_| SplitStoreError::InvalidInput)?;
            self.removed.push(Prior {
                thread,
                account,
                split,
                identity: digest(&identity)?,
                ordinal,
                decision: label,
                shown,
                fact,
                used,
                fingerprint: ConfigRevision::from_bytes(&bytes),
            });
        }
        personal::withdraw(tx, ordinal)?.ok_or(SplitStoreError::Conflict)
    }

    pub(super) fn reconstruct(&self, conn: &Connection) -> StoreResult<Vec<Restored>> {
        if self.inserted.len() > MAX_TEACH_BULK_THREADS
            || self.removed.len() > MAX_TEACH_BULK_THREADS
        {
            return Err(SplitStoreError::UndoConflict);
        }
        self.removed
            .iter()
            .map(|prior| {
                let thread = prior.thread(conn)?;
                let input =
                    personal::bounded_input(conn, &thread)?.ok_or(SplitStoreError::UndoConflict)?;
                let features = match &prior.fact {
                    None => personalization::extract(&input.canonical),
                    Some(fact) => MailEvidence::ALL
                        .into_iter()
                        .find(|f| f.key() == fact)
                        .and_then(|fact| {
                            personalization::extract_with_evidence(&input.canonical, fact)
                        }),
                }
                .ok_or(SplitStoreError::UndoConflict)?
                .encode();
                if ConfigRevision::from_bytes(&features) != prior.fingerprint {
                    return Err(SplitStoreError::UndoConflict);
                }
                let text = input.canonical.hash;
                let mail = reviewed_mail(conn, thread.thread_id, Some(&text))?
                    .ok_or(SplitStoreError::UndoConflict)?;
                Ok(Restored {
                    features,
                    text,
                    mail,
                })
            })
            .collect()
    }

    pub(super) fn restore(
        &self,
        tx: &Transaction<'_>,
        split: SplitId,
        restored: &[Restored],
    ) -> StoreResult<()> {
        if restored.len() != self.removed.len() {
            return Err(SplitStoreError::UndoConflict);
        }
        for (prior, prepared) in self.removed.iter().zip(restored) {
            prior.thread(tx)?;
            let mail = reviewed_mail(tx, prior.thread, Some(&prepared.text))?;
            if mail.as_ref() != Some(&prepared.mail) {
                return Err(SplitStoreError::UndoConflict);
            }
        }
        let key = split.to_string();
        let mut gone = Vec::with_capacity(self.inserted.len());
        for (thread, ordinal) in &self.inserted {
            let lesson = personal::withdraw(tx, *ordinal)?
                .filter(|lesson| lesson.thread == *thread && lesson.split == key)
                .ok_or(SplitStoreError::UndoConflict)?;
            gone.push(lesson);
        }
        let mut insert = tx.prepare_cached(
            "INSERT INTO split_personal_examples
                (thread_id,account_id,split_id,ordinal,decision,shown,fact,used,features)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        )?;
        for (prior, restored) in self.removed.iter().zip(restored) {
            let split = prior.split.to_string();
            gone.extend(personal::withdraw_from_choice(tx, prior.thread, &split)?);
            insert.execute(params![
                prior.thread,
                prior.account,
                split,
                prior.ordinal,
                prior.decision,
                prior.shown,
                prior.fact,
                prior.used,
                restored.features,
            ])?;
        }
        gone.iter()
            .try_for_each(|lesson| personal::hand_over(tx, lesson))
    }
}

impl Prior {
    fn thread(&self, conn: &Connection) -> StoreResult<ThreadRef> {
        let thread = thread_ref(conn, self.thread)?.ok_or(SplitStoreError::UndoConflict)?;
        if self.account != thread.account_id
            || digest(&thread)? != self.identity
            || !crate::store::splits::common::consented(conn, self.account)?
            || !lifecycle::current_rule_target(conn, self.account, self.split)?
        {
            return Err(SplitStoreError::UndoConflict);
        }
        Ok(thread)
    }
}

#[derive(Clone)]
pub(super) struct Restored {
    features: Vec<u8>,
    text: InputHash,
    mail: ReviewedMail,
}

struct Capacity {
    total: i64,
    // Counts for this selection's accounts, across the account and inside the chosen split.
    accounts: BTreeMap<i64, (i64, i64)>,
}

impl Capacity {
    fn read(conn: &Connection, key: &str, items: &[SplitTeachBulkItem]) -> StoreResult<Self> {
        let accounts: BTreeSet<_> = items.iter().map(|i| i.thread.account_id).collect();
        let mut stmt = conn.prepare_cached(
            "SELECT account_id,count(*),sum(split_id=?2) FROM split_personal_examples
            WHERE account_id IN (SELECT value FROM json_each(?1)) GROUP BY account_id",
        )?;
        let accounts = stmt
            .query_map(params![serde_json::to_string(&accounts)?, key], |r| {
                Ok((r.get(0)?, (r.get(1)?, r.get(2)?)))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let total = conn
            .prepare_cached("SELECT count(*) FROM split_personal_examples")?
            .query_row([], |r| r.get(0))?;
        Ok(Self { total, accounts })
    }

    /// Makes room for one more lesson. Returns the lesson that had to leave.
    fn evict(
        &mut self,
        tx: &Transaction<'_>,
        account: i64,
        key: &str,
        delta: &mut Delta,
    ) -> StoreResult<Option<personal::Gone>> {
        let (in_account, in_scope) = self.accounts.get(&account).copied().unwrap_or_default();
        let first = personal::FIRST_TO_LEAVE;
        let victim: Option<i64> = if in_scope >= 128 {
            tx.prepare_cached(&format!("{first} WHERE account_id=?1 AND split_id=?2"))?
                .query_row(params![account, key], |r| r.get(0))?
        } else if in_account >= 512 {
            tx.prepare_cached(&format!("{first} WHERE account_id=?1"))?
                .query_row([account], |r| r.get(0))?
        } else if self.total >= 2048 {
            tx.prepare_cached(first)?.query_row([], |r| r.get(0))?
        } else {
            None
        };
        let gone = victim
            .map(|ordinal| delta.remove(tx, ordinal))
            .transpose()?;
        if let Some(lesson) = &gone {
            if let Some((all, scope)) = self.accounts.get_mut(&lesson.account) {
                *all -= 1;
                *scope -= i64::from(lesson.split == key);
            }
            self.total -= 1;
        }
        self.total += 1;
        let (all, scope) = self.accounts.entry(account).or_default();
        *all += 1;
        *scope += 1;
        Ok(gone)
    }
}

pub(super) fn apply(
    tx: &Transaction<'_>,
    split: SplitId,
    decision: RuleDecision,
    items: &[SplitTeachBulkItem],
    points: &[PointAdmission],
) -> StoreResult<Delta> {
    let mut delta = Delta::default();
    let key = split.to_string();
    let capturing: Vec<_> = items
        .iter()
        .zip(points)
        .filter_map(|(item, point)| point.lesson.as_ref().map(|lesson| (&item.thread, lesson)))
        .collect();
    if capturing.is_empty() {
        return Ok(delta);
    }
    let mut gone = remove_replaced(tx, &key, &capturing, &mut delta)?;
    let mut capacity = Capacity::read(tx, &key, items)?;
    let mut insert = tx.prepare_cached(
        "INSERT INTO split_personal_examples
            (thread_id,account_id,split_id,decision,features,ordinal,shown,fact)
         SELECT ?1,?2,?3,?4,?5,revision+1,?6,?7 FROM split_personal_clock WHERE id=1
         RETURNING ordinal",
    )?;
    for (thread, lesson) in capturing {
        gone.extend(capacity.evict(tx, thread.account_id, &key, &mut delta)?);
        let ordinal = insert.query_row(
            params![
                thread.thread_id,
                thread.account_id,
                key,
                personal::sign(decision),
                lesson.bytes,
                lesson.shown.map(personal::sign),
                lesson.fact.map(|fact| fact.key()),
            ],
            |row| row.get(0),
        )?;
        delta.inserted.push((thread.thread_id, ordinal));
    }
    gone.iter()
        .try_for_each(|lesson| personal::hand_over(tx, lesson))?;
    Ok(delta)
}

fn remove_replaced(
    tx: &Transaction<'_>,
    key: &str,
    capturing: &[(&ThreadRef, &Lesson)],
    delta: &mut Delta,
) -> StoreResult<Vec<personal::Gone>> {
    let mut gone = Vec::new();
    // Free all replacements before selecting capacity victims. This also keeps
    // the maximum number of digest-only before-images equal to the group limit.
    for (t, _) in capturing {
        if let Some(ordinal) = tx
            .prepare_cached(
                "SELECT ordinal FROM split_personal_examples WHERE thread_id=?1 AND split_id=?2",
            )?
            .query_row(params![t.thread_id, key], |r| r.get(0))
            .optional()?
        {
            gone.push(delta.remove(tx, ordinal)?);
        }
    }
    Ok(gone)
}
