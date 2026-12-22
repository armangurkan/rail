//! Answering an invitation in mail through fake Microsoft Graph: the event the message expands
//! to, the event the invitation named when Graph gives none, the refusal when neither is known,
//! and whether a failed try may have reached Graph.

use reqwest::StatusCode;
use serde_json::{Value, json};
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::GraphCalendar;
use super::calendar_tests::CALENDAR;
use super::fixtures::{ROOT, api_at};
use crate::calendar::change::InvitationReply;
use crate::calendar::model::Answer;
use crate::error::ErrorClass;
use crate::provider::ProviderError;
use crate::provider::calendar::{
    CalendarProvider, InvitationOutcome, InvitationRequest, InvitationSent, Reached,
};
use crate::provider::http::Dialect;

const MESSAGE: &str = "AAMkADmsg1=";
const EVENT: &str = "AAMkADev1=";
const NAMED: &str = "AAMkADnamed=";
/// Rail's words for an id it does not send to Microsoft 365.
const BAD_ID: &str = "an id is not one Rail sends to Microsoft 365";
const NOT_ON_CALENDAR: &str = "Microsoft 365 did not put this invitation on your calendar, so Rail cannot answer it. An administrator may have turned that off; answer it in Outlook.";
/// Rail's words for an invitation a newer one replaced.
const OUTDATED: &str = "A newer invitation for this event has arrived; answer that one.";

fn writer_at(server: &MockServer) -> GraphCalendar {
    let api = api_at(&format!("{}{ROOT}/", server.uri()));
    GraphCalendar::new(api.with_dialect(Dialect::GraphCalendar))
}

/// An invitation in the message `MESSAGE` that named the event `named` when it was read.
fn invitation(named: Option<&str>) -> InvitationReply {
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
        event_remote: named.map(str::to_string),
        reply_id: "<reply-1@example.com>".into(),
    }
}

/// `answer` to `reply` from the calendar `CALENDAR`, `check_first` as given.
fn request(reply: &InvitationReply, answer: Answer, check_first: bool) -> InvitationRequest<'_> {
    InvitationRequest {
        calendar_remote: CALENDAR,
        reply,
        label: "Planning",
        starts_at: None,
        start_date: None,
        answer,
        comment: None,
        notify: true,
        check_first,
    }
}

/// The message read answered with `status` and `body`.
async fn serve_message(server: &MockServer, status: StatusCode, body: Value) {
    Mock::given(method("GET"))
        .and(path(format!("{ROOT}/me/messages/{MESSAGE}")))
        .and(query_param("$expand", "microsoft.graph.eventMessage/event"))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(server)
        .await;
}

/// The event `id`, not yet answered, and every post taken.
async fn serve_answerable(server: &MockServer, id: &str) {
    let held = json!({"id": id, "responseStatus": {"response": "notResponded"}});
    Mock::given(method("GET"))
        .and(path(format!("{ROOT}/me/events/{id}")))
        .respond_with(ResponseTemplate::new(StatusCode::OK).set_body_json(held))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(StatusCode::ACCEPTED))
        .mount(server)
        .await;
}

/// The event `EVENT`, not yet answered, whose `action` is taken only with `body`.
async fn serve_action_taking(server: &MockServer, action: &str, body: Value) {
    let held = json!({"id": EVENT, "responseStatus": {"response": "notResponded"}});
    Mock::given(method("GET"))
        .and(path(format!("{ROOT}/me/events/{EVENT}")))
        .respond_with(ResponseTemplate::new(StatusCode::OK).set_body_json(held))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{ROOT}/me/events/{EVENT}/{action}")))
        .and(body_json(body))
        .respond_with(ResponseTemplate::new(StatusCode::ACCEPTED))
        .mount(server)
        .await;
}

/// Each request as `METHOD path`, in order.
async fn requests(server: &MockServer) -> Vec<String> {
    let received = server.received_requests().await.unwrap();
    received
        .iter()
        .map(|r| format!("{} {}", r.method, r.url.path()))
        .collect()
}

fn through(id: &str) -> InvitationOutcome {
    InvitationOutcome {
        found: Some(id.into()),
        result: Ok(InvitationSent::Calendar {
            event_remote: id.into(),
        }),
    }
}

