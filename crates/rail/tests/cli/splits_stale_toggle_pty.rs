//! With sorting on, the palette opens before the first split list reaches the screen, so it offers
//! "Enable split inboxes". The Ready list lands while the palette stays open; `Enter` on that
//! entry must not turn sorting off or take the consent back.

use super::http::{Http, SECRET};
use super::repair_pty::{config, finish};
use super::{StopsDaemon, Terminal, ui};

/// The palette entry that the screen offers before it knows that sorting is on.
const ENABLE: &str = "Enable split inboxes";
/// The split list, whose first reply the relay holds back.
const LIST: &str = "split.list";
/// The request that turns sorting on or off.
const SET_ENABLED: &str = "split.enable";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_enable_from_a_palette_opened_before_the_ready_list_keeps_sorting_on() {
    let dir = tempfile::tempdir().unwrap();
    let paths = super::seed(&dir);
    let _daemon = StopsDaemon(&dir);
    let mut http = Http::start().await;
    let mut terminal = Terminal::start(&dir, &http.endpoint).await;
    terminal.protect_secret(SECRET);
    super::setup_and_enable(&mut terminal, &paths, &mut http).await;
    finish(terminal, &dir).await;

    let (_running, relay, mut terminal) = super::relayed_restart(&dir, &http, &[LIST]).await;
    relay.wait_for("the screen's first split list", || {
        relay.requests(LIST) >= 1
    });
    enable_offered(&mut terminal).await;
    relay.pass(LIST);
    terminal
        .wait(
            "the Ready list lands while the palette stays open",
            |frame| ui::sidebar_ready(frame) && frame.contains("Command palette"),
        )
        .await;
    terminal.keys(b"\r");
    terminal
        .wait("the screen's answer to the Enable entry", answered)
        .await;
    let sent = relay.requests(SET_ENABLED);
    assert!(
        config(&paths).enabled,
        "Enable split inboxes turned sorting off ({sent} request(s) to change it)"
    );
    super::assert_consent(&paths, &["reader@example.test"]);
    assert_eq!(sent, 0, "Enable sent a request to change sorting");
    assert!(
        terminal.frame().contains("Split inboxes enabled."),
        "the notice says what Enable did"
    );
    terminal
        .wait("sorting stays on", |frame| {
            ui::sidebar_ready(frame) && !frame.contains("Command palette")
        })
        .await;
    finish(terminal, &dir).await;
    http.finish().await;
}

/// Whether the screen shows one of the ends of turning sorting on or off: a notice in the status
/// line, or the setup that a request to turn it on opens.
fn answered(frame: &str) -> bool {
    [
        "Split inboxes enabled.",
        "Split inboxes disabled.",
        "Split inbox settings",
        "Split inbox setup needs attention.",
        "DATA AND ACCOUNTS",
    ]
    .iter()
    .any(|notice| frame.contains(notice))
}

/// Opens the palette and types the Enable entry's words while the first split list is held; the
/// palette, drawn with the words typed, must list the entry. The palette stays open.
async fn enable_offered(terminal: &mut Terminal) {
    let frame = ui::palette_typed(terminal, ENABLE).await;
    assert!(
        frame.matches(ENABLE).count() >= 2 && !ui::sidebar_ready(&frame),
        "before the first split list the palette offers {ENABLE:?}"
    );
}
