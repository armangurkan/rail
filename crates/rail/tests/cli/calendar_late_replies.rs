//! Answers whose replies come late, in the real binary's calendar screen (Linux, debug): a
//! relay between the screen and its daemon holds the reply to each answer until the test lets
//! it go. `y d` declines the chosen event and `a` adds a note to it while the decline's reply
//! waits; the note's notice offers `z`, and `z` then takes back the note, the newest change. The
//! decline's reply then names the decline without offering `z`, and the decline still reaches
//! the calendar. A decline, then an acceptance whose reply comes first: when the decline's reply
//! comes too, the status line names the decline without offering `z`.

use std::process::ChildStdin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use wiremock::{MockServer, ResponseTemplate};

use super::{calendar_on, calendar_utc, editor, quit, spawn_rail_with, to_the_grid};
use crate::bulk::type_keys;
use crate::calendar_read::{google, id_of, mocked};
use crate::calendar_rsvp::queue_flow::serve;
use crate::calendar_tui::{COLS, EVENT, EVENT_IN_CELL, ROWS, around_today, shows, wait_shown};
use crate::daemon::relay::{Relay, run_daemon};
use crate::pty::{Running, collect, screen, script_available, text, wait_until};
use crate::stdout_of;

const RESPOND: &str = "calendar.respond";
const NOTE_SET: &str = "calendar.note.set";
const UNDO: &str = "calendar.undo";
/// The time zone of the screen and of its daemon.
const UTC: &str = "UTC";
/// The line the editor adds to the note at each `a`.
const NOTE_LINE: &str = "Bring the slides\n";
/// What the status line says while a note save is out.
const SAVING: &str = "Saving the note…";
/// How long `SAVING` surely stays: 20 ticks of 250 ms, less the part of a tick before the first.
const SAVING_STAYS: Duration = Duration::from_secs(4);
/// How many times a save or its `z` may come too late before the run counts as too slow.
const TRIES: usize = 3;
/// How long the answer may take to reach the calendar: its grace, then the send.
const SEND_LIMIT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(100);
/// What ends each draw of the screen: the cursor hidden once the frame's cells are out.
const FRAME_END: &str = "\x1b[?25l";

/// Google Calendar reads `event` with a version tag and takes the answers written to it.
async fn answerable(server: &MockServer, event: &Value) {
    let mut read = event.clone();
    read["etag"] = json!("\"1\"");
    let taken = ResponseTemplate::new(200).set_body_json(json!({"kind": "calendar#event"}));
    serve(server, &read, taken).await;
}

/// Rail through `relay`, in a pseudo-terminal like `spawn_rail` with `visual` as the editor,
/// on the calendar's grid with the event in its cell: the child, its keys and its output.
fn on_the_grid(
    dir: &tempfile::TempDir,
    server: &MockServer,
    visual: &str,
    relay: &Relay,
) -> (Running, ChildStdin, Arc<Mutex<Vec<u8>>>) {
    let mut child = spawn_rail_with(dir, server, visual, |script| {
        script.env("RAIL_RUNTIME_DIR", relay.dir())
    });
    let mut keys = child.0.stdin.take().unwrap();
    let output = collect(child.0.stdout.take().unwrap());
    to_the_grid(&mut keys, &output);
    wait_shown("the event in its cell", &output, |rows| {
        shows(rows, EVENT_IN_CELL)
    });
    (child, keys, output)
}

/// The first complete frame in `shown` that ends after byte `from` and for which `check` holds:
/// where it ends, and its screen with all of that frame's cells. Rail hides the cursor at the
/// end of each draw, so the text up to that mark holds the whole frame, whatever came after it.
fn first_frame(
    shown: &str,
    from: usize,
    check: impl Fn(&[String]) -> bool,
) -> Option<(usize, Vec<String>)> {
    (shown.match_indices(FRAME_END))
        .filter(|(at, _)| *at >= from)
        .map(|(at, end)| (at + end.len(), screen(&shown[..at + end.len()], COLS, ROWS)))
        .find(|(_, rows)| check(rows))
}

/// The screen of the first frame after byte `from` that holds `needle`.
fn first_frame_with(shown: &str, from: usize, needle: &str) -> Option<Vec<String>> {
    first_frame(shown, from, |rows| shows(rows, needle)).map(|(_, rows)| rows)
}

/// Wait until a complete frame after byte `from` of `output` holds `check`; the first one.
fn wait_frame(
    what: &str,
    output: &Mutex<Vec<u8>>,
    from: usize,
    check: impl Fn(&[String]) -> bool,
) -> (usize, Vec<String>) {
    let mut found = None;
    wait_until(what, output, || {
        found = first_frame(&text(output), from, &check);
        found.is_some()
    });
    found.unwrap()
}

