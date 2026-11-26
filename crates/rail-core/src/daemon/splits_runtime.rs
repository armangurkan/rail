//! Daemon ownership of the split actor, configuration gate and content-free notices.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::task::JoinHandle;

use super::context::DaemonContext;
use super::registry::Caller;
use crate::auth::jev_key::{JevApiKey, open_jev_key_store};
use crate::config::{self, Config};
use crate::ops::daemon::SplitTrainingStatus;
use crate::ops::splits::{
    SplitApplyState, SplitChangedNotice, SplitFeatureState, SplitPauseReason, SplitServiceStatus,
    SplitStatusNotice, SplitTrainingNotice,
};
use crate::ops::{ErrorCode, OpError, op};
use crate::splits::service::{
    ReconcileWork, ServiceClock, SplitEvaluator, SplitService, SplitServiceTask, TrainingProgress,
    spawn_service,
};
use crate::splits::{ConfigRevision, SplitAccount, SplitSnapshot, normalize_sender};
use crate::store::Store;
use crate::store::splits::{
    self as repository, DispatchPause, DispatchStatus, SplitWrite, SplitWriteOutcome,
};
use crate::sync::writer::WriterHandle;

#[cfg(test)]
#[path = "split_storage_status_tests.rs"]
mod storage_status_tests;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Running {
    writer: WriterHandle,
    service: SplitService,
    task: SplitServiceTask,
    observer: JoinHandle<()>,
    revision: Option<ConfigRevision>,
    ready: bool,
    rebuild: Option<JoinHandle<()>>,
}

struct Prepared {
    service: SplitService,
    snapshot: SplitSnapshot,
    key: Option<JevApiKey>,
    pause: Option<SplitPauseReason>,
    epoch: u64,
}

pub(crate) struct SplitRuntime {
    pub(crate) editing: tokio::sync::Mutex<()>,
    teaching: tokio::sync::Mutex<()>,
    running: tokio::sync::Mutex<Option<Running>>,
    evaluator: Arc<dyn SplitEvaluator>,
    clock: Arc<dyn ServiceClock>,
    pause: Mutex<Option<SplitPauseReason>>,
    training: Mutex<Option<tokio::sync::watch::Receiver<TrainingProgress>>>,
    subscribers: Mutex<Vec<Caller>>,
    background: Mutex<Option<JoinHandle<()>>>,
    stopping: AtomicBool,
    control_epoch: AtomicU64,
    #[cfg(test)]
    pub(super) before_rebuild_scan: super::context::SaveGate,
    #[cfg(test)]
    pub(super) before_teach_write: super::context::SaveGate,
    #[cfg(test)]
    pub(super) before_bulk_read_return: super::context::SaveGate,
}

impl SplitRuntime {
    pub(crate) fn new(evaluator: Arc<dyn SplitEvaluator>, clock: Arc<dyn ServiceClock>) -> Self {
        Self {
            editing: tokio::sync::Mutex::new(()),
            teaching: tokio::sync::Mutex::new(()),
            running: tokio::sync::Mutex::new(None),
            evaluator,
            clock,
            pause: Mutex::new(None),
            training: Mutex::new(None),
            subscribers: Mutex::new(Vec::new()),
            background: Mutex::new(None),
            stopping: AtomicBool::new(false),
            control_epoch: AtomicU64::new(0),
            #[cfg(test)]
            before_rebuild_scan: super::context::SaveGate::default(),
            #[cfg(test)]
            before_teach_write: super::context::SaveGate::default(),
            #[cfg(test)]
            before_bulk_read_return: super::context::SaveGate::default(),
        }
    }

    pub(crate) fn now(&self) -> i64 {
        self.clock.now()
    }

    pub(super) fn control_epoch(&self) -> u64 {
        self.control_epoch.load(Ordering::SeqCst)
    }

    pub(crate) fn last_training(&self) -> Option<SplitTrainingStatus> {
        lock(&self.training)
            .as_ref()?
            .borrow()
            .last_published
            .clone()
    }

    pub(crate) async fn pause_reason(&self) -> Option<SplitPauseReason> {
        let running = self.running.lock().await;
        (*lock(&self.pause)).or_else(|| {
            running
                .as_ref()?
                .service
                .subscribe_status()
                .borrow()
                .pause_reason
                .filter(|reason| *reason == SplitPauseReason::StorageFailed)
        })
    }

