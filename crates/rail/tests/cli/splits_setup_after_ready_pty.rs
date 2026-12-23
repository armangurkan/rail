//! A Ready list gave the screen a positive view revision. Then the split settings name one more
//! account than the consent covers, so Rail asks for the setup again, and the daemon answers the
//! split list without a view revision. "Jev setup settings" must open the setup, and the screen
//! must stop reading the split list once it has taken such an answer. The daemon also sends a
//! notice of the change, `split.changed` and then `split.status`, which can reach the screen
//! before the answer or after it. The relay sets the order, and each test has one of the two.

use std::time::Duration;

use rail_core::store::Store;

use super::http::{Http, SECRET};
use super::repair_pty::finish;
use super::{KillsChild, Paths, StopsDaemon, Terminal, ui};
use crate::daemon::relay::Relay;

/// The palette entry of the split inbox settings.
const SETTINGS: &str = "Jev setup settings";
/// A palette entry that the screen offers only while the split inboxes sort mail.
const TEACH: &str = "Teach me";
const PALETTE: &str = "Command palette";
/// The split list, whose requests the relay counts.
const LIST: &str = "split.list";
/// A screen that has the answer to its last request, and asks for no other split list in this
/// time, has stopped reading it: when it must read the list again, it waits only 100 ms.
const QUIET: Duration = Duration::from_millis(600);
/// How many quiet times in a row may have a read in them before the screen counts as one that
/// does not stop.
const TRIES: usize = 10;

/// The notice comes first, so the screen cannot tell whether the answer after it is older than
/// the change. It must read the list again and open the setup from the second answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_settings_open_the_setup_after_a_ready_list_when_rail_asks_for_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = StopsDaemon(&dir);
    let mut rail = Rail::with_a_ready_list(&dir).await;
    let before = rail.reads;

    rail.relay.hold(LIST);
    sort_one_more_account(&rail.paths);
    ui::palette(&mut rail.terminal, SETTINGS).await;
    rail.relay.wait_answered(LIST, before);
    rail.takes_the_notice().await;
    rail.relay.release(LIST, before);
    rail.relay.wait_answered(LIST, before + 1);
    rail.terminal
        .wait_for_draws("the screen after the answer that the notice overtook", 2)
        .await;
    assert!(
        !setup_open(&rail.terminal.frame()),
        "the answer that the notice overtook opened the setup"
    );
    rail.relay.release(LIST, before + 1);
    rail.opens_the_setup(before + 2).await;
    assert_eq!(
        rail.comes_to_rest().await,
        before + 2,
        "the screen read the split list again while the setup was open"
    );
    rail.close(&dir).await;
}

/// The answer comes first and opens the setup. The notice after it can tell of a newer change,
/// so the screen must read the list once more, and the setup must stay open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_setup_stays_open_when_the_notice_of_the_change_comes_after_the_answer() {
    let dir = tempfile::tempdir().unwrap();
    let _daemon = StopsDaemon(&dir);
    let mut rail = Rail::with_a_ready_list(&dir).await;
    let before = rail.reads;

    sort_one_more_account(&rail.paths);
    ui::palette(&mut rail.terminal, SETTINGS).await;
    rail.opens_the_setup(before + 1).await;
    rail.relay.pass_notifications();
    rail.relay
        .wait_for("the read that the notice asks for", || {
            rail.relay.requests(LIST) > before + 1
        });
    rail.comes_to_rest().await;
    rail.close(&dir).await;
}

/// Rail started again after its split setup, in front of the relay.
struct Rail {
    terminal: Terminal,
    relay: Relay,
    _running: KillsChild,
    http: Http,
    paths: Paths,
    /// How often the screen had read the split list when it came to rest.
    reads: usize,
}

