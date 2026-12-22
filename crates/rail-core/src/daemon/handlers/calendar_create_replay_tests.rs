//! A new event's request sent again on a new connection after sync cleared its row, through a
//! daemon whose calendar task sends to a counting mock (`calendar_task_fixture`): what the
//! provider receives. Rail draws a new event's key from the request's token. Google makes the
//! event under that key, so the store holds what the first try made and answers the replay
//! with it. On Microsoft 365 the key is the create's `transactionId`: the replay goes to Graph
//! again under the same one, which Graph refuses while it still knows it (the mock plays that
//! answer).

use super::calendar_edit_tests::{create, create_request, draft, written};
use super::calendar_invite_tests::{CORP, Mail, WORK_ADDRESS, primary, rows, work};
use super::calendar_respond_tests::HALF_HOUR;
use super::calendar_task_fixture::{Running, held_for_a_login, until};
use crate::auth::unix_now;
use crate::ops::{CalendarCreateRequest, EventDraft, EventTimes};
use crate::provider::ProviderError;
use crate::provider::calendar::Created;
use crate::provider::mock::calendar::MockCalendar;
use crate::provider::mock::calendar_edit::CreateCall;
use crate::store::Store;
use crate::store::calendar_outbox::{CalendarOutboxRow, CalendarOutboxState};

const TOKEN: &str = "tok-replay";
const HOUR: i64 = 3_600;
/// The Microsoft 365 account's primary calendar.
const CORP_CALENDAR: &str = "AAMkCal";
/// The words Graph gives a `transactionId` it still knows.
const DUPLICATE: &str = "ErrorDuplicateTransactionId: the transaction id is already in use";

/// Every create the provider received: its key and its guests' addresses.
type Posted = Vec<(String, Vec<String>)>;

/// The account `name`, holding no mail, with its primary calendar `remote`; its id.
fn with_primary(name: &'static str, remote: &'static str) -> impl FnOnce(&mut Mail) -> i64 {
    move |m| {
        let account = m.account(name, "t1", &[]);
        m.calendar(account, primary(remote), Vec::new());
        account
    }
}

/// A daemon over `accounts` whose account `name` has its primary calendar `remote`, listed by
/// the provider with no event, its calendar task held for a login (`held_for_a_login`); the
/// account's id and the calendar's store id.
async fn held(
    accounts: &[String],
    name: &'static str,
    remote: &'static str,
) -> (Running, [i64; 2]) {
    let calendar = MockCalendar::new();
    calendar.seed_calendar(primary(remote));
    let (r, account) = held_for_a_login(accounts, calendar, with_primary(name, remote)).await;
    let store = Store::open_reader(&r.daemon.paths.db_file()).unwrap();
    let calendars = store.calendars(account).unwrap();
    let [stored] = calendars.as_slice() else {
        panic!("one stored calendar: {calendars:?}");
    };
    let ids = [account, stored.id];
    (r, ids)
}

/// `create_request`'s draft, with its one guest, for calendar `calendar` and starting tomorrow:
/// inside the window a pass reads, since a pass keeps only the events the provider lists in it.
fn tomorrow(calendar: i64) -> CalendarCreateRequest {
    let start = (unix_now() / HOUR + 24) * HOUR;
    let times = EventTimes::Timed {
        starts_at: start,
        ends_at: start + HALF_HOUR,
    };
    let draft = EventDraft { times, ..draft() };
    CalendarCreateRequest {
        draft,
        ..create_request(calendar, TOKEN)
    }
}

/// `request`'s first try, made and cleared; its key. Its row is queued while the task waits
/// for a login, and the mock is told to make the event under the row's key: Google's id for a
/// new event is its key. `sync.now` wakes the task, which sends the row, then passes and reads
/// the event back; the re-read clears the row.
async fn made_and_cleared(r: &Running, account: i64, request: &CalendarCreateRequest) -> String {
    let first = create(&r.daemon.client, request).await;
    let queued = rows(&r.daemon, account);
    let [row] = queued.as_slice() else {
        panic!("one row for the first try: {first:?} {queued:?}");
    };
    let key = row
        .create_key
        .clone()
        .expect("a new event's row holds its key");
    r.calendar.set_created_id(&key);
    r.pass().await;
    let what = "the create was sent and a re-read cleared it";
    until(what, || rows(&r.daemon, account).is_empty()).await;
    key
}

