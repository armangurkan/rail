//! What an invitation in mail stands for on the calendar: the stored event it is for, what its
//! answer is now, and the hints a front end prints before an answer. The command line's list
//! and the reader's thread read share them.

use std::fmt;

use rusqlite::{OptionalExtension, params};

use super::calendar_outbox::{CalendarOutboxRow, CalendarOutboxState};
use super::calendar_outbox_row::{COLUMNS, read_row};
use super::calendar_view::{EventRow, shared_with_account};
use super::invitations::StoredInvitation;
use super::{Store, StoreError};
use crate::calendar::change::{CalendarChange, ChangeScope};
use crate::calendar::model::{Answer, Response};
use crate::config::AccountKind;
use crate::ops::{AnsweredBy, InvitationAnswer, InvitationWarning, RowToken, WriteMark};

/// The stored event an invitation is for, on one of the account's own calendars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvitationHit {
    /// The event as a read shows it, the outbox drawn over it.
    pub event: EventRow,
    /// What an answer covers: the one event, or its whole series.
    pub scope: ChangeScope,
    /// The remote id of the calendar it is on.
    pub calendar_remote: String,
}

/// What a front end prints before an answer to an invitation with no stored event.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct InvitationHints {
    /// The organizer, whom an answer reaches by mail. From the email.
    pub email_to: Option<String>,
    pub warning: Option<InvitationWarning>,
}

impl fmt::Debug for InvitationHints {
    /// Whether there is an address to answer by mail, never the address; the warning.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InvitationHints")
            .field("has_email_to", &self.email_to.is_some())
            .field("warning", &self.warning)
            .finish()
    }
}

/// What names an invitation's event on a calendar.
enum HitKey<'a> {
    /// Google: the event's UID and organizer (lower case), for an invitation to the whole
    /// event; `series` when it repeats. The UID is the email's text, which anyone can write,
    /// so it names the event only with the organizer the event has.
    Uid {
        uid: &'a str,
        organizer: String,
        series: bool,
    },
    /// Microsoft 365: the event the request points to, else the series it heads.
    Remote(&'a str),
}

impl<'a> HitKey<'a> {
    /// `None` for an invitation no stored event can be found by: Google's without a UID or
    /// an organizer, or for one occurrence; Microsoft 365's without the event it points to.
    fn of(invitation: &'a StoredInvitation) -> Option<Self> {
        match invitation.account_kind {
            AccountKind::Gmail => match (&invitation.ical_uid, &invitation.recurrence_id) {
                (Some(uid), None) => Some(Self::Uid {
                    uid,
                    // ASCII only, as SQLite's `lower` folds the event's side.
                    organizer: invitation.organizer.as_deref()?.to_ascii_lowercase(),
                    series: invitation.recurring,
                }),
                _ => None,
            },
            AccountKind::M365 => invitation.event_remote.as_deref().map(Self::Remote),
        }
    }
}

/// An event's start in Unix seconds, timed or all day, for the earliest occurrence first.
const EARLIEST: &str = "COALESCE(starts_at, unixepoch(start_date))";
/// Events that still take place before cancelled ones, so a cancelled occurrence stands for a
/// series only when every stored occurrence was cancelled.
const STANDING: &str = "status = 'cancelled'";
/// The responses a hit's stored copy holds: the one event's own (`?2`), or, for a whole
/// series (`?3`), every occurrence of the series that still takes place.
const SHOWN_RESPONSES: &str = "SELECT DISTINCT my_response FROM events
    WHERE calendar_id = ?1 AND status <> 'cancelled' AND (id = ?2 OR series_remote = ?3)";

/// The event an invitation's key matches in one calendar: its id, its series, and whether
/// it is the event itself rather than one of the series it heads.
type Match = (i64, Option<String>, bool);

/// What settles an invitation's answer when no live row does.
enum Settled {
    /// The answer recorded on the invitation, still standing, and how it was given.
    Recorded(Answer, AnsweredBy),
    /// The answer the stored event holds now, which replaced a different one recorded
    /// through the calendar.
    Shown(Answer),
    /// No answer recorded.
    Open,
}

