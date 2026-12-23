//! A new event's file saved past the limit of 1024 KiB: a valid event "Lunch" whose description
//! "Agenda" is followed by more spaces than that. On the calendar screen Rail refuses the file
//! before any review, in a box that says why and offers `e` and `Esc`, and nothing is queued.
//! `rail calendar new` says the same and asks to edit again. Either way the editor then takes the
//! spaces away, the review follows, and a yes queues the event: Google gets "Lunch" with the
//! description "Agenda".

use std::process::ChildStdin;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use wiremock::MockServer;

use super::super::super::bulk::type_keys;
use super::super::super::calendar_read::{CALENDAR, calendar, google, synced};
use super::super::super::calendar_tui::{COLS, ROWS, THREAD, shows, wait_shown};
use super::super::super::pty::{
    Running, collect, screen, script_available, text, wait_for_exit, wait_until,
};
use super::super::super::sync::store_tokens;
use super::super::super::{StopsDaemon, WORK_FILE_BACKEND, stdout_of, write_config};
use super::super::terminal::{review_box, sent, spawn_in};
use super::InTerminal;
use super::gone::{EDIT_AGAIN, n_until_the_editor};

/// Spaces after the description's one word: 64 KiB more than an event file may hold.
const TRAILING_SPACES: usize = 1024 * 1024 + 64 * 1024;
/// The calendar screen's editor script, in the test's directory.
const EDITOR: &str = "too-long-editor.sh";
/// The command line's question after its review.
const SAVE: &str = "Save? [y/N] ";
/// What the pseudo-terminal showed.
type Drawn = Arc<Mutex<Vec<u8>>>;
/// Why the box refuses the file, as it starts on the box's first line.
const UNREAD: &str = "Could not read the event file back: the event file is longer than 1024";
/// The start of each notice on the bar that ends the flow with no box: the file was not read
/// back, or the editor left the new event's template as it was.
const ENDS_ON_THE_BAR: [&str; 2] = ["Could not read the event file back", "Nothing written"];

/// An editor that on its first run says it started, names the new event "Lunch" and writes the
/// description "Agenda" followed by `TRAILING_SPACES` spaces. On its next run it takes the
/// spaces at the ends of the lines away, so the file is small again.
fn past_the_limit_then_trimmed() -> String {
    format!(
        r#"if [ -e "$0.ran" ]; then
    sed -i 's/ *$//' "$1"
else
    : > "$0.started"
    sed -i 's/^Title:.*/Title: Lunch/' "$1"
    printf 'Agenda' >> "$1"
    head -c {TRAILING_SPACES} /dev/zero | tr '\0' ' ' >> "$1"
    echo >> "$1"
    : > "$0.ran"
fi
"#
    )
}

/// The box that refuses the file before any review, with its two keys.
fn refused(rows: &[String]) -> bool {
    shows(rows, UNREAD) && shows(rows, "e edit") && shows(rows, "Esc discard")
}

/// The screen has answered the saved file: a box of the write flow, each of which offers `Esc`,
/// or a notice on the bar at its foot that ends the flow.
fn answered(rows: &[String]) -> bool {
    let bar = rows.last().map_or("", String::as_str);
    shows(rows, "Esc discard") || ENDS_ON_THE_BAR.iter().any(|words| bar.contains(words))
}

/// The screen as the bytes after the first `from` of `output` draw it. Once an editor has
/// run, Rail clears the screen and paints it whole, so nothing drawn before is left.
fn drawn_after(output: &Drawn, from: usize) -> Vec<String> {
    let bytes = output.lock().unwrap();
    screen(&String::from_utf8_lossy(&bytes[from..]), COLS, ROWS)
}

/// The body of the new event Google got, once the grace and the time it may take have passed.
async fn added(server: &MockServer) -> Value {
    let events = format!("/calendar/v3/calendars/{CALENDAR}/events");
    let post = sent(server, "POST", &events).await;
    serde_json::from_slice(&post.body).unwrap()
}

/// `e` in the box, and the screen as Rail draws it once it has answered the file the editor
/// left: only what was drawn after the key, so the box before it is not read again.
fn e_answered(keys: &mut ChildStdin, output: &Drawn) -> Vec<String> {
    let from = output.lock().unwrap().len();
    type_keys(keys, b"e");
    let shown = output.clone();
    wait_until("an answer to the file after e", output, || {
        answered(&drawn_after(&shown, from))
    });
    drawn_after(output, from)
}

