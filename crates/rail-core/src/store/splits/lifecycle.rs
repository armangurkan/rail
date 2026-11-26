//! Restartable reconciliation; each command uses the existing caller-owned writer transaction.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};
use uuid::Uuid;

use super::common::{atomic, bump_view, runtime};
use super::schema::{ensure_state, refresh_job_with_eligibility};
use super::types::StoreResult;
use super::{
    ReconcilePhase, ReconcileProgress, ReconcileToken, RuntimeState, SplitStoreError, view,
};
use crate::config::splits::UNLIMITED_DAILY_REQUESTS;
use crate::splits::{ConfigRevision, DefinitionHash, RuntimeGeneration, SplitId, SplitSnapshot};

struct Rebuild {
    token: ReconcileToken,
    snapshot_hash: String,
    phase: ReconcilePhase,
    cursor: Option<i64>,
    active: String,
    definitions: String,
    retired_accounts: String,
    retired_definitions: String,
    target_ready: bool,
    published: bool,
    preserve_cooldown: bool,
    limit_raised: bool,
}

struct DispatchChange {
    fingerprint: String,
    generation: i64,
    preserve_cooldown: bool,
    limit_raised: bool,
}

struct Identities {
    active: BTreeSet<i64>,
    definitions: BTreeSet<SplitId>,
    retired_accounts: BTreeSet<i64>,
    retired_definitions: BTreeSet<SplitId>,
}

impl ReconcilePhase {
    fn word(self) -> &'static str {
        match self {
            Self::Rules => "rules",
            Self::Predictions => "predictions",
            Self::Memberships => "memberships",
            Self::Jobs => "jobs",
            Self::Threads => "threads",
            Self::Definitions => "definitions",
            Self::Scan => "scan",
            Self::Dirty => "dirty",
            Self::Complete => "complete",
        }
    }

    fn parse(value: &str) -> StoreResult<Self> {
        match value {
            "rules" => Ok(Self::Rules),
            "predictions" => Ok(Self::Predictions),
            "memberships" => Ok(Self::Memberships),
            "jobs" => Ok(Self::Jobs),
            "threads" => Ok(Self::Threads),
            "definitions" => Ok(Self::Definitions),
            "scan" => Ok(Self::Scan),
            "dirty" => Ok(Self::Dirty),
            "complete" => Ok(Self::Complete),
            _ => Err(SplitStoreError::InvalidInput),
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Rules => Self::Predictions,
            Self::Predictions => Self::Memberships,
            Self::Memberships => Self::Jobs,
            Self::Jobs => Self::Threads,
            Self::Threads => Self::Definitions,
            Self::Definitions => Self::Scan,
            Self::Scan => Self::Dirty,
            Self::Dirty | Self::Complete => Self::Complete,
        }
    }
}

fn rebuild(conn: &Connection) -> StoreResult<Option<Rebuild>> {
    let row = conn.query_row(
        "SELECT rebuild_id,config_revision,generation,snapshot_hash,phase,cursor,
        active_accounts_json,definition_ids_json,retired_accounts_json,retired_definitions_json,
        target_ready,published,preserve_cooldown,limit_raised FROM split_reconcile_state WHERE singleton=1",
        [], |row| Ok((row.get::<_, String>(0)?,row.get::<_, String>(1)?,row.get::<_, i64>(2)?,
            row.get::<_, String>(3)?,row.get::<_, String>(4)?,row.get::<_, Option<i64>>(5)?,
            row.get::<_, String>(6)?,row.get::<_, String>(7)?,row.get::<_, String>(8)?,row.get::<_, String>(9)?,
            row.get::<_, bool>(10)?,row.get::<_, bool>(11)?,row.get::<_, bool>(12)?,row.get::<_, bool>(13)?))
    ).optional()?;
    row.map(|row| {
        Ok(Rebuild {
            token: ReconcileToken {
                rebuild_id: Uuid::parse_str(&row.0).map_err(|_| SplitStoreError::InvalidInput)?,
                revision: row
                    .1
                    .parse::<ConfigRevision>()
                    .map_err(|_| SplitStoreError::InvalidInput)?,
                generation: RuntimeGeneration(row.2),
            },
            snapshot_hash: row.3,
            phase: ReconcilePhase::parse(&row.4)?,
            cursor: row.5,
            active: row.6,
            definitions: row.7,
            retired_accounts: row.8,
            retired_definitions: row.9,
            target_ready: row.10,
            published: row.11,
            preserve_cooldown: row.12,
            limit_raised: row.13,
        })
    })
    .transpose()
}

fn dirty_exists(conn: &Connection) -> StoreResult<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM split_reconcile_dirty)",
        [],
        |row| row.get(0),
    )?)
}

