//! An answer with a note to an invitation in mail that names no stored event, sent through Graph
//! by the calendar task, when Graph already holds that answer (given in Outlook, say): a try that
//! failed at a read before the post sent nothing, so the next try posts the note; a try whose post
//! may have reached Graph is not posted again.

use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::sync::watch;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::calendar::CalendarTask;
use super::calendar_send_graph_tests::{
    EVENT, NOTE, REFUSED_TRIES, graph_parts, noted, notes_posted, turn,
};
use super::calendar_send_tests::{Rig, Watch, passed, reply};
use super::manager::retry_delay;
use crate::calendar::change::{CalendarChange, InvitationReply};
use crate::calendar::model::Answer;
use crate::provider::graph::fixtures::ROOT;
use crate::provider::http::RetryPolicy;
use crate::store::calendar_outbox::{CalendarOutboxState, NewCalendarWrite};

/// The invitation's message in Microsoft 365.
const MESSAGE: &str = "AAMkADmsg1=";
/// The message the invitation came in; the harness's store holds no message, so no answer is
/// recorded on one.
const INVITATION_MESSAGE: i64 = 1;

/// The invitation in `MESSAGE`, which named no event when it was read.
fn invitation() -> InvitationReply {
    InvitationReply {
        message_remote: MESSAGE.into(),
        thread_remote: None,
        invitation_id: None,
        uid: None,
        sequence: 0,
        recurrence_id: None,
        organizer: Some("boss@example.org".into()),
        attendee: Some("me@example.com".into()),
        summary: Some("Planning".into()),
        event_remote: None,
        reply_id: "<reply-1@example.com>".into(),
    }
}

/// An accept, with the note, of the invitation in mail, whose row names no event, due `at`.
fn accept_from_mail(at: i64) -> NewCalendarWrite {
    NewCalendarWrite {
        change: CalendarChange::Respond {
            answer: Answer::Accepted,
            comment: Some(NOTE.into()),
            notify: true,
            invitation: Some(invitation()),
        },
        event_id: None,
        event_remote: None,
        message_id: Some(INVITATION_MESSAGE),
        client_token: format!("invited-{at}"),
        ..reply(EVENT, at)
    }
}

fn message_path() -> String {
    format!("{ROOT}/me/messages/{MESSAGE}")
}

fn event_path() -> String {
    format!("{ROOT}/me/events/{EVENT}")
}

/// Every try of one read as `RetryPolicy::quick()` makes them.
fn quick_tries() -> u64 {
    u64::from(RetryPolicy::quick().attempts)
}

/// Fake Graph: the invitation's message expands to `EVENT`, which holds the user's answer as
/// accepted; every accept is taken.
async fn graph_with_the_invitation() -> MockServer {
    let server = MockServer::start().await;
    let expanded = json!({"id": MESSAGE, "event": {"id": EVENT}});
    Mock::given(method("GET"))
        .and(path(message_path()))
        .respond_with(ResponseTemplate::new(StatusCode::OK).set_body_json(expanded))
        .mount(&server)
        .await;
    let accepted = json!({"responseStatus": {"response": "accepted"}, "responseRequested": true});
    Mock::given(method("GET"))
        .and(path(event_path()))
        .respond_with(ResponseTemplate::new(StatusCode::OK).set_body_json(accepted))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{}/accept", event_path())))
        .respond_with(ResponseTemplate::new(StatusCode::ACCEPTED))
        .mount(&server)
        .await;
    server
}

/// The first `times` GETs of `at` answered with `status`, ahead of their usual answer.
async fn refuse_reads(server: &MockServer, at: String, status: StatusCode, times: u64) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(ResponseTemplate::new(status))
        .up_to_n_times(times)
        .with_priority(1)
        .mount(server)
        .await;
}

