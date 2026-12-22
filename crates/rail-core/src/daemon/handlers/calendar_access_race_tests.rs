//! `calendar.disable` against calendar changes in flight, through a real daemon over a store the
//! test seeds before the daemon starts: a change planned while the calendar was on is queued
//! before the flag goes off, so the disable drops it with the rest; a change planned after it
//! is refused. `queue_gate` holds a change between its plan and its queue write. The offline
//! provider has no calendar, so no calendar task runs and nothing sends the rows; the child
//! `reenable_tests` runs one and turns the calendar on again.

mod reenable_tests;

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use jiff::Timestamp;
use tokio::sync::oneshot;

use super::calendar_access::in_its_own_task;
use super::calendar_disable_tests::{disable, rows_of};
use super::calendar_edit_tests::{create, create_request, delete, delete_request, organized};
use super::calendar_read_tests::{LOS_ANGELES, WORK, account};
use super::calendar_respond_tests::{DAY, answer_to, event_id, invitation, nine, respond};
use crate::calendar::event::{EventChanges, TextChange};
use crate::calendar::model::{Answer, CalendarWindow};
use crate::config::load;
use crate::daemon::context::SaveGate;
use crate::daemon::splits_runtime::SplitRuntime;
use crate::daemon::{Connector, DaemonClient, ServeConfig};
use crate::ops::op::CalendarUpdate;
use crate::ops::{
    CalendarDisableResponse, CalendarUpdateRequest, CalendarWriteResponse, ErrorCode, OpError,
    Untrusted, WriteScope,
};
use crate::paths::Paths;
use crate::provider::mock::calendar::own_calendar;
use crate::store::Store;
use crate::store::calendar::{CalendarOutcome, CalendarWrite};
use crate::test_support::{daemon_context, logged, start_daemon};

/// How long a test lets the disable run before it lets the held change go: without the calendar
/// gate the disable ends first, and with it the disable waits.
const DISABLE_WAIT: Duration = Duration::from_secs(2);

/// Time for a request to reach the calendar gate and wait there.
const SETTLE: Duration = Duration::from_millis(300);

/// How long a test waits for what must happen: only broken code uses it up.
const PATIENCE: Duration = Duration::from_secs(10);

/// A daemon whose calendar changes stop at `gate` between their plan and their queue write.
struct Gated {
    _tmp: tempfile::TempDir,
    paths: Paths,
    client: DaemonClient,
    _daemon: tokio::task::JoinHandle<Result<(), OpError>>,
    gate: Arc<SaveGate>,
    splits: Arc<SplitRuntime>,
    account_id: i64,
    calendar_id: i64,
    standup: i64,
    budget: i64,
}

/// What `seed` stored: the ids of the account, its calendar, the stand-up and the budget sync.
struct Seeded {
    account_id: i64,
    calendar_id: i64,
    standup: i64,
    budget: i64,
}

/// Store "work" with one calendar, `primary`, holding an invitation to the stand-up and the
/// budget sync the account organizes, read over the week around the Monday.
fn seed(paths: &Paths) -> Seeded {
    let mut store = Store::open(&paths.db_file()).unwrap();
    let work = load(&paths.config_file()).unwrap().accounts[0].clone();
    let account_id = store.upsert_account(&work).unwrap();
    let list = CalendarWrite::Calendars {
        account_id,
        calendars: vec![own_calendar("primary")],
    };
    let CalendarOutcome::Calendars(ids) = store.calendar_write(&list, nine()).unwrap() else {
        panic!("a calendars write answers its ids");
    };
    let at = |second: i64| Timestamp::from_second(second).unwrap();
    let window = CalendarWindow {
        from: at(nine() - 7 * DAY),
        to: at(nine() + 7 * DAY),
    };
    let events = CalendarWrite::Events {
        calendar_id: ids[0],
        window,
        events: vec![invitation("standup"), organized("budget")],
    };
    store.calendar_write(&events, nine()).unwrap();
    Seeded {
        account_id,
        calendar_id: ids[0],
        standup: event_id(&store, "standup"),
        budget: event_id(&store, "budget"),
    }
}

