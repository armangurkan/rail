//! Pure Jev setup transitions. Effects are local daemon requests, never executed here.
//!
//! A verified key is session state, not a completion record. Only an authoritative
//! final commit response marks completion. Request IDs make late replies harmless.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::auth::jev_key::JevApiKey;
use crate::config::SecretsBackend;
use crate::config::splits::{UNLIMITED_DAILY_REQUESTS, validate_model, validate_request_limit};
use crate::ops::splits::*;
use crate::splits::{ConfigRevision, SetupSessionId, SplitAccount};

static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);
const UNLIMITED_LABEL: &str = "Unlimited";

// IDs span wizard instances, so even a retired Begin cannot enter a newly opened form.
fn request_id() -> u64 {
    let mut current = NEXT_REQUEST_ID.load(Ordering::Relaxed);
    loop {
        let next = current
            .checked_add(1)
            .expect("setup request identity space exhausted");
        match NEXT_REQUEST_ID.compare_exchange_weak(
            current,
            next,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => return current,
            Err(observed) => current = observed,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupStep {
    Loading,
    Consent,
    Connect,
    Review,
    Done,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupBusy {
    Starting,
    Verifying,
    Saving,
    Cancelling,
    Reloading,
}

/// Safe, actionable failures. Raw daemon or upstream error text never enters this model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupFailure {
    NoAccounts,
    InvalidKey,
    InvalidModel,
    InvalidLimit,
    AuthFailed,
    Unavailable,
    CredentialUnavailable,
    ReviewRequired,
    Conflict,
    StorageFailed,
    SessionExpired,
    Disconnected,
    CommitUnknown,
    UnsupportedSetup,
    CleanupUnconfirmed,
}

impl SetupFailure {
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::NoAccounts => "Select at least one account to continue.",
            Self::InvalidKey => "Enter a valid API key.",
            Self::InvalidModel => "Use a pinned model such as jev-1.14.0.",
            Self::InvalidLimit => "Enter 1 to 10000, or type Unlimited for no daily cap.",
            Self::AuthFailed => "Jev did not accept this key.",
            Self::Unavailable => "Jev is unavailable. Retry when connected.",
            Self::CredentialUnavailable => "Unlock the key store or choose a backend and key.",
            Self::ReviewRequired => "Settings saved. Reload to review setup before continuing.",
            Self::Conflict => "Settings changed. Reload and review your selections again.",
            Self::StorageFailed => "Setup could not be saved. Your selections are kept.",
            Self::SessionExpired => "Setup session expired. Reload before continuing.",
            Self::Disconnected => "Connection lost. Reconnect and review before saving.",
            Self::CommitUnknown => "Save outcome unknown. Reload before trying again.",
            Self::UnsupportedSetup => {
                "This setup version is not supported. Saved settings are unchanged."
            }
            Self::CleanupUnconfirmed => {
                "Setup closed. Temporary key cleanup could not be confirmed."
            }
        }
    }

    #[must_use]
    pub const fn class(self) -> crate::error::ErrorClass {
        match self {
            Self::Unavailable | Self::Disconnected | Self::CommitUnknown => {
                crate::error::ErrorClass::Transient
            }
            _ => crate::error::ErrorClass::Permanent,
        }
    }
}

/// Nonsecret draft; addresses and configuration are nevertheless redacted in diagnostics.
pub struct SetupDraft {
    pub available_accounts: Vec<SplitAccount>,
    pub accounts: Vec<String>,
    pub backend: SecretsBackend,
    pub model: String,
    pub daily_limit: String,
}

impl fmt::Debug for SetupDraft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SetupDraft { <redacted> }")
    }
}

pub enum SetupInput {
    Start,
    Continue,
    Back,
    Cancel,
    Retry,
    ToggleAccount(usize),
    Backend(SecretsBackend),
    KeyEdited,
    Model(String),
    DailyLimit(String),
    Verify(Option<String>),
}

impl fmt::Debug for SetupInput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SetupInput { <redacted> }")
    }
}

#[derive(Debug)]
pub enum SetupRequest {
    Begin(SplitSetupBeginRequest),
    Verify(SplitSetupVerifyRequest),
    Commit(SplitSetupCommitRequest),
    Cancel(SplitSetupCancelRequest),
    Reload(SplitListRequest),
}

