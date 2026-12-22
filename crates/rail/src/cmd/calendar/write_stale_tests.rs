//! `rail calendar new` against the real daemon (`tui::test_daemon`), its store read
//! afterwards: a save for a calendar that left the store while the editor was open.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use jiff::tz::TimeZone;
use rail_core::config::AccountKind;

use super::tests::{LUNCH, Ran, ZONE};
use super::{Daemon, EDIT_AGAIN, NOTHING_SAVED, Session, Terminal};
use crate::tui::test_daemon::{RealDaemon, calendar_account, writable};

/// `ran` for any daemon: `flow` on a session over `daemon` for the accounts `kinds`, with
/// `input` as standard input, `editor` as the editor and a new folder for event files.
pub(crate) async fn ran_on<D: Daemon>(
    daemon: &D,
    kinds: Vec<(String, AccountKind)>,
    input: &str,
    editor: &mut dyn FnMut(&Path) -> Result<i32, String>,
    flow: impl AsyncFnOnce(&mut Session<'_, D>) -> color_eyre::Result<()>,
) -> Ran {
    let dir = tempfile::tempdir().unwrap();
    let (mut input, mut out, mut err) = (input.as_bytes(), Vec::new(), Vec::new());
    let sent = AtomicBool::new(false);
    let mut session = Session {
        daemon,
        zone: TimeZone::get(ZONE).unwrap(),
        zone_name: ZONE.to_string(),
        kinds,
        events: dir.path().join("events"),
        term: Terminal {
            input: &mut input,
            out: &mut out,
            err: &mut err,
            editor,
            sent: &sent,
        },
    };
    let result = flow(&mut session).await;
    drop(session);
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    let left = (std::fs::read_dir(dir.path().join("events")).ok()).map(Iterator::count);
    Ran {
        out: text(out),
        err: text(err),
        result,
        left,
    }
}

/// `new` lists work's only calendar and opens the editor for it. While the editor is open, that
/// calendar leaves work's list and home's list gets a calendar, as two sync passes would write
/// them; then the editor saves a new event and the review is answered yes. The save is refused
/// as not found, no account has a queued change, and home's calendar has an id of its own.
#[tokio::test]
async fn a_new_event_for_a_calendar_removed_while_the_editor_was_open_is_refused_and_queues_nothing()
 {
    let accounts = [
        calendar_account("work", "w@example.com"),
        calendar_account("home", "h@example.com"),
    ];
    let (daemon, (work, home, removed)) = RealDaemon::start(&accounts, |seed| {
        let (work, home) = (seed.account("work"), seed.account("home"));
        let removed = seed.calendars(work, vec![writable("primary", "Work")])[0];
        (work, home, removed)
    })
    .await;
    let (mut seed, mut later) = (daemon.seed(), Vec::new());
    let mut editor = |path: &Path| {
        seed.calendars(work, Vec::new());
        later = seed.calendars(home, vec![writable("primary", "Home")]);
        std::fs::write(path, LUNCH).map_err(|e| e.to_string())?;
        Ok(0)
    };
    let kinds = ["work", "home"].map(|name| (name.to_string(), AccountKind::Gmail));

    let ran = ran_on(
        &daemon.client,
        kinds.to_vec(),
        "y\n",
        &mut editor,
        async |s| s.new_event(None, None).await,
    )
    .await;

    assert_eq!(daemon.writes(&[work, home]), [], "no queued change");
    let refusal = format!("no calendar #{removed}\n{EDIT_AGAIN}");
    assert!(ran.out.ends_with(&refusal), "{refusal}: {}", ran.out);
    assert_eq!(ran.error(), NOTHING_SAVED);
    assert_eq!(later.len(), 1, "home's calendar was stored");
    assert_ne!(later[0], removed, "home's calendar has an id of its own");
}
