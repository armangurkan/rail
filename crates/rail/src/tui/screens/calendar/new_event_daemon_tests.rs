//! `n` against the real daemon (`test_daemon`), its store read afterwards: a save for a
//! calendar that left the store while the editor was open.

use std::sync::{Arc, Mutex};

use crossterm::event::KeyCode;
use rail_core::paths::Paths;

use super::fixtures::statuses;
use super::new_event_tests::{ERROR_HINT, Flow, TYPED};
use super::{CalendarContext, CalendarScreen};
use crate::tui::data::{CalendarLink, DaemonEvent};
use crate::tui::screen::Screen;
use crate::tui::test_daemon::{RealDaemon, calendar_account, writable};
use crate::tui::test_util::{Editor, calendar_ctx_in, settle, work_and_home};

/// Work's and home's Gmail accounts, as `work_and_home` names them, their calendars on.
fn work_and_home_accounts() -> [String; 2] {
    [
        calendar_account("work", "w@example.com"),
        calendar_account("home", "h@example.com"),
    ]
}

/// The calendar screen shown over October 2025, every call of its link going to `daemon`, its
/// event files in a new folder.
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

/// The editor opens for work's only calendar. While it is open, that calendar leaves work's
/// list and home's list gets a calendar, as two sync passes would write them; then the editor
/// saves a new event. The save is refused as not found, no account has a queued change, and
/// home's calendar has an id of its own.
#[tokio::test]
async fn a_new_event_for_a_calendar_removed_while_its_editor_was_open_is_refused_and_queues_nothing()
 {
    let (daemon, (work, home, removed)) = RealDaemon::start(&work_and_home_accounts(), |seed| {
        let (work, home) = (seed.account("work"), seed.account("home"));
        let removed = seed.calendars(work, vec![writable("primary", "Work")])[0];
        (work, home, removed)
    })
    .await;
    let mut flow = shown(&daemon).await;
    let (mut seed, later) = (daemon.seed(), Arc::new(Mutex::new(Vec::new())));
    let stored = later.clone();
    flow.editor.set(move |path| {
        seed.calendars(work, Vec::new());
        *stored.lock().unwrap() = seed.calendars(home, vec![writable("primary", "Home")]);
        std::fs::write(path, TYPED).map_err(|e| e.to_string())?;
        Ok(0)
    });

    flow.press(KeyCode::Char('n')).await;
    flow.press(KeyCode::Char('y')).await;

    assert_eq!(daemon.writes(&[work, home]), [], "no queued change");
    let shown = flow.shown();
    let refusal = format!("Could not save: no calendar #{removed}");
    assert!(shown.contains(&refusal), "{refusal}: {shown}");
    assert!(shown.contains(ERROR_HINT), "{shown}");
    let later = later.lock().unwrap().clone();
    assert_eq!(later.len(), 1, "home's calendar was stored");
    assert_ne!(later[0], removed, "home's calendar has an id of its own");
}
