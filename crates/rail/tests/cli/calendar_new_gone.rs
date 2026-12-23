//! A new event's editor open, in a pseudo-terminal, while the calendar it opened for leaves the
//! store: `rail calendar new`, or `n` in the calendar screen. Work has the one calendar that takes
//! events and home has none yet, each account told apart by its token at the mocked Google
//! Calendar. While the editor is open, work's calendar is turned off, and a sync pass stores
//! home's first calendar. The editor then saves and `y` answers the review: the daemon refuses
//! the save as not found. The command line's `n` gives up and Rail exits 1; the screen says why
//! in the box. Nothing is queued for either account, and Google gets no new event.

use std::path::Path;
use std::process::{ChildStdin, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::super::super::bulk::type_keys;
use super::super::super::calendar_notes_tui::{HOME, HOME_ADDRESS};
use super::super::super::calendar_read::{
    calendar, events_for, list_for, own_calendar, owned, rail_at,
};
use super::super::super::calendar_tui::{COLS, ROWS, THREAD, shows, wait_shown};
use super::super::super::pty::{
    HeldEditor, Running, collect, screen, script_available, text, wait_for_exit, wait_until,
};
use super::super::super::sync::{gmail, store_tokens, store_tokens_for};
use super::super::super::{StopsDaemon, WORK_FILE_BACKEND, bounded, stdout_of, write_config};
use super::super::terminal::{STILL_READING, TRIES, review_box, spawn_in};
use super::InTerminal;

/// Work's address, whose tokens `store_tokens` stores.
const WORK_ADDRESS: &str = "me@example.com";
/// Home's calendar, once Google lists it.
const HOME_CALENDAR: &str = "family";
/// An editor that names the new event "Lunch" once the test lets it end.
const NAMES_IT_LUNCH: &str = "sed -i 's/^Title:.*/Title: Lunch/' \"$1\"\n";
/// The question after a save the daemon refused.
pub(super) const EDIT_AGAIN: &str = "Edit again? [y/N] ";
/// How long a calendar's pass may take to show in `rail calendar list`, under load.
const SYNC_LIMIT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(100);
/// What the pseudo-terminal showed.
type Drawn = Arc<Mutex<Vec<u8>>>;

/// Work's calendar on with one calendar that takes events, home's on with none: Google lists
/// no calendar for home yet, so home's passes store nothing. Google refuses every new event, so
/// one that is queued stays listed in `rail calendar queue`.
async fn work_has_the_only_calendar(dir: &tempfile::TempDir) -> MockServer {
    write_config(dir, &format!("{WORK_FILE_BACKEND}calendar = true\n{HOME}"));
    store_tokens(dir);
    store_tokens_for(dir, HOME_ADDRESS);
    let server = gmail().await;
    own_calendar(&server, WORK_ADDRESS, ("team", "Team"), Vec::new()).await;
    list_for(HOME_ADDRESS, Vec::new()).mount(&server).await;
    events_for(HOME_ADDRESS, HOME_CALENDAR, Vec::new())
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex("^/calendar/v3/calendars/[^/]+/events$"))
        .respond_with(ResponseTemplate::new(400))
        .mount(&server)
        .await;
    server
}

/// The id of `account`'s calendar, once `rail calendar list` says it synced.
pub(super) fn synced_id(dir: &tempfile::TempDir, server: &MockServer, account: &str) -> String {
    let deadline = Instant::now() + SYNC_LIMIT;
    loop {
        let out = calendar(dir, server, &["list"]);
        let listed = stdout_of(&out);
        let synced = listed.lines().find(|line| {
            line.starts_with(account) && (line.contains("synced just now") || line.contains(" ago"))
        });
        if let Some((_, id)) = synced.and_then(|line| line.rsplit_once(" #")) {
            return id.to_string();
        }
        assert!(
            Instant::now() < deadline,
            "{account}'s calendar never synced: {out:?}"
        );
        std::thread::sleep(POLL);
    }
}