#[tokio::test]
async fn the_event_the_message_expands_to_is_answered() {
    let server = MockServer::start().await;
    let expanded = json!({"id": MESSAGE, "event": {"id": EVENT}});
    serve_message(&server, StatusCode::OK, expanded).await;
    serve_answerable(&server, EVENT).await;
    let reply = invitation(Some(NAMED));
    let outcome = writer_at(&server)
        .answer_invitation(&request(&reply, Answer::Accepted, false))
        .await;
    assert_eq!(outcome, through(EVENT));
    let seen = [
        format!("GET {ROOT}/me/messages/{MESSAGE}"),
        format!("GET {ROOT}/me/events/{EVENT}"),
        format!("POST {ROOT}/me/events/{EVENT}/accept"),
    ];
    assert_eq!(requests(&server).await, seen);
}

#[tokio::test]
async fn an_invitation_graph_marks_out_of_date_is_refused_before_any_answer() {
    for named in [None, Some(NAMED)] {
        let server = MockServer::start().await;
        let expanded = json!({"id": MESSAGE, "isOutOfDate": true, "event": {"id": EVENT}});
        serve_message(&server, StatusCode::OK, expanded).await;
        serve_answerable(&server, EVENT).await;
        let reply = invitation(named);
        let outcome = writer_at(&server)
            .answer_invitation(&request(&reply, Answer::Accepted, false))
            .await;
        let refused = InvitationOutcome {
            found: None,
            result: Err(ProviderError::permanent(OUTDATED)),
        };
        assert_eq!(outcome, refused, "{named:?}");
        assert_eq!(
            requests(&server).await,
            [format!("GET {ROOT}/me/messages/{MESSAGE}")],
            "{named:?}"
        );
    }
}

#[tokio::test]
async fn an_invitation_graph_marks_current_is_answered() {
    let server = MockServer::start().await;
    let expanded = json!({"id": MESSAGE, "isOutOfDate": false, "event": {"id": EVENT}});
    serve_message(&server, StatusCode::OK, expanded).await;
    serve_answerable(&server, EVENT).await;
    let reply = invitation(Some(NAMED));
    let outcome = writer_at(&server)
        .answer_invitation(&request(&reply, Answer::Accepted, false))
        .await;
    assert_eq!(outcome, through(EVENT));
}

#[tokio::test]
async fn without_an_event_from_graph_the_one_the_invitation_named_is_answered() {
    let answers = [
        (StatusCode::OK, json!({"id": MESSAGE, "event": null})),
        (StatusCode::OK, json!({"id": MESSAGE})),
        (
            StatusCode::OK,
            json!({"id": "AAMkADother=", "event": {"id": EVENT}}),
        ),
        (
            StatusCode::NOT_FOUND,
            json!({"error": {"code": "ErrorItemNotFound"}}),
        ),
    ];
    for (status, body) in answers {
        let server = MockServer::start().await;
        serve_message(&server, status, body.clone()).await;
        serve_answerable(&server, NAMED).await;
        let reply = invitation(Some(NAMED));
        let outcome = writer_at(&server)
            .answer_invitation(&request(&reply, Answer::Accepted, false))
            .await;
        assert_eq!(outcome, through(NAMED), "{status} {body}");
    }
}

#[tokio::test]
async fn without_an_event_from_graph_or_the_invitation_the_answer_is_refused() {
    let server = MockServer::start().await;
    serve_message(
        &server,
        StatusCode::OK,
        json!({"id": MESSAGE, "event": null}),
    )
    .await;
    let reply = invitation(None);
    let outcome = writer_at(&server)
        .answer_invitation(&request(&reply, Answer::Accepted, false))
        .await;
    let refused = InvitationOutcome {
        found: None,
        result: Err(ProviderError::permanent(NOT_ON_CALENDAR)),
    };
    assert_eq!(outcome, refused);
    assert_eq!(requests(&server).await.len(), 1, "only the message read");
}

#[tokio::test]
async fn a_repeat_is_answered_as_a_repeat() {
    let server = MockServer::start().await;
    let expanded = json!({"id": MESSAGE, "event": {"id": EVENT}});
    serve_message(&server, StatusCode::OK, expanded).await;
    let reply = invitation(None);
    let first = writer_at(&server)
        .answer_invitation(&request(&reply, Answer::Declined, false))
        .await;
    assert_eq!(first.result, Err(ProviderError::NotFound));
    let repeat = writer_at(&server)
        .answer_invitation(&request(&reply, Answer::Declined, true))
        .await;
    assert_eq!(
        repeat,
        through(EVENT),
        "a declined event gone is taken as sent"
    );
}

