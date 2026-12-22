//! Answering an invitation in mail that names no stored event through Microsoft 365: the event
//! Graph put on the calendar for the invitation's message, answered as any invitation is.
//! Graph never sends the answer by mail for Rail.

use serde::Deserialize;

use super::calendar::GraphCalendar;
use super::graph_id;
use crate::calendar::change::ChangeScope;
use crate::calendar::invitation::OUTDATED;
use crate::provider::ProviderError;
use crate::provider::calendar::{
    EventTarget, InvitationOutcome, InvitationRequest, InvitationSent, Reached,
};

/// The navigation that brings the meeting's event with the message.
const EXPAND_EVENT: &str = "microsoft.graph.eventMessage/event";
/// The invitation's message has an id Rail does not send to Microsoft 365.
const BAD_ID: &str = "an id is not one Rail sends to Microsoft 365";
/// Graph has no event for the invitation, and the invitation named none.
const NOT_ON_CALENDAR: &str = "Microsoft 365 did not put this invitation on your calendar, so Rail cannot answer it. An administrator may have turned that off; answer it in Outlook.";

/// An invitation's message with its event expanded: the ids, and whether Graph marks the
/// message out of date.
#[derive(Deserialize)]
struct Invited {
    id: Option<String>,
    /// Optional, so that a `null` reads as not given.
    #[serde(rename = "isOutOfDate")]
    is_out_of_date: Option<bool>,
    event: Option<InvitedEvent>,
}

#[derive(Deserialize)]
struct InvitedEvent {
    id: Option<String>,
}

impl GraphCalendar {
    /// Answer `request`'s invitation through the event Graph holds for its message, else the
    /// event the invitation named when it was read. The event found is returned even when the
    /// answer to it then fails. A message Graph marks out of date is refused before any answer.
    /// With the outcome, whether Graph may hold this try: a try that found no event (the message
    /// refused, its read failed, or no event known) posted nothing (`Reached::Nothing`); the
    /// answer to the event found says it for itself (`answer_reached`); a sent answer reached
    /// Graph (`Reached::Maybe`).
    pub(super) async fn invitation_reached(
        &self,
        request: &InvitationRequest<'_>,
    ) -> (InvitationOutcome, Reached) {
        let found = match self.invited(request).await {
            Ok(found) => found,
            Err(error) => {
                let refused = InvitationOutcome {
                    found: None,
                    result: Err(error),
                };
                return (refused, Reached::Nothing);
            }
        };
        let target = EventTarget {
            calendar_remote: request.calendar_remote.to_string(),
            event_remote: found.clone(),
            series_remote: None,
            scope: ChangeScope::One,
        };
        let answered = self
            .answer_reached(
                &target,
                request.answer,
                request.comment,
                request.notify,
                request.check_first,
            )
            .await;
        let (result, reached) = match answered {
            Ok(()) => (Ok(()), Reached::Maybe),
            Err((error, reached)) => (Err(error), reached),
        };
        let event_remote = found.clone();
        let result = result.map(|()| InvitationSent::Calendar { event_remote });
        let found = Some(found);
        (InvitationOutcome { found, result }, reached)
    }

    /// The event of the invitation's message as Graph expands it; with none (the message gone,
    /// no event, an event id Rail does not send, or an answer for another message), the event
    /// the invitation named. A message id Rail does not send is refused before any request, and
    /// a message Graph marks out of date is refused before any answer.
    async fn invited(&self, request: &InvitationRequest<'_>) -> Result<String, ProviderError> {
        let message = request.reply.message_remote.as_str();
        if !graph_id(message) {
            return Err(ProviderError::permanent(BAD_ID));
        }
        let path = format!("me/messages/{message}");
        let query = [("$expand", EXPAND_EVENT.to_string())];
        let expanded = match self.get::<Invited>(&path, &query, &[]).await {
            Ok(invited) if invited.id.as_deref() == Some(message) => {
                if invited.is_out_of_date == Some(true) {
                    return Err(ProviderError::permanent(OUTDATED));
                }
                invited.event.and_then(|event| event.id)
            }
            Ok(_) | Err(ProviderError::NotFound) => None,
            Err(error) => return Err(error),
        };
        expanded
            .filter(|id| graph_id(id))
            .or_else(|| request.reply.event_remote.clone())
            .ok_or_else(|| ProviderError::permanent(NOT_ON_CALENDAR))
    }
}
