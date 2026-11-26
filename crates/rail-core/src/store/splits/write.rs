//! Typed commands for the existing single writer. No connection, clock or transport is opened here.

use rusqlite::Transaction;

use super::types::StoreResult;
use super::{
    DirtyReason, FailureKind, ReconcileProgress, ReconcileToken, RepairContext, RequestReservation,
    RuntimeState,
};
use crate::ops::splits::{
    SplitRouteRequest, SplitRouteResponse, SplitRulesResetRequest, SplitRulesResetResponse,
    SplitTeachApplyRequest, SplitTeachBulkApplyRequest, SplitTeachBulkUndoRequest,
    SplitTeachFeedbackRequest, SplitTeachUndoRequest, SplitUndoResponse,
};
use crate::splits::{
    ClaimedEvaluation, EvaluationRequest, LeaseToken, PreparedInput, RuntimeGeneration, SplitScope,
    SplitSnapshot, ThreadRef, UndoToken, ValidatedBatch,
};

#[derive(Clone)]
pub enum SplitWrite {
    /// Withdraw a projection when new configuration cannot form a valid snapshot.
    SuspendProjection,
    /// A fresh actor or daemon config refresh may adopt matching work after fencing prior leases.
    StartReconcile {
        snapshot: Box<SplitSnapshot>,
    },
    BeginReconcile {
        snapshot: Box<SplitSnapshot>,
    },
    ReconcilePage {
        token: ReconcileToken,
    },
    FinishReconcile {
        token: ReconcileToken,
    },
    RepairVerified {
        context: RepairContext,
    },
    PreparationFailed {
        thread: ThreadRef,
        dirty_revision: i64,
        generation: RuntimeGeneration,
    },
    /// G1 transaction helper. Runtime bootstrap must use the gated, yielding G2 lifecycle.
    Reconcile {
        snapshot: Box<SplitSnapshot>,
    },
    MarkDirty {
        threads: Vec<i64>,
        reason: DirtyReason,
    },
    Prepare {
        input: Box<PreparedInput>,
    },
    ApplyPersonalReview {
        page: Box<super::personal_review::PersonalReviewPage>,
    },
    PublishRewardModel {
        model: Box<super::reward::Trained>,
    },
    ApplyRewardPoint {
        point: Box<super::reward::Point>,
    },
    ExpireBulkTeachUndo,
    Claim {
        input: Box<PreparedInput>,
        request: Box<EvaluationRequest>,
    },
    ReserveRequest {
        lease: LeaseToken,
        utc_day: String,
    },
    Complete {
        lease: LeaseToken,
        batch: ValidatedBatch,
    },
    Fail {
        lease: LeaseToken,
        kind: FailureKind,
        retry_at: Option<i64>,
    },
    Route {
        request: SplitRouteRequest,
    },
    TeachApply {
        request: SplitTeachApplyRequest,
    },
    TeachFeedback {
        request: SplitTeachFeedbackRequest,
        admission: Box<super::reward::Admission>,
    },
    TeachUndo {
        request: SplitTeachUndoRequest,
    },
    TeachBulkApply {
        request: SplitTeachBulkApplyRequest,
        admission: Box<super::BulkAdmission>,
    },
    TeachBulkUndo {
        request: SplitTeachBulkUndoRequest,
        admission: Box<super::BulkUndoAdmission>,
    },
    Reset {
        request: SplitRulesResetRequest,
    },
    Undo {
        token: UndoToken,
    },
    Retry {
        thread: Option<ThreadRef>,
    },
}

#[derive(Clone)]
pub enum SplitWriteOutcome {
    Reconcile(ReconcileProgress),
    Finished(Option<RuntimeState>),
    Runtime(RuntimeState),
    Changed,
    Prepared(bool),
    Claimed(Option<Box<ClaimedEvaluation>>),
    Reservation(RequestReservation),
    Applied(bool),
    Routed(SplitRouteResponse),
    Reset(SplitRulesResetResponse),
    Undone(SplitUndoResponse),
    Retried(u64),
}

impl SplitWrite {
    /// The writer announces these committed choices to the existing split observer.
    pub(crate) fn notifies_on_commit(&self) -> bool {
        match self {
            Self::Undo { .. }
            | Self::TeachApply { .. }
            | Self::TeachFeedback { .. }
            | Self::TeachUndo { .. }
            | Self::TeachBulkApply { .. }
            | Self::TeachBulkUndo { .. }
            | Self::PublishRewardModel { .. }
            | Self::ApplyRewardPoint { .. } => true,
            Self::Route { request } => {
                request.scope == SplitScope::Conversation
                    && request.threads.len() == 1
                    && request.source_split_id.is_some() != request.destination_split_id.is_some()
            }
            _ => false,
        }
    }
}

