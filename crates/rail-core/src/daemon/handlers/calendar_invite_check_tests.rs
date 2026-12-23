//! The checks `calendar.respond` makes of an invitation in mail before it queues an answer,
//! through a real daemon: what is "not found", and the refusals in their order.

use super::calendar_invite_tests::{
    CORP, Came, Mail, WORK_ADDRESS, answer, budget, came, invited, primary, rows, weekly, work,
};
use super::calendar_read_tests::account;
use crate::calendar::model::{Answer, EventStatus, RemoteEvent, Response};
use crate::ops::{CalendarRespondRequest, ErrorCode, RespondTarget};
use crate::provider::mock::calendar::own_calendar;
use crate::store::invitation_read_tests::{BASE_MS, GRAPH_REQUEST, Invite, REQUEST};

const SERIES_REFUSED: &str = "An invitation sets its own scope; answer it without --series.";
pub(super) const CANCELLED: &str = "This event was cancelled.";
const OUTDATED: &str = "A newer invitation for this event has arrived; answer that one.";
const ORGANIZER: &str = "You organize this event, so there is nothing to answer.";
/// The UID of a series every stored occurrence of which was cancelled.
const GONE: &str = "gone@example.com";

/// `event`, cancelled.
fn cancelled(event: RemoteEvent) -> RemoteEvent {
    RemoteEvent {
        status: EventStatus::Cancelled,
        ..event
    }
}

/// A stored event that was cancelled refuses its invitation, as it refuses an answer from the
/// calendar.
#[tokio::test]
async fn an_invitation_to_a_cancelled_stored_event_is_refused() {
    let (r, (work, message)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1"]);
        m.calendar(work, primary(WORK_ADDRESS), vec![cancelled(budget("e1"))]);
        (work, m.invite("g1", REQUEST))
    })
    .await;

    let came = came(&r, &answer(message, Answer::Accepted, "tok-1")).await;

    let refused = Came::Refused(ErrorCode::InvalidInput, CANCELLED.into());
    assert_eq!((came, rows(&r, work).len()), (refused, 0));
}

/// A series is refused as cancelled only when every stored occurrence is; otherwise its answer
/// goes through an occurrence that still takes place, though a cancelled one starts first.
#[tokio::test]
async fn a_series_is_refused_as_cancelled_only_when_every_occurrence_is() {
    let (r, (work, messages)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1", "g2"]);
        let of_gone = |remote: &str, weeks| RemoteEvent {
            ical_uid: Some(GONE.into()),
            series_remote: Some("gone".into()),
            ..weekly(remote, weeks)
        };
        let occurrences = vec![
            cancelled(weekly("w1", 0)),
            weekly("w2", 1),
            cancelled(of_gone("x1", 0)),
            cancelled(of_gone("x2", 1)),
        ];
        m.calendar(work, primary(WORK_ADDRESS), occurrences);
        let standing = Invite {
            recurring: true,
            ..REQUEST
        };
        let gone = Invite {
            uid: Some(GONE),
            ..standing
        };
        (work, [m.invite("g1", standing), m.invite("g2", gone)])
    })
    .await;

    let mut outcomes = Vec::new();
    for (n, message) in (1..).zip(messages) {
        let request = answer(message, Answer::Accepted, &format!("tok-{n}"));
        outcomes.push(came(&r, &request).await);
    }

    let answered: Vec<_> = (rows(&r, work).into_iter())
        .map(|row| row.event_remote)
        .collect();
    let queued = matches!(outcomes[0], Came::Queued(_));
    let refused = Came::Refused(ErrorCode::InvalidInput, CANCELLED.into());
    assert_eq!(
        (queued, &outcomes[1], answered),
        (true, &refused, vec![Some("w2".to_string())]),
        "{outcomes:?}"
    );
}

#[tokio::test]
async fn an_answer_to_an_invitation_is_refused_for_a_whole_series() {
    let (r, (work, message)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1"]);
        m.calendar(work, primary(WORK_ADDRESS), vec![weekly("w1", 0)]);
        let recurring = Invite {
            recurring: true,
            ..REQUEST
        };
        (work, m.invite("g1", recurring))
    })
    .await;
    let request = CalendarRespondRequest {
        target: RespondTarget::Invitation {
            message,
            series: true,
            message_remote: None,
            account: None,
        },
        ..answer(message, Answer::Accepted, "tok-1")
    };

    let came = came(&r, &request).await;

    let refused = Came::Refused(ErrorCode::InvalidInput, SERIES_REFUSED.into());
    assert_eq!(came, refused);
    assert_eq!(rows(&r, work).len(), 0);
}

