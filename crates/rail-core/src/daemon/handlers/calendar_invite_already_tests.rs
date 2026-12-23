//! When `calendar.respond` finds that an invitation in mail already has the answer, through a
//! real daemon: a live row for its message or its stored event first, then the answer recorded
//! on it (one recorded through the calendar gives way to a different answer the stored event
//! shows), then the stored event's own response; and what a second try of a request answers.

use super::calendar_invite_tests::{
    CORP, Came, Invited, Mail, UID, WORK_ADDRESS, answer, budget, came, invited, primary, rows,
    weekly, work,
};
use crate::calendar::change::{CalendarChange, ChangeScope};
use crate::calendar::model::{Answer, EventStatus, RemoteEvent, Response};
use crate::ops::{AnsweredBy, CalendarRespondRequest, InvitationAnswer};
use crate::store::Store;
use crate::store::calendar_outbox::{
    CLEAR_AFTER_REREADS, CalendarOutboxOutcome, CalendarOutboxWrite, NewCalendarWrite,
};
use crate::store::invitation_answer_tests::reply;
use crate::store::invitation_read_tests::{GRAPH_REQUEST, Invite, REQUEST};
use crate::store::outbox::Failure;

/// `answer` to message `message` with no stored event, its snapshot naming message `remote`.
pub(super) fn to_message(
    account_id: i64,
    message: i64,
    remote: &str,
    answer: Answer,
) -> NewCalendarWrite {
    NewCalendarWrite {
        change: CalendarChange::Respond {
            answer,
            comment: None,
            notify: true,
            invitation: Some(reply(remote)),
        },
        event_id: None,
        event_remote: None,
        series_remote: None,
        message_id: Some(message),
        client_token: format!("mail-{remote}-{answer:?}"),
        ..to_event(account_id, (0, "", None), ChangeScope::One, answer)
    }
}

/// `answer` from the calendar to the stored event `(id, remote, series)`, for `scope`.
fn to_event(
    account_id: i64,
    (id, remote, series): (i64, &str, Option<&str>),
    scope: ChangeScope,
    answer: Answer,
) -> NewCalendarWrite {
    NewCalendarWrite {
        account_id,
        change: CalendarChange::Respond {
            answer,
            comment: None,
            notify: true,
            invitation: None,
        },
        scope,
        calendar_remote: WORK_ADDRESS.into(),
        event_id: Some(id),
        event_remote: Some(remote.into()),
        series_remote: series.map(Into::into),
        label: "Budget sync".into(),
        starts_at: None,
        start_date: None,
        not_before: 0,
        client_token: format!("event-{remote}-{}-{answer:?}", scope.as_str()),
        message_id: None,
        ical_uid: Some(UID.into()),
        create_key: None,
    }
}

/// Claim the account's row `row`, and fail it.
fn fail(m: &mut Mail, account_id: i64, row: i64) {
    let claimed = m.outbox(CalendarOutboxWrite::Claim { account_id });
    let claimed_id = match claimed {
        CalendarOutboxOutcome::Claimed(claimed) => claimed.map(|claimed| claimed.id),
        other => panic!("a claim answers what it took: {other:?}"),
    };
    assert_eq!(claimed_id, Some(row));
    m.outbox(CalendarOutboxWrite::Fail {
        id: row,
        failure: Failure::Permanent("refused".into()),
        found: None,
        doubt: false,
    });
}

/// The account `work`, its message `g1` inviting to the event `e1` on its primary calendar,
/// held as `event`; then `seed`. The account's id and the message's.
fn invited_to(
    event: RemoteEvent,
    seed: impl FnOnce(&mut Mail, i64, i64),
) -> impl FnOnce(&mut Mail) -> (i64, i64) {
    move |m| {
        let work = m.account("work", "tg", &["g1"]);
        m.calendar(work, primary(WORK_ADDRESS), vec![event]);
        let message = m.invite("g1", REQUEST);
        seed(m, work, message);
        (work, message)
    }
}

