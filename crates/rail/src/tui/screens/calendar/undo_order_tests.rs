//! `z` over the calendar takes back the newest action by when it was sent, whatever its
//! kind: an answer whose reply comes after a later note save, event save or deletion leaves
//! `z` on that later action and offers no `z` itself, and a deletion whose reply comes after a
//! later answer leaves `z` on the answer and offers no `z` itself. `z` waits for an answer
//! still out only while no later deletion or note save is out. A `z` that waited takes that
//! answer back once queued, spends a record older than it and leaves a newer one, and says
//! `undoing…` again then; an older deletion's reply after that offers no `z`.
//! An older answer queued after a newer one that was not queued, or after a kept note's
//! removal, leaves nothing for `z`.

use crossterm::event::KeyCode;
use rail_core::calendar::model::Response;
use rail_core::ops::{EventSummary, NoteTarget, OpError, RespondOutcome, RowToken, WriteState};

use super::delete_tests::{NEW_ROW, QUEUED_ROW, provisional, retro, undone};
use super::edit_tests::{BUDGET, budget, budget_detail, work_calendar};
use super::fixtures::{Setup, note_body};
use super::new_event_tests::{Flow, TYPED, flow_with};
use super::note_outcome_tests::BUDGET_NOTE;
use crate::tui::app::Msg;
use crate::tui::screen::Screen;
use crate::tui::screens::mail::status::NOTICE_TICKS;
use crate::tui::test_util::{key, settle};

/// Budget sync, as a guest who has not answered: `y` answers it, `a` writes its note.
pub(super) fn guest() -> EventSummary {
    EventSummary {
        my_response: Response::NeedsAction,
        ..budget()
    }
}

/// Budget sync's note, changed.
pub(super) const CHANGED: &str = "Ask for Q4.\nAnd travel.";

/// Friday with Budget sync (a guest's, its note stored) and Retro review (the account's own),
/// Budget sync chosen.
pub(super) async fn friday() -> Flow {
    friday_with(vec![guest(), retro()]).await
}

/// `friday` with `events`, the first of them Budget sync.
pub(super) async fn friday_with(events: Vec<EventSummary>) -> Flow {
    let setup = Setup {
        events,
        calendars: vec![work_calendar(None)],
        ..Setup::october()
    };
    let mut flow = flow_with(setup).await;
    flow.fake
        .set_note(Some(note_body(BUDGET_NOTE, Some(5), Some("Budget sync"))));
    flow.press(KeyCode::Char('J')).await;
    assert_eq!(flow.screen.choice.id, Some(BUDGET));
    flow
}

/// The token of the one `calendar.respond` sent.
pub(super) fn answer_token(flow: &Flow) -> String {
    let requests = flow.fake.respond_requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    requests[0].client_token.clone()
}

/// The answer is out when the note save is sent and queued: the note save is the newer
/// action, so `z` writes the note back and the answer's later reply takes nothing back.
#[tokio::test]
async fn a_note_saved_while_an_answer_is_out_is_what_z_takes_back() {
    let mut flow = friday().await;
    flow.press(KeyCode::Char('y')).await;
    let held = flow.screen.update(Msg::Key(key(KeyCode::Char('a'))));
    flow.editor_writes(CHANGED, 0);
    flow.press(KeyCode::Char('a')).await;
    let saved = flow.notice().unwrap_or_default().to_string();
    assert!(saved.ends_with(" · z undoes"), "{saved}");

    flow.press(KeyCode::Char('z')).await;
    settle(&mut flow.screen, held).await;

    assert_eq!(flow.fake.undo_requests(), Vec::<Vec<RowToken>>::new());
    let sets = flow.fake.note_sets();
    assert_eq!(sets.len(), 2, "the save and z's save");
    let undo = (sets[1].target.clone(), sets[1].text_len);
    assert_eq!(undo, (NoteTarget::Event { id: BUDGET }, BUDGET_NOTE.len()));
}

/// The answer is out when the note save is sent and queued: the answer's later reply is the
/// newest answer's, but not what `z` takes back, so its notice says only what it sent, and `z`
/// writes the note back.
#[tokio::test]
async fn an_answers_reply_after_a_newer_note_save_says_only_what_it_sent() {
    let mut flow = friday().await;
    flow.press(KeyCode::Char('y')).await;
    let held = flow.screen.update(Msg::Key(key(KeyCode::Char('a'))));
    flow.editor_writes(CHANGED, 0);
    flow.press(KeyCode::Char('a')).await;

    settle(&mut flow.screen, held).await;
    assert_eq!(flow.notice(), Some("accepted"));

    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.fake.undo_requests(), Vec::<Vec<RowToken>>::new());
    let sets = flow.fake.note_sets();
    assert_eq!(sets.len(), 2, "the save and z's save");
    let undo = (sets[1].target.clone(), sets[1].text_len);
    assert_eq!(undo, (NoteTarget::Event { id: BUDGET }, BUDGET_NOTE.len()));
}

