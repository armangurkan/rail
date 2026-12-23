//! One day's note in two editors at once, in the real binary. The first editor writes a draft to
//! the note's file and stays open: the command line's (`rail calendar note today`) or the
//! calendar screen's (`a` on today). A second flow on the same note is then refused before its
//! editor starts: a second command line exits 1, and the screen says so on its bar. Once the
//! first editor ends, its flow saves the draft it wrote, and `--print` prints it.

use std::future::Future;
use std::panic::AssertUnwindSafe;

use futures_util::FutureExt;

use super::super::StopsDaemon;
use super::super::bulk::type_keys;
use super::super::calendar_notes_tui::{calendar_on, editor, quit, spawn_rail, to_the_grid};
use super::super::calendar_read::google;
use super::super::calendar_tui::{COLS, ROWS, shows, wait_shown};
use super::super::pty::{HeldEditor, collect, screen, script_available, text, wait_until};
use super::{InTerminal, NOTICE, notes_dir, on_one_day, printed, saved_today, today};

/// The refusal of a second editor on a note another editor has open.
const BUSY: &str = "the note is open in another editor; finish there first";
/// The screen's words for the same refusal, on its bar.
const SCREEN_BUSY: &str = "The note is open in another editor; finish there first.";
/// How the screen ends a note flow: a first note saved, the box after a file that could not be
/// read back, or nothing to save.
const SCREEN_ENDS: [&str; 4] = [
    "added a note for",
    "Edit again?",
    "Nothing written",
    "No changes",
];
/// What the first editor writes before it waits.
const WRITES_A_DRAFT: &str = "printf 'A draft\\n' > \"$1\"\n";
/// A second editor: it leaves `<script>.ran` beside itself, then writes its own text.
const MARKS_AND_WRITES: &str = ": > \"$0.ran\"\nprintf 'B text\\n' > \"$1\"\n";
/// The command lines' scripts in the test's directory; the screen's is `editor.sh`.
const A_SCRIPT: &str = "editor-a.sh";
const B_SCRIPT: &str = "editor-b.sh";

/// As `on_one_day`, for a flow that awaits.
async fn on_one_day_awaiting<F: Future<Output = ()>>(flow: impl Fn() -> F) {
    let before = today();
    let first = AssertUnwindSafe(flow()).catch_unwind().await;
    if today() != before {
        return flow().await;
    }
    if let Err(panic) = first {
        std::panic::resume_unwind(panic);
    }
}

/// What the first command line printed once it answered its editor's end: the saved line, a
/// question, or its exit.
fn answered(first: &mut InTerminal) -> String {
    let (saved, shown) = (saved_today(), first.output.clone());
    let child = &mut first.child;
    wait_until("the first editor's flow to answer", &first.output, || {
        let now = text(&shown);
        now.contains(&saved) || now.contains("[y/N] ") || child.0.try_wait().unwrap().is_some()
    });
    text(&first.output)
}

/// The first command line saved its draft and exited 0, and the note is that draft.
fn first_saved(dir: &tempfile::TempDir, mut first: InTerminal) {
    let mine = answered(&mut first);
    assert!(
        mine.contains(&saved_today()),
        "A's draft was lost: {mine:?}"
    );
    assert_eq!(first.ended().0, Some(0), "{mine:?}");
    assert_eq!(
        printed(dir, "today"),
        "A draft\n",
        "the note is not A's draft"
    );
}

/// The second command line, which ended with `code` after printing `shown`, was refused before
/// it opened the first editor's draft: it said why, exited 1, and its editor never ran.
fn refused_before_its_editor(dir: &tempfile::TempDir, code: Option<i32>, shown: &str) {
    assert!(!shown.contains(NOTICE), "B opened A's draft: {shown:?}");
    assert!(shown.contains(BUSY), "B was not refused: {shown:?}");
    assert_eq!(code, Some(1), "{shown:?}");
    let ran = dir.path().join(format!("{B_SCRIPT}.ran"));
    assert!(!ran.exists(), "B's editor ran: {shown:?}");
}