impl Rail {
    /// Sets split inboxes up for the reader and starts Rail again. The screen shows the Ready
    /// list and has no read of it left to do, and the relay holds every later notice.
    async fn with_a_ready_list(dir: &tempfile::TempDir) -> Self {
        let paths = super::seed(dir);
        let mut http = Http::start().await;
        let mut terminal = Terminal::start(dir, &http.endpoint).await;
        terminal.protect_secret(SECRET);
        super::setup_and_enable(&mut terminal, &paths, &mut http).await;
        finish(terminal, dir).await;

        let (running, relay, terminal) = super::relayed_restart(dir, &http, &[]).await;
        // The screen reads the list at once, and again when it is connected.
        relay.wait_for("the list that the connected screen reads", || {
            relay.requests(LIST) >= 2
        });
        let mut rail = Self {
            terminal,
            relay,
            _running: running,
            http,
            paths,
            reads: 0,
        };
        rail.shows_the_ready_list().await;
        rail.relay.hold_notifications();
        rail.reads = rail.comes_to_rest().await;
        rail.shows_the_ready_list().await;
        assert!(
            view_revision(&rail.paths) > 0,
            "the Ready list carries a positive view revision"
        );
        rail
    }

    /// The count stands next to Unsorted only while no newer list is due.
    async fn shows_the_ready_list(&mut self) {
        self.terminal
            .wait("the Ready list with its count", |frame| {
                ui::sidebar_ready(frame) && ui::sidebar_count(frame, "Unsorted", "3")
            })
            .await;
    }

    /// Passes the notice of the change on and waits until the screen has all of it: an open
    /// palette then no longer offers what Rail offers only while the split inboxes sort mail.
    async fn takes_the_notice(&mut self) {
        let offers = |frame: &str| frame.matches(TEACH).count() > 1;
        let palette = ui::palette_typed(&mut self.terminal, TEACH).await;
        assert!(offers(&palette), "the palette offers {TEACH} at first");
        self.relay.pass_notifications();
        self.terminal
            .wait("the palette after the notice of the change", |frame| {
                frame.contains(PALETTE) && !offers(frame)
            })
            .await;
        self.terminal.keys(b"\x1b");
        self.terminal
            .wait("mail after the palette closed", |frame| {
                !frame.contains(PALETTE)
            })
            .await;
    }

    /// The setup opens once the screen has read the split list `reads` times in all. One read
    /// more shows that the screen refused an answer which it must take.
    async fn opens_the_setup(&mut self, reads: usize) {
        let relay = &self.relay;
        let frame = self
            .terminal
            .wait("the setup, or one more read of the split list", |frame| {
                setup_open(frame) || relay.requests(LIST) > reads
            })
            .await;
        let since = relay.requests(LIST) - self.reads;
        assert!(
            setup_open(&frame),
            "{SETTINGS} opened no setup; the screen read the split list {since} times since"
        );
        assert_eq!(
            relay.requests(LIST),
            reads,
            "the screen read the split list {since} times before the setup opened"
        );
    }

    /// Waits until the screen has stopped reading the split list, and says how often it has read
    /// it. The test fails when the screen does not stop.
    async fn comes_to_rest(&mut self) -> usize {
        let relay = &self.relay;
        for _ in 0..TRIES {
            let reads = relay.requests(LIST);
            relay.wait_for("the daemon's answer to each read of the split list", || {
                relay.answers(LIST) >= reads
            });
            tokio::time::sleep(QUIET).await;
            self.terminal
                .wait_for_draws("the screen after the quiet time", 2)
                .await;
            if relay.requests(LIST) == reads {
                return reads;
            }
        }
        panic!("the screen does not stop reading the split list");
    }

    /// The setup is open until Esc closes it. Then Rail quits.
    async fn close(mut self, dir: &tempfile::TempDir) {
        assert!(
            setup_open(&self.terminal.frame()),
            "the setup closed without a key"
        );
        self.relay.pass(LIST);
        self.terminal.keys(b"\x1b");
        self.terminal
            .wait("mail after the setup closed", |frame| {
                !setup_open(frame) && frame.contains("subject-0")
            })
            .await;
        finish(self.terminal, dir).await;
        self.http.finish().await;
    }
}

/// Whether the screen shows the first step of the setup, the palette closed.
fn setup_open(frame: &str) -> bool {
    frame.contains("1  DATA AND ACCOUNTS") && !frame.contains(PALETTE)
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