fn progress(
    conn: &Connection,
    state: &Rebuild,
    processed: usize,
) -> StoreResult<ReconcileProgress> {
    Ok(ReconcileProgress {
        token: state.token.clone(),
        phase: state.phase,
        processed,
        ready_to_finish: state.phase == ReconcilePhase::Complete && !dirty_exists(conn)?,
    })
}

pub(super) fn suspend_projection(tx: &Transaction<'_>) -> StoreResult<bool> {
    atomic(tx, || {
        let current = match runtime(tx) {
            Ok(current) => current,
            Err(SplitStoreError::NotReady) => return Ok(false),
            Err(error) => return Err(error),
        };
        let current_build = rebuild(tx)?.is_some_and(|prior| {
            prior.token.generation == current.generation && prior.token.revision == current.revision
        });
        if !current.ready && !current_build {
            return Ok(false);
        }
        let generation = current
            .generation
            .0
            .checked_add(1)
            .ok_or(SplitStoreError::InvalidInput)?;
        // Keep retirement history and every durable job/rule/pause/budget row. Advancing the
        // runtime generation fences even unfinished tokens that could otherwise publish ready.
        tx.execute(
            "UPDATE split_runtime SET ready=0,generation=?1 WHERE singleton=1",
            [generation],
        )?;
        if current.ready {
            bump_view(tx)?;
        }
        Ok(true)
    })
}

pub fn begin_reconcile(
    tx: &Transaction<'_>,
    snapshot: &SplitSnapshot,
) -> StoreResult<ReconcileProgress> {
    begin(tx, snapshot, false)
}

pub(super) fn begin(
    tx: &Transaction<'_>,
    snapshot: &SplitSnapshot,
    cold_start: bool,
) -> StoreResult<ReconcileProgress> {
    atomic(tx, || {
        super::schema::validate_snapshot(tx, snapshot)?;
        let hash = DefinitionHash::from_bytes(&serde_json::to_vec(snapshot)?).to_string();
        let mut prior = rebuild(tx)?;
        if let Some(prior) = prior.as_ref().filter(|prior| prior.snapshot_hash == hash)
            && prior.token.revision == snapshot.revision
        {
            let ready = tx.query_row(
                "SELECT ready FROM split_runtime WHERE singleton=1 AND config_revision=?1 AND generation=?2",
                params![prior.token.revision.as_str(), prior.token.generation.0],
                |row| row.get::<_, i64>(0),
            ).optional()?;
            if (!prior.published && ready == Some(0))
                || (cold_start
                    && ready == Some(1)
                    && reusable_publication(tx, prior, snapshot)?
                    && recover_leases(tx)?)
            {
                return progress(tx, prior, 0);
            }
        }
        if let Some(prior) = prior.as_mut()
            && ((cold_start && apply_revision_only(tx, prior, snapshot, &hash)?)
                || apply_limit_only(tx, prior, snapshot, &hash)?)
        {
            return progress(tx, prior, 0);
        }
        let change = dispatch_change(tx, snapshot)?;
        let state = next_rebuild(tx, snapshot, prior.as_ref(), hash, &change)?;
        mirror_snapshot(tx, snapshot, &state, &change)?;
        store_rebuild(tx, &state)?;
        bump_view(tx)?;
        progress(tx, &state, 0)
    })
}

// General preferences change the optimistic file revision, but no input to the split index.
// Keep both a finished projection and an unfinished scan's cursor. Rotate the token so an
// older command cannot publish after the change.
fn apply_revision_only(
    tx: &Transaction<'_>,
    prior: &mut Rebuild,
    snapshot: &SplitSnapshot,
    hash: &str,
) -> StoreResult<bool> {
    if prior.token.revision == snapshot.revision {
        return Ok(false);
    }
    let previous = SplitSnapshot {
        revision: prior.token.revision.clone(),
        ..snapshot.clone()
    };
    if DefinitionHash::from_bytes(&serde_json::to_vec(&previous)?).as_str() != prior.snapshot_hash {
        return Ok(false);
    }
    let current = runtime(tx)?;
    if current.revision != prior.token.revision
        || current.generation != prior.token.generation
        || current.ready != (prior.published && prior.target_ready)
        || (prior.published && prior.phase != ReconcilePhase::Complete)
    {
        return Ok(false);
    }
    if (prior.published && !reusable_publication(tx, prior, &previous)?) || !recover_leases(tx)? {
        return Ok(false);
    }
    view::count_projection::budget_only_update(tx, || {
        tx.execute(
            "UPDATE split_runtime SET config_revision=?1 WHERE singleton=1",
            [snapshot.revision.as_str()],
        )
    })?;
    update_rebuild_revision(tx, prior, snapshot, hash)?;
    Ok(true)
}

