//! A new event saved again while it waits to be sent, in the real binary in a pseudo-terminal,
//! with `terminal`'s helpers and the mocked Google Calendar of `calendar_read`. `n` adds "Lunch";
//! within its grace `J` and `e` open it again, the editor names it "Brunch" and `y` saves it in
//! the waiting one's place. The queue still holds one change, so no count moves, yet the grid
//! shows "Brunch" while it waits: `rail calendar queue` lists it as queued and the calendar has
//! got no `POST`. `J`, `x` and `y` then take it back by its new name, and the calendar never gets
//! a `POST`.
//!
//! The grace is ten seconds. A run whose second save is answered too late in it to judge the
//! grid, whose queue is read only after its event could be sent though the grid showed the new
//! title before, whose event is sent before `x` takes it back, or in which a calendar pass ran
//! while the grid was judged, is done again, in a new directory; after `TRIES` such runs the test
//! fails as too slow.

use std::time::{Duration, Instant};

use rail_core::ops::UNDO_GRACE;
use wiremock::{MockServer, Request};

use super::super::bulk::type_keys;
use super::super::calendar_read::{CALENDAR, calendar, google};
use super::super::calendar_tui::{COLS, ROWS, shows, wait_shown};
use super::super::pty::{LIMIT, screen, script_available, text};
use super::super::{StopsDaemon, stdout_of};
use super::terminal::{OnCalendar, on_calendar, press_n_until_the_box, quit};

/// An editor that names the new event "Lunch", then on its next run "Brunch".
const LUNCH_THEN_BRUNCH: &str = r#"if [ -e "$0.ran" ]; then
    sed -i 's/^Title:.*/Title: Brunch/' "$1"
else
    sed -i 's/^Title:.*/Title: Lunch/' "$1" && : > "$0.ran"
fi
"#;
/// The new event's first title, and the title the second save gives it.
const OLD: &str = "Lunch";
const NEW: &str = "Brunch";
/// The notice of the second save.
const SAVED_AGAIN: &str = "saved the new event \"Brunch\" again";
/// What `x` and `y` say when they took the event back, and when it was being sent already.
const REMOVED: &str = "removed the new event \"Brunch\"";
const TOO_LATE: &str = "Too late: Rail is adding this event now.";
/// Runs too slow to judge, after which the test fails.
const TRIES: usize = 3;
/// The grace counts whole seconds, so an event may be sent up to this much before it ends.
const GRACE_ROUNDING: Duration = Duration::from_secs(1);
/// The least time a judged run leaves the grid to show the new title: from the second save's
/// notice to the earliest moment its event can be sent.
const READ_TIME: Duration = Duration::from_secs(3);
/// How long past the grace the event could still reach the calendar, and how often the screen
/// and the calendar's requests are looked at.
const AFTER_GRACE: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(50);

/// What a run that could be judged saw.
struct Seen {
    rail: OnCalendar,
    /// When `y` sent the second save: its event may be sent once the grace has passed.
    saved_at: Instant,
    /// The grid showed `NEW` while the event still waited to be sent.
    shown_while_waiting: bool,
    /// The screen when that was judged.
    rows: Vec<String>,
    /// The notice `x` and `y` ended with, when they were reached.
    taken_back: Option<String>,
}

/// One run: judged, or to be done again for the reason given.
enum Run {
    Judged(Seen),
    Again(String),
}

/// The screen as a `COLS` x `ROWS` terminal shows it.
fn rows_of(rail: &OnCalendar) -> Vec<String> {
    screen(&text(&rail.output), COLS, ROWS)
}

/// A month cell shows `title`: a row of the grid's seven days holds it.
fn in_a_cell(rows: &[String], title: &str) -> bool {
    let grid_row = |row: &&String| row.matches('│').count() >= 6 && !row.contains("Title:");
    rows.iter().filter(grid_row).any(|row| row.contains(title))
}

/// A request to add a new event to the calendar.
fn is_post(request: &Request) -> bool {
    let events = format!("/calendar/v3/calendars/{CALENDAR}/events");
    request.method.as_str() == "POST" && request.url.path() == events
}

/// How many new events the calendar was asked to add.
async fn posts(server: &MockServer) -> usize {
    let got = server.received_requests().await.unwrap_or_default();
    got.iter().filter(|request| is_post(request)).count()
}

