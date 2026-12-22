//! What `z` over the calendar takes back while deletions of events are out. The removal of a new
//! event, which leaves nothing for `z`, hides no earlier deletion from it, and neither does a
//! later deletion that was refused. A deletion queued while a later one is still out leaves
//! nothing for `z` either: not itself, and nothing older, also when the later one is then
//! refused. A deletion queued while a later answer is out offers no `z`, because `z` waits for
//! that answer, unless a note save is out too. And `z` pressed again goes on waiting for the
//! answer the first one waits for.

use crossterm::event::KeyCode;
use rail_core::ops::{
    CalendarWriteResponse, EventSummary, OpError, RespondOutcome, RowToken, WriteState,
};

use super::delete_tests::{QUEUED_ROW, provisional, retro, undone};
use super::edit_tests::budget_detail;
use super::fixtures::{organized, timed};
use super::new_event_tests::Flow;
use super::undo_order_tests::{CHANGED, answer_token, friday, friday_with, guest};
use crate::tui::app::{Effect, Msg};
use crate::tui::screen::Screen;
use crate::tui::test_util::{key, settle};

/// The day's third event, after Retro review, which the account organizes too.
const PLANNING: i64 = 33;
/// The day's fourth event, after Planning, which the account organizes too.
const HIRING: i64 = 34;

/// Planning, today 18:00 to 18:30 UTC.
pub(super) fn planning() -> EventSummary {
    let at = timed(PLANNING, "UTC", "2025-10-10T18:00", "2025-10-10T18:30", "");
    EventSummary {
        when: at.when,
        ..organized(PLANNING, "Planning")
    }
}

/// Hiring, today 19:00 to 19:30 UTC.
fn hiring() -> EventSummary {
    let at = timed(HIRING, "UTC", "2025-10-10T19:00", "2025-10-10T19:30", "");
    EventSummary {
        when: at.when,
        ..organized(HIRING, "Hiring")
    }
}

/// A new event Rail is still adding, today 18:00 to 18:30 UTC.
pub(super) fn adding() -> EventSummary {
    EventSummary {
        when: planning().when,
        ..provisional(WriteState::Queued)
    }
}

/// The row the fake queued a write as, under `client_token`.
pub(super) fn queued(client_token: String) -> RowToken {
    RowToken {
        row: QUEUED_ROW,
        client_token,
    }
}

/// An acceptance of the chosen event sent, its reply held.
pub(super) async fn answer_out(flow: &mut Flow) -> Vec<Effect> {
    flow.press(KeyCode::Char('y')).await;
    flow.screen.update(Msg::Key(key(KeyCode::Char('a'))))
}

/// `event`, the next one of the day, chosen, and its deletion sent, its reply held.
pub(super) async fn deletion_out(flow: &mut Flow, event: EventSummary) -> Vec<Effect> {
    flow.press(KeyCode::Char('J')).await;
    assert_eq!(flow.screen.choice.id, Some(event.id));
    flow.fake.set_event(budget_detail(event));
    flow.press(KeyCode::Char('x')).await;
    flow.screen.update(Msg::Key(key(KeyCode::Char('y'))))
}

/// The new event, the next one of the day, chosen, and its removal sent, its reply held.
pub(super) async fn removal_out(flow: &mut Flow) -> Vec<Effect> {
    flow.fake.undo_answer(Ok(undone(false)));
    flow.press(KeyCode::Char('J')).await;
    assert_eq!(flow.screen.choice.id, Some(adding().id));
    flow.press(KeyCode::Char('x')).await;
    flow.screen.update(Msg::Key(key(KeyCode::Char('y'))))
}

/// Budget sync's note changed and saved: a record for `z`.
pub(super) async fn note_saved(flow: &mut Flow) {
    flow.editor_writes(CHANGED, 0);
    flow.press(KeyCode::Char('a')).await;
    let saved = flow.notice().unwrap_or_default();
    assert!(saved.ends_with(" · z undoes"), "{saved}");
    assert_eq!(flow.fake.note_sets().len(), 1);
}

/// The one undo sent is for the row queued under `client_token`.
pub(super) fn took_back(flow: &Flow, client_token: String) {
    assert_eq!(flow.fake.undo_requests(), [vec![queued(client_token)]]);
}

/// An answer out, then Retro review's deletion, then the removal of a new event: the deletion is
/// newer than the answer, so `z` does not wait for the answer.
#[tokio::test]
async fn a_removal_hides_no_deletion_still_out_from_z() {
    let mut flow = friday_with(vec![guest(), retro(), adding()]).await;
    let answer = answer_out(&mut flow).await;
    let _deletion = deletion_out(&mut flow, retro()).await;
    let _removal = removal_out(&mut flow).await;

    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("Nothing to undo."));
    settle(&mut flow.screen, answer).await;

    assert_eq!(flow.fake.undo_requests(), Vec::<Vec<RowToken>>::new());
}

