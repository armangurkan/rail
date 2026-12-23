//! A Ready list gave the screen a positive view revision. Then the split settings name one more
//! account than the consent covers, so Rail asks for the setup again, and the daemon answers the
//! split list without a view revision. "Jev setup settings" must open the setup, and the screen
//! must stop reading the split list once it has that answer.

use rail_core::store::Store;

use super::http::{Http, SECRET};
use super::repair_pty::finish;
use super::{Paths, StopsDaemon, Terminal, ui};
use crate::daemon::relay::Relay;

/// The palette entry of the split inbox settings.
const SETTINGS: &str = "Jev setup settings";
/// The split list, whose requests the relay counts.
const LIST: &str = "split.list";
/// Reads of the split list after the choice that show the screen reading it again and again.
const LOOP: usize = 8;
/// The reads that one choice takes: its own, and one more when the daemon's notice of the same
/// change reaches the screen before the answer.
const READS: usize = 2;
/// Draws after the setup opened. Rail draws once a tick (250 ms) when nothing else happens, so
/// these span more than one 100 ms wait before a reread, and each reread draws as well.
const TICKS: usize = 4;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_settings_open_the_setup_after_a_ready_list_when_rail_asks_for_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let paths = super::seed(&dir);
    let _daemon = StopsDaemon(&dir);
    let mut http = Http::start().await;
    let mut terminal = Terminal::start(&dir, &http.endpoint).await;
    terminal.protect_secret(SECRET);
    super::setup_and_enable(&mut terminal, &paths, &mut http).await;
    finish(terminal, &dir).await;

    let (_running, relay, mut terminal) = super::relayed_restart(&dir, &http, &[]).await;
    terminal.wait("the Ready list", ui::sidebar_ready).await;
    assert!(
        view_revision(&paths) > 0,
        "the Ready list carries a positive view revision"
    );
    sort_one_more_account(&paths);
    let asked = open_settings(&mut terminal, &relay).await;
    terminal
        .wait_for_draws("the screen's next ticks with the setup open", TICKS)
        .await;
    assert_eq!(
        relay.requests(LIST),
        asked,
        "the screen read the split list again while the setup was open"
    );
    terminal.keys(b"\x1b");
    terminal
        .wait("mail after the setup closed", |frame| {
            !setup_open(frame) && frame.contains("subject-0")
        })
        .await;
    finish(terminal, &dir).await;
    http.finish().await;
}

/// Chooses the settings in the palette. The setup must open, after at most `READS` reads of the
/// split list. Returns how many split lists the screen had asked for when it opened.
async fn open_settings(terminal: &mut Terminal, relay: &Relay) -> usize {
    let before = relay.requests(LIST);
    ui::palette(terminal, SETTINGS).await;
    let frame = terminal
        .wait(
            "the setup, or the screen reading the list again and again",
            |frame| setup_open(frame) || relay.requests(LIST) >= before + LOOP,
        )
        .await;
    let reads = relay.requests(LIST) - before;
    assert!(
        setup_open(&frame),
        "{SETTINGS} opened no setup; the screen read the split list {reads} times since"
    );
    assert!(
        reads <= READS,
        "the screen read the split list {reads} times before the setup opened"
    );
    before + reads
}

/// Whether the screen shows the first step of the setup, the palette closed.
fn setup_open(frame: &str) -> bool {
    frame.contains("1  DATA AND ACCOUNTS") && !frame.contains("Command palette")
}

/// The view revision of the split store, which the daemon puts in a Ready list.
fn view_revision(paths: &Paths) -> i64 {
    Store::open_reader(&paths.db_file())
        .unwrap()
        .conn()
        .query_row("SELECT view_revision FROM split_runtime", [], |row| {
            row.get(0)
        })
        .unwrap()
}

/// Adds the other account to the accounts whose mail split inboxes send, as an edit of the
/// config file does, in one rename. The consent covers the reader alone, so Rail asks for the
/// setup again; the daemon reads the file again at the next split list and at its config check.
fn sort_one_more_account(paths: &Paths) {
    let file = paths.config_file();
    let text = std::fs::read_to_string(&file).unwrap();
    let reader = "accounts = [\"reader@example.test\"]";
    assert!(text.contains(reader), "the split settings name the reader");
    let both = "accounts = [\"reader@example.test\", \"other@example.test\"]";
    let edited = file.with_extension("toml.edited");
    std::fs::write(&edited, text.replace(reader, both)).unwrap();
    std::fs::set_permissions(&edited, std::fs::metadata(&file).unwrap().permissions()).unwrap();
    std::fs::rename(&edited, &file).unwrap();
}
