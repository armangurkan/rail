//! The calendar store (migration 13): its tables and CHECKs, the snapshot writes and the reads.

use rusqlite::{Connection, ErrorCode, params};

use super::calendar::{CalendarOutcome, CalendarRow, CalendarWrite};
use super::{Store, migrations};
use crate::calendar::model::RemoteCalendar;

pub(super) const NOW: i64 = 1_790_000_000;

const CALENDAR_TABLES: [&str; 3] = ["calendars", "events", "event_attendees"];

fn table_names(conn: &Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn has_calendar_tables(conn: &Connection) -> bool {
    let names = table_names(conn);
    CALENDAR_TABLES
        .iter()
        .all(|table| names.iter().any(|n| n == table))
}

#[test]
fn a_fresh_store_has_the_calendar_tables() {
    let store = Store::open_in_memory().unwrap();
    let names = table_names(store.conn());
    for table in CALENDAR_TABLES {
        assert!(
            names.iter().any(|n| n == table),
            "missing {table} in {names:?}"
        );
    }
}

/// Migration 13 adds the calendar tables to a version-12 store and leaves its mail alone.
#[test]
fn migration_thirteen_adds_the_calendar_tables_to_a_version_twelve_store_and_keeps_its_mail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rail.db");
    {
        let store = Store::open_at_version(&path, 12).unwrap();
        assert!(!has_calendar_tables(store.conn()), "not before version 13");
        store
            .conn()
            .execute_batch(
                "INSERT INTO accounts (name, kind, address) VALUES ('work', 'gmail', 'w@example.com');
                 INSERT INTO threads (account_id, remote_id) VALUES (1, 't1');
                 INSERT INTO messages (account_id, thread_id, remote_id, body_text, body_fetched_at)
                   VALUES (1, 1, 'm1', 'kept', 5);",
            )
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), migrations::LATEST_VERSION);
    assert!(
        has_calendar_tables(store.conn()),
        "{:?}",
        table_names(store.conn())
    );
    let body: String = store
        .conn()
        .query_row(
            "SELECT body_text FROM messages WHERE remote_id = 'm1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(body, "kept");
}

/// The names of `table`'s columns, in order.
pub(super) fn column_names(conn: &Connection, table: &str) -> Vec<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM pragma_table_info(?1)")
        .unwrap();
    let names = stmt.query_map([table], |r| r.get(0)).unwrap();
    names.map(Result::unwrap).collect()
}

/// Migration 15 adds `can_meet`, unread (NULL), to a version-14 store's calendars.
#[test]
fn migration_fifteen_adds_a_null_can_meet_and_keeps_a_calendar_row() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rail.db");
    {
        let store = Store::open_at_version(&path, 14).unwrap();
        store
            .conn()
            .execute_batch(
                "INSERT INTO accounts (name, kind, address) VALUES ('work', 'gmail', 'w@example.com');
                 INSERT INTO calendars (account_id, remote_id, name) VALUES (1, 'primary', 'Work');",
            )
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let names = column_names(store.conn(), "calendars");
    assert!(names.contains(&"can_meet".to_string()), "{names:?}");
    let rows = store.calendars(1).unwrap();
    let kept: Vec<(&str, Option<bool>)> =
        rows.iter().map(|c| (c.name.as_str(), c.can_meet)).collect();
    assert_eq!(kept, [("Work", None)]);
}

#[test]
fn a_pass_writes_whether_a_calendar_can_meet_and_a_later_pass_changes_it() {
    let mut store = store_with_two_accounts();
    let listed = |remote: &str, can_meet| RemoteCalendar {
        can_meet,
        ..calendar(remote, "Work")
    };
    for (primary, team) in [(true, false), (false, true)] {
        let calendars = vec![listed("primary", primary), listed("team", team)];
        write_calendars(&mut store, 1, calendars);
        let rows = store.calendars(1).unwrap();
        let stored: Vec<Option<bool>> = rows.iter().map(|c| c.can_meet).collect();
        assert_eq!(stored, [Some(primary), Some(team)]);
    }
}