#[derive(Debug)]
pub struct SetupEffect {
    pub id: u64,
    pub request: SetupRequest,
}

#[derive(Debug)]
pub enum SetupReply {
    Begun(SplitSetupBeginResponse),
    Verified(SplitSetupVerifyResponse),
    Committed(SplitSetupCommitResponse),
    Cancelled(SplitSetupCancelResponse),
    Revision(ConfigRevision),
    Failed(SetupFailure),
}

#[derive(Debug)]
pub enum SetupEvent {
    /// Includes request-specific failures, so a retired operation cannot affect a new form.
    Response { id: u64, reply: SetupReply },
    /// The caller observed the current connection closing, independently of any operation.
    Disconnected,
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    id: u64,
    kind: SetupBusy,
}

/// Owns no key bytes, database, clock, transport, or credential store.
#[derive(Debug)]
pub struct SetupWizard {
    mode: SplitSetupMode,
    step: SetupStep,
    revision: ConfigRevision,
    session: Option<SetupSessionId>,
    draft: SetupDraft,
    pending: Option<Pending>,
    error: Option<SetupFailure>,
    reuse_backend: Option<SecretsBackend>,
    verified: bool,
    verifying_reuse: bool,
    supported: bool,
    enabled: bool,
    close_requested: bool,
    preserve_draft: bool,
    loaded: bool,
    needs_reload: bool,
    restart_after_cancel: bool,
    commit_state: Option<SplitApplyState>,
    saved_pause: Option<SplitPauseReason>,
    cleanup_warning: Option<SplitCleanupWarning>,
}

impl SetupWizard {
    #[must_use]
    pub fn new(mode: SplitSetupMode, revision: ConfigRevision) -> Self {
        Self {
            mode,
            revision,
            step: SetupStep::Loading,
            session: None,
            draft: SetupDraft {
                available_accounts: Vec::new(),
                accounts: Vec::new(),
                backend: SecretsBackend::Keyring,
                model: "jev-1.14.0".into(),
                daily_limit: "100".into(),
            },
            pending: None,
            error: None,
            reuse_backend: None,
            verified: false,
            verifying_reuse: false,
            supported: true,
            enabled: false,
            close_requested: false,
            preserve_draft: false,
            loaded: false,
            needs_reload: false,
            restart_after_cancel: false,
            commit_state: None,
            saved_pause: None,
            cleanup_warning: None,
        }
    }

    /// Call only for the result of an explicit Enable action. Repair is a separate action.
    #[must_use]
    pub fn from_enable(response: &SplitEnableResponse) -> Option<Self> {
        (response.state == SplitApplyState::SetupRequired)
            .then(|| Self::new(SplitSetupMode::Initial, response.revision.clone()))
    }

    #[must_use]
    pub const fn step(&self) -> SetupStep {
        self.step
    }
    #[must_use]
    pub const fn mode(&self) -> SplitSetupMode {
        self.mode
    }
    #[must_use]
    pub const fn draft(&self) -> &SetupDraft {
        &self.draft
    }
    #[must_use]
    pub fn busy(&self) -> Option<SetupBusy> {
        self.pending.map(|pending| pending.kind)
    }
    #[must_use]
    pub const fn error(&self) -> Option<SetupFailure> {
        self.error
    }
    #[must_use]
    pub const fn requires_reload(&self) -> bool {
        self.needs_reload
    }
    #[must_use]
    pub const fn key_ready(&self) -> bool {
        self.verified
    }
    #[must_use]
    pub const fn completed(&self) -> bool {
        self.commit_state.is_some()
    }
    #[must_use]
    pub const fn commit_state(&self) -> Option<SplitApplyState> {
        self.commit_state
    }

    /// Follow publication of this wizard's saved configuration.
    pub fn observe_saved_status(&mut self, snapshot: &SplitListResponse) {
        if self.step == SetupStep::Done && self.revision == snapshot.revision {
            self.saved_pause = snapshot.service_status.pause_reason;
            if snapshot.feature_state == SplitFeatureState::Ready {
                self.commit_state = Some(SplitApplyState::Applied);
            }
        }
    }

    #[must_use]
    pub const fn saved_pause(&self) -> Option<SplitPauseReason> {
        self.saved_pause
    }

