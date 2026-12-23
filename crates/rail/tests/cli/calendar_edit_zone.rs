//! A new event queued in one time zone and opened again in another. The test starts Rail's
//! daemon in UTC before any command, and it stays up, so no later command starts one in its own
//! zone. In Los Angeles, `rail calendar new --file -` queues "Standup" on 2027-01-20 from 09:00
//! to 10:00, which is 17:00 to 18:00 UTC. Google refuses every new event, so it waits as failed,
//! which Rail opens again at any speed. In New York, `rail calendar edit --change` or `e` in the
//! calendar screen's `:errors` opens it, the editor changes only the title, and a yes queues it
//! again: Google gets the new title at 17:00 to 18:00 UTC still.

use std::process::{ChildStdin, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use rail_core::ops::UNDO_GRACE;
use serde_json::Value;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::super::super::bulk::type_keys;
use super::super::super::calendar_invite::queued_until;
use super::super::super::calendar_read::{CALENDAR, google, rail_at};
use super::super::super::calendar_tui::{COLS, ROWS, THREAD, shows, wait_shown};
use super::super::super::pty::{
    LIMIT, Running, collect, screen, script_available, text, wait_for_exit,
};
use super::super::super::sync::store_tokens;
use super::super::super::{StopsDaemon, WORK_FILE_BACKEND, stdout_of, write_config};
use super::super::from_a_file::new_from;
use super::super::terminal::{press_until_read, spawn_in};
use super::gone::synced_id;
use super::{InTerminal, SCRIPT};

/// The zone the event is opened again in; `new_from` queues it in Los Angeles.
const OPENED_IN: &str = "America/New_York";
/// The event as Los Angeles writes it: 17:00 to 18:00 UTC.
const STANDUP: &str = "Title: Standup\nStart: 2027-01-20 09:00\nEnd: 2027-01-20 10:00\n";
const STARTS: &str = "2027-01-20T17:00:00Z";
const ENDS: &str = "2027-01-20T18:00:00Z";
/// The title the editor gives it, and the editor: it rewrites the `Title:` line alone.
const RETITLED: &str = "Standup moved";
const RETITLES: &str = "sed -i 's/^Title:.*/Title: Standup moved/' \"$1\"\n";
/// How long the daemon waits idle before it exits: longer than any test here.
const DAEMON_IDLE_SECS: &str = "600";
/// How long a queued event may take to reach Google once it is due, under load.
const AFTER_DUE: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(100);
/// The pause before `:errors` is opened again while the screen still reads the failed changes.
const PAUSE: Duration = Duration::from_millis(500);

/// Rail's daemon for `dir` against `server`, started in UTC before any command, once its
/// socket is bound.
fn daemon_in_utc(dir: &tempfile::TempDir, server: &MockServer) -> Running {
    let mut daemon = rail_at(dir, server);
    daemon
        .env("TZ", "UTC")
        .env("RAIL_TEST_IDLE_SECS", DAEMON_IDLE_SECS)
        .args(["daemon", "run"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let running = Running(daemon.spawn().unwrap());
    let socket = dir.path().join("run").join("rail.sock");
    let deadline = Instant::now() + LIMIT;
    while !socket.exists() {
        assert!(
            Instant::now() < deadline,
            "the daemon never bound its socket"
        );
        std::thread::sleep(POLL);
    }
    running
}

/// The body of the first new event titled `title` that Google got, looked for until the grace
/// and `AFTER_DUE` have passed.
async fn posted(server: &MockServer, title: &str) -> Value {
    let events = format!("/calendar/v3/calendars/{CALENDAR}/events");
    let deadline = Instant::now() + UNDO_GRACE + AFTER_DUE;
    loop {
        let requests = server.received_requests().await.unwrap_or_default();
        let added = (requests.iter())
            .filter(|r| r.method.as_str() == "POST" && r.url.path() == events)
            .filter_map(|r| serde_json::from_slice::<Value>(&r.body).ok());
        if let Some(body) = added.into_iter().find(|body| body["summary"] == title) {
            return body;
        }
        assert!(Instant::now() < deadline, "Google never got {title:?}");
        tokio::time::sleep(POLL).await;
    }
}

/// The instants of the `start` and the `end` a body sent to Google names, and the two this
/// test's event has: 17:00 and 18:00 UTC.
fn times(body: &Value) -> [(Timestamp, Timestamp); 2] {
    let at = |field: &str| -> Timestamp {
        let local = body[field]["dateTime"].as_str();
        let local = local.unwrap_or_else(|| panic!("no {field} time: {body}"));
        local
            .parse()
            .unwrap_or_else(|_| panic!("{field} is no instant: {body}"))
    };
    let expected = (STARTS.parse().unwrap(), ENDS.parse().unwrap());
    [(at("start"), at("end")), expected]
}

/// Work's calendar on, Google's one calendar refusing every new event, the daemon started in UTC
/// and the calendar synced; then `new --file -` in Los Angeles queues "Standup" at 17:00 UTC,
/// and Google refuses it. The mock, the daemon and the change's row (`r<id>`), once failed.
async fn failed_standup(dir: &tempfile::TempDir) -> (MockServer, Running, String) {
    let server = google(Vec::new()).await;
    Mock::given(method("POST"))
        .and(path(format!("/calendar/v3/calendars/{CALENDAR}/events")))
        .respond_with(ResponseTemplate::new(400))
        .mount(&server)
        .await;
    write_config(dir, &format!("{WORK_FILE_BACKEND}calendar = true\n"));
    store_tokens(dir);
    let daemon = daemon_in_utc(dir, &server);
    synced_id(dir, &server, "work");
    let out = new_from(dir, &server, &[], STANDUP);
    assert!(out.status.success(), "{out:?}");
    let added = stdout_of(&out);
    let row = (added.split_once("Queued as ")).and_then(|(_, rest)| rest.split_once(':'));
    let row = row.map_or_else(|| panic!("no row in {added:?}"), |(row, _)| row.to_string());
    queued_until(dir, &server, row.trim_start_matches('r'), "failed");
    let [first, expected] = times(&posted(&server, "Standup").await);
    assert_eq!(first, expected, "Los Angeles queued other times");
    (server, daemon, row)
}

/// `edit --change` in New York on the new event queued in Los Angeles: the editor changes only
/// the title and `y` saves it in the queued one's place. Rail says so and exits 0, and Google
/// gets the new title at the start and end the event had, 17:00 and 18:00 UTC.
#[tokio::test]
async fn edit_change_in_another_zone_keeps_a_new_events_times_when_only_its_title_changes() {
    if !script_available() {
        eprintln!("skipping: util-linux `script` is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (server, _utc, row) = failed_standup(&dir).await;
    let _daemon = StopsDaemon(&dir);

    let args = ["edit", "--change", row.as_str()];
    let mut edit = InTerminal::in_zone(&dir, &server, OPENED_IN, (SCRIPT, RETITLES), &args, "");
    edit.wait_for("Save? [y/N] ");
    edit.answer(b"y\r");
    edit.wait_for(&format!(
        "Saved the new event \"{RETITLED}\" again (replaces {row})."
    ));
    let (code, printed) = edit.ended();

    assert_eq!(code, Some(0), "{printed:?}");
    let sent = posted(&server, RETITLED).await;
    let [(start, end), (starts, ends)] = times(&sent);
    assert_eq!(
        start, starts,
        "the start moved in New York: Google got {sent}"
    );
    assert_eq!(end, ends, "the end moved in New York: Google got {sent}");
}

/// `:errors` until it lists the failed new event with `e`: while the screen still reads the
/// failed changes it lists none, and `q` closes it for another try after a pause, until `LIMIT`.
fn errors_until_editable(keys: &mut ChildStdin, output: &Arc<Mutex<Vec<u8>>>) {
    let deadline = Instant::now() + LIMIT;
    while Instant::now() < deadline {
        type_keys(keys, b":errors\r");
        wait_shown("the errors box", output, |rows| {
            shows(rows, "Recent errors")
                && (shows(rows, "e edits") || shows(rows, "No errors this session."))
        });
        if shows(&screen(&text(output), COLS, ROWS), "e edits") {
            return;
        }
        type_keys(keys, b"q");
        wait_shown("the errors box closed", output, |rows| {
            !shows(rows, "Recent errors")
        });
        std::thread::sleep(PAUSE);
    }
    panic!("`:errors` never offered e: {}", text(output));
}

/// The calendar screen in New York on the new event queued in Los Angeles: `:errors` lists it
/// with `e`, which opens it again; the editor changes only the title and `y` in the review box
/// saves it in the queued one's place. After the grace Google gets the new title at the start
/// and end the event had, 17:00 and 18:00 UTC.
#[tokio::test]
async fn e_in_errors_in_another_zone_keeps_a_new_events_times_when_only_its_title_changes() {
    if !script_available() {
        eprintln!("skipping: util-linux `script` is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (server, _utc, _row) = failed_standup(&dir).await;
    let _daemon = StopsDaemon(&dir);
    let editor = dir.path().join("screen-editor.sh");
    std::fs::write(&editor, RETITLES).unwrap();

    let mut child = spawn_in(&dir, &server, &editor, OPENED_IN);
    let mut keys = child.0.stdin.take().unwrap();
    let output = collect(child.0.stdout.take().unwrap());
    wait_shown("the inbox", &output, |rows| shows(rows, THREAD));
    type_keys(&mut keys, b"C");
    // The grid's hints name `n` once a calendar has synced.
    wait_shown("the grid's hints", &output, |rows| shows(rows, "n new"));
    // `e` before the calendars are read only says so: `:errors` and `e` again once it is gone.
    let press = || {
        errors_until_editable(&mut keys, &output);
        type_keys(&mut keys, b"e");
    };
    let title = format!("Title: {RETITLED}");
    let review = |rows: &[String]| shows(rows, &title) && shows(rows, "y save");
    let opened = press_until_read(&output, "the review box", press, review);
    assert!(opened, "the review box never opened: {}", text(&output));
    type_keys(&mut keys, b"y");
    wait_shown("the event saved again", &output, |rows| {
        shows(rows, &format!("saved the new event \"{RETITLED}\" again"))
    });

    let sent = posted(&server, RETITLED).await;
    let [(start, end), (starts, ends)] = times(&sent);
    assert_eq!(
        start, starts,
        "the start moved in New York: Google got {sent}"
    );
    assert_eq!(end, ends, "the end moved in New York: Google got {sent}");
    type_keys(&mut keys, b"q");
    let status = wait_for_exit(&mut child, &output);
    assert!(status.success(), "{:?}", text(&output));
}