impl Store {
    /// The stored event `invitation` is for, as a read shows it without the outbox rows in
    /// `left_out`; `None` when Rail holds none. A Google invitation names its event by UID,
    /// which any email can carry, so the event must also have the invitation's organizer: a
    /// forged invitation must not stand for, and answer, another organizer's meeting. Only
    /// the account's own calendars are searched,
    /// the primary one first, then by id, and the first that holds a match decides; within
    /// it, the event a Microsoft 365 request points to before the series it heads, then an
    /// event that still takes place before a cancelled one, then the earliest, then the
    /// lowest id.
    ///
    /// # Errors
    /// The store could not be read, or holds a value this build does not know.
    pub fn invitation_hit(
        &self,
        invitation: &StoredInvitation,
        left_out: &[i64],
    ) -> Result<Option<InvitationHit>, StoreError> {
        match HitKey::of(invitation) {
            Some(key) => self.hit(invitation, &key, left_out),
            None => Ok(None),
        }
    }

    /// The stored event the answer recorded on `invitation` reached through the calendar, for
    /// an invitation Rail finds no stored event for (`hit`): one to a single occurrence, or a
    /// Microsoft 365 one stored without the event it points to, whose event the send found.
    /// It says what the answer is now, not where the next one goes: a send finds the event
    /// again. `None` when `hit` is the event, and for an answer that named none.
    fn answered_hit(
        &self,
        invitation: &StoredInvitation,
        hit: Option<&InvitationHit>,
        left_out: &[i64],
    ) -> Result<Option<InvitationHit>, StoreError> {
        let through_calendar = matches!(invitation.answered, Some((_, AnsweredBy::Calendar)));
        if hit.is_some() || !through_calendar {
            return Ok(None);
        }
        let event: Option<String> = self
            .conn
            .query_row(
                "SELECT answered_event FROM invitations WHERE message_id = ?1",
                [invitation.message_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        match event {
            Some(event) => self.hit(invitation, &HitKey::Remote(&event), left_out),
            None => Ok(None),
        }
    }

    /// The stored event `key` names for `invitation`, as `invitation_hit` finds one.
    fn hit(
        &self,
        invitation: &StoredInvitation,
        key: &HitKey<'_>,
        left_out: &[i64],
    ) -> Result<Option<InvitationHit>, StoreError> {
        let mut calendars = self.calendars(invitation.account_id)?;
        calendars.retain(|calendar| {
            let (kind, address) = (invitation.account_kind, &invitation.account_address);
            !shared_with_account(kind, address, &calendar.remote_id, calendar.is_primary)
        });
        calendars.sort_by_key(|calendar| !calendar.is_primary);
        for calendar in calendars {
            let Some((id, series, exact)) = self.key_match(calendar.id, key)? else {
                continue;
            };
            let scope = match key {
                HitKey::Uid { series: false, .. } => ChangeScope::One,
                HitKey::Uid { series: true, .. } if series.is_some() => ChangeScope::Series,
                HitKey::Uid { .. } => return Ok(None),
                HitKey::Remote(_) if exact => ChangeScope::One,
                HitKey::Remote(_) => ChangeScope::Series,
            };
            let shown = self.event_shown_without(id, left_out)?;
            return Ok(shown.map(|shown| InvitationHit {
                event: shown.detail.event,
                scope,
                calendar_remote: calendar.remote_id,
            }));
        }
        Ok(None)
    }

    fn key_match(&self, calendar_id: i64, key: &HitKey<'_>) -> Result<Option<Match>, StoreError> {
        match key {
            HitKey::Uid { uid, organizer, .. } => self.first_match(
                &format!(
                    "SELECT id, series_remote, 0 FROM events WHERE calendar_id = ?1
                     AND ical_uid = ?2 AND lower(organizer_address) = ?3
                     ORDER BY {STANDING}, {EARLIEST}, id LIMIT 1"
                ),
                params![calendar_id, uid, organizer],
            ),
            HitKey::Remote(remote) => self.first_match(
                &format!(
                    "SELECT id, series_remote, remote_id = ?2 FROM events WHERE calendar_id = ?1
                     AND (remote_id = ?2 OR series_remote = ?2)
                     ORDER BY remote_id = ?2 DESC, {STANDING}, {EARLIEST}, id LIMIT 1"
                ),
                params![calendar_id, remote],
            ),
        }
    }

    /// The match `query` finds first with `values`, if any.
    fn first_match(
        &self,
        query: &str,
        values: impl rusqlite::Params,
    ) -> Result<Option<Match>, StoreError> {
        let found = self
            .conn
            .query_row(query, values, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        Ok(found)
    }

    /// The outbox rows that answer `invitation`'s message, newest first. A row whose snapshot
    /// names another message answered one that is gone, whose id this message now has.
    ///
    /// # Errors
    /// The store could not be read, or holds a value this build does not know.
    pub fn invitation_rows(
        &self,
        invitation: &StoredInvitation,
    ) -> Result<Vec<CalendarOutboxRow>, StoreError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLUMNS} FROM calendar_outbox WHERE message_id = ?1 AND account_id = ?2
             ORDER BY id DESC"
        ))?;
        let rows = stmt.query_map(
            params![invitation.message_id, invitation.account_id],
            read_row,
        )?;
        let mut answering = Vec::new();
        for row in rows {
            let row = row?;
            if replies_to(&row, invitation) {
                answering.push(row);
            }
        }
        Ok(answering)
    }

    /// What `invitation`'s answer is now: the newest row for its message, whatever its
    /// state; else the answer recorded on it, unless it was given through the calendar and
    /// the stored event (`hit`, else the one that answer reached) now holds a different answer
    /// (see `settled`); else what its stored event `hit` holds; else nothing Rail knows of.
    ///
    /// # Errors
    /// The store could not be read, or holds a value this build does not know.
    pub fn answer_state(
        &self,
        invitation: &StoredInvitation,
        hit: Option<&InvitationHit>,
    ) -> Result<InvitationAnswer, StoreError> {
        let newest = self.invitation_rows(invitation)?.into_iter().next();
        if let Some(row) = newest
            && let Some(CalendarChange::Respond { answer, .. }) = row.change
        {
            let write = WriteMark {
                row: RowToken {
                    row: row.id,
                    client_token: row.client_token,
                },
                kind: row.kind.into(),
                state: row.state.into(),
            };
            return Ok(InvitationAnswer::Outbox { answer, write });
        }
        let answered = self.answered_hit(invitation, hit, &[])?;
        let hit = hit.or(answered.as_ref());
        Ok(match self.settled(invitation, hit)? {
            Settled::Recorded(answer, by) => InvitationAnswer::Answered { answer, by },
            Settled::Shown(answer) => InvitationAnswer::Answered {
                answer,
                by: AnsweredBy::Calendar,
            },
            Settled::Open => hit.map_or(InvitationAnswer::NotRecorded, |hit| {
                held(hit.event.my_response)
            }),
        })
    }

    /// The answer `invitation` holds now, for telling whether an answer is already given,
    /// leaving out the outbox rows in `left_out`: the newest live row for its message or for
    /// its stored event (`hit`, else the one the recorded answer reached; for a whole series,
    /// only a row for the whole series); else the answer recorded on it, unless it was given
    /// through the calendar and the stored event now holds a different answer (see `settled`);
    /// else, for a hit on one event, that event's response as a read shows it. A failed row
    /// answers nothing.
    ///
    /// # Errors
    /// The store could not be read, or holds a value this build does not know.
    pub fn current_answer(
        &self,
        invitation: &StoredInvitation,
        hit: Option<&InvitationHit>,
        left_out: &[i64],
    ) -> Result<Option<Answer>, StoreError> {
        let answered = self.answered_hit(invitation, hit, left_out)?;
        let hit = hit.or(answered.as_ref());
        let live = |row: &CalendarOutboxRow| {
            row.state != CalendarOutboxState::Failed && !left_out.contains(&row.id)
        };
        let by_message = (self.invitation_rows(invitation)?.into_iter())
            .filter(live)
            .find_map(|row| match row.change {
                Some(CalendarChange::Respond { answer, .. }) => Some((row.id, answer)),
                _ => None,
            });
        let whole_series = hit.is_some_and(|hit| hit.scope == ChangeScope::Series);
        let by_event = match hit {
            Some(hit) => self.live_answer_over(&hit.event, left_out, whole_series)?,
            None => None,
        };
        let newest = by_message
            .into_iter()
            .chain(by_event)
            .max_by_key(|(row, _)| *row);
        if let Some((_, answer)) = newest {
            return Ok(Some(answer));
        }
        match self.settled(invitation, hit)? {
            Settled::Recorded(answer, _) | Settled::Shown(answer) => return Ok(Some(answer)),
            Settled::Open => {}
        }
        let one_event = hit.filter(|hit| hit.scope == ChangeScope::One);
        Ok(one_event.and_then(|hit| answer_of(hit.event.my_response)))
    }

    /// What settles `invitation`'s answer when no live row does. An answer recorded by mail
    /// stays: the calendar may never show it. One recorded through the calendar stays while the
    /// stored copy of its event holds the same answer or none (needs action, none, organizer).
    /// For a whole series, the copy's answer is the one every occurrence that still takes place
    /// holds (`shown_response`); the record also stays when those occurrences hold differing
    /// responses (`shown_response` returns `None`). A copy with no answer says nothing of the
    /// answer sent: a re-read clears a sent row after `CLEAR_AFTER_REREADS` re-reads even when
    /// the copy never shows its change. A copy that holds a different answer (accepted,
    /// tentative or declined) is the confirmed answer and replaces the record. Once the sent row
    /// has cleared, that answer is a later one, given from the calendar or elsewhere, or an older
    /// one the copy still holds because the answer sent never showed in it: declined, then an
    /// acceptance the copy never shows before `CLEAR_AFTER_REREADS` re-reads clear its row,
    /// settles as declined. A repeat of the recorded answer is then not already given, and is
    /// sent again.
    fn settled(
        &self,
        invitation: &StoredInvitation,
        hit: Option<&InvitationHit>,
    ) -> Result<Settled, StoreError> {
        let Some((answer, by)) = invitation.answered else {
            return Ok(Settled::Open);
        };
        let recorded = Settled::Recorded(answer, by);
        let Some(hit) = hit.filter(|_| by == AnsweredBy::Calendar) else {
            return Ok(recorded);
        };
        match self.shown_response(hit)?.and_then(answer_of) {
            Some(shown) if shown != answer => Ok(Settled::Shown(shown)),
            _ => Ok(recorded),
        }
    }

    /// The response the stored copy of `hit` holds, without the outbox drawn over it: a
    /// one-event hit's own; for a whole series, the one response every occurrence that still
    /// takes place holds, `None` when they differ or none does.
    fn shown_response(&self, hit: &InvitationHit) -> Result<Option<Response>, StoreError> {
        let series = (hit.scope == ChangeScope::Series)
            .then_some(hit.event.series_remote.as_deref())
            .flatten();
        let mut stmt = self.conn.prepare(SHOWN_RESPONSES)?;
        let responses = stmt
            .query_map(params![hit.event.calendar_id, hit.event.id, series], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(match responses.as_slice() {
            [one] => Response::parse(one),
            _ => None,
        })
    }
}