impl std::fmt::Debug for SplitWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SplitWrite { <redacted> }")
    }
}

impl std::fmt::Debug for SplitWriteOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SplitWriteOutcome { <redacted> }")
    }
}

/// Execute inside the caller's writer transaction. A BudgetPaused outcome must commit;
/// an error must never authorize transport or a partial routing operation.
pub fn apply(
    tx: &Transaction<'_>,
    command: &SplitWrite,
    now: i64,
) -> StoreResult<SplitWriteOutcome> {
    match command {
        SplitWrite::SuspendProjection => {
            super::lifecycle::suspend_projection(tx).map(SplitWriteOutcome::Applied)
        }
        SplitWrite::BeginReconcile { snapshot } => {
            super::begin_reconcile(tx, snapshot).map(SplitWriteOutcome::Reconcile)
        }
        SplitWrite::StartReconcile { snapshot } => {
            super::lifecycle::begin(tx, snapshot, true).map(SplitWriteOutcome::Reconcile)
        }
        SplitWrite::ReconcilePage { token } => {
            super::reconcile_page(tx, token).map(SplitWriteOutcome::Reconcile)
        }
        SplitWrite::FinishReconcile { token } => {
            super::finish_reconcile(tx, token).map(SplitWriteOutcome::Finished)
        }
        SplitWrite::RepairVerified { context } => {
            super::repair_verified(tx, context).map(SplitWriteOutcome::Applied)
        }
        SplitWrite::PreparationFailed {
            thread,
            dirty_revision,
            generation,
        } => super::preparation_failed(tx, thread, *dirty_revision, *generation)
            .map(SplitWriteOutcome::Applied),
        SplitWrite::Reconcile { snapshot } => {
            super::reconcile(tx, snapshot).map(SplitWriteOutcome::Runtime)
        }
        SplitWrite::MarkDirty { threads, reason } => {
            super::mark_dirty(tx, threads, *reason).map(|()| SplitWriteOutcome::Changed)
        }
        SplitWrite::Prepare { input } => super::prepare(tx, input).map(SplitWriteOutcome::Prepared),
        SplitWrite::ApplyPersonalReview { page } => {
            super::personal_review::apply_page(tx, page).map(|()| SplitWriteOutcome::Changed)
        }
        SplitWrite::PublishRewardModel { model } => {
            super::reward::publish(tx, model).map(SplitWriteOutcome::Applied)
        }
        SplitWrite::ApplyRewardPoint { point } => {
            super::reward::apply_point(tx, point).map(SplitWriteOutcome::Applied)
        }
        SplitWrite::ExpireBulkTeachUndo => {
            super::expire_bulk_undo(tx, now).map(SplitWriteOutcome::Applied)
        }
        SplitWrite::Claim { input, request } => super::claim(tx, input, request, now)
            .map(|claim| SplitWriteOutcome::Claimed(claim.map(Box::new))),
        SplitWrite::ReserveRequest { lease, utc_day } => {
            super::reserve_request(tx, lease, utc_day, now).map(SplitWriteOutcome::Reservation)
        }
        SplitWrite::Complete { lease, batch } => {
            super::complete(tx, lease, batch, now).map(SplitWriteOutcome::Applied)
        }
        SplitWrite::Fail {
            lease,
            kind,
            retry_at,
        } => super::fail(tx, lease, *kind, *retry_at, now).map(SplitWriteOutcome::Applied),
        SplitWrite::Route { request } => {
            super::route(tx, request, now).map(SplitWriteOutcome::Routed)
        }
        SplitWrite::TeachApply { request } => {
            super::rules::teach_apply(tx, request, now).map(SplitWriteOutcome::Routed)
        }
        SplitWrite::TeachFeedback { request, admission } => {
            super::rules::teach_feedback(tx, request, admission, now).map(SplitWriteOutcome::Routed)
        }
        SplitWrite::TeachUndo { request } => {
            super::rules::teach_undo(tx, request, now).map(SplitWriteOutcome::Undone)
        }
        SplitWrite::TeachBulkApply { request, admission } => {
            super::rules::teach_bulk_apply(tx, request, admission, now)
                .map(SplitWriteOutcome::Routed)
        }
        SplitWrite::TeachBulkUndo { request, admission } => {
            super::rules::teach_bulk_undo(tx, request, admission, now)
                .map(SplitWriteOutcome::Undone)
        }
        SplitWrite::Reset { request } => {
            super::reset_rules(tx, request, now).map(SplitWriteOutcome::Reset)
        }
        SplitWrite::Undo { token } => super::undo(tx, *token, now).map(SplitWriteOutcome::Undone),
        SplitWrite::Retry { thread } => {
            super::retry(tx, thread.as_ref(), now).map(SplitWriteOutcome::Retried)
        }
    }
}