/// A store with account 1 and its calendar 1, written by hand.
fn store_with_a_calendar() -> Store {
    let store = Store::open_in_memory().unwrap();
    store
        .conn()
        .execute_batch(
            "INSERT INTO accounts (name, kind, address) VALUES ('work', 'gmail', 'w@example.com');
             INSERT INTO calendars (account_id, remote_id, name) VALUES (1, 'primary', 'Work');",
        )
        .unwrap();
    store
}

/// The columns of an `events` row that its CHECKs look at.
#[derive(Clone, Copy)]
struct RawEvent<'a> {
    all_day: i64,
    starts_at: Option<i64>,
    ends_at: Option<i64>,
    start_date: Option<&'a str>,
    end_date: Option<&'a str>,
    status: &'a str,
    my_response: &'a str,
}

const TIMED: RawEvent = RawEvent {
    all_day: 0,
    starts_at: Some(100),
    ends_at: Some(200),
    start_date: None,
    end_date: None,
    status: "confirmed",
    my_response: "accepted",
};

const ALL_DAY: RawEvent = RawEvent {
    all_day: 1,
    starts_at: None,
    ends_at: None,
    start_date: Some("2026-03-08"),
    end_date: Some("2026-03-09"),
    ..TIMED
};

/// Insert `row` into calendar 1 by hand; the new row's id.
fn insert_raw(store: &Store, remote: &str, row: RawEvent) -> rusqlite::Result<i64> {
    store.conn().execute(
        "INSERT INTO events (calendar_id, remote_id, all_day, starts_at, ends_at, start_date,
           end_date, status, my_response)
         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            remote,
            row.all_day,
            row.starts_at,
            row.ends_at,
            row.start_date,
            row.end_date,
            row.status,
            row.my_response
        ],
    )?;
    Ok(store.conn().last_insert_rowid())
}

/// True when SQLite refused the write for a constraint; anything else, an accepted row
/// included, is false.
fn refused<T>(result: rusqlite::Result<T>) -> bool {
    matches!(result, Err(e) if e.sqlite_error_code() == Some(ErrorCode::ConstraintViolation))
}

#[test]
fn a_timed_row_without_a_start_or_ending_before_it_is_refused() {
    let store = store_with_a_calendar();
    insert_raw(&store, "ok", TIMED).expect("a timed row");
    let zero = RawEvent {
        ends_at: Some(100),
        ..TIMED
    };
    insert_raw(&store, "zero", zero).expect("a zero-length timed row");
    let no_start = RawEvent {
        starts_at: None,
        ..TIMED
    };
    assert!(refused(insert_raw(&store, "no-start", no_start)));
    let backwards = RawEvent {
        ends_at: Some(99),
        ..TIMED
    };
    assert!(refused(insert_raw(&store, "backwards", backwards)));
    let with_dates = RawEvent {
        start_date: ALL_DAY.start_date,
        end_date: ALL_DAY.end_date,
        ..TIMED
    };
    assert!(refused(insert_raw(&store, "with-dates", with_dates)));
}

#[test]
fn an_all_day_row_whose_end_date_is_not_after_its_start_date_is_refused() {
    let store = store_with_a_calendar();
    insert_raw(&store, "ok", ALL_DAY).expect("an all-day row");
    let same_day = RawEvent {
        end_date: Some("2026-03-08"),
        ..ALL_DAY
    };
    assert!(refused(insert_raw(&store, "same-day", same_day)));
    let backwards = RawEvent {
        end_date: Some("2026-03-07"),
        ..ALL_DAY
    };
    assert!(refused(insert_raw(&store, "backwards", backwards)));
    let with_instants = RawEvent {
        starts_at: Some(100),
        ends_at: Some(200),
        ..ALL_DAY
    };
    assert!(refused(insert_raw(&store, "with-instants", with_instants)));
}

/// SQLite passes a CHECK that comes out NULL, so a missing end needs its own `IS NOT NULL`.
#[test]
fn a_row_without_its_end_is_refused() {
    let store = store_with_a_calendar();
    let no_end = RawEvent {
        ends_at: None,
        ..TIMED
    };
    assert!(refused(insert_raw(&store, "no-end", no_end)));
    let no_end_date = RawEvent {
        end_date: None,
        ..ALL_DAY
    };
    assert!(refused(insert_raw(&store, "no-end-date", no_end_date)));
}