/// Record `answer` on the invitation in message `message`, as given by mail.
fn recorded(m: &Mail, message: i64, answer: &str) {
    m.sql(&format!(
        "UPDATE invitations SET answer = '{answer}', answered_by = 'mail', answered_at = 1
           WHERE message_id = {message}"
    ));
}

/// Record `answer` on the invitation in message `message`, as given through the calendar.
fn recorded_through_calendar(m: &Mail, message: i64, answer: &str) {
    m.sql(&format!(
        "UPDATE invitations SET answer = '{answer}', answered_by = 'calendar', answered_at = 1
           WHERE message_id = {message}"
    ));
}

/// The account `work`, holding `events` on its primary calendar and the message `g1` inviting
/// to them, recurring or not, whose acceptance was recorded through the calendar; the message.
fn accepted_through_calendar(
    events: Vec<RemoteEvent>,
    recurring: bool,
) -> impl FnOnce(&mut Mail) -> i64 {
    move |m| {
        let work = m.account("work", "tg", &["g1"]);
        m.calendar(work, primary(WORK_ADDRESS), events);
        let invite = Invite {
            recurring,
            ..REQUEST
        };
        let message = m.invite("g1", invite);
        recorded_through_calendar(m, message, "accepted");
        message
    }
}

/// `event`, holding `my_response`.
fn holding(event: RemoteEvent, my_response: Response) -> RemoteEvent {
    RemoteEvent {
        my_response,
        ..event
    }
}

/// Queue `answer` to the invitation in message `message` (`g1`) for its stored event `e1`, as
/// the calendar route queues it, and mark it sent: the answer is recorded through the calendar.
fn sent_through_calendar(m: &mut Mail, work: i64, message: i64, answer: Answer) {
    let event = (m.event_id("e1"), "e1", None);
    let new = NewCalendarWrite {
        message_id: Some(message),
        change: CalendarChange::Respond {
            answer,
            comment: None,
            notify: true,
            invitation: Some(reply("g1")),
        },
        ..to_event(work, event, ChangeScope::One, answer)
    };
    let row = m.enqueue(new);
    m.outbox(CalendarOutboxWrite::Claim { account_id: work });
    m.outbox(CalendarOutboxWrite::Sent {
        id: row,
        found: None,
    });
}

/// The answer the reader's thread read shows for the invitation in message `message`.
fn shown_answer(r: &Invited, message: i64) -> InvitationAnswer {
    let store = Store::open_reader(&r.paths.db_file()).unwrap();
    let query = "SELECT thread_id FROM messages WHERE id = ?1";
    let thread = store.conn().query_row(query, [message], |row| row.get(0));
    let detail = store.thread_detail(thread.unwrap()).unwrap();
    let messages = detail.expect("a stored thread").messages;
    let read = messages.into_iter().find(|read| read.id == message);
    let invitation = read.and_then(|read| read.invitation);
    invitation.expect("the message's invitation").answer
}

/// What `answers`, given in turn, come back as.
async fn given(r: &Invited, message: i64, answers: &[Answer]) -> Vec<Came> {
    let mut came_back = Vec::new();
    for (n, given) in (1..).zip(answers) {
        let request = answer(message, *given, &format!("tok-{n}"));
        came_back.push(came(r, &request).await);
    }
    came_back
}

fn queued(came: &Came) -> bool {
    matches!(came, Came::Queued(_))
}

#[tokio::test]
async fn a_live_row_for_the_message_answers_before_the_answer_recorded_on_it() {
    let seed = invited_to(budget("e1"), |m, work, message| {
        recorded(m, message, "declined");
        m.enqueue(to_message(work, message, "g1", Answer::Accepted));
    });
    let (r, (_, message)) = invited(&[work()], seed).await;

    let came = given(&r, message, &[Answer::Accepted, Answer::Declined]).await;

    assert_eq!(came[0], Came::Already);
    assert!(queued(&came[1]), "{came:?}");
}