// A budget edit changes admission, but none of the inputs to membership. Compare
// the entire previous snapshot before reusing its published projection.
fn apply_limit_only(
    tx: &Transaction<'_>,
    prior: &mut Rebuild,
    snapshot: &SplitSnapshot,
    hash: &str,
) -> StoreResult<bool> {
    if !prior.published || prior.phase != ReconcilePhase::Complete {
        return Ok(false);
    }
    let current = runtime(tx)?;
    if !current.ready
        || current.revision != prior.token.revision
        || current.generation != prior.token.generation
        || current.daily_request_limit == snapshot.daily_request_limit
    {
        return Ok(false);
    }
    let previous = SplitSnapshot {
        revision: current.revision,
        daily_request_limit: current.daily_request_limit,
        ..snapshot.clone()
    };
    if DefinitionHash::from_bytes(&serde_json::to_vec(&previous)?).as_str() != prior.snapshot_hash
        || !reusable_publication(tx, prior, &previous)?
    {
        return Ok(false);
    }
    let release = raises_daily_limit(current.daily_request_limit, snapshot.daily_request_limit);
    if release
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM split_jobs INDEXED BY split_jobs_due
         WHERE state='budget_paused' LIMIT 1 OFFSET 100)",
            [],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Ok(false);
    }
    if !recover_leases(tx)? {
        return Ok(false);
    }
    if release {
        tx.execute(
            "UPDATE split_jobs INDEXED BY split_jobs_due
            SET state='queued',next_attempt_at=0,error_code=NULL WHERE state='budget_paused'",
            [],
        )?;
    }
    let fingerprint = super::schema::dispatch_hash(snapshot)?;
    view::count_projection::budget_only_update(tx, || {
        tx.execute(
            "UPDATE split_runtime SET config_revision=?1,daily_request_limit=?2,dispatch_hash=?3
            WHERE singleton=1",
            params![
                snapshot.revision.as_str(),
                snapshot.daily_request_limit,
                fingerprint
            ],
        )
    })?;
    update_rebuild_revision(tx, prior, snapshot, hash)?;
    Ok(true)
}

fn update_rebuild_revision(
    tx: &Transaction<'_>,
    prior: &mut Rebuild,
    snapshot: &SplitSnapshot,
    hash: &str,
) -> StoreResult<()> {
    prior.token.rebuild_id = Uuid::new_v4();
    prior.token.revision = snapshot.revision.clone();
    tx.execute("UPDATE split_reconcile_state SET rebuild_id=?1,config_revision=?2,snapshot_hash=?3 WHERE singleton=1",
        params![prior.token.rebuild_id.to_string(), prior.token.revision.as_str(), hash])?;
    bump_view(tx)?;
    Ok(())
}

fn raises_daily_limit(old: u32, new: u32) -> bool {
    old != UNLIMITED_DAILY_REQUESTS && (new == UNLIMITED_DAILY_REQUESTS || new > old)
}

fn reusable_publication(
    conn: &Connection,
    prior: &Rebuild,
    snapshot: &SplitSnapshot,
) -> StoreResult<bool> {
    if !prior.published
        || prior.phase != ReconcilePhase::Complete
        || !prior.target_ready
        || !target_ready(snapshot)
        || prior.retired_accounts != "[]"
        || prior.retired_definitions != "[]"
        || dirty_exists(conn)?
    {
        return Ok(false);
    }
    let accounts: BTreeSet<_> = snapshot
        .active_accounts
        .iter()
        .map(|a| a.account_id)
        .collect();
    let definitions: BTreeSet<_> = snapshot.definitions.iter().map(|d| d.id).collect();
    if prior.active != serde_json::to_string(&accounts)?
        || prior.definitions != serde_json::to_string(&definitions)?
    {
        return Ok(false);
    }
    Ok(conn.query_row(
        "SELECT dispatch_hash=?1 AND credential_binding_hash=?2 AND enabled=?3 AND model=?4
            AND daily_request_limit=?5 FROM split_runtime WHERE singleton=1",
        params![
            super::schema::dispatch_hash(snapshot)?,
            credential_binding(snapshot)?.as_str(),
            snapshot.enabled,
            snapshot.model,
            snapshot.daily_request_limit
        ],
        |row| row.get(0),
    )?)
}