/// Whether a row offers `z` for the note just saved.
fn offers_z_for_the_note(rows: &[String]) -> bool {
    rows.iter().any(|row| {
        row.contains("z undoes")
            && (row.contains("added a note") || row.contains("saved your note"))
    })
}

/// `a` writes one line more into the chosen event's note. The relay holds the save's reply
/// until a frame shows `SAVING`, then lets it go: the next frame without `SAVING` is the screen
/// once the reply came. `None` when that frame lacks the note's `z` and came after `SAVING`
/// could have run out by itself: that run was too slow.
fn save_a_note(
    keys: &mut ChildStdin,
    output: &Arc<Mutex<Vec<u8>>>,
    relay: &Relay,
) -> Option<Vec<String>> {
    let start = output.lock().unwrap().len();
    let number = relay.requests(NOTE_SET);
    let typed = Instant::now();
    type_keys(keys, b"a");
    relay.wait_answered(NOTE_SET, number);
    let (out, _) = wait_frame("the note's save out", output, start, |rows| {
        shows(rows, SAVING)
    });
    relay.release(NOTE_SET, number);
    let (_, rows) = wait_frame("the screen after the save's reply", output, out, |rows| {
        !shows(rows, SAVING)
    });
    (typed.elapsed() < SAVING_STAYS || offers_z_for_the_note(&rows)).then_some(rows)
}

/// A note saved as `save_a_note` does, whose notice must offer `z`, and `z`. A `z` after the
/// note's grace says `Too late to undo.`: that run was too slow, and `a` and `z` come again. How
/// many saves `a` made, and how many note saves the daemon had answered before the `z` that
/// counts. The relay holds the reply to that `z`'s own save.
fn note_then_z(
    keys: &mut ChildStdin,
    output: &Arc<Mutex<Vec<u8>>>,
    relay: &Relay,
) -> (usize, usize) {
    for saves in 1..=TRIES {
        let Some(rows) = save_a_note(keys, output, relay) else {
            continue;
        };
        assert!(
            offers_z_for_the_note(&rows),
            "the note's notice offers no z, as if z would wait for the answer: {rows:#?}"
        );
        let answered = relay.answers(NOTE_SET);
        type_keys(keys, b"z");
        wait_shown("z's first words", output, |rows| {
            shows(rows, "undoing…") || shows(rows, "Too late to undo.")
        });
        if !shows(&screen(&text(output), COLS, ROWS), "Too late to undo.") {
            return (saves, answered);
        }
    }
    panic!("every save or z came too late: this run was too slow");
}

/// What `rail calendar note <id> --print` prints for `EVENT`, asked of the daemon directly.
fn printed_note(dir: &tempfile::TempDir, server: &MockServer) -> String {
    let today = Timestamp::now().to_zoned_datetime(TimeZone::UTC).date();
    let agenda = calendar_utc(dir, server, &["agenda", "--from", &today.to_string()]);
    assert!(agenda.status.success(), "{agenda:?}");
    let id = id_of(&stdout_of(&agenda), EVENT);
    let out = calendar_utc(dir, server, &["note", &id, "--print"]);
    assert!(out.status.success(), "{out:?}");
    stdout_of(&out)
}

/// After `z` took back the note: the decline's reply, let go at byte `from` of the output, asks
/// for no undo, and its notice names the decline without offering `z`: the record that `z`
/// spent is newer than the decline.
fn the_decline_goes_on(output: &Arc<Mutex<Vec<u8>>>, from: usize, relay: &Relay) {
    wait_until("the decline's reply on the screen", output, || {
        first_frame_with(&text(output), from, "declined").is_some() || relay.requests(UNDO) > 0
    });
    assert_eq!(
        relay.requests(UNDO),
        0,
        "z took back the note and asked to take the answer back too"
    );
    let rows = first_frame_with(&text(output), from, "declined").unwrap();
    let notice = rows.iter().find(|row| row.contains("declined")).unwrap();
    assert!(
        !notice.contains("z undoes"),
        "the decline's late reply offers z, as if it took the place of the note: {notice:?}"
    );
}

/// Wait until Google Calendar was asked to write `answer` to the planning event.
async fn answer_reaches_the_calendar(server: &MockServer, answer: &str) {
    let deadline = Instant::now() + SEND_LIMIT;
    let word = format!("\"{answer}\"");
    loop {
        let requests = server.received_requests().await.unwrap_or_default();
        let written = requests.iter().any(|request| {
            request.method.as_str() == "PATCH"
                && request.url.path().ends_with("/events/planning")
                && String::from_utf8_lossy(&request.body).contains(&word)
        });
        if written {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the answer {answer} never reached the calendar"
        );
        std::thread::sleep(POLL);
    }
}