/// A row the calendar queued for the stored event answers for the invitation too.
#[tokio::test]
async fn a_live_row_for_the_stored_event_answers_before_the_answer_recorded_on_it() {
    let seed = invited_to(budget("e1"), |m, work, message| {
        recorded(m, message, "accepted");
        let event = (m.event_id("e1"), "e1", None);
        m.enqueue(to_event(work, event, ChangeScope::One, Answer::Declined));
    });
    let (r, (_, message)) = invited(&[work()], seed).await;

    let came = given(&r, message, &[Answer::Declined, Answer::Accepted]).await;

    assert_eq!(came[0], Came::Already);
    assert!(queued(&came[1]), "{came:?}");
}

#[tokio::test]
async fn with_no_live_row_the_answer_recorded_answers_before_the_stored_event() {
    let accepted = RemoteEvent {
        my_response: Response::Accepted,
        ..budget("e1")
    };
    let seed = invited_to(accepted, |m, _, message| recorded(m, message, "tentative"));
    let (r, (_, message)) = invited(&[work()], seed).await;

    let came = given(&r, message, &[Answer::Tentative, Answer::Accepted]).await;

    assert_eq!(came[0], Came::Already);
    assert!(queued(&came[1]), "{came:?}");
}

#[tokio::test]
async fn with_no_row_and_no_answer_recorded_the_stored_events_response_answers() {
    let accepted = RemoteEvent {
        my_response: Response::Accepted,
        ..budget("e1")
    };
    let (r, (_, message)) = invited(&[work()], invited_to(accepted, |_, _, _| {})).await;

    let came = given(&r, message, &[Answer::Accepted, Answer::Declined]).await;

    assert_eq!(came[0], Came::Already);
    assert!(queued(&came[1]), "{came:?}");
}

/// A failed row answers nothing, and an answer with a note is always sent.
#[tokio::test]
async fn a_failed_row_or_a_note_never_makes_an_answer_already_given() {
    let (r, (message, other)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1", "g2"]);
        m.calendar(work, primary(WORK_ADDRESS), vec![budget("e1")]);
        let message = m.invite("g1", REQUEST);
        let row = m.enqueue(to_message(work, message, "g1", Answer::Accepted));
        fail(m, work, row);
        let retro = Invite {
            uid: Some("retro@example.com"),
            ..REQUEST
        };
        let other = m.invite("g2", retro);
        recorded(m, other, "accepted");
        (message, other)
    })
    .await;
    let with_note = CalendarRespondRequest {
        note: Some("Running late".into()),
        ..answer(other, Answer::Accepted, "tok-2")
    };

    let failed_over = came(&r, &answer(message, Answer::Accepted, "tok-1")).await;
    let noted = came(&r, &with_note).await;

    assert!(queued(&failed_over), "{failed_over:?}");
    assert!(queued(&noted), "{noted:?}");
}

/// A recurring invitation answers the whole series, so the response of the occurrence its
/// row names does not answer for it.
#[tokio::test]
async fn a_recurring_invitation_is_not_answered_by_one_occurrence() {
    let (r, message) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1"]);
        let first = RemoteEvent {
            my_response: Response::Accepted,
            ..weekly("w1", 0)
        };
        m.calendar(work, primary(WORK_ADDRESS), vec![first, weekly("w2", 1)]);
        let recurring = Invite {
            recurring: true,
            ..REQUEST
        };
        m.invite("g1", recurring)
    })
    .await;

    let came = given(&r, message, &[Answer::Accepted]).await;

    assert!(queued(&came[0]), "{came:?}");
}

/// For a recurring invitation, a live row for the whole series answers, and a newer one for
/// an occurrence alone does not.
#[tokio::test]
async fn a_live_row_for_the_whole_series_answers_a_recurring_invitation() {
    let (r, message) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1"]);
        m.calendar(
            work,
            primary(WORK_ADDRESS),
            vec![weekly("w1", 0), weekly("w2", 1)],
        );
        let first = (m.event_id("w1"), "w1", Some("weekly"));
        m.enqueue(to_event(work, first, ChangeScope::Series, Answer::Accepted));
        m.enqueue(to_event(work, first, ChangeScope::One, Answer::Declined));
        let recurring = Invite {
            recurring: true,
            ..REQUEST
        };
        m.invite("g1", recurring)
    })
    .await;

    let came = given(&r, message, &[Answer::Accepted, Answer::Declined]).await;

    assert_eq!(came[0], Came::Already);
    assert!(queued(&came[1]), "{came:?}");
}

