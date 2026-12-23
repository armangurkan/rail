//! Turning one of two calendars off while the real binary's calendar screen shows both, in a
//! pseudo-terminal wide enough for the details beside the grid. Work and home each have an
//! event on today, each account told apart by its token at the mocked Google Calendar. With
//! work's event chosen, `:calendar-off work` and `y` in the screen, or `rail calendar disable
//! work` in another terminal, take work's event off the grid, the day's list and the details
//! with no other key, and home's event stays. Every calendar pass that starts once Rail is up
//! is held at the mock, so no pass that ends can be what draws the grid again.

use std::process::{ChildStdin, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use serde_json::{Value, json};
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::super::bulk::type_keys;
use super::super::calendar_read::{own_calendar, rail_at};
use super::super::calendar_tui::{THREAD, shows, spawn_sized, wait_shown_at};
use super::super::pty::{LIMIT, Running, collect, screen, script_available, text};
use super::super::sync::{access_token, gmail, store_tokens, store_tokens_for};
use super::super::{StopsDaemon, WORK_FILE_BACKEND, bounded, write_config};
use super::{HOME, HOME_ADDRESS, both_synced, quit};

/// A terminal wide enough for the inspector beside the grid: over the default split threshold
/// of 140 columns.
const WIDE: (usize, usize) = (150, 40);
/// Work's address, whose tokens `store_tokens` stores.
const WORK_ADDRESS: &str = "me@example.com";
/// Each account's event: a word short enough for a month cell.
const WORK_EVENT: &str = "Offsite";
const HOME_EVENT: &str = "Recital";
/// The details' calendar line for work's event.
const WORK_DETAILS: &str = "Calendar: Team (work)";
/// The path of a calendar list at Google.
const LIST: &str = "/calendar/v3/users/me/calendarList";
/// How long the mock holds a calendar request: longer than Rail waits for an answer.
const HELD: Duration = Duration::from_secs(300);
/// Rail gives up on a request after two minutes, which ends the pass it held. The screen is
/// judged only while every held request is younger than this.
const HELD_SAFE: Duration = Duration::from_secs(100);
const POLL: Duration = Duration::from_millis(50);
/// What the pseudo-terminal showed.
type Drawn = Arc<Mutex<Vec<u8>>>;

/// The account's all-day event `summary`, from `days_before` days before today to tomorrow in
/// UTC, the zone Rail runs in here, so still on the cursor's day if the test crosses midnight.
/// The day's list puts the event that starts first first.
fn all_day(id: &str, summary: &str, days_before: i64) -> Value {
    let today = Timestamp::now().to_zoned_datetime(TimeZone::UTC).date();
    json!({
        "kind": "calendar#event", "id": id, "status": "confirmed", "summary": summary,
        "start": {"date": today.checked_sub(days_before.days()).unwrap().to_string()},
        "end": {"date": today.checked_add(2.days()).unwrap().to_string()},
    })
}

/// How many calendar lists the account at `address` has asked Google for.
async fn lists_asked(server: &MockServer, address: &str) -> usize {
    let bearer = format!("Bearer {}", access_token(address));
    let requests = server.received_requests().await.unwrap_or_default();
    let theirs = |r: &&wiremock::Request| {
        let token = r.headers.get("authorization");
        r.url.path() == LIST && token.is_some_and(|v| v.as_bytes() == bearer.as_bytes())
    };
    requests.iter().filter(theirs).count()
}

/// Work's and home's calendars on, each with its event, and both accounts' first passes in;
/// then Google holds every calendar request from now on. The mocked Google, and each account's
/// address with the calendar lists it had asked for by then.
async fn both_on_then_held(dir: &tempfile::TempDir) -> (MockServer, [(&'static str, usize); 2]) {
    write_config(dir, &format!("{WORK_FILE_BACKEND}calendar = true\n{HOME}"));
    store_tokens(dir);
    store_tokens_for(dir, HOME_ADDRESS);
    let server = gmail().await;
    let offsite = all_day("offsite", WORK_EVENT, 2);
    own_calendar(&server, WORK_ADDRESS, ("team", "Team"), vec![offsite]).await;
    let recital = all_day("recital", HOME_EVENT, 1);
    own_calendar(&server, HOME_ADDRESS, ("family", "Family"), vec![recital]).await;
    both_synced(dir, &server);
    let asked = [
        (WORK_ADDRESS, lists_asked(&server, WORK_ADDRESS).await),
        (HOME_ADDRESS, lists_asked(&server, HOME_ADDRESS).await),
    ];
    Mock::given(method("GET"))
        .and(path_regex("^/calendar/v3/"))
        .respond_with(ResponseTemplate::new(200).set_delay(HELD))
        .with_priority(1)
        .mount(&server)
        .await;
    (server, asked)
}

/// Waits until each account in `asked` has asked for one calendar list more than it had: its
/// calendar task is then in a pass the mock holds, and each pass it began before has ended, as
/// the task runs one pass at a time.
async fn passes_held(server: &MockServer, asked: &[(&str, usize)]) {
    let deadline = Instant::now() + LIMIT;
    loop {
        let mut held = true;
        for (address, before) in asked {
            held &= lists_asked(server, address).await > *before;
        }
        if held {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "no calendar pass started once Rail was up"
        );
        tokio::time::sleep(POLL).await;
    }
}

/// Work's event is nowhere on the screen, neither on the grid nor in the day's list or the
/// details, and home's is.
fn only_homes(rows: &[String]) -> bool {
    !shows(rows, WORK_EVENT) && !shows(rows, WORK_DETAILS) && shows(rows, HOME_EVENT)
}

/// The screen once `done` holds for it, or as it is when `LIMIT` has passed.
fn shown_once(output: &Drawn, done: impl Fn(&[String]) -> bool) -> Vec<String> {
    let deadline = Instant::now() + LIMIT;
    loop {
        let rows = screen(&text(output), WIDE.0, WIDE.1);
        if done(&rows) || Instant::now() >= deadline {
            return rows;
        }
        std::thread::sleep(POLL);
    }
}

/// Rail at `WIDE` in `dir`, both calendars on and synced, each pass that began once Rail was up
/// held at the mock, and work's event chosen with `J`, its details beside the grid. The mock,
/// Rail's process, its keys, what it drew, and when it started.
async fn works_event_chosen(
    dir: &tempfile::TempDir,
) -> (MockServer, Running, ChildStdin, Drawn, Instant) {
    let (server, asked) = both_on_then_held(dir).await;
    let started = Instant::now();
    let mut child = spawn_sized(dir, &server, WIDE);
    let mut keys = child.0.stdin.take().unwrap();
    let output = collect(child.0.stdout.take().unwrap());
    wait_shown_at("the inbox", &output, WIDE, |rows| shows(rows, THREAD));
    type_keys(&mut keys, b"C");
    wait_shown_at("both events", &output, WIDE, |rows| {
        shows(rows, WORK_EVENT) && shows(rows, HOME_EVENT)
    });
    passes_held(&server, &asked).await;
    type_keys(&mut keys, b"J");
    wait_shown_at("work's event chosen", &output, WIDE, |rows| {
        shows(rows, WORK_DETAILS)
    });
    (server, child, keys, output, started)
}

/// Once work's calendar is off, with no key since: work's event leaves the screen and home's
/// stays. The screen is judged only while every pass held since Rail `started` is still held.
fn only_homes_left(output: &Drawn, started: Instant) {
    let rows = shown_once(output, only_homes);
    let since_start = started.elapsed();
    assert!(
        only_homes(&rows),
        "work's calendar is off, yet its event is still drawn:\n{}",
        rows.join("\n")
    );
    assert!(
        since_start < HELD_SAFE,
        "too slow to tell: a held pass may have ended {since_start:?} after Rail started"
    );
}

/// `J` chooses work's event, whose details show beside the grid. `:calendar-off work` asks, and
/// `y` turns work's calendar off: with no other key, work's event leaves the grid, the day's
/// list and the details, and home's event stays. No calendar pass ends meanwhile: the one that
/// Rail's start began for each account is held at the mock.
#[tokio::test]
async fn turning_one_of_two_calendars_off_takes_its_chosen_event_off_the_screen_at_once() {
    if !script_available() {
        eprintln!("skipping: util-linux `script` is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let _daemon = StopsDaemon(&dir);
    let (_server, mut child, mut keys, output, started) = works_event_chosen(&dir).await;
    type_keys(&mut keys, b":calendar-off work\r");
    wait_shown_at("the question", &output, WIDE, |rows| {
        shows(rows, "Turn the calendar off for work?")
    });
    type_keys(&mut keys, b"y");
    wait_shown_at("the answer", &output, WIDE, |rows| {
        shows(rows, "Calendar off for work.")
    });

    only_homes_left(&output, started);
    quit(&mut child, &mut keys, &output);
}

/// As above, with work's calendar turned off by `rail calendar disable work` in another
/// terminal: the screen gets no answer of its own, only the statuses without work's calendar.
/// With no key, work's event leaves the grid, the day's list and the details, and home's stays.
#[tokio::test]
async fn turning_one_of_two_calendars_off_from_the_command_line_takes_its_event_off_the_screen() {
    if !script_available() {
        eprintln!("skipping: util-linux `script` is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let _daemon = StopsDaemon(&dir);
    let (server, mut child, mut keys, output, started) = works_event_chosen(&dir).await;
    let disable = ["calendar", "disable", "work"];
    let out = bounded(rail_at(&dir, &server).args(disable).stdin(Stdio::null()));
    assert!(out.status.success(), "{out:?}");

    only_homes_left(&output, started);
    quit(&mut child, &mut keys, &output);
}
