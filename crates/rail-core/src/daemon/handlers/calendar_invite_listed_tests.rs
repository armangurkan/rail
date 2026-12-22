//! An answer to an invitation chosen from a real `calendar.invitations` listing, through a real
//! daemon, when the listed message's number goes to another message between the listing and
//! the answer. No account's engine starts (`invited`), so only the test writes the store.

use super::calendar_invite_tests::{
    Came, WORK_ADDRESS, answer, came, invited, primary, rows, work,
};
use crate::auth::unix_now;
use crate::calendar::model::Answer;
use crate::ops::op::CalendarInvitations;
use crate::ops::{CalendarInvitationsRequest, CalendarRespondRequest, ErrorCode, RespondTarget};
use crate::paths::Paths;
use crate::store::Store;
use crate::store::invitation_read_tests::{Invite, REQUEST, deliver_at, invite, message_id};

const MILLIS_PER_SEC: i64 = 1_000;

/// Another organizer's invitation to another meeting.
const OTHER: Invite = Invite {
    uid: Some("other@example.net"),
    organizer: Some("mallory@example.net"),
    ..REQUEST
};

/// Now, in Unix milliseconds: an arrival the listing's window holds.
fn arrived_now() -> i64 {
    unix_now() * MILLIS_PER_SEC
}

/// In the running daemon's store, delete message `id` as a Rail from before migration 18 did,
/// so that the store gives its number again, then store work's message `g2` carrying `OTHER`.
/// The number `g2` got.
fn give_the_number_to_another_invitation(paths: &Paths, work: i64, id: i64) -> i64 {
    let mut store = Store::open(&paths.db_file()).unwrap();
    let delete = format!(
        "DELETE FROM messages WHERE id = {id};
         UPDATE message_ids SET highest_deleted = 0;"
    );
    store.conn().execute_batch(&delete).unwrap();
    deliver_at(&mut store, work, "t2", &[("g2", arrived_now())]);
    invite(&store, "g2", OTHER);
    message_id(&store, "g2")
}

/// The issue's sequence: the selection comes from the listing, the listed number is given to
/// another organizer's invitation, then the selection is submitted with a note. It is refused
/// as a message with no invitation, and the queue stays empty.
#[tokio::test]
async fn an_answer_to_a_listed_invitation_whose_number_went_to_another_queues_nothing() {
    let (r, (work, listed)) = invited(&[work()], |m| {
        let work = m.account("work", "tg", &[]);
        m.deliver_at(work, "tg", &[("g1", arrived_now())]);
        m.calendar(work, primary(WORK_ADDRESS), Vec::new());
        (work, m.invite("g1", REQUEST))
    })
    .await;
    let everyone = CalendarInvitationsRequest {
        account: None,
        message: None,
    };
    let reply = r.client.call::<CalendarInvitations>(&everyone).await;
    let listing = reply.unwrap().invitations;
    let selections: Vec<_> = (listing.iter())
        .map(|i| (i.message, i.message_remote.as_str(), i.account.as_str()))
        .collect();
    assert_eq!(selections, vec![(listed, "g1", "work")]);
    let chosen = &listing[0];
    let again = give_the_number_to_another_invitation(&r.paths, work, chosen.message);
    assert_eq!(again, listed, "the store gives the listed number to g2");
    let submitted = CalendarRespondRequest {
        target: RespondTarget::Invitation {
            message: chosen.message,
            series: false,
            message_remote: Some(chosen.message_remote.clone()),
            account: Some(chosen.account.clone()),
        },
        note: Some("Running late".into()),
        ..answer(chosen.message, Answer::Accepted, "tok-1")
    };

    let came = came(&r, &submitted).await;

    let missing = format!("no invitation in message {listed}");
    let refused = Came::Refused(ErrorCode::NotFound, missing);
    assert_eq!((came, rows(&r, work).len()), (refused, 0));
}
