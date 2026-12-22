//! The rows the event writes queue: a new event with the key its request's token gives it, and
//! a change or a deletion naming the stored event, its series and its UID.

use sha2::{Digest, Sha256};

use super::super::calendar_edit_checks::{Edited, NewIn};
use super::super::calendar_respond::event_start;
use crate::calendar::change::{CalendarChange, ChangeScope};
use crate::calendar::event::{EventChanges, EventDraft, EventTimes};
use crate::config::AccountKind;
use crate::ops::{CalendarCreateRequest, CalendarUpdateRequest, OpError, UNDO_GRACE, WriteScope};
use crate::store::Store;
use crate::store::calendar_outbox::NewCalendarWrite;

/// The characters a new event's key is made of: lower case, since Microsoft 365 matches the
/// key without regard to case.
const CREATE_KEY_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuv0123456789";
/// How many characters a new event's key has.
const CREATE_KEY_CHARS: usize = 26;
/// What the hash behind a new event's key starts with. `v1` names this derivation: a request
/// sent again must get the key its first try sent, so it never changes once shipped.
const CREATE_KEY_DOMAIN: &[u8] = b"rail.calendar.create_key.v1";

/// A new event's key, from its account's store id, its calendar's remote id and the request's
/// client token. It hashes, with SHA-256, `CREATE_KEY_DOMAIN`, then each of the three as its
/// length (8 bytes, big-endian) and its UTF-8 bytes, the id written as decimal digits. Each of the
/// digest's first `CREATE_KEY_CHARS` bytes picks a character of `CREATE_KEY_ALPHABET` by its low
/// five bits. A request sent again after its row left the outbox gets the same key.
fn create_key(account_id: i64, calendar_remote: &str, client_token: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(CREATE_KEY_DOMAIN);
    let account = account_id.to_string();
    for field in [
        account.as_bytes(),
        calendar_remote.as_bytes(),
        client_token.as_bytes(),
    ] {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field);
    }
    let digest = hash.finalize();
    (digest.iter().take(CREATE_KEY_CHARS))
        .map(|byte| char::from(CREATE_KEY_ALPHABET[usize::from(byte & 0x1f)]))
        .collect()
}

/// The new event's row: in the calendar `target` names, with the key `create_key` gives it,
/// which is also the event's id on a Google account; labelled with its title and started at its
/// start.
pub(super) fn new_event(
    target: &NewIn<'_>,
    (draft, zone): (EventDraft, String),
    request: &CalendarCreateRequest,
    now: i64,
) -> NewCalendarWrite {
    let key = create_key(
        target.account_id,
        &target.stored.remote_id,
        &request.client_token,
    );
    let (starts_at, start_date) = draft_start(&draft.times);
    NewCalendarWrite {
        account_id: target.account_id,
        label: draft.title.clone(),
        change: CalendarChange::Create {
            draft,
            zone,
            text: request.text.clone(),
        },
        scope: ChangeScope::One,
        calendar_remote: target.stored.remote_id.clone(),
        event_id: None,
        event_remote: (target.account.kind == AccountKind::Gmail).then(|| key.clone()),
        series_remote: None,
        starts_at,
        start_date,
        not_before: not_before(request.grace, now),
        client_token: request.client_token.clone(),
        message_id: None,
        ical_uid: None,
        create_key: Some(key),
    }
}

/// The stored event a request's new event already became, when sync stored it and cleared its
/// row before the request came again: its id. Only on Google, whose event id is the create key,
/// and only for a new event that takes no other's place, whose key is its own token's.
pub(super) fn made_before(
    store: &Store,
    target: &NewIn<'_>,
    request: &CalendarCreateRequest,
) -> Result<Option<i64>, OpError> {
    if target.account.kind != AccountKind::Gmail || request.replaces.is_some() {
        return Ok(None);
    }
    let key = create_key(
        target.account_id,
        &target.stored.remote_id,
        &request.client_token,
    );
    Ok(store.event_made_under(target.stored.id, &key)?)
}

/// The row of `change` to `target`'s event for `scope`, queued with `client_token` (with
/// `grace` at `now`): it names the event, its series whatever the scope so one series' rows go
/// in order, and its UID, and is labelled and started as the event shows.
pub(super) fn change_row(
    target: &Edited<'_>,
    change: CalendarChange,
    scope: WriteScope,
    (grace, now): (bool, i64),
    client_token: &str,
) -> NewCalendarWrite {
    let event = &target.shown.detail.event;
    let (starts_at, start_date) = event_start(&event.time);
    NewCalendarWrite {
        account_id: target.account_id,
        change,
        scope: change_scope(scope),
        calendar_remote: target.stored.remote_id.clone(),
        event_id: Some(event.id),
        event_remote: Some(event.remote_id.clone()),
        series_remote: event.series_remote.clone(),
        label: event.summary.clone(),
        starts_at,
        start_date,
        not_before: not_before(grace, now),
        client_token: client_token.to_string(),
        message_id: None,
        ical_uid: target.ical_uid.clone(),
        create_key: None,
    }
}

/// The row of a change to `target`'s event: the request's version for one occurrence and none
/// for a whole series, whatever was sent; labelled with the new title, else the event's, and
/// started at the new start, else the event's.
pub(super) fn update_row(
    target: &Edited<'_>,
    (changes, zone): (EventChanges, String),
    request: &CalendarUpdateRequest,
    now: i64,
) -> NewCalendarWrite {
    let base_etag = match request.scope {
        WriteScope::One => request.base_etag.clone(),
        WriteScope::Series => None,
    };
    let title = (changes.title.as_ref()).map(|title| title.after.clone());
    let starts = (changes.times.as_ref()).map(|times| draft_start(&times.after));
    let change = CalendarChange::Update {
        base_etag,
        changes,
        zone,
    };
    let grace = (request.grace, now);
    let row = change_row(target, change, request.scope, grace, &request.client_token);
    let label = title.unwrap_or_else(|| row.label.clone());
    let (starts_at, start_date) = starts.unwrap_or_else(|| (row.starts_at, row.start_date.clone()));
    NewCalendarWrite {
        label,
        starts_at,
        start_date,
        ..row
    }
}

fn change_scope(scope: WriteScope) -> ChangeScope {
    match scope {
        WriteScope::One => ChangeScope::One,
        WriteScope::Series => ChangeScope::Series,
    }
}

/// A new or changed event's start as a row keeps it: Unix seconds, or the first day.
pub(super) fn draft_start(times: &EventTimes) -> (Option<i64>, Option<String>) {
    match times {
        EventTimes::Timed { starts_at, .. } => (Some(*starts_at), None),
        EventTimes::AllDay { start_date, .. } => (None, Some(start_date.clone())),
    }
}

/// When a row queued at `now` may be sent: then, or after `UNDO_GRACE` with `grace`.
fn not_before(grace: bool, now: i64) -> i64 {
    if !grace {
        return now;
    }
    now.saturating_add(i64::try_from(UNDO_GRACE.as_secs()).unwrap_or(i64::MAX))
}