// The actor owns at most two attempts. An unexpectedly large lease set takes the
// regular paged rebuild path, which fences admission while recovering all pages.
fn recover_leases(conn: &Connection) -> StoreResult<bool> {
    let overflow: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM split_jobs INDEXED BY split_jobs_due
            WHERE state='leased' LIMIT 1 OFFSET 100)",
        [],
        |row| row.get(0),
    )?;
    if overflow {
        return Ok(false);
    }
    conn.execute(
        "UPDATE split_jobs INDEXED BY split_jobs_due SET state='queued',
            next_attempt_at=max(next_attempt_at,lease_until),lease_id=NULL,lease_until=NULL,request_reserved=0
         WHERE state='leased'",
        [],
    )?;
    Ok(true)
}

fn dispatch_change(conn: &Connection, snapshot: &SplitSnapshot) -> StoreResult<DispatchChange> {
    let fingerprint = super::schema::dispatch_hash(snapshot)?;
    let old: Option<(String,i64,u32)> = conn.query_row(
        "SELECT dispatch_hash,generation,daily_request_limit FROM split_runtime WHERE singleton=1",
        [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))
    ).optional()?;
    let preserve_cooldown = old.as_ref().is_some_and(|old| old.0 == fingerprint);
    let generation = match old.as_ref() {
        Some(old) if preserve_cooldown => old.1,
        Some(old) => old.1.checked_add(1).ok_or(SplitStoreError::InvalidInput)?,
        None => 1,
    };
    Ok(DispatchChange {
        fingerprint,
        generation,
        preserve_cooldown,
        // Every uncapped scan releases old budget pauses, including pages a
        // superseded rebuild had yet to reach.
        limit_raised: snapshot.daily_request_limit == UNLIMITED_DAILY_REQUESTS
            || old.is_some_and(|(_, _, limit)| {
                raises_daily_limit(limit, snapshot.daily_request_limit)
            }),
    })
}

fn previous_identities(conn: &Connection, prior: Option<&Rebuild>) -> StoreResult<Identities> {
    if let Some(prior) = prior {
        return Ok(Identities {
            active: serde_json::from_str(&prior.active)?,
            definitions: serde_json::from_str(&prior.definitions)?,
            retired_accounts: serde_json::from_str(&prior.retired_accounts)?,
            retired_definitions: serde_json::from_str(&prior.retired_definitions)?,
        });
    }
    // Upgrade metadata is bounded by configured accounts/definitions, never mail rows.
    let active = conn
        .prepare("SELECT id FROM accounts")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<BTreeSet<i64>, _>>()?;
    let definitions = conn
        .prepare("SELECT id FROM split_definitions")?
        .query_map([], |row| row.get::<_, String>(0))?
        .map(|row| {
            row?.parse::<SplitId>()
                .map_err(|_| SplitStoreError::InvalidInput)
        })
        .collect::<StoreResult<BTreeSet<_>>>()?;
    Ok(Identities {
        active,
        definitions,
        retired_accounts: BTreeSet::new(),
        retired_definitions: BTreeSet::new(),
    })
}

fn next_rebuild(
    conn: &Connection,
    snapshot: &SplitSnapshot,
    prior: Option<&Rebuild>,
    hash: String,
    change: &DispatchChange,
) -> StoreResult<Rebuild> {
    let mut old = previous_identities(conn, prior)?;
    let active: BTreeSet<_> = snapshot
        .active_accounts
        .iter()
        .map(|account| account.account_id)
        .collect();
    let definitions: BTreeSet<_> = snapshot
        .definitions
        .iter()
        .map(|definition| definition.id)
        .collect();
    old.retired_accounts
        .extend(old.active.difference(&active).copied());
    old.retired_definitions
        .extend(old.definitions.difference(&definitions).copied());
    // An increase in count alone could conceal a simultaneous deletion. The sets above
    // include new retirements and any unfinished retirement from an earlier rebuild.
    let adding_definitions = definitions.len() > old.definitions.len()
        && old.active == active
        && old.retired_accounts.is_empty()
        && old.retired_definitions.is_empty();
    let (phase, cursor) = if let Some(prior) = prior.filter(|_| adding_definitions) {
        addition_checkpoint(conn, prior)?
    } else {
        (ReconcilePhase::Rules, None)
    };
    Ok(Rebuild {
        token: ReconcileToken {
            rebuild_id: Uuid::new_v4(),
            revision: snapshot.revision.clone(),
            generation: RuntimeGeneration(change.generation),
        },
        snapshot_hash: hash,
        phase,
        cursor,
        active: serde_json::to_string(&active)?,
        definitions: serde_json::to_string(&definitions)?,
        retired_accounts: serde_json::to_string(&old.retired_accounts)?,
        retired_definitions: serde_json::to_string(&old.retired_definitions)?,
        target_ready: target_ready(snapshot),
        published: false,
        preserve_cooldown: change.preserve_cooldown,
        limit_raised: change.limit_raised,
    })
}