#[test]
fn an_unknown_status_response_or_role_is_refused() {
    let store = store_with_a_calendar();
    let event = insert_raw(&store, "ok", TIMED).expect("a timed row");
    let maybe = RawEvent {
        my_response: "maybe",
        ..TIMED
    };
    assert!(refused(insert_raw(&store, "maybe", maybe)));
    let postponed = RawEvent {
        status: "postponed",
        ..TIMED
    };
    assert!(refused(insert_raw(&store, "postponed", postponed)));
    let attendee = |address: &str, role: &str, response: &str| {
        store.conn().execute(
            "INSERT INTO event_attendees (event_id, address, role, response)
             VALUES (?1, ?2, ?3, ?4)",
            params![event, address, role, response],
        )
    };
    attendee("a@example.com", "optional", "needs_action").expect("an attendee");
    assert!(refused(attendee("b@example.com", "chair", "accepted")));
    assert!(refused(attendee("c@example.com", "required", "maybe")));
}

/// A store with accounts 1 (`work`) and 2 (`home`) and no calendars.
pub(super) fn store_with_two_accounts() -> Store {
    let store = Store::open_in_memory().unwrap();
    store
        .conn()
        .execute_batch(
            "INSERT INTO accounts (name, kind, address) VALUES ('work', 'gmail', 'w@example.com');
             INSERT INTO accounts (name, kind, address) VALUES ('home', 'm365', 'h@example.com');",
        )
        .unwrap();
    store
}

pub(super) fn calendar(remote: &str, name: &str) -> RemoteCalendar {
    RemoteCalendar {
        remote_id: remote.into(),
        name: name.into(),
        color: Some("#336699".into()),
        is_primary: false,
        can_write: true,
        can_meet: true,
        selected: true,
        time_zone: Some("Europe/Berlin".into()),
    }
}

/// Write the account's calendar list; the stored ids, one per calendar given.
pub(super) fn write_calendars(
    store: &mut Store,
    account_id: i64,
    calendars: Vec<RemoteCalendar>,
) -> Vec<i64> {
    let given = calendars.len();
    let write = CalendarWrite::Calendars {
        account_id,
        calendars,
    };
    let CalendarOutcome::Calendars(ids) = store.calendar_write(&write, NOW).unwrap() else {
        panic!("a calendar list write answers with its ids");
    };
    assert_eq!(ids.len(), given, "one id per calendar given");
    ids
}

/// One timed event in the calendar with one attendee, written by hand; its id.
fn seed_event(store: &Store, calendar_id: i64, remote: &str) -> i64 {
    store
        .conn()
        .execute(
            "INSERT INTO events (calendar_id, remote_id, all_day, starts_at, ends_at, status,
               my_response)
             VALUES (?1, ?2, 0, 100, 200, 'confirmed', 'accepted')",
            params![calendar_id, remote],
        )
        .unwrap();
    let id = store.conn().last_insert_rowid();
    store
        .conn()
        .execute(
            "INSERT INTO event_attendees (event_id, address, role, response)
             VALUES (?1, 'a@example.com', 'required', 'accepted')",
            [id],
        )
        .unwrap();
    id
}

fn count_of(store: &Store, sql: &str, id: i64) -> i64 {
    store.conn().query_row(sql, [id], |r| r.get(0)).unwrap()
}

fn events_in(store: &Store, calendar_id: i64) -> i64 {
    count_of(
        store,
        "SELECT count(*) FROM events WHERE calendar_id = ?1",
        calendar_id,
    )
}

fn attendees_of(store: &Store, event_id: i64) -> i64 {
    count_of(
        store,
        "SELECT count(*) FROM event_attendees WHERE event_id = ?1",
        event_id,
    )
}

fn calendar_ids(store: &Store, account_id: i64) -> Vec<i64> {
    store
        .calendars(account_id)
        .unwrap()
        .iter()
        .map(|c| c.id)
        .collect()
}

