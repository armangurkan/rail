//! One day's note in the calendar screen and in `rail calendar note` at once, both over one real
//! daemon (`test_daemon`) and one notes folder in a temporary profile. The flow whose editor has
//! the note first keeps it: the other is refused before it opens, changes or removes a file and
//! saves nothing, and the first then saves its own text, read back from the store.

use std::cell::Cell;
use std::fs::{self, File};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossterm::event::KeyCode;
use jiff::civil::date;
use rail_core::ops::NoteBase;
use rail_core::paths::Paths;
use rail_core::store::Store;
use rail_core::store::notes::{NoteKey, NoteWrite, NoteWritten};
use tokio::runtime::Handle;

use super::edit_tests::answers;
use super::fixtures::statuses;
use super::new_event_tests::Flow;
use super::{CalendarContext, CalendarScreen};
use crate::cmd::calendar::notes_editor_rig::note_edited;
use crate::tui::app::{Effect, Msg, TaskResult};
use crate::tui::data::{CalendarLink, DaemonEvent};
use crate::tui::note_file::When;
use crate::tui::screen::Screen;
use crate::tui::test_daemon::RealDaemon;
use crate::tui::test_util::{Editor, calendar_ctx_in, key, settle, work_and_home};

/// Friday 10 October 2025, the test clock's day, where the screen's cursor starts.
const FRIDAY: &str = "2025-10-10";
/// The note's file in the notes folder, the same for both flows.
const FILE: &str = "day-2025-10-10.txt";
/// Friday's note as both flows read it.
const STORED: &str = "Plan";
/// The refusals: the screen's notice, and the command line's error as its flow ends.
const SCREEN_BUSY: &str = "The note is open in another editor; finish there first.";
const LINE_BUSY: &str = "the note is open in another editor; finish there first";

fn friday() -> When {
    When::Day(date(2025, 10, 10))
}

/// The daemon over a profile with no account, Friday's note `STORED` in its store.
async fn with_fridays_note() -> RealDaemon {
    let (daemon, ()) = RealDaemon::start(&[], |_| ()).await;
    let write = NoteWrite {
        target: NoteKey::Day(FRIDAY.to_string()),
        text: STORED.to_string(),
        base: NoteBase::Empty,
    };
    let mut store = Store::open(&daemon.paths.db_file()).expect("open the store");
    let written = store.note_write(&write, 0).expect("store Friday's note");
    assert!(matches!(written, NoteWritten::Saved { .. }), "{written:?}");
    daemon
}

/// Friday's note as the store holds it now.
fn stored(daemon: &RealDaemon) -> Option<String> {
    let store = Store::open_reader(&daemon.paths.db_file()).expect("read the store");
    let note = store.day_note(FRIDAY).expect("read Friday's note");
    note.map(|note| note.body)
}

/// The calendar screen over October 2025, every call of its link going to `daemon`, its files
/// under a new profile folder.
async fn shown(daemon: &RealDaemon) -> Flow {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::all_in(tmp.path());
    let ctx = CalendarContext {
        link: CalendarLink::new(daemon.connector.clone()),
        ..calendar_ctx_in(paths.clone(), Arc::default())
    };
    let mut screen = CalendarScreen::new(ctx, work_and_home());
    screen.daemon(&DaemonEvent::Connected(statuses()));
    let effects = screen.start();
    settle(&mut screen, effects).await;
    Flow {
        _tmp: tmp,
        screen,
        fake: Arc::default(),
        editor: Editor::default(),
        dir: paths.events_dir(),
    }
}

/// Each file in `dir`, by name, with its text; none when `dir` is missing.
fn files_in(dir: &Path) -> Vec<(String, String)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<_> = entries
        .map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, fs::read_to_string(&path).unwrap())
        })
        .collect();
    files.sort();
    files
}

/// Whether `path` still names the file `held` is open on, as an editor holds its file: the open
/// file keeps its inode, so a file removed and written again at the same path is another one.
fn same_file(held: &File, path: &Path) -> bool {
    let held = held.metadata().unwrap();
    fs::metadata(path).is_ok_and(|now| (now.dev(), now.ino()) == (held.dev(), held.ino()))
}

/// `a` on Friday with nothing chosen: its read answered and given to the screen; the file the
/// editor it opens gets, which is left open.
async fn screens_editor_open(flow: &mut Flow) -> Option<PathBuf> {
    let effects = flow.screen.update(Msg::Key(key(KeyCode::Char('a'))));
    let results = answers(effects).await;
    let effects = results
        .into_iter()
        .flat_map(|result| flow.screen.update(Msg::Task(result)));
    let effects: Vec<Effect> = effects.collect();
    effects.into_iter().find_map(|effect| match effect {
        Effect::RunEditor { path, .. } => Some(path),
        _ => None,
    })
}