    pub(crate) fn subscribe(&self, caller: &Caller) {
        let mut clients = lock(&self.subscribers);
        clients.retain(Caller::is_open);
        if !clients.iter().any(|client| client.same_connection(caller)) {
            clients.push(caller.clone());
        }
        // A fresh list also repairs a lost watch or a client that joined during a fit.
        caller.notify(op::names::SPLIT_TRAINING, &self.training_notice());
    }

    fn training_notice(&self) -> SplitTrainingNotice {
        SplitTrainingNotice {
            active: lock(&self.training)
                .as_ref()
                .is_some_and(|state| state.borrow().active),
        }
    }

    fn publish_training(&self) {
        let mut clients = lock(&self.subscribers);
        clients.retain(Caller::is_open);
        let notice = self.training_notice();
        for client in clients.iter() {
            client.notify(op::names::SPLIT_TRAINING, &notice);
        }
    }

    /// Called by the existing config tick, with one owned task at a time.
    pub(crate) fn tick(ctx: &Arc<DaemonContext>) {
        if ctx.splits.stopping.load(Ordering::SeqCst) {
            return;
        }
        let mut task = lock(&ctx.splits.background);
        if task.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        let weak = Arc::downgrade(ctx);
        *task = Some(tokio::spawn(async move {
            if let Some(ctx) = weak.upgrade() {
                // Automatic startup must not create a mail store during account
                // onboarding. Explicit split operations still initialize normally.
                let cold =
                    !ctx.paths.db_file().exists() && ctx.splits.running.lock().await.is_none();
                let defer = cold
                    && read_config(&ctx)
                        .await
                        .is_ok_and(|(config, _)| config.accounts.is_empty());
                if !defer {
                    let _ = ctx.splits.reconcile(&ctx).await;
                }
                super::handlers::splits_setup::cleanup(&ctx).await;
            }
        }));
    }

    pub(crate) async fn reconcile(self: &Arc<Self>, ctx: &DaemonContext) -> Result<(), OpError> {
        let Some(prepared) = self.prepare(ctx).await? else {
            return Ok(());
        };
        let _edit = self.editing.lock().await;
        self.begin(ctx, prepared).await
    }

    pub(crate) async fn close_gate(&self) -> Result<(), OpError> {
        self.fence(true).await.map(|_| ())
    }

