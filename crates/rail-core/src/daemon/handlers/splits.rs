//! Local split operations. Config edits use byte CAS; routing uses the existing writer.

use std::collections::HashSet;
use std::sync::Arc;

use crate::config::splits::{SplitConfigError, SplitEdit};
use crate::config::{self, Config};
use crate::daemon::context::DaemonContext;
use crate::daemon::registry::Call;
use crate::daemon::splits_runtime::{apply_state, feature_state, public_status, read_config};
use crate::ops::splits::*;
use crate::ops::{ErrorCode, OpError};
use crate::splits::{ConfigRevision, ThreadRef};
use crate::store::Store;
use crate::store::splits::{self as repository, SplitWrite, SplitWriteOutcome};

mod teach_bulk;
pub(super) use teach_bulk::{teach_bulk_apply, teach_bulk_read, teach_bulk_undo};

pub(super) async fn list(
    call: Call,
    request: SplitListRequest,
) -> Result<SplitListResponse, OpError> {
    call.ctx.splits.subscribe(&call.caller);
    let result = list_snapshot(&call.ctx, request.clone()).await;
    // A save can supersede this read between config loading and the SQLite snapshot.
    // Refresh once. A second conflict remains visible, and edits never enter this retry.
    if result.as_ref().is_err_and(snapshot_conflict) {
        drop(call.ctx.splits.editing.lock().await);
        return list_snapshot(&call.ctx, request).await;
    }
    result
}

fn snapshot_conflict(error: &OpError) -> bool {
    error.code == ErrorCode::InvalidInput
        && error
            .detail
            .as_ref()
            .is_some_and(|detail| detail.get() == "conflict")
}

async fn list_snapshot(
    ctx: &DaemonContext,
    request: SplitListRequest,
) -> Result<SplitListResponse, OpError> {
    // A competing reconcile owns the update. The matching revisions below decide
    // whether we can already answer with a complete snapshot.
    if let Err(error) = ctx.splits.reconcile(ctx).await
        && !snapshot_conflict(&error)
    {
        return Err(error);
    }
    let (config, revision) = read_config(ctx).await?;
    let now = ctx.splits.now();
    let pause = ctx.splits.pause_reason().await;
    read(ctx, move |store| {
        let tx = store
            .conn()
            .unchecked_transaction()
            .map_err(crate::store::StoreError::from)?;
        let configured = configured_ids(store, &config)?;
        let accounts = checked_scope(request.accounts, configured)?;
        let state = repository::dispatch_status(&tx, now)?;
        if state.runtime.revision != revision {
            return Err(conflict());
        }
        let counts = repository::view::counts(&tx, &accounts)?;
        let service_status = public_status(&state, pause);
        Ok(SplitListResponse {
            revision,
            view_revision: state.runtime.view_revision,
            rules_revision: state.runtime.rules_revision,
            feature_state: feature_state(&state, &service_status),
            definitions: config.split_inboxes.splits,
            counts,
            service_status,
        })
    })
    .await
}

pub(super) async fn enable(
    call: Call,
    request: SplitEnableRequest,
) -> Result<SplitEnableResponse, OpError> {
    let denied = if request.enabled {
        enable_preflight(&call.ctx, &request.expected_revision).await?
    } else {
        None
    };
    let result = call
        .ctx
        .write_locked(move |ctx| {
            let (text, _) = config::load_text_or_empty(&ctx.paths.config_file())?;
            let revision = ConfigRevision::from_bytes(text.as_bytes());
            if revision != request.expected_revision {
                return Err(conflict());
            }
            if let Some(state) = denied {
                return Ok((revision, Some(state)));
            }
            let revision = config::splits::commit(
                &ctx.paths.config_file(),
                &revision,
                &SplitEdit::SetEnabled(request.enabled),
            )
            .map_err(config_error)?;
            Ok((revision, None))
        })
        .await?;
    Ok(SplitEnableResponse {
        revision: result.0,
        state: match result.1 {
            Some(state) => state,
            None => mutation_state(&call.ctx).await,
        },
    })
}

async fn enable_preflight(
    ctx: &DaemonContext,
    expected: &ConfigRevision,
) -> Result<Option<SplitApplyState>, OpError> {
    let (config, revision) = read_config(ctx).await?;
    if &revision != expected {
        return Err(conflict());
    }
    let Some(record) = config.split_inboxes.setup.clone() else {
        return Ok(Some(SplitApplyState::SetupRequired));
    };
    if config.split_inboxes.activation().is_err() {
        return Ok(Some(SplitApplyState::RepairRequired));
    }
    let paths = ctx.paths.clone();
    let available = ctx
        .blocking(move || {
            let store = crate::auth::jev_key::open_jev_key_store(
                record.credential_backend,
                &config,
                &paths,
            );
            Ok(matches!(store.get(&record.credential_ref), Ok(Some(_))))
        })
        .await?;
    Ok((!available).then_some(SplitApplyState::RepairRequired))
}