/// How many reads of the calendar list or of the events, as a pass makes, the calendar got
/// before its first `POST`; what the daemon does after it was sent is not counted.
async fn pass_reads(server: &MockServer) -> usize {
    let events = format!("/calendar/v3/calendars/{CALENDAR}/events");
    let read = |r: &Request| {
        let path = r.url.path();
        r.method.as_str() == "GET"
            && (path == "/calendar/v3/users/me/calendarList" || path == events)
    };
    let got = server.received_requests().await.unwrap_or_default();
    let before = got.iter().take_while(|request| !is_post(request));
    before.filter(|request| read(request)).count()
}

/// `rail calendar queue` lists `NEW` as queued, and after that the calendar has got no `POST`:
/// the event still waits to be sent.
async fn still_waits(dir: &tempfile::TempDir, server: &MockServer) -> bool {
    let listed = stdout_of(&calendar(dir, server, &["queue"]));
    let queued = (listed.lines()).any(|line| line.contains(NEW) && line.contains("  queued"));
    queued && posts(server).await == 0
}

/// The screen until `done` holds for it, or until the calendar got a `POST`: whether `done`
/// held first.
async fn before_a_post(
    rail: &OnCalendar,
    server: &MockServer,
    what: &str,
    done: impl Fn(&[String]) -> bool,
) -> bool {
    let deadline = Instant::now() + LIMIT;
    loop {
        let rows = rows_of(rail);
        if done(&rows) {
            return true;
        }
        if posts(server).await > 0 {
            return false;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}: {rows:#?}"
        );
        tokio::time::sleep(POLL).await;
    }
}

/// The screen after the second save, until the grid shows `NEW` or the calendar got a `POST`,
/// and at most until the grace and `AFTER_GRACE` have passed since `saved_at`: whether the grid
/// showed it while the event still waited, and the screen then. When it did not, the screen is
/// the last one read before the `POST` was seen. `None` when the grid showed `NEW` before the
/// event could be sent, but `still_waits` said no only after that moment: then the event may
/// have been sent while it was asked, and the run cannot be judged.
async fn watch_the_grid(
    dir: &tempfile::TempDir,
    server: &MockServer,
    rail: &OnCalendar,
    saved_at: Instant,
) -> Option<(bool, Vec<String>)> {
    let deadline = saved_at + UNDO_GRACE + AFTER_GRACE;
    let sendable = saved_at + UNDO_GRACE - GRACE_ROUNDING;
    let mut before = Vec::new();
    loop {
        let rows = rows_of(rail);
        if in_a_cell(&rows, NEW) {
            let seen_at = Instant::now();
            let waits = still_waits(dir, server).await;
            let late = !waits && seen_at < sendable && Instant::now() >= sendable;
            return (!late).then_some((waits, rows));
        }
        if posts(server).await > 0 || Instant::now() > deadline {
            return Some((false, if before.is_empty() { rows } else { before }));
        }
        before = rows;
        tokio::time::sleep(POLL).await;
    }
}

/// `J`, `x` and `y` on the day's event: the notice they end with, or `None` when Rail was
/// adding the event already and it no longer waits.
async fn take_back(
    dir: &tempfile::TempDir,
    server: &MockServer,
    rail: &mut OnCalendar,
) -> Option<String> {
    let late = |rows: &[String]| shows(rows, TOO_LATE);
    type_keys(&mut rail.keys, b"Jx");
    wait_shown("the new event's box", &rail.output, move |rows| {
        shows(rows, "Remove the new event") || late(rows)
    });
    if !late(&rows_of(rail)) {
        type_keys(&mut rail.keys, b"y");
    }
    wait_shown("the answer to the removal", &rail.output, move |rows| {
        shows(rows, "removed the new event") || late(rows)
    });
    let rows = rows_of(rail);
    let said = |row: &&String| row.contains("removed the new event") || row.contains(TOO_LATE);
    let notice = rows.iter().find(said).cloned().unwrap_or_default();
    if notice.contains(TOO_LATE) && !still_waits(dir, server).await {
        return None;
    }
    Some(notice)
}

