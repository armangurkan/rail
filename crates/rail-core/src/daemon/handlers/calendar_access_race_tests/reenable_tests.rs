//! A calendar turned on again after a change raced its disable sends nothing of that change,
//! through a real daemon whose calendar task runs over a `MockCalendar`. The change waits at
//! `queue_gate` between its plan and its queue write while the disable starts. The calendar is
//! then turned on again through the sign-in, and the test waits until the new task has read its
//! calendar list, which a task does only after it sent what was due. The provider's calls from
//! before the new enable do not count: the task that ran before the disable may send the change
//! as soon as it is queued. A create made after the new enable is the control: it is sent.

use std::future::Future;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::Timestamp;

use super::super::calendar_access_tests::{
    CODE, GOOGLE_LIST, Harness, WORK, browser, enable, google_calendars, granted_all, harness_with,
    mount_list, wait,
};
use super::super::calendar_disable_tests::{disable, rows_of};
use super::super::calendar_edit_tests::{create, create_request, delete, delete_request};
use super::super::calendar_respond_tests::{DAY, HALF_HOUR, answer_to, event_id, respond};
use super::{DISABLE_WAIT, retitle, update};
use crate::auth::unix_now;
use crate::calendar::model::{Answer, CalendarWindow, RemoteEvent, Response};
use crate::config::load;
use crate::daemon::DaemonClient;
use crate::daemon::context::SaveGate;
use crate::ops::{OpError, PendingState, WriteScope};
use crate::paths::Paths;
use crate::provider::mock::MockProvider;
use crate::provider::mock::calendar::{CalendarCall, MockCalendar, own_calendar, timed_event};
use crate::store::Store;
use crate::store::calendar::{CalendarOutcome, CalendarWrite};
use crate::store::calendar_outbox::CalendarOutboxState;
use crate::test_support::mock_factory;

/// How long a test waits for what must happen: only broken code uses it up.
const PATIENCE: Duration = Duration::from_secs(10);
/// The pause between two looks at a state a test waits for.
const LOOK: Duration = Duration::from_millis(20);

/// The store ids of the account, its calendar, the stand-up and the budget sync.
#[derive(Clone, Copy)]
struct Ids {
    account_id: i64,
    calendar_id: i64,
    standup: i64,
    budget: i64,
}

/// The calendar changes a provider received, by kind.
#[derive(Debug, Default, PartialEq, Eq)]
struct Sent {
    creates: usize,
    updates: usize,
    deletions: usize,
    answers: usize,
}

/// What a test saw: the changes the provider received after the new enable, whether the
/// disable was still running when the held change went on, the change's answer, the changes
/// the disable left queued, and the creates the provider received for the control.
struct Seen {
    after_enable: Sent,
    waited: bool,
    changed: Result<(), OpError>,
    left: i64,
    control: usize,
}

/// The stand-up the account was invited to and the budget sync it organizes, a day from now, so
/// that every pass's window holds them. The budget sync has the version an update needs.
fn events() -> Vec<RemoteEvent> {
    let start = unix_now() + DAY;
    let standup = RemoteEvent {
        my_response: Response::NeedsAction,
        ..timed_event("standup", start, start + HALF_HOUR)
    };
    let budget = RemoteEvent {
        my_response: Response::Organizer,
        etag: Some("v1".into()),
        ..timed_event("budget", start, start + HALF_HOUR)
    };
    vec![standup, budget]
}

/// Store the account "work" with one calendar, `primary`, holding `events`.
fn seed(paths: &Paths, events: Vec<RemoteEvent>) -> Ids {
    std::fs::create_dir_all(paths.db_file().parent().unwrap()).unwrap();
    let mut store = Store::open(&paths.db_file()).unwrap();
    let work = load(&paths.config_file()).unwrap().accounts[0].clone();
    let account_id = store.upsert_account(&work).unwrap();
    let list = CalendarWrite::Calendars {
        account_id,
        calendars: vec![own_calendar("primary")],
    };
    let now = unix_now();
    let CalendarOutcome::Calendars(ids) = store.calendar_write(&list, now).unwrap() else {
        panic!("a calendars write answers its ids");
    };
    let at = |second: i64| Timestamp::from_second(second).unwrap();
    let window = CalendarWindow {
        from: at(now),
        to: at(now + 7 * DAY),
    };
    let calendar_id = ids[0];
    let write = CalendarWrite::Events {
        calendar_id,
        window,
        events,
    };
    store.calendar_write(&write, now).unwrap();
    Ids {
        account_id,
        calendar_id,
        standup: event_id(&store, "standup"),
        budget: event_id(&store, "budget"),
    }
}