/// A second try is judged without the row the first queued, and answers with that row.
#[tokio::test]
async fn a_second_try_answers_with_the_row_its_first_try_queued() {
    let (r, (work, message)) = invited(&[work()], invited_to(budget("e1"), |_, _, _| {})).await;
    let request = answer(message, Answer::Accepted, "tok-1");

    let first = came(&r, &request).await;
    let second = came(&r, &request).await;

    assert!(queued(&first), "{first:?}");
    assert_eq!(second, first);
    assert_eq!(rows(&r, work).len(), 1);
}

/// A re-read may show the answer on the stored event before the second try: that try still
/// answers with the row its first try queued, and queues nothing.
#[tokio::test]
async fn a_second_try_after_the_event_shows_the_answer_answers_with_the_same_row() {
    let (r, (work, message)) = invited(&[work()], invited_to(budget("e1"), |_, _, _| {})).await;
    let request = answer(message, Answer::Accepted, "tok-1");
    let first = came(&r, &request).await;
    let store = Store::open(&r.paths.db_file()).unwrap();
    let reread = "UPDATE events SET my_response = 'accepted' WHERE remote_id = 'e1'";
    store.conn().execute(reread, []).unwrap();

    let second = came(&r, &request).await;

    assert!(queued(&first), "{first:?}");
    assert_eq!(second, first);
    assert_eq!(rows(&r, work).len(), 1);
}

/// A message id the store gave again names a row that answered the message deleted before;
/// that row says nothing of this invitation.
#[tokio::test]
async fn a_row_for_a_deleted_message_with_the_same_id_does_not_answer_the_invitation() {
    let (r, message) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1"]);
        m.calendar(work, primary(WORK_ADDRESS), Vec::new());
        let message = m.invite("g1", REQUEST);
        m.enqueue(to_message(work, message, "gone", Answer::Accepted));
        message
    })
    .await;

    let came = given(&r, message, &[Answer::Accepted]).await;

    assert!(queued(&came[0]), "{came:?}");
}

/// Accepted from mail through the calendar, then declined from the calendar, each cleared by a
/// re-read: the decline the stored event shows replaces the acceptance recorded on the
/// invitation, so accepting again from mail is sent.
#[tokio::test]
async fn a_later_decline_from_the_calendar_replaces_an_acceptance_recorded_through_it() {
    let (r, (work, message)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1"]);
        m.calendar(work, primary(WORK_ADDRESS), vec![budget("e1")]);
        let message = m.invite("g1", REQUEST);
        let event = (m.event_id("e1"), "e1", None);
        let accept = NewCalendarWrite {
            message_id: Some(message),
            change: CalendarChange::Respond {
                answer: Answer::Accepted,
                comment: None,
                notify: true,
                invitation: Some(reply("g1")),
            },
            ..to_event(work, event, ChangeScope::One, Answer::Accepted)
        };
        let row = m.enqueue(accept);
        m.outbox(CalendarOutboxWrite::Claim { account_id: work });
        m.outbox(CalendarOutboxWrite::Sent {
            id: row,
            found: None,
        });
        let accepted = RemoteEvent {
            my_response: Response::Accepted,
            ..budget("e1")
        };
        m.calendar(work, primary(WORK_ADDRESS), vec![accepted]);
        let row = m.enqueue(to_event(work, event, ChangeScope::One, Answer::Declined));
        m.outbox(CalendarOutboxWrite::Claim { account_id: work });
        m.outbox(CalendarOutboxWrite::Sent {
            id: row,
            found: None,
        });
        let declined = RemoteEvent {
            my_response: Response::Declined,
            ..budget("e1")
        };
        m.calendar(work, primary(WORK_ADDRESS), vec![declined]);
        (work, message)
    })
    .await;
    let store = Store::open_reader(&r.paths.db_file()).unwrap();
    let stored = store.invitation(message).unwrap().unwrap();
    assert_eq!(
        stored.answered,
        Some((Answer::Accepted, AnsweredBy::Calendar))
    );
    assert!(rows(&r, work).is_empty(), "both answers left the queue");

    let came = given(&r, message, &[Answer::Accepted]).await;

    assert!(queued(&came[0]), "{came:?}");
}

