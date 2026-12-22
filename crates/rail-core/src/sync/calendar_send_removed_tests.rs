//! A deletion whose calendar leaves the provider's list while the deletion waits, in the order
//! of the fault: a pass stores the list without the calendar, then the deletion finds its event
//! gone, which counts as sent. No read again can clear that row, since the store no longer has
//! its calendar, so the next list clears it. The account's other queued writes stay as they
//! were.

use super::calendar_send_event_tests::delete;
use super::calendar_send_tests::{
    HOUR, REVIEW, Rig, STANDUP, TEAM, Watch, invitation, passed, reply,
};
use super::calendar_tests::NOW;
use crate::calendar::change::ChangeScope;
use crate::provider::calendar::EventTarget;
use crate::provider::mock::calendar::own_calendar;
use crate::store::calendar_outbox::NewCalendarWrite;

/// Seconds from the start until the deletion is due: after the first two passes, which run at
/// once, and before the next timed one.
const DELETION_DUE: i64 = 60;
/// An event of the calendar `TEAM` that another queued answer waits for.
const PLANNING: &str = "planning";

/// `new` made in the calendar `TEAM`, due `not_before`.
fn in_team(new: NewCalendarWrite, not_before: i64) -> NewCalendarWrite {
    NewCalendarWrite {
        calendar_remote: TEAM.into(),
        not_before,
        ..new
    }
}

#[tokio::test(start_paused = true)]
async fn a_deletion_sent_after_its_calendar_left_the_list_is_cleared_and_the_rest_stay() {
    let rig = Rig::new();
    rig.h.mock.seed_calendar(own_calendar(TEAM));
    rig.h.mock.seed_event(TEAM, invitation(REVIEW));
    let deletion = delete("t1", (REVIEW, None), ChangeScope::One);
    let deletion = rig.seed(in_team(deletion, NOW + DELETION_DUE));
    let answer = rig.seed(reply(STANDUP, NOW + HOUR));
    let waiting = rig.seed(in_team(reply(PLANNING, NOW + HOUR), NOW + HOUR));
    let others = [answer, waiting].map(|id| rig.row(id).expect("queued"));
    let mut board = Watch::new(&rig.h.board);
    let running = rig.spawn();
    board.until(1, passed(1)).await;

    // The provider drops TEAM with its events. A pass stores the list without it; then the
    // deletion comes due, and two more passes list the primary calendar alone.
    rig.h.mock.with(|book| {
        book.calendars.retain(|calendar| calendar.remote_id != TEAM);
        book.events.remove(TEAM);
    });
    rig.h.wake.notify_one();
    board.until(2, passed(2)).await;
    let before_due = rig.h.mock.deletes();
    board.until(4, passed(4)).await;
    running.stop().await;

    assert!(before_due.is_empty(), "the list without TEAM came first");
    let review = EventTarget {
        calendar_remote: TEAM.into(),
        event_remote: REVIEW.into(),
        series_remote: None,
        scope: ChangeScope::One,
    };
    assert_eq!(rig.h.mock.deletes(), [review], "the deletion was sent once");
    assert_eq!(
        rig.row(deletion),
        None,
        "the deletion sent after TEAM left goes with a later list"
    );
    assert_eq!(
        [answer, waiting].map(|id| rig.row(id)),
        others.map(Some),
        "the account's other queued writes stay as they were"
    );
}