/// A cancellation and an outdated invitation (by a newer request, or as Microsoft 365 marks
/// it) are refused before anything else is looked at: these accounts have no calendars. A
/// cancellation a newer request outdates is refused as cancelled.
#[tokio::test]
async fn cancelled_and_outdated_invitations_are_refused() {
    let accounts = [work(), CORP.to_string()];
    let (r, messages) = invited(&accounts, |m| {
        m.account("work", "tg", &["g1", "g2", "g3", "g4"]);
        m.account("corp", "tc", &["c1"]);
        let cancel = Invite {
            method: "cancel",
            ..REQUEST
        };
        let retro = Invite {
            uid: Some("retro@example.com"),
            ..REQUEST
        };
        let newer = Invite {
            sequence: 1,
            ..retro
        };
        let marked = Invite {
            outdated: true,
            ..GRAPH_REQUEST
        };
        m.invite("g3", newer);
        let newer_than_the_cancel = Invite {
            sequence: 1,
            ..REQUEST
        };
        m.invite("g4", newer_than_the_cancel);
        let messages = [
            m.invite("g1", cancel),
            m.invite("g2", retro),
            m.invite("c1", marked),
        ];
        assert!(m.outdated(messages[0]), "the cancel is outdated too");
        messages
    })
    .await;

    let mut refusals = Vec::new();
    for message in messages {
        refusals.push(came(&r, &answer(message, Answer::Accepted, "tok-1")).await);
    }

    let refused = |words: &str| Came::Refused(ErrorCode::InvalidInput, words.into());
    assert_eq!(
        refusals,
        vec![refused(CANCELLED), refused(OUTDATED), refused(OUTDATED)]
    );
}

/// An email can copy a meeting's UID and organizer and claim a higher sequence: a newer
/// request whose organizer the receiving server did not vouch for leaves the invitation it
/// vouched for answerable.
#[tokio::test]
async fn a_newer_unverified_request_leaves_a_verified_invitation_answerable() {
    let (r, (work, message)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1", "g2"]);
        m.calendar(work, primary(WORK_ADDRESS), Vec::new());
        let message = m.invite("g1", REQUEST);
        m.sql(&format!(
            "UPDATE messages SET vouched_domains = '[\"example.com\"]' WHERE id = {message};"
        ));
        let forged = Invite {
            sequence: 1,
            ..REQUEST
        };
        m.invite("g2", forged);
        (work, message)
    })
    .await;

    let came = came(&r, &answer(message, Answer::Accepted, "tok-1")).await;

    let queued: Vec<_> = rows(&r, work).iter().map(|row| row.message_id).collect();
    assert!(matches!(came, Came::Queued(_)), "{came:?}");
    assert_eq!(queued, vec![Some(message)]);
}

/// A cancellation with a higher sequence for the same UID, occurrence and organizer, from an
/// organizer the receiving server vouched for, covers the request: with no stored event, an
/// answer would otherwise go out by mail for a meeting that no longer takes place.
#[tokio::test]
async fn a_newer_verified_cancellation_refuses_the_request_it_covers() {
    let (r, (work, request)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1", "g2"]);
        m.calendar(work, primary(WORK_ADDRESS), Vec::new());
        let request = m.invite("g1", REQUEST);
        let cancel = Invite {
            method: "cancel",
            sequence: 1,
            ..REQUEST
        };
        m.invite("g2", cancel);
        m.sql("UPDATE messages SET vouched_domains = '[\"example.com\"]';");
        (work, request)
    })
    .await;

    let came = came(&r, &answer(request, Answer::Accepted, "tok-1")).await;

    assert_eq!(
        came,
        Came::Refused(ErrorCode::InvalidInput, CANCELLED.into())
    );
    assert!(rows(&r, work).is_empty());
}