#[test]
fn a_repeated_calendar_list_keeps_each_calendar_id_and_its_last_window() {
    let mut store = store_with_two_accounts();
    let first = write_calendars(
        &mut store,
        1,
        vec![calendar("primary", "Work"), calendar("team", "Team")],
    );
    store
        .conn()
        .execute(
            "UPDATE calendars SET window_start = 10, window_end = 20, synced_at = 30 WHERE id = ?1",
            [first[0]],
        )
        .unwrap();
    let changed = RemoteCalendar {
        name: "Work, renamed".into(),
        color: None,
        is_primary: true,
        can_write: false,
        selected: false,
        time_zone: None,
        ..calendar("primary", "")
    };

    let again = write_calendars(
        &mut store,
        1,
        vec![calendar("team", "Team"), changed.clone()],
    );

    assert_eq!(again, [first[1], first[0]], "the ids follow the remote ids");
    let primary = CalendarRow {
        window_start: Some(10),
        window_end: Some(20),
        synced_at: Some(30),
        ..row_of(first[0], changed)
    };
    assert_eq!(
        store.calendars(1).unwrap(),
        [primary, row_of(first[1], calendar("team", "Team"))],
        "the provider's values, the last window kept"
    );
}

/// The row account 1's `calendar` is stored as under `id`, before a pass records a window.
fn row_of(id: i64, calendar: RemoteCalendar) -> CalendarRow {
    CalendarRow {
        id,
        account_id: 1,
        remote_id: calendar.remote_id,
        name: calendar.name,
        color: calendar.color,
        is_primary: calendar.is_primary,
        can_write: calendar.can_write,
        can_meet: Some(calendar.can_meet),
        selected: calendar.selected,
        time_zone: calendar.time_zone,
        window_start: None,
        window_end: None,
        synced_at: None,
    }
}

#[test]
fn an_unlisted_calendar_goes_with_its_events_and_attendees_on_its_own_account_only() {
    let mut store = store_with_two_accounts();
    let work = write_calendars(
        &mut store,
        1,
        vec![calendar("primary", "Work"), calendar("old", "Old")],
    );
    let home = write_calendars(&mut store, 2, vec![calendar("old", "Home")]);
    let kept = seed_event(&store, work[0], "e1");
    let gone = seed_event(&store, work[1], "e2");
    let other = seed_event(&store, home[0], "e3");

    let again = write_calendars(&mut store, 1, vec![calendar("primary", "Work")]);

    assert_eq!(again, [work[0]]);
    assert_eq!(calendar_ids(&store, 1), [work[0]]);
    assert_eq!(events_in(&store, work[1]), 0, "its events go with it");
    assert_eq!(attendees_of(&store, gone), 0, "and their attendees");
    assert_eq!(
        (events_in(&store, work[0]), attendees_of(&store, kept)),
        (1, 1)
    );
    assert_eq!(
        calendar_ids(&store, 2),
        [home[0]],
        "another account's calendar with the same remote id stays"
    );
    assert_eq!(
        (events_in(&store, home[0]), attendees_of(&store, other)),
        (1, 1)
    );
}

#[test]
fn forget_deletes_only_that_accounts_calendars_events_and_attendees() {
    let mut store = store_with_two_accounts();
    let work = write_calendars(
        &mut store,
        1,
        vec![calendar("primary", "Work"), calendar("team", "Team")],
    );
    let home = write_calendars(&mut store, 2, vec![calendar("primary", "Home")]);
    let gone = [
        seed_event(&store, work[0], "e1"),
        seed_event(&store, work[1], "e2"),
    ];
    let other = seed_event(&store, home[0], "e1");

    let outcome = store.calendar_write(&CalendarWrite::Forget { account_id: 1 }, NOW);

    assert_eq!(outcome.unwrap(), CalendarOutcome::Forgot { dropped: 0 });
    assert!(calendar_ids(&store, 1).is_empty());
    for (calendar_id, event_id) in work.into_iter().zip(gone) {
        assert_eq!(
            (
                events_in(&store, calendar_id),
                attendees_of(&store, event_id)
            ),
            (0, 0),
            "its events and their attendees go with it"
        );
    }
    assert_eq!(calendar_ids(&store, 2), home, "the other account's stay");
    assert_eq!(
        (events_in(&store, home[0]), attendees_of(&store, other)),
        (1, 1)
    );
    let accounts = count_of(&store, "SELECT count(*) FROM accounts WHERE id = ?1", 1);
    assert_eq!(accounts, 1, "the account itself stays");
}

