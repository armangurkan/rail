//! A note's copied start: its shape, and a pass that only moves its event. The edges of a span:
//! which notes `notes_in` attaches to a readable event, at the start where the read shows the
//! event, which it lists as kept by their copied start, and which it leaves out. A queued move
//! takes a note to where the read shows its event; a queued deletion, or a move out of the span,
//! leaves its stored row. The order of a span's day notes.

use jiff::civil::Date;
use rusqlite::params;

use super::Store;
use super::calendar_events_tests::{all_day, at, store_with_two_calendars, timed, write_events};
use super::calendar_outbox::{CalendarOutboxOutcome, CalendarOutboxWrite};
use super::calendar_outbox_claim_tests::{enqueue, write as outbox_write};
use super::calendar_outbox_event_tests::{delete, half_hour, update};
use super::calendar_tests::NOW;
use super::notes::{NoteKey, NoteStart};
use super::notes_tests::{TEXT, event_id, note_id_of, refused, store_with_standup, today, write};
use crate::calendar::change::ChangeScope;
use crate::calendar::event::{EventChanges, TimesChange};
use crate::calendar::model::RemoteEvent;
use crate::ops::{CalendarNotesRequest, EventSpan, NoteBase, RowToken};

const HOUR: i64 = 3600;
const HALF_HOUR: i64 = 1800;
const DAY_SECONDS: i64 = 24 * HOUR;

/// An event note as `notes_in` lists it: (note id, event id, start). The start is where the span
/// shows the event, a queued move included, when it shows it there, else the copied start.
type Line = (i64, Option<i64>, NoteStart);

/// `day` as a span of one day, in UTC.
fn day_span(day: Date) -> EventSpan {
    let request = CalendarNotesRequest {
        from: day.to_string(),
        to: day.tomorrow().unwrap().to_string(),
        time_zone: "UTC".into(),
    };
    request.checked().unwrap()
}

/// The event notes `notes_in` gives over `span`: (note id, event id, start), the start as `Line`
/// has it.
fn starts(store: &Store, span: &EventSpan, readable: &[i64]) -> Vec<(i64, Option<i64>, NoteStart)> {
    let rows = store.notes_in(span, readable).unwrap();
    let line = |row: super::notes::EventNoteRow| (row.note_id, row.event_id, row.start);
    rows.events.into_iter().map(line).collect()
}

/// A note on the event `remote` of `calendar`.
fn note_on(store: &mut Store, calendar: i64, remote: &str) {
    let id = event_id(store, calendar, remote);
    write(store, NoteKey::Event(id), TEXT, NoteBase::Empty);
}

/// A pass that moves an event and keeps its title exactly still moves its note's copy: a timed
/// event to a later hour, an all-day event to the next day. The read gives the note of an event
/// it shows the start where it shows the event, so the timed line has the event's new start from
/// the read; the all-day note leaving today's span is what shows the copy itself moved.
#[test]
fn a_move_that_keeps_the_title_moves_the_copied_start() {
    let (mut store, primary, standup) = store_with_standup();
    let tomorrow = today().tomorrow().unwrap();
    let offsite = all_day("offsite", today(), tomorrow);
    write_events(
        &mut store,
        primary,
        vec![timed("standup", NOW, NOW + HALF_HOUR), offsite],
    );
    let offsite = event_id(&store, primary, "offsite");
    note_on(&mut store, primary, "standup");
    note_on(&mut store, primary, "offsite");
    let notes = (note_id_of(&store, standup), note_id_of(&store, offsite));
    let later = timed("standup", NOW + HOUR, NOW + HOUR + HALF_HOUR);
    let next_day = all_day("offsite", tomorrow, tomorrow.tomorrow().unwrap());
    write_events(&mut store, primary, vec![later, next_day]);
    let moved = NoteStart::Timed(at(NOW + HOUR));
    assert_eq!(
        starts(&store, &day_span(today()), &[primary]),
        [(notes.0, Some(standup), moved)],
        "the timed copy moved, and the all-day copy left the day"
    );
    assert_eq!(
        starts(&store, &day_span(tomorrow), &[primary]),
        [(notes.1, Some(offsite), NoteStart::AllDay(tomorrow))]
    );
}

