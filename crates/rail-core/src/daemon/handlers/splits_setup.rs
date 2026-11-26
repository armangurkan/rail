//! Connection-owned setup transactions. Only a deliberate commit writes configuration.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use super::super::registry::{Call, Caller};
use super::super::splits_runtime::read_config;
use super::splits::config_error;
use crate::auth::jev_key::{
    JevApiKey, PendingJevKey, cleanup_key_if_unreferenced, open_jev_key_store,
};
use crate::config::Config;
use crate::config::lock::lock_config;
use crate::config::splits::{self, SetupSettings, SplitEdit};
use crate::daemon::DaemonContext;
use crate::ops::OpError;
use crate::ops::splits::{
    SplitApplyState, SplitAuthStatus, SplitCleanupWarning, SplitCleanupWarningCode,
    SplitCredentialState, SplitSetupBeginRequest, SplitSetupBeginResponse, SplitSetupCancelRequest,
    SplitSetupCancelResponse, SplitSetupCommitRequest, SplitSetupCommitResponse, SplitSetupMode,
    SplitSetupSettings, SplitSetupVerifyRequest, SplitSetupVerifyResponse,
};
use crate::splits::jev::JevErrorKind;
use crate::splits::{ConfigRevision, SetupSessionId, SplitAccount, SplitSetupRecord};
use crate::store::Store;

const MAX_SESSIONS: usize = 16;
const SESSION_LIFETIME: Duration = Duration::from_secs(15 * 60);

pub(crate) struct Sessions {
    rows: Mutex<HashMap<SetupSessionId, Session>>,
    stopping: watch::Sender<bool>,
    pending: watch::Sender<usize>,
}

impl Default for Sessions {
    fn default() -> Self {
        Self {
            rows: Mutex::default(),
            stopping: watch::Sender::new(false),
            pending: watch::Sender::new(0),
        }
    }
}

impl Sessions {
    /// Linearizes with new work under the registry lock; Saving remains irrevocable.
    pub(crate) fn stop_new(&self) {
        let mut rows = lock(&self.rows);
        self.stopping.send_replace(true);
        for session in rows.values_mut().filter(|session| !session.saving) {
            session.expires_at = Instant::now();
            session.changed.send_replace(session.nonce);
        }
    }

    /// Drain detached saves and credential IO before stopping the daemon's writer.
    pub(crate) async fn wait_saves(&self) {
        let mut pending = self.pending.subscribe();
        let _ = pending.wait_for(|count| *count == 0).await;
    }

    fn accepting(&self) -> Result<(), OpError> {
        if *self.stopping.borrow() {
            Err(expired())
        } else {
            Ok(())
        }
    }
}

/// The task owns this guard even when the requesting connection drops its join handle.
struct Work {
    sessions: Arc<Sessions>,
    saving: Option<SetupSessionId>,
}

impl Drop for Work {
    fn drop(&mut self) {
        if let Some(id) = self.saving {
            lock(&self.sessions.rows).remove(&id);
        }
        self.sessions.pending.send_modify(|count| *count -= 1);
    }
}

struct Session {
    caller: Caller,
    expires_at: Instant,
    revision: ConfigRevision,
    mode: SplitSetupMode,
    nonce: u64,
    saving: bool,
    ready: bool,
    credential: Option<Credential>,
    changed: watch::Sender<u64>,
}

#[derive(Clone)]
enum Credential {
    Staged(Arc<PendingJevKey>),
    Reused(SplitSetupRecord),
}