    #[must_use]
    pub fn enables_splits(&self) -> bool {
        self.mode != SplitSetupMode::Settings || self.enabled
    }

    #[must_use]
    pub const fn cleanup_warning(&self) -> Option<&SplitCleanupWarning> {
        self.cleanup_warning.as_ref()
    }
    #[must_use]
    pub fn can_reuse_key(&self) -> bool {
        self.supported
            && self.mode != SplitSetupMode::Initial
            && self.reuse_backend == Some(self.draft.backend)
    }

    fn has_account_consent(&self) -> bool {
        !self.draft.accounts.is_empty() || (self.mode == SplitSetupMode::Settings && !self.enabled)
    }

    #[must_use]
    pub fn can_continue(&self) -> bool {
        if self.pending.is_some() || self.needs_reload || !self.supported || self.session.is_none()
        {
            return false;
        }
        match self.step {
            SetupStep::Consent => self.has_account_consent(),
            SetupStep::Connect => self.verified,
            SetupStep::Review => self.verified && self.review_values().is_ok(),
            SetupStep::Loading | SetupStep::Done | SetupStep::Closed => false,
        }
    }

    pub fn handle(&mut self, input: SetupInput) -> Vec<SetupEffect> {
        if self.step == SetupStep::Closed {
            return Vec::new();
        }
        match input {
            SetupInput::Cancel => self.cancel(),
            SetupInput::Back => self.back(),
            _ if self.pending.is_some() => Vec::new(),
            SetupInput::Start if self.step == SetupStep::Loading => self.begin(),
            SetupInput::Start => Vec::new(),
            SetupInput::Continue => self.advance(),
            SetupInput::Retry => self.retry(),
            SetupInput::Verify(key) => self.verify(key),
            SetupInput::ToggleAccount(index) => {
                self.toggle_account(index);
                Vec::new()
            }
            SetupInput::Backend(backend) => {
                self.set_backend(backend);
                Vec::new()
            }
            SetupInput::KeyEdited => {
                if self.step == SetupStep::Connect {
                    self.verified = false;
                    self.error = None;
                }
                Vec::new()
            }
            SetupInput::Model(value) => {
                self.edit_review(Some(value), None);
                Vec::new()
            }
            SetupInput::DailyLimit(value) => {
                self.edit_review(None, Some(value));
                Vec::new()
            }
        }
    }

    pub fn apply(&mut self, event: SetupEvent) -> Vec<SetupEffect> {
        let SetupEvent::Response { id, reply } = event else {
            self.disconnect();
            return Vec::new();
        };
        let Some(pending) = self.pending else {
            return Vec::new();
        };
        if pending.id != id || !accepts(pending.kind, &reply) {
            return Vec::new();
        }
        if matches!(reply, SetupReply::Failed(SetupFailure::Disconnected)) {
            self.disconnect();
            return Vec::new();
        }
        self.pending = None;
        self.error = None;
        match reply {
            SetupReply::Begun(response) => self.begun(response),
            SetupReply::Verified(response) => {
                self.verified(response);
                Vec::new()
            }
            SetupReply::Committed(response) => {
                self.committed(response);
                Vec::new()
            }
            SetupReply::Cancelled(response) => self.cancelled(response),
            SetupReply::Revision(revision) => self.reloaded(revision),
            SetupReply::Failed(failure) => self.failed(pending.kind, failure),
        }
    }

    fn issue(&mut self, request: SetupRequest) -> Vec<SetupEffect> {
        let kind = match &request {
            SetupRequest::Begin(_) => SetupBusy::Starting,
            SetupRequest::Verify(_) => SetupBusy::Verifying,
            SetupRequest::Commit(_) => SetupBusy::Saving,
            SetupRequest::Cancel(_) => SetupBusy::Cancelling,
            SetupRequest::Reload(_) => SetupBusy::Reloading,
        };
        let id = request_id();
        self.pending = Some(Pending { id, kind });
        vec![SetupEffect { id, request }]
    }

    fn begin(&mut self) -> Vec<SetupEffect> {
        self.error = None;
        self.step = SetupStep::Loading;
        self.issue(SetupRequest::Begin(SplitSetupBeginRequest {
            expected_revision: self.revision.clone(),
            mode: self.mode,
        }))
    }

