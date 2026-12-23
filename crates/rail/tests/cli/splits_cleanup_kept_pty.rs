//! A cleanup that deletes only the Jev key keeps the split settings and the local split data,
//! so "Delete saved split data or Jev key" stays in the palette: in the same session, and after
//! Rail starts again, where it deletes the data that is left. Then the palette no longer offers it.

use rail_core::auth::jev_key::{FileJevKeyStore, JevKeyStore};
use rail_core::store::Store;

use super::http::{Http, SECRET};
use super::repair_pty::{config, finish};
use super::{Paths, StopsDaemon, Terminal, ui};

/// The palette entry of the cleanup.
const CLEANUP: &str = "Delete saved split data or Jev key";
/// The operation whose answer tells that the started screen knows that sorting is off.
const LIST: &str = "split.list";
/// How many times the started screen's palette opens before the test gives up on the entry.
const TRIES: usize = 3;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_cleanup_stays_offered_after_a_key_only_cleanup_and_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let paths = super::seed(&dir);
    let _daemon = StopsDaemon(&dir);
    let mut http = Http::start().await;
    let mut terminal = Terminal::start(&dir, &http.endpoint).await;
    terminal.protect_secret(SECRET);
    super::setup_and_enable(&mut terminal, &paths, &mut http).await;
    disable_and_delete_the_key(&mut terminal, &paths).await;
    assert!(
        offered(&mut terminal).await,
        "the palette hides {CLEANUP:?} after a cleanup that kept the split data"
    );
    close_palette(&mut terminal).await;
    finish(terminal, &dir).await;

    let (_running, relay, mut terminal) = super::relayed_restart(&dir, &http, &[]).await;
    // The screen reads the list at once, and again when it is connected. It throws away an answer
    // to the first read that comes after it connected, so only the second answer is sure to land.
    relay.wait_for("the answer to the list the connected screen reads", || {
        relay.answers(LIST) >= 2
    });
    assert!(
        offered_again(&mut terminal).await,
        "the palette hides {CLEANUP:?} after Rail started again with the split data kept"
    );
    delete_the_data(&mut terminal, &paths).await;
    assert!(
        !offered(&mut terminal).await,
        "the palette offers {CLEANUP:?} with nothing left to delete"
    );
    close_palette(&mut terminal).await;
    finish(terminal, &dir).await;
    http.finish().await;
}

/// Turns sorting off and deletes only the Jev key in the cleanup that follows.
async fn disable_and_delete_the_key(terminal: &mut Terminal, paths: &Paths) {
    let reference = config(paths).setup.unwrap().credential_ref;
    ui::palette(terminal, "Disable split inboxes").await;
    terminal
        .wait("turning sorting off offers the cleanup", |frame| {
            frame.contains("Clean up split inboxes")
                && frame.contains("[ ] Delete saved Jev key")
                && frame.contains("[ ] Delete local split data")
        })
        .await;
    terminal.keys(b"k");
    terminal
        .wait("only the Jev key is chosen", |frame| {
            frame.contains("[x] Delete saved Jev key")
                && frame.contains("[ ] Delete local split data")
        })
        .await;
    terminal.keys(b"y");
    terminal
        .wait("the daemon deleted the Jev key", |frame| {
            frame.contains("Selected split items deleted.")
        })
        .await;
    let left = config(paths);
    assert!(
        !left.enabled && left.setup.is_none(),
        "sorting off, key record gone"
    );
    assert_eq!(
        left.accounts,
        ["reader@example.test"],
        "the split settings stay"
    );
    let keys = FileJevKeyStore::new(&paths.data_dir);
    assert!(
        keys.get(&reference).unwrap().is_none(),
        "the Jev key is deleted"
    );
    assert!(split_tables(paths) > 0, "the local split data stays");
}

/// Opens the palette and types the cleanup's name. Whether the palette, drawn with the whole name
/// typed, lists the cleanup; the palette stays open.
async fn offered(terminal: &mut Terminal) -> bool {
    // The typed line holds the name once; the entry holds it a second time.
    ui::palette_typed(terminal, CLEANUP)
        .await
        .matches(CLEANUP)
        .count()
        >= 2
}

/// `offered` in a screen that has just started. The palette takes its entries when it opens, and
/// the answer to the list the connected screen reads can reach the screen just after the daemon
/// sent it; a palette that opened first is closed and opened again, up to `TRIES` times.
async fn offered_again(terminal: &mut Terminal) -> bool {
    for _ in 1..TRIES {
        if offered(terminal).await {
            return true;
        }
        close_palette(terminal).await;
    }
    offered(terminal).await
}

async fn close_palette(terminal: &mut Terminal) {
    terminal.keys(b"\x1b");
    terminal
        .wait("command palette closed", |frame| {
            !frame.contains("Command palette")
        })
        .await;
}

/// Runs the open palette's cleanup and deletes only the local split data.
async fn delete_the_data(terminal: &mut Terminal, paths: &Paths) {
    terminal.keys(b"\r");
    terminal
        .wait("the cleanup opens again", |frame| {
            frame.contains("Clean up split inboxes")
                && frame.contains("[ ] Delete local split data")
        })
        .await;
    terminal.keys(b"d");
    terminal
        .wait("only the local split data is chosen", |frame| {
            frame.contains("[x] Delete local split data")
        })
        .await;
    terminal.keys(b"y");
    terminal
        .wait("the daemon deleted the split data", |frame| {
            frame.contains("Selected split items deleted.")
        })
        .await;
    let text = std::fs::read_to_string(paths.config_file()).unwrap();
    assert!(
        !text.contains("split_inboxes"),
        "the second cleanup left split settings:\n{text}"
    );
    assert_eq!(
        split_tables(paths),
        0,
        "the second cleanup left local split data"
    );
}

/// The split tables in the mail store.
fn split_tables(paths: &Paths) -> i64 {
    Store::open_reader(&paths.db_file())
        .unwrap()
        .conn()
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name GLOB 'split_*'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}
