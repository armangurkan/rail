//! The undo hint on the calendar's key bar (`… · z undoes`) goes when a later action changes what
//! `z` takes back: when an answer is sent, which `z` waits for from then on, and when an action
//! whose reply gives no notice leaves `z` another record, or none. A notice that offers no `z`
//! stays.

use crossterm::event::KeyCode;
use rail_core::ops::{CalendarUndoResponse, EventSummary, OpError, WriteState};

use super::delete_tests::{QUEUED_ROW, provisional, retro};
use super::new_event_tests::{Flow, TYPED};
use super::undo_deletions_tests::{
    adding, answer_out, deletion_out, note_saved, planning, queued, removal_out, took_back,
};
use super::undo_order_tests::{answer_token, friday, friday_with, guest};
use crate::tui::app::Msg;
use crate::tui::screen::Screen;
use crate::tui::test_util::{key, settle};

/// The new event of `event_added`, as the calendar shows it while its row waits, today 17:00 to
/// 17:30 UTC.
fn just_added() -> EventSummary {
    let mut event = provisional(WriteState::Queued);
    event.id = -QUEUED_ROW;
    event.when = retro().when;
    if let Some(mark) = event.write.as_mut() {
        mark.row = queued("added".into());
    }
    event
}

/// A new event saved: a record for `z`, and its hint.
async fn event_added(flow: &mut Flow) {
    flow.editor_writes(TYPED, 0);
    flow.press(KeyCode::Char('n')).await;
    flow.press(KeyCode::Char('y')).await;
    assert_eq!(flow.notice(), Some("added \"Budget sync\" · z undoes"));
}

/// Retro review's deletion is queued and offers `z`, then Budget sync is answered: `z` waits for
/// the answer from then on, so the offer goes, and `z` takes the answer back.
#[tokio::test]
async fn a_deletions_hint_goes_when_an_answer_is_sent() {
    let mut flow = friday().await;
    let deletion = deletion_out(&mut flow, retro()).await;
    settle(&mut flow.screen, deletion).await;
    assert_eq!(flow.notice(), Some("deleted \"Retro review\" · z undoes"));
    flow.press(KeyCode::Char('K')).await;

    let answer = answer_out(&mut flow).await;

    assert_eq!(flow.notice(), None);
    flow.press(KeyCode::Char('z')).await;
    settle(&mut flow.screen, answer).await;
    took_back(&flow, answer_token(&flow));
}

/// A note save's hint, then an answer: the note save is no longer what `z` takes back.
#[tokio::test]
async fn a_note_saves_hint_goes_when_an_answer_is_sent() {
    let mut flow = friday().await;
    note_saved(&mut flow).await;

    let _answer = answer_out(&mut flow).await;

    assert_eq!(flow.notice(), None);
}

/// An event save's hint, then an answer: the new event is no longer what `z` takes back.
#[tokio::test]
async fn an_event_saves_hint_goes_when_an_answer_is_sent() {
    let mut flow = friday().await;
    event_added(&mut flow).await;

    let _answer = answer_out(&mut flow).await;

    assert_eq!(flow.notice(), None);
}

/// An answer's hint, then another answer: `z` waits for the newer one.
#[tokio::test]
async fn an_answers_hint_goes_when_another_answer_is_sent() {
    let mut flow = friday().await;
    let first = answer_out(&mut flow).await;
    settle(&mut flow.screen, first).await;
    assert_eq!(flow.notice(), Some("accepted · z undoes"));

    let _second = answer_out(&mut flow).await;

    assert_eq!(flow.notice(), None);
}

/// Retro review's deletion is refused, then Budget sync is answered: the reason offers no `z`, so
/// it stays.
#[tokio::test]
async fn a_refusal_stays_when_an_answer_is_sent() {
    let mut flow = friday().await;
    let refusal = OpError::invalid_input("The event changed since Rail read it.");
    flow.fake.delete_answer(Err(refusal));
    let deletion = deletion_out(&mut flow, retro()).await;
    settle(&mut flow.screen, deletion).await;
    let refused = "Could not delete the event: The event changed since Rail read it.";
    assert_eq!(flow.notice(), Some(refused));
    flow.press(KeyCode::Char('K')).await;

    let _answer = answer_out(&mut flow).await;

    assert_eq!(flow.notice(), Some(refused));
}

/// An answer and Retro review's deletion are out; the answer is queued and offers `z`. While the
/// removal of a new event is out, `z` still takes the answer back, so the offer stays. Then the
/// deletion is queued: it says nothing, but it is what `z` takes back now, so the offer goes.
#[tokio::test]
async fn an_answers_hint_goes_when_a_silent_deletion_takes_its_place() {
    let mut flow = friday_with(vec![guest(), retro(), adding()]).await;
    let answer = answer_out(&mut flow).await;
    let deletion = deletion_out(&mut flow, retro()).await;
    settle(&mut flow.screen, answer).await;
    let _removal = removal_out(&mut flow).await;
    assert_eq!(flow.notice(), Some("accepted · z undoes"));

    settle(&mut flow.screen, deletion).await;

    assert_eq!(flow.notice(), None);
    flow.press(KeyCode::Char('z')).await;
    let [deleted] = flow.fake.delete_requests().try_into().unwrap();
    took_back(&flow, deleted.client_token);
}

/// An answer and two deletions are out; the answer is queued and offers `z`. Retro review's
/// deletion is queued while the later one is still out, which leaves nothing for `z`: the offer
/// goes.
#[tokio::test]
async fn an_answers_hint_goes_when_a_silent_deletion_spends_its_record() {
    let mut flow = friday_with(vec![guest(), retro(), planning()]).await;
    let answer = answer_out(&mut flow).await;
    let earlier = deletion_out(&mut flow, retro()).await;
    let _later = deletion_out(&mut flow, planning()).await;
    settle(&mut flow.screen, answer).await;
    assert_eq!(flow.notice(), Some("accepted · z undoes"));

    settle(&mut flow.screen, earlier).await;

    assert_eq!(flow.notice(), None);
    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("Nothing to undo."));
}

/// A new event is saved and offers `z`; its removal is sent, then another new event's. The first
/// removal says nothing, but took back what `z` would have: the offer goes.
#[tokio::test]
async fn an_event_saves_hint_goes_when_a_silent_removal_took_it_back() {
    let mut flow = friday_with(vec![guest(), just_added(), adding()]).await;
    event_added(&mut flow).await;
    flow.press(KeyCode::Char('J')).await;
    assert_eq!(flow.screen.choice.id, Some(just_added().id));
    flow.press(KeyCode::Char('x')).await;
    let first = flow.screen.update(Msg::Key(key(KeyCode::Char('y'))));
    let _second = removal_out(&mut flow).await;
    assert_eq!(flow.notice(), Some("added \"Budget sync\" · z undoes"));

    flow.fake.undo_answer(Ok(CalendarUndoResponse {
        undone: vec![QUEUED_ROW],
        too_late: Vec::new(),
        in_doubt: Vec::new(),
    }));
    settle(&mut flow.screen, first).await;

    assert_eq!(flow.notice(), None);
    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("Nothing to undo."));
}