/// The answer is out when Retro review's deletion is sent and queued: `z` takes the deletion
/// back, and the answer's later reply does not take its place.
#[tokio::test]
async fn a_deletion_queued_while_an_answer_is_out_is_what_z_takes_back() {
    let mut flow = friday().await;
    flow.press(KeyCode::Char('y')).await;
    let held = flow.screen.update(Msg::Key(key(KeyCode::Char('a'))));
    flow.fake.set_event(budget_detail(retro()));
    flow.press(KeyCode::Char('J')).await;
    assert_eq!(flow.screen.choice.id, Some(retro().id));
    flow.press(KeyCode::Char('x')).await;
    flow.press(KeyCode::Char('y')).await;

    flow.press(KeyCode::Char('z')).await;
    settle(&mut flow.screen, held).await;

    let [deletion] = flow.fake.delete_requests().try_into().unwrap();
    let taken = RowToken {
        row: QUEUED_ROW,
        client_token: deletion.client_token,
    };
    assert_eq!(flow.fake.undo_requests(), [vec![taken]]);
}

/// The answer is out when Retro review's deletion is sent and queued: the answer's later reply
/// is not what `z` takes back, so its notice says only what it sent, and `z` takes the deletion
/// back.
#[tokio::test]
async fn an_answers_reply_after_a_newer_deletion_says_only_what_it_sent() {
    let mut flow = friday().await;
    flow.press(KeyCode::Char('y')).await;
    let held = flow.screen.update(Msg::Key(key(KeyCode::Char('a'))));
    flow.fake.set_event(budget_detail(retro()));
    flow.press(KeyCode::Char('J')).await;
    flow.press(KeyCode::Char('x')).await;
    flow.press(KeyCode::Char('y')).await;
    assert_eq!(flow.notice(), Some("deleted \"Retro review\" · z undoes"));

    settle(&mut flow.screen, held).await;
    assert_eq!(flow.notice(), Some("accepted"));

    flow.press(KeyCode::Char('z')).await;
    let [deletion] = flow.fake.delete_requests().try_into().unwrap();
    let taken = RowToken {
        row: QUEUED_ROW,
        client_token: deletion.client_token,
    };
    assert_eq!(flow.fake.undo_requests(), [vec![taken]]);
}

/// The mirror order: Retro review's deletion is sent first and its reply comes after the
/// answer's. The answer is the newer action: the deletion's notice offers no `z`, and `z`
/// takes the answer back.
#[tokio::test]
async fn a_deletion_whose_reply_comes_after_a_later_answer_leaves_z_on_the_answer() {
    let mut flow = friday().await;
    flow.fake.set_event(budget_detail(retro()));
    flow.press(KeyCode::Char('J')).await;
    flow.press(KeyCode::Char('x')).await;
    let held = flow.screen.update(Msg::Key(key(KeyCode::Char('y'))));
    flow.press(KeyCode::Char('K')).await;
    assert_eq!(flow.screen.choice.id, Some(BUDGET));
    flow.press(KeyCode::Char('y')).await;
    flow.press(KeyCode::Char('a')).await;

    settle(&mut flow.screen, held).await;
    assert_eq!(flow.notice(), Some("deleted \"Retro review\""));

    flow.press(KeyCode::Char('z')).await;
    let taken = RowToken {
        row: QUEUED_ROW,
        client_token: answer_token(&flow),
    };
    assert_eq!(flow.fake.undo_requests(), [vec![taken]]);
}

/// An answer out, then a newer deletion out: `z` does not wait for the older answer, and with
/// no record yet there is nothing to undo. Both replies then come; the deletion is what the
/// next `z` takes back.
#[tokio::test]
async fn z_with_an_older_answer_and_a_newer_deletion_out_does_not_wait_for_the_answer() {
    let mut flow = friday().await;
    flow.press(KeyCode::Char('y')).await;
    let answer = flow.screen.update(Msg::Key(key(KeyCode::Char('a'))));
    flow.fake.set_event(budget_detail(retro()));
    flow.press(KeyCode::Char('J')).await;
    flow.press(KeyCode::Char('x')).await;
    let deletion = flow.screen.update(Msg::Key(key(KeyCode::Char('y'))));

    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("Nothing to undo."));
    settle(&mut flow.screen, answer).await;
    settle(&mut flow.screen, deletion).await;

    assert_eq!(flow.fake.undo_requests(), Vec::<Vec<RowToken>>::new());
    assert_eq!(flow.notice(), Some("deleted \"Retro review\" · z undoes"));
    flow.press(KeyCode::Char('z')).await;
    let [request] = flow.fake.delete_requests().try_into().unwrap();
    let taken = RowToken {
        row: QUEUED_ROW,
        client_token: request.client_token,
    };
    assert_eq!(flow.fake.undo_requests(), [vec![taken]]);
}

