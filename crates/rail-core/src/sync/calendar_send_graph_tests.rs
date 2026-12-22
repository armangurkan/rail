//! An answer with a note sent through Graph by the calendar task: a try whose read of Graph's
//! answer failed, or whose post Graph refused, sent nothing, so the next try posts the note; a
//! try cut short after a claim, or whose post may have reached Graph, still takes Graph's answer
//! as its own.

use std::sync::Arc;

use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::sync::watch;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::calendar::{CalendarParts, CalendarTask};
use super::calendar_send_tests::{Rig, Watch, passed, reply};
use super::manager::retry_delay;
use crate::calendar::change::CalendarChange;
use crate::calendar::model::Answer;
use crate::config::AccountKind;
use crate::provider::graph::GraphCalendar;
use crate::provider::graph::fixtures::{ROOT, api_untimed};
use crate::provider::http::{Dialect, RetryPolicy};
use crate::store::calendar_outbox::{CalendarOutboxState, CalendarOutboxWrite, NewCalendarWrite};

pub(super) const EVENT: &str = "AAMkADev1=";
pub(super) const NOTE: &str = "running late";

/// An accept, with the note, of `EVENT`, due `at`.
fn accept(at: i64) -> NewCalendarWrite {
    NewCalendarWrite {
        change: CalendarChange::Respond {
            answer: Answer::Accepted,
            comment: Some(NOTE.into()),
            notify: true,
            invitation: None,
        },
        ..reply(EVENT, at)
    }
}

/// Fake Graph: the read of `EVENT`'s answer fails on every try of the first send (as many as
/// `RetryPolicy::quick()` makes), then shows the user's answer as accepted; an accept is taken.
async fn graph() -> MockServer {
    let server = MockServer::start().await;
    let event = format!("{ROOT}/me/events/{EVENT}");
    let first_send = u64::from(RetryPolicy::quick().attempts);
    Mock::given(method("GET"))
        .and(path(event.clone()))
        .respond_with(ResponseTemplate::new(StatusCode::SERVICE_UNAVAILABLE))
        .up_to_n_times(first_send)
        .with_priority(1)
        .mount(&server)
        .await;
    let accepted = json!({"responseStatus": {"response": "accepted"}, "responseRequested": true});
    Mock::given(method("GET"))
        .and(path(event.clone()))
        .respond_with(ResponseTemplate::new(StatusCode::OK).set_body_json(accepted))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{event}/accept")))
        .respond_with(ResponseTemplate::new(StatusCode::ACCEPTED))
        .mount(&server)
        .await;
    server
}

/// Run the calendar task over Graph at `server` until the board shows `passes` passes, then
/// stop it.
pub(super) async fn turn(rig: &Rig, server: &MockServer, passes: u64) {
    let api = api_untimed(&format!("{}{ROOT}/", server.uri()));
    let calendar = GraphCalendar::new(api.with_dialect(Dialect::GraphCalendar));
    let parts = CalendarParts {
        calendar: Arc::new(calendar),
        ..rig.parts(AccountKind::M365)
    };
    let mut board = Watch::new(&rig.h.board);
    let (stop, stopped) = watch::channel(false);
    let task = tokio::spawn(CalendarTask::new(parts).run(stopped));
    board.until(passes, passed(passes)).await;
    stop.send(true).unwrap();
    task.await.unwrap();
}

