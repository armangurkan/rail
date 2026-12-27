//! The approval of a person for hints in one account.
//!
//! With a hint, Jev learns more about the person. So the request alone is no yes: the window of
//! Rail leaves a confirmation when the person agrees, and each yes uses one up.

use super::*;
use crate::splits::hosted_consent;

pub(in crate::daemon::handlers) async fn hint_consent(
    call: Call,
    request: SplitHintConsentRequest,
) -> Result<SplitHintConsentResponse, OpError> {
    let ctx = &call.ctx;
    let account = address(&request.account)?;
    if request.allow {
        take_confirmation(ctx, account.clone()).await?;
        let (_edit, config, _) = active_config(ctx).await?;
        let account_id = sorted_account(ctx, &config, account).await?;
        let enabled = config.general.teach_similar;
        write(
            ctx,
            SplitWrite::AllowHints {
                account_id,
                enabled,
            },
        )
        .await?;
    } else {
        // A stop asks nothing of the configuration, so it works in each state of the feature.
        let account_id = account_id(ctx, account).await?;
        write(ctx, SplitWrite::StopHints { account_id }).await?;
    }
    let accounts = read(ctx, |store| Ok(repository::hint_accounts(store.conn())?)).await?;
    Ok(SplitHintConsentResponse { accounts })
}

pub(in crate::daemon::handlers) async fn hint_reset(
    call: Call,
    request: SplitHintResetRequest,
) -> Result<SplitHintResetResponse, OpError> {
    let ctx = &call.ctx;
    let account = address(&request.account)?;
    let (_edit, config, _) = active_config(ctx).await?;
    let account_id = sorted_account(ctx, &config, account).await?;
    let split_id = request.split_id;
    match write(
        ctx,
        SplitWrite::ResetHint {
            account_id,
            split_id,
        },
    )
    .await?
    {
        SplitWriteOutcome::Applied(reset) => Ok(SplitHintResetResponse { reset }),
        _ => Err(unexpected()),
    }
}

/// The accounts whose mail can get a hint now, for the state of the service. The state must
/// answer also when the store cannot be read, and without the store no hint leaves.
pub(in crate::daemon::handlers) async fn accounts_with_hints(ctx: &DaemonContext) -> Vec<String> {
    let accounts = read(ctx, |store| {
        Ok(repository::active_hint_accounts(store.conn())?)
    });
    accounts.await.unwrap_or_else(|error| {
        tracing::warn!(code = ?error.code, "the accounts with hints could not be read");
        Vec::new()
    })
}

/// Use the confirmation of the window up. That stays so when a later step refuses the yes.
async fn take_confirmation(ctx: &DaemonContext, account: String) -> Result<(), OpError> {
    let paths = ctx.paths.clone();
    ctx.blocking(move || {
        let confirmed = hosted_consent::take_hint(&paths, &account).map_err(|e| {
            OpError::io(ErrorCode::Config, "reading the confirmation for hints", &e)
        })?;
        if !confirmed {
            return Err(OpError::invalid_input("agree to the hints in Rail first")
                .with_detail("setup_required"));
        }
        Ok(())
    })
    .await
}

/// The address in the form of the configuration and the store.
fn address(account: &str) -> Result<String, OpError> {
    normalize_sender(account)
        .map(|sender| sender.address)
        .map_err(|_| unknown_account())
}

/// The id of an account whose mail Jev sorts.
async fn sorted_account(
    ctx: &DaemonContext,
    config: &Config,
    account: String,
) -> Result<i64, OpError> {
    if !config.split_inboxes.accounts.contains(&account) {
        return Err(unknown_account());
    }
    account_id(ctx, account).await
}

async fn account_id(ctx: &DaemonContext, account: String) -> Result<i64, OpError> {
    read(ctx, move |store| {
        repository::account_id(store.conn(), &account)?.ok_or_else(unknown_account)
    })
    .await
}

fn unknown_account() -> OpError {
    OpError::not_found("split account is not configured").with_detail("not_found")
}
