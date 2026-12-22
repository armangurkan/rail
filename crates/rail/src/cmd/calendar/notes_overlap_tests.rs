//! Two editor flows on one note at once: the second is refused before it looks at the first's
//! file, and the first saves what it wrote; a move to the name of a note another flow holds is
//! refused, and the text stays where it is.

use std::cell::Cell;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use futures_util::FutureExt;
use rail_core::ops::notes::digest;
use rail_core::ops::{NoteBody, NoteSetOutcome};
use rail_core::paths::create_private_dir;
use serde_json::{Value, json};

use super::{DAY, KEPT, Recorded, files_in, kept_note, note, noted, outcome, saved};
use crate::cmd::account::escaped;
use crate::cmd::calendar::notes_editor::NoteSession;
use crate::cmd::calendar::write_flow::Terminal;
use crate::cmd::calendar::write_flow::tests::{Scripted, retro, shown};
use crate::tui::note_file::{When, lock, note_keys};

/// The refusal, as the second flow ends with it.
const BUSY: &str = "the note is open in another editor; finish there first";

/// How a flow ended, and the `calendar.note.set` requests it sent.
struct Ended {
    ended: Result<(), String>,
    sets: Vec<Value>,
}

/// The editor flow for `DAY` over `daemon` on the notes folder `notes`, with `input` typed and
/// `editor` as the editor; as `noted` runs it, on a folder the caller shares.
async fn edited(
    daemon: &Scripted,
    notes: &Path,
    input: &str,
    editor: &mut dyn FnMut(&Path) -> Result<i32, String>,
) -> Ended {
    let (removing, recorded) = (AtomicBool::default(), Recorded::new(daemon));
    let (mut input, mut out, mut err) = (input.as_bytes(), Vec::new(), Vec::new());
    let mut session = NoteSession {
        daemon: &recorded,
        notes: notes.to_path_buf(),
        removing: &removing,
        term: Terminal {
            input: &mut input,
            out: &mut out,
            err: &mut err,
            editor,
            sent: &daemon.sending,
        },
    };
    let ended = session.edit(DAY).await.map_err(|error| error.to_string());
    drop(session);
    Ended {
        ended,
        sets: recorded.requests("calendar.note.set"),
    }
}

/// While the first flow's editor has the day's note, a second flow on the same note is
/// refused and touches nothing; the first then saves what it wrote from the note it read.
#[tokio::test]
async fn a_second_editor_on_a_note_is_refused_and_the_first_saves_its_draft() {
    let tmp = tempfile::tempdir().unwrap();
    let notes = tmp.path().join("notes");
    create_private_dir(&notes).unwrap();
    let first = Scripted::default()
        .then("calendar.note", note(Some("Plan")))
        .then("calendar.note.set", saved("A draft"));
    let second = Scripted::default()
        .then("calendar.note", note(Some("Plan")))
        .then("calendar.note.set", saved("B text"));
    let mut second_run = None;
    let mut editor = |path: &Path| -> Result<i32, String> {
        std::fs::write(path, "A draft\n").unwrap();
        let mut theirs = |path: &Path| -> Result<i32, String> {
            std::fs::write(path, "B text\n").unwrap();
            Ok(0)
        };
        second_run = edited(&second, &notes, "", &mut theirs).now_or_never();
        Ok(0)
    };

    let mine = edited(&first, &notes, "", &mut editor).await;

    let second_run = second_run.expect("the second flow ran to its end");
    assert!(
        second_run.sets.is_empty(),
        "the second flow saved: {:?}",
        second_run.sets
    );
    assert_eq!(second_run.ended, Err(BUSY.to_string()));
    let day = json!({ "kind": "day", "day": "2026-12-02" });
    let base = json!({ "kind": "digest", "digest": digest("Plan") });
    assert_eq!(
        mine.sets,
        [json!({ "target": day, "text": "A draft", "base": base })]
    );
    assert_eq!(mine.ended, Ok(()));
    assert!(files_in(&notes).is_empty(), "{:?}", files_in(&notes));
}