/// `n` adds "Lunch", then `J` and `e` open it again and the editor names it "Brunch": the
/// review box shows it. `Err` says why not: Lunch was sent before it was opened again.
async fn open_again(rail: &mut OnCalendar, server: &MockServer) -> Result<(), String> {
    wait_shown("the grid's hints", &rail.output, |rows| {
        shows(rows, "n new")
    });
    press_n_until_the_box(&mut rail.keys, &rail.output);
    type_keys(&mut rail.keys, b"y");
    wait_shown("the new event in its cell", &rail.output, |rows| {
        in_a_cell(rows, OLD)
    });
    type_keys(&mut rail.keys, b"Je");
    let review = |rows: &[String]| shows(rows, "Title: Brunch") && shows(rows, "y save");
    if before_a_post(rail, server, "the second review", review).await {
        return Ok(());
    }
    Err("Lunch was sent before it was opened again".into())
}

/// `open_again`, then `y` saves "Brunch" in the waiting one's place; then the grid is watched,
/// and `x` and `y` take the event back when the grid showed it in time.
async fn one_run(dir: &tempfile::TempDir, server: &MockServer) -> Run {
    let mut rail = on_calendar(dir, server, LUNCH_THEN_BRUNCH);
    if let Err(why) = open_again(&mut rail, server).await {
        return Run::Again(why);
    }
    let reads = pass_reads(server).await;
    let saved_at = Instant::now();
    type_keys(&mut rail.keys, b"y");
    let saved = |rows: &[String]| shows(rows, SAVED_AGAIN);
    if !before_a_post(&rail, server, "the second save's notice", saved).await {
        return Run::Again("Lunch was sent before Brunch took its place".into());
    }
    let answered_at = Instant::now();
    let Some((shown_while_waiting, rows)) = watch_the_grid(dir, server, &rail, saved_at).await
    else {
        return Run::Again("the queue was read only after Brunch could be sent".into());
    };
    if pass_reads(server).await != reads {
        return Run::Again("a calendar pass ran while the grid was judged".into());
    }
    let left = (saved_at + UNDO_GRACE - GRACE_ROUNDING).saturating_duration_since(answered_at);
    if !shown_while_waiting && left < READ_TIME {
        return Run::Again(format!(
            "the second save was answered {left:?} before its send"
        ));
    }
    let mut seen = Seen {
        rail,
        saved_at,
        shown_while_waiting,
        rows,
        taken_back: None,
    };
    if shown_while_waiting {
        seen.taken_back = take_back(dir, server, &mut seen.rail).await;
        if seen.taken_back.is_none() {
            return Run::Again("Brunch was sent before x took it back".into());
        }
    }
    Run::Judged(seen)
}

/// The grid shows the new title while the event still waits, though no count moved; `x` then
/// takes back the event by that title, and the calendar is never asked to add it.
#[tokio::test]
async fn a_waiting_new_event_saved_again_shows_its_new_title_while_it_waits_and_x_takes_it_back() {
    if !script_available() {
        eprintln!("skipping: util-linux `script` is not installed");
        return;
    }
    let mut slow = Vec::new();
    for _ in 0..TRIES {
        let dir = tempfile::tempdir().unwrap();
        let _daemon = StopsDaemon(&dir);
        let server = google(Vec::new()).await;
        match one_run(&dir, &server).await {
            Run::Again(why) => slow.push(why),
            Run::Judged(seen) => return judged(&dir, &server, seen).await,
        }
    }
    panic!("this run was too slow: {slow:?}");
}

/// The checks of a judged run.
async fn judged(dir: &tempfile::TempDir, server: &MockServer, seen: Seen) {
    assert!(
        seen.shown_while_waiting,
        "\"Brunch\" waited in Lunch's place, and the grid did not show it: {:#?}",
        seen.rows
    );
    let notice = seen.taken_back.unwrap_or_default();
    assert!(notice.contains(REMOVED), "{notice}");
    while seen.saved_at.elapsed() < UNDO_GRACE + AFTER_GRACE {
        assert_eq!(
            posts(server).await,
            0,
            "the calendar was asked to add the event"
        );
        tokio::time::sleep(POLL).await;
    }
    let listed = calendar(dir, server, &["queue"]);
    assert!(
        listed.status.success() && listed.stdout.is_empty(),
        "{listed:?}"
    );
    quit(seen.rail);
}