/// Retro review's deletion out, then the removal of a new event: the removal's reply gives the
/// notice and leaves nothing for `z`, so `z` takes back the deletion.
#[tokio::test]
async fn a_deletion_a_removal_followed_is_what_z_takes_back() {
    let mut flow = friday_with(vec![guest(), retro(), adding()]).await;
    let deletion = deletion_out(&mut flow, retro()).await;
    let removal = removal_out(&mut flow).await;
    settle(&mut flow.screen, deletion).await;
    assert_eq!(flow.notice(), None, "the deletion says nothing");
    settle(&mut flow.screen, removal).await;
    assert_eq!(flow.notice(), Some("removed the new event \"Budget sync\""));

    flow.press(KeyCode::Char('z')).await;

    let removed = adding().write.map(|mark| vec![mark.row]).unwrap();
    let [deleted] = flow.fake.delete_requests().try_into().unwrap();
    let taken = vec![queued(deleted.client_token)];
    assert_eq!(flow.fake.undo_requests(), [removed, taken]);
}

/// An answer out, then Retro review's and Planning's deletions, and Planning's is refused: Retro
/// review's is still newer than the answer, so `z` does not wait, and takes it back once queued.
#[tokio::test]
async fn a_refused_later_deletion_leaves_the_earlier_one_for_z() {
    let mut flow = friday_with(vec![guest(), retro(), planning()]).await;
    let _answer = answer_out(&mut flow).await;
    let earlier = deletion_out(&mut flow, retro()).await;
    let later = deletion_out(&mut flow, planning()).await;
    let refusal = OpError::invalid_input("The event changed since Rail read it.");
    flow.fake.delete_answer(Err(refusal));
    settle(&mut flow.screen, later).await;

    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("Nothing to undo."));
    let row = queued("earlier".into());
    flow.fake.delete_answer(Ok(CalendarWriteResponse { row }));
    settle(&mut flow.screen, earlier).await;
    flow.press(KeyCode::Char('z')).await;

    took_back(&flow, "earlier".into());
}

/// Retro review's deletion out, then an answer, then Planning's deletion: the newest of the three
/// is a deletion, so `z` does not wait for the answer.
#[tokio::test]
async fn z_does_not_wait_for_an_answer_sent_between_two_deletions() {
    let mut flow = friday_with(vec![guest(), retro(), planning()]).await;
    let _earlier = deletion_out(&mut flow, retro()).await;
    flow.press(KeyCode::Char('K')).await;
    let answer = answer_out(&mut flow).await;
    flow.press(KeyCode::Char('J')).await;
    let _later = deletion_out(&mut flow, planning()).await;

    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("Nothing to undo."));
    settle(&mut flow.screen, answer).await;

    assert_eq!(flow.fake.undo_requests(), Vec::<Vec<RowToken>>::new());
}

/// Retro review's deletion is queued while Planning's is still out: `z` takes back neither of
/// them, and Planning's once it is queued.
#[tokio::test]
async fn a_deletion_queued_while_a_later_one_is_out_is_not_what_z_takes_back() {
    let mut flow = friday_with(vec![guest(), retro(), planning()]).await;
    let earlier = deletion_out(&mut flow, retro()).await;
    let later = deletion_out(&mut flow, planning()).await;
    settle(&mut flow.screen, earlier).await;

    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("Nothing to undo."));
    settle(&mut flow.screen, later).await;
    assert_eq!(flow.notice(), Some("deleted \"Planning\" · z undoes"));
    flow.press(KeyCode::Char('z')).await;

    let [_, deleted] = flow.fake.delete_requests().try_into().unwrap();
    took_back(&flow, deleted.client_token);
}

/// Three deletions are out and the middle one is queued first: the last one is still out, so `z`
/// takes back none of them.
#[tokio::test]
async fn a_deletion_queued_between_two_still_out_is_not_what_z_takes_back() {
    let mut flow = friday_with(vec![guest(), retro(), planning(), hiring()]).await;
    let _first = deletion_out(&mut flow, retro()).await;
    let middle = deletion_out(&mut flow, planning()).await;
    let _last = deletion_out(&mut flow, hiring()).await;
    settle(&mut flow.screen, middle).await;

    flow.press(KeyCode::Char('z')).await;

    assert_eq!(flow.notice(), Some("Nothing to undo."));
    assert_eq!(flow.fake.undo_requests(), Vec::<Vec<RowToken>>::new());
}