#[tokio::test]
async fn the_event_found_is_returned_when_its_answer_fails_for_now() {
    let server = MockServer::start().await;
    let expanded = json!({"id": MESSAGE, "event": {"id": EVENT}});
    serve_message(&server, StatusCode::OK, expanded).await;
    Mock::given(method("GET"))
        .and(path(format!("{ROOT}/me/events/{EVENT}")))
        .respond_with(ResponseTemplate::new(StatusCode::SERVICE_UNAVAILABLE))
        .mount(&server)
        .await;
    let reply = invitation(None);
    let outcome = writer_at(&server)
        .answer_invitation(&request(&reply, Answer::Accepted, false))
        .await;
    assert_eq!(outcome.found.as_deref(), Some(EVENT));
    let error = outcome.result.unwrap_err();
    assert_eq!(error.class(), ErrorClass::Transient, "{error:?}");
}

#[test]
fn the_calendar_docs_carry_the_words_an_invitation_off_the_calendar_is_refused_with() {
    let docs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/calendar.md"
    ))
    .expect("docs/calendar.md at the workspace root");
    assert!(
        docs.contains(NOT_ON_CALENDAR),
        "docs/calendar.md lacks `{NOT_ON_CALENDAR}`"
    );
}

#[test]
fn the_calendar_docs_say_an_out_of_date_microsoft_365_invitation_fails_when_sent() {
    let docs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/calendar.md"
    ))
    .expect("docs/calendar.md at the workspace root");
    let unwrapped = docs.split_whitespace().collect::<Vec<_>>().join(" ");
    let words = format!(
        "When Microsoft 365 marks an invitation as replaced by a newer one and Rail learns of the mark only when it sends your answer, the answer fails then, with `{OUTDATED}`"
    );
    assert!(
        unwrapped.contains(&words),
        "docs/calendar.md lacks `{words}`"
    );
}

#[tokio::test]
async fn a_message_id_rail_does_not_send_is_refused_before_any_request() {
    for named in [None, Some(NAMED)] {
        let server = MockServer::start().await;
        serve_answerable(&server, NAMED).await;
        let reply = InvitationReply {
            message_remote: "a/b?c".into(),
            ..invitation(named)
        };
        let outcome = writer_at(&server)
            .answer_invitation(&request(&reply, Answer::Accepted, false))
            .await;
        let refused = InvitationOutcome {
            found: None,
            result: Err(ProviderError::permanent(BAD_ID)),
        };
        assert_eq!(outcome, refused, "{named:?}");
        assert!(requests(&server).await.is_empty(), "{named:?}");
    }
}

#[tokio::test]
async fn an_expanded_event_id_rail_does_not_send_gives_way_to_the_one_the_invitation_named() {
    let server = MockServer::start().await;
    let expanded = json!({"id": MESSAGE, "event": {"id": "bad/id"}});
    serve_message(&server, StatusCode::OK, expanded).await;
    serve_answerable(&server, NAMED).await;
    let reply = invitation(Some(NAMED));
    let outcome = writer_at(&server)
        .answer_invitation(&request(&reply, Answer::Accepted, false))
        .await;
    assert_eq!(outcome, through(NAMED));
    let seen = requests(&server).await;
    assert!(!seen.iter().any(|r| r.contains("bad/id")), "{seen:?}");
}

#[tokio::test]
async fn a_tentative_answer_with_a_note_posts_both_and_a_response_only_when_asked() {
    for notify in [true, false] {
        let server = MockServer::start().await;
        let expanded = json!({"id": MESSAGE, "event": {"id": EVENT}});
        serve_message(&server, StatusCode::OK, expanded).await;
        let body = json!({"sendResponse": notify, "comment": "see you"});
        serve_action_taking(&server, "tentativelyAccept", body).await;
        let reply = invitation(None);
        let asked = InvitationRequest {
            comment: Some("see you"),
            notify,
            ..request(&reply, Answer::Tentative, false)
        };
        let outcome = writer_at(&server).answer_invitation(&asked).await;
        assert_eq!(outcome, through(EVENT), "notify {notify}");
    }
}

/// `reply` accepted with a note, sent the first time, through `answer_invitation_reached`.
async fn accept_reached(
    server: &MockServer,
    reply: &InvitationReply,
) -> (InvitationOutcome, Reached) {
    let asked = InvitationRequest {
        comment: Some("see you"),
        ..request(reply, Answer::Accepted, false)
    };
    writer_at(server).answer_invitation_reached(&asked).await
}

/// Whether Graph received any post.
async fn posted(server: &MockServer) -> bool {
    requests(server)
        .await
        .iter()
        .any(|r| r.starts_with("POST "))
}

