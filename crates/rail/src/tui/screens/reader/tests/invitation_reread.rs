//! The answer box and its note prompt follow the message they answer: a re-read that finds its
//! invitation no longer answerable (the calendar turned off, a newer invitation) closes them
//! with the notice saying why, and one that finds it changed draws the box again. An invitation
//! that left the conversation while another one stays is said to have left. The answer's own keys
//! check again before anything is sent.

use std::sync::Arc;

use crossterm::event::KeyCode;
use rail_core::calendar::invitation::InvitationFacts;
use rail_core::store::Store;
use rail_core::sync::Batch;

use super::super::{push_status, store_event, work_status};
use super::{
    BASE_MS, CALENDAR_OFF, Fixture, NO_INVITATION, OUTDATED, STARTS, Thread, box_rows,
    boxed_summary, open_with_calendar, press, two_meetings,
};
use crate::tui::app::{Msg, TaskResult};
use crate::tui::data::{DaemonEvent, FakeCalendar, MailEvent};
use crate::tui::modals::Modal;
use crate::tui::screen::Screen;
use crate::tui::test_util::invitation_facts;

const LEFT: &str = "That invitation is no longer in this conversation.";

/// Work's thread of one invitation to Budget sync, the calendar on, its box open.
async fn box_open() -> (Fixture, Arc<FakeCalendar>) {
    box_open_in(vec![Some(invitation_facts("Budget sync", STARTS))]).await
}

/// Work's thread of `mails`, the calendar on, with the box open that `y` gives in it.
async fn box_open_in(mails: Vec<Option<InvitationFacts>>) -> (Fixture, Arc<FakeCalendar>) {
    let setup = Thread {
        mails,
        calendar_on: true,
        config: "",
        vouched: true,
        prepare: |_| {},
    };
    let (mut f, calendar) = open_with_calendar(setup).await;
    press(&mut f, KeyCode::Char('y')).await;
    assert!(matches!(f.screen.open_modal(), Some(Modal::Answer(_))));
    (f, calendar)
}

/// A sync finds the message `remote` gone at the provider and takes it out of the conversation.
fn sync_takes_out(f: &Fixture, remote: &str) {
    let mut store = Store::open(&f.paths.db_file()).unwrap();
    let batch = Batch {
        deletes: vec![remote.into()],
        ..Batch::new(1)
    };
    store.apply(&batch, BASE_MS / 1000).unwrap();
}

/// Nothing went out to the calendar and no modal is open; the status line, for the notice.
fn closed_without_sending(f: &Fixture, calendar: &FakeCalendar) -> String {
    assert!(f.screen.open_modal().is_none(), "the modal stayed open");
    assert_eq!(calendar.respond_requests(), Vec::new());
    f.screen.status_line()
}

/// Microsoft 365's flag that a newer request for the event has arrived, on the stored
/// invitation.
fn mark_outdated(f: &Fixture) {
    let store = Store::open(&f.paths.db_file()).unwrap();
    store
        .conn()
        .execute("UPDATE invitations SET outdated = 1", [])
        .unwrap();
}

/// The open box has the line for the meeting on your calendar.
fn shows_the_stored_event(f: &Fixture) -> bool {
    let rows = box_rows(f);
    rows.iter().any(|row| row.starts_with("On your calendar:"))
}

#[tokio::test]
async fn a_push_turning_the_calendar_off_closes_the_box_with_the_notice() {
    let (mut f, calendar) = box_open().await;
    push_status(&mut f, false).await;
    let line = closed_without_sending(&f, &calendar);
    assert!(line.starts_with(CALENDAR_OFF), "{line}");
}

#[tokio::test]
async fn a_push_turning_the_calendar_off_closes_the_note_prompt_with_the_notice() {
    let (mut f, calendar) = box_open().await;
    press(&mut f, KeyCode::Char('A')).await;
    assert!(matches!(f.screen.open_modal(), Some(Modal::Prompt(_))));
    push_status(&mut f, false).await;
    let line = closed_without_sending(&f, &calendar);
    assert!(line.starts_with(CALENDAR_OFF), "{line}");
}