/// Retro review's deletion is queued while Planning's is still out, and Planning's is then
/// refused: the refusal brings nothing back to `z`, which the later deletion had taken.
#[tokio::test]
async fn a_refused_later_deletion_brings_no_queued_one_back_to_z() {
    let mut flow = friday_with(vec![guest(), retro(), planning()]).await;
    let earlier = deletion_out(&mut flow, retro()).await;
    let later = deletion_out(&mut flow, planning()).await;
    settle(&mut flow.screen, earlier).await;
    let refusal = OpError::invalid_input("The event changed since Rail read it.");
    flow.fake.delete_answer(Err(refusal));
    settle(&mut flow.screen, later).await;

    flow.press(KeyCode::Char('z')).await;

    assert_eq!(flow.notice(), Some("Nothing to undo."));
    assert_eq!(flow.fake.undo_requests(), Vec::<Vec<RowToken>>::new());
}

/// A note is saved, then Retro review's deletion is queued while Planning's is still out: the
/// note save is older than a queued deletion, so `z` does not write the note back.
#[tokio::test]
async fn a_deletion_queued_while_a_later_one_is_out_spends_an_older_record() {
    let mut flow = friday_with(vec![guest(), retro(), planning()]).await;
    note_saved(&mut flow).await;
    let earlier = deletion_out(&mut flow, retro()).await;
    let _later = deletion_out(&mut flow, planning()).await;
    settle(&mut flow.screen, earlier).await;

    flow.press(KeyCode::Char('z')).await;

    assert_eq!(flow.notice(), Some("Nothing to undo."));
    assert_eq!(flow.fake.note_sets().len(), 1, "z sent no note save");
}

/// Retro review's deletion out, then an answer: `z` would wait for the answer, so the deletion's
/// reply offers no `z`. The answer's reply offers it, and `z` takes the answer back.
#[tokio::test]
async fn a_deletion_queued_while_a_later_answer_is_out_offers_no_z() {
    let mut flow = friday().await;
    let deletion = deletion_out(&mut flow, retro()).await;
    flow.press(KeyCode::Char('K')).await;
    let answer = answer_out(&mut flow).await;

    settle(&mut flow.screen, deletion).await;
    assert_eq!(flow.notice(), Some("deleted \"Retro review\""));
    settle(&mut flow.screen, answer).await;
    assert_eq!(flow.notice(), Some("accepted · z undoes"));
    flow.press(KeyCode::Char('z')).await;

    took_back(&flow, answer_token(&flow));
}

/// Retro review's deletion out, then an answer, then a note save: `z` does not wait for the
/// answer while the note save is out, so the deletion's reply offers `z`, which takes it back.
#[tokio::test]
async fn a_deletion_queued_while_an_answer_and_a_note_save_are_out_offers_z() {
    let mut flow = friday().await;
    let deletion = deletion_out(&mut flow, retro()).await;
    flow.press(KeyCode::Char('K')).await;
    let _answer = answer_out(&mut flow).await;
    flow.fake.hold_note_set();
    flow.editor_writes(CHANGED, 0);
    flow.press(KeyCode::Char('a')).await;
    assert!(flow.screen.saving_note(), "the note save is out");

    settle(&mut flow.screen, deletion).await;
    assert_eq!(flow.notice(), Some("deleted \"Retro review\" · z undoes"));
    flow.press(KeyCode::Char('z')).await;

    let [deleted] = flow.fake.delete_requests().try_into().unwrap();
    took_back(&flow, deleted.client_token);
}

/// Retro review's deletion is queued while a later answer is out, and the answer turns out to be
/// one already given: nothing newer than the deletion was queued, so `z` takes the deletion back.
#[tokio::test]
async fn a_later_answer_already_given_leaves_the_queued_deletion_for_z() {
    let mut flow = friday().await;
    let deletion = deletion_out(&mut flow, retro()).await;
    flow.press(KeyCode::Char('K')).await;
    let answer = answer_out(&mut flow).await;
    settle(&mut flow.screen, deletion).await;
    flow.fake.respond_answer(Ok(RespondOutcome::Already));
    settle(&mut flow.screen, answer).await;
    assert_eq!(flow.notice(), Some("You already accepted."));

    flow.press(KeyCode::Char('z')).await;

    let [deleted] = flow.fake.delete_requests().try_into().unwrap();
    took_back(&flow, deleted.client_token);
}

/// `z` waits for an answer out, Retro review's deletion is sent, and `z` comes again: it goes on
/// waiting and says so again. One undo is sent, the answer's, and the deletion's reply offers
/// the next `z`.
#[tokio::test]
async fn a_second_z_goes_on_waiting_for_the_answer_the_first_one_waits_for() {
    let mut flow = friday().await;
    let answer = answer_out(&mut flow).await;
    flow.press(KeyCode::Char('z')).await;
    let deletion = deletion_out(&mut flow, retro()).await;

    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("undoing…"));
    settle(&mut flow.screen, answer).await;
    settle(&mut flow.screen, deletion).await;

    took_back(&flow, answer_token(&flow));
    assert_eq!(flow.notice(), Some("deleted \"Retro review\" · z undoes"));
}

