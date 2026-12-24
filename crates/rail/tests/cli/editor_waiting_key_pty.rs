//! The keys around an editor. One typed while the editor has the terminal is not for Rail: it
//! never answers the box that Rail shows afterwards, not even together with the next key. One
//! typed after Rail has the terminal again acts at once; it does not wait for the next key.

use std::path::{Path, PathBuf};

use super::http::Http;
use super::{Paths, StopsDaemon, Terminal, signals};

/// An editor that writes a text, says it is open, waits for its release file, then fails, so
/// that Rail asks "Keep what you wrote?". It reads nothing: what the test types meanwhile stays
/// in the terminal. The next one writes the next text, and needs the next release file.
const HELD_EDITOR: &str = r#"run=1
while [ -e "$QA_DIR/editor.opened.$run" ]; do run=$((run + 1)); done
: > "$QA_DIR/editor.opened.$run"
printf 'text of editor %s\n' "$run" >> "$1"
printf '\nQA_EDITOR_PARENT=%s\nQA_EDITOR_PID=%s\nQA_EDITOR_READY\nQA_EDITOR_READY_%s\n' "$PPID" "$$" "$run"
looks=0
while [ ! -e "$QA_DIR/editor.release.$run" ]; do
    [ "$looks" -lt 600 ] || exit 91
    looks=$((looks + 1))
    sleep 0.05
done
exit 130
"#;

/// An editor that leaves a draft with a faulty header, and ends well when its terminal closes.
/// Rail opens the editor again for such a draft.
const FAULTY_EDITOR: &str = r#"trap 'exit 0' HUP TERM
printf 'no header\n' > "$1"
printf '\nQA_EDITOR_PARENT=%s\nQA_EDITOR_PID=%s\nQA_EDITOR_READY\n' "$PPID" "$$"
looks=0
while [ "$looks" -lt 600 ]; do
    looks=$((looks + 1))
    sleep 0.05
done
exit 91
"#;

const BOX: &str = "Keep what you wrote?";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_pty_a_key_typed_while_the_editor_runs_does_not_answer_the_box_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = StopsDaemon(&dir);
    let paths = super::seed(&dir);
    install_held_editor(&dir, &paths);
    let http = Http::start().await;
    let mut terminal = Terminal::start(&dir, &http.endpoint).await;

    signals::open_editor_for_a_new_message(&mut terminal).await;
    // A line in full, which the terminal gives to any reader, and a key after it.
    terminal.keys(b"n\rn");
    terminal.wait_echo("n\r\nn").await;
    release(&dir, 1);
    terminal
        .wait_for_draw("the box after the editor", |frame| frame.contains(BOX))
        .await;

    // An `n` left in the terminal would act now, before the `y`, and drop the text.
    terminal.keys(b"y");
    keeps(&mut terminal, "text of editor 1").await;
    http.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_pty_a_key_typed_as_rail_takes_the_terminal_back_acts_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = StopsDaemon(&dir);
    let paths = super::seed(&dir);
    install_held_editor(&dir, &paths);
    let http = Http::start().await;
    let mut terminal = Terminal::start(&dir, &http.endpoint).await;

    signals::open_editor_for_a_new_message(&mut terminal).await;
    release(&dir, 1);
    terminal
        .wait_for_draw("the box after the first editor", |frame| {
            frame.contains(BOX)
        })
        .await;
    terminal.keys(b"y");
    keeps(&mut terminal, "text of editor 1").await;

    // `e` opens the editor from the key itself, with no answer of the daemon in between.
    for run in 2..=4 {
        terminal.keys(b"e");
        terminal
            .wait_editor_checkpoint(&format!("QA_EDITOR_READY_{run}"))
            .await;
        terminal.keys_as_rail_returns(b"y", || release(&dir, run));
        keeps(&mut terminal, &format!("text of editor {run}")).await;
    }
    http.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_pty_a_key_typed_together_with_the_editor_key_does_not_answer_the_box_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = StopsDaemon(&dir);
    let paths = super::seed(&dir);
    install_held_editor(&dir, &paths);
    let http = Http::start().await;
    let mut terminal = Terminal::start(&dir, &http.endpoint).await;

    signals::open_editor_for_a_new_message(&mut terminal).await;
    release(&dir, 1);
    terminal
        .wait_for_draw("the box after the first editor", |frame| {
            frame.contains(BOX)
        })
        .await;
    terminal.keys(b"y");
    keeps(&mut terminal, "text of editor 1").await;

    // Rail reads both at once: `e` opens the editor, and `n` would drop its text afterwards.
    terminal.keys(b"en");
    terminal.wait_editor_checkpoint("QA_EDITOR_READY_2").await;
    release(&dir, 2);
    terminal
        .wait_for_draw("the box after the second editor", |frame| {
            frame.contains(BOX)
        })
        .await;
    terminal.keys(b"y");
    keeps(&mut terminal, "text of editor 2").await;
    http.finish().await;
}

/// Nothing is left to read and nobody to ask: Rail ends, and does not look for keys for ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_pty_rail_ends_when_its_terminal_closes_while_the_editor_runs() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = StopsDaemon(&dir);
    let paths = super::seed(&dir);
    install_held_editor(&dir, &paths);
    let http = Http::start().await;
    let mut terminal = Terminal::start(&dir, &http.endpoint).await;

    signals::open_editor_for_a_new_message(&mut terminal).await;
    terminal.close_under_rail().await;
    http.finish().await;
}

/// The draft asks for the editor again, but Rail has been told to end: it opens no second one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_pty_rail_ends_when_its_terminal_closes_over_a_draft_with_a_faulty_header() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = StopsDaemon(&dir);
    let paths = super::seed(&dir);
    install_editor(&dir, &paths, FAULTY_EDITOR);
    let http = Http::start().await;
    let mut terminal = Terminal::start(&dir, &http.endpoint).await;

    signals::open_editor_for_a_new_message(&mut terminal).await;
    terminal.close_under_rail().await;
    http.finish().await;
}

/// The box is answered with yes: the message holds the editor's `text`.
async fn keeps(terminal: &mut Terminal, text: &str) {
    terminal
        .wait_for_draw("the message with the editor's text", |frame| {
            frame.contains("New message") && frame.contains(text) && !frame.contains(BOX)
        })
        .await;
}

fn install_held_editor(dir: &tempfile::TempDir, paths: &Paths) {
    install_editor(dir, paths, HELD_EDITOR);
}

fn install_editor(dir: &tempfile::TempDir, paths: &Paths, editor: &str) {
    let script = dir.path().join("test-editor.sh");
    let text = format!("QA_DIR={}\n{editor}", quoted(dir.path()));
    std::fs::write(&script, text).unwrap();
    signals::use_editor(paths, &format!("/bin/sh {}", quoted(&script)));
}

/// Let the editor of this run end.
fn release(dir: &tempfile::TempDir, run: u32) {
    let file: PathBuf = dir.path().join(format!("editor.release.{run}"));
    std::fs::write(file, "").unwrap();
}

fn quoted(path: &Path) -> String {
    shell_words::quote(path.to_str().unwrap()).into_owned()
}
