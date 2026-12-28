//! The approval of a person for hints in one account.
//!
//! With a hint, Jev learns more about the person, and each test sends earlier mail to Jev again.
//! So the request alone is no yes: the window of Rail leaves a confirmation when the person agrees
//! or asks for a new test, and each of these requests uses one up.

use super::*;
use crate::splits::hosted_consent::{self, HintChoice};

const NO_YES: &str = "agree to the hints in Rail first";
const NO_NEW_TEST: &str = "start the new test in Rail first";

pub(in crate::daemon::handlers) async fn hint_consent(
    call: Call,
    request: SplitHintConsentRequest,
) -> Result<SplitHintConsentResponse, OpError> {
    let ctx = &call.ctx;
    let account = address(&request.account)?;
    if request.allow {
        take_confirmation(ctx, account.clone(), HintChoice::Allow).await?;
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
        stop(ctx.clone(), account).await?;
    }
    let accounts = read(ctx, |store| Ok(repository::hint_accounts(store.conn())?)).await?;
    Ok(SplitHintConsentResponse { accounts })
}

/// Stop the hints of this account, in a task that its request does not own. A request ends when
/// its window closes, and the write goes on without it: then the open requests with a hint would
/// stay open. With the window gone, an error would reach nobody: the log keeps it.
async fn stop(ctx: Arc<DaemonContext>, account: String) -> Result<(), OpError> {
    let (answer, answered) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        #[cfg(test)]
        ctx.splits.before_hint_stop.pass().await;
        if let Err(Err(error)) = answer.send(run_stop(&ctx, account).await) {
            tracing::warn!(code = ?error.code, "hints were not stopped, and the window is gone");
        }
    });
    answered
        .await
        .map_err(|_| OpError::internal("the task that stops hints ended"))?
}

/// It asks nothing of the configuration, so it works in each state of the feature.
async fn run_stop(ctx: &DaemonContext, account: String) -> Result<(), OpError> {
    let account_id = account_id(ctx, account).await?;
    write(ctx, SplitWrite::StopHints { account_id }).await?;
    ctx.splits.recall_hints(account_id).await;
    Ok(())
}

pub(in crate::daemon::handlers) async fn hint_reset(
    call: Call,
    request: SplitHintResetRequest,
) -> Result<SplitHintResetResponse, OpError> {
    let ctx = &call.ctx;
    let account = address(&request.account)?;
    let split_id = request.split_id;
    take_confirmation(ctx, account.clone(), HintChoice::NewTest(split_id)).await?;
    let (_edit, config, _) = active_config(ctx).await?;
    let account_id = sorted_account(ctx, &config, account).await?;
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

/// What the choices taught in each account. While the worker follows the settings of now, the read
/// takes no lock of the edits, so it waits for no save of another window.
pub(in crate::daemon::handlers) async fn learning_read(
    call: Call,
    _request: SplitLearningRequest,
) -> Result<SplitLearningResponse, OpError> {
    let (config, _) = readable_config(&call.ctx).await?;
    read(&call.ctx, move |store| {
        let told = repository::snapshot_read(store.conn(), |conn| {
            Ok(SplitLearningResponse {
                view_revision: repository::runtime(conn)?.view_revision,
                accounts: repository::learning(conn)?,
                teaches_similar: config.general.teach_similar,
            })
        });
        Ok(told?)
    })
    .await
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

/// Use the confirmation of the window up. That stays so when a later step refuses the request.
/// Without one for exactly this choice, the answer says what the person has to do.
async fn take_confirmation(
    ctx: &DaemonContext,
    account: String,
    choice: HintChoice,
) -> Result<(), OpError> {
    let paths = ctx.paths.clone();
    ctx.blocking(move || {
        let confirmed = hosted_consent::take_hint(&paths, &account, choice).map_err(|e| {
            OpError::io(ErrorCode::Config, "reading the confirmation for hints", &e)
        })?;
        if confirmed {
            return Ok(());
        }
        let without = match choice {
            HintChoice::Allow => NO_YES,
            HintChoice::NewTest(_) => NO_NEW_TEST,
        };
        Err(OpError::invalid_input(without).with_detail("setup_required"))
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
