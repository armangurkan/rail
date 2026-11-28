//! Public keystroke paths shared by the growing E01 journey.

use super::Terminal;
use super::http::{Http, SECRET};

pub(super) async fn palette(terminal: &mut Terminal, command: &str) {
    terminal.keys(b":");
    terminal
        .wait("command palette opened", |frame| {
            frame.contains("Command palette")
        })
        .await;
    terminal.keys(command.as_bytes());
    terminal
        .wait("matching palette result, separate from query", |frame| {
            frame.matches(command).count() >= 2
        })
        .await;
    terminal.keys(b"\r");
}

pub(super) async fn complete_setup(terminal: &mut Terminal, http: &mut Http) {
    super::open_initial_setup(terminal).await;
    connect_jev(terminal, http).await;
    // Successful authentication focuses Continue for review.
    terminal.keys(b"\r");
    terminal
        .wait("setup review before commit", |frame| {
            frame.contains("3  REVIEW") && frame.contains("jev-1.14.0")
        })
        .await;
    terminal.capture("setup-review");
    terminal.keys(b"\r");
    terminal
        .wait("authoritative setup completion", |frame| {
            frame.contains("SETUP SAVED") && frame.contains("Start reading")
        })
        .await;
    terminal.capture("setup-saved");
    assert_eq!(http.counts().evaluations, 0, "no split means no evaluation");
    terminal.keys(b"\r");
    terminal
        .wait("reading after setup", |frame| {
            active_scope(frame, "All inboxes")
                && frame.contains("SPLITS")
                && !frame.contains("SETUP SAVED")
        })
        .await;
}

async fn connect_jev(terminal: &mut Terminal, http: &Http) {
    // Consent begins with account zero focused and neither account selected.
    terminal.keys(b" \t\t\t\r");
    terminal
        .wait("connect after deliberate account selection", |frame| {
            frame.contains("CONNECT JEV") && frame.contains("Private file")
        })
        .await;
    terminal.keys(SECRET.as_bytes());
    let dots = "•".repeat(SECRET.chars().count());
    let stars = "*".repeat(SECRET.chars().count());
    terminal
        .wait("complete key entry is visibly masked", |frame| {
            frame.contains(&dots) || frame.contains(&stars)
        })
        .await;
    terminal.capture("setup-key-masked");
    terminal.keys(b"\r");
    terminal
        .wait("actual models verification", |frame| {
            frame.contains("Credential ready for this session")
        })
        .await;
    assert_eq!(http.counts().models, 1, "one explicit authentication probe");
    assert_eq!(http.counts().evaluations, 0);
}

pub(super) async fn create(terminal: &mut Terminal, name: &str, question: &str) {
    palette(terminal, "New split inbox").await;
    terminal
        .wait("new split choices include the scratch editor", |frame| {
            frame.contains("New split inbox") && frame.contains("From scratch")
        })
        .await;
    terminal.keys(b"\x1b[F");
    terminal
        .wait("From scratch is focused", |frame| {
            frame.contains("> From scratch")
        })
        .await;
    terminal.keys(b"\r");
    terminal
        .wait("normal split editor", |frame| {
            frame.contains("Create split") && frame.contains("What belongs here?")
        })
        .await;
    terminal.keys(name.as_bytes());
    terminal.keys(b"\t");
    terminal.keys(question.as_bytes());
    terminal
        .wait("editor displays the complete draft", |frame| {
            frame.contains(name) && frame.contains(question)
        })
        .await;
    terminal.capture("create-split-fields");
    save_draft(terminal, name, question).await;
    terminal
        .wait("actual saved split in manager", |frame| {
            frame.contains("Manage splits")
                && frame.contains(name)
                && !frame.contains("Saving or loading")
        })
        .await;
    terminal.capture("manage-splits-after-create");
    terminal.keys(b"\x1b");
    terminal
        .wait("mail with newly saved split", |frame| {
            frame.contains("SPLITS") && frame.contains(name) && !frame.contains("Manage splits")
        })
        .await;
}

async fn save_draft(terminal: &mut Terminal, name: &str, question: &str) {
    // Collapsed editor order: Name, Question, Advanced, Save, Cancel.
    terminal.keys(b"\t\t");
    terminal
        .wait("focused Save is ready with the complete draft", |frame| {
            frame.contains("Create split")
                && frame.contains(name)
                && frame.contains(question)
                && !frame.contains("Saving or loading")
                && !frame.contains("Refreshing split choices")
                && frame.lines().any(|line| {
                    line.split_once("> ")
                        .is_some_and(|(_, value)| value.trim_end_matches([' ', '│']) == "Save")
                })
        })
        .await;
    terminal.capture("create-split-save-ready");
    terminal.keys(b"\r");
}

pub(super) fn active_scope(frame: &str, name: &str) -> bool {
    frame
        .lines()
        .any(|line| line.contains("Rail") && line.contains(name))
}

pub(super) fn sidebar_ready(frame: &str) -> bool {
    frame
        .lines()
        .filter_map(|line| line.split_once('│').map(|(sidebar, _)| sidebar.trim()))
        .any(|sidebar| sidebar == "SPLITS")
}

pub(super) fn sidebar_count(frame: &str, name: &str, count: &str) -> bool {
    let expected = format!("{name} {count}");
    frame
        .lines()
        .filter_map(|line| line.split_once('│').map(|(sidebar, _)| sidebar.trim()))
        .skip_while(|sidebar| !sidebar.starts_with("SPLITS"))
        .skip(1)
        .take_while(|sidebar| *sidebar != "ACCOUNTS")
        .any(|sidebar| {
            sidebar
                .split_whitespace()
                .skip(1)
                .collect::<Vec<_>>()
                .join(" ")
                == expected
        })
}

pub(super) async fn next_scope(terminal: &mut Terminal, name: &str) {
    palette(terminal, "Next split inbox").await;
    terminal
        .wait("real selected split scope", |frame| {
            active_scope(frame, name) && !frame.contains("Command palette")
        })
        .await;
}

pub(super) async fn inbox(terminal: &mut Terminal) {
    palette(terminal, "Go to the unified inbox").await;
    terminal
        .wait("ordinary Inbox preserved", |frame| {
            active_scope(frame, "All inboxes")
                && frame.contains("subject-0")
                && frame.contains("subject-1")
                && frame.contains("subject-2")
        })
        .await;
}
