//! One daemon-owned scheduler. All mutation crosses the existing writer; HTTP futures
//! belong to this actor and are dropped before a close/shutdown acknowledgement.

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use super::jev::JevError;
use super::{ClaimedEvaluation, SplitSnapshot, SplitViewRevision, ValidatedBatch};
use crate::auth::jev_key::JevApiKey;
use crate::ops::OpError;
use crate::ops::splits::{SplitLearnedNotice, SplitPauseReason, SplitServiceStatus};
use crate::store::splits::{
    self as repository, DispatchPause, DispatchStatus, ReconcileProgress, RuntimeState, SplitWrite,
    SplitWriteOutcome,
};
use crate::sync::writer::WriterHandle;

mod choices;
mod dispatch;
mod gate;
mod hints;
mod learned;
#[path = "reward_worker.rs"]
mod reward_worker;
#[path = "service_support.rs"]
mod support;
use choices::{Choices, Known};
use gate::{Epoch, Recall, answer_or_stop};
use learned::Reported;
pub(crate) use reward_worker::TrainingProgress;
use support::{
    Command, ReconcileStart, activation_pause, empty_status, read, stopped, superseded, unexpected,
};
pub use support::{
    ReconcileWork, ServiceClock, SplitEvaluator, SplitService, SplitServiceTask, SystemClock,
};

const CONCURRENCY: usize = 2;
const COMMANDS: usize = 32;
/// Reports that wait while the daemon is busy.
const REPORTS: usize = 32;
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
    let (progress, training) = watch::channel(TrainingProgress::default());
    let worker = commands.clone();
    let (reward_wake, reward_task) =
        reward_worker::spawn(db.clone(), writer.clone(), clock.clone(), progress, worker);
    let (learned, _) = broadcast::channel(REPORTS);
    let (withdrawn, proof) = watch::channel(0);
    let service = SplitService::new(commands, observer, training.clone(), learned.clone(), proof);
    let channels = Channels {
        commands: receive,
        status,
        training,
        reward_wake,
        withdrawn,
        learned,
    };
    let actor = Actor::new(db, writer, evaluator, clock, &service, channels);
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

