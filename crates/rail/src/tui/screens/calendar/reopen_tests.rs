//! A waiting or failed change opened again with `e`: a new event Rail is still adding opens its
//! saved text from `calendar.change` and its save takes the queued one's place; a failed change
//! reads its event too and opens in the change's own scope. The words for a new event being
//! sent, a refused `calendar.change`, hiding during either read, the replaced row's `:errors`
//! entry, and a provisional choice clearing quietly once the real event arrives. And the read
//! every change waits on: what drops its answer, and the checks run again on it.

use std::path::PathBuf;
use std::sync::Arc;

use crossterm::event::KeyCode;
use rail_core::calendar::model::Response;
use rail_core::config::AccountKind;
use rail_core::ops::{
    CalendarChangeResponse, EventSummary, EventTimes, OpError, PROVISIONAL, Repeat, RepeatEnd,
    RepeatEvery, RowToken, SENT_OR_SENDING, Untrusted, WriteKind, WriteMark, WriteScope,
    WriteState, doubt_unsettled,
};

use super::choice_tests::pass_completes;
use super::edit_tests::{
    BUDGET, ETAG, READING, answers, budget, budget_chosen, budget_detail, chosen, context,
    editor_edits, room_5, to_room_5,
};
use super::new_event_ends_tests::left_after_dropping;
use super::new_event_tests::{Flow, Requests, TYPED, flow, work};
use super::writes_tests::open_errors;
use crate::tui::app::{Effect, Msg};
use crate::tui::data::{FakeEventWrite, FakeRead};
use crate::tui::event_file::FileMode;
use crate::tui::event_file::changes::reopen;
use crate::tui::screen::Screen;
use crate::tui::screens::mail::status::error_line;
use crate::tui::test_util::{key, settle_capturing};

/// The new event Rail is still adding, drawn under the provisional id `-NEW_ROW`.
const NEW_ROW: i64 = 7;
/// The failed change to Budget sync.
pub(super) const FAILED_ROW: i64 = 6;
const NO_CHANGES: &str = "No changes, so nothing was saved.";
/// The new event's file as it was saved.
const SAVED_TEXT: &str = "Title: Budget sync\nStart: 2025-10-10 15:30\nEnd: 2025-10-10 16:00\n\
    Where: Room 4\nGuests:\nOptional:\nRepeat: no\n\nAgenda to follow.\n";
/// The row the fake queues every write as.
const QUEUED_ROW: i64 = 1;
/// A new event's file that repeats at a time of day, as it was saved in New York.
const LATE_CALL: &str = "Title: Late call\nStart: 2025-10-10 21:00\nEnd: 2025-10-10 21:30\n\
    Repeat: weekdays\n";

pub(super) fn row(row: i64) -> RowToken {
    RowToken {
        row,
        client_token: format!("token-{row}"),
    }
}

fn mark(row_id: i64, kind: WriteKind, state: WriteState) -> WriteMark {
    WriteMark {
        row: row(row_id),
        kind,
        state,
    }
}

/// Budget sync as Rail draws it while adding it: under `-NEW_ROW`, with its create's mark.
fn provisional(state: WriteState) -> EventSummary {
    EventSummary {
        id: -NEW_ROW,
        write: Some(mark(NEW_ROW, WriteKind::Create, state)),
        ..budget()
    }
}

/// `calendar.change`'s answer for the waiting new event.
pub(super) fn new_change() -> CalendarChangeResponse {
    CalendarChangeResponse {
        kind: WriteKind::Create,
        state: WriteState::Queued,
        calendar: 1,
        event: None,
        scope: WriteScope::One,
        text: Some(SAVED_TEXT.into()),
        changes: None,
        zone: None,
    }
}

/// Budget sync repeating, a change to it failed.
fn failed_update() -> EventSummary {
    EventSummary {
        recurring: true,
        write: Some(mark(FAILED_ROW, WriteKind::Update, WriteState::Failed)),
        ..budget()
    }
}