/// An email can copy a meeting's UID and organizer and claim a cancellation: one whose
/// organizer the receiving server did not vouch for leaves the request it vouched for
/// answerable.
#[tokio::test]
async fn an_unverified_cancellation_leaves_a_verified_request_answerable() {
    let (r, (work, request)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1", "g2"]);
        m.calendar(work, primary(WORK_ADDRESS), Vec::new());
        let request = m.invite("g1", REQUEST);
        let forged = Invite {
            method: "cancel",
            sequence: 1,
            ..REQUEST
        };
        m.invite("g2", forged);
        m.sql(&format!(
            "UPDATE messages SET vouched_domains = '[\"example.com\"]' WHERE id = {request};"
        ));
        (work, request)
    })
    .await;

    let came = came(&r, &answer(request, Answer::Accepted, "tok-1")).await;

    let queued: Vec<_> = rows(&r, work).iter().map(|row| row.message_id).collect();
    assert!(matches!(came, Came::Queued(_)), "{came:?}");
    assert_eq!(queued, vec![Some(request)]);
}

/// A re-invite: a request after the cancellation outdates the original, which is refused as
/// outdated ("answer that one"), not as cancelled.
#[tokio::test]
async fn a_request_after_the_cancellation_leaves_the_original_refused_as_outdated() {
    let (r, (work, request)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1", "g2", "g3"]);
        m.calendar(work, primary(WORK_ADDRESS), Vec::new());
        let request = m.invite("g1", REQUEST);
        let cancel = Invite {
            method: "cancel",
            sequence: 1,
            ..REQUEST
        };
        m.invite("g2", cancel);
        let again = Invite {
            sequence: 2,
            ..REQUEST
        };
        m.invite("g3", again);
        m.sql("UPDATE messages SET vouched_domains = '[\"example.com\"]';");
        (work, request)
    })
    .await;

    let came = came(&r, &answer(request, Answer::Accepted, "tok-1")).await;

    assert_eq!(
        came,
        Came::Refused(ErrorCode::InvalidInput, OUTDATED.into())
    );
    assert!(rows(&r, work).is_empty());
}

/// The answer to work's request `g1` for one occurrence, at sequence `occurrence`, after `g2`
/// cancelled the whole meeting (no occurrence named) at sequence `series`; the receiving
/// server vouched for the organizer of the messages `vouched` (an SQL condition on
/// `messages`) selects. What came back, the messages of the rows queued, and the request's.
async fn answered_after_a_series_cancellation(
    occurrence: i32,
    series: i32,
    vouched: &str,
) -> (Came, Vec<Option<i64>>, i64) {
    let (r, (work, request)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1", "g2"]);
        m.calendar(work, primary(WORK_ADDRESS), Vec::new());
        let one = Invite {
            sequence: occurrence,
            recurrence_id: Some(";VALUE=DATE:20251008"),
            recurring: true,
            ..REQUEST
        };
        let request = m.invite("g1", one);
        let whole = Invite {
            method: "cancel",
            sequence: series,
            recurring: true,
            ..REQUEST
        };
        m.invite("g2", whole);
        m.sql(&format!(
            "UPDATE messages SET vouched_domains = '[\"example.com\"]' WHERE {vouched};"
        ));
        (work, request)
    })
    .await;

    let came = came(&r, &answer(request, Answer::Accepted, "tok-1")).await;

    let queued = rows(&r, work).iter().map(|row| row.message_id).collect();
    (came, queued, request)
}

/// RFC 5546 §3.2.5: a cancellation that names no occurrence cancels the whole repeating
/// meeting, so a verified one with a higher sequence covers a request for one occurrence.
#[tokio::test]
async fn a_newer_verified_cancellation_of_the_whole_series_refuses_an_occurrences_request() {
    let (came, queued, _) = answered_after_a_series_cancellation(1, 2, "1 = 1").await;

    let refused = Came::Refused(ErrorCode::InvalidInput, CANCELLED.into());
    assert_eq!((came, queued), (refused, Vec::new()));
}

/// A cancellation of the whole series with a lower sequence than the occurrence's request
/// leaves that request answerable, though it arrives after it.
#[tokio::test]
async fn an_older_cancellation_of_the_whole_series_leaves_an_occurrences_request_answerable() {
    let (came, queued, request) = answered_after_a_series_cancellation(2, 1, "1 = 1").await;

    assert!(matches!(came, Came::Queued(_)), "{came:?}");
    assert_eq!(queued, vec![Some(request)]);
}