/// A calendar that left its account's list takes its id with it: a calendar stored later, on
/// any account, gets another one, so a front end still holding the old id names no calendar.
#[test]
fn a_removed_calendars_id_is_never_given_to_a_later_calendar() {
    let mut store = store_with_two_accounts();
    let first = write_calendars(&mut store, 1, vec![calendar("primary", "Work")]);
    write_calendars(&mut store, 1, Vec::new());

    let later = write_calendars(&mut store, 2, vec![calendar("calendar", "Home")]);

    assert_ne!(
        later, first,
        "a removed calendar's id names no later calendar"
    );
}

/// Every pass writes the account's whole list again. A calendar already stored is updated in
/// place and takes no id, so a calendar new to the list gets the next one.
#[test]
fn a_calendar_list_written_twice_takes_no_id_and_a_new_calendar_gets_the_next_one() {
    let mut store = store_with_two_accounts();
    let list = || vec![calendar("primary", "Work"), calendar("team", "Team")];
    let first = write_calendars(&mut store, 1, list());

    let again = write_calendars(&mut store, 1, list());
    let mut longer = list();
    longer.push(calendar("other", "Other"));
    let third = write_calendars(&mut store, 1, longer);

    assert_eq!(again, first);
    assert_eq!(third[2], first[1] + 1, "a rewritten list takes no id");
}

/// A version-16 store at `path` with account 1's calendars `primary` (1) and `team` (2, it can
/// meet), the stand-up in `team`, and a note on the stand-up.
fn seed_version_sixteen(path: &std::path::Path) {
    let store = Store::open_at_version(path, 16).unwrap();
    store
        .conn()
        .execute_batch(
            "INSERT INTO accounts (name, kind, address) VALUES ('work', 'gmail', 'w@example.com');
             INSERT INTO calendars (account_id, remote_id, name) VALUES (1, 'primary', 'Work');
             INSERT INTO calendars (account_id, remote_id, name, can_meet)
               VALUES (1, 'team', 'Team', 1);
             INSERT INTO events (calendar_id, remote_id, summary, all_day, starts_at, ends_at,
               status, my_response)
               VALUES (2, 'standup', 'Standup', 0, 10, 20, 'confirmed', 'organizer');
             INSERT INTO event_notes (account_id, calendar_remote, event_remote, summary,
               all_day, starts_at, body, updated_at)
               VALUES (1, 'team', 'standup', 'Standup', 0, 10, 'Bring the numbers', 5);",
        )
        .unwrap();
}