/// An answer recorded by mail stands: the calendar may never show it.
#[tokio::test]
async fn an_answer_recorded_by_mail_stands_over_the_stored_events_response() {
    let declined = RemoteEvent {
        my_response: Response::Declined,
        ..budget("e1")
    };
    let seed = invited_to(declined, |m, _, message| recorded(m, message, "accepted"));
    let (r, (_, message)) = invited(&[work()], seed).await;

    let came = given(&r, message, &[Answer::Accepted]).await;

    assert_eq!(came[0], Came::Already);
}

/// The series of a recurring invitation, every occurrence declined, replaces the acceptance
/// recorded through the calendar.
#[tokio::test]
async fn a_series_declined_from_the_calendar_replaces_an_acceptance_recorded_through_it() {
    let occurrences = vec![
        holding(weekly("w1", 0), Response::Declined),
        holding(weekly("w2", 1), Response::Declined),
    ];
    let seed = accepted_through_calendar(occurrences, true);
    let (r, message) = invited(&[work()], seed).await;

    let came = given(&r, message, &[Answer::Accepted]).await;

    assert!(queued(&came[0]), "{came:?}");
}

/// Once every occurrence shows the decline, the series has that answer: declining again from
/// mail is already given.
#[tokio::test]
async fn a_series_declined_from_the_calendar_already_has_a_repeated_decline() {
    let occurrences = vec![
        holding(weekly("w1", 0), Response::Declined),
        holding(weekly("w2", 1), Response::Declined),
    ];
    let seed = accepted_through_calendar(occurrences, true);
    let (r, message) = invited(&[work()], seed).await;

    let came = given(&r, message, &[Answer::Declined]).await;

    assert_eq!(came[0], Came::Already);
}

/// Occurrences that hold different answers say nothing of the series: the record stands.
#[tokio::test]
async fn a_series_whose_occurrences_hold_different_answers_keeps_the_answer_recorded() {
    let occurrences = vec![
        holding(weekly("w1", 0), Response::Declined),
        holding(weekly("w2", 1), Response::Accepted),
    ];
    let seed = accepted_through_calendar(occurrences, true);
    let (r, message) = invited(&[work()], seed).await;

    let came = given(&r, message, &[Answer::Accepted]).await;

    assert_eq!(came[0], Came::Already);
}

/// A cancelled occurrence does not take place, so its response does not speak for the series.
#[tokio::test]
async fn a_cancelled_occurrence_leaves_the_series_answer_to_those_that_take_place() {
    let cancelled = RemoteEvent {
        status: EventStatus::Cancelled,
        ..weekly("w2", 1)
    };
    let occurrences = vec![holding(weekly("w1", 0), Response::Declined), cancelled];
    let seed = accepted_through_calendar(occurrences, true);
    let (r, message) = invited(&[work()], seed).await;

    let came = given(&r, message, &[Answer::Accepted]).await;

    assert!(queued(&came[0]), "{came:?}");
}

/// An invitation to one event reads that event's response alone, even when it is an
/// occurrence of a series whose other occurrences hold another.
#[tokio::test]
async fn an_invitation_to_one_event_reads_that_event_not_its_series() {
    let occurrences = vec![
        holding(weekly("w1", 0), Response::Declined),
        holding(weekly("w2", 1), Response::Accepted),
    ];
    let seed = accepted_through_calendar(occurrences, false);
    let (r, message) = invited(&[work()], seed).await;

    let came = given(&r, message, &[Answer::Accepted]).await;

    assert!(queued(&came[0]), "{came:?}");
}