/// `y d` declines the chosen event and its reply waits in the relay; `a` adds a note to the
/// event, and its notice offers `z`; `z` comes while it does, and only then the decline's
/// reply. `z` took back the note, the newest change, and not the decline, which reaches the
/// calendar once its grace is over.
#[tokio::test]
async fn z_takes_back_a_note_saved_while_an_answer_waits_and_the_answer_still_goes() {
    if !script_available() {
        eprintln!("skipping: util-linux `script` is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let _stops = calendar_on(&dir);
    let server = google(vec![around_today()]).await;
    answerable(&server, &around_today()).await;
    let _daemon = run_daemon(&dir, |cmd| mocked(cmd, &server, UTC));
    let relay = Relay::start(&dir, &[RESPOND, NOTE_SET]);
    let visual = editor(&dir, "printf 'Bring the slides\\n' >> \"$1\"\n");
    let (mut child, mut keys, output) = on_the_grid(&dir, &server, &visual, &relay);
    type_keys(&mut keys, b"Jy");
    wait_shown("the answer box", &output, |rows| shows(rows, "a accept"));
    type_keys(&mut keys, b"d");
    relay.wait_answered(RESPOND, 0);

    let (saves, answered) = note_then_z(&mut keys, &output, &relay);
    let from = output.lock().unwrap().len();
    relay.release(RESPOND, 0);
    relay.wait_for("the change z made", || {
        relay.answers(NOTE_SET) > answered || relay.answers(UNDO) > 0
    });

    let note = printed_note(&dir, &server);
    assert!(
        !note.contains(&NOTE_LINE.repeat(saves)),
        "z left the newest note in place ({note:?}) and asked {} time(s) to take the answer back",
        relay.requests(UNDO)
    );
    the_decline_goes_on(&output, from, &relay);
    // The reply to `z`'s own save, request `saves` after the saves `a` made.
    relay.release(NOTE_SET, saves);
    answer_reaches_the_calendar(&server, "declined").await;
    quit(&mut child, &mut keys, &output);
}

/// `y d` declines the chosen event and `y a` accepts it while the decline's reply waits in the
/// relay; the acceptance's reply comes first, with the notice that offers `z` for it, and then
/// the decline's. In the first frame that names the decline, the status line names it alone:
/// `z` would take back the acceptance, so the notice offers no `z` for the decline.
#[tokio::test]
async fn a_decline_whose_reply_comes_after_a_newer_acceptance_offers_no_z() {
    if !script_available() {
        eprintln!("skipping: util-linux `script` is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let _stops = calendar_on(&dir);
    let mut event = around_today();
    event["attendees"][0]["responseStatus"] = json!("needsAction");
    let server = google(vec![event.clone()]).await;
    answerable(&server, &event).await;
    let _daemon = run_daemon(&dir, |cmd| mocked(cmd, &server, UTC));
    let relay = Relay::start(&dir, &[RESPOND]);
    let (mut child, mut keys, output) = on_the_grid(&dir, &server, "true", &relay);
    type_keys(&mut keys, b"J");
    for (number, answer) in [(0, b"d"), (1, b"a")] {
        type_keys(&mut keys, b"y");
        wait_shown("the answer box", &output, |rows| shows(rows, "a accept"));
        type_keys(&mut keys, answer);
        wait_shown("the box closed", &output, |rows| !shows(rows, "a accept"));
        relay.wait_answered(RESPOND, number);
    }

    relay.release(RESPOND, 1);
    wait_shown("the acceptance's notice", &output, |rows| {
        shows(rows, "accepted · z undoes")
    });
    let from = output.lock().unwrap().len();
    relay.release(RESPOND, 0);
    let seen = output.clone();
    wait_until("the decline's notice", &output, move || {
        first_frame_with(&text(&seen), from, "declined").is_some()
    });

    let rows = first_frame_with(&text(&output), from, "declined").unwrap();
    let notice = rows.iter().find(|row| row.contains("declined")).unwrap();
    assert!(
        !notice.contains("z undoes"),
        "the status line offers z for the decline, and z takes back the acceptance: {notice:?}"
    );
    // The notice is the status line's left part; the accounts' state stands on its right.
    assert_eq!(notice.split("  ").next(), Some("declined"), "{rows:#?}");
    quit(&mut child, &mut keys, &output);
}
