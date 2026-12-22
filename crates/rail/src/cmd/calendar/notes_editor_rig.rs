//! `rail calendar note <WHEN>`'s editor flow for a test of another module: over a real daemon's
//! client, on a notes folder the test shares, with the terminal's input, output and editor the
//! test's. The calendar screen's tests run it beside the screen's own note flow.

use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use rail_core::daemon::DaemonClient;
use rail_core::ops::OpError;
use rail_core::ops::op::Operation;

use super::notes_editor::NoteSession;
use super::write_flow::{Daemon, Terminal};
use crate::tui::note_file::When;

/// How the flow ended, what it wrote to standard output, and the operation of every request it
/// sent, in order.
pub(crate) struct NoteRun {
    pub(crate) ended: Result<(), String>,
    pub(crate) out: String,
    pub(crate) asked: Vec<&'static str>,
}

/// A daemon client that keeps the operation of every request it sends.
struct Asked<'a> {
    client: &'a DaemonClient,
    names: RefCell<Vec<&'static str>>,
}

impl Daemon for Asked<'_> {
    fn call<O: Operation>(
        &self,
        request: &O::Request,
    ) -> impl Future<Output = Result<O::Response, OpError>> {
        self.names.borrow_mut().push(O::NAME);
        self.client.call::<O>(request)
    }
}

/// The editor flow for `when` over `client`, on the notes folder `notes`, with `input` typed and
/// `editor` as the editor.
pub(crate) async fn note_edited(
    client: &DaemonClient,
    notes: &Path,
    when: When,
    input: &str,
    editor: &mut dyn FnMut(&Path) -> Result<i32, String>,
) -> NoteRun {
    let asked = Asked {
        client,
        names: RefCell::default(),
    };
    let (removing, sent) = (AtomicBool::default(), AtomicBool::default());
    let (mut input, mut out, mut err) = (input.as_bytes(), Vec::new(), Vec::new());
    let mut session = NoteSession {
        daemon: &asked,
        notes: notes.to_path_buf(),
        removing: &removing,
        term: Terminal {
            input: &mut input,
            out: &mut out,
            err: &mut err,
            editor,
            sent: &sent,
        },
    };
    let ended = session.edit(when).await.map_err(|error| error.to_string());
    drop(session);
    NoteRun {
        ended,
        out: String::from_utf8(out).expect("the flow writes UTF-8"),
        asked: asked.names.into_inner(),
    }
}