/// Every create the provider received, as `Posted`.
fn posted(r: &Running) -> Posted {
    let posted = |call: CreateCall| {
        let guests = call.draft.guests.into_iter().map(|guest| guest.address);
        (call.key, guests.collect())
    };
    r.calendar.creates().into_iter().map(posted).collect()
}

/// The store id of the event sync stored under `remote` in calendar `calendar`.
fn stored_event(r: &Running, calendar: i64, remote: &str) -> i64 {
    let store = Store::open_reader(&r.daemon.paths.db_file()).unwrap();
    let sql = "SELECT id FROM events WHERE calendar_id = ?1 AND remote_id = ?2";
    let params = rusqlite::params![calendar, remote];
    let found = store.conn().query_row(sql, params, |row| row.get(0));
    found.expect("sync stored the new event under its key")
}

/// Google, the whole way. The replay comes on a new connection after sync stored the event and
/// cleared its row: it is answered with that event, and after two more passes the provider has
/// received one create, the first try's, with the guest. Google mails the guests once for each
/// create it makes (one POST with `sendUpdates=all`, `provider/gcal`), so one create with the
/// guest is one set of guest notices.
#[tokio::test]
async fn a_google_create_replayed_on_a_new_connection_after_sync_cleared_it_posts_once() {
    let (mut r, [account, calendar]) = held(&[work()], "work", WORK_ADDRESS).await;
    let request = tomorrow(calendar);
    let key = made_and_cleared(&r, account, &request).await;
    let event = stored_event(&r, calendar, &key);
    r.reconnect().await;

    let again = create(&r.daemon.client, &request).await;
    r.sent_what_was_queued().await;

    let once = vec![(key, vec!["dana@example.com".to_string()])];
    assert_eq!((again, posted(&r)), (Ok(written(event, TOKEN)), once));
}

/// The events the provider holds in calendar `remote`, by id.
fn made(r: &Running, remote: &str) -> Vec<String> {
    let events = r.calendar.with(|book| book.events.get(remote).cloned());
    let ids = events
        .unwrap_or_default()
        .into_iter()
        .map(|event| event.remote_id);
    ids.collect()
}

/// Microsoft 365: the store check does not answer a replay, so the replay is queued again under
/// the same key, the create's `transactionId`. The mock refuses it as Graph refuses one it
/// still knows, the lookup by the key finds the event the first try made, and the row settles
/// on it and clears: two posts under one key, one event, no row left. The mock refuses the
/// second post whatever its key, so the one event is the mock's part and the equal keys are
/// Rail's. The mock made that event under the key's own text, which a Graph id never is, so the
/// store holds an event under the key: on Microsoft 365 that says nothing, and the replay still
/// goes to Graph.
#[tokio::test]
async fn a_graph_create_replayed_after_sync_cleared_it_reuses_its_key_and_finds_the_first_event() {
    let (mut r, [account, calendar]) = held(&[CORP.to_string()], "corp", CORP_CALENDAR).await;
    let request = tomorrow(calendar);
    let key = made_and_cleared(&r, account, &request).await;
    r.reconnect().await;
    let duplicate = ProviderError::permanent("Microsoft 365 refused the request (HTTP 400)");
    r.calendar
        .queue_create(Created::Taken(duplicate.with_detail(DUPLICATE.into())));

    let again = create(&r.daemon.client, &request).await;
    let failed = |row: &CalendarOutboxRow| row.state == CalendarOutboxState::Failed;
    let what = "the replay's row cleared or failed";
    until(what, || rows(&r.daemon, account).iter().all(failed)).await;

    let keys: Vec<_> = posted(&r).into_iter().map(|(key, _)| key).collect();
    let left: Vec<_> = (rows(&r.daemon, account).into_iter())
        .map(|row| (row.state, row.last_error))
        .collect();
    let end = (keys, made(&r, CORP_CALENDAR), left);
    assert_eq!(
        end,
        (vec![key.clone(), key.clone()], vec![key], vec![]),
        "{again:?}"
    );
}
