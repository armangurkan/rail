//! `calendar.enable.begin` and `calendar.disable`. Turning the calendar on is a login that asks
//! for the calendar scopes as well: the task checks that they were granted and reads the
//! calendar list once before it saves the tokens and then `calendar = true`, so a refusal or a
//! cancel at any step changes nothing.

use std::sync::Arc;

use tokio::sync::oneshot;

use super::login::{
    begun, done, ensure_room, failed, login_accounts, refusal, save_row, spawn_pending,
    wait_for_grant,
};
use crate::accounts::{endpoints_for_login, find_account, persist_login};
use crate::auth::{AuthSession, TokenSet, begin_auth_code, missing_calendar_scopes};
use crate::config::{AccountConfig, AccountKind, load_text_or_empty, set_account_calendar};
use crate::daemon::context::DaemonContext;
use crate::daemon::registry::Call;
use crate::error::ErrorClass;
use crate::ops::{
    BeginResponse, CalendarDisableRequest, CalendarDisableResponse, CalendarEnableRequest,
    ErrorCode, OpError, PendingId, PendingKind, PendingOutcome, PendingState, SavedAccount,
    write_config_text,
};
use crate::provider::ProviderError;
use crate::provider::google_errors::GCAL_DISABLED;
use crate::store::Store;
use crate::store::calendar::{CalendarOutcome, CalendarWrite};
use crate::sync::WriterHandle;
use crate::sync::providers::calendar_probe;

/// The command that turns the Calendar API on in a Google Cloud project. The hint for a
/// project that has it off names it, and `docs/calendar.md` shows it.
pub(crate) const GCAL_ENABLE_COMMAND: &str =
    "gcloud services enable calendar-json.googleapis.com --project <project-id>";

/// The hint for a tenant that needs admin consent, in place of the mail login's.
const ADMIN_CONSENT_HINT: &str =
    "an admin adds `Calendars.ReadWrite` and consents again (`docs/calendar.md`)";

/// The hint for any other refused calendar read.
const DOCS_HINT: &str = "see \"Turning it on\" in docs/calendar.md";

pub(super) async fn enable_begin(
    call: Call,
    request: CalendarEnableRequest,
) -> Result<BeginResponse, OpError> {
    let ctx = call.ctx.clone();
    let slot = ensure_room(&ctx)?;
    let (paths, ids, who) = (
        ctx.paths.clone(),
        ctx.op_ids.clone(),
        request.account.clone(),
    );
    let (account, login) = ctx
        .blocking(move || login_accounts(&paths, &ids, &who))
        .await?;
    // The flag only chooses the scopes here; config.toml gets it once everything succeeded.
    let account = AccountConfig {
        calendar: true,
        ..account
    };
    let endpoints = endpoints_for_login(&account, ctx.token_url());
    let session = begin_auth_code(&login, &endpoints).await?;
    let url = session.url().clone();
    let (id, cancel) = ctx
        .pending
        .begin(slot, PendingKind::Login)
        .map_err(refusal)?;
    let task = finish_enable(ctx.clone(), id.clone(), session, account, cancel);
    let browser = call.caller.browser().clone();
    spawn_pending(&ctx, call.caller, id.clone(), task);
    Ok(begun(
        &ctx,
        &browser,
        id,
        PendingKind::Login,
        &url,
        request.open_browser,
    ))
}

async fn finish_enable(
    ctx: Arc<DaemonContext>,
    id: PendingId,
    session: AuthSession,
    account: AccountConfig,
    cancel: tokio::sync::oneshot::Receiver<()>,
) -> Option<PendingState> {
    let granted = wait_for_grant(&ctx, session, &account, cancel).await?;
    let tokens = match checked(&ctx, account.kind, granted).await {
        Ok(tokens) => tokens,
        Err(error) => return Some(failed(error)),
    };
    let writer = ctx.sync.writer(&ctx).await;
    if !ctx.pending.start_saving(&id) {
        tracing::warn!(id = %id, "result discarded: the operation was cancelled");
        return None;
    }
    #[cfg(any(test, feature = "test-gates"))]
    ctx.save_gate.pass().await;
    let saved = ctx
        .write_locked(move |ctx| save_enabled(ctx, &account.address, &tokens, save_row(writer)))
        .await;
    let (account, was_on) = match saved {
        Ok(saved) => saved,
        Err(error) => return Some(failed(error)),
    };
    // One of the two, never both: each may build the provider (which may run `op read`) and
    // starts a calendar pass.
    if was_on {
        // The engine keeps its key: wake it, as a login does, so a calendar task paused for a
        // login reads the tokens just saved.
        ctx.sync.logged_in(&ctx, &account.address).await;
    } else {
        // The flag is part of the engine's key: the engine restarts, and its new token source
        // reads the tokens just saved instead of the mail-only ones it held.
        ctx.sync.reconcile(&ctx).await;
    }
    Some(done(PendingOutcome::LoggedIn { account }))
}

/// The new tokens, once the calendar scopes are seen granted and one read of the calendar
/// list on them succeeds: the real test of access, which a Calendar API turned off in the
/// Google project or a refused permission fails.
async fn checked(
    ctx: &DaemonContext,
    kind: AccountKind,
    granted: Result<(TokenSet, Option<Vec<String>>), OpError>,
) -> Result<TokenSet, OpError> {
    let (tokens, scopes) = granted.map_err(for_enable)?;
    let missing = missing_calendar_scopes(kind, scopes.as_deref());
    if !missing.is_empty() {
        return Err(OpError::new(
            ErrorCode::Auth,
            ErrorClass::Permanent,
            format!(
                "the sign-in did not grant calendar access ({}); run it again with the calendar boxes ticked",
                missing.join(", ")
            ),
        ));
    }
    let probe = calendar_probe(
        kind,
        tokens.access_token.clone(),
        ctx.gcal_url(),
        ctx.graph_url(),
    )?;
    probe.calendars().await.map_err(refused_read)?;
    Ok(tokens)
}