fn addition_checkpoint(
    conn: &Connection,
    prior: &Rebuild,
) -> StoreResult<(ReconcilePhase, Option<i64>)> {
    let current: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM split_runtime WHERE singleton=1 AND ready=?1
            AND generation=?2 AND config_revision=?3)",
        params![
            prior.published,
            prior.token.generation.0,
            prior.token.revision.as_str()
        ],
        |row| row.get(0),
    )?;
    if !current || (prior.published && prior.phase != ReconcilePhase::Complete) {
        return Ok((ReconcilePhase::Rules, None));
    }
    // A new definition creates no obsolete identity. Finish any previous retirement
    // walk from its durable cursor. Scan every thread again to project the new definition
    // and fence leases, including those ahead of the previous scan cursor.
    Ok(match prior.phase {
        ReconcilePhase::Scan | ReconcilePhase::Dirty | ReconcilePhase::Complete => {
            (ReconcilePhase::Scan, None)
        }
        cleanup => (cleanup, prior.cursor),
    })
}

fn target_ready(snapshot: &SplitSnapshot) -> bool {
    !snapshot.enabled
        || snapshot.setup.as_ref().is_some_and(|setup| {
            setup.setup_version == 1
                && setup.consent_version == 1
                && !snapshot.consented_accounts.is_empty()
        })
}

fn mirror_snapshot(
    conn: &Connection,
    snapshot: &SplitSnapshot,
    state: &Rebuild,
    change: &DispatchChange,
) -> StoreResult<()> {
    super::schema::write_runtime(conn, snapshot, &change.fingerprint, change.generation)?;
    conn.execute(
        "UPDATE split_runtime SET credential_binding_hash=?1 WHERE singleton=1",
        [credential_binding(snapshot)?.as_str()],
    )?;
    conn.execute("UPDATE split_definitions SET enabled=0 WHERE enabled=1 AND id NOT IN (SELECT value FROM json_each(?1))", [&state.definitions])?;
    super::schema::mirror_definitions(conn, snapshot)?;
    conn.execute("DELETE FROM split_accounts", [])?;
    for account in &snapshot.consented_accounts {
        conn.execute(
            "INSERT INTO split_accounts(account_id) VALUES(?1)",
            [account],
        )?;
    }
    if !super::personal::legacy(conn)? {
        conn.execute("DELETE FROM split_personal_examples WHERE account_id NOT IN (SELECT account_id FROM split_accounts)", [])?;
        conn.execute("DELETE FROM split_personal_undo WHERE account_id NOT IN (SELECT account_id FROM split_accounts)", [])?;
    }
    Ok(())
}

fn credential_binding(snapshot: &SplitSnapshot) -> StoreResult<DefinitionHash> {
    Ok(DefinitionHash::from_bytes(&serde_json::to_vec(
        &serde_json::json!({"setup":snapshot.setup,"model":snapshot.model}),
    )?))
}

fn store_rebuild(conn: &Connection, state: &Rebuild) -> StoreResult<()> {
    conn.execute("INSERT INTO split_reconcile_state(singleton,rebuild_id,snapshot_hash,config_revision,generation,
            phase,cursor,active_accounts_json,definition_ids_json,retired_accounts_json,retired_definitions_json,
            target_ready,published,preserve_cooldown,limit_raised)
            VALUES(1,?1,?2,?3,?4,?12,?13,?5,?6,?7,?8,?9,0,?10,?11)
            ON CONFLICT(singleton) DO UPDATE SET rebuild_id=excluded.rebuild_id,snapshot_hash=excluded.snapshot_hash,
            config_revision=excluded.config_revision,generation=excluded.generation,phase=excluded.phase,cursor=excluded.cursor,
            active_accounts_json=excluded.active_accounts_json,definition_ids_json=excluded.definition_ids_json,
            retired_accounts_json=excluded.retired_accounts_json,retired_definitions_json=excluded.retired_definitions_json,
            target_ready=excluded.target_ready,published=0,preserve_cooldown=excluded.preserve_cooldown,limit_raised=excluded.limit_raised",
            params![state.token.rebuild_id.to_string(),state.snapshot_hash,state.token.revision.as_str(),state.token.generation.0,
                state.active,state.definitions,state.retired_accounts,state.retired_definitions,state.target_ready,state.preserve_cooldown,state.limit_raised,state.phase.word(),state.cursor])?;
    Ok(())
}

fn checked(conn: &Connection, token: &ReconcileToken) -> StoreResult<Rebuild> {
    let state = rebuild(conn)?.ok_or(SplitStoreError::Conflict)?;
    let runtime = runtime(conn)?;
    if state.token != *token
        || runtime.revision != token.revision
        || runtime.generation != token.generation
    {
        return Err(SplitStoreError::Conflict);
    }
    Ok(state)
}

