//! A new event's request sent again after its row left the outbox: answered with the event its
//! first try made when sync stored it, else queued again under that try's key, never a second
//! key; and refused when another save already holds that key.

use jiff::Timestamp;

use super::super::calendar_respond_tests::{DAY, nine};
use super::{Edits, create, create_request, organized, rows, token, work_with, written};
use crate::auth::unix_now;
use crate::calendar::model::{CalendarWindow, RemoteEvent};
use crate::ops::{CalendarCreateRequest, ErrorCode};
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
