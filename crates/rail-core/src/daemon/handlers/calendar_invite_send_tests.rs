//! An answer to an invitation in mail through a daemon whose calendar task runs and sends
//! (`calendar_task_fixture`): what reaches the provider. The mock takes an answer either for a
//! stored event (`responds`) or for the invitation (`invitations`). The second stands for both
//! ways the Google provider answers an invitation with no stored event: through the event that
//! Google Calendar holds for its UID, or by mail to the organizer (`provider/gcal/invite.rs`).

use super::calendar_invite_check_tests::CANCELLED;
use super::calendar_invite_tests::{Came, Mail, WORK_ADDRESS, answer, came, primary, rows, work};
use super::calendar_task_fixture::{Running, running};
use crate::calendar::model::Answer;
use crate::ops::ErrorCode;
use crate::provider::mock::calendar::MockCalendar;
use crate::store::invitation_read_tests::{Invite, REQUEST};

/// What the provider received: how many answers went to a stored event, and the provider ids
/// of the messages whose invitation was answered, in order.
type Received = (usize, Vec<String>);

fn received(r: &Running) -> Received {
    let invitations = r.calendar.invitations().into_iter();
    let messages = invitations.map(|call| call.message_remote).collect();
    (r.calendar.responds().len(), messages)
}

/// The issue's store: work's request `g1` and, when `cancelled`, a cancellation `g2` of the same
/// meeting with a higher sequence; the receiving server vouched for both organizers. The
/// primary calendar is stored with no event (the event was removed). The account's id and
/// `g1`'s number.
fn request_mail(cancelled: bool) -> impl FnOnce(&mut Mail) -> (i64, i64) {
    move |m| {
        let work = m.account("work", "tg", &["g1", "g2"]);
        m.calendar(work, primary(WORK_ADDRESS), Vec::new());
        let request = m.invite("g1", REQUEST);
        if cancelled {
            let cancel = Invite {
                method: "cancel",
                sequence: 1,
                ..REQUEST
            };
            m.invite("g2", cancel);
        }
        m.sql("UPDATE messages SET vouched_domains = '[\"example.com\"]';");
        (work, request)
    }
}

/// Accept `g1` with no grace in a daemon over `request_mail(cancelled)` whose provider lists
/// the primary calendar with no event, then let the calendar task send what was queued. What
/// came back, how many rows the account has, and what the provider received.
async fn answered(cancelled: bool) -> (Came, usize, Received) {
    let calendar = MockCalendar::new();
    calendar.seed_calendar(primary(WORK_ADDRESS));
    let (r, (work, request)) = running(&[work()], calendar, request_mail(cancelled)).await;

    let came = came(&r.daemon, &answer(request, Answer::Accepted, "tok-1")).await;
    r.sent_what_was_queued().await;

    (came, rows(&r.daemon, work).len(), received(&r))
}

/// The answer is refused and nothing is queued; after the calendar task passed twice the
/// provider received nothing: no answer to an event, none to the invitation, so no mail.
#[tokio::test]
async fn a_request_a_newer_verified_cancellation_covers_is_refused_and_nothing_is_sent() {
    let outcome = answered(true).await;

    let refused = Came::Refused(ErrorCode::InvalidInput, CANCELLED.into());
    assert_eq!(outcome, (refused, 0, (0, Vec::new())));
}

/// The positive control: the same daemon without the cancellation queues the answer, and the
/// provider receives it once, for `g1`'s invitation.
#[tokio::test]
async fn the_same_request_with_no_cancellation_reaches_the_provider_once() {
    let (came, _, received) = answered(false).await;

    assert!(matches!(came, Came::Queued(_)), "{came:?}");
    assert_eq!(received, (0, vec!["g1".to_string()]));
}
