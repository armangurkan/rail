//! One daemon-owned scheduler. All mutation crosses the existing writer; HTTP futures
//! belong to this actor and are dropped before a close/shutdown acknowledgement.

use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt, StreamExt};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{mpsc, oneshot, watch};

use super::input::evaluation_request;
use super::jev::JevError;
use super::{ClaimedEvaluation, PreparedInput, SplitSnapshot, ValidatedBatch};
use crate::auth::jev_key::JevApiKey;
use crate::ops::OpError;
use crate::ops::splits::{SplitPauseReason, SplitServiceStatus};
use crate::store::splits::{
    self as repository, DispatchPause, DispatchStatus, FailureKind, ReconcileProgress,
    RequestReservation, RuntimeState, SplitWrite, SplitWriteOutcome,
};
use crate::sync::writer::WriterHandle;

#[path = "reward_worker.rs"]
mod reward_worker;
#[path = "service_support.rs"]
mod support;
pub(crate) use reward_worker::TrainingProgress;
use support::{
    Command, ReconcileStart, activation_pause, empty_status, failure_kind, obsolete,
    pending_definitions, read, retry_at, stopped, superseded, unexpected,
};
pub use support::{
    ReconcileWork, ServiceClock, SplitEvaluator, SplitService, SplitServiceTask, SystemClock,
};

const CONCURRENCY: usize = 2;
const COMMANDS: usize = 32;
const ACCOUNT_PAGE: usize = 100;
type Reply<T> = oneshot::Sender<Result<T, OpError>>;
type AttemptResult = (ClaimedEvaluation, Option<Result<ValidatedBatch, JevError>>);

pub fn spawn_service(
    db: PathBuf,
    writer: WriterHandle,
    evaluator: Arc<dyn SplitEvaluator>,
    clock: Arc<dyn ServiceClock>,
) -> (SplitService, SplitServiceTask) {
    let (commands, receive) = mpsc::channel(COMMANDS);
    let (status, observer) = watch::channel(empty_status());
    let (training_tx, training) = watch::channel(TrainingProgress::default());
    let (reward_wake, reward_task) =
        reward_worker::spawn(db.clone(), writer.clone(), clock.clone(), training_tx);
    let epoch = Arc::new(AtomicU64::new(0));
    #[cfg(test)]
    let admission = Arc::new(support::AdmissionLatch::default());
    let service = SplitService {
        commands,
        status: observer,
        training,
        epoch: epoch.clone(),
        #[cfg(test)]
        admission: admission.clone(),
    };
    let actor = Actor {
        db,
        writer,
        reward_wake,
        evaluator,
        clock,
        commands: receive,
        status,
        epoch,
        permit_epoch: None,
        storage_failed: false,
        snapshot: None,
        key: None,
        rebuild: None,
        deferred: Vec::new(),
        attempts: FuturesUnordered::new(),
        active: HashSet::new(),
        account_cursor: 0,
        next_wake: None,
        undo_wake: None,
        cycle_requested: false,
        #[cfg(test)]
        admission,
    };
    let task = tokio::spawn(actor.run());
    (
        service.clone(),
        SplitServiceTask {
            service,
            task: Some(task),
            reward_task: Some(reward_task),
        },
    )
}

struct Rebuild {
    progress: ReconcileProgress,
    snapshot: SplitSnapshot,
    key: Option<JevApiKey>,
    epoch: u64,
    reply: Reply<RuntimeState>,
    started: bool,
    automatic: bool,
}

struct Actor {
    db: PathBuf,
    writer: WriterHandle,
    reward_wake: mpsc::Sender<()>,
    evaluator: Arc<dyn SplitEvaluator>,
    clock: Arc<dyn ServiceClock>,
    commands: mpsc::Receiver<Command>,
    status: watch::Sender<SplitServiceStatus>,
    epoch: Arc<AtomicU64>,
    permit_epoch: Option<u64>,
    storage_failed: bool,
    snapshot: Option<SplitSnapshot>,
    key: Option<JevApiKey>,
    rebuild: Option<Rebuild>,
    deferred: Vec<Reply<()>>,
    attempts: FuturesUnordered<BoxFuture<'static, AttemptResult>>,
    active: HashSet<i64>,
    account_cursor: usize,
    next_wake: Option<i64>,
    undo_wake: Option<i64>,
    cycle_requested: bool,
    #[cfg(test)]
    admission: Arc<support::AdmissionLatch>,
}