/// `calendar.change`'s answer for the failed change, which moved the whole series to Room 5.
pub(super) fn failed_change() -> CalendarChangeResponse {
    CalendarChangeResponse {
        kind: WriteKind::Update,
        state: WriteState::Failed,
        calendar: 1,
        event: Some(BUDGET),
        scope: WriteScope::Series,
        text: None,
        changes: Some(room_5()),
        zone: None,
    }
}

/// The waiting new event chosen, `calendar.change` answering it.
pub(super) async fn new_event_chosen() -> Flow {
    let flow = chosen(
        provisional(WriteState::Queued),
        budget_detail(budget()),
        None,
    )
    .await;
    flow.fake.change_answer(Ok(new_change()));
    flow
}

/// The waiting new event chosen, `calendar.change` answering `LATE_CALL` queued in New York.
async fn late_call_chosen() -> Flow {
    let flow = chosen(
        provisional(WriteState::Queued),
        budget_detail(budget()),
        None,
    )
    .await;
    flow.fake.change_answer(Ok(CalendarChangeResponse {
        text: Some(LATE_CALL.into()),
        zone: Some("America/New_York".into()),
        ..new_change()
    }));
    flow
}

/// Budget sync chosen with its failed change, `calendar.change` answering `change`.
pub(super) async fn failed_chosen(change: CalendarChangeResponse) -> Flow {
    let flow = chosen(failed_update(), budget_detail(failed_update()), None).await;
    flow.fake.change_answer(Ok(change));
    flow
}

fn file_named(flow: &Flow, key: &str) -> PathBuf {
    flow.dir.join(format!("{key}-{}.txt", std::process::id()))
}

#[tokio::test]
async fn e_on_a_waiting_new_event_opens_its_saved_text_and_saves_it_in_its_place() {
    let mut flow = new_event_chosen().await;
    let seen = editor_edits(&flow, to_room_5);

    flow.press(KeyCode::Char('e')).await;

    let opened = seen.lock().unwrap().clone();
    let file = file_named(&flow, &format!("change-{NEW_ROW}"));
    assert_eq!(opened, [(file, SAVED_TEXT.to_string())]);
    let read = FakeEventWrite::Change { row: row(NEW_ROW) };
    assert_eq!(flow.fake.event_writes(), [read]);
    assert!(flow.shown().contains("Where: Room 5"), "{}", flow.shown());
    flow.press(KeyCode::Char('y')).await;
    let [request] = flow.fake.create_requests().try_into().unwrap();
    assert_eq!(request.replaces, Some(row(NEW_ROW)));
    assert_eq!((request.calendar, request.grace), (1, true));
    assert_eq!(request.text, to_room_5(SAVED_TEXT));
    let words = "saved the new event \"Budget sync\" again · z removes it";
    assert_eq!(flow.notice(), Some(words));
    assert_eq!(flow.files(), Vec::<PathBuf>::new());
    flow.press(KeyCode::Char('z')).await;
    let queued = RowToken {
        row: QUEUED_ROW,
        client_token: request.client_token,
    };
    assert_eq!(flow.fake.undo_requests(), [vec![queued]]);
}

/// Unix seconds of `zoned`, a wall time with its zone (`2025-10-10T15:30[America/New_York]`).
fn at(zoned: &str) -> i64 {
    zoned
        .parse::<jiff::ZonedDateTime>()
        .unwrap()
        .timestamp()
        .as_second()
}

