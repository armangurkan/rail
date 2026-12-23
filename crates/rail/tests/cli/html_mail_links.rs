//! A message an older Rail stored, opened in the real binary in a pseudo-terminal that shows
//! hyperlinks. Its HTML holds a link inside an `iframe` and one after it. The older scanner read
//! the `iframe`'s content as markup, so the stored text numbers the link inside it `[1]` and the
//! one after it `[2]`, and the stored links are in that order. The reader draws the body from
//! the HTML again, and that scan drops the `iframe`'s content, so the link after it is drawn with
//! `[1]`. Both ways to follow that marker lead to the link it is drawn on: the hyperlink Rail
//! writes to the terminal for it, and link 1 as `g x` opens it through the browser stand-in. The
//! number prompt of `g x` counts the one link the body draws.

use std::io::Write;

use rail_core::provider::Body;

use super::super::pty::{screen, script_available, text, wait_until};
use super::super::{StopsDaemon, WORK_FILE_BACKEND, write_config};
use super::{COLS, ROWS, open_in_reader_with, quit, row_of, seed_body};

/// The thread's subject, as the list shows it.
const SUBJECT: &str = "Reading list";
/// The link inside the `iframe`, and the link after it.
const INSIDE: &str = "https://first.example/";
const AFTER: &str = "https://second.example/";
/// The HTML as it came.
const HTML: &str = "<p>Hi Dana,</p><iframe><a href=\"https://first.example/\">first</a></iframe>\
                    <p>Read <a href=\"https://second.example/\">second</a>.</p>";
/// The text the older scanner stored for it: the `iframe`'s link is `[1]`.
const STORED_TEXT: &str = "Hi Dana,\n\nfirst[1]\n\nRead second[2].";
/// The first paragraph, and the start of the paragraph whose link follows the `iframe`.
const GREETING: &str = "Hi Dana,";
const READ: &str = "Read second";
/// How an OSC 8 hyperlink starts, and the string terminator that ends its address.
const OSC8: &str = "\u{1b}]8;;";
const TERMINATOR: &str = "\u{1b}\\";
/// Where the browser stand-in of `rail_env` writes the address it was given.
const OPENED: &str = "opened-url.txt";

/// The message as the older Rail stored it: the HTML, its text and its links, written as a
/// sync writes a fetched body.
fn seed_old_scan(dir: &tempfile::TempDir) {
    let body = Body {
        text: STORED_TEXT.into(),
        html: Some(HTML.into()),
        links: vec![INSIDE.into(), AFTER.into()],
        ..Body::default()
    };
    seed_body(dir, SUBJECT, body);
}

/// The body drawn from the HTML: `Read second` follows the greeting with only blank rows
/// between, where the stored text had the `iframe`'s link.
fn drawn_from_the_html(rows: &[String]) -> bool {
    let (Some(greeting), Some(read)) = (row_of(rows, GREETING), row_of(rows, READ)) else {
        return false;
    };
    read > greeting
        && rows[greeting + 1..read]
            .iter()
            .all(|row| row.trim().is_empty())
}

/// The address of the last hyperlink in `shown` whose text is `label`.
fn last_hyperlink(shown: &str, label: &str) -> Option<String> {
    let links = shown.split(OSC8).skip(1).filter_map(|piece| {
        let (address, rest) = piece.split_once(TERMINATOR)?;
        let text = rest.split('\u{1b}').next()?;
        (!address.is_empty() && text == label).then(|| address.to_string())
    });
    links.last()
}

/// Waits until the screen shows `needle`.
fn wait_for_row(what: &str, output: &std::sync::Mutex<Vec<u8>>, needle: &'static str) {
    wait_until(what, output, || {
        row_of(&screen(&text(output), COLS, ROWS), needle).is_some()
    });
}

/// A terminal Rail knows to show hyperlinks in: VTE 0.70, outside tmux and screen.
fn hyperlinks(cmd: &mut std::process::Command) {
    cmd.env("TERM", "xterm-256color")
        .env("VTE_VERSION", "7000")
        .env_remove("TMUX")
        .env_remove("STY");
}

/// In rich mode the marker `[1]` is drawn on the link after the `iframe`. The hyperlink on it
/// and link 1 of `g x` must both be that link, not the stored list's first, and the prompt of
/// `g x` offers that one link.
#[test]
fn a_marker_of_a_message_an_older_rail_stored_opens_the_link_it_is_drawn_on() {
    if !script_available() {
        eprintln!("skipping: util-linux `script` is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let _daemon = StopsDaemon(&dir);
    write_config(&dir, WORK_FILE_BACKEND);
    seed_old_scan(&dir);
    let (child, mut keys, output) = open_in_reader_with(&dir, SUBJECT, hyperlinks);

    // The stored text draws first; the body read from the HTML then replaces it.
    wait_until("the body read from the HTML", &output, || {
        drawn_from_the_html(&screen(&text(&output), COLS, ROWS))
    });
    // The cursor starts on the message's first line, which has no marker: `g x` asks which link.
    keys.write_all(b"gx").unwrap();
    keys.flush().unwrap();
    wait_for_row("the link prompt", &output, "Open link number");
    let rows = screen(&text(&output), COLS, ROWS);
    let prompt = rows[row_of(&rows, "Open link number").unwrap()].clone();
    // A modal turns hyperlinks off, so the last one written is the body's, before `g x`.
    let hyperlink = last_hyperlink(&text(&output), "[1]");
    keys.write_all(b"1\r").unwrap();
    keys.flush().unwrap();
    wait_for_row("the link's box", &output, "Open this link?");
    keys.write_all(b"y").unwrap();
    keys.flush().unwrap();
    let opened = dir.path().join(OPENED);
    wait_until("the browser stand-in", &output, || opened.exists());
    let opened = std::fs::read_to_string(&opened).unwrap();

    assert_eq!(
        (hyperlink.as_deref(), opened.as_str()),
        (Some(AFTER), AFTER),
        "marker [1] is drawn on the link after the iframe: (the hyperlink on it, what g x opened)"
    );
    assert!(
        prompt.contains("Open link number (1-1)"),
        "the prompt counts other links than the body draws: {prompt:?}"
    );
    quit(child, keys, &output);
}