impl Actor {
    async fn run(mut self) {
        self.refresh_undo_wake().await;
        loop {
            if self
                .undo_wake
                .is_some_and(|deadline| deadline <= self.clock.now())
            {
                match self.write(SplitWrite::ExpireBulkTeachUndo).await {
                    Ok(_) => self.refresh_undo_wake().await,
                    Err(error) => self.defer_undo_wake(&error),
                }
            }
            if let Ok(command) = self.commands.try_recv() {
                if self.command(command).await {
                    break;
                }
                continue;
            }
            if self.rebuild.as_ref().is_some_and(|rebuild| {
                rebuild.started || rebuild.epoch != self.epoch.load(Ordering::SeqCst)
            }) {
                self.rebuild_page().await;
                tokio::task::yield_now().await;
                continue;
            }
            if std::mem::take(&mut self.cycle_requested) {
                if let Err(error) = self.cycle().await {
                    self.storage_failed(&error);
                }
                tokio::task::yield_now().await;
                continue;
            }
            let clock = self.clock.clone();
            let deadline = self.next_wake.unwrap_or(i64::MAX);
            let undo = self.undo_wake.unwrap_or(i64::MAX);
            tokio::select! {
                biased;
                command = self.commands.recv() => {
                    let Some(command) = command else { break; };
                    if self.command(command).await { break; }
                }
                Some(result) = self.attempts.next(), if !self.attempts.is_empty() => {
                    if let Err(error) = self.completed(result).await { self.storage_failed(&error); }
                    self.cycle_requested = true;
                }
                () = clock.sleep_until(deadline), if self.next_wake.is_some() => {
                    self.cycle_requested = true;
                }
                // Expiry needs its own clock wake even while provider dispatch is closed.
                () = clock.sleep_until(undo), if self.undo_wake.is_some() => {}
            }
        }
        self.cancel_attempts();
        self.cancel_rebuild();
        self.finish_waiters(Err(stopped()));
    }

    async fn command(&mut self, command: Command) -> bool {
        match command {
            Command::Reconcile(start) => self.begin(*start).await,
            Command::Continue(epoch) => {
                if let Some(rebuild) = &mut self.rebuild
                    && rebuild.epoch == epoch
                    && epoch == self.epoch.load(Ordering::SeqCst)
                {
                    rebuild.started = true;
                }
            }
            Command::Close(reply) => {
                let result = self.quiesce().await;
                self.refresh_undo_wake().await;
                let _ = reply.send(result);
            }
            Command::Resume(epoch, reply) => {
                if self.rebuild.is_some() || epoch != self.epoch.load(Ordering::SeqCst) {
                    let _ = reply.send(Err(superseded()));
                    return false;
                }
                self.permit_epoch = Some(epoch);
                let result = self.cycle().await;
                if let Err(error) = &result {
                    self.storage_failed(error);
                }
                let _ = reply.send(result);
            }
            Command::Wake(reply) => self.wake(reply).await,
            Command::Shutdown(reply) => {
                let result = self.quiesce().await;
                self.finish_waiters(Err(stopped()));
                let _ = reply.send(result);
                return true;
            }
        }
        false
    }

    async fn wake(&mut self, reply: Option<Reply<()>>) {
        if self.rebuild.is_some() {
            self.refresh_undo_wake().await;
            if let Some(reply) = reply {
                if self.deferred.len() < COMMANDS {
                    self.deferred.push(reply);
                } else {
                    let _ = reply.send(Err(stopped()));
                }
            }
            return;
        }
        let result = self.cycle().await;
        if let Err(error) = &result {
            self.storage_failed(error);
        }
        if let Some(reply) = reply {
            let _ = reply.send(result);
        }
    }