struct Probe {
    nonce: u64,
    revision: ConfigRevision,
    mode: SplitSetupMode,
    expires_at: Instant,
    changed: watch::Receiver<u64>,
    previous: Option<Credential>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn unavailable() -> OpError {
    OpError::invalid_input("split credential is unavailable").with_detail("credential_unavailable")
}

fn expired() -> OpError {
    OpError::not_found("split setup session is unavailable").with_detail("not_found")
}

fn conflict() -> OpError {
    OpError::invalid_input("split configuration changed; reload before saving")
        .with_detail("conflict")
}

fn storage_failed() -> OpError {
    OpError::internal("split setup storage is unavailable").with_detail("storage_failed")
}

fn active(session: &Session, caller: &Caller) -> bool {
    session.caller.same_connection(caller)
        && session.caller.is_open()
        && session.expires_at > Instant::now()
        && !session.saving
}

fn supported(record: &SplitSetupRecord) -> bool {
    record.setup_version == 1 && record.consent_version == 1
}

pub(super) async fn begin(
    call: Call,
    request: SplitSetupBeginRequest,
) -> Result<SplitSetupBeginResponse, OpError> {
    call.ctx.split_sessions.accepting()?;
    cleanup(&call.ctx).await;
    let (config, revision) = read_config(&call.ctx).await?;
    if revision != request.expected_revision {
        return Err(conflict());
    }
    let mode = setup_mode(request.mode, &config)?;
    call.ctx.splits.reconcile(&call.ctx).await?;
    let settings = current_settings(&call.ctx, config).await?;
    let mut rows = lock(&call.ctx.split_sessions.rows);
    call.ctx.split_sessions.accepting()?;
    if !call.caller.is_open() {
        return Err(expired());
    }
    if rows.len() >= MAX_SESSIONS {
        return Err(storage_failed());
    }
    let session_id = SetupSessionId::new();
    rows.insert(
        session_id,
        Session {
            caller: call.caller,
            expires_at: Instant::now() + SESSION_LIFETIME,
            revision,
            mode,
            nonce: 0,
            saving: false,
            ready: false,
            credential: None,
            changed: watch::Sender::new(0),
        },
    );
    Ok(SplitSetupBeginResponse {
        session_id,
        current_nonsecret_settings: settings,
    })
}

fn setup_mode(requested: SplitSetupMode, config: &Config) -> Result<SplitSetupMode, OpError> {
    match (requested, config.split_inboxes.setup.is_some()) {
        (SplitSetupMode::Initial, true) => Ok(SplitSetupMode::Settings),
        (SplitSetupMode::Initial, false) => Ok(SplitSetupMode::Initial),
        (_, true) => Ok(requested),
        (_, false) => {
            Err(OpError::invalid_input("split setup is not complete").with_detail("setup_required"))
        }
    }
}

async fn current_settings(
    ctx: &DaemonContext,
    config: Config,
) -> Result<SplitSetupSettings, OpError> {
    let paths = ctx.paths.clone();
    ctx.blocking(move || {
        let addresses: Vec<_> = config
            .accounts
            .iter()
            .map(|a| a.address.to_ascii_lowercase())
            .collect();
        let store = Store::open_reader(&paths.db_file()).map_err(|_| storage_failed())?;
        let ids = store
            .account_ids(&addresses)
            .map_err(|_| storage_failed())?;
        let available_accounts = addresses
            .into_iter()
            .zip(ids)
            .map(|(address, id)| {
                Ok(SplitAccount {
                    account_id: id.ok_or_else(storage_failed)?,
                    address,
                })
            })
            .collect::<Result<_, OpError>>()?;
        let credential_state = credential_state(&config, &paths);
        let mut split = config.split_inboxes;
        if split.setup.is_none() {
            split.accounts.clear();
        }
        Ok(SplitSetupSettings {
            enabled: split.enabled,
            accounts: split.accounts,
            available_accounts,
            default_backend: config.general.secrets,
            credential_state,
            model: split.model,
            daily_request_limit: split.daily_request_limit,
            setup: split.setup,
        })
    })
    .await
}

fn credential_state(config: &Config, paths: &crate::paths::Paths) -> SplitCredentialState {
    let Some(record) = &config.split_inboxes.setup else {
        return SplitCredentialState::Missing;
    };
    if !supported(record) {
        return SplitCredentialState::Unavailable;
    }
    let store = open_jev_key_store(record.credential_backend, config, paths);
    match store.get(&record.credential_ref) {
        Ok(Some(_)) => SplitCredentialState::Ready,
        Ok(None) => SplitCredentialState::Missing,
        Err(_) => SplitCredentialState::Unavailable,
    }
}

pub(super) async fn verify(
    call: Call,
    request: SplitSetupVerifyRequest,
) -> Result<SplitSetupVerifyResponse, OpError> {
    let probe = start_probe(&call, request.session_id)?;
    let work = Work {
        sessions: call.ctx.split_sessions.clone(),
        saving: None,
    };
    // Blocking credential writes must still be cleaned if their requesting RPC disappears.
    tokio::spawn(async move {
        let _work = work;
        run_probe(call, request, probe).await
    })
    .await
    .map_err(|_| storage_failed())?
}

fn start_probe(call: &Call, id: SetupSessionId) -> Result<Probe, OpError> {
    let mut rows = lock(&call.ctx.split_sessions.rows);
    call.ctx.split_sessions.accepting()?;
    let session = rows
        .get_mut(&id)
        .filter(|s| active(s, &call.caller))
        .ok_or_else(expired)?;
    session.nonce = session.nonce.checked_add(1).ok_or_else(expired)?;
    session.ready = false;
    session.changed.send_replace(session.nonce);
    call.ctx
        .split_sessions
        .pending
        .send_modify(|count| *count += 1);
    Ok(Probe {
        nonce: session.nonce,
        revision: session.revision.clone(),
        mode: session.mode,
        expires_at: session.expires_at,
        changed: session.changed.subscribe(),
        previous: session.credential.take(),
    })
}

async fn run_probe(
    call: Call,
    request: SplitSetupVerifyRequest,
    mut probe: Probe,
) -> Result<SplitSetupVerifyResponse, OpError> {
    report_cleanup(clean_credential(&call.ctx, probe.previous.take()).await);
    let id = request.session_id;
    if !probe_current(&call, id, probe.nonce) {
        return Err(expired());
    }
    let (credential, key) = prepare_credential(&call.ctx, request, &probe).await?;
    if !attach_credential(&call, id, probe.nonce, credential.clone()) {
        report_cleanup(clean_credential(&call.ctx, Some(credential)).await);
        return Err(expired());
    }
    let status = if let Some(key) = key {
        tokio::select! {
            biased;
            _ = probe.changed.changed() => None,
            _ = tokio::time::sleep_until(probe.expires_at.into()) => None,
            result = call.ctx.split_verifier.verify(&key) => Some(match result {
                Ok(()) => SplitAuthStatus::Authenticated,
                Err(error) if error.kind == JevErrorKind::AuthFailed => SplitAuthStatus::AuthFailed,
                Err(_) => SplitAuthStatus::Unavailable,
            }),
        }
    } else {
        Some(SplitAuthStatus::Reused)
    };
    let result = finish_probe(&call, id, probe.nonce, status);
    if !matches!(&result, Ok(response) if response.key_ready) {
        report_cleanup(clean_credential(&call.ctx, Some(credential)).await);
    }
    result
}

fn probe_current(call: &Call, id: SetupSessionId, nonce: u64) -> bool {
    lock(&call.ctx.split_sessions.rows)
        .get(&id)
        .is_some_and(|s| active(s, &call.caller) && s.nonce == nonce)
}

fn attach_credential(call: &Call, id: SetupSessionId, nonce: u64, credential: Credential) -> bool {
    let mut rows = lock(&call.ctx.split_sessions.rows);
    let Some(session) = rows
        .get_mut(&id)
        .filter(|s| active(s, &call.caller) && s.nonce == nonce)
    else {
        return false;
    };
    session.credential = Some(credential);
    true
}

fn finish_probe(
    call: &Call,
    id: SetupSessionId,
    nonce: u64,
    status: Option<SplitAuthStatus>,
) -> Result<SplitSetupVerifyResponse, OpError> {
    let mut rows = lock(&call.ctx.split_sessions.rows);
    let session = rows
        .get_mut(&id)
        .filter(|s| active(s, &call.caller) && s.nonce == nonce)
        .ok_or_else(expired)?;
    let auth_status = status.ok_or_else(expired)?;
    session.ready = matches!(
        auth_status,
        SplitAuthStatus::Authenticated | SplitAuthStatus::Reused
    );
    if !session.ready {
        session.credential = None;
    }
    Ok(SplitSetupVerifyResponse {
        key_ready: session.ready,
        auth_status,
    })
}

async fn prepare_credential(
    ctx: &DaemonContext,
    request: SplitSetupVerifyRequest,
    probe: &Probe,
) -> Result<(Credential, Option<JevApiKey>), OpError> {
    let (config, revision) = read_config(ctx).await?;
    if revision != probe.revision {
        return Err(conflict());
    }
    let paths = ctx.paths.clone();
    let mode = probe.mode;
    ctx.blocking(move || {
        if let Some(input) = request.api_key {
            let key = JevApiKey::new(input).map_err(|_| unavailable())?;
            let store = open_jev_key_store(request.backend, &config, &paths);
            let pending = PendingJevKey::stage(store, &key).map_err(|error| {
                report_cleanup(error.cleanup_warning);
                unavailable()
            })?;
            Ok((Credential::Staged(Arc::new(pending)), Some(key)))
        } else {
            let record = config
                .split_inboxes
                .setup
                .as_ref()
                .filter(|s| {
                    mode != SplitSetupMode::Initial
                        && supported(s)
                        && s.credential_backend == request.backend
                })
                .ok_or_else(unavailable)?;
            require_key(&config, &paths, record)?;
            Ok((Credential::Reused(record.clone()), None))
        }
    })
    .await
}

fn require_key(
    config: &Config,
    paths: &crate::paths::Paths,
    record: &SplitSetupRecord,
) -> Result<(), OpError> {
    let store = open_jev_key_store(record.credential_backend, config, paths);
    store
        .get(&record.credential_ref)
        .map_err(|_| unavailable())?
        .ok_or_else(unavailable)?;
    Ok(())
}

pub(super) async fn commit(
    call: Call,
    request: SplitSetupCommitRequest,
) -> Result<SplitSetupCommitResponse, OpError> {
    validate_commit(&request)?;
    let credential = take_for_save(&call, &request)?;
    let work = Work {
        sessions: call.ctx.split_sessions.clone(),
        saving: Some(request.session_id),
    };
    // Keep the capacity slot until this continuation completes, including after disconnect.
    tokio::spawn(async move {
        let _work = work;
        save(&call.ctx, &request, credential).await
    })
    .await
    .map_err(|_| storage_failed())?
}

fn validate_commit(request: &SplitSetupCommitRequest) -> Result<(), OpError> {
    if request.consent_version != 1 || (request.enable && request.accounts.is_empty()) {
        return Err(
            OpError::invalid_input("review split account consent before saving")
                .with_detail("setup_required"),
        );
    }
    splits::validate_model(&request.model).map_err(|_| {
        OpError::invalid_input("split model is invalid").with_detail("invalid_definition")
    })?;
    splits::validate_request_limit(request.daily_request_limit).map_err(|_| {
        OpError::invalid_input("split request limit is invalid").with_detail("invalid_definition")
    })
}

fn take_for_save(call: &Call, request: &SplitSetupCommitRequest) -> Result<Credential, OpError> {
    let mut rows = lock(&call.ctx.split_sessions.rows);
    call.ctx.split_sessions.accepting()?;
    let session = rows
        .get_mut(&request.session_id)
        .filter(|s| active(s, &call.caller))
        .ok_or_else(expired)?;
    if session.revision != request.expected_revision {
        return Err(conflict());
    }
    if session.mode == SplitSetupMode::Initial && request.accounts.is_empty() {
        return Err(
            OpError::invalid_input("select split accounts before initial setup")
                .with_detail("setup_required"),
        );
    }
    if !session.ready {
        return Err(unavailable());
    }
    let credential = session.credential.take().ok_or_else(unavailable)?;
    session.ready = false;
    session.saving = true;
    call.ctx
        .split_sessions
        .pending
        .send_modify(|count| *count += 1);
    Ok(credential)
}

async fn save(
    ctx: &Arc<DaemonContext>,
    request: &SplitSetupCommitRequest,
    credential: Credential,
) -> Result<SplitSetupCommitResponse, OpError> {
    #[cfg(any(test, feature = "test-gates"))]
    ctx.save_gate.pass().await;
    let settings = SetupSettings {
        accounts: request.accounts.clone(),
        model: request.model.clone(),
        daily_request_limit: request.daily_request_limit,
        enable: request.enable,
    };
    let expected = request.expected_revision.clone();
    let writing = credential.clone();
    let result = ctx
        .write_locked(move |ctx| save_config(ctx, &writing, &expected, settings))
        .await;
    let revision = match result {
        Ok(revision) => revision,
        Err(error) => {
            report_cleanup(clean_credential(ctx, Some(credential)).await);
            return Err(error);
        }
    };
    let state = apply_saved(ctx, &revision).await;
    Ok(SplitSetupCommitResponse { revision, state })
}

async fn apply_saved(ctx: &DaemonContext, expected: &ConfigRevision) -> SplitApplyState {
    let mut stopping = ctx.split_sessions.stopping.subscribe();
    if *stopping.borrow() {
        return SplitApplyState::SavedPendingReconcile;
    }
    tokio::select! {
        biased;
        _ = stopping.changed() => SplitApplyState::SavedPendingReconcile,
        state = ctx.splits.repair_current(ctx, expected) => state.unwrap_or(SplitApplyState::SavedPendingReconcile),
    }
}

fn save_config(
    ctx: &DaemonContext,
    credential: &Credential,
    expected: &ConfigRevision,
    settings: SetupSettings,
) -> Result<ConfigRevision, OpError> {
    let path = ctx.paths.config_file();
    let (_, config) = crate::config::load_text_or_empty(&path).map_err(|_| storage_failed())?;
    match credential {
        Credential::Staged(pending) => {
            let committed = pending
                .commit_config(&path, expected, settings)
                .map_err(|error| {
                    report_cleanup(error.cleanup_warning);
                    config_error(error.source)
                })?;
            if let Some(old) = committed.superseded {
                cleanup_superseded(ctx, &config, &old);
            }
            Ok(committed.revision)
        }
        Credential::Reused(record) => {
            if config.split_inboxes.setup.as_ref() != Some(record) {
                return Err(conflict());
            }
            require_key(&config, &ctx.paths, record)?;
            splits::commit(
                &path,
                expected,
                &SplitEdit::Setup {
                    record: record.clone(),
                    settings,
                },
            )
            .map_err(config_error)
        }
    }
}

fn cleanup_superseded(ctx: &DaemonContext, config: &Config, record: &SplitSetupRecord) {
    let store = open_jev_key_store(record.credential_backend, config, &ctx.paths);
    let result = cleanup_key_if_unreferenced(
        store.as_ref(),
        record.credential_ref,
        &ctx.paths.config_file(),
    );
    report_cleanup(result.err());
}

pub(super) async fn cancel(
    call: Call,
    request: SplitSetupCancelRequest,
) -> Result<SplitSetupCancelResponse, OpError> {
    let credential = {
        let mut rows = lock(&call.ctx.split_sessions.rows);
        call.ctx.split_sessions.accepting()?;
        let session = rows.get(&request.session_id).ok_or_else(expired)?;
        if !session.caller.same_connection(&call.caller) {
            return Err(expired());
        }
        if session.saving {
            return Ok(SplitSetupCancelResponse {
                cancelled: false,
                cleanup_warning: None,
            });
        }
        call.ctx
            .split_sessions
            .pending
            .send_modify(|count| *count += 1);
        rows.remove(&request.session_id).and_then(|s| s.credential)
    };
    let work = Work {
        sessions: call.ctx.split_sessions.clone(),
        saving: None,
    };
    tokio::spawn(async move {
        let _work = work;
        let cleanup_warning = clean_credential(&call.ctx, credential).await;
        report_cleanup(cleanup_warning);
        Ok(SplitSetupCancelResponse {
            cancelled: true,
            cleanup_warning,
        })
    })
    .await
    .map_err(|_| storage_failed())?
}

pub(crate) async fn cleanup(ctx: &DaemonContext) {
    let credentials = {
        let mut rows = lock(&ctx.split_sessions.rows);
        let expired: Vec<_> = rows
            .iter()
            .filter_map(|(id, s)| {
                (!s.saving && (!s.caller.is_open() || s.expires_at <= Instant::now()))
                    .then_some(*id)
            })
            .collect();
        expired
            .into_iter()
            .filter_map(|id| rows.remove(&id).and_then(|s| s.credential))
            .collect::<Vec<_>>()
    };
    for credential in credentials {
        report_cleanup(clean_credential(ctx, Some(credential)).await);
    }
}

async fn clean_credential(
    ctx: &DaemonContext,
    credential: Option<Credential>,
) -> Option<SplitCleanupWarning> {
    let Some(Credential::Staged(pending)) = credential else {
        return None;
    };
    let failed = warning(pending.reference());
    let path = ctx.paths.config_file();
    ctx.blocking(move || {
        let Ok(_file) = lock_config(&path) else {
            return Ok(Some(failed));
        };
        Ok(pending.cancel(&path).err())
    })
    .await
    .unwrap_or(Some(failed))
}

fn warning(credential_ref: crate::splits::CredentialRef) -> SplitCleanupWarning {
    SplitCleanupWarning {
        code: SplitCleanupWarningCode::CredentialCleanupFailed,
        credential_ref,
    }
}

fn report_cleanup(warning: Option<SplitCleanupWarning>) {
    if let Some(warning) = warning {
        tracing::warn!(code = "credential_cleanup_failed", credential_ref = %warning.credential_ref);
    }
}

#[cfg(test)]
#[path = "splits_setup_tests.rs"]
mod tests;