fn physical_page(conn: &Connection, table: &str, cursor: Option<i64>) -> StoreResult<Vec<i64>> {
    // Callers supply only static table names. A keyset seek bounds examined rows, not matches.
    let filter = if cursor.is_some() {
        "WHERE rowid>?1"
    } else {
        ""
    };
    Ok(conn
        .prepare(&format!(
            "SELECT rowid FROM {table} {filter} ORDER BY rowid LIMIT 100"
        ))?
        .query_map(params_from_iter(cursor), |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?)
}

fn cleanup_source(
    phase: ReconcilePhase,
) -> StoreResult<(&'static str, &'static str, &'static str)> {
    Ok(match phase {
        ReconcilePhase::Rules => (
            "split_rules",
            "",
            "c.account_id NOT IN active OR c.account_id IN retired_accounts OR c.split_id NOT IN definitions OR c.split_id IN retired_definitions",
        ),
        ReconcilePhase::Predictions => (
            "split_predictions",
            "JOIN threads t ON t.id=c.thread_id",
            "t.account_id NOT IN active OR t.account_id IN retired_accounts OR c.split_id NOT IN definitions OR c.split_id IN retired_definitions",
        ),
        ReconcilePhase::Memberships => (
            "split_memberships",
            "JOIN threads t ON t.id=c.thread_id",
            "t.account_id NOT IN active OR t.account_id IN retired_accounts OR c.split_id NOT IN definitions OR c.split_id IN retired_definitions",
        ),
        ReconcilePhase::Jobs => (
            "split_jobs",
            "JOIN threads t ON t.id=c.thread_id",
            "t.account_id NOT IN active OR t.account_id IN retired_accounts",
        ),
        ReconcilePhase::Threads => (
            "split_thread_state",
            "JOIN threads t ON t.id=c.thread_id",
            "t.account_id NOT IN active OR t.account_id IN retired_accounts",
        ),
        ReconcilePhase::Definitions => ("split_definitions", "", "c.id NOT IN definitions"),
        _ => return Err(SplitStoreError::InvalidInput),
    })
}

fn cleanup(tx: &Transaction<'_>, state: &mut Rebuild) -> StoreResult<usize> {
    let (table, join, obsolete) = cleanup_source(state.phase)?;
    let ids = physical_page(tx, table, state.cursor)?;
    // All child rows are inspected before parent cleanup; predicates apply only to this page.
    let sql = format!("WITH active AS (SELECT value FROM json_each(?1)),definitions AS (SELECT value FROM json_each(?2)),
        retired_accounts AS (SELECT value FROM json_each(?3)),retired_definitions AS (SELECT value FROM json_each(?4))
        DELETE FROM {table} WHERE rowid IN (SELECT c.rowid FROM {table} c {join}
        WHERE c.rowid IN (SELECT value FROM json_each(?5)) AND ({obsolete}))");
    tx.execute(
        &sql,
        params![
            state.active,
            state.definitions,
            state.retired_accounts,
            state.retired_definitions,
            serde_json::to_string(&ids)?
        ],
    )?;
    if let Some(last) = ids.last() {
        state.cursor = Some(*last);
    }
    Ok(ids.len())
}

fn project_page(tx: &Transaction<'_>, state: &Rebuild, ids: &[i64]) -> StoreResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let page = serde_json::to_string(ids)?;
    let missing = tx
        .prepare_cached(
            "SELECT value FROM json_each(?1) ids WHERE NOT EXISTS(
        SELECT 1 FROM split_thread_state s WHERE s.thread_id=ids.value)",
        )?
        .query_map([&page], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in missing {
        ensure_state(tx, id)?;
    }
    // A newer semantic/question batch receives a fresh allowance. Budgets are never refunded.
    tx.execute("UPDATE split_jobs NOT INDEXED SET state='queued',attempts=0,question_hashes_json='{}',
            lease_id=NULL,lease_until=NULL,request_reserved=0,next_attempt_at=0,error_code=NULL
            WHERE thread_id IN (SELECT value FROM json_each(?1)) AND EXISTS(SELECT 1 FROM json_each(split_jobs.question_hashes_json) q
              LEFT JOIN split_definitions d ON d.id=q.key WHERE d.id IS NULL OR d.enabled=0 OR d.question_hash<>q.value)", [&page])?;
    tx.execute("UPDATE split_jobs NOT INDEXED SET state='queued',next_attempt_at=CASE WHEN ?2 THEN max(next_attempt_at,lease_until) ELSE 0 END,
            lease_id=NULL,lease_until=NULL,request_reserved=0 WHERE thread_id IN (SELECT value FROM json_each(?1)) AND state='leased'", params![page,state.preserve_cooldown])?;
    if state.limit_raised {
        tx.execute(
            "UPDATE split_jobs NOT INDEXED SET state='queued',next_attempt_at=0,error_code=NULL
            WHERE thread_id IN (SELECT value FROM json_each(?1)) AND state='budget_paused'",
            [&page],
        )?;
    }
    // Definition cleanup has finished before Scan. With no definitions there are no
    // memberships to resolve and every retained job must be suspended.
    let dormant = if state.definitions == "[]" {
        page
    } else {
        let (eligible, ineligible) =
            view::reproject_rebuilding(tx, ids, state.token.generation, &state.token.revision)?;
        super::personal::prepare_rebuilding(tx, &eligible, &state.token)?;
        for id in eligible {
            refresh_job_with_eligibility(tx, id, true)?;
        }
        serde_json::to_string(&ineligible)?
    };
    // All page leases were fenced above. Keep attempts, deadlines and error state intact.
    tx.execute(
        "UPDATE split_jobs SET suspended=1,lease_id=NULL,lease_until=NULL,request_reserved=0
        WHERE thread_id IN (SELECT value FROM json_each(?1))",
        [dormant],
    )?;
    Ok(())
}

pub fn reconcile_page(
    tx: &Transaction<'_>,
    token: &ReconcileToken,
) -> StoreResult<ReconcileProgress> {
    atomic(tx, || {
        let mut state = checked(tx, token)?;
        if state.published || runtime(tx)?.ready {
            return Err(SplitStoreError::Conflict);
        }
        let processed = match state.phase {
            ReconcilePhase::Scan => scan_page(tx, &mut state)?,
            ReconcilePhase::Dirty | ReconcilePhase::Complete => dirty_page(tx, &mut state)?,
            _ => cleanup_page(tx, &mut state)?,
        };
        tx.execute(
            "UPDATE split_reconcile_state SET phase=?1,cursor=?2 WHERE singleton=1",
            params![state.phase.word(), state.cursor],
        )?;
        progress(tx, &state, processed)
    })
}

fn scan_page(tx: &Transaction<'_>, state: &mut Rebuild) -> StoreResult<usize> {
    let ids = physical_page(tx, "threads", state.cursor)?;
    let sql = format!(
        "SELECT t.id FROM threads t NOT INDEXED WHERE t.id IN (SELECT value FROM json_each(?1))
        AND t.account_id IN (SELECT value FROM json_each(?2)) AND
        (EXISTS(SELECT 1 FROM split_thread_state s WHERE s.thread_id=t.id) OR {})",
        view::inbox_eligible_point_sql()
    );
    let active = tx
        .prepare_cached(&sql)?
        .query_map(params![serde_json::to_string(&ids)?, state.active], |row| {
            row.get(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    project_page(tx, state, &active)?;
    // Only these identities received a complete projection. A later writer can enqueue them again.
    tx.execute(
        "DELETE FROM split_reconcile_dirty WHERE thread_id IN (SELECT value FROM json_each(?1))",
        [serde_json::to_string(&active)?],
    )?;
    if let Some(last) = ids.last() {
        state.cursor = Some(*last);
    }
    if ids.len() < 100 {
        state.phase = ReconcilePhase::Dirty;
    }
    Ok(ids.len())
}

fn dirty_page(tx: &Transaction<'_>, state: &mut Rebuild) -> StoreResult<usize> {
    let ids = tx
        .prepare("SELECT thread_id FROM split_reconcile_dirty ORDER BY thread_id LIMIT 100")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<Vec<i64>, _>>()?;
    let page = serde_json::to_string(&ids)?;
    let sql = format!(
        "SELECT t.id FROM threads t NOT INDEXED
        WHERE t.id IN (SELECT value FROM json_each(?1)) AND {CONFIGURED_THREAD}"
    );
    let active = tx
        .prepare_cached(&sql)?
        .query_map([&page], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    project_page(tx, state, &active)?;
    tx.execute(
        "DELETE FROM split_reconcile_dirty WHERE thread_id IN (SELECT value FROM json_each(?1))",
        [&page],
    )?;
    state.phase = if dirty_exists(tx)? {
        ReconcilePhase::Dirty
    } else {
        ReconcilePhase::Complete
    };
    Ok(ids.len())
}

fn cleanup_page(tx: &Transaction<'_>, state: &mut Rebuild) -> StoreResult<usize> {
    let count = cleanup(tx, state)?;
    if count < 100 {
        state.phase = state.phase.next();
        state.cursor = None;
        if state.phase == ReconcilePhase::Scan {
            // All authority for retired identities has been removed, including state incarnations.
            tx.execute("UPDATE split_reconcile_state SET retired_accounts_json='[]',retired_definitions_json='[]' WHERE singleton=1", [])?;
        }
    }
    Ok(count)
}

pub fn finish_reconcile(
    tx: &Transaction<'_>,
    token: &ReconcileToken,
) -> StoreResult<Option<RuntimeState>> {
    atomic(tx, || {
        let state = checked(tx, token)?;
        if state.published {
            return runtime(tx).map(Some);
        }
        if state.phase != ReconcilePhase::Complete || dirty_exists(tx)? {
            return Ok(None);
        }
        tx.execute(
            "UPDATE split_runtime SET ready=?1 WHERE singleton=1",
            [state.target_ready],
        )?;
        tx.execute(
            "UPDATE split_reconcile_state SET published=1 WHERE singleton=1",
            [],
        )?;
        bump_view(tx)?;
        runtime(tx).map(Some)
    })
}

/// True only for currently configured, non-retired identities, even when mail is retained.
pub(super) const CONFIGURED_THREAD: &str = "(NOT EXISTS(SELECT 1 FROM split_reconcile_state)
    OR EXISTS(SELECT 1 FROM split_reconcile_state r
    WHERE t.account_id IN (SELECT value FROM json_each(r.active_accounts_json))
    AND t.account_id NOT IN (SELECT value FROM json_each(r.retired_accounts_json))))";

pub(super) fn current_rule_target(
    conn: &Connection,
    account: i64,
    split: SplitId,
) -> StoreResult<bool> {
    Ok(conn.query_row("SELECT NOT EXISTS(SELECT 1 FROM split_reconcile_state) OR EXISTS(
        SELECT 1 FROM split_reconcile_state r WHERE ?1 IN (SELECT value FROM json_each(r.active_accounts_json))
          AND ?1 NOT IN (SELECT value FROM json_each(r.retired_accounts_json))
          AND ?2 IN (SELECT value FROM json_each(r.definition_ids_json))
          AND ?2 NOT IN (SELECT value FROM json_each(r.retired_definitions_json)))", params![account,split.to_string()], |row| row.get(0))?)
}

/// Mirror writes and this checkpoint were committed together by begin(). A suspended
/// checkpoint has an older generation, even if the saved configuration is byte-identical.
pub(super) fn teach_scope(
    conn: &Connection,
    runtime: &RuntimeState,
) -> StoreResult<(crate::ops::splits::SplitTeachEpoch, BTreeSet<SplitId>)> {
    // Unfinished reconfigurations can accumulate retired IDs. SQLite can inspect stored
    // byte lengths without reading large text values or enumerating their JSON elements.
    if conn
        .prepare_cached(
            "SELECT 1 FROM split_reconcile_state WHERE singleton=1 AND
         octet_length(active_accounts_json)+octet_length(definition_ids_json)+
         octet_length(retired_accounts_json)+octet_length(retired_definitions_json)>16384",
        )?
        .exists([])?
    {
        return Err(SplitStoreError::CheckpointLimited);
    }
    let checkpoint = rebuild(conn)?.ok_or(SplitStoreError::NotReady)?;
    if !runtime.enabled
        || !checkpoint.target_ready
        || checkpoint.token.generation != runtime.generation
        || checkpoint.token.revision != runtime.revision
        || checkpoint.published != runtime.ready
    {
        return Err(SplitStoreError::NotReady);
    }
    let mut statement = conn.prepare_cached(
        "SELECT d.id FROM json_each(?1) wanted CROSS JOIN split_definitions d
         WHERE d.id=wanted.value AND d.enabled=1
         AND d.id NOT IN (SELECT value FROM json_each(?2))",
    )?;
    let ids = statement
        .query_map(
            params![checkpoint.definitions, checkpoint.retired_definitions],
            |row| row.get::<_, String>(0),
        )?
        .map(|id| id?.parse().map_err(|_| SplitStoreError::InvalidInput))
        .collect::<StoreResult<_>>()?;
    Ok((
        crate::ops::splits::SplitTeachEpoch {
            generation: runtime.generation,
            rebuild_id: checkpoint.token.rebuild_id,
        },
        ids,
    ))
}

/// Queue every affected identity while building; publication and all queue writes share the writer.
pub(super) fn defer_projection(tx: &Transaction<'_>, ids: &[i64]) -> StoreResult<bool> {
    let building: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM split_reconcile_state WHERE published=0)",
        [],
        |row| row.get(0),
    )?;
    if building && !ids.is_empty() {
        tx.execute(
            "INSERT OR IGNORE INTO split_reconcile_dirty(thread_id)
            SELECT id FROM threads WHERE id IN (SELECT value FROM json_each(?1))",
            [serde_json::to_string(ids)?],
        )?;
    }
    Ok(building)
}