/// A stored copy that holds no answer may predate the answer sent: a re-read clears a sent row
/// after `CLEAR_AFTER_REREADS` re-reads whether or not the copy shows it. The record stands.
#[tokio::test]
async fn a_stored_event_still_waiting_leaves_the_answer_recorded_through_the_calendar() {
    let seed = invited_to(budget("e1"), |m, _, message| {
        recorded_through_calendar(m, message, "accepted");
    });
    let (r, (_, message)) = invited(&[work()], seed).await;

    let came = given(&r, message, &[Answer::Accepted]).await;

    assert_eq!(came[0], Came::Already);
}

/// Declined before, then accepted from mail through the calendar, and the stored copy never
/// shows the acceptance: the re-reads clear the sent row after `CLEAR_AFTER_REREADS` with the
/// decline still there. That decline is the confirmed answer and replaces the acceptance
/// recorded, so the reader shows it and accepting again is sent, not already given.
#[tokio::test]
async fn an_acceptance_the_stored_event_never_shows_yields_to_the_decline_it_held_before() {
    let declined = holding(budget("e1"), Response::Declined);
    let (r, (work, message)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1"]);
        m.calendar(work, primary(WORK_ADDRESS), vec![declined.clone()]);
        let message = m.invite("g1", REQUEST);
        sent_through_calendar(m, work, message, Answer::Accepted);
        for _ in 0..CLEAR_AFTER_REREADS {
            m.calendar(work, primary(WORK_ADDRESS), vec![declined.clone()]);
        }
        (work, message)
    })
    .await;
    let store = Store::open_reader(&r.paths.db_file()).unwrap();
    let stored = store.invitation(message).unwrap().unwrap();
    assert_eq!(
        stored.answered,
        Some((Answer::Accepted, AnsweredBy::Calendar))
    );
    assert!(
        rows(&r, work).is_empty(),
        "the re-reads cleared the sent row"
    );
    let decline_shown = InvitationAnswer::Answered {
        answer: Answer::Declined,
        by: AnsweredBy::Calendar,
    };

    let shown = shown_answer(&r, message);
    let came = given(&r, message, &[Answer::Accepted]).await;

    assert_eq!((shown, queued(&came[0])), (decline_shown, true), "{came:?}");
}

/// Queue `new`, claim it and mark it sent, to the event `found` when the send found one.
fn sent(m: &mut Mail, new: NewCalendarWrite, found: Option<&str>) {
    let account_id = new.account_id;
    let id = m.enqueue(new);
    m.outbox(CalendarOutboxWrite::Claim { account_id });
    m.outbox(CalendarOutboxWrite::Sent {
        id,
        found: found.map(Into::into),
    });
}

/// The account `work` and its message `g1`, an invitation to the first occurrence (`w1`) of
/// the series `weekly`, accepted from mail: the send found the occurrence, and the re-read that
/// shows the acceptance cleared its row. The account's id and the message's.
fn accepted_one_occurrence(m: &mut Mail) -> (i64, i64) {
    let work = m.account("work", "tg", &["g1"]);
    m.calendar(
        work,
        primary(WORK_ADDRESS),
        vec![weekly("w1", 0), weekly("w2", 1)],
    );
    let invite = Invite {
        recurrence_id: Some(":20251008T083000Z"),
        ..REQUEST
    };
    let message = m.invite("g1", invite);
    let accept = to_message(work, message, "g1", Answer::Accepted);
    sent(m, accept, Some("w1"));
    let accepted = holding(weekly("w1", 0), Response::Accepted);
    m.calendar(work, primary(WORK_ADDRESS), vec![accepted, weekly("w2", 1)]);
    (work, message)
}

