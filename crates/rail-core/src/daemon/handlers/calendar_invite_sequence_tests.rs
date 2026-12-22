//! An invitation in mail answered, then its event answered from the calendar, then the
//! invitation answered again, all through `calendar.respond` to a daemon whose calendar task
//! sends each answer and reads the calendar again (`calendar_task_fixture`). Each answer reaches
//! the provider and leaves the outbox once a re-read shows it, before the next one is given.

use std::time::Duration;

use super::calendar_invite_tests::{
    Came, Mail, WORK_ADDRESS, answer, budget, came, primary, rows, work,
};
use super::calendar_task_fixture::{Running, running, until};
use crate::auth::unix_now;
use crate::calendar::change::CalendarChange;
use crate::calendar::model::{Answer, RemoteEvent, Response};
use crate::ops::{AnsweredBy, CalendarRespondRequest, RespondTarget};
use crate::provider::mock::calendar::{MockCalendar, timed_event};
use crate::store::Store;
use crate::store::calendar_outbox::CalendarOutboxRow;
use crate::store::invitation_read_tests::REQUEST;

const HOUR: i64 = 3_600;
/// How long each provider call takes once the last answer is given: longer than any test
/// runs, so that answer stays in the outbox, pending or sending, to be read back.
const PROVIDER_HELD: Duration = Duration::from_secs(24 * 60 * 60);

/// A queued answer: the request's outcome that names its row, the answer, the message it
/// answers, and its event's store id and provider id.
type Queued = (Came, Option<Answer>, Option<i64>, Option<(i64, String)>);

/// `REQUEST`'s event `e1`, not answered yet, tomorrow: inside the window a pass reads, since a
/// pass keeps only the events the provider lists in it.
fn meeting() -> RemoteEvent {
    let start = (unix_now() / HOUR + 24) * HOUR;
    RemoteEvent {
        time: timed_event("e1", start, start + HOUR).time,
        ..budget("e1")
    }
}

/// The events on the primary calendar: another meeting `e0`, then the invitation's `meeting`,
/// so that its store id is neither its calendar's nor its message's.
fn listed(meeting: &RemoteEvent) -> Vec<RemoteEvent> {
    let now = unix_now();
    vec![timed_event("e0", now, now + HOUR), meeting.clone()]
}

/// The account `work` with `events` on its primary calendar and the message `g1` inviting to
/// `e1`; the account's id, the message's and the event's.
fn invited_to(events: Vec<RemoteEvent>) -> impl FnOnce(&mut Mail) -> (i64, i64, i64) {
    move |m| {
        let work = m.account("work", "tg", &["g1"]);
        m.calendar(work, primary(WORK_ADDRESS), events);
        (work, m.invite("g1", REQUEST), m.event_id("e1"))
    }
}

/// `answer` from the calendar to the stored event `event` alone, with no note and no grace.
fn on_the_calendar(event: i64, answer: Answer, token: &str) -> CalendarRespondRequest {
    CalendarRespondRequest {
        target: RespondTarget::Event {
            id: event,
            series: false,
        },
        answer,
        note: None,
        grace: false,
        client_token: token.into(),
    }
}

/// Until the account's outbox is empty: the calendar task sent the answer, and a re-read
/// cleared it.
async fn cleared(r: &Running, account_id: i64) {
    let what = "the answer was sent and a re-read cleared it";
    until(what, || rows(&r.daemon, account_id).is_empty()).await;
}

/// The answers the provider received for an event: the event's provider id and the answer.
fn received(r: &Running) -> Vec<(String, Answer)> {
    let responds = r.calendar.responds().into_iter();
    responds
        .map(|call| (call.target.event_remote, call.answer))
        .collect()
}

/// The answer recorded on the invitation in message `message`, and the response the stored
/// event `event` holds.
fn settled(r: &Running, message: i64, event: i64) -> (Option<(Answer, AnsweredBy)>, Response) {
    let store = Store::open_reader(&r.daemon.paths.db_file()).unwrap();
    let invitation = store.invitation(message).unwrap();
    let shown = store.event_shown(event).unwrap();
    let held = shown.expect("the stored event").detail.event.my_response;
    (invitation.expect("the invitation").answered, held)
}

/// The account's queued rows, each as `Queued`.
fn queued_answers(r: &Running, account_id: i64) -> Vec<Queued> {
    let queued = |row: CalendarOutboxRow| {
        let answer = match row.change {
            Some(CalendarChange::Respond { answer, .. }) => Some(answer),
            _ => None,
        };
        let event = row.event_id.zip(row.event_remote);
        (Came::Queued(row.id), answer, row.message_id, event)
    };
    let held = rows(&r.daemon, account_id).into_iter();
    held.map(queued).collect()
}

/// A daemon over `invited_to(events)` whose provider lists the primary calendar with `events`.
async fn running_over(events: Vec<RemoteEvent>) -> (Running, (i64, i64, i64)) {
    let calendar = MockCalendar::new();
    calendar.seed_calendar(primary(WORK_ADDRESS));
    for event in &events {
        calendar.seed_event(WORK_ADDRESS, event.clone());
    }
    running(&[work()], calendar, invited_to(events)).await
}

/// The issue's sequence on one single event. The acceptance from mail goes to the stored event
/// through the calendar provider and is recorded on the invitation as given through the
/// calendar; the decline from the calendar reaches the provider, and a re-read stores it on the
/// event. Accepting from mail again is then queued, for that message and that event.
#[tokio::test]
async fn accepted_from_mail_declined_on_the_calendar_and_accepted_again_queues_the_acceptance() {
    let (r, (work, message, event)) = running_over(listed(&meeting())).await;
    let accepted = came(&r.daemon, &answer(message, Answer::Accepted, "tok-1")).await;
    cleared(&r, work).await;
    let decline = on_the_calendar(event, Answer::Declined, "tok-2");
    let declined = came(&r.daemon, &decline).await;
    cleared(&r, work).await;
    let both = [&accepted, &declined].map(|c| matches!(c, Came::Queued(_)));
    let before = (both, received(&r), settled(&r, message, event));
    let (yes, no) = (Answer::Accepted, Answer::Declined);
    let sent = vec![("e1".into(), yes), ("e1".into(), no)];
    let recorded = Some((yes, AnsweredBy::Calendar));
    let issue = ([true; 2], sent, (recorded, Response::Declined));
    assert_eq!(before, issue, "{accepted:?} {declined:?}");
    r.calendar.with(|book| book.delay = PROVIDER_HELD);

    let again = came(&r.daemon, &answer(message, Answer::Accepted, "tok-3")).await;

    assert!(matches!(again, Came::Queued(_)), "{again:?}");
    let to_the_event = Some((event, "e1".to_string()));
    let expected = (again, Some(Answer::Accepted), Some(message), to_the_event);
    assert_eq!(queued_answers(&r, work), vec![expected]);
}
