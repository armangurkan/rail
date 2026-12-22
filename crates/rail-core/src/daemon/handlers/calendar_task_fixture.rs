//! A daemon whose calendar task runs over a counting mock: the shared fixture of the tests that
//! follow a calendar write from the daemon's request to what the provider receives. The store
//! is seeded as `invited` seeds it. Every account's provider is one `MockProvider` whose
//! calendar is the test's `MockCalendar`, which records every read and every answer, create,
//! update and delete it receives. Mail's first pass waits in its first listing for longer than
//! any test runs, so it neither stores nor deletes a message (a pass over the mock's empty
//! mailbox would delete the seeded ones), and mail's outbox has nothing queued: of the account's
//! tasks, only the calendar task acts on what a test seeds and reads.

use std::sync::Arc;
use std::time::Duration;

use super::calendar_invite_tests::{Invited, Mail, invited_over};
use crate::daemon::Connector;
use crate::ops::SyncNowRequest;
use crate::ops::op::SyncNow;
use crate::provider::ProviderError;
use crate::provider::mock::MockProvider;
use crate::provider::mock::calendar::{CalendarCall, MockCalendar};
use crate::test_support::mock_factory;

/// How long mail's listing of its first page takes: longer than any test runs.
const MAIL_HELD: Duration = Duration::from_secs(24 * 60 * 60);
/// The longest wait for the calendar task before a test fails.
const TASK_WAIT: Duration = Duration::from_secs(10);
/// How often a wait looks again.
const LOOK_EVERY: Duration = Duration::from_millis(20);

/// The daemon and the calendar its calendar task reads and writes.
pub(super) struct Running {
    pub(super) daemon: Invited,
    pub(super) calendar: MockCalendar,
}

/// A daemon over a config of `accounts` and a store `seed` wrote before it started, whose
/// accounts' calendar is `calendar`; the seed's answer. The calendar task starts with the
/// daemon and passes at once, and a pass replaces the stored calendars and events with the
/// ones `calendar` lists: give it those the seed stored, as the provider would list them.
pub(super) async fn running<T>(
    accounts: &[String],
    calendar: MockCalendar,
    seed: impl FnOnce(&mut Mail) -> T,
) -> (Running, T) {
    let mail = MockProvider::new().with_calendar(calendar.clone());
    mail.with(|mailbox| mailbox.page_delay = MAIL_HELD);
    let (daemon, answer) = invited_over(accounts, mock_factory(&mail), seed).await;
    (Running { daemon, calendar }, answer)
}

/// `running`, whose calendar task's first pass is refused for a login. Waits until that pass
/// began; the task then sends no row queued after this returns until `sync.now` wakes it
/// (`Running::pass`), so a test can set up the provider for a row before it is sent.
pub(super) async fn held_for_a_login<T>(
    accounts: &[String],
    calendar: MockCalendar,
    seed: impl FnOnce(&mut Mail) -> T,
) -> (Running, T) {
    let login = ProviderError::NeedsAuth { detail: None };
    calendar.fail_next(CalendarCall::Calendars, login);
    let (r, answer) = running(accounts, calendar, seed).await;
    until("the first pass began", || r.passes_begun() > 0).await;
    (r, answer)
}

impl Running {
    /// The client's connection dropped and a new one made, as a client does when it lost a
    /// reply; the calls after this go over the new one.
    pub(super) async fn reconnect(&mut self) {
        let connector = Connector::new(self.daemon.paths.clone(), Arc::new(|| Ok(())));
        let fresh = connector.connect().await.unwrap();
        drop(std::mem::replace(&mut self.daemon.client, fresh));
    }

    /// How many passes the calendar task has begun: each begins with a read of the list.
    pub(super) fn passes_begun(&self) -> usize {
        let calls = self.calendar.calls();
        let lists = calls
            .iter()
            .filter(|(call, _)| *call == CalendarCall::Calendars);
        lists.count()
    }

    /// Wake every account with `sync.now`, as `rail sync` does, and wait until the calendar
    /// task has begun a pass after this call.
    pub(super) async fn pass(&self) {
        let begun = self.passes_begun();
        let now = SyncNowRequest {
            account: None,
            watch: false,
        };
        self.daemon.client.call::<SyncNow>(&now).await.unwrap();
        let what = "the calendar task began a pass after sync.now";
        until(what, || self.passes_begun() > begun).await;
    }

    /// Two passes after this call. Each turn of the task sends what is due, then passes; the
    /// second pass's turn began after the first pass began, so after this call, and its sends
    /// saw every row queued before this call.
    pub(super) async fn sent_what_was_queued(&self) {
        self.pass().await;
        self.pass().await;
    }
}

/// Until `done`, looked at every `LOOK_EVERY`; the test fails after `TASK_WAIT`, naming `what`.
pub(super) async fn until(what: &str, done: impl Fn() -> bool) {
    let waited = tokio::time::timeout(TASK_WAIT, async {
        while !done() {
            tokio::time::sleep(LOOK_EVERY).await;
        }
    })
    .await;
    assert!(waited.is_ok(), "not within {TASK_WAIT:?}: {what}");
}