    fn begun(&mut self, response: SplitSetupBeginResponse) -> Vec<SetupEffect> {
        self.session = Some(response.session_id);
        let settings = response.current_nonsecret_settings;
        self.supported = settings
            .setup
            .as_ref()
            .is_none_or(|record| record.setup_version == 1 && record.consent_version == 1);
        self.enabled = settings.enabled;
        // An initial flow resumed after a lost commit must not overwrite recorded setup.
        if self.mode == SplitSetupMode::Initial && settings.setup.is_some() {
            self.mode = SplitSetupMode::Settings;
        }
        self.reuse_backend = settings.setup.as_ref().and_then(|record| {
            (settings.credential_state == SplitCredentialState::Ready)
                .then_some(record.credential_backend)
        });
        self.load_draft(settings);
        self.verified = false;
        self.step = if self.mode == SplitSetupMode::Repair {
            SetupStep::Connect
        } else {
            SetupStep::Consent
        };
        if !self.supported {
            self.error = Some(SetupFailure::UnsupportedSetup);
        }
        if self.close_requested {
            self.cancel()
        } else {
            Vec::new()
        }
    }

    fn load_draft(&mut self, settings: SplitSetupSettings) {
        if !self.preserve_draft {
            self.draft.accounts = if self.mode == SplitSetupMode::Initial {
                Vec::new()
            } else {
                settings.accounts
            };
            self.draft.backend = settings
                .setup
                .as_ref()
                .map_or(settings.default_backend, |record| record.credential_backend);
            self.draft.model = settings.model;
            self.draft.daily_limit = match settings.daily_request_limit {
                UNLIMITED_DAILY_REQUESTS => UNLIMITED_LABEL.into(),
                limit => limit.to_string(),
            };
        }
        self.draft.available_accounts = settings.available_accounts;
        self.draft.accounts.retain(|address| {
            self.draft
                .available_accounts
                .iter()
                .any(|account| &account.address == address)
        });
        self.preserve_draft = false;
        self.loaded = true;
    }

    fn toggle_account(&mut self, index: usize) {
        if self.step != SetupStep::Consent || !self.supported {
            return;
        }
        let Some(account) = self.draft.available_accounts.get(index) else {
            return;
        };
        let address = account.address.clone();
        if self.draft.accounts.contains(&address) {
            self.draft.accounts.retain(|item| item != &address);
        } else {
            self.draft.accounts.push(address);
        }
        self.error = None;
    }

    fn set_backend(&mut self, backend: SecretsBackend) {
        if self.step == SetupStep::Connect && self.supported && self.draft.backend != backend {
            self.draft.backend = backend;
            self.verified = false;
            self.error = None;
        }
    }

    fn edit_review(&mut self, model: Option<String>, limit: Option<String>) {
        if self.step != SetupStep::Review || !self.supported {
            return;
        }
        if let Some(value) = model {
            self.draft.model = value;
        }
        if let Some(value) = limit {
            self.draft.daily_limit = value;
        }
        if !self.needs_reload {
            self.error = None;
        }
    }

    fn verify(&mut self, value: Option<String>) -> Vec<SetupEffect> {
        if self.step != SetupStep::Connect || !self.supported || self.needs_reload {
            return Vec::new();
        }
        let Some(session_id) = self.session else {
            return Vec::new();
        };
        self.verifying_reuse = value.is_none();
        self.verified = false;
        let api_key = match value {
            Some(value) => match JevApiKey::new(value) {
                Ok(key) => Some(key.expose().to_owned()),
                Err(_) => {
                    self.error = Some(SetupFailure::InvalidKey);
                    return Vec::new();
                }
            },
            None if self.can_reuse_key() => None,
            None => {
                self.error = Some(SetupFailure::CredentialUnavailable);
                return Vec::new();
            }
        };
        self.error = None;
        self.issue(SetupRequest::Verify(SplitSetupVerifyRequest {
            session_id,
            backend: self.draft.backend,
            api_key,
        }))
    }