/// While A's editor has today's note open, B is refused before it opens A's draft, exits 1,
/// and its editor never runs; A then saves its own draft and leaves no file behind.
#[test]
fn a_second_editor_on_an_open_note_is_refused_and_the_first_saves_its_draft() {
    if !script_available() {
        eprintln!("skipping: util-linux `script` is not installed");
        return;
    }
    on_one_day(|| {
        let dir = tempfile::tempdir().unwrap();
        let _daemon = StopsDaemon(&dir);
        let held = HeldEditor::new(&dir, "editor-a", WRITES_A_DRAFT, "");
        let first = InTerminal::start_as(&dir, None, A_SCRIPT, &held.script, &["today"]);
        held.wait_open(&first.output);

        let second = InTerminal::start_as(&dir, None, B_SCRIPT, MARKS_AND_WRITES, &["today"]);
        let (code, shown) = second.ended();
        held.release();
        first_saved(&dir, first);
        refused_before_its_editor(&dir, code, &shown);
        assert_eq!(std::fs::read_dir(notes_dir(&dir)).unwrap().count(), 0);
    });
}

/// `a` on today opens the screen's editor, which writes a draft and stays open. Meanwhile
/// `rail calendar note today` is refused before its editor starts and exits 1. Once the screen's
/// editor ends, the screen saves its draft, and `--print` prints it.
#[tokio::test]
async fn the_command_line_is_refused_while_the_screens_editor_has_the_note() {
    if !script_available() {
        eprintln!("skipping: util-linux `script` is not installed");
        return;
    }
    on_one_day_awaiting(|| async {
        let dir = tempfile::tempdir().unwrap();
        let _daemon = calendar_on(&dir);
        let server = google(Vec::new()).await;
        let held = HeldEditor::new(&dir, "editor", "printf 'Screen draft\\n' > \"$1\"\n", "");
        let mut child = spawn_rail(&dir, &server, &editor(&dir, &held.script));
        let mut keys = child.0.stdin.take().unwrap();
        let output = collect(child.0.stdout.take().unwrap());
        to_the_grid(&mut keys, &output);
        type_keys(&mut keys, b"a");
        held.wait_open(&output);

        let args = ["today"];
        let second = InTerminal::start_as(&dir, Some(&server), B_SCRIPT, MARKS_AND_WRITES, &args);
        let (code, shown) = second.ended();
        held.release();
        wait_shown("the screen's answer", &output, |rows| {
            SCREEN_ENDS.iter().any(|words| shows(rows, words))
        });
        let rows = screen(&text(&output), COLS, ROWS);
        let drawn = rows.join("\n");
        assert!(
            shows(&rows, SCREEN_ENDS[0]),
            "the screen's draft was lost:\n{drawn}"
        );
        let note = printed(&dir, "today");
        assert_eq!(note, "Screen draft\n", "the note is not the screen's draft");
        refused_before_its_editor(&dir, code, &shown);
        quit(&mut child, &mut keys, &output);
    })
    .await;
}

/// `rail calendar note today` opens its editor, which writes a draft and stays open. Meanwhile
/// `a` on today in the calendar screen says on the bar that another editor has the note, and
/// the screen's editor never runs. Once the command line's editor ends, it saves its draft.
#[tokio::test]
async fn a_on_the_screen_is_refused_while_the_command_lines_editor_has_the_note() {
    if !script_available() {
        eprintln!("skipping: util-linux `script` is not installed");
        return;
    }
    on_one_day_awaiting(|| async {
        let dir = tempfile::tempdir().unwrap();
        let _daemon = calendar_on(&dir);
        let server = google(Vec::new()).await;
        let held = HeldEditor::new(&dir, "editor-a", WRITES_A_DRAFT, "");
        let args = ["today"];
        let first = InTerminal::start_as(&dir, Some(&server), A_SCRIPT, &held.script, &args);
        held.wait_open(&first.output);

        let mut child = spawn_rail(&dir, &server, &editor(&dir, MARKS_AND_WRITES));
        let mut keys = child.0.stdin.take().unwrap();
        let output = collect(child.0.stdout.take().unwrap());
        to_the_grid(&mut keys, &output);
        type_keys(&mut keys, b"a");
        wait_shown("the screen's answer to a", &output, |rows| {
            shows(rows, SCREEN_BUSY) || SCREEN_ENDS.iter().any(|words| shows(rows, words))
        });
        let rows = screen(&text(&output), COLS, ROWS);
        held.release();
        first_saved(&dir, first);
        let ran = dir.path().join("editor.sh.ran");
        let drawn = rows.join("\n");
        assert!(
            !ran.exists(),
            "the screen's editor ran on A's draft:\n{drawn}"
        );
        assert!(shows(&rows, SCREEN_BUSY), "{drawn}");
        quit(&mut child, &mut keys, &output);
    })
    .await;
}