/// A daemon over "work" with its calendar on, the store `seed` wrote, and a calendar task over
/// `mock`, which holds the same calendar and events; its queue gate armed.
async fn started(mock: &MockCalendar) -> (Harness, Arc<SaveGate>, Ids) {
    let held = events();
    mock.seed_calendar(own_calendar("primary"));
    for event in &held {
        mock.seed_event("primary", event.clone());
    }
    let provider = MockProvider::new().with_calendar(mock.clone());
    let slot = Arc::new(Mutex::new(None));
    let kept = slot.clone();
    let on = format!("{WORK}calendar = true\n");
    let h = harness_with(&on, granted_all(), move |paths, ctx| {
        let ids = seed(paths, held);
        ctx.queue_gate.armed.store(true, Ordering::SeqCst);
        *kept.lock().unwrap() = Some((ctx.queue_gate.clone(), ids));
        ctx.with_provider_factory(mock_factory(&provider))
    })
    .await;
    let (gate, ids) = slot.lock().unwrap().take().unwrap();
    (h, gate, ids)
}

/// Run `change` to its queue write, start a disable, give it `DISABLE_WAIT`, then let the change
/// go and wait for both. Whether the disable was still running when the change went on, and the
/// change's answer.
async fn raced<F>(h: &Harness, gate: &SaveGate, change: F) -> (bool, F::Output)
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let change = tokio::spawn(change);
    tokio::time::timeout(PATIENCE, gate.reached.notified())
        .await
        .expect("the change reached its queue write");
    let client = h.client.clone();
    let mut off = tokio::spawn(async move { disable(&client).await });
    let early = tokio::time::timeout(DISABLE_WAIT, &mut off).await.ok();
    gate.release.notify_one();
    let changed = change.await.unwrap();
    let waited = early.is_none();
    match early {
        Some(done) => done.unwrap(),
        None => off.await.unwrap(),
    };
    (waited, changed)
}

/// The calendar changes `mock` received so far, by kind.
fn sent(mock: &MockCalendar) -> Sent {
    Sent {
        creates: mock.creates().len(),
        updates: mock.updates().len(),
        deletions: mock.deletes().len(),
        answers: mock.responds().len(),
    }
}

/// The changes `now` counts that `before` did not.
fn since(now: Sent, before: &Sent) -> Sent {
    Sent {
        creates: now.creates - before.creates,
        updates: now.updates - before.updates,
        deletions: now.deletions - before.deletions,
        answers: now.answers - before.answers,
    }
}

/// How many times `mock` was asked for its calendar list.
fn listings(mock: &MockCalendar) -> usize {
    let calls = mock.calls();
    calls
        .iter()
        .filter(|(call, _)| *call == CalendarCall::Calendars)
        .count()
}

/// Look at `done` every `LOOK` until it holds; fails, naming `what`, after `PATIENCE`.
async fn until(what: &str, done: impl Fn() -> bool) {
    let looked = tokio::time::timeout(PATIENCE, async {
        while !done() {
            tokio::time::sleep(LOOK).await;
        }
    });
    assert!(looked.await.is_ok(), "{what} did not happen");
}

/// Turn the calendar on again through the sign-in, as `rail calendar enable` does.
async fn enabled_again(h: &mut Harness) {
    mount_list(&h.server, GOOGLE_LIST, google_calendars()).await;
    let begun = enable(&h.client, "work").await.unwrap();
    browser(&mut h.urls, &format!("code={CODE}")).await;
    let finished = wait(&h.client, &begun.id, 10).await;
    assert!(
        matches!(finished.state, PendingState::Done { .. }),
        "{finished:?}"
    );
}