/// The read of the event `EVENT` answered with `status` and `body`.
async fn serve_event(server: &MockServer, status: StatusCode, body: Value) {
    Mock::given(method("GET"))
        .and(path(format!("{ROOT}/me/events/{EVENT}")))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_failed_read_of_the_message_reached_nothing() {
    let statuses = [
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::UNAUTHORIZED,
        StatusCode::BAD_REQUEST,
    ];
    for status in statuses {
        let server = MockServer::start().await;
        serve_message(&server, status, json!({"error": {"code": "Refused"}})).await;
        serve_answerable(&server, NAMED).await;
        let (outcome, reached) = accept_reached(&server, &invitation(Some(NAMED))).await;
        assert!(outcome.result.is_err(), "{status}: {outcome:?}");
        assert_eq!(reached, Reached::Nothing, "{status}");
        assert!(!posted(&server).await, "{status}: nothing was posted");
    }
}

#[tokio::test]
async fn an_invitation_refused_before_its_event_is_known_reached_nothing() {
    let current = json!({"id": MESSAGE, "event": {"id": EVENT}});
    let cases = [
        (
            "marked out of date",
            MESSAGE,
            json!({"id": MESSAGE, "isOutOfDate": true, "event": {"id": EVENT}}),
        ),
        (
            "on no calendar",
            MESSAGE,
            json!({"id": MESSAGE, "event": null}),
        ),
        ("a message id Rail does not send", "a/b?c", current),
    ];
    for (what, message, body) in cases {
        let server = MockServer::start().await;
        serve_message(&server, StatusCode::OK, body).await;
        serve_answerable(&server, EVENT).await;
        let reply = InvitationReply {
            message_remote: message.into(),
            ..invitation(None)
        };
        let (outcome, reached) = accept_reached(&server, &reply).await;
        assert!(outcome.result.is_err(), "{what}: {outcome:?}");
        assert_eq!(reached, Reached::Nothing, "{what}");
        assert!(!posted(&server).await, "{what}: nothing was posted");
    }
}

#[tokio::test]
async fn a_failed_read_of_the_event_found_reached_nothing() {
    let statuses = [
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::NOT_FOUND,
        StatusCode::UNAUTHORIZED,
    ];
    for status in statuses {
        let server = MockServer::start().await;
        let expanded = json!({"id": MESSAGE, "event": {"id": EVENT}});
        serve_message(&server, StatusCode::OK, expanded).await;
        serve_event(&server, status, json!({"error": {"code": "Refused"}})).await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(StatusCode::ACCEPTED))
            .mount(&server)
            .await;
        let (outcome, reached) = accept_reached(&server, &invitation(None)).await;
        assert_eq!(
            outcome.found.as_deref(),
            Some(EVENT),
            "{status}: the event found"
        );
        assert!(outcome.result.is_err(), "{status}: {outcome:?}");
        assert_eq!(reached, Reached::Nothing, "{status}");
        assert!(!posted(&server).await, "{status}: nothing was posted");
    }
}

#[tokio::test]
async fn a_named_event_id_rail_does_not_send_reached_nothing() {
    let server = MockServer::start().await;
    serve_message(
        &server,
        StatusCode::OK,
        json!({"id": MESSAGE, "event": null}),
    )
    .await;
    serve_answerable(&server, EVENT).await;
    let (outcome, reached) = accept_reached(&server, &invitation(Some("bad/id"))).await;
    assert_eq!(outcome.found.as_deref(), Some("bad/id"), "the event named");
    assert!(outcome.result.is_err(), "{outcome:?}");
    assert_eq!(reached, Reached::Nothing);
    let only_the_message = [format!("GET {ROOT}/me/messages/{MESSAGE}")];
    assert_eq!(requests(&server).await, only_the_message);
}

#[tokio::test]
async fn a_failed_post_of_the_answer_reached_as_its_error_says() {
    let cases = [
        (StatusCode::SERVICE_UNAVAILABLE, Reached::Maybe),
        (StatusCode::CONFLICT, Reached::Maybe),
        (StatusCode::FORBIDDEN, Reached::Nothing),
        (StatusCode::NOT_FOUND, Reached::Nothing),
    ];
    for (status, expected) in cases {
        let server = MockServer::start().await;
        let expanded = json!({"id": MESSAGE, "event": {"id": EVENT}});
        serve_message(&server, StatusCode::OK, expanded).await;
        let held = json!({"id": EVENT, "responseStatus": {"response": "notResponded"}});
        serve_event(&server, StatusCode::OK, held).await;
        Mock::given(method("POST"))
            .and(path(format!("{ROOT}/me/events/{EVENT}/accept")))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        let (outcome, reached) = accept_reached(&server, &invitation(None)).await;
        let error = outcome.result.unwrap_err();
        assert!(posted(&server).await, "{status}: the post was made");
        assert_eq!(reached, Reached::after(&error), "{status}: {error:?}");
        assert_eq!(reached, expected, "{status}: {error:?}");
    }
}