/// The bodies of the accepts Graph received, in order.
pub(super) async fn notes_posted(server: &MockServer) -> Vec<Value> {
    let requests = server.received_requests().await.unwrap();
    requests
        .iter()
        .filter(|r| r.method.as_str() == "POST" && r.url.path().ends_with("/accept"))
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_read_that_failed_before_the_post_sends_the_note_on_the_next_try() {
    let server = graph().await;
    let rig = Rig::new();
    rig.seed(accept(rig.now()));

    turn(&rig, &server, 1).await;
    tokio::time::sleep(retry_delay(1)).await;
    turn(&rig, &server, 2).await;

    assert_eq!(
        notes_posted(&server).await,
        [json!({"sendResponse": true, "comment": NOTE})],
        "the note goes once"
    );
}

#[tokio::test(start_paused = true)]
async fn a_try_cut_short_after_its_claim_still_takes_the_held_answer_as_its_own() {
    let server = graph().await;
    let rig = Rig::new();
    rig.seed(accept(rig.now()));
    rig.claim();

    turn(&rig, &server, 1).await;
    tokio::time::sleep(retry_delay(1)).await;
    turn(&rig, &server, 2).await;

    assert_eq!(
        notes_posted(&server).await,
        Vec::<Value>::new(),
        "an earlier claim may have posted the note, so Graph's accept is taken as it"
    );
}

/// The tries of one read refused for a login: the first, then the one after its token refresh.
pub(super) const REFUSED_TRIES: u64 = 2;

/// Fake Graph: the first read of `EVENT`'s answer is refused for a login on both its tries,
/// then the read shows the user's answer as accepted; an accept is taken.
async fn graph_refusing_a_login() -> MockServer {
    let server = MockServer::start().await;
    let event = format!("{ROOT}/me/events/{EVENT}");
    Mock::given(method("GET"))
        .and(path(event.clone()))
        .respond_with(ResponseTemplate::new(StatusCode::UNAUTHORIZED))
        .up_to_n_times(REFUSED_TRIES)
        .with_priority(1)
        .mount(&server)
        .await;
    let accepted = json!({"responseStatus": {"response": "accepted"}, "responseRequested": true});
    Mock::given(method("GET"))
        .and(path(event.clone()))
        .respond_with(ResponseTemplate::new(StatusCode::OK).set_body_json(accepted))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{event}/accept")))
        .respond_with(ResponseTemplate::new(StatusCode::ACCEPTED))
        .mount(&server)
        .await;
    server
}

/// The task's parts for the Microsoft 365 account, over Graph at `server`.
pub(super) fn graph_parts(rig: &Rig, server: &MockServer) -> CalendarParts {
    let api = api_untimed(&format!("{}{ROOT}/", server.uri()));
    let calendar = GraphCalendar::new(api.with_dialect(Dialect::GraphCalendar));
    CalendarParts {
        calendar: Arc::new(calendar),
        ..rig.parts(AccountKind::M365)
    }
}

#[tokio::test(start_paused = true)]
async fn a_read_refused_for_a_login_sends_the_note_once_after_the_login() {
    let server = graph_refusing_a_login().await;
    let rig = Rig::new();
    rig.seed(accept(rig.now()));
    let mut board = Watch::new(&rig.h.board);
    let (stop, stopped) = watch::channel(false);
    let task = tokio::spawn(CalendarTask::new(graph_parts(&rig, &server)).run(stopped));

    board.until(0, |c| c.needs_auth).await;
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
        [json!({"sendResponse": true, "comment": NOTE})],
        "the read sent nothing, so the note goes once after the login"
    );
}

/// Fake Graph: it holds the user's answer as accepted (given in Outlook, say), refuses the
/// first `times` accepts with `status`, and takes the later ones.
async fn graph_refusing_the_post(status: StatusCode, times: u64) -> MockServer {
    let server = MockServer::start().await;
    let event = format!("{ROOT}/me/events/{EVENT}");
    let accepted = json!({"responseStatus": {"response": "accepted"}, "responseRequested": true});
    Mock::given(method("GET"))
        .and(path(event.clone()))
        .respond_with(ResponseTemplate::new(StatusCode::OK).set_body_json(accepted))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{event}/accept")))
        .respond_with(ResponseTemplate::new(status))
        .up_to_n_times(times)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{event}/accept")))
        .respond_with(ResponseTemplate::new(StatusCode::ACCEPTED))
        .mount(&server)
        .await;
    server
}

/// The body of an accept with the note.
pub(super) fn noted() -> Value {
    json!({"sendResponse": true, "comment": NOTE})
}

#[tokio::test(start_paused = true)]
async fn a_note_whose_post_was_refused_is_posted_again_by_a_retry() {
    let server = graph_refusing_the_post(StatusCode::FORBIDDEN, 1).await;
    let rig = Rig::new();
    let id = rig.seed(accept(rig.now()));

    turn(&rig, &server, 1).await;
    let refused = rig.row(id).unwrap();
    assert_eq!(refused.state, CalendarOutboxState::Failed, "{refused:?}");
    let again = CalendarOutboxWrite::Retry {
        id,
        client_token: refused.client_token,
    };
    rig.write(again, rig.now());
    turn(&rig, &server, 2).await;

    assert_eq!(
        notes_posted(&server).await,
        [noted(), noted()],
        "Graph took nothing of the first, so the retry posts the note"
    );
}

#[tokio::test(start_paused = true)]
async fn a_post_refused_for_a_login_sends_the_note_after_the_login() {
    let server = graph_refusing_the_post(StatusCode::UNAUTHORIZED, REFUSED_TRIES).await;
    let rig = Rig::new();
    rig.seed(accept(rig.now()));
    let mut board = Watch::new(&rig.h.board);
    let (stop, stopped) = watch::channel(false);
    let task = tokio::spawn(CalendarTask::new(graph_parts(&rig, &server)).run(stopped));

    board.until(0, |c| c.needs_auth).await;
    let refused = notes_posted(&server).await;
    rig.h.wake.notify_one();
    board.until(1, passed(1)).await;
    stop.send(true).unwrap();
    task.await.unwrap();

    assert_eq!(refused, [noted(), noted()], "both tries were refused");
    assert_eq!(
        notes_posted(&server).await,
        [noted(), noted(), noted()],
        "Graph took neither, so the note goes after the login"
    );
}

#[tokio::test(start_paused = true)]
async fn an_accept_whose_post_may_have_reached_graph_is_not_posted_again() {
    let server = graph_refusing_the_post(StatusCode::SERVICE_UNAVAILABLE, 1).await;
    let rig = Rig::new();
    let id = rig.seed(accept(rig.now()));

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