pub(super) async fn put(call: Call, request: SplitPutRequest) -> Result<SplitPutResponse, OpError> {
    let definition = request.definition.clone();
    let revision = edit(
        &call.ctx,
        request.expected_revision,
        SplitEdit::Put {
            create: request.create,
            definition: request.definition,
        },
    )
    .await?;
    Ok(SplitPutResponse {
        revision,
        definition,
        state: mutation_state(&call.ctx).await,
    })
}

pub(super) async fn delete(
    call: Call,
    request: SplitDeleteRequest,
) -> Result<SplitDeleteResponse, OpError> {
    let revision = edit(
        &call.ctx,
        request.expected_revision,
        SplitEdit::Delete(request.split_id),
    )
    .await?;
    Ok(SplitDeleteResponse {
        revision,
        state: mutation_state(&call.ctx).await,
    })
}

pub(super) async fn reorder(
    call: Call,
    request: SplitReorderRequest,
) -> Result<SplitReorderResponse, OpError> {
    let revision = edit(
        &call.ctx,
        request.expected_revision,
        SplitEdit::Reorder(request.split_ids),
    )
    .await?;
    Ok(SplitReorderResponse {
        revision,
        state: mutation_state(&call.ctx).await,
    })
}

async fn edit(
    ctx: &Arc<DaemonContext>,
    expected: ConfigRevision,
    change: SplitEdit,
) -> Result<ConfigRevision, OpError> {
    ctx.write_locked(move |ctx| {
        config::splits::commit(&ctx.paths.config_file(), &expected, &change).map_err(config_error)
    })
    .await
}

pub(super) async fn route(
    call: Call,
    request: SplitRouteRequest,
) -> Result<SplitRouteResponse, OpError> {
    call.ctx.splits.reconcile(&call.ctx).await?;
    let _edit = call.ctx.splits.editing.lock().await;
    validate_threads(&call.ctx, request.threads.clone()).await?;
    match write(&call.ctx, SplitWrite::Route { request }).await? {
        SplitWriteOutcome::Routed(response) => Ok(response),
        _ => Err(unexpected()),
    }
}

pub(super) async fn preview(
    call: Call,
    request: SplitRoutePreviewRequest,
) -> Result<SplitRoutePreviewResponse, OpError> {
    call.ctx.splits.reconcile(&call.ctx).await?;
    let _edit = call.ctx.splits.editing.lock().await;
    validate_threads(&call.ctx, request.threads.clone()).await?;
    read(&call.ctx, move |store| {
        repository::preview_route(store.conn(), &request).map_err(OpError::from)
    })
    .await
}

pub(super) async fn rules_list(
    call: Call,
    request: SplitRulesListRequest,
) -> Result<SplitRulesListResponse, OpError> {
    call.ctx.splits.reconcile(&call.ctx).await?;
    let _edit = call.ctx.splits.editing.lock().await;
    validate_threads(&call.ctx, vec![request.thread.clone()]).await?;
    read(&call.ctx, move |store| {
        repository::rules_list_with_versions(
            store.conn(),
            &request.thread,
            request.include_question_versions,
        )
        .map_err(OpError::from)
    })
    .await
}

/// Keep public configuration edits serialized with the selected read or write.
/// The store checks the exact conversation and rebuild again in its transaction.
async fn lock_teach<'a>(
    ctx: &'a Arc<DaemonContext>,
    revision: &ConfigRevision,
    threads: &[&ThreadRef],
) -> Result<
    (
        tokio::sync::MutexGuard<'a, ()>,
        tokio::sync::MutexGuard<'a, ()>,
    ),
    OpError,
> {
    ctx.splits.reconcile(ctx).await?;
    let edit = ctx.splits.editing.lock().await;
    let (config, current) = read_config(ctx).await?;
    if &current != revision {
        return Err(conflict());
    }
    let splits = &config.split_inboxes;
    if !splits.enabled || splits.activation().is_err() {
        return Err(repository::SplitStoreError::NotReady.into());
    }
    if !threads.iter().all(|thread| {
        splits
            .accounts
            .iter()
            .any(|address| address.eq_ignore_ascii_case(&thread.account_address))
    }) {
        return Err(
            OpError::not_found("account does not participate in split inboxes")
                .with_detail("not_found"),
        );
    }
    Ok((edit, ctx.splits.teach_permit(revision).await?))
}

