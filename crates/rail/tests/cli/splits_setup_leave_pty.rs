//! The user leaves the setup window while its save is still open. A relay holds the daemon's
//! answer to the save, so the save stays open for as long as the test needs.

use super::http::{Http, SECRET};
use super::repair_pty::{config, finish};
use super::{StopsDaemon, Terminal, ui};

const SAVE: &str = "split.setup.commit";
const SAVING: &str = "Saving setup... Esc returns to your mail; the save goes on.";
const REVIEW: &str = "3  REVIEW";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_setup_gives_the_mail_back_during_its_save_and_says_later_that_it_is_saved() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = StopsDaemon(&dir);
    let paths = super::seed(&dir);
    let http = Http::start().await;
    let (_running, relay, mut terminal) = super::relayed_restart(&dir, &http, &[SAVE]).await;

    ui::review_setup(&mut terminal, &http).await;
    terminal.keys(b"\r");
    terminal
        .wait("the save that waits for its answer", |frame| {
            frame.contains(SAVING)
        })
        .await;
    relay.wait_answered(SAVE, 0);
    assert!(config(&paths).enabled, "the daemon has saved the setup");

    leave(&mut terminal).await;
    read_a_message(&mut terminal).await;
    show_the_save_again(&mut terminal).await;
    leave(&mut terminal).await;

    relay.release(SAVE, 0);
    terminal
        .wait("the result of the save over the mail", |frame| {
            !frame.contains(REVIEW)
                && (frame.contains("Split inboxes are ready")
                    || frame.contains("Settings saved. Rail is preparing"))
        })
        .await;
    assert_eq!(
        relay.requests(SAVE),
        1,
        "one save, however often it is shown"
    );
    terminal.assert_secret_absent(SECRET);
    finish(terminal, &dir).await;
    http.finish().await;
}

async fn leave(terminal: &mut Terminal) {
    terminal.keys(b"\x1b");
    terminal
        .wait("the mail, and what became of the save", |frame| {
            !frame.contains(REVIEW)
                && frame.contains("subject-0")
                && frame.contains("Saving the Jev setup in the background.")
        })
        .await;
}

/// The mail takes the keys while the save is open.
async fn read_a_message(terminal: &mut Terminal) {
    assert!(!terminal.frame().contains("synthetic body"));
    terminal.keys(b"\r");
    terminal
        .wait("a message opened during the save", |frame| {
            frame.contains("synthetic body")
        })
        .await;
    terminal.keys(b"q");
    terminal
        .wait("the list after the message", |frame| {
            !frame.contains("synthetic body") && frame.contains("subject-0")
        })
        .await;
}

/// The daemon tells of the new settings before its answer arrives. The settings command then
/// belongs to the save that is still open.
async fn show_the_save_again(terminal: &mut Terminal) {
    terminal.wait("sorting that is on", ui::sidebar_ready).await;
    ui::palette(terminal, "Jev setup settings").await;
    terminal
        .wait("the same save on the screen again", |frame| {
            frame.contains(REVIEW) && frame.contains(SAVING)
        })
        .await;
}