/// A cancellation of the whole series whose organizer the receiving server did not vouch for
/// leaves a verified request for one occurrence answerable, as for the same occurrence.
#[tokio::test]
async fn an_unverified_cancellation_of_the_whole_series_leaves_a_verified_occurrence_answerable() {
    let (came, queued, request) =
        answered_after_a_series_cancellation(1, 2, "remote_id = 'g1'").await;

    assert!(matches!(came, Came::Queued(_)), "{came:?}");
    assert_eq!(queued, vec![Some(request)]);
}

/// What an answer came to: `Ok` when it queued one row (whatever its id), else the outcome.
fn queued_or(came: Came) -> Result<(), Came> {
    match came {
        Came::Queued(_) => Ok(()),
        other => Err(other),
    }
}

/// Only a higher sequence lets a cancellation of the whole series cover an occurrence: one of
/// the same sequence leaves the occurrence's request answerable, though it arrives later.
#[tokio::test]
async fn a_whole_series_cancellation_of_the_same_sequence_leaves_an_occurrences_request_answerable()
{
    let (came, queued, request) = answered_after_a_series_cancellation(1, 1, "1 = 1").await;

    assert_eq!((queued_or(came), queued), (Ok(()), vec![Some(request)]));
}

/// A verified cancellation that names another occurrence cancels only that one: with a higher
/// sequence, it leaves both the series' request and this occurrence's request answerable.
#[tokio::test]
async fn a_cancellation_of_another_occurrence_leaves_the_series_and_this_occurrence_answerable() {
    let (r, (work, requests)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1", "g2", "g3"]);
        m.calendar(work, primary(WORK_ADDRESS), Vec::new());
        let series = Invite {
            recurring: true,
            ..REQUEST
        };
        let this = Invite {
            recurrence_id: Some(";VALUE=DATE:20251008"),
            ..series
        };
        let requests = [m.invite("g1", series), m.invite("g2", this)];
        let other = Invite {
            method: "cancel",
            sequence: 1,
            recurrence_id: Some(";VALUE=DATE:20251015"),
            ..series
        };
        m.invite("g3", other);
        m.sql("UPDATE messages SET vouched_domains = '[\"example.com\"]';");
        (work, requests)
    })
    .await;

    let mut outcomes = Vec::new();
    for (n, message) in (1..).zip(requests) {
        let request = answer(message, Answer::Accepted, &format!("tok-{n}"));
        outcomes.push(queued_or(came(&r, &request).await));
    }

    let queued: Vec<_> = rows(&r, work).iter().map(|row| row.message_id).collect();
    let expected = (vec![Ok(()), Ok(())], requests.map(Some).to_vec());
    assert_eq!((outcomes, queued), expected);
}

/// Only a cancellation of the whole series covers an occurrence: a verified newer request for
/// the series, which names no occurrence, neither outdates nor refuses an occurrence's request.
#[tokio::test]
async fn a_newer_request_for_the_series_leaves_an_occurrences_request_answerable() {
    let (r, (work, request)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1", "g2"]);
        m.calendar(work, primary(WORK_ADDRESS), Vec::new());
        let one = Invite {
            sequence: 1,
            recurrence_id: Some(";VALUE=DATE:20251008"),
            recurring: true,
            ..REQUEST
        };
        let request = m.invite("g1", one);
        let series = Invite {
            sequence: 2,
            recurring: true,
            ..REQUEST
        };
        m.invite("g2", series);
        m.sql("UPDATE messages SET vouched_domains = '[\"example.com\"]';");
        (work, request)
    })
    .await;

    let came = came(&r, &answer(request, Answer::Accepted, "tok-1")).await;

    let queued: Vec<_> = rows(&r, work).iter().map(|row| row.message_id).collect();
    assert_eq!((queued_or(came), queued), (Ok(()), vec![Some(request)]));
}

/// Message `id` of `m` is deleted, by a Rail from before the store kept the highest id
/// deleted (migration 18): the next message stored gets that number.
fn delete_as_before_the_upgrade(m: &Mail, id: i64) {
    m.sql(&format!(
        "DELETE FROM messages WHERE id = {id};
         UPDATE message_ids SET highest_deleted = 0;"
    ));
}

