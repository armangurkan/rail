//! Admission and cancellation of the deliberate credential repair probe.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::{DaemonContext, SplitRuntime, apply_state, read_config, repair_state};
use crate::auth::jev_key::JevApiKey;
use crate::ops::OpError;
use crate::ops::splits::SplitApplyState;
use crate::splits::ConfigRevision;
use crate::store::splits::{DispatchStatus, RepairContext, SplitWrite, SplitWriteOutcome};

/// What the credential probe left behind.
enum Probe {
    /// The store recorded the repair and the actor's revision is cleared.
    Repaired,
    /// The probe ended without a repair; this is the state to report.
    Ended(SplitApplyState),
}

impl SplitRuntime {
    /// Apply the settings that a setup save wrote. Only this deliberate path starts the
    /// credential probe.
    ///
    /// The answer does not wait for the index: the split list tells when it is ready. Only a
    /// refused credential waits, because the store accepts a repair for a finished index alone.
    pub(crate) async fn repair_current(
        self: &Arc<Self>,
        ctx: &DaemonContext,
        expected: &ConfigRevision,
    ) -> Result<SplitApplyState, OpError> {
        let _one_answer = self.one_answer();
        if let Err(error) = self.reconcile(ctx).await {
            self.report_reconcile_error(&error);
            return Ok(SplitApplyState::SavedPendingReconcile);
        }
        let service = self
            .running
            .lock()
            .await
            .as_ref()
            .map(|active| active.service.clone());
        let Some(service) = service else {
            return Ok(crate::daemon::handlers::splits::mutation_state(ctx).await);
        };
        let (state, proof) = repair_state(ctx, self.now()).await?;
        if let Some(saved) = self.without_probe(&state, &proof, expected).await {
            return Ok(saved);
        }
        service.wake().await?;
        let (state, proof) = repair_state(ctx, self.now()).await?;
        if let Some(saved) = self.without_probe(&state, &proof, expected).await {
            return Ok(saved);
        }
        self.verify_repair(ctx, proof).await
    }

    /// The state to report, unless a refused credential needs the probe first.
    async fn without_probe(
        &self,
        state: &DispatchStatus,
        proof: &RepairContext,
        expected: &ConfigRevision,
    ) -> Option<SplitApplyState> {
        if &proof.revision != expected {
            return Some(SplitApplyState::SavedPendingReconcile);
        }
        if state.runtime.enabled && state.pause.is_some() {
            return None;
        }
        Some(apply_state(state, self.pause_reason().await))
    }

    async fn verify_repair(
        self: &Arc<Self>,
        ctx: &DaemonContext,
        proof: RepairContext,
    ) -> Result<SplitApplyState, OpError> {
        let epoch = self.control_epoch();
        let (config, revision) = read_config(ctx).await?;
        if revision != proof.revision {
            return Ok(SplitApplyState::SavedPendingReconcile);
        }
        // An answer from an earlier step of this repair counts here. Settings that change while
        // this question is open wait for its answer too, and end this repair.
        let key = self.key_of(ctx, &config);
        let Ok(key) = self.unless_superseded(ctx, (epoch, &revision), key).await else {
            return Ok(SplitApplyState::SavedPendingReconcile);
        };
        let Some(key) = key else {
            self.forget_answers();
            return Ok(SplitApplyState::RepairRequired);
        };
        let Some(epoch) = self.repair_epoch(ctx, &proof.revision).await? else {
            return Ok(SplitApplyState::SavedPendingReconcile);
        };
        let probe = self.probe(ctx, proof, &key, epoch).await;
        match probe {
            Ok(Probe::Repaired) => {
                self.reconcile(ctx).await?;
                Ok(crate::daemon::handlers::splits::mutation_state(ctx).await)
            }
            Ok(Probe::Ended(state)) => {
                self.restore_local(ctx, epoch).await;
                Ok(state)
            }
            Err(error) => {
                self.restore_local(ctx, epoch).await;
                Err(error)
            }
        }
    }

    async fn probe(
        self: &Arc<Self>,
        ctx: &DaemonContext,
        proof: RepairContext,
        key: &JevApiKey,
        epoch: u64,
    ) -> Result<Probe, OpError> {
        let verifier = ctx.split_verifier()?;
        let answer = tokio::select! {
            biased;
            () = self.epoch_changed(epoch) => {
                return Ok(Probe::Ended(SplitApplyState::SavedPendingReconcile));
            }
            result = verifier.verify(key) => result,
        };
        if answer.is_err() {
            return Ok(Probe::Ended(SplitApplyState::RepairRequired));
        }
        let editing = self.editing.lock().await;
        if self.control_epoch() != epoch || read_config(ctx).await?.1 != proof.revision {
            return Ok(Probe::Ended(SplitApplyState::SavedPendingReconcile));
        }
        let writer = ctx.sync.writer(ctx).await?;
        let repaired = writer
            .split_at(SplitWrite::RepairVerified { context: proof }, self.now())
            .await?;
        if !matches!(repaired, SplitWriteOutcome::Applied(true)) {
            return Ok(Probe::Ended(SplitApplyState::RepairRequired));
        }
        if self.control_epoch() != epoch {
            return Ok(Probe::Ended(SplitApplyState::SavedPendingReconcile));
        }
        if let Some(active) = self.running.lock().await.as_mut() {
            active.revision = None;
        }
        drop(editing);
        Ok(Probe::Repaired)
    }

    /// A probe that ends without a repair leaves the fenced actor closed at its kept revision.
    /// Reopen local work the way the repaired path does, unless another control change owns it.
    async fn restore_local(self: &Arc<Self>, ctx: &DaemonContext, epoch: u64) {
        {
            let _editing = self.editing.lock().await;
            if self.control_epoch() != epoch {
                return;
            }
            if let Some(active) = self.running.lock().await.as_mut() {
                active.revision = None;
            }
        }
        if let Err(error) = self.reconcile(ctx).await {
            self.report_reconcile_error(&error);
        }
    }

    async fn repair_epoch(
        &self,
        ctx: &DaemonContext,
        expected: &ConfigRevision,
    ) -> Result<Option<u64>, OpError> {
        let _editing = self.editing.lock().await;
        let (config, revision) = read_config(ctx).await?;
        if revision != *expected
            || !config.split_inboxes.enabled
            || self.stopping.load(Ordering::SeqCst)
            || self.inactive_reason(ctx, &config).await?.is_some()
        {
            return Ok(None);
        }
        // Keep the snapshot revision: an ordinary list read must not cancel this probe.
        self.fence(false).await.map(Some)
    }
}