/// Over a span from `from` up to `to`: a readable event's note is attached when the event meets
/// the span as `calendar.events` reads it; a kept note is listed when its copied start is in it.
#[test]
fn a_span_takes_the_notes_of_events_that_meet_it_and_kept_notes_that_start_in_it() {
    let (mut store, [readable, unreadable]) = store_with_two_calendars();
    let span = day_span(today());
    let (from, to) = span.instants();
    let (from, to) = (from.as_second(), to.as_second());
    let tomorrow = today().tomorrow().unwrap();
    let next_day = |remote: &str| all_day(remote, tomorrow, tomorrow.tomorrow().unwrap());
    let shown = vec![
        timed("ended", from - HOUR, from),
        timed("at-end", to, to + HOUR),
        next_day("next-day"),
        timed("begun", from - HOUR, from + HOUR),
        timed("instant", from, from),
    ];
    let kept = vec![
        timed("kept-before", from - 1, from + HOUR),
        timed("kept-at-end", to, to + HOUR),
        next_day("kept-next-day"),
        timed("kept-first", from, from + HOUR),
        timed("kept-last", to - 1, to + HOUR),
    ];
    for (calendar, events) in [(readable, shown), (unreadable, kept)] {
        let remotes: Vec<String> = events.iter().map(|e| e.remote_id.clone()).collect();
        write_events(&mut store, calendar, events);
        for remote in &remotes {
            note_on(&mut store, calendar, remote);
        }
    }
    let rows = store.notes_in(&span, &[readable]).unwrap();
    let mut listed: Vec<(String, bool)> = rows
        .events
        .into_iter()
        .map(|row| (row.summary, row.event_id.is_some()))
        .collect();
    listed.sort();
    let expected = [
        ("Event begun", true),
        ("Event instant", true),
        ("Event kept-first", false),
        ("Event kept-last", false),
    ];
    assert_eq!(
        listed,
        expected.map(|(title, attached)| (title.to_string(), attached))
    );
}

/// Notes on `ended`, a readable event that ends before today, and on an event inside today:
/// what `notes_in` lists over today, and the one line it should list.
fn listed_beside(ended: RemoteEvent) -> (Vec<Line>, Line) {
    let (mut store, [readable, _]) = store_with_two_calendars();
    let span = day_span(today());
    let from = span.instants().0.as_second();
    let remote = ended.remote_id.clone();
    let inside = timed("inside", from + HOUR, from + 2 * HOUR);
    write_events(&mut store, readable, vec![ended, inside]);
    note_on(&mut store, readable, &remote);
    note_on(&mut store, readable, "inside");
    let inside = event_id(&store, readable, "inside");
    let start = NoteStart::Timed(at(from + HOUR));
    let only = (note_id_of(&store, inside), Some(inside), start);
    (starts(&store, &span, &[readable]), only)
}

#[test]
fn a_zero_length_event_a_second_before_the_span_brings_no_note() {
    let from = day_span(today()).instants().0.as_second();
    let (listed, only) = listed_beside(timed("instant", from - 1, from - 1));
    assert_eq!(listed, [only]);
}

/// The event's end date is the span's first day, which it does not reach.
#[test]
fn an_all_day_event_on_the_day_before_the_span_brings_no_note() {
    let eve = all_day("eve", today().yesterday().unwrap(), today());
    let (listed, only) = listed_beside(eve);
    assert_eq!(listed, [only]);
}

/// The copied start has its kind's shape: a timed note a time and no date, an all-day note a
/// date and no time.
#[test]
fn a_notes_copied_start_has_the_shape_of_its_kind() {
    let (store, _) = store_with_two_calendars();
    let sql = "INSERT INTO event_notes (account_id, calendar_remote, event_remote, summary,
        all_day, starts_at, start_date, body, updated_at)
        VALUES (1, 'primary', ?1, 'X', ?2, ?3, ?4, 'note', 1)";
    let insert = |remote: &str, all_day: bool, starts_at: Option<i64>, date: Option<&str>| {
        let values = params![remote, all_day, starts_at, date];
        store.conn().execute(sql, values)
    };
    let day = Some("2026-12-02");
    let wrong = [
        ("timed with a date", false, Some(NOW), day),
        ("timed with no time", false, None, None),
        ("all day with a time", true, Some(NOW), day),
        ("all day with no date", true, None, None),
    ];
    for (remote, all_day, starts_at, date) in wrong {
        assert!(
            refused(&insert(remote, all_day, starts_at, date)),
            "{remote}"
        );
    }
    assert_eq!(insert("timed", false, Some(NOW), None).unwrap(), 1);
    assert_eq!(insert("all day", true, None, day).unwrap(), 1);
}

#[test]
fn day_notes_list_by_day_whatever_order_they_were_written() {
    let mut store = Store::open_in_memory().unwrap();
    let tomorrow = today().tomorrow().unwrap();
    for day in [tomorrow, today()] {
        write(
            &mut store,
            NoteKey::Day(day.to_string()),
            TEXT,
            NoteBase::Empty,
        );
    }
    let two_days = CalendarNotesRequest {
        from: today().to_string(),
        to: tomorrow.tomorrow().unwrap().to_string(),
        time_zone: "UTC".into(),
    };
    let rows = store.notes_in(&two_days.checked().unwrap(), &[]).unwrap();
    let days: Vec<String> = rows.days.into_iter().map(|row| row.day).collect();
    assert_eq!(days, [today().to_string(), tomorrow.to_string()]);
}

/// `today()` and the day after it, in UTC.
fn two_days() -> EventSpan {
    let request = CalendarNotesRequest {
        from: today().to_string(),
        to: today().tomorrow().unwrap().tomorrow().unwrap().to_string(),
        time_zone: "UTC".into(),
    };
    request.checked().unwrap()
}