/// A number freed before migration 18 can name another message: an answer chosen from the
/// message that held it (by its provider id and account) is refused, and nothing is queued
/// for the invitation now under that number.
#[tokio::test]
async fn an_answer_chosen_from_a_message_whose_number_was_given_again_is_refused() {
    let (r, (work, first)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1"]);
        m.calendar(work, primary(WORK_ADDRESS), Vec::new());
        let first = m.invite("g1", REQUEST);
        delete_as_before_the_upgrade(m, first);
        m.deliver_at(work, "t2", &[("g2", BASE_MS)]);
        assert_eq!(
            m.message_id("g2"),
            first,
            "the store gives the freed number again"
        );
        let other = Invite {
            uid: Some("other@example.net"),
            organizer: Some("mallory@example.net"),
            ..REQUEST
        };
        m.invite("g2", other);
        (work, first)
    })
    .await;

    let came = came(&r, &chosen_from_g1(first)).await;

    assert_eq!(came, not_found(first));
    assert!(rows(&r, work).is_empty());
}

/// A number typed from an earlier listing, as `rsvp m<id>` is, whose message has left the
/// store since: the message stored after it has another number, so the answer is refused and
/// nothing is queued for that message's organizer.
#[tokio::test]
async fn an_answer_to_a_number_whose_message_left_goes_to_no_later_invitation() {
    let (r, (work, listed)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1"]);
        m.calendar(work, primary(WORK_ADDRESS), Vec::new());
        let listed = m.invite("g1", REQUEST);
        m.sql(&format!("DELETE FROM messages WHERE id = {listed};"));
        m.deliver_at(work, "t2", &[("g2", BASE_MS)]);
        let other = Invite {
            uid: Some("other@example.net"),
            organizer: Some("mallory@example.net"),
            ..REQUEST
        };
        m.invite("g2", other);
        (work, listed)
    })
    .await;
    let typed = CalendarRespondRequest {
        note: Some("Running late".into()),
        ..answer(listed, Answer::Accepted, "tok-1")
    };

    let came = came(&r, &typed).await;

    assert_eq!(came, not_found(listed));
    assert!(rows(&r, work).is_empty());
}

/// The answer the front end chose from work's message `g1`, which held number `message`,
/// with a note.
fn chosen_from_g1(message: i64) -> CalendarRespondRequest {
    chosen_from_g1_of("work", message)
}

/// `chosen_from_g1`, with `who` naming the account.
fn chosen_from_g1_of(who: &str, message: i64) -> CalendarRespondRequest {
    CalendarRespondRequest {
        target: RespondTarget::Invitation {
            message,
            series: false,
            message_remote: Some("g1".into()),
            account: Some(who.into()),
        },
        note: Some("Running late".into()),
        ..answer(message, Answer::Accepted, "tok-1")
    }
}

/// The refusal of message `message` as holding no invitation.
fn not_found(message: i64) -> Came {
    Came::Refused(
        ErrorCode::NotFound,
        format!("no invitation in message {message}"),
    )
}

/// An answer bound to the message that holds the number now is queued as before.
#[tokio::test]
async fn an_answer_chosen_from_the_message_holding_the_number_is_queued() {
    let (r, (work, message)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1"]);
        m.calendar(work, primary(WORK_ADDRESS), Vec::new());
        (work, m.invite("g1", REQUEST))
    })
    .await;

    let came = came(&r, &chosen_from_g1(message)).await;

    assert!(matches!(came, Came::Queued(_)), "{came:?}");
    assert_eq!(rows(&r, work).len(), 1);
}

/// The daemon reads `config.toml` for each answer, so a front end can hold the account's name
/// from before an edit. Its name and its address still name the account in another letter case,
/// as in every other request.
#[tokio::test]
async fn an_answer_names_its_account_by_name_or_address_in_any_letter_case() {
    for who in ["WORK", WORK_ADDRESS, "W@Example.COM"] {
        let (r, (work, message)) = invited(&[work()], |m| {
            let work = m.account("work", "tg", &["g1"]);
            m.calendar(work, primary(WORK_ADDRESS), Vec::new());
            (work, m.invite("g1", REQUEST))
        })
        .await;

        let came = came(&r, &chosen_from_g1_of(who, message)).await;

        assert!(matches!(came, Came::Queued(_)), "{who}: {came:?}");
        assert_eq!(rows(&r, work).len(), 1, "{who}");
    }
}