    fn verified(&mut self, response: SplitSetupVerifyResponse) {
        self.verified = response.key_ready
            && match response.auth_status {
                SplitAuthStatus::Authenticated => true,
                SplitAuthStatus::Reused => self.verifying_reuse,
                SplitAuthStatus::AuthFailed | SplitAuthStatus::Unavailable => false,
            };
        if !self.verified {
            self.error = Some(match response.auth_status {
                SplitAuthStatus::AuthFailed => SetupFailure::AuthFailed,
                SplitAuthStatus::Unavailable => SetupFailure::Unavailable,
                SplitAuthStatus::Authenticated | SplitAuthStatus::Reused => {
                    SetupFailure::CredentialUnavailable
                }
            });
        }
    }

    fn advance(&mut self) -> Vec<SetupEffect> {
        if !self.supported || self.needs_reload || self.session.is_none() {
            return Vec::new();
        }
        match self.step {
            SetupStep::Consent if !self.has_account_consent() => {
                self.error = Some(SetupFailure::NoAccounts)
            }
            SetupStep::Consent => {
                self.step = SetupStep::Connect;
                self.error = None;
            }
            SetupStep::Connect if self.verified => {
                self.step = SetupStep::Review;
                self.error = None;
            }
            SetupStep::Review if self.verified => return self.commit(),
            SetupStep::Loading
            | SetupStep::Connect
            | SetupStep::Review
            | SetupStep::Done
            | SetupStep::Closed => {}
        }
        Vec::new()
    }

    fn review_values(&self) -> Result<u32, SetupFailure> {
        if !self.has_account_consent() {
            return Err(SetupFailure::NoAccounts);
        }
        validate_model(&self.draft.model).map_err(|_| SetupFailure::InvalidModel)?;
        let entry = self.draft.daily_limit.trim();
        let limit = if entry.eq_ignore_ascii_case(UNLIMITED_LABEL) {
            UNLIMITED_DAILY_REQUESTS
        } else {
            entry
                .parse::<u32>()
                .map_err(|_| SetupFailure::InvalidLimit)?
        };
        validate_request_limit(limit).map_err(|_| SetupFailure::InvalidLimit)?;
        Ok(limit)
    }

    fn commit(&mut self) -> Vec<SetupEffect> {
        let Some(session_id) = self.session else {
            return Vec::new();
        };
        let limit = match self.review_values() {
            Ok(limit) => limit,
            Err(error) => {
                self.error = Some(error);
                return Vec::new();
            }
        };
        self.error = None;
        self.issue(SetupRequest::Commit(SplitSetupCommitRequest {
            session_id,
            accounts: self.draft.accounts.clone(),
            model: self.draft.model.clone(),
            daily_request_limit: limit,
            consent_version: 1,
            enable: self.enables_splits(),
            expected_revision: self.revision.clone(),
        }))
    }

    fn committed(&mut self, response: SplitSetupCommitResponse) {
        match response.state {
            SplitApplyState::Applied | SplitApplyState::SavedPendingReconcile => {
                self.revision = response.revision;
                self.commit_state = Some(response.state);
                self.session = None;
                self.verified = false;
                self.step = if self.close_requested {
                    SetupStep::Closed
                } else {
                    SetupStep::Done
                };
            }
            SplitApplyState::RepairRequired | SplitApplyState::SetupRequired => {
                self.revision = response.revision;
                self.session = None;
                self.needs_reload = true;
                self.mode = if response.state == SplitApplyState::RepairRequired {
                    SplitSetupMode::Repair
                } else {
                    SplitSetupMode::Initial
                };
                self.error = Some(SetupFailure::ReviewRequired);
                self.verified = false;
                self.step = if self.close_requested {
                    SetupStep::Closed
                } else {
                    SetupStep::Connect
                };
            }
        }
    }

    fn back(&mut self) -> Vec<SetupEffect> {
        if self.error == Some(SetupFailure::CommitUnknown) && self.session.is_none() {
            return self.cancel();
        }
        match self.busy() {
            Some(
                SetupBusy::Starting
                | SetupBusy::Saving
                | SetupBusy::Cancelling
                | SetupBusy::Reloading,
            ) => return self.cancel(),
            Some(SetupBusy::Verifying) | None => {}
        }
        match self.step {
            SetupStep::Connect => self.step = SetupStep::Consent,
            SetupStep::Review => self.step = SetupStep::Connect,
            SetupStep::Loading | SetupStep::Consent | SetupStep::Done => return self.cancel(),
            SetupStep::Closed => {}
        }
        Vec::new()
    }