    async fn begin(&mut self, start: ReconcileStart) {
        if start.epoch != self.epoch.load(Ordering::SeqCst) {
            start.reject(superseded());
            return;
        }
        if let Err(error) = self.quiesce().await {
            start.reject(error);
            return;
        }
        if start.epoch != self.epoch.load(Ordering::SeqCst) {
            start.reject(superseded());
            return;
        }
        let snapshot = start.snapshot.clone();
        // A daemon configuration refresh and a fresh actor both fence outstanding leases
        // and may reuse the durable projection. Explicit live reconciliation can force a scan.
        let command = if self.snapshot.is_none() || !start.automatic {
            SplitWrite::StartReconcile { snapshot }
        } else {
            SplitWrite::BeginReconcile { snapshot }
        };
        match self.write(command).await {
            Ok(SplitWriteOutcome::Reconcile(progress)) => {
                self.rebuild = Some(Rebuild {
                    progress,
                    snapshot: *start.snapshot,
                    key: start.key,
                    epoch: start.epoch,
                    reply: start.finished,
                    started: false,
                    automatic: start.automatic,
                });
                if !self.storage_failed {
                    self.status.send_modify(|status| {
                        status.pause_reason = Some(SplitPauseReason::ReconcilePending)
                    });
                }
                let _ = start.begun.send(Ok(()));
            }
            Ok(_) => {
                start.reject(unexpected());
            }
            Err(error) => {
                self.storage_failed(&error);
                start.reject(error);
            }
        }
    }

    async fn rebuild_page(&mut self) {
        let Some(mut rebuild) = self.rebuild.take() else {
            return;
        };
        if rebuild.epoch != self.epoch.load(Ordering::SeqCst) {
            let _ = rebuild.reply.send(Err(superseded()));
            self.finish_waiters(Err(superseded()));
            return;
        }
        let command = if rebuild.progress.ready_to_finish {
            SplitWrite::FinishReconcile {
                token: rebuild.progress.token.clone(),
            }
        } else {
            SplitWrite::ReconcilePage {
                token: rebuild.progress.token.clone(),
            }
        };
        match self.write(command).await {
            Ok(SplitWriteOutcome::Reconcile(progress)) => {
                rebuild.progress = progress;
                self.rebuild = Some(rebuild);
            }
            Ok(SplitWriteOutcome::Finished(None)) => {
                rebuild.progress.ready_to_finish = false;
                self.rebuild = Some(rebuild);
            }
            Ok(SplitWriteOutcome::Finished(Some(runtime))) => {
                self.published(rebuild, runtime).await
            }
            Ok(_) => {
                let _ = rebuild.reply.send(Err(unexpected()));
                self.finish_waiters(Err(unexpected()));
            }
            Err(error) => {
                self.storage_failed(&error);
                let _ = rebuild.reply.send(Err(error.clone()));
                self.finish_waiters(Err(error));
            }
        }
    }

    async fn published(&mut self, rebuild: Rebuild, runtime: RuntimeState) {
        self.snapshot = Some(rebuild.snapshot);
        self.key = rebuild.key;
        self.permit_epoch = rebuild.automatic.then_some(rebuild.epoch);
        let result = self.cycle().await;
        if let Err(error) = &result {
            self.storage_failed(error);
        }
        let _ = rebuild.reply.send(result.clone().map(|()| runtime));
        self.finish_waiters(result);
    }

    async fn quiesce(&mut self) -> Result<(), OpError> {
        self.permit_epoch = None;
        // At most two already-ready results can carry a current durable auth failure.
        // The writer still rejects expired or superseded results before any effect.
        let result = self.drain_ready().await;
        self.cancel_attempts();
        self.cancel_rebuild();
        self.next_wake = None;
        if let Err(error) = &result {
            self.storage_failed(error);
        }
        result
    }

    fn cancel_attempts(&mut self) {
        self.attempts.clear();
        self.active.clear();
    }
    fn cancel_rebuild(&mut self) {
        if let Some(rebuild) = self.rebuild.take() {
            let _ = rebuild.reply.send(Err(superseded()));
        }
        self.finish_waiters(Err(superseded()));
    }
    fn finish_waiters(&mut self, result: Result<(), OpError>) {
        for reply in self.deferred.drain(..) {
            let _ = reply.send(result.clone());
        }
    }
    fn storage_failed(&mut self, _: &OpError) {
        self.permit_epoch = None;
        self.storage_failed = true;
        self.cancel_attempts();
        self.next_wake = None;
        self.status
            .send_modify(|status| status.pause_reason = Some(SplitPauseReason::StorageFailed));
    }