#[tokio::test]
async fn a_newer_invitation_arriving_closes_the_box_as_outdated() {
    let (mut f, calendar) = box_open().await;
    mark_outdated(&f);
    push_status(&mut f, true).await;
    let line = closed_without_sending(&f, &calendar);
    assert!(line.starts_with(OUTDATED), "{line}");
}

#[tokio::test]
async fn the_stored_event_arriving_draws_the_box_again_with_its_line() {
    let (mut f, calendar) = box_open().await;
    assert!(!shows_the_stored_event(&f), "{:?}", box_rows(&f));
    store_event(&Store::open(&f.paths.db_file()).unwrap());
    push_status(&mut f, true).await;
    assert!(matches!(f.screen.open_modal(), Some(Modal::Answer(_))));
    assert!(shows_the_stored_event(&f), "{:?}", box_rows(&f));
    assert_eq!(calendar.respond_requests(), Vec::new());
}

/// The status says the calendar is off before the re-read it brings has landed: the box's
/// key checks again and sends nothing.
#[tokio::test]
async fn an_answer_key_after_the_calendar_turned_off_sends_nothing() {
    let (mut f, calendar) = box_open().await;
    let event = MailEvent::Daemon(DaemonEvent::Progress(Box::new(work_status(false))));
    let reread = f.screen.update(Msg::Task(TaskResult::Mail(event)));
    assert!(
        !reread.is_empty(),
        "the push asks for a re-read, left unanswered here"
    );
    press(&mut f, KeyCode::Char('a')).await;
    let line = closed_without_sending(&f, &calendar);
    assert!(line.starts_with(CALENDAR_OFF), "{line}");
}

/// A box closed with Esc no longer answers anything, so a later re-read has nothing to say.
#[tokio::test]
async fn after_esc_a_push_turning_the_calendar_off_says_nothing() {
    let (mut f, calendar) = box_open().await;
    press(&mut f, KeyCode::Esc).await;
    push_status(&mut f, false).await;
    let line = closed_without_sending(&f, &calendar);
    assert!(!line.starts_with(CALENDAR_OFF), "{line}");
}

/// Two meetings in one conversation: the notice speaks of the invitation that left, not of the
/// conversation, which still has one to answer.
#[tokio::test]
async fn a_box_whose_message_left_while_another_invitation_stays_says_that_one_left() {
    let (mut f, calendar) = box_open_in(two_meetings()).await;
    assert_eq!(boxed_summary(&f).as_deref(), Some("Offsite"));
    sync_takes_out(&f, "m2");
    push_status(&mut f, true).await;
    let line = closed_without_sending(&f, &calendar);
    assert!(line.starts_with(LEFT), "{line}");
    press(&mut f, KeyCode::Char('y')).await;
    assert_eq!(boxed_summary(&f).as_deref(), Some("Budget sync"));
}

#[tokio::test]
async fn a_box_whose_message_left_with_the_only_invitation_says_there_is_none() {
    let mails = vec![None, Some(invitation_facts("Budget sync", STARTS))];
    let (mut f, calendar) = box_open_in(mails).await;
    sync_takes_out(&f, "m2");
    push_status(&mut f, true).await;
    let line = closed_without_sending(&f, &calendar);
    assert!(line.starts_with(NO_INVITATION), "{line}");
}

/// A number freed before store schema 18 can name another message: a re-read that finds the
/// box's number under another provider id closes it, as for a message that left.
#[tokio::test]
async fn a_reread_that_finds_another_message_under_the_boxs_number_closes_the_box() {
    let (mut f, calendar) = box_open().await;
    let id = f
        .screen
        .reader()
        .expect("the reader is open")
        .detail()
        .messages[0]
        .id;
    let store = Store::open(&f.paths.db_file()).unwrap();
    let again = "UPDATE messages SET remote_id = remote_id || '-again' WHERE id = ?1";
    store.conn().execute(again, [id]).unwrap();
    push_status(&mut f, true).await;
    let line = closed_without_sending(&f, &calendar);
    assert!(line.starts_with(LEFT), "{line}");
}