/// A daemon over the account "work" with its calendar on and `seed`'s store, its queue gate
/// armed.
async fn gated() -> Gated {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::all_in(tmp.path());
    std::fs::create_dir_all(&paths.config_dir).unwrap();
    let config = format!(
        "[general]\nsecrets = \"file\"\n{}",
        account("work", WORK, true)
    );
    std::fs::write(paths.config_file(), config).unwrap();
    let seeded = seed(&paths);
    let (ctx, _urls) = daemon_context(&paths);
    let gate = ctx.queue_gate.clone();
    gate.armed.store(true, Ordering::SeqCst);
    let splits = ctx.splits.clone();
    let daemon = start_daemon(ctx, ServeConfig::default()).await;
    let client = Connector::new(paths.clone(), Arc::new(|| Ok(())))
        .connect()
        .await
        .unwrap();
    Gated {
        _tmp: tmp,
        paths,
        client,
        _daemon: daemon,
        gate,
        splits,
        account_id: seeded.account_id,
        calendar_id: seeded.calendar_id,
        standup: seeded.standup,
        budget: seeded.budget,
    }
}

/// A new title for event `id` alone (the budget sync's), read in Los Angeles, with no grace,
/// under `token`.
fn retitle(id: i64, token: &str) -> CalendarUpdateRequest {
    let title = TextChange {
        before: Untrusted::new("Event budget".into()),
        after: "Budget review".into(),
    };
    CalendarUpdateRequest {
        event: id,
        scope: WriteScope::One,
        base_etag: None,
        changes: EventChanges {
            title: Some(title),
            ..EventChanges::default()
        },
        zone: LOS_ANGELES.into(),
        replaces: None,
        grace: false,
        client_token: token.into(),
    }
}

async fn update(
    client: &DaemonClient,
    request: &CalendarUpdateRequest,
) -> Result<CalendarWriteResponse, OpError> {
    client.call::<CalendarUpdate>(request).await
}

/// Run `change` until it reaches its queue write, start a disable, give the disable
/// `DISABLE_WAIT`, then let the change go; the change's answer and the disable's.
async fn planned_then_disabled<T: Send + 'static>(
    h: &Gated,
    change: impl Future<Output = T> + Send + 'static,
) -> (T, CalendarDisableResponse) {
    let change = tokio::spawn(change);
    tokio::time::timeout(Duration::from_secs(5), h.gate.reached.notified())
        .await
        .expect("the change reached its queue write");
    let client = h.client.clone();
    let mut off = tokio::spawn(async move { disable(&client).await });
    let early = tokio::time::timeout(DISABLE_WAIT, &mut off).await.ok();
    h.gate.release.notify_one();
    let changed = change.await.unwrap();
    let answer = match early {
        Some(done) => done.unwrap(),
        None => off.await.unwrap(),
    };
    (changed, answer)
}

#[tokio::test]
async fn a_create_planned_before_a_disable_is_dropped_with_it() {
    let h = gated().await;
    let client = h.client.clone();
    let request = create_request(h.calendar_id, "t1");

    let (created, answer) =
        planned_then_disabled(&h, async move { create(&client, &request).await }).await;

    assert_eq!(
        rows_of(&h.paths, h.account_id),
        0,
        "a change planned before the disable is not left queued"
    );
    assert!(created.is_ok(), "{created:?}");
    assert_eq!(
        answer.dropped, 1,
        "the disable drops the change it waited for"
    );
}