/// An answer out, then a note save out: the note save is newer, so `z` does not wait for the
/// answer, and the answer's reply takes nothing back.
#[tokio::test]
async fn z_with_an_older_answer_and_a_note_save_out_does_not_wait_for_the_answer() {
    let mut flow = friday().await;
    flow.press(KeyCode::Char('y')).await;
    let answer = flow.screen.update(Msg::Key(key(KeyCode::Char('a'))));
    flow.fake.hold_note_set();
    flow.editor_writes(CHANGED, 0);
    flow.press(KeyCode::Char('a')).await;
    assert!(flow.screen.saving_note(), "the note save is out");

    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("Nothing to undo."));
    settle(&mut flow.screen, answer).await;

    assert_eq!(flow.fake.undo_requests(), Vec::<Vec<RowToken>>::new());
}

/// Removing a new event Rail is still adding leaves no record for `z`, so `z` still waits
/// for the older answer out, and takes it back once it is queued.
#[tokio::test]
async fn z_with_an_older_answer_and_a_newer_removal_out_waits_for_the_answer() {
    let adding = EventSummary {
        when: retro().when,
        ..provisional(WriteState::Queued)
    };
    let setup = Setup {
        events: vec![guest(), adding],
        calendars: vec![work_calendar(None)],
        ..Setup::october()
    };
    let mut flow = flow_with(setup).await;
    flow.fake.undo_answer(Ok(undone(false)));
    flow.press(KeyCode::Char('J')).await;
    assert_eq!(flow.screen.choice.id, Some(BUDGET));
    flow.press(KeyCode::Char('y')).await;
    let answer = flow.screen.update(Msg::Key(key(KeyCode::Char('a'))));
    flow.press(KeyCode::Char('J')).await;
    assert_eq!(flow.screen.choice.id, Some(-NEW_ROW));
    flow.press(KeyCode::Char('x')).await;
    let removal = flow.screen.update(Msg::Key(key(KeyCode::Char('y'))));

    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("undoing…"));
    settle(&mut flow.screen, removal).await;
    settle(&mut flow.screen, answer).await;

    let taken = vec![RowToken {
        row: QUEUED_ROW,
        client_token: answer_token(&flow),
    }];
    let undos = flow.fake.undo_requests();
    assert!(undos.contains(&taken), "{undos:?}");
}

/// Retro review's deletion out, then an answer out: the answer is the newest action out, so
/// `z` waits for it and takes it back once it is queued.
#[tokio::test]
async fn z_with_an_older_deletion_and_a_newer_answer_out_waits_for_the_answer() {
    let mut flow = friday().await;
    flow.fake.set_event(budget_detail(retro()));
    flow.press(KeyCode::Char('J')).await;
    flow.press(KeyCode::Char('x')).await;
    let deletion = flow.screen.update(Msg::Key(key(KeyCode::Char('y'))));
    flow.press(KeyCode::Char('K')).await;
    assert_eq!(flow.screen.choice.id, Some(BUDGET));
    flow.press(KeyCode::Char('y')).await;
    let answer = flow.screen.update(Msg::Key(key(KeyCode::Char('a'))));

    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("undoing…"));
    settle(&mut flow.screen, deletion).await;
    settle(&mut flow.screen, answer).await;

    let taken = RowToken {
        row: QUEUED_ROW,
        client_token: answer_token(&flow),
    };
    assert_eq!(flow.fake.undo_requests(), [vec![taken]]);
    assert_eq!(flow.notice(), Some("undone"));
}