    /// A closed or superseded actor has no current local editing session. A live
    /// rebuild may serve one conversation before its background scan publishes.
    pub(crate) async fn teach_permit(
        &self,
        revision: &ConfigRevision,
    ) -> Result<tokio::sync::MutexGuard<'_, ()>, OpError> {
        let permit = self.teaching.lock().await;
        let running = self.running.lock().await;
        let open = !self.stopping.load(Ordering::SeqCst)
            && running.as_ref().is_some_and(|active| {
                active.revision.as_ref() == Some(revision)
                    && (active.ready
                        || active
                            .rebuild
                            .as_ref()
                            .is_some_and(|task| !task.is_finished()))
            });
        if open {
            Ok(permit)
        } else {
            Err(repository::SplitStoreError::NotReady.into())
        }
    }

    pub(super) async fn fence(&self, invalidate_snapshot: bool) -> Result<u64, OpError> {
        // Already admitted corrections finish before the actor suspends. Ordinary
        // keypresses, publication and scan pages never wait on this lock.
        let _teaching = self.teaching.lock().await;
        let epoch = self.control_epoch.fetch_add(1, Ordering::SeqCst) + 1;
        let handles = self.running.lock().await.as_mut().map(|active| {
            if invalidate_snapshot {
                active.revision = None;
            }
            active.ready = false;
            (active.service.clone(), active.rebuild.take())
        });
        if let Some((service, rebuild)) = handles {
            let result = service.close_gate().await;
            if let Some(task) = rebuild {
                task.abort();
                let _ = task.await;
            }
            result?;
        }
        Ok(epoch)
    }

    async fn prepare(self: &Arc<Self>, ctx: &DaemonContext) -> Result<Option<Prepared>, OpError> {
        if self.stopping.load(Ordering::SeqCst) {
            return Err(OpError::internal("split service is stopping"));
        }
        let epoch = self.control_epoch.load(Ordering::SeqCst);
        let (config, revision) = match read_config(ctx).await {
            Ok(config) => config,
            Err(error) => {
                *lock(&self.pause) = Some(SplitPauseReason::InvalidConfig);
                self.close_gate().await?;
                ctx.sync
                    .writer(ctx)
                    .await?
                    .split_at(SplitWrite::SuspendProjection, self.now())
                    .await?;
                self.publish(ctx.paths.db_file()).await;
                return Err(error);
            }
        };
        let (writer, service, current) = self.handles(ctx).await?;
        if current.as_ref() == Some(&revision) {
            return Ok(None);
        }
        let snapshot = snapshot(&writer, &config, revision).await?;
        let (key, pause) = load_key(ctx, &config).await;
        Ok(Some(Prepared {
            service,
            snapshot,
            key,
            pause,
            epoch,
        }))
    }

    async fn handles(
        self: &Arc<Self>,
        ctx: &DaemonContext,
    ) -> Result<(WriterHandle, SplitService, Option<ConfigRevision>), OpError> {
        let mut slot = self.running.lock().await;
        if self.stopping.load(Ordering::SeqCst) {
            return Err(OpError::internal("split service is stopping"));
        }
        if slot
            .as_ref()
            .is_some_and(|active| active.writer.is_closed())
            && let Some(old) = slot.take()
        {
            old.observer.abort();
            if let Some(task) = old.rebuild {
                task.abort();
            }
            let _ = old.task.shutdown().await;
        }
        if slot.is_none() {
            *slot = Some(self.start(ctx).await?);
        }
        let active = slot
            .as_mut()
            .ok_or_else(|| OpError::internal("split actor is unavailable"))?;
        Ok((
            active.writer.clone(),
            active.service.clone(),
            active.revision.clone(),
        ))
    }

    async fn needs_reconcile(
        &self,
        ctx: &DaemonContext,
        prepared: &Prepared,
    ) -> Result<bool, OpError> {
        let (_, latest) = read_config(ctx).await?;
        if latest != prepared.snapshot.revision {
            return Err(superseded());
        }
        if self
            .running
            .lock()
            .await
            .as_ref()
            .is_some_and(|active| active.revision.as_ref() == Some(&prepared.snapshot.revision))
        {
            return Ok(false);
        }
        if self.control_epoch.load(Ordering::SeqCst) != prepared.epoch {
            return Err(superseded());
        }
        Ok(true)
    }

    async fn begin(
        self: &Arc<Self>,
        ctx: &DaemonContext,
        prepared: Prepared,
    ) -> Result<(), OpError> {
        if !self.needs_reconcile(ctx, &prepared).await? {
            return Ok(());
        }
        let revision = prepared.snapshot.revision.clone();
        let epoch = self.control_epoch.fetch_add(1, Ordering::SeqCst) + 1;
        prepared.service.close_gate().await?;
        let work = prepared
            .service
            .start_reconcile_paused(prepared.snapshot, prepared.key)
            .await?;
        if self.control_epoch.load(Ordering::SeqCst) != epoch {
            prepared.service.close_gate().await?;
            return Err(superseded());
        }
        *lock(&self.pause) = prepared.pause;
        let runtime = self.clone();
        let paths = ctx.paths.clone();
        let target = revision.clone();
        let task = tokio::spawn(async move {
            runtime
                .finish(paths, prepared.service, work, target, epoch)
                .await;
        });
        if let Some(active) = self.running.lock().await.as_mut() {
            if let Some(previous) = active.rebuild.replace(task) {
                previous.abort();
            }
            active.revision = Some(revision);
            active.ready = false;
        }
        self.publish(ctx.paths.db_file()).await;
        Ok(())
    }

    async fn finish(
        self: Arc<Self>,
        paths: crate::paths::Paths,
        service: SplitService,
        work: ReconcileWork,
        revision: ConfigRevision,
        epoch: u64,
    ) {
        let admission = work.admission_epoch();
        #[cfg(test)]
        self.before_rebuild_scan.pass().await;
        let completed = work.finish().await;
        let _edit = self.editing.lock().await;
        if self.control_epoch.load(Ordering::SeqCst) != epoch
            || self.stopping.load(Ordering::SeqCst)
        {
            return;
        }
        let path = paths.config_file();
        let current = tokio::task::spawn_blocking(move || {
            config::load_text_or_empty(&path)
                .map(|(text, _)| ConfigRevision::from_bytes(text.as_bytes()))
        })
        .await;
        let valid = matches!(current, Ok(Ok(ref current)) if current == &revision);
        let applied =
            completed.is_ok() && valid && service.resume_reconcile(admission).await.is_ok();
        if self.control_epoch.load(Ordering::SeqCst) != epoch {
            return;
        }
        if !applied {
            let _ = service.close_gate().await;
            if let Some(active) = self.running.lock().await.as_mut() {
                active.revision = None;
            }
        } else if let Some(active) = self.running.lock().await.as_mut() {
            active.ready = true;
        }
        self.publish(paths.db_file()).await;
    }

    async fn start(self: &Arc<Self>, ctx: &DaemonContext) -> Result<Running, OpError> {
        let writer = ctx.sync.writer(ctx).await?;
        let (service, task) = spawn_service(
            ctx.paths.db_file(),
            writer.clone(),
            self.evaluator.clone(),
            self.clock.clone(),
        );
        let mut commits = writer.subscribe_changes();
        let mut status = service.subscribe_status();
        let mut training = service.subscribe_training();
        *lock(&self.training) = Some(training.clone());
        self.publish_training();
        let notify = service.clone();
        let runtime = Arc::downgrade(self);
        let db = ctx.paths.db_file();
        let observer = tokio::spawn(async move {
            loop {
                tokio::select! {
                    result = training.changed() => {
                        if result.is_err() { break; }
                        let Some(runtime) = runtime.upgrade() else { break };
                        runtime.publish_training();
                        continue;
                    }
                    result = commits.changed() => {
                        if result.is_err() { break; }
                        notify.notify();
                    }
                    result = status.changed() => if result.is_err() { break; },
                }
                let Some(runtime) = runtime.upgrade() else {
                    break;
                };
                runtime.publish(db.clone()).await;
            }
        });
        Ok(Running {
            writer,
            service,
            task,
            observer,
            revision: None,
            ready: false,
            rebuild: None,
        })
    }

    pub(crate) async fn wake(&self) -> Result<(), OpError> {
        let service = self
            .running
            .lock()
            .await
            .as_ref()
            .filter(|active| active.ready)
            .map(|active| active.service.clone());
        if let Some(service) = service {
            service.wake().await?;
        }
        Ok(())
    }

    pub(crate) async fn publish(&self, db: std::path::PathBuf) {
        let now = self.now();
        let Ok(Ok(state)) = tokio::task::spawn_blocking(move || {
            let store = Store::open_reader(&db).map_err(OpError::from)?;
            repository::dispatch_status(store.conn(), now).map_err(OpError::from)
        })
        .await
        else {
            return;
        };
        let status = public_status(&state, self.pause_reason().await);
        let feature = feature_state(&state, &status);
        let mut clients = lock(&self.subscribers);
        clients.retain(Caller::is_open);
        for client in clients.iter() {
            client.notify(
                op::names::SPLIT_CHANGED,
                &SplitChangedNotice {
                    view_revision: state.runtime.view_revision,
                },
            );
            client.notify(
                op::names::SPLIT_STATUS,
                &SplitStatusNotice {
                    state: feature,
                    pending_count: status.pending_count,
                    error_count: status.error_count,
                    next_retry_at: status.next_retry_at,
                },
            );
        }
    }

    /// Only the deliberate setup/repair commit path invokes this authentication probe.
    pub(crate) async fn repair_current(
        self: &Arc<Self>,
        ctx: &DaemonContext,
        expected: &ConfigRevision,
    ) -> Result<SplitApplyState, OpError> {
        if self.reconcile(ctx).await.is_err() {
            return Ok(SplitApplyState::SavedPendingReconcile);
        }
        let service = self
            .running
            .lock()
            .await
            .as_ref()
            .map(|active| active.service.clone());
        if let Some(service) = service {
            service.wake().await?;
        }
        let (state, proof) = repair_state(ctx, self.now()).await?;
        if &proof.revision != expected {
            return Ok(SplitApplyState::SavedPendingReconcile);
        }
        if !state.runtime.enabled || state.pause.is_none() {
            return Ok(apply_state(&state, self.pause_reason().await));
        }
        self.verify_repair(ctx, proof).await
    }

    async fn verify_repair(
        self: &Arc<Self>,
        ctx: &DaemonContext,
        proof: repository::RepairContext,
    ) -> Result<SplitApplyState, OpError> {
        let (config, revision) = read_config(ctx).await?;
        if revision != proof.revision {
            return Ok(SplitApplyState::SavedPendingReconcile);
        }
        let (Some(key), _) = load_key(ctx, &config).await else {
            return Ok(SplitApplyState::RepairRequired);
        };
        // Closing admission for a probe does not make the unchanged snapshot obsolete.
        // Reads retain this revision; edits and shutdown still invalidate the epoch.
        let epoch = self.fence(false).await?;
        if ctx.split_verifier.verify(&key).await.is_err() {
            return Ok(SplitApplyState::RepairRequired);
        }
        let editing = self.editing.lock().await;
        if self.control_epoch.load(Ordering::SeqCst) != epoch
            || read_config(ctx)
                .await
                .map(|(_, revision)| revision)
                .ok()
                .as_ref()
                != Some(&proof.revision)
        {
            return Ok(SplitApplyState::SavedPendingReconcile);
        }
        let writer = ctx.sync.writer(ctx).await?;
        let repaired = writer
            .split_at(SplitWrite::RepairVerified { context: proof }, self.now())
            .await?;
        if !matches!(repaired, SplitWriteOutcome::Applied(true)) {
            return Ok(SplitApplyState::RepairRequired);
        }
        if self.control_epoch.load(Ordering::SeqCst) != epoch {
            return Ok(SplitApplyState::SavedPendingReconcile);
        }
        if let Some(active) = self.running.lock().await.as_mut() {
            active.revision = None;
        }
        drop(editing);
        let _ = self.reconcile(ctx).await;
        Ok(super::handlers::splits::mutation_state(ctx).await)
    }

    pub(crate) async fn stop_new(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        let _ = self.close_gate().await;
    }

    pub(crate) async fn shutdown(&self) {
        self.stop_new().await;
        let background = lock(&self.background).take();
        if let Some(task) = background {
            task.abort();
            let _ = task.await;
        }
        if let Some(active) = self.running.lock().await.take() {
            if let Some(task) = active.rebuild {
                task.abort();
                let _ = task.await;
            }
            active.observer.abort();
            let _ = active.observer.await;
            let _ = active.task.shutdown().await;
        }
    }
}