/// The first editor has not written yet, so its file holds the note as stored: a refused second
/// flow leaves it in place, and the first finds nothing changed.
#[tokio::test]
async fn a_refused_second_editor_leaves_the_first_editors_unchanged_file_in_place() {
    let tmp = tempfile::tempdir().unwrap();
    let notes = tmp.path().join("notes");
    create_private_dir(&notes).unwrap();
    let first = Scripted::default().then("calendar.note", note(Some("Plan")));
    let second = Scripted::default()
        .then("calendar.note", note(Some("Plan")))
        .then("calendar.note.set", saved("B text"));
    let mut second_run = None;
    let mut editor = |path: &Path| -> Result<i32, String> {
        let mut theirs = |path: &Path| -> Result<i32, String> {
            std::fs::write(path, "B text\n").unwrap();
            Ok(0)
        };
        second_run = edited(&second, &notes, "", &mut theirs).now_or_never();
        let left = std::fs::read_to_string(path).ok();
        assert_eq!(left.as_deref(), Some("Plan\n"), "the first editor's file");
        Ok(0)
    };

    let mine = edited(&first, &notes, "", &mut editor).await;

    let second_run = second_run.expect("the second flow ran to its end");
    assert_eq!(second_run.ended, Err(BUSY.to_string()));
    assert!(second_run.sets.is_empty(), "{:?}", second_run.sets);
    assert_eq!(mine.ended, Ok(()));
    assert!(mine.sets.is_empty(), "{:?}", mine.sets);
    assert!(files_in(&notes).is_empty(), "{:?}", files_in(&notes));
}

/// A note another flow has locked, as the calendar screen locks it, refuses the editor: the
/// note is read, nothing is opened and nothing is sent.
#[tokio::test]
async fn a_note_another_flow_has_locked_refuses_the_editor_and_opens_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let notes = tmp.path().join("notes");
    create_private_dir(&notes).unwrap();
    let _theirs = lock(&notes, &note_keys(DAY, None)).unwrap().unwrap();
    let daemon = Scripted::default().then("calendar.note", note(Some("Plan")));
    let opened = Cell::new(false);
    let mut editor = |_: &Path| -> Result<i32, String> {
        opened.set(true);
        Ok(0)
    };

    let ran = edited(&daemon, &notes, "", &mut editor).await;

    assert_eq!(ran.ended, Err(BUSY.to_string()));
    assert!(ran.sets.is_empty(), "{:?}", ran.sets);
    assert!(!opened.get(), "the editor ran");
    assert!(files_in(&notes).is_empty(), "{:?}", files_in(&notes));
    assert_eq!(daemon.asked(), ["calendar.note"]);
}

/// A plain file where the lock folder goes: the flow says why and opens no editor.
#[tokio::test]
async fn a_lock_folder_that_cannot_be_made_says_so_and_opens_no_editor() {
    let tmp = tempfile::tempdir().unwrap();
    let notes = tmp.path().join("notes");
    create_private_dir(&notes).unwrap();
    std::fs::write(tmp.path().join("note-locks"), "not a folder").unwrap();
    let daemon = Scripted::default().then("calendar.note", note(Some("Plan")));
    let opened = Cell::new(false);
    let mut editor = |_: &Path| -> Result<i32, String> {
        opened.set(true);
        Ok(0)
    };

    let ran = edited(&daemon, &notes, "", &mut editor).await;

    let ended = ran.ended.expect_err("the flow ends with the error");
    assert!(
        ended.starts_with("could not lock the note file: "),
        "{ended}"
    );
    assert!(!opened.get(), "the editor ran");
    assert_eq!(daemon.asked(), ["calendar.note"]);
}

/// The answer names note 9, which another flow has open while this one waits: the move to
/// note 9's name is refused and said on standard error, the question is still asked, and a no
/// keeps the text under its old name.
#[tokio::test]
async fn a_move_to_a_note_another_flow_has_locked_is_said_and_the_text_stays_put() {
    let current = Some(NoteBody {
        note_id: Some(9),
        ..kept_note("Theirs")
    });
    let changed = outcome(NoteSetOutcome::Stale { current });
    let daemon = Scripted::default()
        .then("calendar.event", shown(&retro(false)))
        .then("calendar.note", note(Some("Plan")))
        .then("calendar.note.set", changed);
    let (mut at, mut theirs) = (String::new(), None);
    let mut editor = |path: &Path| {
        theirs = lock(path.parent().unwrap(), &note_keys(When::Note(9), None)).unwrap();
        std::fs::write(path, "Mine\n").unwrap();
        at = escaped(&path.to_string_lossy());
        Ok(0)
    };

    let ran = noted(&daemon, "n\n", &mut editor, When::Event(12), &[]).await;

    assert!(theirs.is_some(), "another flow holds note 9's lock");
    let said = format!("could not move {at}: the note is open in another editor\n");
    assert_eq!(ran.err, said);
    let asked = "the note changed while you were writing\nSave yours over it? [y/N] ";
    assert_eq!(ran.out, asked);
    assert_eq!(ran.ended, Err(KEPT.to_string()));
    let file = ("note-7.txt".to_string(), "Mine\n".to_string());
    assert_eq!(ran.files, [file]);
}