/// While the screen's editor has Friday's note, `rail calendar note` on the same note is
/// refused: it saves nothing, opens no editor and leaves the screen's file as it is. The screen
/// then saves what its editor wrote.
#[tokio::test]
async fn a_command_line_edit_of_the_note_the_screens_editor_has_is_refused_and_the_screen_saves() {
    let daemon = with_fridays_note().await;
    let mut flow = shown(&daemon).await;
    let notes = flow.screen.ctx.paths.notes_dir();
    let path = screens_editor_open(&mut flow).await;
    let path = path.expect("the screen's editor opens");
    let held = File::open(&path).unwrap();
    let opened = Cell::new(false);
    let mut theirs = |path: &Path| -> Result<i32, String> {
        opened.set(true);
        fs::write(path, "Terminal text\n").map_err(|e| e.to_string())?;
        Ok(0)
    };

    let ran = note_edited(&daemon.client, &notes, friday(), "", &mut theirs).await;

    assert_eq!(
        stored(&daemon).as_deref(),
        Some(STORED),
        "the command line saved"
    );
    assert_eq!(ran.asked, ["calendar.note"], "the command line sent a save");
    assert_eq!(ran.ended, Err(LINE_BUSY.to_string()));
    assert!(!opened.get(), "the command line's editor ran");
    let unchanged = (FILE.to_string(), format!("{STORED}\n"));
    assert_eq!(files_in(&notes), [unchanged], "the screen's file");
    assert!(same_file(&held, &path), "the screen's file was replaced");
    fs::write(&path, "Screen draft\n").unwrap();
    let effects = (flow.screen).update(Msg::Task(TaskResult::EditorDone(Ok(0))));
    settle(&mut flow.screen, effects).await;
    assert_eq!(stored(&daemon).as_deref(), Some("Screen draft"));
    let saved = "saved the note for Fri 10 Oct · z undoes";
    assert_eq!(flow.notice(), Some(saved));
    assert_eq!(files_in(&notes), []);
}

/// What the screen left while the command line's editor was open.
struct Meanwhile {
    stored: Option<String>,
    notice: Option<String>,
    files: Vec<(String, String)>,
    /// The command line's file is still the one its editor has open.
    same: bool,
}

/// While `rail calendar note`'s editor has Friday's note, the screen's `a` on it is refused: it
/// saves nothing, opens no editor and leaves the command line's file as it is. The command line
/// then saves what its editor wrote. The screen runs inside the command line's editor, so the
/// runtime has threads to spare for the daemon while it waits there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_on_the_note_the_command_lines_editor_has_is_refused_and_the_command_line_saves() {
    let daemon = with_fridays_note().await;
    let mut flow = shown(&daemon).await;
    let seen = flow.editor_writes("Screen text\n", 0);
    let notes = flow.screen.ctx.paths.notes_dir();
    let mut meanwhile = None;
    let mut mine = |path: &Path| -> Result<i32, String> {
        let held = File::open(path).map_err(|e| e.to_string())?;
        let runtime = Handle::current();
        tokio::task::block_in_place(|| runtime.block_on(flow.press(KeyCode::Char('a'))));
        meanwhile = Some(Meanwhile {
            stored: stored(&daemon),
            notice: flow.notice().map(str::to_string),
            files: files_in(&notes),
            same: same_file(&held, path),
        });
        fs::write(path, "Terminal draft\n").map_err(|e| e.to_string())?;
        Ok(0)
    };

    let ran = note_edited(&daemon.client, &notes, friday(), "", &mut mine).await;

    let meanwhile = meanwhile.expect("the command line's editor ran");
    assert_eq!(
        meanwhile.stored.as_deref(),
        Some(STORED),
        "the screen saved"
    );
    assert!(seen.lock().unwrap().is_empty(), "the screen's editor ran");
    assert_eq!(meanwhile.notice.as_deref(), Some(SCREEN_BUSY));
    let unchanged = (FILE.to_string(), format!("{STORED}\n"));
    assert_eq!(meanwhile.files, [unchanged], "the command line's file");
    assert!(meanwhile.same, "the command line's file was replaced");
    assert_eq!(ran.ended, Ok(()));
    assert_eq!(ran.asked, ["calendar.note", "calendar.note.set"]);
    assert_eq!(ran.out, "Saved the note for Fri 2025-10-10.\n");
    assert_eq!(stored(&daemon).as_deref(), Some("Terminal draft"));
    assert_eq!(files_in(&notes), []);
}