/// An account name that `config.toml` no longer has is the reason the refusal gives: the
/// message still holds its invitation.
#[tokio::test]
async fn an_answer_that_names_an_unknown_account_is_refused_for_the_account() {
    let (r, (work, message)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1"]);
        m.calendar(work, primary(WORK_ADDRESS), Vec::new());
        (work, m.invite("g1", REQUEST))
    })
    .await;

    let came = came(&r, &chosen_from_g1_of("renamed", message)).await;

    let Came::Refused(code, words) = came else {
        panic!("not refused: {came:?}");
    };
    assert_eq!(code, ErrorCode::NotFound);
    assert!(
        words.starts_with("no account named or addressed \"renamed\""),
        "{words}"
    );
    assert!(rows(&r, work).is_empty());
}

/// A provider id is unique only within its account: work's freed number given to home's
/// message of the same provider id still refuses the answer chosen in work.
#[tokio::test]
async fn an_answer_chosen_in_one_account_is_refused_for_the_same_message_id_in_another() {
    let accounts = [work(), account("home", "h@example.com", true)];
    let (r, (home, first)) = invited(&accounts, |m| {
        let work = m.account("work", "tg", &["g1"]);
        m.calendar(work, primary(WORK_ADDRESS), Vec::new());
        let first = m.invite("g1", REQUEST);
        delete_as_before_the_upgrade(m, first);
        let home = m.account("home", "th", &["g1"]);
        assert_eq!(
            m.message_id("g1"),
            first,
            "the freed number goes to home's g1"
        );
        m.calendar(home, primary("h@example.com"), Vec::new());
        let other = Invite {
            uid: Some("other@example.net"),
            organizer: Some("mallory@example.net"),
            attendee: Some("h@example.com"),
            ..REQUEST
        };
        m.invite("g1", other);
        (home, first)
    })
    .await;

    let came = came(&r, &chosen_from_g1(first)).await;

    assert_eq!(came, not_found(first));
    assert!(rows(&r, home).is_empty());
}

#[tokio::test]
async fn an_invitation_to_an_account_with_no_primary_calendar_stored_is_refused() {
    let (r, message) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1"]);
        let team = own_calendar("team@group.calendar.google.com");
        m.calendar(work, team, vec![budget("e1")]);
        m.invite("g1", REQUEST)
    })
    .await;

    let came = came(&r, &answer(message, Answer::Accepted, "tok-1")).await;

    let words = "Rail has not read work's calendars yet; try again after the next sync.";
    assert_eq!(came, Came::Refused(ErrorCode::InvalidInput, words.into()));
}

/// No message, a message with no invitation, an account with its calendar off and one
/// `config.toml` does not list are all the same "not found".
#[tokio::test]
async fn an_invitation_rail_cannot_show_is_not_found() {
    let accounts = [work(), account("home", "h@example.com", false)];
    let (r, messages) = invited(&accounts, |m| {
        let work = m.account("work", "tg", &["g1"]);
        m.calendar(work, primary(WORK_ADDRESS), Vec::new());
        let home = m.account("home", "th", &["h1"]);
        m.calendar(home, primary("h@example.com"), Vec::new());
        m.unlisted(&["z1"]);
        let plain = m.message_id("g1");
        let retro = |uid| Invite {
            uid: Some(uid),
            ..REQUEST
        };
        let off = m.invite("h1", retro("home@example.com"));
        let gone = m.invite("z1", retro("gone@example.com"));
        [999_999, plain, off, gone]
    })
    .await;

    let mut refusals = Vec::new();
    for message in messages {
        refusals.push(came(&r, &answer(message, Answer::Accepted, "tok-1")).await);
    }

    let missing = |message: i64| {
        Came::Refused(
            ErrorCode::NotFound,
            format!("no invitation in message {message}"),
        )
    };
    assert_eq!(refusals, Vec::from(messages.map(missing)));
}

/// A stored event is refused as an answer to it from the calendar is.
#[tokio::test]
async fn an_invitation_to_a_stored_event_the_account_organizes_is_refused() {
    let (r, message) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &["g1"]);
        let organized = RemoteEvent {
            my_response: Response::Organizer,
            ..budget("e1")
        };
        m.calendar(work, primary(WORK_ADDRESS), vec![organized]);
        m.invite("g1", REQUEST)
    })
    .await;

    let came = came(&r, &answer(message, Answer::Accepted, "tok-1")).await;

    assert_eq!(
        came,
        Came::Refused(ErrorCode::InvalidInput, ORGANIZER.into())
    );
}