    // The singleton is independent of provider dispatch and costs one indexed lookup.
    async fn refresh_undo_wake(&mut self) {
        match read(self.db.clone(), repository::bulk_undo_deadline).await {
            Ok(deadline) => self.undo_wake = deadline,
            Err(error) => self.defer_undo_wake(&error),
        }
    }

    fn defer_undo_wake(&mut self, error: &OpError) {
        tracing::warn!(class=?error.class, "bulk Teach undo cleanup deferred");
        self.undo_wake = (error.class == crate::error::ErrorClass::Transient)
            .then(|| self.clock.now().saturating_add(30));
    }

    async fn cycle(&mut self) -> Result<(), OpError> {
        self.drain_ready().await?;
        let now = self.clock.now();
        let (state, personal, learning) = read(self.db.clone(), move |conn| {
            let state = repository::dispatch_status(conn, now)?;
            let page = if state.runtime.enabled && state.runtime.ready {
                repository::personal_review::next_page(conn, state.runtime.generation)?
            } else {
                None
            };
            let learning =
                state.runtime.enabled && state.runtime.ready && repository::reward::has_work(conn)?;
            Ok((state, page, learning))
        })
        .await?;
        if learning {
            let _ = self.reward_wake.try_send(());
        }
        if let Some(page) = personal {
            self.write(SplitWrite::ApplyPersonalReview {
                page: Box::new(page),
            })
            .await?;
            self.cycle_requested = true;
        }
        if self.allowed(&state)
            && state.provider_retry_after.is_none()
            && state
                .recovery
                .as_ref()
                .is_none_or(|wait| wait.deadline <= now)
            && !state.runtime.daily_limit_reached(state.requests_started)
        {
            self.fill_slots(&state).await?;
        }
        self.drain_ready().await?;
        self.publish_status().await
    }