/// Rail in `dir` in UTC with work's calendar on, against `server`, `past_the_limit_then_trimmed`
/// as `VISUAL`: the inbox drawn, then `C`, until the grid's hints name `n`, which they do once a
/// calendar has synced, when it adds. Its process, its keys and what it drew.
fn on_the_grid(dir: &tempfile::TempDir, server: &MockServer) -> (Running, ChildStdin, Drawn) {
    write_config(dir, &format!("{WORK_FILE_BACKEND}calendar = true\n"));
    store_tokens(dir);
    let editor = dir.path().join(EDITOR);
    std::fs::write(&editor, past_the_limit_then_trimmed()).unwrap();
    let mut child = spawn_in(dir, server, &editor, "UTC");
    let mut keys = child.0.stdin.take().unwrap();
    let output = collect(child.0.stdout.take().unwrap());
    wait_shown("the inbox", &output, |rows| shows(rows, THREAD));
    type_keys(&mut keys, b"C");
    wait_shown("the grid's hints", &output, |rows| shows(rows, "n new"));
    (child, keys, output)
}

/// `n` on the calendar screen, and the editor saves a valid new event with more than 1024 KiB of
/// spaces after its description. No review box opens: a box says the file is too long, with `e`
/// and `Esc`, and nothing is queued. `e` opens the user's file again, the editor takes the
/// spaces away, the review box of "Lunch" opens, and `y` queues the event. After the grace
/// Google gets "Lunch" with the description "Agenda".
#[tokio::test]
async fn n_refuses_a_file_past_the_limit_before_the_review_and_e_lets_it_be_made_smaller() {
    if !script_available() {
        eprintln!("skipping: util-linux `script` is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let _daemon = StopsDaemon(&dir);
    let server = google(Vec::new()).await;
    let (mut child, mut keys, output) = on_the_grid(&dir, &server);
    n_until_the_editor(
        &mut keys,
        &output,
        &dir.path().join(format!("{EDITOR}.started")),
    );
    wait_shown("an answer to the saved file", &output, answered);

    let rows = screen(&text(&output), COLS, ROWS);
    let drawn = rows.join("\n");
    assert!(
        !review_box(&rows),
        "the review box opened on a file past the limit:\n{drawn}"
    );
    assert!(
        refused(&rows),
        "the file past the limit was not refused in a box with e and Esc:\n{drawn}"
    );
    let queue = calendar(&dir, &server, &["queue"]);
    assert_eq!(stdout_of(&queue), "", "a change was queued: {queue:?}");
    let rows = e_answered(&mut keys, &output);
    assert!(
        review_box(&rows),
        "e did not open the file the user wrote:\n{}",
        rows.join("\n")
    );
    type_keys(&mut keys, b"y");
    wait_shown("the event queued", &output, |rows| {
        shows(rows, "added \"Lunch\" · z undoes")
    });
    let body = added(&server).await;
    assert_eq!(body["summary"], "Lunch", "{body}");
    assert_eq!(body["description"], "Agenda", "{body}");
    type_keys(&mut keys, b"q");
    let status = wait_for_exit(&mut child, &output);
    assert!(status.success(), "{:?}", text(&output));
}

/// `rail calendar new` in a terminal, and the editor saves the same file past the limit: Rail
/// says the file is too long and asks to edit again, with no review. `y` opens it again, the
/// editor takes the spaces away, the review follows, and `y` adds the event. Rail exits 0, and
/// Google gets "Lunch" with the description "Agenda".
#[tokio::test]
async fn new_refuses_a_file_past_the_limit_before_the_review_and_edit_again_makes_it_smaller() {
    if !script_available() {
        eprintln!("skipping: util-linux `script` is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let _daemon = StopsDaemon(&dir);
    let server = google(Vec::new()).await;
    synced(&dir, &server);

    let mut new = InTerminal::start(&dir, &server, &past_the_limit_then_trimmed(), &["new"]);
    let shown = new.output.clone();
    wait_until("a question on the saved file", &new.output, || {
        let asked = text(&shown);
        asked.contains(EDIT_AGAIN) || asked.contains(SAVE)
    });
    let asked = text(&new.output);
    assert!(
        !asked.contains(SAVE),
        "the review came on a file past the limit: {asked:?}"
    );
    let words = "the event file is longer than 1024 KiB";
    assert!(asked.contains(words), "{asked:?}");
    new.answer(b"y\r");
    new.wait_for(SAVE);
    new.answer(b"y\r");
    new.wait_for("Added \"Lunch\" to Team (work). Queued as r");
    let (code, printed) = new.ended();

    assert_eq!(code, Some(0), "{printed:?}");
    let body = added(&server).await;
    assert_eq!(body["summary"], "Lunch", "{body}");
    assert_eq!(body["description"], "Agenda", "{body}");
}