/// Whether `row` answers `invitation`'s message: its snapshot names the message's remote id.
pub(super) fn replies_to(row: &CalendarOutboxRow, invitation: &StoredInvitation) -> bool {
    matches!(
        &row.change,
        Some(CalendarChange::Respond { invitation: Some(reply), .. })
            if reply.message_remote == invitation.message_remote
    )
}

/// The answer a stored event's own response is; none when it is no answer.
fn answer_of(response: Response) -> Option<Answer> {
    match response {
        Response::Accepted => Some(Answer::Accepted),
        Response::Tentative => Some(Answer::Tentative),
        Response::Declined => Some(Answer::Declined),
        Response::NeedsAction | Response::None | Response::Organizer => None,
    }
}

/// What a stored event's own response says of the invitation's answer.
fn held(response: Response) -> InvitationAnswer {
    match answer_of(response) {
        Some(answer) => InvitationAnswer::Answered {
            answer,
            by: AnsweredBy::Calendar,
        },
        None if response == Response::NeedsAction => InvitationAnswer::NeedsReply,
        None => InvitationAnswer::NotRecorded,
    }
}

/// The hints for an answer to `invitation`; none when its stored event `hit` takes the answer.
/// Google answers by mail to the organizer when the invitation lists the account, and warns
/// when it does not; Microsoft 365 warns that no stored event is the one the request points to.
#[must_use]
pub fn invitation_hints(
    invitation: &StoredInvitation,
    hit: Option<&InvitationHit>,
) -> InvitationHints {
    if hit.is_some() {
        return InvitationHints::default();
    }
    match invitation.account_kind {
        AccountKind::Gmail if invitation.attendee.is_some() => InvitationHints {
            email_to: invitation.organizer.clone(),
            warning: None,
        },
        AccountKind::Gmail => InvitationHints {
            email_to: None,
            warning: Some(InvitationWarning::NotListed),
        },
        AccountKind::M365 => InvitationHints {
            email_to: None,
            warning: Some(InvitationWarning::NoEvent),
        },
    }
}