pub(super) async fn teach_read(
    call: Call,
    request: SplitTeachReadRequest,
) -> Result<SplitTeachReadResponse, OpError> {
    let _edit = lock_teach(&call.ctx, &request.expected_revision, &[&request.thread]).await?;
    read(&call.ctx, move |store| {
        repository::teach_read(store.conn(), &request).map_err(OpError::from)
    })
    .await
}

pub(super) async fn teach_apply(
    call: Call,
    request: SplitTeachApplyRequest,
) -> Result<SplitRouteResponse, OpError> {
    match teach_write(call.ctx, SplitWrite::TeachApply { request }).await? {
        SplitWriteOutcome::Routed(response) => Ok(response),
        _ => Err(unexpected()),
    }
}

pub(super) async fn teach_feedback(
    call: Call,
    request: SplitTeachFeedbackRequest,
) -> Result<SplitRouteResponse, OpError> {
    let check = request.clone();
    let admission = read(&call.ctx, move |store| {
        repository::prepare_feedback(store.conn(), &check).map_err(OpError::from)
    })
    .await?;
    match teach_write(
        call.ctx,
        SplitWrite::TeachFeedback {
            request,
            admission: Box::new(admission),
        },
    )
    .await?
    {
        SplitWriteOutcome::Routed(response) => Ok(response),
        _ => Err(unexpected()),
    }
}

pub(super) async fn teach_undo(
    call: Call,
    request: SplitTeachUndoRequest,
) -> Result<SplitUndoResponse, OpError> {
    match teach_write(call.ctx, SplitWrite::TeachUndo { request }).await? {
        SplitWriteOutcome::Undone(response) => Ok(response),
        _ => Err(unexpected()),
    }
}

async fn teach_write(
    ctx: Arc<DaemonContext>,
    command: SplitWrite,
) -> Result<SplitWriteOutcome, OpError> {
    // The single writer can commit an enqueued command after its RPC disconnects.
    // Keep both the config edit and actor suspension serialized through that commit.
    tokio::spawn(async move {
        let (revision, threads) = teach_write_targets(&command)?;
        let _guards = lock_teach(&ctx, revision, &threads).await?;
        #[cfg(test)]
        ctx.splits.before_teach_write.pass().await;
        write(&ctx, command).await
    })
    .await
    .map_err(|_| OpError::internal("selected correction task stopped"))?
}

fn teach_write_targets(
    command: &SplitWrite,
) -> Result<(&ConfigRevision, Vec<&ThreadRef>), OpError> {
    match command {
        SplitWrite::TeachApply { request } => {
            Ok((&request.expected_revision, vec![&request.thread]))
        }
        SplitWrite::TeachFeedback { request, .. } => {
            Ok((&request.expected_revision, vec![&request.thread]))
        }
        SplitWrite::TeachUndo { request } => {
            Ok((&request.expected_revision, vec![&request.thread]))
        }
        SplitWrite::TeachBulkApply { request, .. } => Ok((
            &request.expected_revision,
            request.items.iter().map(|item| &item.thread).collect(),
        )),
        SplitWrite::TeachBulkUndo { request, .. } => {
            Ok((&request.expected_revision, request.threads.iter().collect()))
        }
        _ => Err(unexpected()),
    }
}

pub(super) async fn reset(
    call: Call,
    request: SplitRulesResetRequest,
) -> Result<SplitRulesResetResponse, OpError> {
    call.ctx.splits.reconcile(&call.ctx).await?;
    let _edit = call.ctx.splits.editing.lock().await;
    validate_threads(&call.ctx, vec![request.thread.clone()]).await?;
    match write(&call.ctx, SplitWrite::Reset { request }).await? {
        SplitWriteOutcome::Reset(response) => Ok(response),
        _ => Err(unexpected()),
    }
}

pub(super) async fn undo(
    call: Call,
    request: SplitUndoRequest,
) -> Result<SplitUndoResponse, OpError> {
    call.ctx.splits.reconcile(&call.ctx).await?;
    let _edit = call.ctx.splits.editing.lock().await;
    match write(
        &call.ctx,
        SplitWrite::Undo {
            token: request.undo_token,
        },
    )
    .await?
    {
        SplitWriteOutcome::Undone(response) => Ok(response),
        _ => Err(unexpected()),
    }
}