/// A waiting new event queued in New York opens in the screen's zone (UTC) at the same
/// instants, so a save that changes only its title sends them.
#[tokio::test]
async fn a_waiting_new_event_queued_in_another_zone_opens_at_its_own_instants() {
    let mut flow = chosen(
        provisional(WriteState::Queued),
        budget_detail(budget()),
        None,
    )
    .await;
    flow.fake.change_answer(Ok(CalendarChangeResponse {
        zone: Some("America/New_York".into()),
        ..new_change()
    }));
    let seen = editor_edits(&flow, |text| {
        text.replace("Title: Budget sync", "Title: Budget review")
    });

    flow.press(KeyCode::Char('e')).await;
    flow.press(KeyCode::Char('y')).await;

    let opened = seen.lock().unwrap().clone();
    assert_eq!(opened.len(), 1);
    let times = "Start: 2025-10-10 19:30\nEnd: 2025-10-10 20:00\n";
    assert!(opened[0].1.contains(times), "{}", opened[0].1);
    let [request] = flow.fake.create_requests().try_into().unwrap();
    let sent = EventTimes::Timed {
        starts_at: at("2025-10-10T15:30[America/New_York]"),
        ends_at: at("2025-10-10T16:00[America/New_York]"),
    };
    assert_eq!(request.draft.times, sent);
}

#[tokio::test]
async fn a_reopened_new_event_saved_as_opened_says_so_and_leaves_its_row() {
    let mut flow = new_event_chosen().await;
    editor_edits(&flow, |text| format!("{}\n\n", text.replace('\n', "\r\n")));

    flow.press(KeyCode::Char('e')).await;

    assert_eq!(flow.notice(), Some(NO_CHANGES));
    assert_eq!(flow.fake.create_requests(), Requests::new());
    assert_eq!(flow.fake.undo_requests(), Vec::<Vec<RowToken>>::new());
    assert_eq!(flow.files(), Vec::<PathBuf>::new());
    assert!(flow.stage().contains("Idle"), "{}", flow.stage());
}

/// A waiting new event queued in New York opens moved to the screen's zone (UTC); saved as it
/// opened, it says so and sends nothing, as one queued in this zone does.
#[tokio::test]
async fn a_new_event_from_another_zone_saved_as_opened_says_so_and_sends_nothing() {
    let mut flow = chosen(
        provisional(WriteState::Queued),
        budget_detail(budget()),
        None,
    )
    .await;
    flow.fake.change_answer(Ok(CalendarChangeResponse {
        zone: Some("America/New_York".into()),
        ..new_change()
    }));
    let seen = editor_edits(&flow, str::to_string);

    flow.press(KeyCode::Char('e')).await;

    let opened = seen.lock().unwrap().clone();
    assert_eq!(opened.len(), 1);
    let text = &opened[0].1;
    assert!(text.contains("Start: 2025-10-10 19:30\n"), "{text}");
    assert_eq!(flow.notice(), Some(NO_CHANGES));
    assert_eq!(flow.fake.create_requests(), Requests::new());
    assert_eq!(flow.fake.undo_requests(), Vec::<Vec<RowToken>>::new());
    assert_eq!(flow.files(), Vec::<PathBuf>::new());
}

/// A waiting new event that repeats, queued in New York, opens as it was saved: its days are
/// counted in New York, where Friday 21:00 is already Saturday on the screen (UTC). The box names
/// the zone, and a save that changes only the title sends the same series.
#[tokio::test]
async fn a_repeating_new_event_from_another_zone_keeps_its_zone_and_the_box_names_it() {
    let mut flow = late_call_chosen().await;
    let seen = editor_edits(&flow, |text| {
        text.replace("Title: Late call", "Title: Night call")
    });

    flow.press(KeyCode::Char('e')).await;

    let opened = seen.lock().unwrap().clone();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].1, LATE_CALL);
    let shown = flow.shown();
    assert!(
        shown.contains("The times are in America/New_York, the time zone"),
        "{shown}"
    );
    flow.press(KeyCode::Char('y')).await;
    let [request] = flow.fake.create_requests().try_into().unwrap();
    assert_eq!(request.zone, "America/New_York");
    let sent = EventTimes::Timed {
        starts_at: at("2025-10-10T21:00[America/New_York]"),
        ends_at: at("2025-10-10T21:30[America/New_York]"),
    };
    assert_eq!(request.draft.times, sent);
    let weekdays = Repeat {
        every: RepeatEvery::Weekdays,
        end: RepeatEnd::Never,
    };
    assert_eq!(request.draft.repeat, Some(weekdays));
}