/// `z` waits for an answer out, and Retro review's deletion is queued before the answer: its reply
/// offers `z`, which takes the deletion back. The answer goes back too once it is queued.
#[tokio::test]
async fn a_second_z_takes_back_a_deletion_queued_since_the_first_one() {
    let mut flow = friday().await;
    let answer = answer_out(&mut flow).await;
    flow.press(KeyCode::Char('z')).await;
    let deletion = deletion_out(&mut flow, retro()).await;
    settle(&mut flow.screen, deletion).await;
    assert_eq!(flow.notice(), Some("deleted \"Retro review\" · z undoes"));

    flow.press(KeyCode::Char('z')).await;
    settle(&mut flow.screen, answer).await;

    let [deleted] = flow.fake.delete_requests().try_into().unwrap();
    let taken = [deleted.client_token, answer_token(&flow)].map(|token| vec![queued(token)]);
    assert_eq!(flow.fake.undo_requests(), taken);
}

/// Retro review's deletion out, then an answer `z` waits for, and the deletion is queued first: it
/// is older than the answer, so its reply offers no `z`, and `z` pressed again still waits.
#[tokio::test]
async fn a_second_z_still_waits_when_an_older_deletion_is_queued_since_the_first_one() {
    let mut flow = friday().await;
    let deletion = deletion_out(&mut flow, retro()).await;
    flow.press(KeyCode::Char('K')).await;
    let answer = answer_out(&mut flow).await;
    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("undoing…"));
    settle(&mut flow.screen, deletion).await;
    assert_eq!(flow.notice(), Some("deleted \"Retro review\""));

    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("undoing…"));
    settle(&mut flow.screen, answer).await;

    took_back(&flow, answer_token(&flow));
}

/// A note is saved, `z` waits for a later answer, Retro review's deletion is sent, and `z` comes
/// again: the note save is older than the answer `z` waits for, so the note stays.
#[tokio::test]
async fn a_second_z_leaves_what_is_older_than_the_answer_the_first_one_waits_for() {
    let mut flow = friday().await;
    note_saved(&mut flow).await;
    let _answer = answer_out(&mut flow).await;
    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("undoing…"));
    let _deletion = deletion_out(&mut flow, retro()).await;

    flow.press(KeyCode::Char('z')).await;

    assert_eq!(flow.fake.note_sets().len(), 1, "z sent no note save");
}

/// `z` waits for an answer out, two deletions are sent and the earlier one is queued: nothing is
/// there for `z` to take back, so `z` pressed again still waits for the answer.
#[tokio::test]
async fn a_second_z_still_waits_when_a_queued_deletion_left_nothing_for_it() {
    let mut flow = friday_with(vec![guest(), retro(), planning()]).await;
    let answer = answer_out(&mut flow).await;
    flow.press(KeyCode::Char('z')).await;
    let earlier = deletion_out(&mut flow, retro()).await;
    let _later = deletion_out(&mut flow, planning()).await;
    settle(&mut flow.screen, earlier).await;

    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("undoing…"));
    settle(&mut flow.screen, answer).await;

    took_back(&flow, answer_token(&flow));
}

/// `z` waits for an answer out, a note save is sent, and `z` comes again: it goes on waiting, and
/// the answer is taken back once queued.
#[tokio::test]
async fn a_second_z_goes_on_waiting_while_a_note_save_is_out() {
    let mut flow = friday().await;
    let answer = answer_out(&mut flow).await;
    flow.press(KeyCode::Char('z')).await;
    flow.fake.hold_note_set();
    flow.editor_writes(CHANGED, 0);
    flow.press(KeyCode::Char('a')).await;
    assert!(flow.screen.saving_note(), "the note save is out");

    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("undoing…"));
    settle(&mut flow.screen, answer).await;

    took_back(&flow, answer_token(&flow));
}

/// `z` waits for an answer out, and a kept note is removed, which `z` cannot take back: `z`
/// pressed again still waits for the answer.
#[tokio::test]
async fn a_second_z_goes_on_waiting_after_a_kept_notes_removal() {
    let mut flow = friday().await;
    let answer = answer_out(&mut flow).await;
    flow.press(KeyCode::Char('z')).await;
    flow.editor_writes("", 0);
    flow.press(KeyCode::Char('a')).await;
    let gone = OpError::not_found("no calendar event #30");
    flow.fake.note_set_answer(Err(gone));
    flow.press(KeyCode::Char('y')).await;
    flow.press(KeyCode::Char('y')).await;
    assert_eq!(flow.notice(), Some("removed your note on \"Budget sync\""));

    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("undoing…"));
    settle(&mut flow.screen, answer).await;

    took_back(&flow, answer_token(&flow));
}