    fn allowed(&self, state: &DispatchStatus) -> bool {
        self.permit_epoch == Some(self.epoch.load(Ordering::SeqCst))
            && state.runtime.enabled
            && state.runtime.ready
            && state.pause.is_none()
            && self.key.is_some()
            && self.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot.revision == state.runtime.revision
                    && snapshot.enabled
                    && snapshot
                        .setup
                        .as_ref()
                        .is_some_and(|setup| setup.setup_version == 1 && setup.consent_version == 1)
            })
    }

    async fn fill_slots(&mut self, state: &DispatchStatus) -> Result<(), OpError> {
        let Some(snapshot) = self.snapshot.clone() else {
            return Ok(());
        };
        let mut accounts = snapshot.consented_accounts.clone();
        accounts.sort_unstable();
        accounts.dedup();
        if accounts.is_empty() {
            return Ok(());
        }
        let visits = accounts.len().saturating_mul(CONCURRENCY).min(ACCOUNT_PAGE);
        for _ in 0..visits {
            if self.attempts.len() >= CONCURRENCY || !self.allowed(state) {
                break;
            }
            self.account_cursor %= accounts.len();
            let account = accounts[self.account_cursor];
            self.account_cursor = (self.account_cursor + 1) % accounts.len();
            let now = self.clock.now();
            let candidates = read(self.db.clone(), move |conn| {
                repository::due_threads_for_account(conn, account, now, CONCURRENCY + 1)
            })
            .await?;
            let Some(thread) = candidates
                .into_iter()
                .find(|thread| !self.active.contains(&thread.thread_id))
            else {
                continue;
            };
            if !self.prepare_attempt(thread, &snapshot, state).await? {
                break;
            }
        }
        Ok(())
    }

    async fn prepare_attempt(
        &mut self,
        thread: super::ThreadRef,
        snapshot: &SplitSnapshot,
        state: &DispatchStatus,
    ) -> Result<bool, OpError> {
        let Some(input) = self.prepare_input(thread, state.runtime.generation).await? else {
            return Ok(true);
        };
        let pending =
            pending_definitions(self.db.clone(), input.thread.thread_id, snapshot.clone()).await?;
        if pending.is_empty() {
            return Ok(true);
        }
        let request = match evaluation_request(&input.canonical, &pending, &snapshot.model) {
            Ok(request) => request,
            Err(_) => {
                self.preparation_failed(
                    input.thread,
                    input.expected_dirty_revision,
                    state.runtime.generation,
                )
                .await?;
                return Ok(true);
            }
        };
        match self
            .write(SplitWrite::Claim {
                input: Box::new(input),
                request: Box::new(request),
            })
            .await
        {
            Ok(SplitWriteOutcome::Claimed(Some(claim))) => self.admit(*claim, &state.utc_day).await,
            Ok(SplitWriteOutcome::Claimed(None)) => Ok(true),
            Err(error) if obsolete(&error) => Ok(true),
            Err(error) => Err(error),
            Ok(_) => Err(unexpected()),
        }
    }

    async fn prepare_input(
        &mut self,
        thread: super::ThreadRef,
        generation: super::RuntimeGeneration,
    ) -> Result<Option<PreparedInput>, OpError> {
        let raw = match read(self.db.clone(), move |conn| {
            repository::raw_conversation(conn, &thread)
        })
        .await
        {
            Ok(raw) => raw,
            Err(error) if obsolete(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        let canonical = match super::canonical_input(&raw) {
            Ok(input) => input,
            Err(_) => {
                self.preparation_failed(raw.thread, raw.dirty_revision, generation)
                    .await?;
                return Ok(None);
            }
        };
        let input = PreparedInput {
            thread: raw.thread,
            expected_dirty_revision: raw.dirty_revision,
            canonical,
            anchor: raw.anchor,
        };
        match self
            .write(SplitWrite::Prepare {
                input: Box::new(input.clone()),
            })
            .await
        {
            Ok(SplitWriteOutcome::Prepared(true)) => Ok(Some(input)),
            Ok(SplitWriteOutcome::Prepared(false)) => Ok(None),
            Err(error) if obsolete(&error) => Ok(None),
            Err(error) => Err(error),
            Ok(_) => Err(unexpected()),
        }
    }

    async fn preparation_failed(
        &mut self,
        thread: super::ThreadRef,
        dirty_revision: i64,
        generation: super::RuntimeGeneration,
    ) -> Result<(), OpError> {
        self.write(SplitWrite::PreparationFailed {
            thread,
            dirty_revision,
            generation,
        })
        .await
        .map(|_| ())
    }

    async fn write(&mut self, command: SplitWrite) -> Result<SplitWriteOutcome, OpError> {
        self.writer.split_at(command, self.clock.now()).await
    }

    async fn admit(&mut self, claim: ClaimedEvaluation, utc_day: &str) -> Result<bool, OpError> {
        let reserved = match self
            .write(SplitWrite::ReserveRequest {
                lease: claim.lease.clone(),
                utc_day: utc_day.into(),
            })
            .await
        {
            Ok(reserved) => reserved,
            Err(error) if obsolete(&error) => return Ok(true),
            Err(error) => return Err(error),
        };
        match reserved {
            SplitWriteOutcome::Reservation(
                RequestReservation::BudgetPaused { .. }
                | RequestReservation::ProviderDeferred { .. },
            ) => {
                return Ok(false);
            }
            SplitWriteOutcome::Reservation(RequestReservation::Reserved(_)) => {}
            _ => return Err(unexpected()),
        }
        self.start(claim).await
    }

    async fn start(&mut self, claim: ClaimedEvaluation) -> Result<bool, OpError> {
        #[cfg(test)]
        self.admission.wait().await;
        let lease = claim.lease.clone();
        let now = self.clock.now();
        let current = read(self.db.clone(), move |conn| {
            repository::lease_is_current(conn, &lease, now)
        })
        .await?;
        let Some(epoch) = self.permit_epoch else {
            return Ok(false);
        };
        if !current || epoch != self.epoch.load(Ordering::SeqCst) {
            return Ok(false);
        }
        let Some(key) = self.key.clone() else {
            return Ok(false);
        };
        let evaluator = self.evaluator.clone();
        let gate = self.epoch.clone();
        self.active.insert(claim.lease.thread.thread_id);
        let attempt = async move {
            let result = if gate.load(Ordering::SeqCst) == epoch {
                Some(evaluator.evaluate(&claim.request, &key).await)
            } else {
                None
            };
            (claim, result)
        }
        .boxed();
        self.first_poll(attempt).await?;
        Ok(true)
    }

    async fn first_poll(
        &mut self,
        mut attempt: BoxFuture<'static, AttemptResult>,
    ) -> Result<(), OpError> {
        // Do not yield between admission and this poll to prepare another conversation.
        match attempt.as_mut().now_or_never() {
            Some(result) => self.completed(result).await,
            None => {
                self.attempts.push(attempt);
                Ok(())
            }
        }
    }

    async fn drain_ready(&mut self) -> Result<(), OpError> {
        for _ in 0..CONCURRENCY {
            match self.attempts.next().now_or_never() {
                Some(Some(result)) => self.completed(result).await?,
                Some(None) | None => break,
            }
        }
        Ok(())
    }

    async fn completed(&mut self, (claim, result): AttemptResult) -> Result<(), OpError> {
        self.active.remove(&claim.lease.thread.thread_id);
        let Some(result) = result else {
            return Ok(());
        };
        let now = self.clock.now();
        let (command, global) = match result {
            Ok(batch) => (
                SplitWrite::Complete {
                    lease: claim.lease,
                    batch,
                },
                false,
            ),
            Err(error) => {
                let kind = failure_kind(error.kind);
                let retry_at = retry_at(self.clock.as_ref(), claim.attempt, error, now);
                (
                    SplitWrite::Fail {
                        lease: claim.lease,
                        kind,
                        retry_at,
                    },
                    matches!(kind, FailureKind::AuthFailed | FailureKind::ModelMismatch),
                )
            }
        };
        let applied = self.write(command).await?;
        if global && matches!(applied, SplitWriteOutcome::Applied(true)) {
            self.cancel_attempts();
        }
        Ok(())
    }

    async fn publish_status(&mut self) -> Result<(), OpError> {
        let now = self.clock.now();
        let (state, undo) = read(self.db.clone(), move |conn| {
            Ok((
                repository::dispatch_status(conn, now)?,
                repository::bulk_undo_deadline(conn),
            ))
        })
        .await?;
        match undo {
            Ok(deadline) => self.undo_wake = deadline,
            Err(error) => self.defer_undo_wake(&OpError::from(error)),
        }
        // A read-only wake can succeed while dispatch is still fenced after a failure.
        if self.permit_epoch == Some(self.epoch.load(Ordering::SeqCst)) {
            self.storage_failed = false;
        }
        let pause_reason = if self.storage_failed {
            Some(SplitPauseReason::StorageFailed)
        } else {
            self.pause_reason(&state)
        };
        self.next_wake = if self.allowed(&state) {
            Some(
                if state.runtime.daily_limit_reached(state.requests_started) {
                    state.budget_reset_at
                } else {
                    state
                        .next_wake_at
                        .unwrap_or(now.saturating_add(60))
                        .max(now.saturating_add(1))
                },
            )
        } else {
            None
        };
        let next_retry_at = state.public_retry_at();
        self.status.send_replace(SplitServiceStatus {
            pause_reason,
            model: state.runtime.model,
            pending_count: state.pending,
            error_count: state.errors,
            requests_started_today: state.requests_started,
            daily_request_limit: state.runtime.daily_request_limit,
            next_retry_at,
            budget_reset_at: state.budget_reset_at,
        });
        Ok(())
    }

    fn pause_reason(&self, state: &DispatchStatus) -> Option<SplitPauseReason> {
        if let Some(pause) = state.pause {
            return Some(match pause {
                DispatchPause::AuthFailed => SplitPauseReason::AuthFailed,
                DispatchPause::ModelMismatch => SplitPauseReason::UnsupportedModel,
            });
        }
        if !state.runtime.enabled {
            return None;
        }
        if self.rebuild.is_some()
            || self
                .snapshot
                .as_ref()
                .is_none_or(|snapshot| snapshot.revision != state.runtime.revision)
        {
            return Some(SplitPauseReason::ReconcilePending);
        }
        if let Some(reason) = self.snapshot.as_ref().and_then(activation_pause) {
            return Some(reason);
        }
        if !state.runtime.ready {
            return Some(SplitPauseReason::ReconcilePending);
        }
        if self.key.is_none() {
            return Some(SplitPauseReason::CredentialUnavailable);
        }
        if state.runtime.daily_limit_reached(state.requests_started) {
            return Some(SplitPauseReason::BudgetPaused);
        }
        if state.provider_retry_after.is_some() {
            return Some(SplitPauseReason::RateLimited);
        }
        if state.recovery.is_some() {
            return Some(SplitPauseReason::ProviderUnavailable);
        }
        None
    }
}
