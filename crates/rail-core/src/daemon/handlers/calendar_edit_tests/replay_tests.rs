//! A new event's request sent again after its row left the outbox: answered with the event its
//! first try made when sync stored it, else queued again under that try's key, never a second
//! key; and refused when another save already holds that key. The check looks only in the
//! request's calendar, finds a repeating event by its series id, and names the event's own id.

use std::collections::BTreeSet;

use jiff::Timestamp;

use super::super::calendar_read_tests::{WORK, account};
use super::super::calendar_respond_tests::{DAY, nine};
use super::{
    Edits, Held, create, create_request, draft, edits, organized, rows, token, weekly, work_with,
    written,
};
use crate::auth::unix_now;
use crate::calendar::event::{Repeat, RepeatEnd, RepeatEvery};
use crate::calendar::model::{CalendarWindow, RemoteEvent};
use crate::ops::{CalendarCreateRequest, ErrorCode, EventDraft};
use crate::provider::mock::calendar::own_calendar;
use crate::store::Store;
use crate::store::calendar::{CalendarOutcome, CalendarWrite};
use crate::store::calendar_outbox::{CalendarOutboxOutcome, CalendarOutboxWrite};

/// The account's queued create `id` claimed and marked sent, as the sender does.
fn sent(d: &Edits, account: i64, id: i64) {
    let mut store = Store::open(&d.paths.db_file()).unwrap();
    let now = unix_now();
    let claim = CalendarWrite::Outbox(CalendarOutboxWrite::Claim {
        account_id: account,
    });
    let CalendarOutcome::Outbox(claimed) = store.calendar_write(&claim, now).unwrap() else {
        panic!("a claim answers with the outbox's outcome");
    };
    assert!(matches!(*claimed, CalendarOutboxOutcome::Claimed(Some(ref row)) if row.id == id));
    let sent = CalendarWrite::Outbox(CalendarOutboxWrite::Sent { id, found: None });
    store.calendar_write(&sent, now).unwrap();
}

/// A re-read of `calendar` that stores `events`, as a pass does; it judges the sent rows.
fn reread(d: &Edits, calendar: i64, events: Vec<RemoteEvent>) {
    let mut store = Store::open(&d.paths.db_file()).unwrap();
    let at = |second| Timestamp::from_second(second).unwrap();
    let window = CalendarWindow {
        from: at(nine() - 30 * DAY),
        to: at(nine() + 30 * DAY),
    };
    let write = CalendarWrite::Events {
        calendar_id: calendar,
        window,
        events,
    };
    store.calendar_write(&write, unix_now()).unwrap();
}

/// The id of the event stored under `remote` in `calendar`.
fn stored_event(d: &Edits, calendar: i64, remote: &str) -> i64 {
    let store = Store::open_reader(&d.paths.db_file()).unwrap();
    let sql = "SELECT id FROM events WHERE calendar_id = ?1 AND remote_id = ?2";
    (store.conn())
        .query_row(sql, rusqlite::params![calendar, remote], |r| r.get(0))
        .unwrap()
}

#[tokio::test]
async fn a_create_replayed_after_sync_stored_its_event_answers_that_event_and_queues_nothing() {
    let (d, held) = work_with(Vec::new()).await;
    let request = create_request(held.calendar, "tok-replay");
    let first = create(&d.client, &request).await.unwrap();
    let [row] = rows(&d, held.account).try_into().unwrap();
    let key = row.create_key.clone().unwrap();
    sent(&d, held.account, first.row.row);
    reread(&d, held.calendar, vec![organized(&key)]);
    assert!(
        rows(&d, held.account).is_empty(),
        "the re-read stored the event and cleared the row"
    );
    let event = stored_event(&d, held.calendar, &key);

    let again = create(&d.client, &request).await;

    assert_eq!(
        again,
        Ok(written(event, "tok-replay")),
        "the replay names the stored event"
    );
    assert_eq!(rows(&d, held.account), [], "nothing is queued");
}

#[tokio::test]
async fn a_create_replayed_after_its_row_left_unshown_sends_its_first_key() {
    let (d, held) = work_with(Vec::new()).await;
    let request = create_request(held.calendar, "tok-replay");
    let first = create(&d.client, &request).await.unwrap();
    let [row] = rows(&d, held.account).try_into().unwrap();
    let key = row.create_key.clone().unwrap();
    sent(&d, held.account, first.row.row);
    reread(&d, held.calendar, Vec::new());
    reread(&d, held.calendar, Vec::new());
    assert_eq!(
        rows(&d, held.account),
        [],
        "the second re-read cleared the row"
    );

    let again = create(&d.client, &request).await;

    let keys: Vec<_> = (rows(&d, held.account).into_iter())
        .map(|row| (row.create_key, row.event_remote))
        .collect();
    assert_eq!(keys, [(Some(key.clone()), Some(key))], "{again:?}");
}

#[tokio::test]
async fn a_new_events_key_is_drawn_from_its_account_calendar_and_token() {
    let (d, held) = work_with(Vec::new()).await;
    assert_eq!(held.account, 1);

    let answer = create(&d.client, &create_request(held.calendar, "tok-replay")).await;

    let [row] = rows(&d, held.account).try_into().unwrap();
    let key = "ka3rldfgt41qf6oth797u5pqvk";
    assert_eq!(
        (row.create_key, row.event_remote),
        (Some(key.into()), Some(key.into())),
        "{answer:?}"
    );
}