/// The zone stays while the box is open: after `e` in the box, and after a refused save and `e`,
/// the box still names it, and each save sends it.
#[tokio::test]
async fn a_new_event_that_keeps_its_zone_keeps_it_when_its_text_is_opened_again() {
    let mut flow = late_call_chosen().await;
    flow.fake
        .create_answer(Err(OpError::internal("the queue is full")));
    editor_edits(&flow, |text| {
        text.replace("Title: Late call", "Title: Night call")
    });
    let note = "The times are in America/New_York, the time zone";

    for keys in ["e", "e", "ye"] {
        for pressed in keys.chars() {
            flow.press(KeyCode::Char(pressed)).await;
        }
        let shown = flow.shown();
        assert!(shown.contains(note), "after {keys}: {shown}");
    }
    flow.press(KeyCode::Char('y')).await;

    let zones: Vec<String> = (flow.fake.create_requests().into_iter())
        .map(|request| request.zone)
        .collect();
    assert_eq!(zones, ["America/New_York"; 2]);
}

#[tokio::test]
async fn e_on_a_new_event_being_sent_or_sent_says_to_wait_for_the_sync() {
    for state in [WriteState::Sending, WriteState::Sent] {
        let mut flow = chosen(provisional(state), budget_detail(budget()), None).await;

        flow.press(KeyCode::Char('e')).await;

        assert_eq!(flow.notice(), Some(SENT_OR_SENDING), "{state:?}");
        assert!(flow.sent_nothing(), "{state:?}");
    }
}

#[tokio::test]
async fn e_on_a_new_event_with_no_waiting_create_says_rail_is_still_adding_it() {
    let unmarked = EventSummary {
        write: None,
        ..provisional(WriteState::Queued)
    };
    for event in [unmarked, provisional(WriteState::Failed)] {
        let mut flow = chosen(event, budget_detail(budget()), None).await;

        flow.press(KeyCode::Char('e')).await;

        assert_eq!(flow.notice(), Some(PROVISIONAL));
        assert!(flow.sent_nothing());
    }
}

#[tokio::test]
async fn a_refused_change_read_says_why_and_writes_nothing() {
    let mut flow = new_event_chosen().await;
    let refusal = OpError::invalid_input(doubt_unsettled(AccountKind::Gmail));
    flow.fake.change_answer(Err(refusal.clone()));
    let seen = editor_edits(&flow, str::to_string);

    flow.press(KeyCode::Char('e')).await;

    let words = format!("Could not open the change: {}", error_line(&refusal));
    assert_eq!(flow.notice(), Some(words.as_str()));
    assert!(flow.screen.status.notice_is_error());
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(flow.files(), Vec::<PathBuf>::new());
    assert!(flow.stage().contains("Idle"), "{}", flow.stage());
}