    fn cancel(&mut self) -> Vec<SetupEffect> {
        self.close_requested = true;
        self.restart_after_cancel = false;
        if matches!(
            self.busy(),
            Some(SetupBusy::Starting | SetupBusy::Saving | SetupBusy::Cancelling)
        ) {
            return Vec::new();
        }
        self.verified = false;
        if let Some(session_id) = self.session {
            self.issue(SetupRequest::Cancel(SplitSetupCancelRequest { session_id }))
        } else {
            self.pending = None;
            self.step = SetupStep::Closed;
            Vec::new()
        }
    }

    fn cancelled(&mut self, response: SplitSetupCancelResponse) -> Vec<SetupEffect> {
        self.session = None;
        self.verified = false;
        self.cleanup_warning = response.cleanup_warning;
        if !response.cancelled {
            self.error = Some(SetupFailure::CleanupUnconfirmed);
            self.step = SetupStep::Closed;
            return Vec::new();
        }
        if self.restart_after_cancel && !self.close_requested {
            self.restart_after_cancel = false;
            self.begin()
        } else {
            self.step = SetupStep::Closed;
            Vec::new()
        }
    }

    fn retry(&mut self) -> Vec<SetupEffect> {
        if !self.supported {
            return Vec::new();
        }
        if self.needs_reload {
            return self.issue(SetupRequest::Reload(SplitListRequest { accounts: None }));
        }
        if self.session.is_none() {
            self.preserve_draft = self.loaded;
            return self.begin();
        }
        Vec::new()
    }

    fn reloaded(&mut self, revision: ConfigRevision) -> Vec<SetupEffect> {
        self.revision = revision;
        self.needs_reload = false;
        self.preserve_draft = self.loaded;
        self.verified = false;
        self.restart_after_cancel = true;
        if let Some(session_id) = self.session {
            self.issue(SetupRequest::Cancel(SplitSetupCancelRequest { session_id }))
        } else {
            self.begin()
        }
    }

    fn failed(&mut self, kind: SetupBusy, failure: SetupFailure) -> Vec<SetupEffect> {
        self.error = Some(failure);
        self.needs_reload |= failure == SetupFailure::Conflict;
        if kind == SetupBusy::Saving || failure == SetupFailure::SessionExpired {
            self.session = None;
            self.verified = false;
            self.needs_reload = true;
        }
        if kind == SetupBusy::Cancelling {
            self.session = None;
            self.error = Some(SetupFailure::CleanupUnconfirmed);
            self.step = SetupStep::Closed;
        } else if self.close_requested {
            return self.cancel();
        }
        Vec::new()
    }

    fn disconnect(&mut self) {
        if matches!(self.step, SetupStep::Closed | SetupStep::Done) {
            return;
        }
        let save_unknown = self.busy() == Some(SetupBusy::Saving);
        let cleanup_unknown = self.busy() == Some(SetupBusy::Cancelling);
        self.needs_reload |= save_unknown;
        self.pending = None;
        self.session = None;
        self.verified = false;
        self.reuse_backend = None;
        self.preserve_draft = self.loaded;
        self.error = Some(if save_unknown {
            SetupFailure::CommitUnknown
        } else if cleanup_unknown {
            SetupFailure::CleanupUnconfirmed
        } else {
            SetupFailure::Disconnected
        });
        self.step = if self.close_requested || cleanup_unknown {
            SetupStep::Closed
        } else if save_unknown {
            SetupStep::Review
        } else if self.mode == SplitSetupMode::Repair {
            SetupStep::Connect
        } else {
            SetupStep::Consent
        };
    }
}

fn accepts(kind: SetupBusy, reply: &SetupReply) -> bool {
    matches!(
        (kind, reply),
        (_, SetupReply::Failed(_))
            | (SetupBusy::Starting, SetupReply::Begun(_))
            | (SetupBusy::Verifying, SetupReply::Verified(_))
            | (SetupBusy::Saving, SetupReply::Committed(_))
            | (SetupBusy::Cancelling, SetupReply::Cancelled(_))
            | (SetupBusy::Reloading, SetupReply::Revision(_))
    )
}