/// The stand-up noted, then a queued move of it to the same time tomorrow: the store, the
/// calendar, the note id, the event id, and the outbox row.
fn noted_and_moved() -> (Store, i64, i64, i64, i64) {
    let (mut store, primary, standup) = store_with_standup();
    note_on(&mut store, primary, "standup");
    let note = note_id_of(&store, standup);
    let times = TimesChange {
        before: half_hour(NOW),
        after: half_hour(NOW + DAY_SECONDS),
    };
    let changes = EventChanges {
        times: Some(times),
        ..EventChanges::default()
    };
    let row = enqueue(
        &mut store,
        update("t1", ("standup", None), ChangeScope::One, changes),
    );
    (store, primary, note, standup, row)
}

/// A queued move takes the event's note to where the read shows the event: in a span of
/// the new day alone, and at the new start in a span of both days.
#[test]
fn a_queued_move_takes_the_events_note_to_where_it_shows_in_either_span() {
    let (store, primary, note, standup, _) = noted_and_moved();
    let moved = (note, Some(standup), NoteStart::Timed(at(NOW + DAY_SECONDS)));
    let tomorrow = day_span(today().tomorrow().unwrap());

    let tomorrow_only = starts(&store, &tomorrow, &[primary]);
    let both_days = starts(&store, &two_days(), &[primary]);

    assert_eq!(tomorrow_only, [moved], "tomorrow alone");
    assert_eq!(both_days, [moved], "today and tomorrow");
}

/// After the undo the note is at its stored start again, in a span of either day alone and in
/// a span of both.
#[test]
fn undoing_a_queued_move_puts_the_note_back_at_its_stored_start() {
    let (mut store, primary, note, standup, row) = noted_and_moved();
    let rows = vec![RowToken {
        row,
        client_token: "t1".into(),
    }];

    let undone = outbox_write(&mut store, CalendarOutboxWrite::Undo { rows }, NOW + 1);

    assert!(
        matches!(undone, CalendarOutboxOutcome::Undone { .. }),
        "{undone:?}"
    );
    let tomorrow = day_span(today().tomorrow().unwrap());
    assert_eq!(starts(&store, &tomorrow, &[primary]), Vec::<Line>::new());
    let stored = (note, Some(standup), NoteStart::Timed(at(NOW)));
    assert_eq!(starts(&store, &day_span(today()), &[primary]), [stored]);
    assert_eq!(starts(&store, &two_days(), &[primary]), [stored]);
}

/// Rows of events a read does not show stay as they are, so `rail calendar notes` keeps
/// listing the note under the stored day while the move is queued.
#[test]
fn a_note_whose_event_a_queued_move_takes_out_of_the_span_keeps_its_stored_row() {
    let (store, primary, note, standup, _) = noted_and_moved();

    let today_only = starts(&store, &day_span(today()), &[primary]);

    assert_eq!(
        today_only,
        [(note, Some(standup), NoteStart::Timed(at(NOW)))]
    );
}

/// A queued deletion hides the event from the read, and its note keeps the row at the stored
/// time until a sync, as `notes_in` says.
#[test]
fn a_note_whose_event_a_queued_deletion_hides_keeps_its_stored_row() {
    let (mut store, primary, standup) = store_with_standup();
    note_on(&mut store, primary, "standup");
    let note = note_id_of(&store, standup);
    enqueue(
        &mut store,
        delete("t1", ("standup", None), ChangeScope::One),
    );
    let span = day_span(today());
    let (from, to) = span.instants();
    let shown = store.events_shown(from, to, span.from, span.to, &[primary]);
    let shown: Vec<i64> = shown.unwrap().iter().map(|s| s.event.id).collect();
    assert_eq!(shown, Vec::<i64>::new(), "the deletion hides the stand-up");

    let today_only = starts(&store, &span, &[primary]);

    assert_eq!(
        today_only,
        [(note, Some(standup), NoteStart::Timed(at(NOW)))]
    );
}

/// The note's own copy as the store holds it, read without `notes_in`: a pass that moves a timed
/// event and keeps its title exactly still moves the copied start.
#[test]
fn a_move_that_keeps_the_title_moves_the_timed_start_the_note_stores() {
    let (mut store, primary, standup) = store_with_standup();
    note_on(&mut store, primary, "standup");
    let note = note_id_of(&store, standup);
    let copied = |store: &Store| -> (String, bool, Option<i64>, Option<String>) {
        let sql = "SELECT summary, all_day, starts_at, start_date FROM event_notes WHERE id = ?1";
        let read = |r: &rusqlite::Row<'_>| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?));
        store.conn().query_row(sql, [note], read).unwrap()
    };
    let title = "Event standup".to_string();
    let noted = (title.clone(), false, Some(NOW), None);
    assert_eq!(copied(&store), noted, "the copy as the note was made");

    let later = timed("standup", NOW + HOUR, NOW + HOUR + HALF_HOUR);
    write_events(&mut store, primary, vec![later]);

    assert_eq!(copied(&store), (title, false, Some(NOW + HOUR), None));
}