fn superseded() -> OpError {
    OpError::invalid_input("split configuration changed").with_detail("conflict")
}

async fn repair_state(
    ctx: &DaemonContext,
    now: i64,
) -> Result<(DispatchStatus, repository::RepairContext), OpError> {
    let db = ctx.paths.db_file();
    ctx.blocking(move || {
        let store = Store::open_reader(&db)?;
        let tx = store
            .conn()
            .unchecked_transaction()
            .map_err(crate::store::StoreError::from)?;
        Ok((
            repository::dispatch_status(&tx, now)?,
            repository::repair_context(&tx)?,
        ))
    })
    .await
}

pub(crate) async fn read_config(ctx: &DaemonContext) -> Result<(Config, ConfigRevision), OpError> {
    let path = ctx.paths.config_file();
    ctx.blocking(move || {
        let (text, config) = config::load_text_or_empty(&path).map_err(|_| {
            OpError::new(
                ErrorCode::Config,
                crate::error::ErrorClass::Permanent,
                "split configuration is invalid",
            )
            .with_detail("invalid_definition")
        })?;
        Ok((config, ConfigRevision::from_bytes(text.as_bytes())))
    })
    .await
}

async fn snapshot(
    writer: &WriterHandle,
    config: &Config,
    revision: ConfigRevision,
) -> Result<SplitSnapshot, OpError> {
    let mut ids = Vec::with_capacity(config.accounts.len());
    for page in config.accounts.chunks(100) {
        ids.extend(writer.sync_accounts(page.to_vec()).await?);
    }
    let consented_accounts = config
        .accounts
        .iter()
        .zip(&ids)
        .filter_map(|(account, id)| {
            let address = normalize_sender(&account.address).ok()?.address;
            config
                .split_inboxes
                .accounts
                .contains(&address)
                .then_some(*id)
        })
        .collect();
    Ok(SplitSnapshot {
        revision,
        enabled: config.split_inboxes.enabled,
        active_accounts: config
            .accounts
            .iter()
            .zip(ids)
            .map(|(account, account_id)| SplitAccount {
                account_id,
                address: account.address.to_ascii_lowercase(),
            })
            .collect(),
        consented_accounts,
        model: config.split_inboxes.model.clone(),
        daily_request_limit: config.split_inboxes.daily_request_limit,
        setup: config.split_inboxes.setup.clone(),
        definitions: config.split_inboxes.splits.clone(),
    })
}