/// `z` waits for the answer out; Retro review's deletion is sent and queued meanwhile. The
/// answer's reply takes the answer back and leaves the newer deletion for the next `z`.
#[tokio::test]
async fn a_z_that_waited_for_an_answer_leaves_a_newer_deletion_for_the_next_z() {
    let mut flow = friday().await;
    flow.press(KeyCode::Char('y')).await;
    let answer = flow.screen.update(Msg::Key(key(KeyCode::Char('a'))));
    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("undoing…"));
    flow.fake.set_event(budget_detail(retro()));
    flow.press(KeyCode::Char('J')).await;
    flow.press(KeyCode::Char('x')).await;
    flow.press(KeyCode::Char('y')).await;

    settle(&mut flow.screen, answer).await;
    flow.press(KeyCode::Char('z')).await;

    let [deletion] = flow.fake.delete_requests().try_into().unwrap();
    let row = |client_token: String| RowToken {
        row: QUEUED_ROW,
        client_token,
    };
    let taken = [
        vec![row(answer_token(&flow))],
        vec![row(deletion.client_token)],
    ];
    assert_eq!(flow.fake.undo_requests(), taken);
}

/// Retro review's deletion is queued, then an answer is out when `z` comes: `z` waits for the
/// newer answer, takes it back, and spends the deletion's record with it.
#[tokio::test]
async fn the_record_before_an_answer_z_waited_for_is_spent_with_it() {
    let mut flow = friday().await;
    flow.fake.set_event(budget_detail(retro()));
    flow.press(KeyCode::Char('J')).await;
    flow.press(KeyCode::Char('x')).await;
    flow.press(KeyCode::Char('y')).await;
    flow.press(KeyCode::Char('K')).await;
    flow.press(KeyCode::Char('y')).await;
    let answer = flow.screen.update(Msg::Key(key(KeyCode::Char('a'))));

    flow.press(KeyCode::Char('z')).await;
    settle(&mut flow.screen, answer).await;
    flow.press(KeyCode::Char('z')).await;

    assert_eq!(flow.notice(), Some("Nothing to undo."));
    let taken = RowToken {
        row: QUEUED_ROW,
        client_token: answer_token(&flow),
    };
    assert_eq!(flow.fake.undo_requests(), [vec![taken]]);
}

/// `z` waits for the answer out until its notice runs out; when the answer is queued, the key
/// bar says `undoing…` again until the undo is answered.
#[tokio::test]
async fn undoing_shows_again_when_the_answer_z_waited_for_is_queued() {
    let mut flow = friday().await;
    flow.fake.hold_responds();
    flow.press(KeyCode::Char('y')).await;
    flow.press(KeyCode::Char('a')).await;
    flow.press(KeyCode::Char('z')).await;
    for _ in 0..NOTICE_TICKS {
        flow.screen.update(Msg::Tick);
    }
    assert_eq!(flow.notice(), None);

    let row = RowToken {
        row: QUEUED_ROW,
        client_token: answer_token(&flow),
    };
    let queued = Ok(RespondOutcome::Queued {
        row: row.clone(),
        occurrence: None,
    });
    let replies = flow.fake.answer_held(&queued);
    assert_eq!(replies.len(), 1);
    for reply in replies {
        let undo = flow.screen.update(Msg::Task(reply));
        assert_eq!(flow.notice(), Some("undoing…"));
        settle(&mut flow.screen, undo).await;
    }

    assert_eq!(flow.fake.undo_requests(), [vec![row]]);
    assert_eq!(flow.notice(), Some("undone"));
}

/// A decline out, then an acceptance out whose reply comes first and says it was already
/// given: the decline queued after it is not the newest answer, so `z` has nothing to undo.
#[tokio::test]
async fn an_older_answer_queued_after_a_newer_one_not_queued_leaves_nothing_for_z() {
    let mut flow = friday().await;
    flow.press(KeyCode::Char('y')).await;
    let older = flow.screen.update(Msg::Key(key(KeyCode::Char('d'))));
    flow.press(KeyCode::Char('y')).await;
    let newer = flow.screen.update(Msg::Key(key(KeyCode::Char('a'))));
    flow.fake.respond_answer(Ok(RespondOutcome::Already));
    settle(&mut flow.screen, newer).await;
    let row = RowToken {
        row: QUEUED_ROW,
        client_token: "older".into(),
    };
    let queued = RespondOutcome::Queued {
        row,
        occurrence: None,
    };
    flow.fake.respond_answer(Ok(queued));
    settle(&mut flow.screen, older).await;

    flow.press(KeyCode::Char('z')).await;

    assert_eq!(flow.notice(), Some("Nothing to undo."));
    assert_eq!(flow.fake.undo_requests(), Vec::<Vec<RowToken>>::new());
}

