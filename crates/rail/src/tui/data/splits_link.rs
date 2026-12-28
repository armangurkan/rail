//! Typed management effects. The mail dispatcher owns execution and the shared undo order.
//! Keeping request and reply variants together prevents a late answer being applied to a
//! different operation. No credential-bearing setup request crosses this boundary.

use rail_core::daemon::Connector;
use rail_core::ops::op::{self, Operation};
use rail_core::ops::splits::*;
use rail_core::ops::{ErrorCode, OpError};
use rail_core::paths::Paths;
use rail_core::splits::hosted_consent::{self, HintChoice};
use serde_json::Value;

#[derive(Debug, Clone)]
pub(crate) enum UndoRequest {
    General(rail_core::splits::UndoToken),
    Selected(SplitTeachUndoRequest),
    TeachBulk(SplitTeachBulkUndoRequest),
}

impl UndoRequest {
    pub fn token(&self) -> rail_core::splits::UndoToken {
        match self {
            Self::General(token) => *token,
            Self::Selected(request) => request.undo_token,
            Self::TeachBulk(request) => request.undo_token,
        }
    }

    pub fn command(&self) -> SplitCommand {
        match self {
            Self::General(token) => SplitCommand::Undo(SplitUndoRequest { undo_token: *token }),
            Self::Selected(request) => SplitCommand::TeachUndo(request.clone()),
            Self::TeachBulk(request) => SplitCommand::TeachBulkUndo(request.clone()),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum SplitCommand {
    List(SplitListRequest),
    Enable(SplitEnableRequest),
    Cleanup(SplitCleanupRequest),
    Put(SplitPutRequest),
    Delete(SplitDeleteRequest),
    Reorder(SplitReorderRequest),
    Preview(SplitRoutePreviewRequest),
    Route(SplitRouteRequest),
    Rules(SplitRulesListRequest),
    TeachRead(SplitTeachReadRequest),
    TeachApply(SplitTeachApplyRequest),
    TeachFeedback(SplitTeachFeedbackRequest),
    TeachUndo(SplitTeachUndoRequest),
    TeachBulkRead(SplitTeachBulkReadRequest),
    TeachBulkApply(SplitTeachBulkApplyRequest),
    TeachBulkUndo(SplitTeachBulkUndoRequest),
    Reset(SplitRulesResetRequest),
    Undo(SplitUndoRequest),
    Retry(SplitRetryRequest),
    Learning(SplitLearningRequest),
    HintConsent(SplitHintConsentRequest),
    HintReset(SplitHintResetRequest),
}

#[derive(Debug, Clone)]
pub(crate) enum SplitReply {
    List(SplitListResponse),
    Enable(SplitEnableResponse),
    Cleanup,
    Put(SplitPutResponse),
    Delete(SplitDeleteResponse),
    Reorder(SplitReorderResponse),
    Preview(SplitRoutePreviewResponse),
    Route(SplitRouteResponse),
    Rules(SplitRulesListResponse),
    TeachRead(Box<SplitTeachReadResponse>),
    TeachBulkRead(SplitTeachBulkReadResponse),
    Reset(SplitRulesResetResponse),
    Undo(SplitUndoResponse),
    Retry(SplitRetryResponse),
    Learning(SplitLearningResponse),
    HintConsent(SplitHintConsentResponse),
    HintReset(SplitHintResetResponse),
}

#[derive(Debug, Clone)]
pub(crate) struct SplitEffect {
    pub ticket: u64,
    pub command: SplitCommand,
}

impl SplitEffect {
    /// The parent owns connection epochs, event delivery and the one global undo order.
    /// Keep the raw error so an uncertain transport outcome cannot become a safe retry.
    pub async fn execute(self, connector: &Connector) -> (u64, Result<SplitReply, OpError>) {
        (self.ticket, self.command.call(connector).await)
    }
}

impl SplitCommand {
    /// Both write operations return a receipt for a single, explicit conversation filing.
    pub fn teach_filing(&self) -> Option<std::borrow::Cow<'_, SplitTeachApplyRequest>> {
        match self {
            Self::TeachApply(request) => Some(std::borrow::Cow::Borrowed(request)),
            Self::TeachFeedback(request) => Some(std::borrow::Cow::Owned(SplitTeachApplyRequest {
                thread: request.thread.clone(),
                split_id: request.split_id,
                decision: request.feedback.filing(request.proposal.action)?,
                learn_similar: true,
                forget_example: false,
                expected_revision: request.expected_revision.clone(),
                expected_rules_revision: request.expected_rules_revision,
                expected_epoch: request.expected_epoch,
            })),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn method(&self) -> &'static str {
        match self {
            Self::List(_) => op::SplitList::NAME,
            Self::Enable(_) => op::SplitEnable::NAME,
            Self::Cleanup(_) => op::SplitCleanup::NAME,
            Self::Put(_) => op::SplitPut::NAME,
            Self::Delete(_) => op::SplitDelete::NAME,
            Self::Reorder(_) => op::SplitReorder::NAME,
            Self::Preview(_) => op::SplitRoutePreview::NAME,
            Self::Route(_) => op::SplitRoute::NAME,
            Self::Rules(_) => op::SplitRulesList::NAME,
            Self::TeachRead(_) => op::SplitTeachRead::NAME,
            Self::TeachApply(_) => op::SplitTeachApply::NAME,
            Self::TeachFeedback(_) => op::SplitTeachFeedback::NAME,
            Self::TeachUndo(_) => op::SplitTeachUndo::NAME,
            Self::TeachBulkRead(_) => op::SplitTeachBulkRead::NAME,
            Self::TeachBulkApply(_) => op::SplitTeachBulkApply::NAME,
            Self::TeachBulkUndo(_) => op::SplitTeachBulkUndo::NAME,
            Self::Reset(_) => op::SplitRulesReset::NAME,
            Self::Undo(_) => op::SplitUndo::NAME,
            Self::Retry(_) => op::SplitRetry::NAME,
            Self::Learning(_) => op::SplitLearningRead::NAME,
            Self::HintConsent(_) => op::SplitHintConsent::NAME,
            Self::HintReset(_) => op::SplitHintReset::NAME,
        }
    }

    #[cfg(test)]
    pub fn params(&self) -> Result<Value, serde_json::Error> {
        match self {
            Self::List(request) => serde_json::to_value(request),
            Self::Enable(request) => serde_json::to_value(request),
            Self::Cleanup(request) => serde_json::to_value(request),
            Self::Put(request) => serde_json::to_value(request),
            Self::Delete(request) => serde_json::to_value(request),
            Self::Reorder(request) => serde_json::to_value(request),
            Self::Preview(request) | Self::Route(request) => serde_json::to_value(request),
            Self::Rules(request) => serde_json::to_value(request),
            Self::TeachRead(request) => serde_json::to_value(request),
            Self::TeachApply(request) => serde_json::to_value(request),
            Self::TeachFeedback(request) => serde_json::to_value(request),
            Self::TeachUndo(request) => serde_json::to_value(request),
            Self::TeachBulkRead(request) => serde_json::to_value(request),
            Self::TeachBulkApply(request) => serde_json::to_value(request),
            Self::TeachBulkUndo(request) => serde_json::to_value(request),
            Self::Reset(request) => serde_json::to_value(request),
            Self::Undo(request) => serde_json::to_value(request),
            Self::Retry(request) => serde_json::to_value(request),
            Self::Learning(request) => serde_json::to_value(request),
            Self::HintConsent(request) => serde_json::to_value(request),
            Self::HintReset(request) => serde_json::to_value(request),
        }
    }

    #[cfg(test)]
    pub fn decode(&self, value: Value) -> Result<SplitReply, serde_json::Error> {
        match self {
            Self::List(_) => serde_json::from_value(value).map(SplitReply::List),
            Self::Enable(_) => serde_json::from_value(value).map(SplitReply::Enable),
            Self::Cleanup(_) => {
                serde_json::from_value::<SplitCleanupResponse>(value).map(|_| SplitReply::Cleanup)
            }
            Self::Put(_) => serde_json::from_value(value).map(SplitReply::Put),
            Self::Delete(_) => serde_json::from_value(value).map(SplitReply::Delete),
            Self::Reorder(_) => serde_json::from_value(value).map(SplitReply::Reorder),
            Self::Preview(_) => serde_json::from_value(value).map(SplitReply::Preview),
            Self::Route(_) => serde_json::from_value(value).map(SplitReply::Route),
            Self::Rules(_) => serde_json::from_value(value).map(SplitReply::Rules),
            Self::TeachRead(_) => serde_json::from_value(value).map(SplitReply::TeachRead),
            Self::TeachBulkRead(_) => serde_json::from_value(value).map(SplitReply::TeachBulkRead),
            Self::TeachApply(_) | Self::TeachFeedback(_) | Self::TeachBulkApply(_) => {
                serde_json::from_value(value).map(SplitReply::Route)
            }
            Self::TeachUndo(_) | Self::TeachBulkUndo(_) => {
                serde_json::from_value(value).map(SplitReply::Undo)
            }
            Self::Reset(_) => serde_json::from_value(value).map(SplitReply::Reset),
            Self::Undo(_) => serde_json::from_value(value).map(SplitReply::Undo),
            Self::Retry(_) => serde_json::from_value(value).map(SplitReply::Retry),
            Self::Learning(_) => serde_json::from_value(value).map(SplitReply::Learning),
            Self::HintConsent(_) => serde_json::from_value(value).map(SplitReply::HintConsent),
            Self::HintReset(_) => serde_json::from_value(value).map(SplitReply::HintReset),
        }
    }

    async fn call(&self, connector: &Connector) -> Result<SplitReply, OpError> {
        use SplitReply::*;
        match self {
            Self::List(request) => call::<op::SplitList>(connector, request, List).await,
            Self::Enable(request) => call::<op::SplitEnable>(connector, request, Enable).await,
            Self::Cleanup(request) => confirm_and_cleanup(connector, request).await,
            Self::Put(request) => call::<op::SplitPut>(connector, request, Put).await,
            Self::Delete(request) => call::<op::SplitDelete>(connector, request, Delete).await,
            Self::Reorder(request) => call::<op::SplitReorder>(connector, request, Reorder).await,
            Self::Preview(request) => {
                call::<op::SplitRoutePreview>(connector, request, Preview).await
            }
            Self::Route(request) => call::<op::SplitRoute>(connector, request, Route).await,
            Self::Rules(request) => call_rules(connector, request).await,
            Self::Reset(request) => call::<op::SplitRulesReset>(connector, request, Reset).await,
            Self::TeachRead(request) => {
                let boxed = |answer| TeachRead(Box::new(answer));
                call::<op::SplitTeachRead>(connector, request, boxed).await
            }
            Self::TeachApply(request) => {
                call::<op::SplitTeachApply>(connector, request, Route).await
            }
            Self::TeachFeedback(request) => {
                call::<op::SplitTeachFeedback>(connector, request, Route).await
            }
            Self::TeachUndo(request) => call::<op::SplitTeachUndo>(connector, request, Undo).await,
            Self::TeachBulkRead(request) => {
                call::<op::SplitTeachBulkRead>(connector, request, TeachBulkRead).await
            }
            Self::TeachBulkApply(request) => {
                call::<op::SplitTeachBulkApply>(connector, request, Route).await
            }
            Self::TeachBulkUndo(request) => {
                call::<op::SplitTeachBulkUndo>(connector, request, Undo).await
            }
            Self::Undo(request) => call::<op::SplitUndo>(connector, request, Undo).await,
            Self::Retry(request) => call::<op::SplitRetry>(connector, request, Retry).await,
            Self::Learning(request) => {
                call::<op::SplitLearningRead>(connector, request, Learning).await
            }
            Self::HintConsent(request) => allow_or_stop(connector, request).await,
            Self::HintReset(request) => {
                let reset = call::<op::SplitHintReset>(connector, request, HintReset);
                let choice = HintChoice::NewTest(request.split_id);
                with_key_press(connector, &request.account, choice, reset).await
            }
        }
    }
}

/// Only the confirmed cleanup modal queues this effect. Record the exact choice out of
/// band before sending it on the socket; a request body alone cannot confirm deletion.
async fn confirm_and_cleanup(
    connector: &Connector,
    request: &SplitCleanupRequest,
) -> Result<SplitReply, OpError> {
    let paths = connector.paths().clone();
    let choice = request.clone();
    tokio::task::spawn_blocking(move || {
        rail_core::splits::hosted_consent::confirm_cleanup(&paths, &choice)
    })
    .await
    .map_err(|_| OpError::internal("split cleanup confirmation task interrupted"))?
    .map_err(|_| OpError::internal("could not record split cleanup confirmation"))?;
    call::<op::SplitCleanup>(connector, request, |_| SplitReply::Cleanup).await
}

/// A stop needs no proof that a person acted.
async fn allow_or_stop(
    connector: &Connector,
    request: &SplitHintConsentRequest,
) -> Result<SplitReply, OpError> {
    let change = call::<op::SplitHintConsent>(connector, request, SplitReply::HintConsent);
    if request.allow {
        with_key_press(connector, &request.account, HintChoice::Allow, change).await
    } else {
        change.await
    }
}

/// The record of a key press, until the daemon answered. It goes when the request fails, and also
/// when nobody waits for the answer any more, because Rail closes: no later request may use it.
struct KeyPress(Option<Paths>);

impl KeyPress {
    fn record(paths: Paths, account: &str, choice: HintChoice) -> std::io::Result<Self> {
        hosted_consent::confirm_hint(&paths, account, choice)?;
        Ok(Self(Some(paths)))
    }

    /// The daemon took the record.
    fn used(mut self) {
        self.0 = None;
    }
}

impl Drop for KeyPress {
    fn drop(&mut self) {
        let discarded = self
            .0
            .take()
            .map(|paths| hosted_consent::discard_hint(&paths));
        if let Some(Err(error)) = discarded {
            tracing::warn!(kind = ?error.kind(), "the record of a key press stays until it expires");
        }
    }
}

/// Only the page Learning queues a yes or a new test, after the person pressed the key for it.
/// Rail records the key press out of band, because a request body alone cannot prove that a
/// person acted. `request` starts only after that.
async fn with_key_press(
    connector: &Connector,
    account: &str,
    choice: HintChoice,
    request: impl Future<Output = Result<SplitReply, OpError>>,
) -> Result<SplitReply, OpError> {
    let (paths, person) = (connector.paths().clone(), account.to_owned());
    let key_press = tokio::task::spawn_blocking(move || KeyPress::record(paths, &person, choice))
        .await
        .map_err(|_| OpError::internal("hint confirmation task interrupted"))?
        .map_err(|_| OpError::internal("could not record the confirmation for hints"))?;
    let answer = request.await;
    if answer.is_ok() {
        key_press.used();
    }
    answer
}

async fn call_rules(
    connector: &Connector,
    request: &SplitRulesListRequest,
) -> Result<SplitReply, OpError> {
    let result = call::<op::SplitRulesList>(connector, request, SplitReply::Rules).await;
    if request.include_question_versions
        && result.as_ref().is_err_and(|error| {
            error.code == ErrorCode::InvalidInput
                && error
                    .message
                    .contains("unknown field `include_question_versions`")
        })
    {
        // Older daemons reject unknown request fields before entering the handler.
        let legacy = SplitRulesListRequest {
            thread: request.thread.clone(),
            include_question_versions: false,
        };
        call::<op::SplitRulesList>(connector, &legacy, SplitReply::Rules).await
    } else {
        result
    }
}

async fn call<O: Operation>(
    connector: &Connector,
    request: &O::Request,
    reply: fn(O::Response) -> SplitReply,
) -> Result<SplitReply, OpError> {
    // Connector owns the read-only retry whitelist. Never add another retry here.
    connector.call::<O>(request).await.map(reply)
}

/// A receipt for one manual choice can carry only its own conversation and override.
pub(crate) fn valid_teach_commit(
    request: &SplitTeachApplyRequest,
    answer: &SplitRouteResponse,
) -> bool {
    // Forget changes only the example. The daemon deliberately returns no
    // routing outcome, including when this conversation has no explicit rule.
    if request.forget_example {
        return !request.learn_similar
            && answer.rules_revision.0 > request.expected_rules_revision.0
            && answer.affected_conversations == 0
            && answer.selected_outcomes.is_empty();
    }
    let [outcome] = answer.selected_outcomes.as_slice() else {
        return false;
    };
    answer.affected_conversations <= 1
        && answer.rules_revision.0 > request.expected_rules_revision.0
        && valid_teach_outcome(outcome, &request.thread, request.decision)
}

/// The local undo stack may only claim the group actually confirmed by the writer.
pub(crate) fn valid_bulk_teach_commit(
    request: &SplitTeachBulkApplyRequest,
    answer: &SplitRouteResponse,
) -> bool {
    let count = request.items.len();
    (2..=MAX_TEACH_BULK_THREADS).contains(&count)
        && answer.selected_outcomes.len() == count
        && answer.affected_conversations <= count as u64
        && answer.rules_revision.0 > request.expected_rules_revision.0
        && request
            .items
            .iter()
            .zip(&answer.selected_outcomes)
            .all(|(item, outcome)| valid_teach_outcome(outcome, &item.thread, request.decision))
}

fn valid_teach_outcome(
    outcome: &rail_core::splits::RouteOutcome,
    thread: &rail_core::splits::ThreadRef,
    decision: rail_core::splits::RuleDecision,
) -> bool {
    use rail_core::splits::{ResolutionKind, ResolutionSource, RuleDecision};

    let (resolution, other, kind) = match decision {
        RuleDecision::Include => (
            &outcome.destination_resolution,
            &outcome.source_resolution,
            ResolutionKind::Included,
        ),
        RuleDecision::Exclude => (
            &outcome.source_resolution,
            &outcome.destination_resolution,
            ResolutionKind::Excluded,
        ),
    };
    &outcome.thread == thread
        && outcome.requested_effect_applied
        && other.is_none()
        && resolution.as_ref().is_some_and(|value| {
            value.kind == kind && value.source == ResolutionSource::Conversation
        })
}

/// Recognize only stable semantic details. Transport/internal failures may have committed;
/// the parent must refresh and handle those separately without displaying outside text.
pub(crate) fn split_error_code(error: &OpError) -> Option<SplitErrorCode> {
    if matches!(
        error.code,
        ErrorCode::Daemon | ErrorCode::Internal | ErrorCode::Network | ErrorCode::Timeout
    ) {
        return None;
    }
    let detail = error.detail.as_ref()?.get();
    serde_json::from_value(Value::String(detail.clone())).ok()
}