#[tokio::test]
async fn a_deletion_planned_before_a_disable_is_dropped_with_it() {
    let h = gated().await;
    let client = h.client.clone();
    let request = delete_request(h.budget, WriteScope::One, "t1");

    let (deleted, answer) =
        planned_then_disabled(&h, async move { delete(&client, &request).await }).await;

    assert_eq!(
        rows_of(&h.paths, h.account_id),
        0,
        "a change planned before the disable is not left queued"
    );
    assert!(deleted.is_ok(), "{deleted:?}");
    assert_eq!(
        answer.dropped, 1,
        "the disable drops the change it waited for"
    );
}

#[tokio::test]
async fn an_update_planned_before_a_disable_is_dropped_with_it() {
    let h = gated().await;
    let client = h.client.clone();
    let request = retitle(h.budget, "t1");

    let (updated, answer) =
        planned_then_disabled(&h, async move { update(&client, &request).await }).await;

    assert_eq!(
        rows_of(&h.paths, h.account_id),
        0,
        "a change planned before the disable is not left queued"
    );
    assert!(updated.is_ok(), "{updated:?}");
    assert_eq!(
        answer.dropped, 1,
        "the disable drops the change it waited for"
    );
}

#[tokio::test]
async fn an_answer_planned_before_a_disable_is_dropped_with_it() {
    let h = gated().await;
    let client = h.client.clone();
    let request = answer_to(h.standup, Answer::Accepted);

    let (answered, answer) =
        planned_then_disabled(&h, async move { respond(&client, &request).await }).await;

    assert_eq!(
        rows_of(&h.paths, h.account_id),
        0,
        "a change planned before the disable is not left queued"
    );
    assert!(answered.is_ok(), "{answered:?}");
    assert_eq!(
        answer.dropped, 1,
        "the disable drops the change it waited for"
    );
}

#[tokio::test]
async fn a_create_after_a_disable_is_refused_and_queues_nothing() {
    let h = gated().await;
    h.gate.armed.store(false, Ordering::SeqCst);

    disable(&h.client).await;
    let created = create(&h.client, &create_request(h.calendar_id, "t2")).await;

    let refused = created.expect_err("a create after the disable is refused");
    assert_eq!(refused.code, ErrorCode::NotFound, "{refused:?}");
    assert_eq!(
        rows_of(&h.paths, h.account_id),
        0,
        "a refused create queues nothing"
    );
}

/// A create that comes while a disable waits for one already planned waits behind it. Planned
/// before the flag is off, it would queue its row after the disable deleted the rest.
#[tokio::test]
async fn a_create_that_comes_while_a_disable_waits_is_not_left_queued() {
    let h = gated().await;
    let creating = |token: &str| {
        let (client, request) = (h.client.clone(), create_request(h.calendar_id, token));
        tokio::spawn(async move { create(&client, &request).await })
    };
    let first = creating("t1");
    tokio::time::timeout(PATIENCE, h.gate.reached.notified())
        .await
        .expect("the first create reached its queue write");
    let client = h.client.clone();
    let mut off = tokio::spawn(async move { disable(&client).await });
    tokio::time::sleep(SETTLE).await;
    let second = creating("t2");
    tokio::time::sleep(SETTLE).await;

    h.gate.release.notify_one();
    let early = tokio::time::timeout(DISABLE_WAIT, &mut off).await;
    // A second create that was planned stands at its queue write: let it go too.
    h.gate.release.notify_one();
    let (first, second) = (first.await.unwrap(), second.await.unwrap());
    if early.is_err() {
        off.await.unwrap();
    }

    assert!(first.is_ok(), "{first:?}");
    let left = rows_of(&h.paths, h.account_id);
    assert_eq!(left, 0, "nothing stays queued; the second: {second:?}");
}