/// Migration 17 rebuilds `calendars` with AUTOINCREMENT (split storage absent): each calendar
/// keeps its id and its events, the note still follows its event through the trigger made
/// again, a deleted calendar still takes its events, and the next calendar gets a new id.
#[test]
fn migration_seventeen_keeps_each_calendar_its_events_and_its_notes_and_reuses_no_id() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rail.db");
    seed_version_sixteen(&path);

    let store = Store::open(&path).unwrap();

    let conn = store.conn();
    let int = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
    let text = |sql: &str| -> String { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(store.schema_version().unwrap(), migrations::LATEST_VERSION);
    let rows = store.calendars(1).unwrap();
    let kept: Vec<_> = (rows.iter())
        .map(|c| (c.id, c.remote_id.as_str(), c.name.as_str(), c.can_meet))
        .collect();
    let expected = [
        (1, "primary", "Work", None),
        (2, "team", "Team", Some(true)),
    ];
    assert_eq!(kept, expected);
    assert_eq!(events_in(&store, 2), 1);
    let table = text("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'calendars'");
    assert!(table.contains("AUTOINCREMENT"), "{table}");
    assert_eq!(int("SELECT count(*) FROM pragma_foreign_key_check"), 0);
    let retitle = "UPDATE events SET summary = 'Stand-up' WHERE remote_id = 'standup'";
    conn.execute(retitle, []).unwrap();
    let note = text("SELECT summary FROM event_notes WHERE event_remote = 'standup'");
    assert_eq!(
        note, "Stand-up",
        "the trigger made again reads the rebuilt table"
    );
    conn.execute("DELETE FROM calendars WHERE id = 2", [])
        .unwrap();
    assert_eq!(events_in(&store, 2), 0, "the cascade holds");
    let next = int("INSERT INTO calendars (account_id, remote_id, name)
                    VALUES (1, 'other', 'Other') RETURNING id");
    assert_eq!(next, 3, "the deleted calendar's id is not given out again");
}

/// A calendar the store already has is written through the update. When the store refuses
/// that update, the write fails with the refusal, not with the error of an insert tried in its
/// place.
#[test]
fn a_refused_calendar_update_fails_the_write_with_its_own_error() {
    let mut store = store_with_two_accounts();
    let list = || vec![calendar("primary", "Work")];
    write_calendars(&mut store, 1, list());
    store
        .conn()
        .execute_batch(
            "CREATE TEMP TRIGGER refuse_update BEFORE UPDATE ON main.calendars
             BEGIN SELECT RAISE(ABORT, 'refused update'); END;",
        )
        .unwrap();

    let write = CalendarWrite::Calendars {
        account_id: 1,
        calendars: list(),
    };
    let error = store.calendar_write(&write, NOW).unwrap_err();

    assert!(error.to_string().contains("refused update"), "{error}");
}

/// Version-16 calendars on both accounts, with gaps in the ids: account 1's `primary` (3) and
/// account 2's `calendar` (9) have every column set, each to other values, and account 1's
/// `team` (7) has every default.
const EVERY_CALENDAR_COLUMN: &str = "
    INSERT INTO accounts (name, kind, address) VALUES ('work', 'gmail', 'w@example.com');
    INSERT INTO accounts (name, kind, address) VALUES ('home', 'm365', 'h@example.com');
    INSERT INTO calendars (id, account_id, remote_id, name, color, is_primary, can_write,
        selected, time_zone, window_start, window_end, synced_at, can_meet)
      VALUES (3, 1, 'primary', 'Work', '#336699', 1, 0, 0, 'Europe/Berlin', 100, 200, 150, 1),
             (9, 2, 'calendar', 'Home', '#993366', 0, 1, 1, 'America/New_York', 300, 400,
              350, 0);
    INSERT INTO calendars (id, account_id, remote_id, name) VALUES (7, 1, 'team', 'Team');";

/// The calendars `EVERY_CALENDAR_COLUMN` stores, as `Store::calendars` reads them.
fn every_calendar_column() -> [CalendarRow; 3] {
    let work = CalendarRow {
        id: 3,
        account_id: 1,
        remote_id: "primary".into(),
        name: "Work".into(),
        color: Some("#336699".into()),
        is_primary: true,
        can_write: false,
        can_meet: Some(true),
        selected: false,
        time_zone: Some("Europe/Berlin".into()),
        window_start: Some(100),
        window_end: Some(200),
        synced_at: Some(150),
    };
    let team = CalendarRow {
        id: 7,
        account_id: 1,
        remote_id: "team".into(),
        name: "Team".into(),
        color: None,
        is_primary: false,
        can_write: false,
        can_meet: None,
        selected: true,
        time_zone: None,
        window_start: None,
        window_end: None,
        synced_at: None,
    };
    let home = CalendarRow {
        id: 9,
        account_id: 2,
        remote_id: "calendar".into(),
        name: "Home".into(),
        color: Some("#993366".into()),
        is_primary: false,
        can_write: true,
        can_meet: Some(false),
        selected: true,
        time_zone: Some("America/New_York".into()),
        window_start: Some(300),
        window_end: Some(400),
        synced_at: Some(350),
    };
    [work, team, home]
}

/// Migration 17 copies every column of every calendar, on every account, with its id: a
/// rebuilt table that lost or changed a column would change what a calendar shows and allows.
#[test]
fn migration_seventeen_copies_every_column_of_every_accounts_calendars() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rail.db");
    let old = Store::open_at_version(&path, 16).unwrap();
    old.conn().execute_batch(EVERY_CALENDAR_COLUMN).unwrap();
    drop(old);

    let store = Store::open(&path).unwrap();

    let [work, team, home] = every_calendar_column();
    assert_eq!(store.schema_version().unwrap(), migrations::LATEST_VERSION);
    assert_eq!(store.calendars(1).unwrap(), [work, team]);
    assert_eq!(store.calendars(2).unwrap(), [home]);
}