/// The first `times` accepts answered with `status`, ahead of their usual answer.
async fn refuse_posts(server: &MockServer, status: StatusCode, times: u64) {
    Mock::given(method("POST"))
        .and(path(format!("{}/accept", event_path())))
        .respond_with(ResponseTemplate::new(status))
        .up_to_n_times(times)
        .with_priority(1)
        .mount(server)
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_failed_read_of_the_invitations_message_sends_the_note_on_the_next_try() {
    let server = graph_with_the_invitation().await;
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    refuse_reads(&server, message_path(), unavailable, quick_tries()).await;
    let rig = Rig::new();
    rig.seed(accept_from_mail(rig.now()));

    turn(&rig, &server, 1).await;
    let first = notes_posted(&server).await;
    tokio::time::sleep(retry_delay(1)).await;
    turn(&rig, &server, 2).await;

    assert_eq!(
        first,
        Vec::<Value>::new(),
        "the first try failed at the read"
    );
    assert_eq!(
        notes_posted(&server).await,
        [noted()],
        "the read sent nothing, so the note goes once"
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_read_of_the_event_found_keeps_the_event_and_sends_the_note_on_the_next_try() {
    let server = graph_with_the_invitation().await;
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    refuse_reads(&server, event_path(), unavailable, quick_tries()).await;
    let rig = Rig::new();
    let id = rig.seed(accept_from_mail(rig.now()));

    turn(&rig, &server, 1).await;
    let failed = rig.row(id).unwrap();
    let first = notes_posted(&server).await;
    tokio::time::sleep(retry_delay(1)).await;
    turn(&rig, &server, 2).await;

    assert_eq!(
        first,
        Vec::<Value>::new(),
        "the first try failed at the read"
    );
    assert_eq!(
        notes_posted(&server).await,
        [noted()],
        "the read sent nothing, so the note goes once"
    );
    assert_eq!(
        (failed.event_remote.as_deref(), failed.inflight_at),
        (Some(EVENT), None),
        "the failed try left the event it found on the row, and no claim"
    );
}

#[tokio::test(start_paused = true)]
async fn a_message_read_refused_for_a_login_releases_the_row_unclaimed_and_sends_the_note_after_it()
{
    let server = graph_with_the_invitation().await;
    let refused = StatusCode::UNAUTHORIZED;
    refuse_reads(&server, message_path(), refused, REFUSED_TRIES).await;
    let rig = Rig::new();
    let id = rig.seed(accept_from_mail(rig.now()));
    let mut board = Watch::new(&rig.h.board);
    let (stop, stopped) = watch::channel(false);
    let task = tokio::spawn(CalendarTask::new(graph_parts(&rig, &server)).run(stopped));

    board.until(0, |c| c.needs_auth).await;
    let released = rig.row(id).unwrap();
    let before_login = notes_posted(&server).await;
    rig.h.wake.notify_one();
    board.until(1, passed(1)).await;
    stop.send(true).unwrap();
    task.await.unwrap();

    assert_eq!(
        before_login,
        Vec::<Value>::new(),
        "a refused read posts nothing"
    );
    assert_eq!(
        notes_posted(&server).await,
        [noted()],
        "the read sent nothing, so the note goes once after the login"
    );
    assert_eq!(
        (released.state, released.inflight_at),
        (CalendarOutboxState::Pending, None),
        "the refused login released the row without its claim"
    );
}

#[tokio::test(start_paused = true)]
async fn an_accept_from_mail_whose_post_may_have_reached_graph_is_not_posted_again() {
    let server = graph_with_the_invitation().await;
    refuse_posts(&server, StatusCode::SERVICE_UNAVAILABLE, 1).await;
    let rig = Rig::new();
    let id = rig.seed(accept_from_mail(rig.now()));

    turn(&rig, &server, 1).await;
    tokio::time::sleep(retry_delay(1)).await;
    turn(&rig, &server, 2).await;

    assert_eq!(
        notes_posted(&server).await,
        [noted()],
        "the post may have reached Graph, so the next try takes Graph's accept as it"
    );
    let row = rig.row(id).unwrap();
    assert_eq!(
        row.state,
        CalendarOutboxState::Sent,
        "the next try ran and took Graph's accept as its own: {row:?}"
    );
}