#[tokio::test]
async fn a_change_of_a_kind_rail_does_not_open_says_it_cannot_be_edited_here() {
    let respond = CalendarChangeResponse {
        kind: WriteKind::Respond,
        ..new_change()
    };
    let mut flow = new_event_chosen().await;
    flow.fake.change_answer(Ok(respond));
    let seen = editor_edits(&flow, str::to_string);

    flow.press(KeyCode::Char('e')).await;

    let words = format!("Could not open the change: Change r{NEW_ROW} cannot be edited here.");
    assert_eq!(flow.notice(), Some(words.as_str()));
    assert!(flow.screen.status.notice_is_error());
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn e_on_a_failed_change_reopens_it_in_its_scope_and_saves_it_in_its_place() {
    let mut flow = failed_chosen(failed_change()).await;
    let seen = editor_edits(&flow, str::to_string);

    flow.press(KeyCode::Char('e')).await;

    let reads = [
        FakeEventWrite::Change {
            row: row(FAILED_ROW),
        },
        FakeEventWrite::ReadForWrite { event: BUDGET },
    ];
    assert_eq!(flow.fake.event_writes(), reads);
    let series = context(FileMode::EditSeries, false);
    let expected = reopen(&budget_detail(failed_update()), &room_5(), &series);
    let opened = seen.lock().unwrap().clone();
    let file = file_named(&flow, &format!("event-{BUDGET}"));
    assert_eq!(opened, [(file, expected.clone())]);
    assert!(expected.contains("Where: Room 5"), "{expected}");
    assert!(!expected.contains("Start:"), "{expected}");
    let shown = flow.shown();
    assert!(shown.contains("For: the whole series"), "{shown}");
    assert!(!shown.contains("Edit a repeating event"), "{shown}");
    flow.press(KeyCode::Char('y')).await;
    let [request] = flow.fake.update_requests().try_into().unwrap();
    assert_eq!((request.event, request.scope), (BUDGET, WriteScope::Series));
    assert_eq!(request.base_etag, None);
    assert_eq!(request.replaces, Some(row(FAILED_ROW)));
    assert_eq!((request.changes, request.grace), (room_5(), true));
    let words = "saved your changes to \"Budget sync\" again · z drops them";
    assert_eq!(flow.notice(), Some(words));
    assert_eq!(flow.files(), Vec::<PathBuf>::new());
    flow.press(KeyCode::Char('z')).await;
    let queued = RowToken {
        row: QUEUED_ROW,
        client_token: request.client_token,
    };
    assert_eq!(flow.fake.undo_requests(), [vec![queued]]);
}

#[tokio::test]
async fn a_failed_change_to_one_occurrence_reopens_with_its_times_and_its_etag() {
    let one = CalendarChangeResponse {
        scope: WriteScope::One,
        ..failed_change()
    };
    let mut flow = failed_chosen(one).await;
    let seen = editor_edits(&flow, str::to_string);

    flow.press(KeyCode::Char('e')).await;

    let occurrence = context(FileMode::EditOne, false);
    let expected = reopen(&budget_detail(failed_update()), &room_5(), &occurrence);
    let opened = seen.lock().unwrap().clone();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].1, expected);
    assert!(expected.contains("Start: 2025-10-10 15:30"), "{expected}");
    flow.press(KeyCode::Char('y')).await;
    let [request] = flow.fake.update_requests().try_into().unwrap();
    assert_eq!(request.scope, WriteScope::One);
    assert_eq!(request.base_etag.as_deref(), Some(ETAG));
}