/// Once the new task stored the calendar list again, create an event in it, and wait until its
/// row is sent; the creates the provider received meanwhile.
async fn control(h: &Harness, mock: &MockCalendar, account_id: i64) -> usize {
    let db = h.paths.db_file();
    let calendars = || {
        Store::open_reader(&db)
            .unwrap()
            .calendars(account_id)
            .unwrap()
    };
    until("a store of the calendar list", || !calendars().is_empty()).await;
    let before = mock.creates().len();
    let request = create_request(calendars()[0].id, "after");
    create(&h.client, &request).await.unwrap();
    let went = || {
        let rows = Store::open_reader(&db)
            .unwrap()
            .calendar_writes(&[account_id]);
        let row = rows
            .unwrap()
            .into_iter()
            .find(|row| row.client_token == "after");
        row.is_none_or(|row| row.state == CalendarOutboxState::Sent)
    };
    until("the send of the create made after the enable", went).await;
    mock.creates().len() - before
}

/// Race the change `change` makes with a disable, turn the calendar on again, wait until the new
/// task read its calendar list, then run the control.
async fn reenabled_after<F>(change: impl FnOnce(DaemonClient, Ids) -> F) -> Seen
where
    F: Future<Output = Result<(), OpError>> + Send + 'static,
{
    let mock = MockCalendar::new();
    let (mut h, gate, ids) = started(&mock).await;
    let (waited, changed) = raced(&h, &gate, change(h.client.clone(), ids)).await;
    let left = rows_of(&h.paths, ids.account_id);
    let (before, listed) = (sent(&mock), listings(&mock));
    enabled_again(&mut h).await;
    until("a read of the calendar list after the enable", || {
        listings(&mock) > listed
    })
    .await;
    let after_enable = since(sent(&mock), &before);
    gate.armed.store(false, Ordering::SeqCst);
    let control = control(&h, &mock, ids.account_id).await;
    Seen {
        after_enable,
        waited,
        changed,
        left,
        control,
    }
}

#[track_caller]
fn assert_nothing_old_sent(seen: &Seen) {
    assert_eq!(
        seen.after_enable,
        Sent::default(),
        "the calendar on again sends nothing planned before the disable"
    );
    assert!(
        seen.waited,
        "the disable waited for the change planned before it"
    );
    assert_eq!(seen.left, 0, "the disable left no change queued");
    assert!(seen.changed.is_ok(), "{:?}", seen.changed);
    assert_eq!(
        seen.control, 1,
        "a create made after the enable is sent once"
    );
}

#[tokio::test]
async fn a_create_planned_before_a_disable_is_not_sent_after_the_calendar_is_on_again() {
    let seen = reenabled_after(|client, ids| async move {
        let request = create_request(ids.calendar_id, "t1");
        create(&client, &request).await.map(drop)
    })
    .await;

    assert_nothing_old_sent(&seen);
}

#[tokio::test]
async fn an_update_planned_before_a_disable_is_not_sent_after_the_calendar_is_on_again() {
    let seen = reenabled_after(|client, ids| async move {
        update(&client, &retitle(ids.budget, "t1")).await.map(drop)
    })
    .await;

    assert_nothing_old_sent(&seen);
}

#[tokio::test]
async fn a_deletion_planned_before_a_disable_is_not_sent_after_the_calendar_is_on_again() {
    let seen = reenabled_after(|client, ids| async move {
        let request = delete_request(ids.budget, WriteScope::One, "t1");
        delete(&client, &request).await.map(drop)
    })
    .await;

    assert_nothing_old_sent(&seen);
}

#[tokio::test]
async fn an_answer_planned_before_a_disable_is_not_sent_after_the_calendar_is_on_again() {
    let seen = reenabled_after(|client, ids| async move {
        let request = answer_to(ids.standup, Answer::Accepted);
        respond(&client, &request).await.map(drop)
    })
    .await;

    assert_nothing_old_sent(&seen);
}