async fn load_key(
    ctx: &DaemonContext,
    config: &Config,
) -> (Option<JevApiKey>, Option<SplitPauseReason>) {
    if !config.split_inboxes.enabled {
        return (None, None);
    }
    if let Err(reason) = config.split_inboxes.activation() {
        return (None, Some(reason));
    }
    let config = config.clone();
    let paths = ctx.paths.clone();
    let key = ctx
        .blocking(move || {
            let record = config
                .split_inboxes
                .setup
                .as_ref()
                .ok_or_else(|| OpError::internal("split setup missing"))?;
            open_jev_key_store(record.credential_backend, &config, &paths)
                .get(&record.credential_ref)
                .map_err(|_| OpError::invalid_input("split credential unavailable"))
        })
        .await;
    match key {
        Ok(Some(key)) => (Some(key), None),
        _ => (None, Some(SplitPauseReason::CredentialUnavailable)),
    }
}

pub(crate) fn public_status(
    state: &DispatchStatus,
    local_pause: Option<SplitPauseReason>,
) -> SplitServiceStatus {
    let pause_reason = local_pause.or(match state.pause {
        Some(DispatchPause::AuthFailed) => Some(SplitPauseReason::AuthFailed),
        Some(DispatchPause::ModelMismatch) => Some(SplitPauseReason::UnsupportedModel),
        None if !state.runtime.ready && state.runtime.enabled => {
            Some(SplitPauseReason::ReconcilePending)
        }
        None if state.runtime.daily_limit_reached(state.requests_started) => {
            Some(SplitPauseReason::BudgetPaused)
        }
        None if state.provider_retry_after.is_some() => Some(SplitPauseReason::RateLimited),
        None if state.recovery.is_some() => Some(SplitPauseReason::ProviderUnavailable),
        None => None,
    });
    SplitServiceStatus {
        pause_reason,
        model: state.runtime.model.clone(),
        pending_count: state.pending,
        error_count: state.errors,
        requests_started_today: state.requests_started,
        daily_request_limit: state.runtime.daily_request_limit,
        next_retry_at: state.public_retry_at(),
        budget_reset_at: state.budget_reset_at,
    }
}

pub(crate) fn feature_state(
    state: &DispatchStatus,
    status: &SplitServiceStatus,
) -> SplitFeatureState {
    if !state.runtime.enabled {
        SplitFeatureState::Disabled
    } else if status.pause_reason == Some(SplitPauseReason::SetupRequired) {
        SplitFeatureState::SetupRequired
    } else if status.pause_reason.is_some() {
        SplitFeatureState::Paused
    } else {
        SplitFeatureState::Ready
    }
}

pub(crate) fn apply_state(
    state: &DispatchStatus,
    pause: Option<SplitPauseReason>,
) -> SplitApplyState {
    if !state.runtime.enabled {
        if state.runtime.ready {
            SplitApplyState::Applied
        } else {
            SplitApplyState::SavedPendingReconcile
        }
    } else if pause == Some(SplitPauseReason::SetupRequired) {
        SplitApplyState::SetupRequired
    } else if pause == Some(SplitPauseReason::StorageFailed) {
        SplitApplyState::SavedPendingReconcile
    } else if pause.is_some() || state.pause.is_some() {
        SplitApplyState::RepairRequired
    } else if !state.runtime.ready {
        SplitApplyState::SavedPendingReconcile
    } else {
        SplitApplyState::Applied
    }
}