#[tokio::test]
async fn a_failed_change_whose_event_now_refuses_says_why_and_opens_nothing() {
    let mut flow = failed_chosen(failed_change()).await;
    let doomed = EventSummary {
        write: Some(mark(FAILED_ROW + 1, WriteKind::Delete, WriteState::Queued)),
        ..failed_update()
    };
    flow.fake.set_event(budget_detail(doomed));
    let seen = editor_edits(&flow, str::to_string);

    flow.press(KeyCode::Char('e')).await;

    let words = "This event is waiting to be deleted; undo the delete first.";
    assert_eq!(flow.notice(), Some(words));
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(flow.files(), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn a_save_in_a_failed_changes_place_stops_its_errors_entry_offering_it() {
    let mut flow = failed_chosen(failed_change()).await;
    let now = flow.screen.ctx.clock.now();
    let text = "Not sent: your changes to \"Budget sync\".".to_string();
    flow.screen
        .status
        .error_with_retry(text, now, 0, row(FAILED_ROW));
    assert!(flow.screen.status.offers_retry(FAILED_ROW));
    editor_edits(&flow, str::to_string);

    flow.press(KeyCode::Char('e')).await;
    assert!(flow.screen.status.offers_retry(FAILED_ROW), "not before y");
    flow.press(KeyCode::Char('y')).await;

    assert!(!flow.screen.status.offers_retry(FAILED_ROW));
}

#[tokio::test]
async fn a_chosen_new_event_clears_quietly_when_the_real_event_arrives() {
    let mut flow = new_event_chosen().await;
    assert_eq!(flow.screen.choice.id, Some(-NEW_ROW));
    let real = EventSummary {
        id: BUDGET + 1,
        ..budget()
    };
    flow.fake.set_events(vec![real], false);

    pass_completes(&mut flow.screen, 2).await;

    assert_eq!(flow.screen.choice.id, None);
    assert_eq!(flow.notice(), None);
}

/// How many `calendar.events` reads the fake was sent.
fn range_reads(flow: &Flow) -> usize {
    let reads = flow.fake.reads.lock().unwrap();
    reads
        .iter()
        .filter(|read| matches!(read, FakeRead::Events { .. }))
        .count()
}

#[tokio::test]
async fn a_waiting_new_event_saved_in_its_place_reads_the_range_again() {
    let mut flow = new_event_chosen().await;
    editor_edits(&flow, to_room_5);
    flow.press(KeyCode::Char('e')).await;
    let before = range_reads(&flow);

    flow.press(KeyCode::Char('y')).await;

    let [request] = flow.fake.create_requests().try_into().unwrap();
    assert_eq!(request.replaces, Some(row(NEW_ROW)));
    assert_eq!(
        range_reads(&flow),
        before + 1,
        "the queue's count stays, so the screen reads the range again"
    );
}

/// A new event or a change saved in no queued change's place adds to the queue, so the next
/// status reads the range; its answer reads nothing itself.
#[tokio::test]
async fn a_save_in_no_queued_changes_place_reads_nothing_at_its_answer() {
    let mut added = flow(vec![work(None)]).await;
    added.editor_writes(TYPED, 0);
    added.press(KeyCode::Char('n')).await;
    let before = range_reads(&added);
    added.press(KeyCode::Char('y')).await;
    let [request] = added.fake.create_requests().try_into().unwrap();
    assert_eq!(request.replaces, None);
    assert_eq!(range_reads(&added), before, "a new event");

    let mut changed = budget_chosen().await;
    editor_edits(&changed, to_room_5);
    changed.press(KeyCode::Char('e')).await;
    let before = range_reads(&changed);
    changed.press(KeyCode::Char('y')).await;
    let [request] = changed.fake.update_requests().try_into().unwrap();
    assert_eq!(request.replaces, None);
    assert_eq!(range_reads(&changed), before, "a change");
}

#[tokio::test]
async fn a_waiting_new_event_saved_again_draws_its_new_title_and_the_next_e_uses_its_row() {
    let mut flow = new_event_chosen().await;
    editor_edits(&flow, |text| {
        text.replace("Title: Budget sync", "Title: Budget review")
    });
    flow.press(KeyCode::Char('e')).await;
    let queued = mark(QUEUED_ROW, WriteKind::Create, WriteState::Queued);
    let replacement = EventSummary {
        id: -QUEUED_ROW,
        summary: Untrusted::new("Budget review".into()),
        write: Some(queued.clone()),
        ..budget()
    };
    flow.fake.set_events(vec![replacement], false);

    flow.press(KeyCode::Char('y')).await;

    let drawn: Vec<_> = (flow.screen.drawn_events().iter())
        .map(|event| (event.id, event.summary.get().as_str(), event.write.clone()))
        .collect();
    assert_eq!(drawn, [(-QUEUED_ROW, "Budget review", Some(queued))]);
    flow.press(KeyCode::Char('J')).await;
    flow.press(KeyCode::Char('e')).await;
    let next = FakeEventWrite::Change {
        row: row(QUEUED_ROW),
    };
    assert_eq!(flow.fake.event_writes().last(), Some(&next));
}

#[tokio::test]
async fn hiding_the_screen_while_the_change_is_read_writes_nothing() {
    let mut flow = new_event_chosen().await;
    let effects = flow.screen.update(Msg::Key(key(KeyCode::Char('e'))));
    assert_eq!(flow.notice(), Some(READING));

    flow.screen.hidden();
    for result in answers(effects).await {
        let more = flow.screen.update(Msg::Task(result));
        let opens = more.iter().any(|e| matches!(e, Effect::RunEditor { .. }));
        assert!(!opens, "{more:?}");
    }

    let read = FakeEventWrite::Change { row: row(NEW_ROW) };
    assert_eq!(flow.fake.event_writes(), [read]);
    assert_eq!(flow.files(), Vec::<PathBuf>::new());
    assert!(flow.stage().contains("Idle"), "{}", flow.stage());
}

#[tokio::test]
async fn hiding_the_screen_between_a_failed_changes_two_reads_writes_nothing() {
    let mut flow = failed_chosen(failed_change()).await;
    let effects = flow.screen.update(Msg::Key(key(KeyCode::Char('e'))));
    let mut second = Vec::new();
    for result in answers(effects).await {
        second.extend(flow.screen.update(Msg::Task(result)));
    }
    assert_eq!(flow.notice(), Some(READING));

    flow.screen.hidden();
    for result in answers(second).await {
        let more = flow.screen.update(Msg::Task(result));
        let opens = more.iter().any(|e| matches!(e, Effect::RunEditor { .. }));
        assert!(!opens, "{more:?}");
    }

    let reads = [
        FakeEventWrite::Change {
            row: row(FAILED_ROW),
        },
        FakeEventWrite::ReadForWrite { event: BUDGET },
    ];
    assert_eq!(flow.fake.event_writes(), reads);
    assert_eq!(flow.files(), Vec::<PathBuf>::new());
    assert!(flow.stage().contains("Idle"), "{}", flow.stage());
}

#[tokio::test]
async fn a_choice_change_while_the_read_is_out_drops_its_answer() {
    let mut flow = budget_chosen().await;
    let seen = editor_edits(&flow, str::to_string);
    let effects = flow.screen.update(Msg::Key(key(KeyCode::Char('e'))));

    flow.press(KeyCode::Esc).await;
    for result in answers(effects).await {
        let more = flow.screen.update(Msg::Task(result));
        assert!(more.is_empty(), "{more:?}");
    }

    let reads = flow.fake.event_writes();
    assert_eq!(reads, [FakeEventWrite::ReadForWrite { event: BUDGET }]);
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(flow.files(), Vec::<PathBuf>::new());
    assert!(flow.stage().contains("Idle"), "{}", flow.stage());
}

#[tokio::test]
async fn a_second_e_while_the_read_is_out_drops_the_first_answer() {
    let mut flow = budget_chosen().await;
    let seen = editor_edits(&flow, str::to_string);
    let first = flow.screen.update(Msg::Key(key(KeyCode::Char('e'))));
    let second = flow.screen.update(Msg::Key(key(KeyCode::Char('e'))));

    for result in answers(first).await {
        let more = flow.screen.update(Msg::Task(result));
        assert!(more.is_empty(), "the first answer is dropped: {more:?}");
    }
    settle_capturing(&mut flow.screen, second, &Arc::default(), &flow.editor).await;

    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "the second read opens the editor"
    );
}

#[tokio::test]
async fn the_checks_run_again_on_the_fresh_read() {
    let words = "You did not organize this event, so Rail cannot change or delete it; answer it \
        instead.";
    let fresh = EventSummary {
        my_response: Response::Tentative,
        ..budget()
    };
    let mut flow = chosen(budget(), budget_detail(fresh), None).await;
    let seen = editor_edits(&flow, str::to_string);

    flow.press(KeyCode::Char('e')).await;

    assert_eq!(flow.notice(), Some(words));
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(flow.files(), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn hiding_the_screen_while_the_read_is_out_opens_nothing_and_e_works_after() {
    let mut flow = budget_chosen().await;
    let seen = editor_edits(&flow, str::to_string);
    let effects = flow.screen.update(Msg::Key(key(KeyCode::Char('e'))));

    flow.screen.hidden();
    for result in answers(effects).await {
        let more = flow.screen.update(Msg::Task(result));
        let opens = more.iter().any(|e| matches!(e, Effect::RunEditor { .. }));
        assert!(!opens, "{more:?}");
    }

    assert_eq!(flow.files(), Vec::<PathBuf>::new());
    assert!(flow.stage().contains("Idle"), "{}", flow.stage());
    let shown = flow.screen.showing();
    settle_capturing(&mut flow.screen, shown, &Arc::default(), &flow.editor).await;
    flow.press(KeyCode::Char('e')).await;
    assert_eq!(seen.lock().unwrap().len(), 1);
}

/// `:errors` open, its newest entry the failed change, which `e` opens again.
pub(super) async fn errors_offering_the_failed_change(flow: &mut Flow) {
    let now = flow.screen.ctx.clock.now();
    let text = "Not sent: your changes to \"Budget sync\".".to_string();
    let row = row(FAILED_ROW);
    flow.screen.status.error_with_edit(text, now, 0, row);
    open_errors(&mut flow.screen).await;
}

#[tokio::test]
async fn e_in_errors_reopens_the_failed_change_and_its_save_stops_the_entry_offering_it() {
    let mut flow = failed_chosen(failed_change()).await;
    errors_offering_the_failed_change(&mut flow).await;
    let seen = editor_edits(&flow, str::to_string);

    flow.press(KeyCode::Char('e')).await;

    let change = FakeEventWrite::Change {
        row: row(FAILED_ROW),
    };
    let read = FakeEventWrite::ReadForWrite { event: BUDGET };
    assert_eq!(flow.fake.event_writes(), [change, read]);
    let file = file_named(&flow, &format!("event-{BUDGET}"));
    let opened: Vec<PathBuf> = seen.lock().unwrap().iter().map(|s| s.0.clone()).collect();
    assert_eq!(opened, [file]);
    flow.press(KeyCode::Char('y')).await;
    let [request] = flow.fake.update_requests().try_into().unwrap();
    assert_eq!(request.replaces, Some(row(FAILED_ROW)));
    let entry = flow.screen.status.errors().next_back().unwrap();
    assert_eq!((&entry.retry, &entry.edit), (&None, &None));
}

#[tokio::test]
async fn e_in_errors_then_hiding_the_screen_opens_nothing() {
    let mut flow = failed_chosen(failed_change()).await;
    errors_offering_the_failed_change(&mut flow).await;
    let effects = flow.screen.update(Msg::Key(key(KeyCode::Char('e'))));
    assert_eq!(flow.notice(), Some(READING));

    flow.screen.hidden();
    for result in answers(effects).await {
        let more = flow.screen.update(Msg::Task(result));
        let opens = more.iter().any(|e| matches!(e, Effect::RunEditor { .. }));
        assert!(!opens, "{more:?}");
    }

    let change = FakeEventWrite::Change {
        row: row(FAILED_ROW),
    };
    assert_eq!(flow.fake.event_writes(), [change]);
    assert_eq!(flow.files(), Vec::<PathBuf>::new());
    assert!(flow.stage().contains("Idle"), "{}", flow.stage());
}

#[tokio::test]
async fn dropping_the_screen_with_a_reopened_change_open_or_saving_removes_the_file() {
    for (new, save) in [(true, false), (false, false), (false, true)] {
        let mut flow = if new {
            new_event_chosen().await
        } else {
            failed_chosen(failed_change()).await
        };
        editor_edits(&flow, to_room_5);
        flow.press(KeyCode::Char('e')).await;
        assert_eq!(flow.files().len(), 1, "the box has the file: {new} {save}");
        let saving = save.then(|| flow.screen.update(Msg::Key(key(KeyCode::Char('y')))));
        drop(saving);

        assert_eq!(
            left_after_dropping(flow),
            Vec::<PathBuf>::new(),
            "{new} {save}"
        );
    }
}