/// Every config write waits its turn, behind split setup for one. A disable that waits for it
/// holds up no calendar change: a create goes on, and the disable then drops it with the rest.
#[tokio::test]
async fn a_disable_that_waits_to_write_the_config_holds_up_no_change() {
    let h = gated().await;
    h.gate.armed.store(false, Ordering::SeqCst);
    let turn = h.splits.editing.lock().await;
    let epoch = h.splits.control_epoch();
    let client = h.client.clone();
    let off = tokio::spawn(async move { disable(&client).await });
    // The config write closes the split gate first: from then on the disable waits for its turn.
    tokio::time::timeout(PATIENCE, h.splits.epoch_changed(epoch))
        .await
        .expect("the disable reached the config write");

    let request = create_request(h.calendar_id, "t1");
    let created = tokio::time::timeout(PATIENCE, create(&h.client, &request)).await;
    drop(turn);
    let answer = off.await.unwrap();

    let created = created.expect("the create does not wait for the disable");
    assert!(created.is_ok(), "{created:?}");
    assert_eq!(answer.dropped, 1, "the disable drops the change");
    assert_eq!(rows_of(&h.paths, h.account_id), 0, "nothing stays queued");
}

/// A disable ends its work also when the client that asked goes away while it waits. With the
/// flag off and a change left in the queue, turning the calendar on again would send that change.
#[tokio::test]
async fn a_disable_whose_client_goes_away_still_drops_the_changes() {
    let h = gated().await;
    let (client, request) = (h.client.clone(), create_request(h.calendar_id, "t1"));
    let creating = tokio::spawn(async move { create(&client, &request).await });
    tokio::time::timeout(PATIENCE, h.gate.reached.notified())
        .await
        .expect("the create reached its queue write");
    let connector = Connector::new(h.paths.clone(), Arc::new(|| Ok(())));
    let leaving = connector.connect().await.unwrap();
    let epoch = h.splits.control_epoch();
    let off = tokio::spawn(async move { disable(&leaving).await });
    tokio::time::timeout(PATIENCE, h.splits.epoch_changed(epoch))
        .await
        .expect("the disable reached the config write");

    // The task holds the client's only handle: its connection closes with the task.
    off.abort();
    assert!(off.await.unwrap_err().is_cancelled(), "no answer came");
    tokio::time::sleep(SETTLE).await;
    h.gate.release.notify_one();
    let created = creating.await.unwrap();

    assert!(created.is_ok(), "{created:?}");
    let emptied = tokio::time::timeout(PATIENCE, async {
        while rows_of(&h.paths, h.account_id) > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    assert!(emptied.await.is_ok(), "the change is left in the queue");
    let config = load(&h.paths.config_file()).unwrap();
    assert!(!config.accounts[0].calendar, "the calendar is off");
}

/// Nobody reads the answer of a disable whose client went away: the log keeps its error. A client
/// that still waits gets the error itself, and the log says nothing.
#[test]
fn the_error_of_a_disable_is_logged_only_when_its_client_went_away() {
    let (waited, log) = logged(async {
        let (go, held) = oneshot::channel::<()>();
        let (ending, ended) = oneshot::channel();
        let left = in_its_own_task(async move {
            held.await.unwrap();
            ending.send(()).unwrap();
            Err(OpError::internal("nobody waits"))
        });
        // Polled once, then dropped: the request goes away while its disable still runs.
        assert!(tokio::time::timeout(Duration::ZERO, left).await.is_err());
        go.send(()).unwrap();
        // The task ends in the same step, and this runtime runs one task at a time.
        ended.await.unwrap();
        in_its_own_task(async { Err(OpError::internal("a client waits")) }).await
    });

    assert!(log.contains("nobody waits"), "{log:?}");
    assert!(!log.contains("a client waits"), "{log:?}");
    assert_eq!(waited.unwrap_err().message, "a client waits");
}

/// A defect that stops the task does not leave the client without an answer.
#[tokio::test]
async fn a_disable_that_panics_answers_an_internal_error() {
    let answer = in_its_own_task(async { panic!("a defect") }).await;

    let error = answer.unwrap_err();
    assert_eq!(error.code, ErrorCode::Internal, "{error:?}");
    assert_eq!(
        error.message,
        "the task that turns the calendar off stopped"
    );
}