/// A login failure, with the admin-consent hint naming the calendar permission.
fn for_enable(error: OpError) -> OpError {
    if error.code == ErrorCode::ConsentRequired {
        error.with_hint(ADMIN_CONSENT_HINT)
    } else {
        error
    }
}

/// The calendar client's refusal with a pointer to `docs/calendar.md`; a Calendar API turned
/// off names the command that turns it on. Network trouble keeps its own words.
fn refused_read(error: ProviderError) -> OpError {
    let disabled =
        matches!(&error, ProviderError::Permanent { message, .. } if message == GCAL_DISABLED);
    let transient = matches!(error, ProviderError::Transient { .. });
    let refused = OpError::from(error);
    if transient {
        refused
    } else if disabled {
        refused.with_hint(format!(
            "turn it on with `{GCAL_ENABLE_COMMAND}`, then run `rail calendar enable` again ({DOCS_HINT})"
        ))
    } else {
        refused.with_hint(DOCS_HINT)
    }
}

/// Under the config lock: the tokens and the store row first, then `calendar = true`. The
/// other order could leave the flag on with mail-only tokens. Answers with the account and
/// whether its calendar was on already.
fn save_enabled(
    ctx: &DaemonContext,
    address: &str,
    tokens: &TokenSet,
    save_row: impl FnOnce(&AccountConfig) -> Result<(), OpError>,
) -> Result<(SavedAccount, bool), OpError> {
    // Config may have changed while the user was in the browser: save against it.
    let path = ctx.paths.config_file();
    let (text, config) = load_text_or_empty(&path)?;
    let current = find_account(&config, address)?;
    let saved = persist_login(&ctx.paths, &ctx.op_ids, &config, current, tokens, save_row)?;
    let text = set_account_calendar(&text, &path, &current.name, true)?;
    write_config_text(&path, &text)?;
    Ok((saved, current.calendar))
}

/// Remove the key, stop the account's calendar sync, then delete its calendar rows. Reads
/// show only enabled accounts, so a failure between the steps leaves nothing visible, and a
/// second run finishes the job. The delete goes through the writer: whatever the stopped
/// calendar task had queued there runs first, so none of it lands after the delete. Changes
/// planned while the calendar was on are queued before the flag goes off (`calendar_gate`),
/// so the delete takes them too. The gate closes only under the config lock: a disable that
/// waits for that lock holds up no change.
///
/// All of it is one task of the daemon's own. A request ends when its client goes away, and the
/// config write goes on without it: the flag would be off and the changes still queued.
pub(super) async fn disable(
    call: Call,
    request: CalendarDisableRequest,
) -> Result<CalendarDisableResponse, OpError> {
    in_its_own_task(run_disable(call.ctx, request.account)).await
}

/// Run a disable in a task that its request does not own, and answer with its result. With the
/// request gone, an error would reach nobody: the log keeps it.
pub(super) async fn in_its_own_task(
    turning_off: impl Future<Output = Result<CalendarDisableResponse, OpError>> + Send + 'static,
) -> Result<CalendarDisableResponse, OpError> {
    let (answer, answered) = oneshot::channel();
    tokio::spawn(async move {
        if let Err(Err(error)) = answer.send(turning_off.await) {
            tracing::warn!(code = ?error.code, error = %error.message, "turning a calendar off failed after its client went away");
        }
    });
    answered
        .await
        .map_err(|_| OpError::internal("the task that turns the calendar off stopped"))?
}

async fn run_disable(
    ctx: Arc<DaemonContext>,
    who: String,
) -> Result<CalendarDisableResponse, OpError> {
    let (name, address) = ctx
        .write_locked(move |ctx| {
            // Every change already planned is queued first, and none starts until the flag is
            // off.
            let _gate = ctx.calendar_gate.blocking_write();
            turn_off(ctx, &who)
        })
        .await?;
    ctx.sync.reconcile(&ctx).await;
    let writer = ctx.sync.writer(&ctx).await?;
    let db = ctx.paths.db_file();
    let account_id = ctx
        .blocking(move || Ok(Store::open_reader(&db)?.account_id(&address)?))
        .await?;
    // Nothing to delete when the store never had the account.
    let dropped = match account_id {
        Some(account_id) => forget(&writer, account_id).await?,
        None => 0,
    };
    Ok(CalendarDisableResponse {
        account: name,
        dropped,
    })
}

/// Delete the account's calendar rows through the writer; how many of its calendar changes
/// were dropped unsent.
async fn forget(writer: &WriterHandle, account_id: i64) -> Result<usize, OpError> {
    match writer
        .calendar(CalendarWrite::Forget { account_id })
        .await?
    {
        CalendarOutcome::Forgot { dropped } => Ok(dropped),
        _ => Err(OpError::internal(
            "the calendar forget answered something else",
        )),
    }
}

/// Under the config lock: the account `who` names, without `calendar`; its name and address.
/// A key already gone writes nothing.
fn turn_off(ctx: &DaemonContext, who: &str) -> Result<(String, String), OpError> {
    let path = ctx.paths.config_file();
    let (text, config) = load_text_or_empty(&path)?;
    let account = find_account(&config, who)?;
    let edited = set_account_calendar(&text, &path, &account.name, false)?;
    if edited != text {
        write_config_text(&path, &edited)?;
    }
    Ok((account.name.clone(), account.address.clone()))
}
