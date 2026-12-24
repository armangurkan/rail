//! Rail is told to end while an editor has its terminal, as when the user closes the window.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::stream;
use ratatui::Frame;
use ratatui::backend::TestBackend;

use super::*;
use crate::tui::test_util::RecordingClipboard;

/// The end comes while the first editor runs, and the terminal is gone after it.
struct ClosesUnderTheEditor {
    told: Arc<AtomicBool>,
    editors: usize,
}

impl Suspend for ClosesUnderTheEditor {
    fn set_bracketed_paste(&mut self, _: bool) -> io::Result<()> {
        Ok(())
    }

    fn suspend(&mut self) -> io::Result<()> {
        self.editors += 1;
        Ok(())
    }

    fn resume(&mut self) -> io::Result<()> {
        self.told.store(true, Ordering::SeqCst);
        Err(io::Error::other("the terminal is gone"))
    }

    fn take_returned(&mut self) -> bool {
        false
    }
}

/// A screen that opens the editor again each time it ends, as the composer does for a draft with
/// a faulty header. It gives up after the third, so that a test of a fault ends too.
#[derive(Default)]
struct OpensAgain {
    edited: Vec<Result<i32, String>>,
}

impl OpensAgain {
    fn editor() -> Vec<Effect> {
        vec![Effect::RunEditor {
            command: ["/bin/sh", "-c", "exit 0"].map(String::from).to_vec(),
            path: std::path::PathBuf::from("/dev/null"),
        }]
    }
}

impl Screen for OpensAgain {
    fn update(&mut self, msg: Msg) -> Vec<Effect> {
        let Msg::Task(TaskResult::EditorDone(result)) = msg else {
            return Vec::new();
        };
        let ran = result.is_ok();
        self.edited.push(result);
        match self.edited.len() {
            3.. => vec![Effect::Quit],
            _ if ran => Self::editor(),
            _ => Vec::new(),
        }
    }

    fn view(&self, _: &mut Frame, _: &Theme) {}

    fn start(&mut self) -> Vec<Effect> {
        Self::editor()
    }
}

/// Runs the loop until Rail has ended; `told` is what a closed terminal tells it.
async fn run_until_told(told: bool) -> (ClosesUnderTheEditor, OpensAgain) {
    let told = Arc::new(AtomicBool::new(told));
    let mut suspend = ClosesUnderTheEditor {
        told: told.clone(),
        editors: 0,
    };
    let mut app = App::new(
        OpensAgain::default(),
        Box::new(RecordingClipboard::default()),
    );
    let mut terminal = Terminal::new(TestBackend::new(30, 3)).unwrap();
    let ownership = interrupts::Run::told_by(told);
    drive_loop(
        &mut terminal,
        &mut app,
        stream::pending::<io::Result<TermEvent>>,
        &mut suspend,
        &ownership,
    )
    .await
    .unwrap();
    (suspend, app.screen)
}

#[tokio::test]
async fn a_rail_that_was_told_to_end_opens_no_second_editor() {
    let (suspend, screen) = run_until_told(false).await;
    assert_eq!(suspend.editors, 1, "the terminal is gone after the first");
    assert_eq!(screen.edited[0], Ok(0), "the first editor's answer is kept");
    assert!(screen.edited[1].is_err(), "the screen knows that none ran");
    assert_eq!(screen.edited.len(), 2);
}

#[tokio::test]
async fn a_rail_that_was_told_to_end_opens_no_first_editor() {
    let (suspend, screen) = run_until_told(true).await;
    assert_eq!(suspend.editors, 0);
    assert!(screen.edited[0].is_err(), "the screen knows that none ran");
    assert_eq!(screen.edited.len(), 1);
}