/// The ends of the channels that the actor holds.
struct Channels {
    commands: mpsc::Receiver<Command>,
    status: watch::Sender<SplitServiceStatus>,
    training: watch::Receiver<TrainingProgress>,
    reward_wake: mpsc::Sender<()>,
    withdrawn: watch::Sender<u64>,
    learned: broadcast::Sender<SplitLearnedNotice>,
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

/// What the store asks the actor to do in one cycle.
struct PendingWork {
    state: DispatchStatus,
    /// Choices whose lessons must change.
    choices: Choices,
    /// Undecided mail to compare with the recorded choices.
    personal: Option<repository::personal_review::PersonalReviewPage>,
    /// The clock of the recorded choices, when it moved since the last cycle.
    moved: Option<i64>,
    /// Choices that no training run has read yet.
    learning: bool,
    /// What the windows do not know yet.
    learned: Option<SplitLearnedNotice>,
}

impl PendingWork {
    fn none(state: DispatchStatus, choices: Choices) -> Self {
        Self {
            state,
            choices,
            personal: None,
            moved: None,
            learning: false,
            learned: None,
        }
    }
}

/// Read the pending work. `None` before the first index: there is no work then, and nothing
/// failed.
async fn pending_work(
    db: PathBuf,
    now: i64,
    settled: Option<i64>,
    known: Option<Known>,
) -> Result<Option<PendingWork>, OpError> {
    read(db, move |conn| look_for_work(conn, now, settled, known)).await
}

/// Every statement reads the same state of the store. A training that ends writes its model and
/// asks for a look at the Inbox, and only a part of that looks like finished work.
fn look_for_work(
    conn: &rusqlite::Connection,
    now: i64,
    settled: Option<i64>,
    known: Option<Known>,
) -> Result<Option<PendingWork>, repository::SplitStoreError> {
    repository::snapshot_read(conn, |conn| {
        let state = match repository::dispatch_status(conn, now) {
            Err(repository::SplitStoreError::NotReady) => return Ok(None),
            state => state?,
        };
        let on = state.runtime.enabled && state.runtime.ready;
        let choices = match known {
            Some(known) if on => known.look(conn, &state.runtime)?,
            _ => Choices::Unknown,
        };
        // The look at the Inbox and the settle step need each lesson, so they wait for the last
        // page of the choices. The training needs none: the last look of a cycle asks for it.
        if !on || matches!(choices, Choices::Wait(_) | Choices::Later) {
            let last = matches!(choices, Choices::Later);
            return Ok(Some(PendingWork {
                learning: last && repository::reward::has_work(conn)?,
                ..PendingWork::none(state, choices)
            }));
        }
        let lessons = repository::personal_review::lesson_clock(conn)?;
        let personal = repository::personal_review::next_page(conn, state.runtime.generation)?;
        let learning = repository::reward::has_work(conn)?;
        let learned = match known {
            Some(known) if personal.is_none() => known.report(conn, &state.runtime, learning)?,
            _ => None,
        };
        Ok(Some(PendingWork {
            state,
            choices,
            personal,
            moved: (settled != Some(lessons)).then_some(lessons),
            learning,
            learned,
        }))
    })
}

struct Actor {
    db: PathBuf,
    writer: WriterHandle,
    reward_wake: mpsc::Sender<()>,
    training: watch::Receiver<TrainingProgress>,
    evaluator: Arc<dyn SplitEvaluator>,
    clock: Arc<dyn ServiceClock>,
    commands: mpsc::Receiver<Command>,
    status: watch::Sender<SplitServiceStatus>,
    /// Keeps the sender of `closing` alive, so a change is the only news there.
    epoch: Arc<Epoch>,
    closing: watch::Receiver<u64>,
    /// The newest epoch for which no older request is open.
    withdrawn: watch::Sender<u64>,
    recall: Arc<Recall>,
    permit_epoch: Option<u64>,
    storage_failed: bool,
    snapshot: Option<SplitSnapshot>,
    key: Option<JevApiKey>,
    rebuild: Option<Rebuild>,
    deferred: Vec<Reply<()>>,
    attempts: FuturesUnordered<BoxFuture<'static, AttemptResult>>,
    /// Answers that were ready when the gate closed.
    ready: Vec<AttemptResult>,
    active: HashSet<i64>,
    account_cursor: usize,
    next_wake: Option<i64>,
    undo_wake: Option<i64>,
    cycle_requested: bool,
    /// The lesson clock of the last check for withdrawn local decisions.
    settled_lessons: Option<i64>,
    /// The state of the last look that found no step to do for hints.
    settled_hints: Option<SplitViewRevision>,
    /// The state in which each choice had its lesson.
    settled_choices: Option<repository::choices::Stamp>,
    learned: broadcast::Sender<SplitLearnedNotice>,
    /// What the windows know. `None` before the first settings.
    reported: Option<Reported>,
    #[cfg(test)]
    admission: Arc<support::AdmissionLatch>,
    #[cfg(test)]
    pass: Arc<support::AdmissionLatch>,
    #[cfg(test)]
    index: Arc<support::AdmissionLatch>,
}

impl Actor {
    fn new(
        db: PathBuf,
        writer: WriterHandle,
        evaluator: Arc<dyn SplitEvaluator>,
        clock: Arc<dyn ServiceClock>,
        service: &SplitService,
        channels: Channels,
    ) -> Self {
        Self {
            db,
            writer,
            reward_wake: channels.reward_wake,
            training: channels.training,
            evaluator,
            clock,
            commands: channels.commands,
            status: channels.status,
            closing: service.epoch.subscribe(),
            epoch: service.epoch.clone(),
            withdrawn: channels.withdrawn,
            recall: service.recall.clone(),
            permit_epoch: None,
            storage_failed: false,
            snapshot: None,
            key: None,
            rebuild: None,
            deferred: Vec::new(),
            attempts: FuturesUnordered::new(),
            ready: Vec::new(),
            active: HashSet::new(),
            account_cursor: 0,
            next_wake: None,
            undo_wake: None,
            cycle_requested: false,
            settled_lessons: None,
            settled_hints: None,
            settled_choices: None,
            learned: channels.learned,
            reported: None,
            #[cfg(test)]
            admission: service.admission.clone(),
            #[cfg(test)]
            pass: service.pass.clone(),
            #[cfg(test)]
            index: service.index.clone(),
        }
    }

