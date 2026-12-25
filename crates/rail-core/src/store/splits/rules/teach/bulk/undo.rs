use std::collections::{BTreeMap, BTreeSet};

use super::*;

/// The actor schedules a single wake for the current group and rechecks at startup.
pub(crate) fn bulk_undo_deadline(conn: &Connection) -> StoreResult<Option<i64>> {
    Ok(conn
        .prepare_cached("SELECT expires_at FROM split_bulk_teach_undo WHERE id=1")?
        .query_row([], |r| r.get(0))
        .optional()?)
}

pub(crate) fn expire_bulk_undo(tx: &Transaction<'_>, now: i64) -> StoreResult<bool> {
    Ok(tx
        .prepare_cached("DELETE FROM split_bulk_teach_undo WHERE id=1 AND expires_at<=?1")?
        .execute([now])?
        != 0)
}

/// What stood before the group action, for each conversation. See `BeforeImage`.
#[derive(Serialize, Deserialize)]
struct Image {
    selection: ConfigRevision,
    revision: ConfigRevision,
    epoch: SplitTeachEpoch,
    after: i64,
    decision: RuleDecision,
    previous: BTreeMap<i64, Option<RuleDecision>>,
    #[serde(default)]
    times: BTreeMap<i64, i64>,
    #[serde(default)]
    forgotten: BTreeSet<i64>,
    examples: examples::Delta,
}

pub(super) fn save(
    tx: &Transaction<'_>,
    scope: &Scope,
    decision: RuleDecision,
    after: i64,
    before: &[BeforeImage],
    examples: examples::Delta,
    now: i64,
) -> StoreResult<UndoToken> {
    let expires = now.checked_add(600).ok_or(SplitStoreError::InvalidInput)?;
    let image = Image {
        selection: scope.members.clone(),
        revision: scope.runtime.revision.clone(),
        epoch: scope.epoch,
        after,
        decision,
        previous: before
            .iter()
            .filter_map(|image| Some((image.change.thread_id?, image.previous)))
            .collect(),
        times: before
            .iter()
            .filter_map(|image| Some((image.change.thread_id?, image.previous_at?)))
            .collect(),
        forgotten: before
            .iter()
            .filter(|image| image.previous_forgotten)
            .filter_map(|image| image.change.thread_id)
            .collect(),
        examples,
    };
    let token = UndoToken::new();
    tx.prepare_cached(
        "INSERT INTO split_bulk_teach_undo(id,token,expires_at,split_id,before_json)
        VALUES(1,?1,?2,?3,?4) ON CONFLICT(id) DO UPDATE SET token=excluded.token,
        expires_at=excluded.expires_at,split_id=excluded.split_id,before_json=excluded.before_json",
    )?
    .execute(params![
        token.to_string(),
        expires,
        scope.split.to_string(),
        serde_json::to_string(&image)?
    ])?;
    Ok(token)
}

#[derive(Clone)]
pub struct BulkUndoAdmission {
    request: ConfigRevision,
    fingerprint: ConfigRevision,
    restored: Vec<examples::Restored>,
}

fn load(
    conn: &Connection,
    request: &SplitTeachBulkUndoRequest,
) -> StoreResult<(Scope, Vec<u8>, i64)> {
    let members = selection(request.threads.iter())?;
    let scope = Scope::load(conn, request.split_id, &request.expected_revision, members)?;
    scope.check(request.expected_epoch, request.expected_rules_revision)?;
    let (image, expires) = conn
        .prepare_cached(
            "SELECT CAST(before_json AS BLOB),expires_at FROM split_bulk_teach_undo
        WHERE id=1 AND token=?1 AND split_id=?2",
        )?
        .query_row(
            params![request.undo_token.to_string(), scope.split.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or(SplitStoreError::UndoExpired)?;
    Ok((scope, image, expires))
}

fn image(bytes: &[u8], scope: &Scope) -> StoreResult<Image> {
    let image: Image = serde_json::from_slice(bytes)?;
    if image.selection != scope.members
        || image.revision != scope.runtime.revision
        || image.epoch != scope.epoch
        || image.after != scope.runtime.rules_revision.0
        || image.previous.len() > MAX_TEACH_BULK_THREADS
    {
        return Err(SplitStoreError::UndoConflict);
    }
    Ok(image)
}

pub(crate) fn prepare_bulk_undo(
    conn: &Connection,
    request: &SplitTeachBulkUndoRequest,
) -> StoreResult<BulkUndoAdmission> {
    snapshot_read(conn, |conn| {
        let (scope, bytes, _) = load(conn, request)?;
        let image = image(&bytes, &scope)?;
        for thread in &request.threads {
            scope.selected(conn, thread)?;
        }
        let restored = image.examples.reconstruct(conn)?;
        Ok(BulkUndoAdmission {
            request: digest(request)?,
            fingerprint: ConfigRevision::from_bytes(&bytes),
            restored,
        })
    })
}

pub(in crate::store::splits) fn teach_bulk_undo(
    tx: &Transaction<'_>,
    request: &SplitTeachBulkUndoRequest,
    proof: &BulkUndoAdmission,
    now: i64,
) -> StoreResult<SplitUndoResponse> {
    if proof.request != digest(request)? {
        return Err(SplitStoreError::UndoConflict);
    }
    atomic(tx, || {
        let (scope, bytes, expires) = load(tx, request)?;
        if now >= expires {
            return Err(SplitStoreError::UndoExpired);
        }
        if ConfigRevision::from_bytes(&bytes) != proof.fingerprint {
            return Err(SplitStoreError::UndoConflict);
        }
        let image = image(&bytes, &scope)?;
        let mut targets = Vec::with_capacity(request.threads.len());
        for thread in &request.threads {
            let selected = scope.selected(tx, thread)?;
            let mut change = choice(thread, scope.split, image.decision);
            if selected_rule(tx, &change)? != Some((Some(image.decision), image.after)) {
                return Err(SplitStoreError::UndoConflict);
            }
            change.decision = *image
                .previous
                .get(&thread.thread_id)
                .ok_or(SplitStoreError::UndoConflict)?;
            targets.push(Target { selected, change });
        }
        image.examples.restore(tx, scope.split, &proof.restored)?;
        // This increment consumes the singleton Undo through its supersession trigger.
        let revision = next_rule_revision(tx)?;
        for (thread, target) in request.threads.iter().zip(&targets) {
            let at = image.times.get(&thread.thread_id).copied();
            write_rule_at(tx, &target.change, at.unwrap_or(now), revision)?;
            if image.forgotten.contains(&thread.thread_id) {
                personal::mark_forgotten(tx, thread.thread_id, &scope.split.to_string())?;
            }
        }
        project(tx, &targets)?;
        let state = runtime(tx)?;
        Ok(SplitUndoResponse {
            view_revision: state.view_revision,
            rules_revision: state.rules_revision,
        })
    })
}