pub(super) async fn retry(
    call: Call,
    request: SplitRetryRequest,
) -> Result<SplitRetryResponse, OpError> {
    call.ctx.splits.reconcile(&call.ctx).await?;
    let _edit = call.ctx.splits.editing.lock().await;
    validate_threads(&call.ctx, request.thread.clone().into_iter().collect()).await?;
    let result = write(
        &call.ctx,
        SplitWrite::Retry {
            thread: request.thread,
        },
    )
    .await?;
    let SplitWriteOutcome::Retried(queued) = result else {
        return Err(unexpected());
    };
    let now = call.ctx.splits.now();
    let local = call.ctx.splits.pause_reason().await;
    let paused_reason = read(&call.ctx, move |store| {
        Ok(public_status(&repository::dispatch_status(store.conn(), now)?, local).pause_reason)
    })
    .await?;
    Ok(SplitRetryResponse {
        queued,
        paused_reason,
    })
}

async fn write(ctx: &DaemonContext, command: SplitWrite) -> Result<SplitWriteOutcome, OpError> {
    let writer = ctx.sync.writer(ctx).await?;
    let notifies_on_commit = command.notifies_on_commit();
    let result = writer.split_at(command, ctx.splits.now()).await?;
    if !notifies_on_commit {
        let _ = ctx.splits.wake().await;
        ctx.splits.publish(ctx.paths.db_file()).await;
    }
    Ok(result)
}

async fn validate_threads(ctx: &DaemonContext, threads: Vec<ThreadRef>) -> Result<(), OpError> {
    let (config, _) = read_config(ctx).await?;
    read(ctx, move |store| {
        let ids: HashSet<_> = configured_ids(store, &config)?.into_iter().collect();
        if threads
            .iter()
            .any(|thread| !ids.contains(&thread.account_id))
        {
            return Err(
                OpError::not_found("split account is not configured").with_detail("not_found")
            );
        }
        Ok(())
    })
    .await
}

fn configured_ids(store: &Store, config: &Config) -> Result<Vec<i64>, OpError> {
    let addresses: Vec<_> = config
        .accounts
        .iter()
        .map(|account| account.address.to_ascii_lowercase())
        .collect();
    store
        .account_ids(&addresses)?
        .into_iter()
        .map(|id| {
            id.ok_or_else(|| {
                OpError::new(
                    ErrorCode::Store,
                    crate::error::ErrorClass::Transient,
                    "split accounts are reconciling",
                )
                .with_detail("storage_failed")
            })
        })
        .collect()
}

fn checked_scope(requested: Option<Vec<i64>>, configured: Vec<i64>) -> Result<Vec<i64>, OpError> {
    let Some(mut requested) = requested else {
        return Ok(configured);
    };
    if requested.iter().any(|id| !configured.contains(id)) {
        return Err(OpError::not_found("split account is not configured").with_detail("not_found"));
    }
    requested.sort_unstable();
    requested.dedup();
    Ok(requested)
}

async fn read<T: Send + 'static>(
    ctx: &DaemonContext,
    work: impl FnOnce(&Store) -> Result<T, OpError> + Send + 'static,
) -> Result<T, OpError> {
    let db = ctx.paths.db_file();
    ctx.blocking(move || {
        let store = Store::open_reader(&db)?;
        work(&store)
    })
    .await
}

pub(crate) async fn mutation_state(ctx: &DaemonContext) -> SplitApplyState {
    let now = ctx.splits.now();
    let pause = ctx.splits.pause_reason().await;
    let Ok((_, revision)) = read_config(ctx).await else {
        return SplitApplyState::SavedPendingReconcile;
    };
    read(ctx, move |store| {
        let state = repository::dispatch_status(store.conn(), now)?;
        if state.runtime.revision != revision {
            return Ok(SplitApplyState::SavedPendingReconcile);
        }
        Ok(apply_state(&state, pause))
    })
    .await
    .unwrap_or(SplitApplyState::SavedPendingReconcile)
}

pub(crate) fn config_error(error: SplitConfigError) -> OpError {
    let class = error.class();
    let detail = match error {
        SplitConfigError::Conflict => "conflict",
        SplitConfigError::NotFound => "not_found",
        SplitConfigError::Activation(_) => "setup_required",
        SplitConfigError::Invalid(_) | SplitConfigError::Parse { .. } => "invalid_definition",
        SplitConfigError::Io(_) => "storage_failed",
    };
    OpError::new(
        ErrorCode::InvalidInput,
        class,
        "split configuration could not be applied",
    )
    .with_detail(detail)
}

fn conflict() -> OpError {
    OpError::invalid_input("split configuration changed; reload before editing")
        .with_detail("conflict")
}

fn unexpected() -> OpError {
    OpError::internal("unexpected split writer response")
}