/// `rail <args>` in `dir` against `server`, with nothing on standard input; it must succeed.
fn ran(dir: &tempfile::TempDir, server: &MockServer, args: &[&str]) {
    let out = bounded(rail_at(dir, server).args(args).stdin(Stdio::null()));
    assert!(out.status.success(), "{args:?}: {out:?}");
}

/// Work's calendar turned off, which deletes its rows; then Google lists home's first calendar,
/// and the pass `rail sync` wakes stores it. Home's calendar id.
async fn work_off_then_home_listed(dir: &tempfile::TempDir, server: &MockServer) -> String {
    ran(dir, server, &["calendar", "disable", "work"]);
    list_for(HOME_ADDRESS, vec![owned(HOME_CALENDAR, "Family")])
        .with_priority(1)
        .mount(server)
        .await;
    ran(dir, server, &["sync"]);
    synced_id(dir, server, "home")
}

/// `n` if Rail asks to edit again, then the exit code and everything the command printed.
fn given_up(mut new: InTerminal) -> (Option<i32>, String) {
    let shown = new.output.clone();
    wait_until("the question or the end", &new.output, || {
        text(&shown).contains(EDIT_AGAIN) || new.child.0.try_wait().unwrap().is_some()
    });
    if text(&new.output).contains(EDIT_AGAIN) {
        new.answer(b"n\r");
    }
    new.ended()
}

/// `n` until the editor has started, which it says in `started`: while the calendars are still
/// read `n` says so instead, and is pressed again once that notice is gone.
pub(super) fn n_until_the_editor(keys: &mut ChildStdin, output: &Drawn, started: &Path) {
    for _ in 0..TRIES {
        type_keys(keys, b"n");
        let shown = output.clone();
        wait_until("the editor or the reading notice", output, || {
            let rows = screen(&text(&shown), COLS, ROWS);
            started.exists() || shows(&rows, STILL_READING)
        });
        if started.exists() {
            return;
        }
        wait_shown("the reading notice gone", output, |rows| {
            !shows(rows, STILL_READING)
        });
    }
    panic!("the editor never started: {}", text(output));
}

/// Rail in `dir` in UTC against `server`, with `held` as the editor: the inbox drawn, then `C`
/// until the grid's hints name `n`, and `n` until the editor is open on work's only calendar.
/// Its process, its keys and what it drew.
fn screen_editing(
    dir: &tempfile::TempDir,
    server: &MockServer,
    held: &HeldEditor,
) -> (Running, ChildStdin, Drawn) {
    let editor = dir.path().join("held.sh");
    std::fs::write(&editor, &held.script).unwrap();
    let mut child = spawn_in(dir, server, &editor, "UTC");
    let mut keys = child.0.stdin.take().unwrap();
    let output = collect(child.0.stdout.take().unwrap());
    wait_shown("the inbox", &output, |rows| shows(rows, THREAD));
    type_keys(&mut keys, b"C");
    wait_shown("the grid's hints", &output, |rows| shows(rows, "n new"));
    // The held editor named "held" says it is open with the file `held.open`.
    n_until_the_editor(&mut keys, &output, &dir.path().join("held.open"));
    (child, keys, output)
}

/// The paths of the `POST`s Google Calendar got: each would add an event.
async fn calendar_posts(server: &MockServer) -> Vec<String> {
    let requests = server.received_requests().await.unwrap_or_default();
    let added = |r: &&wiremock::Request| {
        r.method.as_str() == "POST" && r.url.path().starts_with("/calendar/")
    };
    let posts = requests.iter().filter(added);
    posts.map(|r| r.url.path().to_string()).collect()
}