#[tokio::test]
async fn a_create_replayed_after_a_replacement_took_its_key_queues_nothing_more() {
    let (d, held) = work_with(Vec::new()).await;
    let first = create(&d.client, &create_request(held.calendar, "tok-first")).await;
    let [r1] = rows(&d, held.account).try_into().unwrap();
    let again = CalendarCreateRequest {
        replaces: Some(token(r1.id, "tok-first")),
        ..create_request(held.calendar, "tok-second")
    };
    let second = create(&d.client, &again).await;
    let [r2] = rows(&d, held.account).try_into().unwrap();
    assert_ne!(r2.id, r1.id, "{first:?} {second:?}");

    let replay = create(&d.client, &create_request(held.calendar, "tok-first")).await;

    assert_eq!(replay.map_err(|e| e.code), Err(ErrorCode::Store));
    assert_eq!(r2.create_key, r1.create_key, "it holds the first key");
    let left = rows(&d, held.account);
    assert_eq!(left, [r2], "only the replacement is queued");
}

/// `request` created and its row marked sent, as the sender does; its create key.
async fn sent_create(d: &Edits, account: i64, request: &CalendarCreateRequest) -> String {
    let first = create(&d.client, request).await.unwrap();
    let [row] = rows(d, account).try_into().unwrap();
    sent(d, account, first.row.row);
    row.create_key.unwrap()
}

/// The Google account "work" after an account "home", with calendars "a", "b" and "primary",
/// and four events in "a": so its id, its primary calendar's, its first row's and the next
/// event's all differ.
async fn distinct_ids() -> (Edits, Held) {
    let accounts = [
        account("home", "home@example.com", false),
        account("work", WORK, true),
    ];
    edits(&accounts, |s| {
        s.account("home");
        let work = s.account("work");
        let names = ["a", "b", "primary"].map(own_calendar).to_vec();
        let calendars = s.calendars(work, names);
        let held = ["held-1", "held-2", "held-3", "held-4"].map(organized);
        let events = s.events(calendars[0], held.to_vec());
        Held {
            account: work,
            calendar: calendars[2],
            events,
        }
    })
    .await
}

#[tokio::test]
async fn a_create_replayed_while_only_another_calendar_holds_its_key_is_queued_again() {
    let (d, (work, primary, team)) = edits(&[account("work", WORK, true)], |s| {
        let work = s.account("work");
        let ids = s.calendars(work, vec![own_calendar("primary"), own_calendar("team")]);
        (work, ids[0], ids[1])
    })
    .await;
    let request = create_request(primary, "tok-replay");
    let key = sent_create(&d, work, &request).await;
    reread(&d, primary, Vec::new());
    reread(&d, primary, Vec::new());
    reread(&d, team, vec![organized(&key)]);
    assert_eq!(rows(&d, work), [], "the row left unshown");

    let again = create(&d.client, &request).await;

    let queued = rows(&d, work);
    let keys: Vec<_> = (queued.iter())
        .map(|row| (row.create_key.clone(), row.event_remote.clone()))
        .collect();
    let expected = [(Some(key.clone()), Some(key))];
    assert_eq!(
        keys, expected,
        "queued again, not the other calendar's: {again:?}"
    );
    assert_eq!(again, Ok(written(queued[0].id, "tok-replay")));
}

#[tokio::test]
async fn a_repeating_create_replayed_after_sync_stored_its_occurrences_answers_the_first() {
    let (d, held) = work_with(Vec::new()).await;
    let every_week = Repeat {
        every: RepeatEvery::Weekly,
        end: RepeatEnd::Never,
    };
    let request = CalendarCreateRequest {
        draft: EventDraft {
            repeat: Some(every_week),
            ..draft()
        },
        ..create_request(held.calendar, "tok-replay")
    };
    let key = sent_create(&d, held.account, &request).await;
    let occurrence = |days: i64| RemoteEvent {
        series_remote: Some(key.clone()),
        ..weekly(&format!("{key}_{days}"), days)
    };
    reread(&d, held.calendar, vec![occurrence(0), occurrence(7)]);
    assert_eq!(
        rows(&d, held.account),
        [],
        "the occurrences cleared the row"
    );
    let first = stored_event(&d, held.calendar, &format!("{key}_0"));

    let again = create(&d.client, &request).await;

    assert_eq!(
        again,
        Ok(written(first, "tok-replay")),
        "the first occurrence"
    );
    assert_eq!(rows(&d, held.account), [], "nothing is queued");
}

#[tokio::test]
async fn a_replay_answered_from_the_store_names_the_events_own_id() {
    let (d, held) = distinct_ids().await;
    let request = create_request(held.calendar, "tok-replay");
    let first = create(&d.client, &request).await.unwrap();
    let [row] = rows(&d, held.account).try_into().unwrap();
    let key = row.create_key.clone().unwrap();
    sent(&d, held.account, first.row.row);
    reread(&d, held.calendar, vec![organized(&key)]);
    assert_eq!(rows(&d, held.account), [], "the re-read cleared the row");
    let event = stored_event(&d, held.calendar, &key);
    let ids = [held.account, held.calendar, row.id, event];
    let distinct: BTreeSet<i64> = ids.into_iter().collect();
    assert_eq!(
        distinct.len(),
        ids.len(),
        "the account, the calendar, the row and the event share an id"
    );

    let again = create(&d.client, &request).await;

    assert_eq!(
        again,
        Ok(written(event, "tok-replay")),
        "the answer does not name the event's own id"
    );
}