    async fn run(mut self) {
        self.refresh_undo_wake().await;
        loop {
            if self.closing.has_changed().unwrap_or_default() {
                self.withdraw();
            }
            self.expire_due_undo().await;
            if let Ok(command) = self.commands.try_recv() {
                if self.command(command).await {
                    break;
                }
                continue;
            }
            if self
                .rebuild
                .as_ref()
                .is_some_and(|rebuild| rebuild.started || rebuild.epoch != self.epoch.current())
            {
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
                _ = self.closing.changed() => self.withdraw(),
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
        #[cfg(test)]
        self.hold_before(&command).await;
        match command {
            Command::Reconcile(start) => self.begin(*start).await,
            Command::Continue(epoch) => {
                if let Some(rebuild) = &mut self.rebuild
                    && rebuild.epoch == epoch
                    && epoch == self.epoch.current()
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
                if self.rebuild.is_some() || epoch != self.epoch.current() {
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
        if start.epoch != self.epoch.current() {
            start.reject(superseded());
            return;
        }
        if let Err(error) = self.quiesce().await {
            start.reject(error);
            return;
        }
        if start.epoch != self.epoch.current() {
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
        if rebuild.epoch != self.epoch.current() {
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
        self.begin_reports(&runtime);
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
        self.ready.clear();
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

    async fn expire_due_undo(&mut self) {
        if self
            .undo_wake
            .is_some_and(|deadline| deadline <= self.clock.now())
        {
            match self.write(SplitWrite::ExpireBulkTeachUndo).await {
                Ok(_) => self.refresh_undo_wake().await,
                Err(error) => self.defer_undo_wake(&error),
            }
        }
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

    /// The read borrows nothing of the actor, so the actor can move between threads.
    fn pending_work(
        &self,
        now: i64,
        pages: usize,
    ) -> impl Future<Output = Result<Option<PendingWork>, OpError>> + use<> {
        let known = self.known_choices(pages);
        pending_work(self.db.clone(), now, self.settled_lessons, known)
    }

    async fn cycle(&mut self) -> Result<(), OpError> {
        self.drain_ready().await?;
        let now = self.clock.now();
        let Some(PendingWork {
            state,
            personal,
            moved,
            learning,
            learned,
            ..
        }) = self.teach_choices(now).await?
        else {
            return Ok(());
        };
        if learning {
            let _ = self.reward_wake.try_send(());
        }
        if let Some(notice) = learned {
            self.report(notice);
        }
        if let Some(page) = personal {
            self.look_at_the_inbox(page, state.runtime.generation)
                .await?;
        }
        if let Some(lessons) = moved {
            self.write(SplitWrite::SettleLocalDecisions).await?;
            self.settled_lessons = Some(lessons);
        }
        self.look_at_hints(&state).await?;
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
        self.permit_epoch == Some(self.epoch.current())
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
                        .is_some_and(|setup| setup.setup_version == 1)
            })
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
        if self.permit_epoch == Some(self.epoch.current()) {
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
        let next_retry_at = state.client_retry_at();
        self.status.send_replace(SplitServiceStatus {
            pause_reason,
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