/// An invitation to one occurrence names no event Rail can find in its store: the send finds
/// it. Declined later from the calendar, and shown so by a re-read: the decline replaces the
/// acceptance given from mail, so the reader shows it and accepting again from mail is sent.
#[tokio::test]
async fn a_later_decline_from_the_calendar_replaces_an_acceptance_of_one_occurrence() {
    let (r, (work, message)) = invited(&[work()], |m| {
        let (work, message) = accepted_one_occurrence(m);
        let event = (m.event_id("w1"), "w1", Some("weekly"));
        let decline = to_event(work, event, ChangeScope::One, Answer::Declined);
        sent(m, decline, None);
        let declined = holding(weekly("w1", 0), Response::Declined);
        m.calendar(work, primary(WORK_ADDRESS), vec![declined, weekly("w2", 1)]);
        (work, message)
    })
    .await;
    assert!(rows(&r, work).is_empty(), "both answers left the queue");
    let decline_shown = InvitationAnswer::Answered {
        answer: Answer::Declined,
        by: AnsweredBy::Calendar,
    };

    let shown = shown_answer(&r, message);
    let came = given(&r, message, &[Answer::Declined, Answer::Accepted]).await;

    assert_eq!(shown, decline_shown);
    assert_eq!((&came[0], queued(&came[1])), (&Came::Already, true));
}

/// A decline of the occurrence from the calendar that still waits is newer than the acceptance
/// given from mail, though the stored copy still shows that one: accepting again is sent.
#[tokio::test]
async fn a_waiting_decline_from_the_calendar_answers_before_an_acceptance_of_one_occurrence() {
    let (r, (_, message)) = invited(&[work()], |m| {
        let (work, message) = accepted_one_occurrence(m);
        let event = (m.event_id("w1"), "w1", Some("weekly"));
        m.enqueue(to_event(work, event, ChangeScope::One, Answer::Declined));
        (work, message)
    })
    .await;

    let came = given(&r, message, &[Answer::Accepted]).await;

    assert!(queued(&came[0]), "{came:?}");
}

/// Microsoft 365: an invitation stored without the event it points to, accepted from mail. The
/// send found the series' own event, which every occurrence names as its series. Declined later
/// from the calendar for the whole series: the decline replaces the acceptance.
#[tokio::test]
async fn a_later_decline_replaces_an_acceptance_of_a_series_the_invitation_does_not_name() {
    let occurrence = |remote: &str, weeks| RemoteEvent {
        series_remote: Some("AAMk-S".into()),
        ..weekly(remote, weeks)
    };
    let held = |response| {
        let both = [occurrence("AAMk-S-1", 0), occurrence("AAMk-S-2", 1)];
        both.map(|event| holding(event, response)).to_vec()
    };
    let (r, (corp, message)) = invited(&[CORP.to_string()], |m| {
        let corp = m.account("corp", "tc", &["c1"]);
        m.calendar(corp, primary(WORK_ADDRESS), held(Response::NeedsAction));
        let invite = Invite {
            event_remote: None,
            ..GRAPH_REQUEST
        };
        let message = m.invite("c1", invite);
        let accept = to_message(corp, message, "c1", Answer::Accepted);
        sent(m, accept, Some("AAMk-S"));
        for _ in 0..CLEAR_AFTER_REREADS {
            m.calendar(corp, primary(WORK_ADDRESS), held(Response::Accepted));
        }
        let event = (m.event_id("AAMk-S-1"), "AAMk-S-1", Some("AAMk-S"));
        let decline = to_event(corp, event, ChangeScope::Series, Answer::Declined);
        sent(m, decline, None);
        for _ in 0..CLEAR_AFTER_REREADS {
            m.calendar(corp, primary(WORK_ADDRESS), held(Response::Declined));
        }
        (corp, message)
    })
    .await;
    assert!(rows(&r, corp).is_empty(), "both answers left the queue");
    let decline_shown = InvitationAnswer::Answered {
        answer: Answer::Declined,
        by: AnsweredBy::Calendar,
    };

    let shown = shown_answer(&r, message);
    let came = given(&r, message, &[Answer::Declined, Answer::Accepted]).await;

    assert_eq!(shown, decline_shown);
    assert_eq!((&came[0], queued(&came[1])), (&Came::Already, true));
}