/// The answer is out when a new event is saved and queued: the event save is the newer action,
/// so `z` takes the new event back and the answer's later reply takes nothing back.
#[tokio::test]
async fn an_event_saved_while_an_answer_is_out_is_what_z_takes_back() {
    let mut flow = friday().await;
    flow.press(KeyCode::Char('y')).await;
    let held = flow.screen.update(Msg::Key(key(KeyCode::Char('a'))));
    flow.editor_writes(TYPED, 0);
    flow.press(KeyCode::Char('n')).await;
    flow.press(KeyCode::Char('y')).await;
    assert_eq!(flow.notice(), Some("added \"Budget sync\" · z undoes"));

    flow.press(KeyCode::Char('z')).await;
    settle(&mut flow.screen, held).await;

    let [create] = flow.fake.create_requests().try_into().unwrap();
    let taken = RowToken {
        row: QUEUED_ROW,
        client_token: create.client_token,
    };
    assert_eq!(flow.fake.undo_requests(), [vec![taken]]);
}

/// The answer is out when a new event is saved and queued: the answer's later reply is not
/// what `z` takes back, so its notice says only what it sent, and `z` takes the new event back.
#[tokio::test]
async fn an_answers_reply_after_a_newer_event_save_says_only_what_it_sent() {
    let mut flow = friday().await;
    flow.press(KeyCode::Char('y')).await;
    let held = flow.screen.update(Msg::Key(key(KeyCode::Char('a'))));
    flow.editor_writes(TYPED, 0);
    flow.press(KeyCode::Char('n')).await;
    flow.press(KeyCode::Char('y')).await;
    assert_eq!(flow.notice(), Some("added \"Budget sync\" · z undoes"));

    settle(&mut flow.screen, held).await;
    assert_eq!(flow.notice(), Some("accepted"));

    flow.press(KeyCode::Char('z')).await;
    let [create] = flow.fake.create_requests().try_into().unwrap();
    let taken = RowToken {
        row: QUEUED_ROW,
        client_token: create.client_token,
    };
    assert_eq!(flow.fake.undo_requests(), [vec![taken]]);
}

/// The answer is out when Budget sync's note is removed and Rail no longer has the event: the
/// removal goes to the kept note, is the newer action and offers no `z`. So `z` does not wait
/// for the answer, and after the answer's reply `z` still has nothing to undo.
#[tokio::test]
async fn a_kept_notes_removal_while_an_answer_is_out_leaves_nothing_for_z() {
    let mut flow = friday().await;
    flow.press(KeyCode::Char('y')).await;
    let held = flow.screen.update(Msg::Key(key(KeyCode::Char('a'))));
    flow.editor_writes("", 0);
    flow.press(KeyCode::Char('a')).await;
    let gone = OpError::not_found("no calendar event #30");
    flow.fake.note_set_answer(Err(gone));
    flow.press(KeyCode::Char('y')).await;
    flow.press(KeyCode::Char('y')).await;
    assert_eq!(flow.notice(), Some("removed your note on \"Budget sync\""));

    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("Nothing to undo."));
    settle(&mut flow.screen, held).await;
    flow.press(KeyCode::Char('z')).await;

    assert_eq!(flow.notice(), Some("Nothing to undo."));
    assert_eq!(flow.fake.undo_requests(), Vec::<Vec<RowToken>>::new());
    assert_eq!(flow.fake.note_sets().len(), 2, "z sent no note save");
}

/// Retro review's deletion out, then an answer out, and `z` waits for the answer and takes it
/// back. The deletion is older, so its reply after that offers no `z`, and the next `z` has
/// nothing to undo.
#[tokio::test]
async fn an_older_deletions_reply_after_the_answer_z_waited_for_offers_no_z() {
    let mut flow = friday().await;
    flow.fake.set_event(budget_detail(retro()));
    flow.press(KeyCode::Char('J')).await;
    flow.press(KeyCode::Char('x')).await;
    let deletion = flow.screen.update(Msg::Key(key(KeyCode::Char('y'))));
    flow.press(KeyCode::Char('K')).await;
    assert_eq!(flow.screen.choice.id, Some(BUDGET));
    flow.press(KeyCode::Char('y')).await;
    let answer = flow.screen.update(Msg::Key(key(KeyCode::Char('a'))));
    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("undoing…"));

    settle(&mut flow.screen, answer).await;
    settle(&mut flow.screen, deletion).await;

    assert_eq!(flow.notice(), Some("deleted \"Retro review\""));
    flow.press(KeyCode::Char('z')).await;
    assert_eq!(flow.notice(), Some("Nothing to undo."));
    let taken = RowToken {
        row: QUEUED_ROW,
        client_token: answer_token(&flow),
    };
    assert_eq!(flow.fake.undo_requests(), [vec![taken]]);
}