/// `new` opens the editor for work's only calendar. While it is open, work's calendar goes off
/// and home's first calendar is stored. The save names the calendar the editor opened for: the
/// daemon refuses it as not found, `n` gives up, and Rail says nothing was saved and exits 1.
/// Nothing is queued for either account, and Google gets no new event.
#[tokio::test]
async fn a_new_event_whose_calendar_left_while_editing_is_refused_and_queues_nothing() {
    if !script_available() {
        eprintln!("skipping: util-linux `script` is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let _daemon = StopsDaemon(&dir);
    let server = work_has_the_only_calendar(&dir).await;
    let work = synced_id(&dir, &server, "work");
    let held = HeldEditor::new(&dir, "held", "", NAMES_IT_LUNCH);
    let editor = ("held.sh", held.script.as_str());

    let mut new = InTerminal::with_script(&dir, &server, editor, &["new"], "");
    held.wait_open(&new.output);
    let home = work_off_then_home_listed(&dir, &server).await;
    held.release();
    new.wait_for("Save? [y/N] ");
    new.answer(b"y\r");
    let (code, printed) = given_up(new);

    let queue = calendar(&dir, &server, &["queue"]);
    assert!(queue.status.success(), "{queue:?}");
    let listed = stdout_of(&queue);
    let posts = calendar_posts(&server).await;
    assert_eq!(
        listed, "",
        "the new event for work's calendar #{work} was queued once home's calendar was \
         #{home}, and Google got {posts:?}: {printed:?}"
    );
    assert!(posts.is_empty(), "Google was asked to add {posts:?}");
    let refusal = format!("no calendar #{work}\r\n{EDIT_AGAIN}");
    assert!(printed.contains(&refusal), "{printed:?}");
    assert!(printed.contains("nothing was saved"), "{printed:?}");
    assert_eq!(code, Some(1), "{printed:?}");
}

/// The calendar screen's `n` opens the editor for work's only calendar. While it is open, work's
/// calendar goes off and home's first calendar is stored. The review box still names work's
/// calendar, and `y` is refused in the box: the calendar the editor opened for is not found.
/// Nothing is queued for either account, and Google gets no new event.
#[tokio::test]
async fn n_on_the_screen_for_a_calendar_that_left_while_editing_is_refused_and_queues_nothing() {
    if !script_available() {
        eprintln!("skipping: util-linux `script` is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let _daemon = StopsDaemon(&dir);
    let server = work_has_the_only_calendar(&dir).await;
    let work = synced_id(&dir, &server, "work");
    let held = HeldEditor::new(&dir, "held", "", NAMES_IT_LUNCH);
    let (mut child, mut keys, output) = screen_editing(&dir, &server, &held);
    let home = work_off_then_home_listed(&dir, &server).await;
    held.release();
    wait_shown("the review box", &output, review_box);
    let review = screen(&text(&output), COLS, ROWS);
    assert!(shows(&review, "Calendar: Team (work)"), "{review:#?}");
    let refusal = format!("Could not save: no calendar #{work}");
    type_keys(&mut keys, b"y");
    // The whole refusal: Rail writes a frame in parts, so its first words can be on the screen
    // before the rest of their row.
    let wanted = refusal.clone();
    wait_shown("the answer to y", &output, move |rows| {
        shows(rows, &wanted) || shows(rows, "added \"Lunch\"")
    });

    let drawn = screen(&text(&output), COLS, ROWS).join("\n");
    let queue = calendar(&dir, &server, &["queue"]);
    assert!(queue.status.success(), "{queue:?}");
    assert_eq!(
        stdout_of(&queue),
        "",
        "the new event for work's calendar #{work} was queued once home's calendar was \
         #{home}:\n{drawn}"
    );
    let posts = calendar_posts(&server).await;
    assert!(posts.is_empty(), "Google was asked to add {posts:?}");
    assert!(drawn.contains(&refusal), "{drawn}");
    type_keys(&mut keys, b"\x1b");
    wait_shown("the discard question", &output, |rows| {
        shows(rows, "Discard this new event?")
    });
    type_keys(&mut keys, b"y");
    wait_shown("the box gone", &output, |rows| {
        !shows(rows, "Could not save")
    });
    type_keys(&mut keys, b"q");
    let status = wait_for_exit(&mut child, &output);
    assert!(status.success(), "{:?}", text(&output));
}
